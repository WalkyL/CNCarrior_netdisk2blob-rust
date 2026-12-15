// SPDX-License-Identifier: LicenseRef-CCBG-Commercial
// Copyright (c) 2026 walky

use aes_gcm::{
    Aes256Gcm,
    aead::{AeadInPlace, KeyInit, generic_array::GenericArray},
};
use blob_core::{BlobError, ObjectBody, ObjectBodyStream};
use bytes::{Bytes, BytesMut};
use chacha20poly1305::ChaCha20Poly1305;
use futures_util::StreamExt;
use rand::{RngCore, rngs::OsRng};
use thiserror::Error;

const ENVELOPE_MAGIC: &[u8; 8] = b"CCBGENC1";
const ENVELOPE_FIXED_HEADER_LEN: usize = 50;
const MAX_ENVELOPE_HEADER_LEN: u32 = 1024 * 1024; // 合法头远小于 1 MiB
const AEAD_TAG_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const CHUNK_NONCE_PREFIX_LEN: usize = 4;
const DATA_KEY_LEN: usize = 32;

pub const STORED_ENCRYPTED_CONTENT_TYPE: &str = "application/vnd.ccbg.encrypted";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlgorithmPreference {
    Auto,
    Aes256Gcm,
    ChaCha20Poly1305,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeAlgorithm {
    Aes256Gcm,
    ChaCha20Poly1305,
}

impl RuntimeAlgorithm {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Aes256Gcm => "aes_256_gcm",
            Self::ChaCha20Poly1305 => "chacha20_poly1305",
        }
    }

    fn id(self) -> u8 {
        match self {
            Self::Aes256Gcm => 1,
            Self::ChaCha20Poly1305 => 2,
        }
    }

    fn from_id(value: u8) -> Result<Self, CryptoError> {
        match value {
            1 => Ok(Self::Aes256Gcm),
            2 => Ok(Self::ChaCha20Poly1305),
            other => Err(CryptoError::InvalidObject(format!(
                "unsupported encrypted object algorithm id: {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncryptRequest {
    pub profile_id: String,
    pub key_id: String,
    pub algorithm_preference: AlgorithmPreference,
    pub chunk_plaintext_bytes: u64,
    pub plaintext_size: u64,
    pub logical_content_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncryptedObjectMetadata {
    pub profile_id: String,
    pub key_id: String,
    pub algorithm: RuntimeAlgorithm,
    pub chunk_plaintext_bytes: u64,
    pub plaintext_size: u64,
    pub stored_size: u64,
    pub logical_content_type: Option<String>,
}

pub struct EncryptedObject {
    pub body: ObjectBody,
    pub metadata: EncryptedObjectMetadata,
}

pub struct PreparedDecryptDownload {
    pub body: ObjectBody,
    pub metadata: EncryptedObjectMetadata,
}

#[derive(Debug, Error)]
pub enum CryptoError {
    #[error("invalid encryption request: {0}")]
    InvalidRequest(String),
    #[error("invalid encrypted object: {0}")]
    InvalidObject(String),
    #[error("failed to read encrypted stream: {0}")]
    BodyStream(String),
    #[error("failed to wrap object key: {0}")]
    KeyWrap(String),
    #[error("failed to unwrap object key: {0}")]
    KeyUnwrap(String),
    #[error("unexpected EOF while reading {wanted} encrypted bytes (read {read})")]
    UnexpectedEof { wanted: usize, read: usize },
    #[error("missing CCBGENC1 envelope header")]
    MissingEnvelopeMagic,
    #[error("encrypted object header truncated after {bytes_read} bytes")]
    EnvelopeHeaderTruncated { bytes_read: usize },
    #[error(
        "invalid encrypted object header length {header_len} (expected {ENVELOPE_FIXED_HEADER_LEN}..={MAX_ENVELOPE_HEADER_LEN})"
    )]
    InvalidEnvelopeHeaderLength { header_len: u32 },
}

impl EncryptRequest {
    pub fn planned_metadata(&self) -> Result<EncryptedObjectMetadata, CryptoError> {
        validate_encrypt_request(self)?;
        let algorithm = choose_runtime_algorithm(self.algorithm_preference);
        let header_len = envelope_header_len(self)?;
        let chunk_count = chunk_count(self.plaintext_size, self.chunk_plaintext_bytes);
        let per_chunk_overhead = u64::try_from(4 + AEAD_TAG_LEN)
            .expect("per-chunk encryption overhead should fit into u64");
        let chunk_overhead = chunk_count.checked_mul(per_chunk_overhead).ok_or_else(|| {
            CryptoError::InvalidRequest(format!(
                "object size {} with chunk size {} overflows encrypted envelope sizing",
                self.plaintext_size, self.chunk_plaintext_bytes
            ))
        })?;
        let stored_size = u64::try_from(header_len)
            .map_err(|_| CryptoError::InvalidRequest("header length overflow".to_string()))?
            .checked_add(self.plaintext_size)
            .and_then(|value| value.checked_add(chunk_overhead))
            .ok_or_else(|| {
                CryptoError::InvalidRequest(format!(
                    "object size {} with chunk size {} overflows stored size accounting",
                    self.plaintext_size, self.chunk_plaintext_bytes
                ))
            })?;
        Ok(EncryptedObjectMetadata {
            profile_id: self.profile_id.clone(),
            key_id: self.key_id.clone(),
            algorithm,
            chunk_plaintext_bytes: self.chunk_plaintext_bytes,
            plaintext_size: self.plaintext_size,
            stored_size,
            logical_content_type: normalize_optional_string(self.logical_content_type.clone()),
        })
    }
}

pub fn encrypt_upload(
    body: ObjectBody,
    request: EncryptRequest,
    kek: [u8; DATA_KEY_LEN],
) -> Result<EncryptedObject, CryptoError> {
    let metadata = request.planned_metadata()?;
    let mut data_key = [0u8; DATA_KEY_LEN];
    OsRng.fill_bytes(&mut data_key);
    let mut key_wrap_nonce = [0u8; NONCE_LEN];
    OsRng.fill_bytes(&mut key_wrap_nonce);
    let mut chunk_nonce_prefix = [0u8; CHUNK_NONCE_PREFIX_LEN];
    OsRng.fill_bytes(&mut chunk_nonce_prefix);

    let wrap_cipher = CipherInstance::new(metadata.algorithm, &kek)?;
    let wrapped_data_key = wrap_cipher.encrypt(&key_wrap_nonce, &[], &data_key, "data key wrap")?;
    let header_bytes = build_envelope_header(
        &request,
        &metadata,
        &wrapped_data_key,
        &key_wrap_nonce,
        &chunk_nonce_prefix,
    )?;
    let header_for_aad = Bytes::from(header_bytes.clone());
    let data_cipher = CipherInstance::new(metadata.algorithm, &data_key)?;
    let chunk_plaintext_bytes = usize::try_from(metadata.chunk_plaintext_bytes).map_err(|_| {
        CryptoError::InvalidRequest(format!(
            "chunk size {} does not fit into usize",
            metadata.chunk_plaintext_bytes
        ))
    })?;

    let stream = futures_util::stream::unfold(
        EncryptStreamState {
            header: Some(Bytes::from(header_bytes)),
            header_aad: header_for_aad,
            chunker: PlaintextChunker::new(body.into_stream()),
            cipher: data_cipher,
            chunk_plaintext_bytes,
            chunk_nonce_prefix,
            next_chunk_index: 0,
            expected_plaintext_size: metadata.plaintext_size,
            consumed_plaintext: 0,
            terminal_error: None,
            terminated: false,
        },
        |mut state| async move {
            if state.terminated {
                return None;
            }
            if let Some(header) = state.header.take() {
                return Some((Ok(header), state));
            }

            if let Some(error_msg) = state.terminal_error.take() {
                state.terminated = true;
                return Some((Err(BlobError::BodyStream(error_msg)), state));
            }

            match state.chunker.next_chunk(state.chunk_plaintext_bytes).await {
                Ok(Some(plaintext)) => {
                    let new_consumed = state
                        .consumed_plaintext
                        .checked_add(plaintext.len() as u64)
                        .ok_or_else(|| {
                            BlobError::BodyStream(
                                "encrypted plaintext length overflows u64".to_string(),
                            )
                        });
                    match new_consumed {
                        Ok(value) if value <= state.expected_plaintext_size => {
                            state.consumed_plaintext = value;
                        }
                        Ok(_) | Err(_) => {
                            let msg = "encrypted plaintext exceeds declared size".to_string();
                            state.terminal_error = Some(msg.clone());
                            state.terminated = true;
                            return Some((Err(BlobError::BodyStream(msg)), state));
                        }
                    }

                    let nonce = chunk_nonce(state.chunk_nonce_prefix, state.next_chunk_index);
                    state.next_chunk_index = state.next_chunk_index.saturating_add(1);
                    let encrypted = match state.cipher.encrypt(
                        &nonce,
                        state.header_aad.as_ref(),
                        &plaintext,
                        "object chunk",
                    ) {
                        Ok(encrypted) => encrypted,
                        Err(error) => {
                            return Some((Err(BlobError::BodyStream(error.to_string())), state));
                        }
                    };
                    let frame_len = match u32::try_from(encrypted.len()) {
                        Ok(value) => value,
                        Err(_) => {
                            return Some((
                                Err(BlobError::BodyStream(
                                    "encrypted chunk length exceeds u32".to_string(),
                                )),
                                state,
                            ));
                        }
                    };
                    let mut frame = Vec::with_capacity(4 + encrypted.len());
                    frame.extend_from_slice(&frame_len.to_be_bytes());
                    frame.extend_from_slice(&encrypted);
                    Some((Ok(Bytes::from(frame)), state))
                }
                Ok(None) => {
                    if state.consumed_plaintext != state.expected_plaintext_size {
                        let msg = "encrypted plaintext is shorter than declared size".to_string();
                        state.terminal_error = Some(msg.clone());
                        state.terminated = true;
                        return Some((Err(BlobError::BodyStream(msg)), state));
                    }
                    None
                }
                Err(error) => {
                    state.terminated = true;
                    Some((Err(error), state))
                }
            }
        },
    );

    Ok(EncryptedObject {
        body: ObjectBody::from_stream(stream),
        metadata,
    })
}

pub async fn prepare_decrypt_download(
    body: ObjectBody,
    kek: [u8; DATA_KEY_LEN],
) -> Result<PreparedDecryptDownload, CryptoError> {
    let mut cursor = StreamCursor::new(body.into_stream());
    let header = read_envelope_header(&mut cursor).await?;
    let wrap_cipher = CipherInstance::new(header.metadata.algorithm, &kek)?;
    let data_key = wrap_cipher.decrypt(
        &header.key_wrap_nonce,
        &[],
        &header.wrapped_data_key,
        "data key unwrap",
    )?;
    if data_key.len() != DATA_KEY_LEN {
        return Err(CryptoError::KeyUnwrap(format!(
            "expected {} decrypted data-key bytes, got {}",
            DATA_KEY_LEN,
            data_key.len()
        )));
    }
    let mut data_key_bytes = [0u8; DATA_KEY_LEN];
    data_key_bytes.copy_from_slice(&data_key);
    let data_cipher = CipherInstance::new(header.metadata.algorithm, &data_key_bytes)?;

    if header.metadata.plaintext_size == 0 {
        cursor.ensure_eof().await?;
        return Ok(PreparedDecryptDownload {
            body: ObjectBody::from_bytes(Bytes::new()),
            metadata: header.metadata,
        });
    }

    let stream = futures_util::stream::unfold(
        DecryptStreamState {
            cursor,
            cipher: data_cipher,
            header_aad: header.header_bytes,
            chunk_nonce_prefix: header.chunk_nonce_prefix,
            next_chunk_index: 0,
            remaining_plaintext_bytes: header.metadata.plaintext_size,
        },
        |mut state| async move {
            if state.remaining_plaintext_bytes == 0 {
                return None;
            }

            let frame_len = match state.cursor.read_exact(4).await {
                Ok(bytes) => u32::from_be_bytes(bytes.as_ref().try_into().expect("frame prefix")),
                Err(error) => {
                    return Some((Err(BlobError::BodyStream(error.to_string())), state));
                }
            };
            if frame_len < AEAD_TAG_LEN as u32 {
                return Some((
                    Err(BlobError::BodyStream(
                        CryptoError::InvalidObject(format!(
                            "encrypted chunk length {frame_len} is smaller than authentication tag"
                        ))
                        .to_string(),
                    )),
                    state,
                ));
            }

            let encrypted = match state.cursor.read_exact(frame_len as usize).await {
                Ok(bytes) => bytes,
                Err(error) => {
                    return Some((Err(BlobError::BodyStream(error.to_string())), state));
                }
            };
            let nonce = chunk_nonce(state.chunk_nonce_prefix, state.next_chunk_index);
            state.next_chunk_index = state.next_chunk_index.saturating_add(1);
            let plaintext = match state.cipher.decrypt(
                &nonce,
                state.header_aad.as_ref(),
                encrypted.as_ref(),
                "object chunk",
            ) {
                Ok(plaintext) => plaintext,
                Err(error) => {
                    return Some((Err(BlobError::BodyStream(error.to_string())), state));
                }
            };

            let plaintext_len = plaintext.len() as u64;
            if plaintext_len == 0 || plaintext_len > state.remaining_plaintext_bytes {
                return Some((
                    Err(BlobError::BodyStream(
                        CryptoError::InvalidObject(format!(
                            "decrypted chunk length {} is invalid for remaining plaintext {}",
                            plaintext_len, state.remaining_plaintext_bytes
                        ))
                        .to_string(),
                    )),
                    state,
                ));
            }
            state.remaining_plaintext_bytes -= plaintext_len;
            if state.remaining_plaintext_bytes == 0 {
                if let Err(error) = state.cursor.ensure_eof().await {
                    return Some((Err(BlobError::BodyStream(error.to_string())), state));
                }
            }

            Some((Ok(Bytes::from(plaintext)), state))
        },
    );

    Ok(PreparedDecryptDownload {
        body: ObjectBody::from_stream(stream),
        metadata: header.metadata,
    })
}

fn validate_encrypt_request(request: &EncryptRequest) -> Result<(), CryptoError> {
    if request.profile_id.trim().is_empty() {
        return Err(CryptoError::InvalidRequest(
            "profile_id must not be empty".to_string(),
        ));
    }
    if request.key_id.trim().is_empty() {
        return Err(CryptoError::InvalidRequest(
            "key_id must not be empty".to_string(),
        ));
    }
    if request.chunk_plaintext_bytes == 0 {
        return Err(CryptoError::InvalidRequest(
            "chunk_plaintext_bytes must be greater than zero".to_string(),
        ));
    }
    if request.chunk_plaintext_bytes > u32::MAX as u64 {
        return Err(CryptoError::InvalidRequest(format!(
            "chunk_plaintext_bytes {} exceeds u32::MAX",
            request.chunk_plaintext_bytes
        )));
    }
    let profile_id_len = request.profile_id.trim().as_bytes().len();
    if profile_id_len > u16::MAX as usize {
        return Err(CryptoError::InvalidRequest(format!(
            "profile_id is too long: {} bytes",
            profile_id_len
        )));
    }
    let key_id_len = request.key_id.trim().as_bytes().len();
    if key_id_len > u16::MAX as usize {
        return Err(CryptoError::InvalidRequest(format!(
            "key_id is too long: {} bytes",
            key_id_len
        )));
    }
    if request
        .logical_content_type
        .as_deref()
        .unwrap_or_default()
        .as_bytes()
        .len()
        > u16::MAX as usize
    {
        return Err(CryptoError::InvalidRequest(
            "logical_content_type is too long".to_string(),
        ));
    }
    Ok(())
}

fn normalize_optional_string(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn choose_runtime_algorithm(preference: AlgorithmPreference) -> RuntimeAlgorithm {
    match preference {
        AlgorithmPreference::Auto => auto_runtime_algorithm(),
        AlgorithmPreference::Aes256Gcm => RuntimeAlgorithm::Aes256Gcm,
        AlgorithmPreference::ChaCha20Poly1305 => RuntimeAlgorithm::ChaCha20Poly1305,
    }
}

fn auto_runtime_algorithm() -> RuntimeAlgorithm {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::is_x86_feature_detected!("aes") && std::is_x86_feature_detected!("pclmulqdq") {
            return RuntimeAlgorithm::Aes256Gcm;
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("aes")
            && std::arch::is_aarch64_feature_detected!("pmull")
        {
            return RuntimeAlgorithm::Aes256Gcm;
        }
    }
    RuntimeAlgorithm::ChaCha20Poly1305
}

fn chunk_count(plaintext_size: u64, chunk_plaintext_bytes: u64) -> u64 {
    if plaintext_size == 0 {
        0
    } else {
        ((plaintext_size - 1) / chunk_plaintext_bytes) + 1
    }
}

fn envelope_header_len(request: &EncryptRequest) -> Result<usize, CryptoError> {
    validate_encrypt_request(request)?;
    Ok(ENVELOPE_FIXED_HEADER_LEN
        + request.key_id.trim().len()
        + request.profile_id.trim().len()
        + request
            .logical_content_type
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::len)
            .unwrap_or(0)
        + DATA_KEY_LEN
        + AEAD_TAG_LEN)
}

fn build_envelope_header(
    request: &EncryptRequest,
    metadata: &EncryptedObjectMetadata,
    wrapped_data_key: &[u8],
    key_wrap_nonce: &[u8; NONCE_LEN],
    chunk_nonce_prefix: &[u8; CHUNK_NONCE_PREFIX_LEN],
) -> Result<Vec<u8>, CryptoError> {
    let profile_id = request.profile_id.trim().as_bytes();
    let key_id = request.key_id.trim().as_bytes();
    let logical_content_type = metadata
        .logical_content_type
        .as_deref()
        .map(str::as_bytes)
        .unwrap_or_default();
    let header_len = envelope_header_len(request)?;
    let mut header = Vec::with_capacity(header_len);
    header.extend_from_slice(ENVELOPE_MAGIC);
    header.extend_from_slice(
        &u32::try_from(header_len)
            .map_err(|_| CryptoError::InvalidRequest("header length overflow".to_string()))?
            .to_be_bytes(),
    );
    header.push(metadata.algorithm.id());
    header.push(0);
    header.extend_from_slice(
        &u16::try_from(key_id.len())
            .map_err(|_| CryptoError::InvalidRequest("key_id length overflow".to_string()))?
            .to_be_bytes(),
    );
    header.extend_from_slice(
        &u16::try_from(profile_id.len())
            .map_err(|_| CryptoError::InvalidRequest("profile_id length overflow".to_string()))?
            .to_be_bytes(),
    );
    header.extend_from_slice(
        &u16::try_from(logical_content_type.len())
            .map_err(|_| {
                CryptoError::InvalidRequest("logical_content_type length overflow".to_string())
            })?
            .to_be_bytes(),
    );
    header.extend_from_slice(
        &u16::try_from(wrapped_data_key.len())
            .map_err(|_| CryptoError::InvalidRequest("wrapped key length overflow".to_string()))?
            .to_be_bytes(),
    );
    header.extend_from_slice(
        &u32::try_from(metadata.chunk_plaintext_bytes)
            .map_err(|_| CryptoError::InvalidRequest("chunk size overflow".to_string()))?
            .to_be_bytes(),
    );
    header.extend_from_slice(&metadata.plaintext_size.to_be_bytes());
    header.extend_from_slice(chunk_nonce_prefix);
    header.extend_from_slice(key_wrap_nonce);
    header.extend_from_slice(key_id);
    header.extend_from_slice(profile_id);
    header.extend_from_slice(logical_content_type);
    header.extend_from_slice(wrapped_data_key);
    Ok(header)
}

struct ParsedEnvelopeHeader {
    metadata: EncryptedObjectMetadata,
    key_wrap_nonce: [u8; NONCE_LEN],
    chunk_nonce_prefix: [u8; CHUNK_NONCE_PREFIX_LEN],
    wrapped_data_key: Bytes,
    header_bytes: Bytes,
}

async fn read_envelope_header(
    cursor: &mut StreamCursor,
) -> Result<ParsedEnvelopeHeader, CryptoError> {
    let fixed = match cursor.read_exact(ENVELOPE_FIXED_HEADER_LEN).await {
        Ok(fixed) => fixed,
        Err(CryptoError::UnexpectedEof { read, .. }) => {
            // 区分：已读含完整 magic → 头截断（损坏）；否则未加密（非 CCBGENC1 对象）。
            if read >= ENVELOPE_MAGIC.len()
                && &cursor.pending[..ENVELOPE_MAGIC.len()] == ENVELOPE_MAGIC
            {
                return Err(CryptoError::EnvelopeHeaderTruncated { bytes_read: read });
            }
            return Err(CryptoError::MissingEnvelopeMagic);
        }
        Err(error) => return Err(error),
    };
    if &fixed[..ENVELOPE_MAGIC.len()] != ENVELOPE_MAGIC {
        return Err(CryptoError::MissingEnvelopeMagic);
    }

    let header_len = u32::from_be_bytes(fixed[8..12].try_into().expect("header length"));
    // 损坏头：长度字段越界（<50 或 >1 MiB）——typed 变体，不信任不可信输入
    // （header_len 巨大会令 read_exact 缓冲整对象到 pending，破坏内存有界）。
    if !(ENVELOPE_FIXED_HEADER_LEN as u32..=MAX_ENVELOPE_HEADER_LEN).contains(&header_len) {
        return Err(CryptoError::InvalidEnvelopeHeaderLength { header_len });
    }

    let algorithm = RuntimeAlgorithm::from_id(fixed[12])?;
    let key_id_len = u16::from_be_bytes(fixed[14..16].try_into().expect("key id length")) as usize;
    let profile_id_len =
        u16::from_be_bytes(fixed[16..18].try_into().expect("profile id length")) as usize;
    let content_type_len =
        u16::from_be_bytes(fixed[18..20].try_into().expect("content-type length")) as usize;
    let wrapped_key_len =
        u16::from_be_bytes(fixed[20..22].try_into().expect("wrapped key length")) as usize;
    let chunk_plaintext_bytes =
        u32::from_be_bytes(fixed[22..26].try_into().expect("chunk size")) as u64;
    let plaintext_size = u64::from_be_bytes(fixed[26..34].try_into().expect("plaintext size"));
    let mut chunk_nonce_prefix = [0u8; CHUNK_NONCE_PREFIX_LEN];
    chunk_nonce_prefix.copy_from_slice(&fixed[34..38]);
    let mut key_wrap_nonce = [0u8; NONCE_LEN];
    key_wrap_nonce.copy_from_slice(&fixed[38..50]);

    let variable_len = header_len as usize - ENVELOPE_FIXED_HEADER_LEN;
    let variable = match cursor.read_exact(variable_len).await {
        Ok(variable) => variable,
        Err(CryptoError::UnexpectedEof { read, .. }) => {
            // 固定头已确认含完整 magic；变量段截断 → 头损坏。
            return Err(CryptoError::EnvelopeHeaderTruncated {
                bytes_read: ENVELOPE_FIXED_HEADER_LEN + read,
            });
        }
        Err(error) => return Err(error),
    };
    if variable.len() != key_id_len + profile_id_len + content_type_len + wrapped_key_len {
        return Err(CryptoError::InvalidObject(format!(
            "header payload length {} does not match encoded field sizes {}",
            variable.len(),
            key_id_len + profile_id_len + content_type_len + wrapped_key_len
        )));
    }

    let key_id_end = key_id_len;
    let profile_id_end = key_id_end + profile_id_len;
    let content_type_end = profile_id_end + content_type_len;
    let wrapped_key_end = content_type_end + wrapped_key_len;

    let key_id = std::str::from_utf8(&variable[..key_id_end]).map_err(|error| {
        CryptoError::InvalidObject(format!("key_id is not valid UTF-8: {error}"))
    })?;
    let profile_id =
        std::str::from_utf8(&variable[key_id_end..profile_id_end]).map_err(|error| {
            CryptoError::InvalidObject(format!("profile_id is not valid UTF-8: {error}"))
        })?;
    let logical_content_type = if content_type_len == 0 {
        None
    } else {
        Some(
            std::str::from_utf8(&variable[profile_id_end..content_type_end])
                .map_err(|error| {
                    CryptoError::InvalidObject(format!(
                        "logical_content_type is not valid UTF-8: {error}"
                    ))
                })?
                .trim()
                .to_string(),
        )
    };
    let wrapped_data_key = variable[content_type_end..wrapped_key_end].to_vec();
    if wrapped_data_key.len() < AEAD_TAG_LEN {
        return Err(CryptoError::InvalidObject(
            "wrapped data key is too short".to_string(),
        ));
    }

    let mut header = Vec::with_capacity(header_len as usize);
    header.extend_from_slice(fixed.as_ref());
    header.extend_from_slice(variable.as_ref());
    let metadata = EncryptRequest {
        profile_id: profile_id.to_string(),
        key_id: key_id.to_string(),
        algorithm_preference: match algorithm {
            RuntimeAlgorithm::Aes256Gcm => AlgorithmPreference::Aes256Gcm,
            RuntimeAlgorithm::ChaCha20Poly1305 => AlgorithmPreference::ChaCha20Poly1305,
        },
        chunk_plaintext_bytes,
        plaintext_size,
        logical_content_type,
    }
    .planned_metadata()?;

    Ok(ParsedEnvelopeHeader {
        metadata,
        key_wrap_nonce,
        chunk_nonce_prefix,
        wrapped_data_key: Bytes::from(wrapped_data_key),
        header_bytes: Bytes::from(header),
    })
}

/// 尝试读取一个网盘对象头的加密元数据。
///
/// 读对象流的前缀（固定头 50 字节 + 变量段），**不消费整个流**，因此可用于
/// 索引就地重建（R12）：判断对象是否加密并取得 `EncryptedObjectMetadata`，
/// 而无需下载完整对象。若对象不带 `CCBGENC1` 头（未加密），返回 `Ok(None)`。
///
/// 流由调用方按值移入（`ObjectBody::into_stream`）；本函数读取所需字节后即返回，
/// 剩余流随游标一同丢弃（调用方无法继续读取该流）。
pub async fn try_read_encrypted_object_metadata(
    stream: ObjectBodyStream,
) -> Result<Option<EncryptedObjectMetadata>, CryptoError> {
    let mut cursor = StreamCursor::new(stream);
    match read_envelope_header(&mut cursor).await {
        Ok(header) => Ok(Some(header.metadata)),
        Err(CryptoError::MissingEnvelopeMagic) => Ok(None),
        Err(error) => Err(error),
    }
}

fn chunk_nonce(prefix: [u8; CHUNK_NONCE_PREFIX_LEN], index: u64) -> [u8; NONCE_LEN] {
    let mut nonce = [0u8; NONCE_LEN];
    nonce[..CHUNK_NONCE_PREFIX_LEN].copy_from_slice(&prefix);
    nonce[CHUNK_NONCE_PREFIX_LEN..].copy_from_slice(&index.to_be_bytes());
    nonce
}

enum CipherInstance {
    Aes256Gcm(Aes256Gcm),
    ChaCha20Poly1305(ChaCha20Poly1305),
}

impl CipherInstance {
    fn new(algorithm: RuntimeAlgorithm, key: &[u8; DATA_KEY_LEN]) -> Result<Self, CryptoError> {
        match algorithm {
            RuntimeAlgorithm::Aes256Gcm => Ok(Self::Aes256Gcm(
                Aes256Gcm::new_from_slice(key).map_err(|error| {
                    CryptoError::InvalidRequest(format!(
                        "failed to construct AES-256-GCM cipher: {error}"
                    ))
                })?,
            )),
            RuntimeAlgorithm::ChaCha20Poly1305 => Ok(Self::ChaCha20Poly1305(
                ChaCha20Poly1305::new_from_slice(key).map_err(|error| {
                    CryptoError::InvalidRequest(format!(
                        "failed to construct ChaCha20-Poly1305 cipher: {error}"
                    ))
                })?,
            )),
        }
    }

    fn encrypt(
        &self,
        nonce: &[u8; NONCE_LEN],
        aad: &[u8],
        plaintext: &[u8],
        label: &str,
    ) -> Result<Vec<u8>, CryptoError> {
        let mut buffer = plaintext.to_vec();
        let nonce = GenericArray::clone_from_slice(nonce);
        let tag =
            match self {
                Self::Aes256Gcm(cipher) => cipher
                    .encrypt_in_place_detached(&nonce, aad, &mut buffer)
                    .map_err(|error| CryptoError::KeyWrap(format!("{label} failed: {error}")))?,
                Self::ChaCha20Poly1305(cipher) => cipher
                    .encrypt_in_place_detached(&nonce, aad, &mut buffer)
                    .map_err(|error| CryptoError::KeyWrap(format!("{label} failed: {error}")))?,
            };
        buffer.extend_from_slice(tag.as_slice());
        Ok(buffer)
    }

    fn decrypt(
        &self,
        nonce: &[u8; NONCE_LEN],
        aad: &[u8],
        ciphertext: &[u8],
        label: &str,
    ) -> Result<Vec<u8>, CryptoError> {
        if ciphertext.len() < AEAD_TAG_LEN {
            return Err(CryptoError::InvalidObject(format!(
                "{label} is shorter than the authentication tag"
            )));
        }
        let split_at = ciphertext.len() - AEAD_TAG_LEN;
        let mut buffer = ciphertext[..split_at].to_vec();
        let tag = GenericArray::clone_from_slice(&ciphertext[split_at..]);
        let nonce = GenericArray::clone_from_slice(nonce);
        match self {
            Self::Aes256Gcm(cipher) => cipher
                .decrypt_in_place_detached(&nonce, aad, &mut buffer, &tag)
                .map_err(|error| CryptoError::KeyUnwrap(format!("{label} failed: {error}")))?,
            Self::ChaCha20Poly1305(cipher) => cipher
                .decrypt_in_place_detached(&nonce, aad, &mut buffer, &tag)
                .map_err(|error| CryptoError::KeyUnwrap(format!("{label} failed: {error}")))?,
        }
        Ok(buffer)
    }
}

struct PlaintextChunker {
    inner: ObjectBodyStream,
    pending: BytesMut,
}

impl PlaintextChunker {
    fn new(inner: ObjectBodyStream) -> Self {
        Self {
            inner,
            pending: BytesMut::new(),
        }
    }

    async fn next_chunk(&mut self, max_len: usize) -> Result<Option<Vec<u8>>, BlobError> {
        if max_len == 0 {
            return Err(BlobError::BodyStream(
                "plaintext chunk size must be greater than zero".to_string(),
            ));
        }

        loop {
            if self.pending.len() >= max_len {
                return Ok(Some(self.pending.split_to(max_len).to_vec()));
            }

            match self.inner.next().await {
                Some(Ok(bytes)) => self.pending.extend_from_slice(bytes.as_ref()),
                Some(Err(error)) => return Err(error),
                None => {
                    if self.pending.is_empty() {
                        return Ok(None);
                    }
                    let final_chunk = self.pending.split().to_vec();
                    return Ok(Some(final_chunk));
                }
            }
        }
    }
}

struct StreamCursor {
    inner: ObjectBodyStream,
    pending: BytesMut,
}

impl StreamCursor {
    fn new(inner: ObjectBodyStream) -> Self {
        Self {
            inner,
            pending: BytesMut::new(),
        }
    }

    async fn read_exact(&mut self, len: usize) -> Result<Bytes, CryptoError> {
        while self.pending.len() < len {
            match self.inner.next().await {
                Some(Ok(bytes)) => self.pending.extend_from_slice(bytes.as_ref()),
                Some(Err(error)) => return Err(CryptoError::BodyStream(error.to_string())),
                None => {
                    return Err(CryptoError::UnexpectedEof {
                        wanted: len,
                        read: self.pending.len(),
                    });
                }
            }
        }
        Ok(self.pending.split_to(len).freeze())
    }

    async fn ensure_eof(&mut self) -> Result<(), CryptoError> {
        if !self.pending.is_empty() {
            return Err(CryptoError::InvalidObject(
                "trailing encrypted bytes remain after plaintext completed".to_string(),
            ));
        }
        while let Some(item) = self.inner.next().await {
            let bytes = item.map_err(|error| CryptoError::BodyStream(error.to_string()))?;
            if !bytes.is_empty() {
                return Err(CryptoError::InvalidObject(
                    "trailing encrypted bytes remain after plaintext completed".to_string(),
                ));
            }
        }
        Ok(())
    }
}

struct EncryptStreamState {
    header: Option<Bytes>,
    header_aad: Bytes,
    chunker: PlaintextChunker,
    cipher: CipherInstance,
    chunk_plaintext_bytes: usize,
    chunk_nonce_prefix: [u8; CHUNK_NONCE_PREFIX_LEN],
    next_chunk_index: u64,
    expected_plaintext_size: u64,
    consumed_plaintext: u64,
    terminal_error: Option<String>,
    terminated: bool,
}

struct DecryptStreamState {
    cursor: StreamCursor,
    cipher: CipherInstance,
    header_aad: Bytes,
    chunk_nonce_prefix: [u8; CHUNK_NONCE_PREFIX_LEN],
    next_chunk_index: u64,
    remaining_plaintext_bytes: u64,
}

#[cfg(test)]
mod tests {
    use blob_core::{BlobError, ObjectBody};
    use bytes::{Bytes, BytesMut};
    use futures_util::stream;

    use super::{
        AlgorithmPreference, CryptoError, EncryptRequest, STORED_ENCRYPTED_CONTENT_TYPE,
        encrypt_upload, prepare_decrypt_download, validate_encrypt_request,
    };

    #[tokio::test]
    async fn encrypted_upload_round_trips_through_streaming_download() {
        let request = EncryptRequest {
            profile_id: "router-default".to_string(),
            key_id: "kek-2026-01".to_string(),
            algorithm_preference: AlgorithmPreference::ChaCha20Poly1305,
            chunk_plaintext_bytes: 5,
            plaintext_size: 19,
            logical_content_type: Some("text/plain".to_string()),
        };
        let plaintext = b"hello streaming enc".to_vec();
        let upload = encrypt_upload(
            ObjectBody::from_stream(stream::iter([
                Ok(Bytes::from_static(b"hello ")),
                Ok(Bytes::from_static(b"streaming ")),
                Ok(Bytes::from_static(b"enc")),
            ])),
            request,
            [0x22; 32],
        )
        .expect("encryption should succeed");
        assert_eq!(
            upload.metadata.logical_content_type.as_deref(),
            Some("text/plain")
        );
        assert!(upload.metadata.stored_size > plaintext.len() as u64);

        let encrypted = upload
            .body
            .collect()
            .await
            .expect("encrypted body should collect");
        assert_ne!(encrypted.as_ref(), plaintext.as_slice());
        assert!(encrypted.starts_with(b"CCBGENC1"));
        assert_eq!(
            STORED_ENCRYPTED_CONTENT_TYPE,
            "application/vnd.ccbg.encrypted"
        );

        let prepared = prepare_decrypt_download(encrypted.into(), [0x22; 32])
            .await
            .expect("decryption should prepare");
        let decrypted = prepared
            .body
            .collect()
            .await
            .expect("decrypted body should collect");
        assert_eq!(decrypted.as_ref(), plaintext.as_slice());
        assert_eq!(
            prepared.metadata.logical_content_type.as_deref(),
            Some("text/plain")
        );
        assert_eq!(prepared.metadata.plaintext_size, plaintext.len() as u64);
    }

    // === Error case tests for validate_encrypt_request ===

    #[test]
    fn validate_encrypt_request_rejects_empty_profile_id() {
        let request = EncryptRequest {
            profile_id: "".to_string(),
            key_id: "key".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: 100,
            logical_content_type: None,
        };
        let err = validate_encrypt_request(&request).unwrap_err();
        assert!(matches!(err, CryptoError::InvalidRequest(msg) if msg.contains("profile_id")));
    }

    #[test]
    fn validate_encrypt_request_rejects_whitespace_only_profile_id() {
        let request = EncryptRequest {
            profile_id: "   ".to_string(),
            key_id: "key".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: 100,
            logical_content_type: None,
        };
        let err = validate_encrypt_request(&request).unwrap_err();
        assert!(matches!(err, CryptoError::InvalidRequest(msg) if msg.contains("profile_id")));
    }

    #[test]
    fn validate_encrypt_request_rejects_empty_key_id() {
        let request = EncryptRequest {
            profile_id: "profile".to_string(),
            key_id: "".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: 100,
            logical_content_type: None,
        };
        let err = validate_encrypt_request(&request).unwrap_err();
        assert!(matches!(err, CryptoError::InvalidRequest(msg) if msg.contains("key_id")));
    }

    #[test]
    fn validate_encrypt_request_rejects_zero_chunk_size() {
        let request = EncryptRequest {
            profile_id: "profile".to_string(),
            key_id: "key".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 0,
            plaintext_size: 100,
            logical_content_type: None,
        };
        let err = validate_encrypt_request(&request).unwrap_err();
        assert!(
            matches!(err, CryptoError::InvalidRequest(msg) if msg.contains("chunk_plaintext_bytes"))
        );
    }

    #[test]
    fn validate_encrypt_request_rejects_oversized_chunk() {
        let request = EncryptRequest {
            profile_id: "profile".to_string(),
            key_id: "key".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: u32::MAX as u64 + 1,
            plaintext_size: 100,
            logical_content_type: None,
        };
        let err = validate_encrypt_request(&request).unwrap_err();
        assert!(matches!(err, CryptoError::InvalidRequest(msg) if msg.contains("u32::MAX")));
    }

    #[test]
    fn validate_encrypt_request_rejects_oversized_profile_id() {
        let request = EncryptRequest {
            profile_id: "a".repeat(u16::MAX as usize + 1),
            key_id: "key".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: 100,
            logical_content_type: None,
        };
        let err = validate_encrypt_request(&request).unwrap_err();
        assert!(matches!(err, CryptoError::InvalidRequest(msg) if msg.contains("profile_id")));
    }

    #[test]
    fn validate_encrypt_request_rejects_oversized_key_id() {
        let request = EncryptRequest {
            profile_id: "profile".to_string(),
            key_id: "k".repeat(u16::MAX as usize + 1),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: 100,
            logical_content_type: None,
        };
        let err = validate_encrypt_request(&request).unwrap_err();
        assert!(matches!(err, CryptoError::InvalidRequest(msg) if msg.contains("key_id")));
    }

    #[test]
    fn validate_encrypt_request_rejects_oversized_content_type() {
        let request = EncryptRequest {
            profile_id: "profile".to_string(),
            key_id: "key".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: 100,
            logical_content_type: Some("x".repeat(u16::MAX as usize + 1)),
        };
        let err = validate_encrypt_request(&request).unwrap_err();
        assert!(
            matches!(err, CryptoError::InvalidRequest(msg) if msg.contains("logical_content_type"))
        );
    }

    // === Round-trip edge cases ===

    #[tokio::test]
    async fn encrypt_rejects_short_plaintext() {
        let request = EncryptRequest {
            profile_id: "profile".to_string(),
            key_id: "key".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: 10,
            logical_content_type: None,
        };
        let upload = encrypt_upload(
            ObjectBody::from_bytes(Bytes::from_static(b"hello")),
            request,
            [0x22; 32],
        )
        .expect("encryption should initialize");
        let result = upload.body.collect().await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn encrypt_rejects_long_plaintext() {
        let request = EncryptRequest {
            profile_id: "profile".to_string(),
            key_id: "key".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: 5,
            logical_content_type: None,
        };
        let upload = encrypt_upload(
            ObjectBody::from_bytes(Bytes::from_static(b"hello world")),
            request,
            [0x22; 32],
        )
        .expect("encryption should initialize");
        let result = upload.body.collect().await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn encrypt_rejects_nonempty_zero_size() {
        let request = EncryptRequest {
            profile_id: "profile".to_string(),
            key_id: "key".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: 0,
            logical_content_type: None,
        };
        let upload = encrypt_upload(
            ObjectBody::from_bytes(Bytes::from_static(b"x")),
            request,
            [0x22; 32],
        )
        .expect("encryption should initialize");
        let result = upload.body.collect().await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn encrypt_validates_fragmented_stream_size() {
        let request_11 = EncryptRequest {
            profile_id: "profile".to_string(),
            key_id: "key".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: 10,
            logical_content_type: None,
        };
        let upload_11 = encrypt_upload(
            ObjectBody::from_stream(stream::iter([
                Ok(Bytes::from_static(b"hello ")),
                Ok(Bytes::from_static(b"world")),
            ])),
            request_11,
            [0x22; 32],
        )
        .expect("encryption should initialize");
        let result_11 = upload_11.body.collect().await;
        assert!(result_11.is_err());

        let request_9 = EncryptRequest {
            profile_id: "profile".to_string(),
            key_id: "key".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: 10,
            logical_content_type: None,
        };
        let upload_9 = encrypt_upload(
            ObjectBody::from_stream(stream::iter([
                Ok(Bytes::from_static(b"hello")),
                Ok(Bytes::from_static(b"wor")),
            ])),
            request_9,
            [0x22; 32],
        )
        .expect("encryption should initialize");
        let result_9 = upload_9.body.collect().await;
        assert!(result_9.is_err());
    }

    #[tokio::test]
    async fn encrypt_propagates_source_error() {
        let request = EncryptRequest {
            profile_id: "profile".to_string(),
            key_id: "key".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: 6,
            logical_content_type: None,
        };
        let source_stream = stream::iter([
            Ok(Bytes::from_static(b"hello")),
            Err(BlobError::BodyStream("boom".to_string())),
        ]);
        let upload = encrypt_upload(ObjectBody::from_stream(source_stream), request, [0x22; 32])
            .expect("encryption should initialize");
        let result = upload.body.collect().await;
        assert!(result.is_err());
        let error_message = format!("{:?}", result.unwrap_err());
        assert!(error_message.contains("boom"));
    }

    #[tokio::test]
    async fn encrypt_terminal_length_error_emitted_exactly_once() {
        use futures_util::StreamExt;
        let request = EncryptRequest {
            profile_id: "profile".to_string(),
            key_id: "key".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: 10,
            logical_content_type: None,
        };
        // Plaintext shorter than declared size -> terminal error at EOF.
        let upload = encrypt_upload(
            ObjectBody::from_stream(stream::iter([Ok(Bytes::from_static(b"hello"))])),
            request,
            [0x22; 32],
        )
        .expect("encryption should initialize");
        let mut items = upload.body.into_stream();
        let mut error_count = 0usize;
        let mut observed = 0usize;
        while observed < 64 {
            match items.next().await {
                Some(Err(_)) => error_count += 1,
                Some(Ok(_)) => {}
                None => break,
            }
            observed += 1;
        }
        assert_eq!(
            error_count, 1,
            "terminal error must be emitted exactly once"
        );
    }

    #[tokio::test]
    async fn encrypt_source_error_emitted_exactly_once() {
        use futures_util::StreamExt;
        let request = EncryptRequest {
            profile_id: "profile".to_string(),
            key_id: "key".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: 6,
            logical_content_type: None,
        };
        let source_stream = stream::iter([
            Ok(Bytes::from_static(b"hello")),
            Err(BlobError::BodyStream("boom".to_string())),
        ]);
        let upload = encrypt_upload(ObjectBody::from_stream(source_stream), request, [0x22; 32])
            .expect("encryption should initialize");
        let mut items = upload.body.into_stream();
        let mut error_count = 0usize;
        let mut observed = 0usize;
        while observed < 64 {
            match items.next().await {
                Some(Err(_)) => error_count += 1,
                Some(Ok(_)) => {}
                None => break,
            }
            observed += 1;
        }
        assert_eq!(error_count, 1, "source error must be emitted exactly once");
    }

    #[tokio::test]
    async fn encrypt_exact_size_roundtrip() {
        let plaintext = b"exact match";
        let request = EncryptRequest {
            profile_id: "profile".to_string(),
            key_id: "key".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: plaintext.len() as u64,
            logical_content_type: None,
        };
        let upload = encrypt_upload(
            ObjectBody::from_bytes(Bytes::from_static(plaintext)),
            request,
            [0x22; 32],
        )
        .expect("encryption should initialize");
        let encrypted = upload.body.collect().await.expect("collect");
        let prepared = prepare_decrypt_download(encrypted.into(), [0x22; 32])
            .await
            .expect("prepare");
        let decrypted = prepared.body.collect().await.expect("collect");
        assert_eq!(decrypted.as_ref(), plaintext);
    }

    #[tokio::test]
    async fn encrypt_zero_size_roundtrip() {
        let request = EncryptRequest {
            profile_id: "profile".to_string(),
            key_id: "key".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: 0,
            logical_content_type: None,
        };
        let upload = encrypt_upload(
            ObjectBody::from_stream(stream::iter(std::iter::empty::<Result<Bytes, BlobError>>())),
            request,
            [0x22; 32],
        )
        .expect("encryption should initialize");
        let encrypted = upload.body.collect().await.expect("collect");
        let prepared = prepare_decrypt_download(encrypted.into(), [0x22; 32])
            .await
            .expect("prepare");
        let decrypted = prepared.body.collect().await.expect("collect");
        assert!(decrypted.is_empty());
    }

    #[tokio::test]
    async fn encrypt_roundtrip_zero_size_object() {
        let request = EncryptRequest {
            profile_id: "profile".to_string(),
            key_id: "key".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: 0,
            logical_content_type: None,
        };
        let upload = encrypt_upload(
            ObjectBody::from_stream(futures_util::stream::empty()),
            request,
            [0x22; 32],
        )
        .expect("encryption should succeed");
        assert_eq!(upload.metadata.plaintext_size, 0);

        let encrypted = upload.body.collect().await.expect("collect");
        let prepared = prepare_decrypt_download(encrypted.into(), [0x22; 32])
            .await
            .expect("prepare");
        let decrypted = prepared.body.collect().await.expect("collect");
        assert_eq!(decrypted.as_ref(), b"");
    }

    #[tokio::test]
    async fn encrypt_roundtrip_aes_algorithm() {
        let plaintext = b"test data for AES algorithm roundtrip";
        let request = EncryptRequest {
            profile_id: "p".to_string(),
            key_id: "k".to_string(),
            algorithm_preference: AlgorithmPreference::Aes256Gcm,
            chunk_plaintext_bytes: 1024,
            plaintext_size: plaintext.len() as u64,
            logical_content_type: None,
        };
        let upload = encrypt_upload(
            ObjectBody::from_bytes(Bytes::from_static(plaintext)),
            request,
            [0x33; 32],
        )
        .expect("aes encrypt");
        let encrypted = upload.body.collect().await.expect("collect");
        assert!(encrypted.starts_with(b"CCBGENC1"));
        let prepared = prepare_decrypt_download(encrypted.into(), [0x33; 32])
            .await
            .expect("prepare");
        let decrypted = prepared.body.collect().await.expect("collect");
        assert_eq!(decrypted.as_ref(), plaintext);
    }

    #[tokio::test]
    async fn encrypt_roundtrip_chacha_algorithm() {
        let plaintext = b"test data for ChaCha algorithm roundtrip";
        let request = EncryptRequest {
            profile_id: "p".to_string(),
            key_id: "k".to_string(),
            algorithm_preference: AlgorithmPreference::ChaCha20Poly1305,
            chunk_plaintext_bytes: 1024,
            plaintext_size: plaintext.len() as u64,
            logical_content_type: None,
        };
        let upload = encrypt_upload(
            ObjectBody::from_bytes(Bytes::from_static(plaintext)),
            request,
            [0x44; 32],
        )
        .expect("chacha encrypt");
        let encrypted = upload.body.collect().await.expect("collect");
        assert!(encrypted.starts_with(b"CCBGENC1"));
        let prepared = prepare_decrypt_download(encrypted.into(), [0x44; 32])
            .await
            .expect("prepare");
        let decrypted = prepared.body.collect().await.expect("collect");
        assert_eq!(decrypted.as_ref(), plaintext);
    }

    #[tokio::test]
    async fn single_byte_object_roundtrip() {
        let plaintext = b"X";
        let request = EncryptRequest {
            profile_id: "p".to_string(),
            key_id: "k".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: 1,
            logical_content_type: None,
        };
        let upload = encrypt_upload(
            ObjectBody::from_bytes(Bytes::from_static(plaintext)),
            request,
            [0x55; 32],
        )
        .expect("encrypt");
        let encrypted = upload.body.collect().await.expect("collect");
        let prepared = prepare_decrypt_download(encrypted.into(), [0x55; 32])
            .await
            .expect("prepare");
        let decrypted = prepared.body.collect().await.expect("collect");
        assert_eq!(decrypted.as_ref(), plaintext);
    }

    #[tokio::test]
    async fn multiple_chunks_roundtrip() {
        let plaintext = b"hello multi chunk world!";
        let request = EncryptRequest {
            profile_id: "p".to_string(),
            key_id: "k".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 5,
            plaintext_size: plaintext.len() as u64,
            logical_content_type: None,
        };
        let upload = encrypt_upload(
            ObjectBody::from_bytes(Bytes::from_static(plaintext)),
            request,
            [0x66; 32],
        )
        .expect("encrypt");
        let encrypted = upload.body.collect().await.expect("collect");
        let prepared = prepare_decrypt_download(encrypted.into(), [0x66; 32])
            .await
            .expect("prepare");
        let decrypted = prepared.body.collect().await.expect("collect");
        assert_eq!(decrypted.as_ref(), plaintext);
    }

    #[tokio::test]
    async fn large_object_with_small_chunks_roundtrip() {
        let plaintext = vec![0xAB; 8192];
        let request = EncryptRequest {
            profile_id: "p".to_string(),
            key_id: "k".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 512,
            plaintext_size: plaintext.len() as u64,
            logical_content_type: None,
        };
        let upload = encrypt_upload(
            ObjectBody::from_bytes(Bytes::from(plaintext.clone())),
            request,
            [0x77; 32],
        )
        .expect("encrypt");
        let encrypted = upload.body.collect().await.expect("collect");
        let prepared = prepare_decrypt_download(encrypted.into(), [0x77; 32])
            .await
            .expect("prepare");
        let decrypted = prepared.body.collect().await.expect("collect");
        assert_eq!(decrypted.as_ref(), plaintext.as_slice());
    }

    #[tokio::test]
    async fn large_object_single_chunk_roundtrip() {
        let plaintext = vec![0xCD; 4096];
        let request = EncryptRequest {
            profile_id: "p".to_string(),
            key_id: "k".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: u32::MAX as u64,
            plaintext_size: plaintext.len() as u64,
            logical_content_type: None,
        };
        let upload = encrypt_upload(
            ObjectBody::from_bytes(Bytes::from(plaintext.clone())),
            request,
            [0x88; 32],
        )
        .expect("encrypt");
        let encrypted = upload.body.collect().await.expect("collect");
        let prepared = prepare_decrypt_download(encrypted.into(), [0x88; 32])
            .await
            .expect("prepare");
        let decrypted = prepared.body.collect().await.expect("collect");
        assert_eq!(decrypted.as_ref(), plaintext.as_slice());
    }

    // === Wrong key detection ===

    #[tokio::test]
    async fn wrong_key_fails_decryption() {
        let request = EncryptRequest {
            profile_id: "p".to_string(),
            key_id: "k".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: b"wrong key test data".len() as u64,
            logical_content_type: None,
        };
        let upload = encrypt_upload(
            ObjectBody::from_bytes(Bytes::from_static(b"wrong key test data")),
            request,
            [0xAA; 32],
        )
        .expect("encrypt");
        let encrypted = upload.body.collect().await.expect("collect");

        let result = prepare_decrypt_download(encrypted.into(), [0xBB; 32]).await;
        assert!(result.is_err());
    }

    // === Tampered ciphertext detection ===

    #[tokio::test]
    async fn tampered_ciphertext_fails_decryption() {
        let request = EncryptRequest {
            profile_id: "p".to_string(),
            key_id: "k".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: b"tamper detection test data".len() as u64,
            logical_content_type: None,
        };
        let upload = encrypt_upload(
            ObjectBody::from_bytes(Bytes::from_static(b"tamper detection test data")),
            request,
            [0x88; 32],
        )
        .expect("encrypt");
        let encrypted = upload.body.collect().await.expect("collect");
        let mut buf = BytesMut::from(encrypted.as_ref());

        // Flip a bit in the ciphertext (after the header)
        if buf.len() > 60 {
            buf[60] ^= 0xFF;
        }

        let result =
            prepare_decrypt_download(ObjectBody::from_bytes(buf.freeze()), [0x88; 32]).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn tampered_header_fails_decryption() {
        let request = EncryptRequest {
            profile_id: "p".to_string(),
            key_id: "k".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: b"header tamper test".len() as u64,
            logical_content_type: None,
        };
        let upload = encrypt_upload(
            ObjectBody::from_bytes(Bytes::from_static(b"header tamper test")),
            request,
            [0x99; 32],
        )
        .expect("encrypt");
        let encrypted = upload.body.collect().await.expect("collect");
        let mut buf = BytesMut::from(encrypted.as_ref());

        // Flip a bit in the header (magic bytes)
        buf[0] ^= 0xFF;

        let result =
            prepare_decrypt_download(ObjectBody::from_bytes(buf.freeze()), [0x99; 32]).await;
        assert!(result.is_err());
    }

    // === Malformed envelope header tests ===

    #[tokio::test]
    async fn truncated_header_fails() {
        let request = EncryptRequest {
            profile_id: "p".to_string(),
            key_id: "k".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: b"header truncation test".len() as u64,
            logical_content_type: None,
        };
        let upload = encrypt_upload(
            ObjectBody::from_bytes(Bytes::from_static(b"header truncation test")),
            request,
            [0xAA; 32],
        )
        .expect("encrypt");
        let encrypted = upload.body.collect().await.expect("collect");

        // Truncate the header to less than ENVELOPE_FIXED_HEADER_LEN (50)
        let truncated = Bytes::copy_from_slice(&encrypted[..30]);

        let result = prepare_decrypt_download(ObjectBody::from_bytes(truncated), [0xBB; 32]).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn wrong_magic_fails() {
        let request = EncryptRequest {
            profile_id: "p".to_string(),
            key_id: "k".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: b"magic test".len() as u64,
            logical_content_type: None,
        };
        let upload = encrypt_upload(
            ObjectBody::from_bytes(Bytes::from_static(b"magic test")),
            request,
            [0xCC; 32],
        )
        .expect("encrypt");
        let encrypted = upload.body.collect().await.expect("collect");
        let mut buf = BytesMut::from(encrypted.as_ref());

        // Overwrite magic bytes
        buf[0..8].copy_from_slice(b"BADMAGIC");

        let result =
            prepare_decrypt_download(ObjectBody::from_bytes(buf.freeze()), [0xCC; 32]).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn small_header_length_fails() {
        let request = EncryptRequest {
            profile_id: "p".to_string(),
            key_id: "k".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: b"small header test".len() as u64,
            logical_content_type: None,
        };
        let upload = encrypt_upload(
            ObjectBody::from_bytes(Bytes::from_static(b"small header test")),
            request,
            [0xDD; 32],
        )
        .expect("encrypt");
        let encrypted = upload.body.collect().await.expect("collect");
        let mut buf = BytesMut::from(encrypted.as_ref());

        // Set header length to a value smaller than ENVELOPE_FIXED_HEADER_LEN
        buf[8..12].copy_from_slice(&40u32.to_be_bytes());

        let result =
            prepare_decrypt_download(ObjectBody::from_bytes(buf.freeze()), [0xDD; 32]).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn zero_header_length_fails() {
        let request = EncryptRequest {
            profile_id: "p".to_string(),
            key_id: "k".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: b"zero header test".len() as u64,
            logical_content_type: None,
        };
        let upload = encrypt_upload(
            ObjectBody::from_bytes(Bytes::from_static(b"zero header test")),
            request,
            [0xEE; 32],
        )
        .expect("encrypt");
        let encrypted = upload.body.collect().await.expect("collect");
        let mut buf = BytesMut::from(encrypted.as_ref());

        // Set header length to 0 (magic intact, corrupt length field)
        buf[8..12].copy_from_slice(&0u32.to_be_bytes());

        let result =
            prepare_decrypt_download(ObjectBody::from_bytes(buf.freeze()), [0xEE; 32]).await;
        assert!(matches!(
            result,
            Err(CryptoError::InvalidEnvelopeHeaderLength { header_len: 0 })
        ));
    }

    #[tokio::test]
    async fn huge_header_length_fails_fast() {
        let request = EncryptRequest {
            profile_id: "p".to_string(),
            key_id: "k".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: b"huge header test".len() as u64,
            logical_content_type: None,
        };
        let upload = encrypt_upload(
            ObjectBody::from_bytes(Bytes::from_static(b"huge header test")),
            request,
            [0xEF; 32],
        )
        .expect("encrypt");
        let encrypted = upload.body.collect().await.expect("collect");
        let mut buf = BytesMut::from(encrypted.as_ref());

        // Set header length to u32::MAX (magic intact): must fail fast, not
        // buffer the whole stream into the pending cursor.
        buf[8..12].copy_from_slice(&u32::MAX.to_be_bytes());

        let result =
            prepare_decrypt_download(ObjectBody::from_bytes(buf.freeze()), [0xEF; 32]).await;
        assert!(matches!(
            result,
            Err(CryptoError::InvalidEnvelopeHeaderLength {
                header_len: u32::MAX
            })
        ));
    }

    #[tokio::test]
    async fn unsupported_algorithm_id_fails() {
        let request = EncryptRequest {
            profile_id: "p".to_string(),
            key_id: "k".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: b"algo id test".len() as u64,
            logical_content_type: None,
        };
        let upload = encrypt_upload(
            ObjectBody::from_bytes(Bytes::from_static(b"algo id test")),
            request,
            [0xEE; 32],
        )
        .expect("encrypt");
        let encrypted = upload.body.collect().await.expect("collect");
        let mut buf = BytesMut::from(encrypted.as_ref());

        // Set algorithm byte to unsupported value
        buf[12] = 0xFF;

        let result =
            prepare_decrypt_download(ObjectBody::from_bytes(buf.freeze()), [0xEE; 32]).await;
        assert!(result.is_err());
    }

    // === Stream truncation tests ===

    #[tokio::test]
    async fn truncated_stream_fails() {
        let plaintext = b"this stream will be truncated mid-way";
        let request = EncryptRequest {
            profile_id: "p".to_string(),
            key_id: "k".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: plaintext.len() as u64,
            logical_content_type: None,
        };
        let upload = encrypt_upload(
            ObjectBody::from_bytes(Bytes::from_static(plaintext)),
            request,
            [0xFF; 32],
        )
        .expect("encrypt");
        let encrypted = upload.body.collect().await.expect("collect");

        // Truncate the encrypted payload
        let truncated = Bytes::copy_from_slice(&encrypted[..encrypted.len() / 2]);

        let result = prepare_decrypt_download(ObjectBody::from_bytes(truncated), [0xFF; 32]).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn garbage_after_encrypted_data_fails() {
        let request = EncryptRequest {
            profile_id: "p".to_string(),
            key_id: "k".to_string(),
            algorithm_preference: AlgorithmPreference::Auto,
            chunk_plaintext_bytes: 1024,
            plaintext_size: b"garbage test data".len() as u64,
            logical_content_type: None,
        };
        let upload = encrypt_upload(
            ObjectBody::from_bytes(Bytes::from_static(b"garbage test data")),
            request,
            [0x77; 32],
        )
        .expect("encrypt");
        let encrypted = upload.body.collect().await.expect("collect");
        let mut buf = BytesMut::from(encrypted.as_ref());

        // Append garbage after the encrypted data
        buf.extend_from_slice(b"GARBAGE");

        let result =
            prepare_decrypt_download(ObjectBody::from_bytes(buf.freeze()), [0x88; 32]).await;
        assert!(result.is_err());
    }

    // === Concurrent round-trips ===

    #[tokio::test]
    async fn concurrent_encryption_roundtrips() {
        let mut handles = Vec::new();
        for i in 0..10 {
            let data = vec![i as u8; 100];
            let kek = [i as u8; 32];
            let handle = tokio::spawn(async move {
                let request = EncryptRequest {
                    profile_id: format!("profile-{i}"),
                    key_id: format!("key-{i}"),
                    algorithm_preference: AlgorithmPreference::Auto,
                    chunk_plaintext_bytes: 32,
                    plaintext_size: data.len() as u64,
                    logical_content_type: None,
                };
                let upload = encrypt_upload(
                    ObjectBody::from_bytes(Bytes::from(data.clone())),
                    request,
                    kek,
                )
                .expect("encrypt");
                let encrypted = upload.body.collect().await.expect("collect");
                let prepared = prepare_decrypt_download(encrypted.into(), kek)
                    .await
                    .expect("prepare");
                let decrypted = prepared.body.collect().await.expect("collect");
                assert_eq!(decrypted.as_ref(), data.as_slice());
            });
            handles.push(handle);
        }

        for handle in handles {
            handle.await.expect("task completed");
        }
    }
}
