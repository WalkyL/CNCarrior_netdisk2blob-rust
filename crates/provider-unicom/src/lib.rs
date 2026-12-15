// SPDX-License-Identifier: LicenseRef-CCBG-Commercial
// Copyright (c) 2026 walky

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use aes::Aes128;
use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use blob_core::{
    BackendCapabilities, BlobBackend, BlobError, BrowserRequestProfile, ContainerInfo,
    CopyObjectRequest, HealthStatus, ListObjectsRequest, MoveObjectRequest, ObjectBody, ObjectInfo,
    ObjectPayload, OutboundIpFamily, PutObjectRequest, PutObjectResult, RenameObjectRequest,
    ServiceHealth, StorageCapacity, StorageScopeHealth, StorageScopeKind,
    StreamFirstProgressObserver, TokenPair, TokenSource,
};
use bytes::{Bytes, BytesMut};
use cbc::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use futures_util::StreamExt;
use md5::{Digest, Md5};
use reqwest::{
    Method, Response, StatusCode,
    header::{ACCEPT, CONTENT_TYPE, COOKIE, HeaderName, HeaderValue, ORIGIN, REFERER, USER_AGENT},
    multipart::{Form, Part},
};
use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::{Map, Value, json};
use tokio::time::sleep;

type Aes128CbcEncryptor = cbc::Encryptor<Aes128>;
type Aes128CbcDecryptor = cbc::Decryptor<Aes128>;

const UNICOM_AES_IV: &str = "wNSOYIB1k1DjY5lA";
const UNICOM_ROOT_CONTAINER: &str = "root";
const UNICOM_FAMILY_CONTAINER: &str = "family";
const QUERY_ALL_FILES_OPERATION: &str = "QueryAllFiles";
const APP_QUERY_USER_OPERATION: &str = "AppQueryUser";
const QUERY_FAMILY_GROUPS_OPERATION: &str = "QueryFamilyGroups";
const GET_DOWNLOAD_URL_OPERATION: &str = "GetDownloadUrl";
const GET_DOWNLOAD_URL_V2_OPERATION: &str = "GetDownloadUrlV2";
const GET_DOWNLOAD_URL_V3_OPERATION: &str = "GetDownloadUrlV3";
const DOWNLOAD_URL_OPERATIONS: [&str; 3] = [
    GET_DOWNLOAD_URL_OPERATION,
    GET_DOWNLOAD_URL_V2_OPERATION,
    GET_DOWNLOAD_URL_V3_OPERATION,
];
const QUERY_ALL_FILES_ROOT_DIRECTORY_ID: &str = "0";
const DEFAULT_QUERY_ALL_FILES_PAGE_SIZE: usize = 200;
const DEFAULT_UNICOM_UPLOAD_URL: &str = "https://bjupload.pan.wo.cn:32443/openapi/client/upload2C";
const DEFAULT_UNICOM_UPLOAD_CHUNK_SIZE_BYTES: u64 = 8 * 1024 * 1024;
const DEFAULT_UNICOM_UPLOAD_CHANNEL: &str = "wocloud";
const DEFAULT_UNICOM_UPLOAD_FILE_FIELD_NAME: &str = "file";
const DEFAULT_UNICOM_UPLOAD_CHUNK_MAX_ATTEMPTS: u32 = 3;
const DEFAULT_UNICOM_UPLOAD_CHUNK_RETRY_DELAY_MS: u64 = 25;
const UNICOM_NATIVE_CAPABILITY_SCHEMA_VERSION: u32 = 1;
#[allow(dead_code)]
const NATIVE_CAPABILITY_CREATE_DIRECTORY: &str = "create_directory";
const NATIVE_CAPABILITY_DELETE_FILE: &str = "delete_file";
const NATIVE_CAPABILITY_RENAME_FILE_OR_DIRECTORY: &str = "rename_file_or_directory";
const NATIVE_CAPABILITY_COPY_FILE: &str = "copy_file";
const NATIVE_CAPABILITY_MOVE_FILE: &str = "move_file";
const DEFAULT_UNICOM_NATIVE_CAPABILITY_CATALOG_JSON: &str =
    include_str!("../../../config/provider-capabilities/unicom-native.json");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnicomConfig {
    pub base_url: String,
    pub token_source: TokenSource,
    pub outbound_ip_family: OutboundIpFamily,
    pub cookie_header: Option<String>,
    pub user_agent: String,
    pub browser_profile: Option<BrowserRequestProfile>,
    pub request_timeout_secs: u64,
    pub request_origin: Option<String>,
    pub request_referer: Option<String>,
    pub request_header_client_id: String,
    pub request_header_app_version: String,
    pub dispatcher_client_id: String,
    pub dispatcher_channel: String,
    pub dispatcher_secret: String,
    /// Optional refresh-token source for the api-user AppRefreshToken flow.
    /// When set, a data-plane dispatch that fails with a refreshable RSP_CODE
    /// (see `refresh_on_rsp_codes`) triggers one auto-refresh and a single retry.
    #[serde(default)]
    pub refresh_token: Option<TokenSource>,
    /// Client id used for the AppRefreshToken api-user call. Defaults to the
    /// wopan SDK default `1001000021` when unset.
    #[serde(default)]
    pub refresh_client_id: Option<String>,
    /// Client secret used to encrypt the AppRefreshToken param and decrypt the
    /// response (api-user AES key). Defaults to the wopan SDK default
    /// `XFmi9GS2hzk98jGX` when unset.
    #[serde(default)]
    pub refresh_client_secret: Option<String>,
    /// Comma-separated RSP_CODE values that trigger an auto-refresh before a
    /// single retry. Defaults to `9999,1001`.
    #[serde(default)]
    pub refresh_on_rsp_codes: Option<String>,
    pub health_probe_operation: String,
    pub health_probe_style: String,
    pub health_probe_body_json: String,
    pub family_id: Option<String>,
    pub family_space_type: String,
    pub family_root_directory_id: String,
    pub root_prefix: Option<String>,
    pub upload_url: String,
    pub upload_chunk_size_bytes: u64,
    #[serde(default)]
    pub max_single_upload_bytes: Option<u64>,
    #[serde(default)]
    pub max_single_download_bytes: Option<u64>,
    pub native_capability_catalog_path: Option<String>,
}

pub struct UnicomBlobAdapter {
    config: UnicomConfig,
    client: reqwest::Client,
    native_capabilities: BTreeMap<String, UnicomNativeCapabilitySpec>,
    /// In-memory token pair installed by a successful auto-refresh. Takes
    /// precedence over `config.token_source` so a retry immediately after a
    /// refresh uses the fresh access token even when the backing source is an
    /// inline/static token that cannot be rewritten in place.
    token_cache: Mutex<Option<TokenPair>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuthProbeStyle {
    ApiUserSecret,
    WohomeKey,
    WohomeSecret,
}

#[derive(Debug, Deserialize)]
struct DispatcherEnvelope {
    #[serde(rename = "RSP")]
    rsp: Option<DispatcherResponse>,
}

#[derive(Debug, Deserialize)]
struct DispatcherResponse {
    #[serde(rename = "RSP_CODE")]
    code: Option<String>,
    #[serde(rename = "RSP_DESC")]
    description: Option<String>,
    #[serde(rename = "DATA")]
    data: Option<Value>,
}

#[derive(Debug)]
struct AuthProbeResult {
    rsp_code: String,
    rsp_description: Option<String>,
    user_id: Option<String>,
    real_user_id: Option<String>,
    data_kind: Option<String>,
    data_keys: Vec<String>,
}

#[derive(Debug)]
struct DispatcherCallResult {
    code: String,
    description: Option<String>,
    data: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
struct UnicomNativeCapabilityCatalog {
    schema_version: u32,
    provider: String,
    #[serde(rename = "description", default)]
    _description: Option<String>,
    capabilities: Vec<UnicomNativeCapabilitySpec>,
}

#[derive(Debug, Clone, Deserialize)]
struct UnicomNativeCapabilitySpec {
    id: String,
    dispatcher_operation: String,
    #[serde(default)]
    body_defaults: Map<String, Value>,
    #[serde(rename = "notes", default)]
    _notes: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct QueryAllFilesData {
    #[serde(default)]
    files: Vec<QueryAllFilesEntry>,
    #[serde(rename = "systemDirs", default)]
    _system_dirs: Vec<Value>,
}

#[derive(Debug, Clone, Deserialize)]
struct QueryAllFilesEntry {
    #[serde(deserialize_with = "deserialize_string_like")]
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(rename = "fileName", default)]
    file_name: Option<String>,
    #[serde(rename = "directoryName", default)]
    directory_name: Option<String>,
    #[serde(rename = "type", default)]
    entry_type: Option<u8>,
    #[serde(
        rename = "parentDirectoryId",
        default,
        deserialize_with = "deserialize_optional_string_like"
    )]
    _parent_directory_id: Option<String>,
    #[serde(
        rename = "directoryId",
        default,
        deserialize_with = "deserialize_optional_string_like"
    )]
    _directory_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_u64_like")]
    size: Option<u64>,
    #[serde(
        rename = "fileSize",
        default,
        deserialize_with = "deserialize_optional_u64_like"
    )]
    file_size: Option<u64>,
    #[serde(rename = "createTime", default)]
    create_time: Option<String>,
    #[serde(rename = "updateTime", default)]
    update_time: Option<String>,
    #[serde(rename = "lastUpdateTime", default)]
    last_update_time: Option<String>,
    #[serde(rename = "contentType", default)]
    content_type: Option<String>,
    #[serde(rename = "suffix", default)]
    suffix: Option<String>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Debug, Deserialize)]
struct DownloadUrlEntry {
    #[serde(rename = "downloadUrl", default)]
    download_url: Option<String>,
    #[serde(rename = "url", default)]
    url: Option<String>,
}

#[derive(Debug, Clone)]
struct DownloadIdentifierCandidate {
    label: &'static str,
    value: String,
}

#[derive(Debug, Default)]
struct UploadChunkResponse {
    fid: Option<String>,
    wc_file_id: Option<String>,
    file_version: Option<String>,
    etag: Option<String>,
}

#[derive(Debug)]
struct TimedUploadChunkResponse {
    response: UploadChunkResponse,
    first_response_latency_ms: u64,
}

#[derive(Debug)]
struct CompletedUpload {
    last_response: UploadChunkResponse,
    first_response_latency_ms: Option<u64>,
}

#[derive(Debug)]
struct TimedObjectBody {
    body: ObjectBody,
    first_response_latency_ms: u64,
}

#[derive(Debug)]
enum UploadChunkError {
    Retryable(String),
    Fatal(BlobError),
}

#[derive(Debug, Clone)]
struct UnicomScopeRoute {
    root_directory_id: String,
    space_type: String,
    family_id: Option<String>,
}

impl AuthProbeStyle {
    fn parse(raw: &str) -> Result<Self, BlobError> {
        match raw.trim() {
            "" | "wohome-secret" => Ok(Self::WohomeSecret),
            "wohome-key" => Ok(Self::WohomeKey),
            "api-user-secret" => Ok(Self::ApiUserSecret),
            other => Err(BlobError::Configuration(format!(
                "unsupported CCBG_UNICOM_AUTH_PROBE_STYLE: {other}"
            ))),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::ApiUserSecret => "api-user-secret",
            Self::WohomeKey => "wohome-key",
            Self::WohomeSecret => "wohome-secret",
        }
    }

    fn default_channel(self) -> &'static str {
        match self {
            Self::ApiUserSecret => "api-user",
            Self::WohomeKey | Self::WohomeSecret => "wohome",
        }
    }

    fn dispatcher_path(self) -> &'static str {
        match self {
            Self::ApiUserSecret => "/api-user/dispatcher",
            Self::WohomeKey | Self::WohomeSecret => "/wohome/dispatcher",
        }
    }
}

impl UnicomBlobAdapter {
    pub fn new(config: UnicomConfig) -> Result<Self, BlobError> {
        let native_capabilities =
            load_unicom_native_capabilities(config.native_capability_catalog_path.as_deref())?;
        Ok(Self {
            client: build_http_client(&config)?,
            config,
            native_capabilities,
            token_cache: Mutex::new(None),
        })
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(self.config.request_timeout_secs.max(1))
    }

    fn normalized_root_prefix(&self) -> Option<String> {
        self.config
            .root_prefix
            .as_deref()
            .map(normalize_object_key)
            .filter(|value| !value.is_empty())
    }

    fn managed_container_root(&self, container: &str) -> Result<Option<String>, BlobError> {
        let Some(prefix) = self.normalized_root_prefix() else {
            return Ok(None);
        };
        let container = normalize_object_key(container);
        if container.is_empty() {
            return Err(BlobError::NotFound("container is empty".to_string()));
        }
        Ok(Some(join_relative_key(&prefix, &container)))
    }

    fn provider_object_key(&self, container: &str, key: &str) -> Result<String, BlobError> {
        let key = normalize_object_key(key);
        if key.is_empty() {
            return Err(BlobError::NotFound("object key is empty".to_string()));
        }
        Ok(match self.managed_container_root(container)? {
            Some(prefix) => join_relative_key(&prefix, &key),
            None => key,
        })
    }

    fn trimmed_base_url(&self) -> &str {
        self.config.base_url.trim_end_matches('/')
    }

    fn dispatcher_url(&self, style: AuthProbeStyle) -> String {
        format!("{}{}", self.trimmed_base_url(), style.dispatcher_path())
    }

    fn request(&self, method: Method, url: &str) -> Result<reqwest::RequestBuilder, BlobError> {
        let mut request = self
            .client
            .request(method, url)
            .header(USER_AGENT, self.effective_user_agent())
            .timeout(self.timeout());

        if let Some(origin) =
            self.configured_header_value(self.config.request_origin.as_deref(), "origin")
        {
            request = request.header(
                ORIGIN,
                HeaderValue::from_str(origin).map_err(|error| {
                    BlobError::Configuration(format!("invalid CCBG_UNICOM_REQUEST_ORIGIN: {error}"))
                })?,
            );
        }

        if let Some(referer) =
            self.configured_header_value(self.config.request_referer.as_deref(), "referer")
        {
            request = request.header(
                REFERER,
                HeaderValue::from_str(referer).map_err(|error| {
                    BlobError::Configuration(format!(
                        "invalid CCBG_UNICOM_REQUEST_REFERER: {error}"
                    ))
                })?,
            );
        }

        if let Some(cookie_header) = self
            .config
            .cookie_header
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            request = request.header(
                COOKIE,
                HeaderValue::from_str(cookie_header).map_err(|error| {
                    BlobError::Configuration(format!("invalid CCBG_UNICOM_COOKIE_HEADER: {error}"))
                })?,
            );
        }

        request = self.apply_browser_profile_headers(request)?;

        Ok(request)
    }

    fn request_with_wohome_headers(
        &self,
        request: reqwest::RequestBuilder,
        token: &str,
    ) -> reqwest::RequestBuilder {
        request.header("accesstoken", token).header(
            ACCEPT,
            self.profile_header("accept")
                .unwrap_or("application/json, text/plain, */*"),
        )
    }

    fn request_with_api_user_headers(
        &self,
        request: reqwest::RequestBuilder,
        token: &str,
    ) -> reqwest::RequestBuilder {
        let mut request = request
            .header("Access-Token", token)
            .header("X-YP-Access-Token", token);

        if !self.config.request_header_client_id.trim().is_empty() {
            request = request.header(
                HeaderName::from_static("client-id"),
                self.config.request_header_client_id.as_str(),
            );
            request = request.header("Client-Id", self.config.request_header_client_id.as_str());
        }

        if !self.config.request_header_app_version.trim().is_empty() {
            request = request.header(
                "App-Version",
                self.config.request_header_app_version.as_str(),
            );
        }

        request
    }

    fn effective_user_agent(&self) -> &str {
        self.config
            .browser_profile
            .as_ref()
            .and_then(BrowserRequestProfile::effective_user_agent)
            .unwrap_or(self.config.user_agent.as_str())
    }

    fn profile_header(&self, header_name: &str) -> Option<&str> {
        self.config
            .browser_profile
            .as_ref()
            .and_then(|profile| profile.header(header_name))
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }

    fn configured_header_value<'a>(
        &'a self,
        configured: Option<&'a str>,
        fallback_header_name: &str,
    ) -> Option<&'a str> {
        configured
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or_else(|| self.profile_header(fallback_header_name))
    }

    fn apply_browser_profile_headers(
        &self,
        mut request: reqwest::RequestBuilder,
    ) -> Result<reqwest::RequestBuilder, BlobError> {
        let Some(profile) = self.config.browser_profile.as_ref() else {
            return Ok(request);
        };
        for (name, value) in profile.forwarded_headers(&[
            "accept",
            "access-token",
            "accesstoken",
            "app-version",
            "client-id",
            "content-type",
            "cookie",
            "origin",
            "referer",
            "user-agent",
            "x-yp-access-token",
            "x-yp-client-id",
        ]) {
            let header_name = HeaderName::from_bytes(name.as_bytes()).map_err(|error| {
                BlobError::Configuration(format!(
                    "invalid forwarded China Unicom browser profile header name {name}: {error}"
                ))
            })?;
            let header_value = HeaderValue::from_str(value.as_str()).map_err(|error| {
                BlobError::Configuration(format!(
                    "invalid forwarded China Unicom browser profile header {name}: {error}"
                ))
            })?;
            request = request.header(header_name, header_value);
        }
        Ok(request)
    }

    fn dispatcher_channel(&self, style: AuthProbeStyle) -> String {
        let configured = self.config.dispatcher_channel.trim();
        if configured.is_empty() {
            style.default_channel().to_string()
        } else {
            configured.to_string()
        }
    }

    fn probe_body_value(&self) -> Result<Value, BlobError> {
        let raw = self.config.health_probe_body_json.trim();
        if raw.is_empty() {
            return Ok(json!({}));
        }

        serde_json::from_str(raw).map_err(|error| {
            BlobError::Configuration(format!("invalid CCBG_UNICOM_AUTH_PROBE_BODY_JSON: {error}"))
        })
    }

    fn probe_body_object(&self) -> Result<Map<String, Value>, BlobError> {
        match self.probe_body_value()? {
            Value::Null => Ok(Map::new()),
            Value::Object(map) => Ok(map),
            _ => Err(BlobError::Configuration(
                "CCBG_UNICOM_AUTH_PROBE_BODY_JSON must be a JSON object".to_string(),
            )),
        }
    }

    fn dispatcher_style(&self) -> Result<AuthProbeStyle, BlobError> {
        AuthProbeStyle::parse(self.config.health_probe_style.as_str())
    }

    fn configured_space_type(&self) -> Result<String, BlobError> {
        Ok(self
            .probe_body_object()?
            .get("spaceType")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("0")
            .to_string())
    }

    fn configured_family_id(&self) -> Option<String> {
        self.config
            .family_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    }

    fn configured_family_space_type(&self) -> &str {
        let value = self.config.family_space_type.trim();
        if value.is_empty() { "1" } else { value }
    }

    fn configured_family_root_directory_id(&self) -> &str {
        let value = self.config.family_root_directory_id.trim();
        if value.is_empty() {
            QUERY_ALL_FILES_ROOT_DIRECTORY_ID
        } else {
            value
        }
    }

    fn personal_scope_route(&self) -> Result<UnicomScopeRoute, BlobError> {
        Ok(UnicomScopeRoute {
            root_directory_id: QUERY_ALL_FILES_ROOT_DIRECTORY_ID.to_string(),
            space_type: self.configured_space_type()?,
            family_id: None,
        })
    }

    async fn family_scope_route(&self) -> Result<UnicomScopeRoute, BlobError> {
        let Some(family_id) = self.resolved_family_id().await? else {
            return Err(BlobError::NotFound(format!(
                "container not found: {UNICOM_FAMILY_CONTAINER}"
            )));
        };

        Ok(UnicomScopeRoute {
            root_directory_id: self.configured_family_root_directory_id().to_string(),
            space_type: self.configured_family_space_type().to_string(),
            family_id: Some(family_id),
        })
    }

    async fn scope_route_for_container(
        &self,
        container: &str,
    ) -> Result<UnicomScopeRoute, BlobError> {
        match normalize_object_key(container).as_str() {
            UNICOM_ROOT_CONTAINER => self.personal_scope_route(),
            UNICOM_FAMILY_CONTAINER => self.family_scope_route().await,
            _ => Err(BlobError::NotFound(format!(
                "container not found: {container}"
            ))),
        }
    }

    fn upload_url(&self) -> &str {
        let value = self.config.upload_url.trim();
        if value.is_empty() {
            DEFAULT_UNICOM_UPLOAD_URL
        } else {
            value
        }
    }

    fn upload_chunk_size_bytes(&self) -> Result<u64, BlobError> {
        let value = self.config.upload_chunk_size_bytes;
        if value == 0 {
            return Ok(DEFAULT_UNICOM_UPLOAD_CHUNK_SIZE_BYTES);
        }
        Ok(value)
    }

    fn upload_channel(&self) -> &'static str {
        DEFAULT_UNICOM_UPLOAD_CHANNEL
    }

    fn native_capability(
        &self,
        capability_id: &str,
    ) -> Result<&UnicomNativeCapabilitySpec, BlobError> {
        self.native_capabilities.get(capability_id).ok_or_else(|| {
            BlobError::Configuration(format!(
                "missing Unicom native capability in catalog: {capability_id}"
            ))
        })
    }

    async fn dispatch_json(
        &self,
        operation: &str,
        dispatcher_body: Value,
    ) -> Result<DispatcherCallResult, BlobError> {
        let style = self.dispatcher_style()?;
        match self
            .dispatch_json_once(style, operation, dispatcher_body.clone())
            .await
        {
            Err(error) if self.should_auto_refresh(&error) => {
                match self.refresh_access_token().await {
                    Ok(Some(_)) => {
                        self.dispatch_json_once(style, operation, dispatcher_body)
                            .await
                    }
                    Ok(None) => Err(error),
                    Err(refresh_error) => Err(BlobError::Upstream(format!(
                        "{operation} returned a refreshable error; auto-refresh also failed: {refresh_error}"
                    ))),
                }
            }
            result => result,
        }
    }

    async fn dispatch_json_once(
        &self,
        style: AuthProbeStyle,
        operation: &str,
        dispatcher_body: Value,
    ) -> Result<DispatcherCallResult, BlobError> {
        let token = self.effective_access_token()?;
        let dispatcher_channel = self.dispatcher_channel(style);
        self.post_dispatcher_payload(
            style,
            dispatcher_channel.as_str(),
            self.config.dispatcher_client_id.trim(),
            self.config.dispatcher_secret.as_str(),
            operation,
            dispatcher_body,
            token.as_str(),
        )
        .await
    }

    /// Shared dispatcher POST pipeline: build+sign the payload, send it with the
    /// style-appropriate headers, decode the envelope, and decrypt DATA. Used by
    /// both the data plane and the api-user token refresh, which supply their
    /// own channel/client_id/secret (the refresh must use the SDK credentials).
    #[allow(clippy::too_many_arguments)] // private helper; each arg is independently meaningful
    async fn post_dispatcher_payload(
        &self,
        style: AuthProbeStyle,
        dispatcher_channel: &str,
        dispatcher_client_id: &str,
        dispatcher_secret: &str,
        operation: &str,
        dispatcher_body: Value,
        token: &str,
    ) -> Result<DispatcherCallResult, BlobError> {
        if operation.is_empty() {
            return Err(BlobError::Configuration(
                "dispatcher operation is empty".to_string(),
            ));
        }

        let dispatcher_url = self.dispatcher_url(style);

        let payload = match style {
            AuthProbeStyle::ApiUserSecret => build_api_user_dispatcher_payload(
                operation,
                dispatcher_channel,
                dispatcher_client_id,
                dispatcher_secret,
                dispatcher_body,
            )?,
            AuthProbeStyle::WohomeKey => build_wohome_dispatcher_payload(
                operation,
                dispatcher_channel,
                dispatcher_client_id,
                token,
                dispatcher_body,
                "key",
            )?,
            AuthProbeStyle::WohomeSecret => build_wohome_dispatcher_payload(
                operation,
                dispatcher_channel,
                dispatcher_client_id,
                token,
                dispatcher_body,
                "secret",
            )?,
        };

        let request = self
            .request(Method::POST, dispatcher_url.as_str())?
            .header(CONTENT_TYPE, "application/json");
        let request = match style {
            AuthProbeStyle::ApiUserSecret => self.request_with_api_user_headers(request, token),
            AuthProbeStyle::WohomeKey | AuthProbeStyle::WohomeSecret => {
                self.request_with_wohome_headers(request, token)
            }
        };

        let response =
            request.json(&payload).send().await.map_err(|error| {
                BlobError::Upstream(format!("{operation} request failed: {error}"))
            })?;

        if response.status() == StatusCode::UNAUTHORIZED {
            return Err(BlobError::Upstream(format!(
                "{operation} rejected the token with HTTP 401"
            )));
        }

        if !response.status().is_success() {
            return Err(response_to_error(response, operation).await);
        }

        let envelope = response
            .json::<DispatcherEnvelope>()
            .await
            .map_err(|error| {
                BlobError::Upstream(format!("{operation} returned invalid JSON: {error}"))
            })?;

        let rsp = envelope
            .rsp
            .ok_or_else(|| BlobError::Upstream(format!("{operation} returned no RSP payload")))?;

        let code = rsp.code.unwrap_or_else(|| "unknown".to_string());
        if code != "0000" {
            let hint = if code == "9999" {
                "; desktop flow commonly also requires matching clientId, Origin/Referer, and exact AES-IV handling"
            } else {
                ""
            };
            return Err(BlobError::Upstream(format!(
                "{operation} returned RSP_CODE={}{}{}",
                code,
                rsp.description
                    .as_deref()
                    .map(|description| format!(" ({description})"))
                    .unwrap_or_default(),
                hint,
            )));
        }

        let data = decode_dispatcher_data(style, rsp.data, token, dispatcher_secret)?;

        Ok(DispatcherCallResult {
            code,
            description: rsp.description,
            data,
        })
    }

    /// Access token that takes the in-memory refresh cache over the configured
    /// source, so a retry immediately after an auto-refresh uses the fresh token
    /// even when the backing source cannot be rewritten in place.
    fn effective_access_token(&self) -> Result<String, BlobError> {
        let cache = self
            .token_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(pair) = cache.as_ref() {
            return Ok(pair.access_token.clone());
        }
        self.config.token_source.load()
    }

    /// Client id for the AppRefreshToken api-user call. Falls back to the wopan
    /// SDK default `1001000021` when unset.
    fn refresh_client_id(&self) -> &str {
        self.config
            .refresh_client_id
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("1001000021")
    }

    /// Client secret used as the api-user AES key and the `clientSecret` inside
    /// the encrypted AppRefreshToken param. Falls back to the wopan SDK default
    /// `XFmi9GS2hzk98jGX` when unset.
    fn refresh_client_secret(&self) -> &str {
        self.config
            .refresh_client_secret
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("XFmi9GS2hzk98jGX")
    }

    /// RSP_CODE values that trigger one auto-refresh before a single retry.
    fn refreshable_codes(&self) -> Vec<String> {
        self.config
            .refresh_on_rsp_codes
            .as_deref()
            .unwrap_or("9999,1001")
            .split(',')
            .map(|part| part.trim().to_string())
            .filter(|part| !part.is_empty())
            .collect()
    }

    /// True when a dispatch failure carries a refreshable RSP_CODE and a
    /// refresh-token source is configured, so `dispatch_json` may refresh+retry.
    fn should_auto_refresh(&self, error: &BlobError) -> bool {
        if self.config.refresh_token.is_none() {
            return false;
        }
        let Some(code) = extract_rsp_code(error) else {
            return false;
        };
        self.refreshable_codes()
            .iter()
            .any(|candidate| candidate == &code)
    }

    /// Performs the api-user AppRefreshToken call, installs the rotated pair in
    /// the in-memory cache, and persists it to any file-backed token sources.
    /// Returns `Ok(None)` when no refresh token is configured (caller keeps the
    /// original error).
    async fn refresh_access_token(&self) -> Result<Option<TokenPair>, BlobError> {
        let Some(refresh_source) = self.config.refresh_token.as_ref() else {
            return Ok(None);
        };
        let refresh_token = refresh_source.load()?;
        if refresh_token.trim().is_empty() {
            return Ok(None);
        }

        let style = AuthProbeStyle::ApiUserSecret;
        let client_id = self.refresh_client_id();
        let client_secret = self.refresh_client_secret();
        let channel = style.default_channel();
        let access_token = self.effective_access_token()?;
        let body = json!({
            "refreshToken": refresh_token,
            "clientSecret": client_secret,
        });

        let result = self
            .post_dispatcher_payload(
                style,
                channel,
                client_id,
                client_secret,
                "AppRefreshToken",
                body,
                access_token.as_str(),
            )
            .await?;

        let data = result.data.ok_or_else(|| {
            BlobError::Upstream("AppRefreshToken returned no DATA payload".to_string())
        })?;
        let new_access_token = data
            .get("access_token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                BlobError::Upstream("AppRefreshToken returned no access_token".to_string())
            })?
            .to_string();
        let new_refresh_token = data
            .get("refresh_token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);

        let pair = TokenPair {
            access_token: new_access_token,
            refresh_token: new_refresh_token.clone(),
        };
        *self
            .token_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(pair.clone());
        self.persist_refreshed_tokens(&pair)?;
        Ok(Some(pair))
    }

    /// Writes rotated tokens back to file-backed sources so the rotation
    /// survives a gateway restart. Inline/env sources are left untouched.
    /// Delegates to the shared `blob_core::persist_token_pair`.
    fn persist_refreshed_tokens(&self, pair: &TokenPair) -> Result<(), BlobError> {
        blob_core::persist_token_pair(&self.config.token_source, &self.config.refresh_token, pair)
    }

    async fn probe_auth(&self) -> Result<AuthProbeResult, BlobError> {
        let operation = self.config.health_probe_operation.trim();
        if operation.is_empty() {
            return Err(BlobError::Configuration(
                "CCBG_UNICOM_AUTH_PROBE_OPERATION is empty".to_string(),
            ));
        }

        let result = self
            .dispatch_json(operation, self.probe_body_value()?)
            .await?;
        let (user_id, real_user_id) = result
            .data
            .as_ref()
            .map(extract_user_identifiers)
            .unwrap_or_default();

        Ok(AuthProbeResult {
            rsp_code: result.code,
            rsp_description: result.description,
            user_id,
            real_user_id,
            data_kind: result.data.as_ref().map(value_kind),
            data_keys: top_level_keys(result.data.as_ref()),
        })
    }

    async fn query_all_files_page(
        &self,
        parent_directory_id: &str,
        page_num: usize,
        page_size: usize,
    ) -> Result<QueryAllFilesData, BlobError> {
        let space_type = self.configured_space_type()?;
        self.query_all_files_page_for_scope(
            parent_directory_id,
            page_num,
            page_size,
            space_type.as_str(),
            None,
        )
        .await
    }

    async fn query_all_files_page_for_scope(
        &self,
        parent_directory_id: &str,
        page_num: usize,
        page_size: usize,
        space_type: &str,
        family_id: Option<&str>,
    ) -> Result<QueryAllFilesData, BlobError> {
        let mut body = self.probe_body_object()?;
        body.insert(
            "parentDirectoryId".to_string(),
            Value::String(parent_directory_id.to_string()),
        );
        body.insert("pageNum".to_string(), json!(page_num));
        body.insert("pageSize".to_string(), json!(page_size));
        body.insert(
            "spaceType".to_string(),
            Value::String(space_type.trim().to_string()),
        );
        body.entry("sortRule".to_string())
            .or_insert_with(|| Value::Number(0.into()));
        if let Some(family_id) = family_id.map(str::trim).filter(|value| !value.is_empty()) {
            body.insert("familyId".to_string(), Value::String(family_id.to_string()));
        }

        let result = self
            .dispatch_json(QUERY_ALL_FILES_OPERATION, Value::Object(body))
            .await?;
        let payload = result
            .data
            .unwrap_or_else(|| json!({ "files": [], "systemDirs": [] }));

        serde_json::from_value(payload).map_err(|error| {
            BlobError::Upstream(format!(
                "{QUERY_ALL_FILES_OPERATION} returned unexpected DATA shape: {error}"
            ))
        })
    }

    async fn app_query_user(&self) -> Result<Option<Value>, BlobError> {
        self.dispatch_json(APP_QUERY_USER_OPERATION, json!({}))
            .await
            .map(|result| result.data)
    }

    async fn query_family_groups(&self) -> Result<Option<Value>, BlobError> {
        self.dispatch_json(QUERY_FAMILY_GROUPS_OPERATION, json!({}))
            .await
            .map(|result| result.data)
    }

    async fn dispatch_native_capability(
        &self,
        capability_id: &str,
        body_overrides: Map<String, Value>,
    ) -> Result<DispatcherCallResult, BlobError> {
        let capability = self.native_capability(capability_id)?;
        let mut body = capability.body_defaults.clone();
        body.extend(body_overrides);
        self.dispatch_json(
            capability.dispatcher_operation.as_str(),
            Value::Object(body),
        )
        .await
    }

    async fn resolved_family_id(&self) -> Result<Option<String>, BlobError> {
        if let Some(family_id) = self.configured_family_id() {
            return Ok(Some(family_id));
        }

        let payload = match self.query_family_groups().await {
            Ok(payload) => payload,
            Err(error) => {
                return Err(BlobError::Upstream(format!(
                    "{QUERY_FAMILY_GROUPS_OPERATION} failed: {error}"
                )));
            }
        };

        Ok(find_first_string_for_keys(
            payload.as_ref(),
            &["familyId", "id", "groupId"],
        ))
    }

    fn personal_scope_health(
        &self,
        root_page: &QueryAllFilesData,
        capacity: Option<StorageCapacity>,
    ) -> StorageScopeHealth {
        StorageScopeHealth {
            id: "personal".to_string(),
            label: "Personal Cloud".to_string(),
            kind: StorageScopeKind::Personal,
            writable: true,
            root: Some(QUERY_ALL_FILES_ROOT_DIRECTORY_ID.to_string()),
            container: Some(UNICOM_ROOT_CONTAINER.to_string()),
            object_count: Some(root_page.files.len() as u64),
            capacity: capacity.filter(|value| {
                value.total_bytes.is_some()
                    || value.used_bytes.is_some()
                    || value.free_bytes.is_some()
            }),
            notes: vec![format!(
                "space_type={}",
                self.configured_space_type()
                    .unwrap_or_else(|_| "0".to_string())
            )],
        }
    }

    fn family_scope_health(
        &self,
        family_id: &str,
        root_page: &QueryAllFilesData,
    ) -> StorageScopeHealth {
        StorageScopeHealth {
            id: family_id.to_string(),
            label: "Family Cloud".to_string(),
            kind: StorageScopeKind::Family,
            writable: true,
            root: Some(self.configured_family_root_directory_id().to_string()),
            container: Some(UNICOM_FAMILY_CONTAINER.to_string()),
            object_count: Some(root_page.files.len() as u64),
            capacity: None,
            notes: vec![
                format!("family_id={family_id}"),
                format!("space_type={}", self.configured_family_space_type()),
                "scope is mapped to container=family".to_string(),
            ],
        }
    }

    fn push_remediation_notes(&self, notes: &mut Vec<String>, error: &BlobError) {
        fn push_once(notes: &mut Vec<String>, note: &str) {
            if !notes.iter().any(|existing| existing == note) {
                notes.push(note.to_string());
            }
        }

        let message = error.to_string();
        if message.contains("missing environment variable: CCBG_UNICOM_TOKEN")
            || message.contains("inline token is empty")
        {
            push_once(
                notes,
                "remediation=fill China Unicom Access Token in Admin Web -> Unicom",
            );
        } else if message.contains("HTTP 401")
            || message.contains("RSP_CODE=9999")
            || message.contains("RSP_CODE=1001")
            || message.contains("无效登录信息")
        {
            push_once(
                notes,
                "remediation=China Unicom token is likely stale or the browser headers no longer match; refresh pan.wo.cn, capture a fresh accesstoken, then save it again",
            );
            push_once(
                notes,
                "remediation_hint=keep Origin=https://pan.wo.cn and Referer=https://pan.wo.cn/ aligned with the browser session",
            );
        }
    }

    async fn find_child_entry(
        &self,
        scope: &UnicomScopeRoute,
        parent_directory_id: &str,
        child_name: &str,
        entry_kind: QueryAllFilesEntryKind,
    ) -> Result<QueryAllFilesEntry, BlobError> {
        let mut page_num = 0;

        loop {
            let page = self
                .query_all_files_page_for_scope(
                    parent_directory_id,
                    page_num,
                    DEFAULT_QUERY_ALL_FILES_PAGE_SIZE,
                    scope.space_type.as_str(),
                    scope.family_id.as_deref(),
                )
                .await?;
            let fetched_count = page.files.len();

            if let Some(entry) = page.files.into_iter().find(|entry| {
                entry.display_name() == Some(child_name) && entry.kind() == entry_kind
            }) {
                return Ok(entry);
            }

            if fetched_count < DEFAULT_QUERY_ALL_FILES_PAGE_SIZE {
                break;
            }
            page_num += 1;
        }

        Err(BlobError::NotFound(format!(
            "entry not found under {parent_directory_id}: {child_name}"
        )))
    }

    async fn resolve_directory_path_if_exists_for_scope(
        &self,
        scope: &UnicomScopeRoute,
        path: &str,
    ) -> Result<Option<String>, BlobError> {
        let normalized = normalize_object_key(path);
        if normalized.is_empty() {
            return Ok(Some(scope.root_directory_id.clone()));
        }

        let mut parent_directory_id = scope.root_directory_id.clone();
        for segment in normalized.split('/') {
            let directory = match self
                .find_child_entry(
                    scope,
                    &parent_directory_id,
                    segment,
                    QueryAllFilesEntryKind::Directory,
                )
                .await
            {
                Ok(entry) => entry,
                Err(BlobError::NotFound(_)) => return Ok(None),
                Err(error) => return Err(error),
            };
            parent_directory_id = directory.id;
        }

        Ok(Some(parent_directory_id))
    }

    async fn resolve_object_entry(
        &self,
        scope: &UnicomScopeRoute,
        key: &str,
    ) -> Result<(QueryAllFilesEntry, String), BlobError> {
        let normalized_key = normalize_object_key(key);
        if normalized_key.is_empty() {
            return Err(BlobError::NotFound("object key is empty".to_string()));
        }

        let segments = normalized_key.split('/').collect::<Vec<_>>();
        let mut parent_directory_id = scope.root_directory_id.clone();

        for segment in &segments[..segments.len().saturating_sub(1)] {
            let directory = self
                .find_child_entry(
                    scope,
                    &parent_directory_id,
                    segment,
                    QueryAllFilesEntryKind::Directory,
                )
                .await?;
            parent_directory_id = directory.id.clone();
        }

        let file_name = segments
            .last()
            .expect("normalized object key should contain at least one segment");
        let file = self
            .find_child_entry(
                scope,
                &parent_directory_id,
                file_name,
                QueryAllFilesEntryKind::File,
            )
            .await?;

        Ok((file, normalized_key))
    }

    async fn download_url_for_entry(
        &self,
        scope: &UnicomScopeRoute,
        entry: &QueryAllFilesEntry,
    ) -> Result<String, BlobError> {
        let client_id = self.config.dispatcher_client_id.trim();
        let identifiers = entry.download_identifier_candidates();
        let mut errors = Vec::new();

        for identifier in &identifiers {
            for operation in DOWNLOAD_URL_OPERATIONS {
                let mut body = Map::new();
                body.insert("fidList".to_string(), json!([identifier.value.as_str()]));
                body.insert("clientId".to_string(), Value::String(client_id.to_string()));
                body.insert(
                    "spaceType".to_string(),
                    Value::String(scope.space_type.clone()),
                );
                if let Some(family_id) = scope.family_id.as_deref() {
                    body.insert("familyId".to_string(), Value::String(family_id.to_string()));
                }

                match self.dispatch_json(operation, Value::Object(body)).await {
                    Ok(result) => match extract_download_url(operation, result.data) {
                        Ok(url) => return Ok(url),
                        Err(error) => errors.push(format!(
                            "{operation} via {} failed: {error}",
                            identifier.label
                        )),
                    },
                    Err(error) => errors.push(format!(
                        "{operation} via {} failed: {error}",
                        identifier.label
                    )),
                }
            }
        }

        Err(BlobError::Upstream(format!(
            "failed to resolve a download URL for {}: {}",
            entry.display_name().unwrap_or(entry.id.as_str()),
            errors.join("; ")
        )))
    }

    #[allow(dead_code)]
    async fn create_directory_entry(
        &self,
        scope: &UnicomScopeRoute,
        parent_directory_id: &str,
        directory_name: &str,
    ) -> Result<QueryAllFilesEntry, BlobError> {
        let mut body = Map::new();
        body.insert(
            "spaceType".to_string(),
            Value::String(scope.space_type.clone()),
        );
        body.insert(
            "parentDirectoryId".to_string(),
            Value::String(parent_directory_id.to_string()),
        );
        body.insert(
            "directoryName".to_string(),
            Value::String(directory_name.to_string()),
        );
        if let Some(family_id) = scope.family_id.as_deref() {
            body.insert("familyId".to_string(), Value::String(family_id.to_string()));
        }

        self.dispatch_native_capability(NATIVE_CAPABILITY_CREATE_DIRECTORY, body)
            .await?;
        self.find_child_entry(
            scope,
            parent_directory_id,
            directory_name,
            QueryAllFilesEntryKind::Directory,
        )
        .await
    }

    #[allow(dead_code)]
    async fn ensure_directory_path(&self, path: &str) -> Result<String, BlobError> {
        let scope = self.personal_scope_route()?;
        self.ensure_directory_path_for_scope(&scope, path).await
    }

    #[allow(dead_code)]
    async fn ensure_directory_path_for_scope(
        &self,
        scope: &UnicomScopeRoute,
        path: &str,
    ) -> Result<String, BlobError> {
        let normalized = normalize_object_key(path);
        if normalized.is_empty() {
            return Ok(scope.root_directory_id.clone());
        }

        let mut parent_directory_id = scope.root_directory_id.clone();
        for segment in normalized.split('/') {
            let directory = match self
                .find_child_entry(
                    scope,
                    &parent_directory_id,
                    segment,
                    QueryAllFilesEntryKind::Directory,
                )
                .await
            {
                Ok(entry) => entry,
                Err(BlobError::NotFound(_)) => {
                    self.create_directory_entry(scope, &parent_directory_id, segment)
                        .await?
                }
                Err(error) => return Err(error),
            };
            parent_directory_id = directory.id;
        }

        Ok(parent_directory_id)
    }

    async fn delete_file_entry(
        &self,
        scope: &UnicomScopeRoute,
        entry: &QueryAllFilesEntry,
    ) -> Result<(), BlobError> {
        let mut body = Map::new();
        body.insert(
            "spaceType".to_string(),
            Value::String(scope.space_type.clone()),
        );
        body.insert(
            "fileList".to_string(),
            Value::Array(vec![Value::String(entry.id.clone())]),
        );
        if let Some(family_id) = scope.family_id.as_deref() {
            body.insert("familyId".to_string(), Value::String(family_id.to_string()));
        }
        self.dispatch_native_capability(NATIVE_CAPABILITY_DELETE_FILE, body)
            .await?;
        Ok(())
    }

    async fn rename_object_entry(
        &self,
        scope: &UnicomScopeRoute,
        entry: &QueryAllFilesEntry,
        new_name: &str,
    ) -> Result<(), BlobError> {
        let requested_name = new_name.trim();
        if requested_name.is_empty() {
            return Err(BlobError::Configuration(
                "new object name must not be empty".to_string(),
            ));
        }

        let mut body = Map::new();
        body.insert(
            "spaceType".to_string(),
            Value::String(scope.space_type.clone()),
        );
        body.insert(
            "type".to_string(),
            Value::Number((if entry.is_directory() { 0 } else { 1 }).into()),
        );
        body.insert("id".to_string(), Value::String(entry.id.clone()));
        body.insert(
            "name".to_string(),
            Value::String(requested_name.to_string()),
        );
        if let Some(file_type) = entry
            .resolved_content_type()
            .and_then(|content_type| classify_unicom_file_type(&content_type))
        {
            body.insert("fileType".to_string(), Value::String(file_type.to_string()));
        }
        if let Some(family_id) = scope.family_id.as_deref() {
            body.insert("familyId".to_string(), Value::String(family_id.to_string()));
        }

        self.dispatch_native_capability(NATIVE_CAPABILITY_RENAME_FILE_OR_DIRECTORY, body)
            .await?;
        Ok(())
    }

    async fn copy_object_entry(
        &self,
        source_scope: &UnicomScopeRoute,
        entry: &QueryAllFilesEntry,
        destination_scope: &UnicomScopeRoute,
        target_directory_id: &str,
    ) -> Result<(), BlobError> {
        let mut body = Map::new();
        body.insert(
            "targetDirId".to_string(),
            Value::String(target_directory_id.to_string()),
        );
        body.insert(
            "sourceType".to_string(),
            Value::String(source_scope.space_type.clone()),
        );
        body.insert(
            "targetType".to_string(),
            Value::String(destination_scope.space_type.clone()),
        );
        if entry.is_directory() {
            body.insert(
                "dirList".to_string(),
                Value::Array(vec![Value::String(entry.id.clone())]),
            );
        } else {
            body.insert(
                "fileList".to_string(),
                Value::Array(vec![Value::String(entry.id.clone())]),
            );
        }
        if let Some(family_id) = destination_scope.family_id.as_deref() {
            body.insert("familyId".to_string(), Value::String(family_id.to_string()));
        }

        self.dispatch_native_capability(NATIVE_CAPABILITY_COPY_FILE, body)
            .await?;
        Ok(())
    }

    async fn move_object_entry(
        &self,
        source_scope: &UnicomScopeRoute,
        entry: &QueryAllFilesEntry,
        destination_scope: &UnicomScopeRoute,
        target_directory_id: &str,
    ) -> Result<(), BlobError> {
        let mut body = Map::new();
        body.insert(
            "targetDirId".to_string(),
            Value::String(target_directory_id.to_string()),
        );
        body.insert(
            "sourceType".to_string(),
            Value::String(source_scope.space_type.clone()),
        );
        body.insert(
            "targetType".to_string(),
            Value::String(destination_scope.space_type.clone()),
        );
        if entry.is_directory() {
            body.insert(
                "dirList".to_string(),
                Value::Array(vec![Value::String(entry.id.clone())]),
            );
        } else {
            body.insert(
                "fileList".to_string(),
                Value::Array(vec![Value::String(entry.id.clone())]),
            );
        }
        if let Some(family_id) = destination_scope.family_id.as_deref() {
            body.insert("familyId".to_string(), Value::String(family_id.to_string()));
        }
        if let Some(from_family_id) = source_scope.family_id.as_deref() {
            body.insert(
                "fromFamilyId".to_string(),
                Value::String(from_family_id.to_string()),
            );
        }

        self.dispatch_native_capability(NATIVE_CAPABILITY_MOVE_FILE, body)
            .await?;
        Ok(())
    }

    fn upload_file_name_and_parent(
        key: &str,
    ) -> Result<(Option<String>, String, String), BlobError> {
        let normalized_key = normalize_object_key(key);
        if normalized_key.is_empty() {
            return Err(BlobError::NotFound("object key is empty".to_string()));
        }

        let mut segments = normalized_key.split('/').collect::<Vec<_>>();
        let file_name = segments
            .pop()
            .map(str::to_string)
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| BlobError::NotFound("object key is empty".to_string()))?;
        let parent_path = if segments.is_empty() {
            None
        } else {
            Some(segments.join("/"))
        };

        Ok((parent_path, file_name, normalized_key))
    }

    fn upload_file_info_ciphertext(
        &self,
        token: &str,
        scope: &UnicomScopeRoute,
        file_name: &str,
        file_size: u64,
        parent_directory_id: &str,
        batch_no: &str,
    ) -> Result<String, BlobError> {
        let file_type = content_type_from_name(file_name)
            .and_then(classify_unicom_file_type)
            .unwrap_or("5");
        aes_cbc_encrypt_base64(
            &serde_json::to_string(&json!({
                "spaceType": scope.space_type.as_str(),
                "fileName": file_name,
                "fileSize": file_size,
                "fileType": file_type,
                "directoryId": parent_directory_id,
                "batchNo": batch_no,
            }))
            .map_err(|error| {
                BlobError::Upstream(format!("failed to encode Unicom upload fileInfo: {error}"))
            })?,
            token,
        )
    }

    #[allow(clippy::too_many_arguments)]
    async fn upload_chunk(
        &self,
        upload_started_at: Instant,
        token: &str,
        scope: &UnicomScopeRoute,
        file_name: &str,
        file_size: u64,
        content_type: &str,
        parent_directory_id: &str,
        unique_id: &str,
        total_parts: u64,
        part_index: u64,
        chunk: Bytes,
        file_info_ciphertext: &str,
    ) -> Result<TimedUploadChunkResponse, BlobError> {
        let url = self.upload_url().to_string();
        let action = format!("upload2C {file_name} part {part_index}/{total_parts}");
        let part_size = chunk.len() as u64;

        for attempt in 1..=DEFAULT_UNICOM_UPLOAD_CHUNK_MAX_ATTEMPTS {
            let first_upload_progress_ms = Arc::new(AtomicU64::new(0));
            let progress_observer = StreamFirstProgressObserver::new({
                let first_upload_progress_ms = Arc::clone(&first_upload_progress_ms);
                move || {
                    first_upload_progress_ms
                        .store(elapsed_millis(upload_started_at).max(1), Ordering::SeqCst);
                }
            });
            let file_part = Part::stream_with_length(
                reqwest::Body::wrap_stream(futures_util::stream::once({
                    let chunk = chunk.clone();
                    let progress_observer = progress_observer.clone();
                    async move {
                        if !chunk.is_empty() {
                            progress_observer.notify();
                        }
                        Ok::<Bytes, std::io::Error>(chunk)
                    }
                })),
                part_size,
            )
            .file_name(file_name.to_string())
            .mime_str(content_type)
            .map_err(|error| {
                BlobError::Configuration(format!(
                    "invalid content type for Unicom upload {file_name}: {error}"
                ))
            })?;
            let form = Form::new()
                .text("uniqueId", unique_id.to_string())
                .text("accessToken", token.to_string())
                .text("fileName", file_name.to_string())
                .text("fileSize", file_size.to_string())
                .text("totalPart", total_parts.to_string())
                .text("partSize", part_size.to_string())
                .text("partIndex", part_index.to_string())
                .text("channel", self.upload_channel().to_string())
                .text("spaceType", scope.space_type.clone())
                .text("directoryId", parent_directory_id.to_string())
                .text("fileInfo", file_info_ciphertext.to_string());
            let form = if let Some(family_id) = scope.family_id.as_deref() {
                form.text("familyId", family_id.to_string())
            } else {
                form
            }
            .part(DEFAULT_UNICOM_UPLOAD_FILE_FIELD_NAME, file_part);

            let response = match self
                .request(Method::POST, &url)?
                .multipart(form)
                .send()
                .await
            {
                Ok(response) => response,
                Err(error) => {
                    if attempt == DEFAULT_UNICOM_UPLOAD_CHUNK_MAX_ATTEMPTS {
                        return Err(BlobError::Upstream(format!(
                            "{action} failed after {attempt} attempts: request error: {error}"
                        )));
                    }
                    sleep(upload_chunk_retry_delay(attempt)).await;
                    continue;
                }
            };

            match parse_upload_chunk_response(response, &action).await {
                Ok(result) => {
                    return Ok(TimedUploadChunkResponse {
                        response: result,
                        first_response_latency_ms: match first_upload_progress_ms
                            .load(Ordering::SeqCst)
                        {
                            0 => elapsed_millis(upload_started_at).max(1),
                            value => value,
                        },
                    });
                }
                Err(UploadChunkError::Fatal(error)) => return Err(error),
                Err(UploadChunkError::Retryable(message)) => {
                    if attempt == DEFAULT_UNICOM_UPLOAD_CHUNK_MAX_ATTEMPTS {
                        return Err(BlobError::Upstream(format!(
                            "{action} failed after {attempt} attempts: {message}"
                        )));
                    }
                    sleep(upload_chunk_retry_delay(attempt)).await;
                }
            }
        }

        Err(BlobError::Upstream(format!(
            "{action} exhausted upload retries unexpectedly"
        )))
    }

    #[allow(clippy::too_many_arguments)]
    async fn upload_known_size_body(
        &self,
        upload_started_at: Instant,
        token: &str,
        scope: &UnicomScopeRoute,
        file_name: &str,
        size: u64,
        content_type: &str,
        parent_directory_id: &str,
        chunk_size: u64,
        body: ObjectBody,
    ) -> Result<CompletedUpload, BlobError> {
        let total_parts = std::cmp::max(1, size.div_ceil(chunk_size));
        let unique_id = resumable_unique_id(size, file_name);
        let batch_no = upload_batch_no(file_name, size, parent_directory_id, &scope.space_type);
        let file_info_ciphertext = self.upload_file_info_ciphertext(
            token,
            scope,
            file_name,
            size,
            parent_directory_id,
            &batch_no,
        )?;
        let mut stream = body.into_stream();
        let mut pending = BytesMut::with_capacity(chunk_size as usize);
        let mut uploaded_bytes = 0u64;
        let mut part_index = 1u64;
        let mut last_response = UploadChunkResponse::default();
        let mut first_response_latency_ms = None;

        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            uploaded_bytes = uploaded_bytes.saturating_add(chunk.len() as u64);
            if uploaded_bytes > size {
                return Err(BlobError::BodyStream(format!(
                    "object body size mismatch for {file_name}: declared {size} bytes, received more than declared size"
                )));
            }
            pending.extend_from_slice(&chunk);

            while pending.len() as u64 >= chunk_size {
                let part = pending.split_to(chunk_size as usize).freeze();
                let timed_response = self
                    .upload_chunk(
                        upload_started_at,
                        token,
                        scope,
                        file_name,
                        size,
                        content_type,
                        parent_directory_id,
                        &unique_id,
                        total_parts,
                        part_index,
                        part,
                        &file_info_ciphertext,
                    )
                    .await?;
                if first_response_latency_ms.is_none() {
                    first_response_latency_ms = Some(timed_response.first_response_latency_ms);
                }
                last_response = timed_response.response;
                part_index += 1;
            }
        }

        if uploaded_bytes != size {
            return Err(BlobError::BodyStream(format!(
                "object body size mismatch for {file_name}: declared {size} bytes, received {uploaded_bytes}"
            )));
        }

        if !pending.is_empty() || size == 0 {
            let timed_response = self
                .upload_chunk(
                    upload_started_at,
                    token,
                    scope,
                    file_name,
                    size,
                    content_type,
                    parent_directory_id,
                    &unique_id,
                    total_parts,
                    part_index,
                    pending.freeze(),
                    &file_info_ciphertext,
                )
                .await?;
            if first_response_latency_ms.is_none() {
                first_response_latency_ms = Some(timed_response.first_response_latency_ms);
            }
            last_response = timed_response.response;
            part_index += 1;
        }

        let uploaded_parts = part_index.saturating_sub(1);
        if uploaded_parts != total_parts {
            return Err(BlobError::BodyStream(format!(
                "object body part mismatch for {file_name}: declared {total_parts} parts, uploaded {uploaded_parts}"
            )));
        }

        Ok(CompletedUpload {
            last_response,
            first_response_latency_ms,
        })
    }

    fn download_request(&self, method: Method, url: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, url)
            .header(USER_AGENT, self.effective_user_agent())
    }

    async fn get_stream(&self, url: &str, action: &str) -> Result<TimedObjectBody, BlobError> {
        let request_started_at = Instant::now();
        let response = self
            .download_request(Method::GET, url)
            .send()
            .await
            .map_err(|error| BlobError::Upstream(format!("{action} request failed: {error}")))?;
        let first_response_latency_ms = elapsed_millis(request_started_at);

        if response.status() == StatusCode::NOT_FOUND {
            return Err(BlobError::NotFound(action.to_string()));
        }

        if !response.status().is_success() {
            return Err(response_to_error(response, action).await);
        }

        let action = action.to_string();
        Ok(TimedObjectBody {
            body: ObjectBody::from_stream(futures_util::stream::try_unfold(
                response,
                move |mut response| {
                    let action = action.clone();
                    async move {
                        let chunk = response.chunk().await.map_err(|error| {
                            BlobError::Upstream(format!("{action} returned invalid bytes: {error}"))
                        })?;
                        Ok(chunk.map(|chunk| (chunk, response)))
                    }
                },
            )),
            first_response_latency_ms,
        })
    }

    async fn list_objects_in_root(
        &self,
        scope: &UnicomScopeRoute,
        container: &str,
        request: &ListObjectsRequest,
    ) -> Result<Vec<ObjectInfo>, BlobError> {
        if matches!(request.limit, Some(0)) {
            return Ok(Vec::new());
        }

        let requested_prefix = request.prefix.as_deref();
        let mut objects = BTreeMap::new();
        let start_directory_id = match self.managed_container_root(container)? {
            Some(provider_root) => match self
                .resolve_directory_path_if_exists_for_scope(scope, &provider_root)
                .await?
            {
                Some(directory_id) => directory_id,
                None => return Ok(Vec::new()),
            },
            None => scope.root_directory_id.clone(),
        };
        let mut stack = vec![(start_directory_id, String::new())];

        while let Some((folder_id, folder_prefix)) = stack.pop() {
            let mut page_num = 0;

            loop {
                let page = self
                    .query_all_files_page_for_scope(
                        &folder_id,
                        page_num,
                        DEFAULT_QUERY_ALL_FILES_PAGE_SIZE,
                        scope.space_type.as_str(),
                        scope.family_id.as_deref(),
                    )
                    .await?;
                let fetched_count = page.files.len();

                for entry in page.files {
                    if entry.is_directory() {
                        let child_name = entry.display_name().ok_or_else(|| {
                            BlobError::Upstream(format!(
                                "{QUERY_ALL_FILES_OPERATION} returned a directory without a name"
                            ))
                        })?;
                        let child_prefix = join_relative_key(&folder_prefix, child_name);

                        if requested_prefix.is_none_or(|prefix| {
                            directory_may_contain_prefix(&child_prefix, prefix)
                        }) {
                            stack.push((entry.id.clone(), child_prefix));
                        }
                        continue;
                    }

                    if !entry.is_file() {
                        continue;
                    }

                    let object_key = entry.object_key(&folder_prefix)?;
                    if requested_prefix
                        .as_deref()
                        .is_none_or(|prefix| object_key.starts_with(prefix))
                    {
                        objects.insert(object_key.clone(), entry.into_object_info(object_key));
                        if let Some(limit) = request.limit {
                            trim_objects_to_limit(&mut objects, limit);
                        }
                    }
                }

                if fetched_count < DEFAULT_QUERY_ALL_FILES_PAGE_SIZE {
                    break;
                }
                page_num += 1;
            }
        }

        Ok(objects.into_values().collect())
    }
}

#[async_trait]
impl BlobBackend for UnicomBlobAdapter {
    fn name(&self) -> &'static str {
        "unicom-cloud-drive"
    }

    fn user_visible_object_key(
        &self,
        container: &str,
        provider_key: &str,
    ) -> Result<String, BlobError> {
        let provider_key = normalize_object_key(provider_key);
        if provider_key.is_empty() {
            return Err(BlobError::NotFound("object key is empty".to_string()));
        }
        let Some(managed_root) = self.managed_container_root(container)? else {
            return Err(BlobError::Configuration(
                "managed container root is not configured".to_string(),
            ));
        };
        let prefix = format!("{}/", managed_root);
        provider_key
            .strip_prefix(&prefix)
            .map(|key| key.to_string())
            .filter(|key| !key.is_empty())
            .ok_or_else(|| {
                BlobError::Upstream(format!(
                    "object key {provider_key:?} is not under managed root {prefix:?}"
                ))
            })
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            read: true,
            write: true,
            delete: true,
            multipart_upload: false,
            streaming_get: true,
            streaming_put: true,
            max_single_upload_bytes: self.config.max_single_upload_bytes,
            max_single_download_bytes: self.config.max_single_download_bytes,
            upload_part_size_bytes: Some(match self.config.upload_chunk_size_bytes {
                0 => DEFAULT_UNICOM_UPLOAD_CHUNK_SIZE_BYTES,
                value => value,
            }),
        }
    }

    async fn health(&self) -> Result<ServiceHealth, BlobError> {
        let mut notes = vec![
            format!("base_url={}", self.config.base_url),
            format!("auth_source={}", self.config.token_source.describe()),
            format!(
                "outbound_ip_family={}",
                self.config.outbound_ip_family.as_str()
            ),
            format!("auth_probe={}", self.config.health_probe_operation),
            format!(
                "auth_probe_style={}",
                AuthProbeStyle::parse(self.config.health_probe_style.as_str())?.as_str()
            ),
            format!(
                "dispatcher_channel={}",
                self.dispatcher_channel(AuthProbeStyle::parse(
                    self.config.health_probe_style.as_str()
                )?)
            ),
            format!(
                "request_header_client_id={}",
                self.config.request_header_client_id.trim()
            ),
            format!(
                "dispatcher_client_id={}",
                self.config.dispatcher_client_id.trim()
            ),
            format!("root_container={UNICOM_ROOT_CONTAINER}"),
            format!("list_operation={QUERY_ALL_FILES_OPERATION}"),
            format!("download_operations={}", DOWNLOAD_URL_OPERATIONS.join(",")),
            format!(
                "managed_root={}",
                self.normalized_root_prefix()
                    .unwrap_or_else(|| "<provider-root>".to_string())
            ),
            format!("upload_url={}", self.upload_url()),
            format!(
                "upload_chunk_size_bytes={}",
                self.upload_chunk_size_bytes()?
            ),
            "browser-session interception is intentionally out of scope".to_string(),
        ];
        let mut scopes = Vec::new();
        let mut personal_scope_ready = false;

        if self
            .config
            .cookie_header
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .is_some()
        {
            notes.push("cookie_header=present".to_string());
        }

        let mut status = HealthStatus::Unavailable;
        match self.probe_auth().await {
            Ok(result) => {
                notes.push(format!("auth_probe_rsp_code={}", result.rsp_code));
                if let Some(description) = result.rsp_description {
                    notes.push(format!("auth_probe_rsp_desc={description}"));
                }
                if let Some(kind) = result.data_kind {
                    notes.push(format!("auth_probe_data_kind={kind}"));
                }
                if !result.data_keys.is_empty() {
                    notes.push(format!(
                        "auth_probe_data_keys={}",
                        result.data_keys.join(",")
                    ));
                }
                if let Some(user_id) = result.user_id {
                    notes.push(format!("user_id={user_id}"));
                }
                if let Some(real_user_id) = result.real_user_id {
                    notes.push(format!("real_user_id={real_user_id}"));
                }
                notes.push("auth_probe_status=accepted".to_string());
                status = HealthStatus::Degraded;
            }
            Err(error) => {
                notes.push(error.to_string());
                self.push_remediation_notes(&mut notes, &error);
            }
        }

        match self
            .query_all_files_page(
                QUERY_ALL_FILES_ROOT_DIRECTORY_ID,
                0,
                DEFAULT_QUERY_ALL_FILES_PAGE_SIZE,
            )
            .await
        {
            Ok(personal_root) => {
                status = HealthStatus::Healthy;
                personal_scope_ready = true;
                notes.push(format!(
                    "personal_root_entry_count={}",
                    personal_root.files.len()
                ));
                let capacity = match self.app_query_user().await {
                    Ok(payload) => {
                        let capacity = parse_capacity_from_value(payload.as_ref());
                        if capacity.is_none() {
                            notes.push(
                                "personal_capacity_probe=accepted_but_shape_unknown".to_string(),
                            );
                        }
                        capacity
                    }
                    Err(error) => {
                        notes.push(format!("personal_capacity_probe_failed={error}"));
                        self.push_remediation_notes(&mut notes, &error);
                        None
                    }
                };
                scopes.push(self.personal_scope_health(&personal_root, capacity));
            }
            Err(error) => {
                notes.push(format!("personal_root_probe_failed={error}"));
                self.push_remediation_notes(&mut notes, &error);
            }
        }

        match self.resolved_family_id().await {
            Ok(Some(family_id)) => match self
                .query_all_files_page_for_scope(
                    self.configured_family_root_directory_id(),
                    0,
                    DEFAULT_QUERY_ALL_FILES_PAGE_SIZE,
                    self.configured_family_space_type(),
                    Some(family_id.as_str()),
                )
                .await
            {
                Ok(family_root) => {
                    notes.push(format!(
                        "family_root_entry_count={}",
                        family_root.files.len()
                    ));
                    scopes.push(self.family_scope_health(&family_id, &family_root));
                }
                Err(error) => {
                    notes.push(format!("family_root_probe_failed={error}"));
                    self.push_remediation_notes(&mut notes, &error);
                    if personal_scope_ready {
                        status = HealthStatus::Degraded;
                    }
                }
            },
            Ok(None) => {
                notes.push("family_scope=not_discovered".to_string());
            }
            Err(error) => {
                notes.push(format!("family_scope_probe_failed={error}"));
                self.push_remediation_notes(&mut notes, &error);
                if personal_scope_ready {
                    status = HealthStatus::Degraded;
                }
            }
        };

        Ok(ServiceHealth {
            backend: self.name().to_string(),
            status,
            capabilities: self.capabilities(),
            scopes,
            notes,
        })
    }

    async fn list_containers(&self) -> Result<Vec<ContainerInfo>, BlobError> {
        let personal_scope = self.personal_scope_route()?;
        self.query_all_files_page_for_scope(
            personal_scope.root_directory_id.as_str(),
            0,
            DEFAULT_QUERY_ALL_FILES_PAGE_SIZE,
            personal_scope.space_type.as_str(),
            personal_scope.family_id.as_deref(),
        )
        .await?;

        let mut containers = vec![ContainerInfo {
            name: UNICOM_ROOT_CONTAINER.to_string(),
            object_count: None,
        }];

        if let Ok(family_scope) = self.family_scope_route().await
            && self
                .query_all_files_page_for_scope(
                    family_scope.root_directory_id.as_str(),
                    0,
                    DEFAULT_QUERY_ALL_FILES_PAGE_SIZE,
                    family_scope.space_type.as_str(),
                    family_scope.family_id.as_deref(),
                )
                .await
                .is_ok()
        {
            containers.push(ContainerInfo {
                name: UNICOM_FAMILY_CONTAINER.to_string(),
                object_count: None,
            });
        }

        Ok(containers)
    }

    async fn list_objects(
        &self,
        request: ListObjectsRequest,
    ) -> Result<Vec<ObjectInfo>, BlobError> {
        let Some(container) = request.container.as_deref() else {
            return Ok(Vec::new());
        };

        let scope = self.scope_route_for_container(container).await?;
        self.list_objects_in_root(&scope, container, &request).await
    }

    async fn head_container(&self, name: &str) -> Result<ContainerInfo, BlobError> {
        let scope = self.scope_route_for_container(name).await?;
        self.query_all_files_page_for_scope(
            scope.root_directory_id.as_str(),
            0,
            1,
            scope.space_type.as_str(),
            scope.family_id.as_deref(),
        )
        .await?;

        Ok(ContainerInfo {
            name: normalize_object_key(name),
            object_count: None,
        })
    }

    async fn head_object(&self, container: &str, key: &str) -> Result<ObjectInfo, BlobError> {
        let scope = self.scope_route_for_container(container).await?;
        let provider_key = self.provider_object_key(container, key)?;
        let (entry, _) = self.resolve_object_entry(&scope, &provider_key).await?;
        Ok(entry.into_object_info(normalize_object_key(key)))
    }

    async fn get_object(&self, container: &str, key: &str) -> Result<ObjectPayload, BlobError> {
        let scope = self.scope_route_for_container(container).await?;
        let provider_key = self.provider_object_key(container, key)?;
        let (entry, _) = self.resolve_object_entry(&scope, &provider_key).await?;
        let download_url = self.download_url_for_entry(&scope, &entry).await?;
        let info = entry.into_object_info(normalize_object_key(key));
        let downloaded = self
            .get_stream(&download_url, &format!("download object {container}/{key}"))
            .await?;

        Ok(ObjectPayload {
            info,
            body: downloaded.body,
            first_response_latency_ms: Some(downloaded.first_response_latency_ms),
        })
    }

    async fn put_object(&self, request: PutObjectRequest) -> Result<PutObjectResult, BlobError> {
        let scope = self.scope_route_for_container(&request.container).await?;
        let token = self.config.token_source.load()?;
        let chunk_size = request
            .preferred_upload_part_size_bytes
            .filter(|value| *value > 0)
            .unwrap_or(self.upload_chunk_size_bytes()?);
        let provider_key = self.provider_object_key(&request.container, &request.key)?;
        let (parent_path, file_name, _) = Self::upload_file_name_and_parent(&provider_key)?;
        let content_type = request
            .content_type
            .clone()
            .or_else(|| content_type_from_name(&file_name).map(str::to_string))
            .unwrap_or_else(|| "application/octet-stream".to_string());

        let parent_directory_id = match parent_path.as_deref() {
            Some(path) => self.ensure_directory_path_for_scope(&scope, path).await?,
            None => scope.root_directory_id.clone(),
        };
        let upload = if let Some(size) = request.size {
            let upload_started_at = Instant::now();
            self.upload_known_size_body(
                upload_started_at,
                &token,
                &scope,
                &file_name,
                size,
                &content_type,
                &parent_directory_id,
                chunk_size,
                request.body,
            )
            .await?
        } else {
            let body = request.body.collect().await?;
            let upload_started_at = Instant::now();
            self.upload_known_size_body(
                upload_started_at,
                &token,
                &scope,
                &file_name,
                body.len() as u64,
                &content_type,
                &parent_directory_id,
                chunk_size,
                body.into(),
            )
            .await?
        };

        let CompletedUpload {
            last_response,
            first_response_latency_ms,
        } = upload;
        Ok(PutObjectResult {
            etag: last_response
                .etag
                .or(last_response.fid)
                .or(last_response.wc_file_id)
                .or(last_response.file_version),
            first_response_latency_ms,
        })
    }

    async fn delete_object(&self, container: &str, key: &str) -> Result<(), BlobError> {
        let scope = self.scope_route_for_container(container).await?;
        let provider_key = self.provider_object_key(container, key)?;
        let (entry, _) = self.resolve_object_entry(&scope, &provider_key).await?;
        self.delete_file_entry(&scope, &entry).await
    }

    async fn rename_object(&self, request: RenameObjectRequest) -> Result<(), BlobError> {
        let scope = self.scope_route_for_container(&request.container).await?;
        let provider_key = self.provider_object_key(&request.container, &request.key)?;
        let (entry, normalized_key) = self.resolve_object_entry(&scope, &provider_key).await?;
        let provider_new_key = self.provider_object_key(&request.container, &request.new_key)?;
        let (_, new_name, normalized_new_key) =
            Self::upload_file_name_and_parent(&provider_new_key)?;
        let source_parent = normalized_key.rsplit_once('/').map(|(parent, _)| parent);
        let destination_parent = normalized_new_key
            .rsplit_once('/')
            .map(|(parent, _)| parent);
        if source_parent != destination_parent {
            return Err(BlobError::NotImplemented(
                "Unicom rename_object currently requires staying within the same parent directory"
                    .to_string(),
            ));
        }
        self.rename_object_entry(&scope, &entry, &new_name).await
    }

    async fn copy_object(&self, request: CopyObjectRequest) -> Result<(), BlobError> {
        let source_scope = self
            .scope_route_for_container(&request.source_container)
            .await?;
        let destination_scope = self
            .scope_route_for_container(&request.destination_container)
            .await?;
        let (entry, _) = self
            .resolve_object_entry(
                &source_scope,
                &self.provider_object_key(&request.source_container, &request.source_key)?,
            )
            .await?;
        let provider_destination_key =
            self.provider_object_key(&request.destination_container, &request.destination_key)?;
        let (target_parent_path, target_name, _) =
            Self::upload_file_name_and_parent(&provider_destination_key)?;
        if entry.display_name() != Some(target_name.as_str()) {
            return Err(BlobError::NotImplemented(
                "Unicom copy_object currently requires keeping the same basename at the destination"
                    .to_string(),
            ));
        }
        let target_directory_id = match target_parent_path.as_deref() {
            Some(path) => {
                self.ensure_directory_path_for_scope(&destination_scope, path)
                    .await?
            }
            None => destination_scope.root_directory_id.clone(),
        };
        self.copy_object_entry(
            &source_scope,
            &entry,
            &destination_scope,
            &target_directory_id,
        )
        .await
    }

    async fn move_object(&self, request: MoveObjectRequest) -> Result<(), BlobError> {
        let source_scope = self
            .scope_route_for_container(&request.source_container)
            .await?;
        let destination_scope = self
            .scope_route_for_container(&request.destination_container)
            .await?;
        let (entry, _) = self
            .resolve_object_entry(
                &source_scope,
                &self.provider_object_key(&request.source_container, &request.source_key)?,
            )
            .await?;
        let provider_destination_key =
            self.provider_object_key(&request.destination_container, &request.destination_key)?;
        let (target_parent_path, target_name, _) =
            Self::upload_file_name_and_parent(&provider_destination_key)?;
        let target_directory_id = match target_parent_path.as_deref() {
            Some(path) => {
                self.ensure_directory_path_for_scope(&destination_scope, path)
                    .await?
            }
            None => destination_scope.root_directory_id.clone(),
        };
        self.move_object_entry(
            &source_scope,
            &entry,
            &destination_scope,
            &target_directory_id,
        )
        .await?;
        if entry.display_name() != Some(target_name.as_str()) {
            self.rename_object_entry(&destination_scope, &entry, &target_name)
                .await?;
        }
        Ok(())
    }
}

impl QueryAllFilesEntry {
    fn kind(&self) -> QueryAllFilesEntryKind {
        if self.is_directory() {
            QueryAllFilesEntryKind::Directory
        } else {
            QueryAllFilesEntryKind::File
        }
    }

    fn is_directory(&self) -> bool {
        self.entry_type == Some(0)
    }

    fn is_file(&self) -> bool {
        self.entry_type == Some(1)
    }

    fn display_name(&self) -> Option<&str> {
        self.name
            .as_deref()
            .or(self.file_name.as_deref())
            .or(self.directory_name.as_deref())
            .or_else(|| value_as_str(self.extra.get("name")))
            .or_else(|| value_as_str(self.extra.get("fileName")))
            .or_else(|| value_as_str(self.extra.get("directoryName")))
    }

    fn object_key(&self, folder_prefix: &str) -> Result<String, BlobError> {
        let name = self.display_name().ok_or_else(|| {
            BlobError::Upstream(format!(
                "{QUERY_ALL_FILES_OPERATION} returned a file without a name"
            ))
        })?;
        Ok(join_relative_key(folder_prefix, name))
    }

    fn size_bytes(&self) -> u64 {
        self.file_size
            .or(self.size)
            .or_else(|| value_as_u64(self.extra.get("fileSize")))
            .or_else(|| value_as_u64(self.extra.get("size")))
            .unwrap_or(0)
    }

    fn normalized_last_modified(&self) -> Option<String> {
        self.update_time
            .as_deref()
            .or(self.last_update_time.as_deref())
            .or(self.create_time.as_deref())
            .or_else(|| value_as_str(self.extra.get("updateTime")))
            .or_else(|| value_as_str(self.extra.get("lastUpdateTime")))
            .or_else(|| value_as_str(self.extra.get("createTime")))
            .and_then(normalize_upstream_timestamp)
    }

    fn resolved_content_type(&self) -> Option<String> {
        self.content_type
            .as_deref()
            .or_else(|| value_as_str(self.extra.get("contentType")))
            .map(str::to_string)
            .or_else(|| {
                self.suffix
                    .as_deref()
                    .and_then(content_type_from_suffix)
                    .map(str::to_string)
            })
    }

    fn download_identifier_candidates(&self) -> Vec<DownloadIdentifierCandidate> {
        let mut candidates = Vec::new();
        let mut seen = BTreeSet::new();
        let mut push = |label: &'static str,
                        value: Option<String>,
                        candidates: &mut Vec<DownloadIdentifierCandidate>| {
            let Some(value) = value.filter(|value| !value.trim().is_empty()) else {
                return;
            };
            if seen.insert(value.clone()) {
                candidates.push(DownloadIdentifierCandidate { label, value });
            }
        };

        push(
            "fid",
            value_as_string_like(self.extra.get("fid")),
            &mut candidates,
        );
        push(
            "fileId",
            value_as_string_like(self.extra.get("fileId"))
                .or_else(|| value_as_string_like(self.extra.get("fileID"))),
            &mut candidates,
        );
        push("id", Some(self.id.clone()), &mut candidates);

        candidates
    }

    fn into_object_info(self, key: String) -> ObjectInfo {
        ObjectInfo {
            key,
            size: self.size_bytes(),
            etag: None,
            content_type: self.resolved_content_type(),
            last_modified: self.normalized_last_modified(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QueryAllFilesEntryKind {
    Directory,
    File,
}

async fn parse_upload_chunk_response(
    response: Response,
    action: &str,
) -> Result<UploadChunkResponse, UploadChunkError> {
    let status = response.status();
    let body = response.text().await.map_err(|error| {
        UploadChunkError::Fatal(BlobError::Upstream(format!(
            "{action} returned unreadable text: {error}"
        )))
    })?;

    if !status.is_success() {
        let message = format!("{action} failed with HTTP {}: {}", status, body.trim());
        return if is_retryable_upload_status(status) {
            Err(UploadChunkError::Retryable(message))
        } else {
            Err(UploadChunkError::Fatal(BlobError::Upstream(message)))
        };
    }

    let payload = serde_json::from_str::<Value>(&body).map_err(|error| {
        UploadChunkError::Fatal(BlobError::Upstream(format!(
            "{action} returned invalid JSON: {error}"
        )))
    })?;
    let code = payload
        .get("code")
        .and_then(Value::as_i64)
        .or_else(|| {
            payload
                .get("code")
                .and_then(Value::as_str)
                .and_then(|value| value.parse::<i64>().ok())
        })
        .unwrap_or(0);
    if code != 0 {
        let message = format!(
            "{action} returned code={code}: {}",
            payload
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown upload error")
        );
        return if is_retryable_upload_code(code) {
            Err(UploadChunkError::Retryable(message))
        } else {
            Err(UploadChunkError::Fatal(BlobError::Upstream(message)))
        };
    }

    let data = payload.get("data");
    Ok(UploadChunkResponse {
        fid: find_first_string_like_for_keys(data, &["fid"]),
        wc_file_id: find_first_string_like_for_keys(data, &["wcFileId", "wc_file_id"]),
        file_version: find_first_string_like_for_keys(data, &["fileVersion", "file_version"]),
        etag: find_first_string_like_for_keys(data, &["etag", "eTag"]),
    })
}

fn is_retryable_upload_status(status: StatusCode) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
}

fn is_retryable_upload_code(code: i64) -> bool {
    code == 429 || (500..=599).contains(&code)
}

fn upload_chunk_retry_delay(attempt: u32) -> Duration {
    Duration::from_millis(DEFAULT_UNICOM_UPLOAD_CHUNK_RETRY_DELAY_MS * attempt as u64)
}

fn upload_batch_no(
    file_name: &str,
    file_size: u64,
    parent_directory_id: &str,
    space_type: &str,
) -> String {
    let mut hasher = Md5::new();
    hasher.update(file_name.as_bytes());
    hasher.update(file_size.to_string().as_bytes());
    hasher.update(parent_directory_id.as_bytes());
    hasher.update(space_type.as_bytes());
    hasher.update(current_unix_millis().to_string().as_bytes());
    format!("{:x}", hasher.finalize())
}

fn trim_objects_to_limit(objects: &mut BTreeMap<String, ObjectInfo>, limit: usize) {
    while objects.len() > limit {
        let Some(last_key) = objects.keys().next_back().cloned() else {
            break;
        };
        objects.remove(&last_key);
    }
}

fn extract_download_url(operation: &str, data: Option<Value>) -> Result<String, BlobError> {
    let Some(data) = data else {
        return Err(BlobError::Upstream(format!(
            "{operation} returned no DATA payload"
        )));
    };

    if let Ok(entries) = serde_json::from_value::<Vec<DownloadUrlEntry>>(data.clone())
        && let Some(url) = entries
            .into_iter()
            .find_map(|entry| entry.download_url.or(entry.url))
            .map(|url| url.trim().to_string())
            .filter(|url| !url.is_empty())
    {
        return Ok(url);
    }

    if let Some(url) = find_download_url(&data) {
        return Ok(url.to_string());
    }

    Err(BlobError::Upstream(format!(
        "{operation} returned DATA without a download URL"
    )))
}

fn find_download_url(value: &Value) -> Option<&str> {
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() || !trimmed.starts_with("http") {
                None
            } else {
                Some(trimmed)
            }
        }
        Value::Array(entries) => entries.iter().find_map(find_download_url),
        Value::Object(map) => value_as_str(map.get("downloadUrl"))
            .or_else(|| value_as_str(map.get("url")))
            .or_else(|| {
                [
                    "data",
                    "downloadUrls",
                    "downloadUrlList",
                    "urls",
                    "list",
                    "items",
                ]
                .into_iter()
                .filter_map(|key| map.get(key))
                .find_map(find_download_url)
            }),
        _ => None,
    }
}

fn directory_may_contain_prefix(directory_prefix: &str, prefix: &str) -> bool {
    if directory_prefix.is_empty() {
        return true;
    }

    prefix == directory_prefix
        || prefix.starts_with(&format!("{directory_prefix}/"))
        || directory_prefix.starts_with(prefix)
}

fn normalize_object_key(value: &str) -> String {
    value
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

fn elapsed_millis(started_at: Instant) -> u64 {
    started_at
        .elapsed()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn join_relative_key(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}/{name}")
    }
}

fn value_as_str(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn value_as_string_like(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Some(Value::Number(number)) => Some(number.to_string()),
        _ => None,
    }
}

fn value_as_u64(value: Option<&Value>) -> Option<u64> {
    match value {
        Some(Value::Number(number)) => number.as_u64(),
        Some(Value::String(text)) => text.trim().parse().ok(),
        _ => None,
    }
}

fn find_first_string_like_for_keys(value: Option<&Value>, keys: &[&str]) -> Option<String> {
    let value = value?;
    match value {
        Value::Object(map) => {
            for key in keys {
                if let Some(found) = value_as_string_like(map.get(*key)) {
                    return Some(found);
                }
            }
            for child in map.values() {
                if let Some(found) = find_first_string_like_for_keys(Some(child), keys) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(items) => items
            .iter()
            .find_map(|child| find_first_string_like_for_keys(Some(child), keys)),
        _ => None,
    }
}

fn normalize_upstream_timestamp(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.len() == 14 && trimmed.chars().all(|char| char.is_ascii_digit()) {
        return Some(format!(
            "{}-{}-{}T{}:{}:{}.000Z",
            &trimmed[0..4],
            &trimmed[4..6],
            &trimmed[6..8],
            &trimmed[8..10],
            &trimmed[10..12],
            &trimmed[12..14],
        ));
    }

    Some(trimmed.to_string())
}

fn content_type_from_suffix(suffix: &str) -> Option<&'static str> {
    match suffix.trim_start_matches('.').to_ascii_lowercase().as_str() {
        "txt" | "log" | "md" => Some("text/plain"),
        "json" => Some("application/json"),
        "pdf" => Some("application/pdf"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "mp4" => Some("video/mp4"),
        "mp3" => Some("audio/mpeg"),
        _ => None,
    }
}

fn content_type_from_name(name: &str) -> Option<&'static str> {
    name.rsplit_once('.')
        .and_then(|(_, suffix)| content_type_from_suffix(suffix))
}

fn classify_unicom_file_type(content_type: &str) -> Option<&'static str> {
    let content_type = content_type.trim().to_ascii_lowercase();
    if content_type.starts_with("image/") {
        Some("1")
    } else if content_type.starts_with("video/") {
        Some("2")
    } else if content_type.starts_with("audio/") {
        Some("3")
    } else if content_type.starts_with("text/")
        || matches!(
            content_type.as_str(),
            "application/json" | "application/pdf"
        )
    {
        Some("4")
    } else {
        Some("5")
    }
}

fn resumable_unique_id(file_size: u64, file_name: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(file_size.to_string().as_bytes());
    hasher.update(b":");
    hasher.update(file_name.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn deserialize_string_like<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    match value {
        Value::String(text) => Ok(text),
        Value::Number(number) => Ok(number.to_string()),
        other => Err(de::Error::custom(format!(
            "expected string-like value, got {}",
            value_kind(&other)
        ))),
    }
}

fn deserialize_optional_string_like<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(Value::Number(number)) => Ok(Some(number.to_string())),
        Some(other) => Err(de::Error::custom(format!(
            "expected optional string-like value, got {}",
            value_kind(&other)
        ))),
    }
}

fn deserialize_optional_u64_like<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number
            .as_u64()
            .ok_or_else(|| de::Error::custom("numeric value cannot be represented as u64"))
            .map(Some),
        Some(Value::String(text)) => text
            .trim()
            .parse::<u64>()
            .map(Some)
            .map_err(|error| de::Error::custom(format!("invalid u64 string: {error}"))),
        Some(other) => Err(de::Error::custom(format!(
            "expected optional u64-like value, got {}",
            value_kind(&other)
        ))),
    }
}

fn build_api_user_dispatcher_payload(
    operation: &str,
    channel: &str,
    dispatcher_client_id: &str,
    dispatcher_secret: &str,
    param_body: Value,
) -> Result<Value, BlobError> {
    if operation.trim().is_empty() {
        return Err(BlobError::Configuration(
            "dispatcher operation is empty".to_string(),
        ));
    }
    if channel.trim().is_empty() {
        return Err(BlobError::Configuration(
            "dispatcher channel is empty".to_string(),
        ));
    }
    if dispatcher_client_id.trim().is_empty() {
        return Err(BlobError::Configuration(
            "dispatcher client id is empty".to_string(),
        ));
    }

    let res_time = current_unix_millis();
    let req_seq = 100_000 + (res_time % 89_999);
    let version = "";
    let sign = dispatcher_sign(operation, res_time, req_seq, channel, version);
    let param_body = serde_json::to_string(&param_body).map_err(|error| {
        BlobError::Upstream(format!("failed to encode dispatcher payload: {error}"))
    })?;
    let encrypted_param = aes_cbc_encrypt_base64(&param_body, dispatcher_secret)?;

    Ok(json!({
        "header": {
            "key": operation,
            "resTime": res_time,
            "reqSeq": req_seq,
            "channel": channel,
            "version": version,
            "sign": sign,
        },
        "body": {
            "param": encrypted_param,
            "clientId": dispatcher_client_id,
            "secret": true,
        }
    }))
}

fn build_wohome_dispatcher_payload(
    operation: &str,
    channel: &str,
    dispatcher_client_id: &str,
    token: &str,
    param_body: Value,
    encrypted_flag_name: &str,
) -> Result<Value, BlobError> {
    if operation.trim().is_empty() {
        return Err(BlobError::Configuration(
            "dispatcher operation is empty".to_string(),
        ));
    }
    if channel.trim().is_empty() {
        return Err(BlobError::Configuration(
            "dispatcher channel is empty".to_string(),
        ));
    }
    if dispatcher_client_id.trim().is_empty() {
        return Err(BlobError::Configuration(
            "dispatcher client id is empty".to_string(),
        ));
    }
    if encrypted_flag_name.trim().is_empty() {
        return Err(BlobError::Configuration(
            "dispatcher encrypted flag name is empty".to_string(),
        ));
    }

    let mut body = match param_body {
        Value::Null => Map::new(),
        Value::Object(map) => map,
        _ => {
            return Err(BlobError::Configuration(
                "wohome dispatcher body must be a JSON object".to_string(),
            ));
        }
    };
    body.entry("clientId".to_string())
        .or_insert_with(|| Value::String(dispatcher_client_id.to_string()));

    let res_time = current_unix_millis();
    let req_seq = 100_000 + (res_time % 89_999);
    let version = "";
    let sign = dispatcher_sign(operation, res_time, req_seq, channel, version);
    let param_body = serde_json::to_string(&Value::Object(body)).map_err(|error| {
        BlobError::Upstream(format!("failed to encode dispatcher payload: {error}"))
    })?;
    let encrypted_param = aes_cbc_encrypt_base64(&param_body, token)?;

    let mut payload_body = Map::new();
    payload_body.insert("param".to_string(), Value::String(encrypted_param));
    payload_body.insert(encrypted_flag_name.to_string(), Value::Bool(true));

    Ok(json!({
        "header": {
            "key": operation,
            "resTime": res_time,
            "reqSeq": req_seq,
            "channel": channel,
            "version": version,
            "sign": sign,
        },
        "body": Value::Object(payload_body)
    }))
}

fn decode_dispatcher_data(
    style: AuthProbeStyle,
    data: Option<Value>,
    token: &str,
    dispatcher_secret: &str,
) -> Result<Option<Value>, BlobError> {
    let Some(data) = data else {
        return Ok(None);
    };

    match data {
        Value::String(ciphertext) if ciphertext.trim().is_empty() => Ok(None),
        Value::String(ciphertext) => {
            let plaintext = match style {
                AuthProbeStyle::ApiUserSecret => {
                    aes_cbc_decrypt_base64(&ciphertext, dispatcher_secret)?
                }
                AuthProbeStyle::WohomeKey | AuthProbeStyle::WohomeSecret => {
                    aes_cbc_decrypt_base64(&ciphertext, token)?
                }
            };

            let parsed =
                serde_json::from_str::<Value>(&plaintext).unwrap_or(Value::String(plaintext));
            Ok(Some(parsed))
        }
        other => Ok(Some(other)),
    }
}

/// Extracts the `RSP_CODE` value from a dispatcher `BlobError::Upstream`
/// message such as `QueryAllFiles returned RSP_CODE=9999 (...)`.
fn extract_rsp_code(error: &BlobError) -> Option<String> {
    let BlobError::Upstream(message) = error else {
        return None;
    };
    let marker = "RSP_CODE=";
    let index = message.find(marker)?;
    let rest = &message[index + marker.len()..];
    let code: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if code.is_empty() { None } else { Some(code) }
}

fn extract_user_identifiers(value: &Value) -> (Option<String>, Option<String>) {
    let user_id = value
        .get("userId")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let real_user_id = value
        .get("realUserId")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    (user_id, real_user_id)
}

fn parse_capacity_from_value(value: Option<&Value>) -> Option<StorageCapacity> {
    let value = value?;
    let total = find_first_u64_for_keys(
        value,
        &["capacity", "totalCapacity", "totalSpace", "spaceSize"],
    );
    let free = find_first_u64_for_keys(
        value,
        &["available", "free", "freeCapacity", "availableCapacity"],
    );
    let used =
        find_first_u64_for_keys(value, &["used", "usedCapacity", "usedSpace"]).or_else(|| {
            match (total, free) {
                (Some(total), Some(free)) if total >= free => Some(total - free),
                _ => None,
            }
        });

    if total.is_none() && used.is_none() && free.is_none() {
        None
    } else {
        Some(StorageCapacity {
            total_bytes: total,
            used_bytes: used,
            free_bytes: free,
        })
    }
}

fn find_first_string_for_keys(value: Option<&Value>, keys: &[&str]) -> Option<String> {
    let value = value?;
    find_first_string_for_keys_in_value(value, keys)
}

fn find_first_string_for_keys_in_value(value: &Value, keys: &[&str]) -> Option<String> {
    match value {
        Value::Object(map) => {
            for key in keys {
                if let Some(found) = map
                    .get(*key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|candidate| !candidate.is_empty())
                {
                    return Some(found.to_string());
                }
            }
            for child in map.values() {
                if let Some(found) = find_first_string_for_keys_in_value(child, keys) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(items) => items
            .iter()
            .find_map(|child| find_first_string_for_keys_in_value(child, keys)),
        _ => None,
    }
}

fn find_first_u64_for_keys(value: &Value, keys: &[&str]) -> Option<u64> {
    match value {
        Value::Object(map) => {
            for key in keys {
                if let Some(found) = value_as_u64(map.get(*key)) {
                    return Some(found);
                }
            }
            for child in map.values() {
                if let Some(found) = find_first_u64_for_keys(child, keys) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(items) => items
            .iter()
            .find_map(|child| find_first_u64_for_keys(child, keys)),
        _ => None,
    }
}

fn top_level_keys(value: Option<&Value>) -> Vec<String> {
    let Some(Value::Object(map)) = value else {
        return Vec::new();
    };

    let mut keys = map.keys().cloned().collect::<Vec<_>>();
    keys.sort();
    keys
}

fn value_kind(value: &Value) -> String {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
    .to_string()
}

fn dispatcher_sign(
    operation: &str,
    res_time: u64,
    req_seq: u64,
    channel: &str,
    version: &str,
) -> String {
    let mut hasher = Md5::new();
    hasher.update(operation.as_bytes());
    hasher.update(res_time.to_string().as_bytes());
    hasher.update(req_seq.to_string().as_bytes());
    hasher.update(channel.as_bytes());
    hasher.update(version.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn build_http_client(config: &UnicomConfig) -> Result<reqwest::Client, BlobError> {
    let mut builder = reqwest::Client::builder();
    if let Some(local_address) = config.outbound_ip_family.local_address() {
        builder = builder.local_address(local_address);
    }
    builder.build().map_err(|error| {
        BlobError::Configuration(format!("failed to build China Unicom HTTP client: {error}"))
    })
}

fn load_unicom_native_capabilities(
    path: Option<&str>,
) -> Result<BTreeMap<String, UnicomNativeCapabilitySpec>, BlobError> {
    let path = path.map(str::trim).filter(|value| !value.is_empty());
    let (raw, source_label) = match path {
        Some(path) => (
            fs::read_to_string(path).map_err(|error| {
                BlobError::Configuration(format!(
                    "failed to read Unicom native capability catalog {path}: {error}"
                ))
            })?,
            path.to_string(),
        ),
        None => (
            DEFAULT_UNICOM_NATIVE_CAPABILITY_CATALOG_JSON.to_string(),
            "embedded default".to_string(),
        ),
    };

    let catalog = serde_json::from_str::<UnicomNativeCapabilityCatalog>(&raw).map_err(|error| {
        BlobError::Configuration(format!(
            "invalid Unicom native capability catalog {source_label}: {error}"
        ))
    })?;

    if catalog.schema_version != UNICOM_NATIVE_CAPABILITY_SCHEMA_VERSION {
        return Err(BlobError::Configuration(format!(
            "unsupported Unicom native capability catalog schema_version={} from {source_label}",
            catalog.schema_version
        )));
    }

    if catalog.provider.trim() != "unicom" {
        return Err(BlobError::Configuration(format!(
            "unexpected Unicom native capability catalog provider={} from {source_label}",
            catalog.provider
        )));
    }

    let mut capabilities = BTreeMap::new();
    for capability in catalog.capabilities {
        let capability_id = capability.id.trim().to_string();
        if capability_id.is_empty() {
            return Err(BlobError::Configuration(format!(
                "Unicom native capability catalog {source_label} contains an empty capability id"
            )));
        }

        let dispatcher_operation = capability.dispatcher_operation.trim();
        if dispatcher_operation.is_empty() {
            return Err(BlobError::Configuration(format!(
                "Unicom native capability catalog {source_label} contains an empty dispatcher_operation for capability {capability_id}"
            )));
        }

        if capabilities
            .insert(capability_id.clone(), capability)
            .is_some()
        {
            return Err(BlobError::Configuration(format!(
                "duplicate Unicom native capability id in catalog {source_label}: {capability_id}"
            )));
        }
    }

    Ok(capabilities)
}

fn aes_cbc_encrypt_base64(plaintext: &str, secret: &str) -> Result<String, BlobError> {
    let key = normalize_aes128_secret(secret)?;
    let iv = normalize_aes128_iv()?;
    let mut buffer = plaintext.as_bytes().to_vec();
    let message_len = buffer.len();
    buffer.resize(message_len + 16, 0);

    let ciphertext = Aes128CbcEncryptor::new_from_slices(&key, &iv)
        .map_err(|error| BlobError::Configuration(format!("invalid AES key length: {error}")))?
        .encrypt_padded_mut::<Pkcs7>(&mut buffer, message_len)
        .map_err(|error| BlobError::Upstream(format!("AES encrypt failed: {error}")))?;

    Ok(BASE64_STANDARD.encode(ciphertext))
}

fn aes_cbc_decrypt_base64(ciphertext: &str, secret: &str) -> Result<String, BlobError> {
    let key = normalize_aes128_secret(secret)?;
    let iv = normalize_aes128_iv()?;
    let mut buffer = BASE64_STANDARD
        .decode(ciphertext)
        .map_err(|error| BlobError::Upstream(format!("invalid base64 ciphertext: {error}")))?;

    let plaintext = Aes128CbcDecryptor::new_from_slices(&key, &iv)
        .map_err(|error| BlobError::Configuration(format!("invalid AES key length: {error}")))?
        .decrypt_padded_mut::<Pkcs7>(&mut buffer)
        .map_err(|error| BlobError::Upstream(format!("AES decrypt failed: {error}")))?;

    String::from_utf8(plaintext.to_vec())
        .map_err(|error| BlobError::Upstream(format!("decrypted payload was not UTF-8: {error}")))
}

fn normalize_aes128_secret(secret: &str) -> Result<[u8; 16], BlobError> {
    let trimmed = secret.trim().as_bytes();
    if trimmed.len() < 16 {
        return Err(BlobError::Configuration(format!(
            "dispatcher secret/token must be at least 16 bytes, got {}",
            trimmed.len()
        )));
    }

    let mut key = [0_u8; 16];
    key.copy_from_slice(&trimmed[..16]);
    Ok(key)
}

fn normalize_aes128_iv() -> Result<[u8; 16], BlobError> {
    let iv = UNICOM_AES_IV.as_bytes();
    if iv.len() != 16 {
        return Err(BlobError::Configuration(format!(
            "unicom AES IV must be exactly 16 bytes, got {}",
            iv.len()
        )));
    }

    let mut normalized = [0_u8; 16];
    normalized.copy_from_slice(iv);
    Ok(normalized)
}

fn current_unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

async fn response_to_error(response: Response, action: &str) -> BlobError {
    let status = response.status();
    let body = response
        .text()
        .await
        .unwrap_or_else(|_| "<failed to read response body>".to_string());

    BlobError::Upstream(format!(
        "{action} failed with HTTP {}: {}",
        status,
        body.trim()
    ))
}

#[cfg(test)]
mod tests {
    use std::{
        collections::{BTreeMap, BTreeSet},
        sync::{Arc, Mutex},
    };

    use axum::{
        Json, Router,
        body::Body,
        extract::{Path, State},
        http::StatusCode,
        response::IntoResponse,
        routing::{get, post},
    };
    use blob_core::{
        BlobBackend, BlobError, CompletionDimensionStatus, CopyObjectRequest, HealthStatus,
        ListObjectsRequest, MoveObjectRequest, ObjectBody, OutboundIpFamily,
        ProviderCompletionAssertions, ProviderCompletionExpectation, ProviderCompletionObserved,
        PutObjectRequest, RenameObjectRequest, StorageScopeKind, TokenSource,
        assert_provider_completion,
    };
    use bytes::Bytes;
    use futures_util::stream;
    use tokio::{
        sync::mpsc,
        time::{Duration, sleep, timeout},
    };

    use super::{
        APP_QUERY_USER_OPERATION, DEFAULT_UNICOM_UPLOAD_CHUNK_SIZE_BYTES,
        DEFAULT_UNICOM_UPLOAD_FILE_FIELD_NAME, GET_DOWNLOAD_URL_OPERATION,
        GET_DOWNLOAD_URL_V2_OPERATION, GET_DOWNLOAD_URL_V3_OPERATION, QUERY_ALL_FILES_OPERATION,
        QUERY_FAMILY_GROUPS_OPERATION, UNICOM_FAMILY_CONTAINER, UNICOM_ROOT_CONTAINER,
        UnicomBlobAdapter, UnicomConfig, aes_cbc_decrypt_base64, aes_cbc_encrypt_base64,
        build_api_user_dispatcher_payload, build_wohome_dispatcher_payload, dispatcher_sign,
        extract_rsp_code,
    };
    use serde_json::{Value, json};

    const CREATE_DIRECTORY_OPERATION: &str = "CreateDirectory";
    const DELETE_FILE_OPERATION: &str = "DeleteFile";
    const RENAME_FILE_OR_DIRECTORY_OPERATION: &str = "RenameFileOrDirectory";
    const COPY_FILE_OPERATION: &str = "CopyFile";
    const MOVE_FILE_OPERATION: &str = "MoveFile";

    type MockDownloadRoutes = BTreeMap<String, BTreeMap<String, String>>;
    type MockUploadFailures = BTreeMap<u64, usize>;
    type MockQueryFailures = BTreeMap<String, (&'static str, &'static str)>;

    #[derive(Clone)]
    struct MockDispatcherState {
        token: String,
        base_url: String,
        entries_by_parent: Arc<BTreeMap<String, Vec<Value>>>,
        file_bodies_by_id: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
        download_routes_by_operation: Arc<MockDownloadRoutes>,
        created_entries_by_parent: Arc<Mutex<BTreeMap<String, Vec<Value>>>>,
        next_created_directory_id: Arc<Mutex<u64>>,
        next_created_file_id: Arc<Mutex<u64>>,
        uploads_by_unique_id: Arc<Mutex<BTreeMap<String, MockUploadAssembly>>>,
        upload_failures_by_part_index: Arc<Mutex<MockUploadFailures>>,
        query_failures: Arc<MockQueryFailures>,
        deleted_ids: Arc<Mutex<BTreeSet<String>>>,
        requests: Arc<Mutex<Vec<Value>>>,
    }

    #[derive(Clone, Debug)]
    struct MockUploadAssembly {
        file_name: String,
        parent_directory_id: String,
        scope_parent_key: String,
        total_parts: u64,
        file_size: u64,
        parts: BTreeMap<u64, Vec<u8>>,
    }

    struct MockServer {
        base_url: String,
        requests: Arc<Mutex<Vec<Value>>>,
        _task: tokio::task::JoinHandle<()>,
    }

    impl MockServer {
        async fn start(
            entries_by_parent: BTreeMap<String, Vec<Value>>,
            file_bodies_by_id: BTreeMap<String, Vec<u8>>,
            token: &str,
        ) -> Self {
            let download_routes_by_operation =
                default_download_routes_by_operation(&file_bodies_by_id);
            Self::start_with_options(
                entries_by_parent,
                file_bodies_by_id,
                download_routes_by_operation,
                MockUploadFailures::new(),
                MockQueryFailures::new(),
                token,
            )
            .await
        }

        async fn start_with_download_routes(
            entries_by_parent: BTreeMap<String, Vec<Value>>,
            file_bodies_by_id: BTreeMap<String, Vec<u8>>,
            download_routes_by_operation: MockDownloadRoutes,
            token: &str,
        ) -> Self {
            Self::start_with_options(
                entries_by_parent,
                file_bodies_by_id,
                download_routes_by_operation,
                MockUploadFailures::new(),
                MockQueryFailures::new(),
                token,
            )
            .await
        }

        async fn start_with_upload_failures(
            entries_by_parent: BTreeMap<String, Vec<Value>>,
            file_bodies_by_id: BTreeMap<String, Vec<u8>>,
            upload_failures_by_part_index: MockUploadFailures,
            token: &str,
        ) -> Self {
            let download_routes_by_operation =
                default_download_routes_by_operation(&file_bodies_by_id);
            Self::start_with_options(
                entries_by_parent,
                file_bodies_by_id,
                download_routes_by_operation,
                upload_failures_by_part_index,
                MockQueryFailures::new(),
                token,
            )
            .await
        }

        async fn start_with_query_failures(
            entries_by_parent: BTreeMap<String, Vec<Value>>,
            file_bodies_by_id: BTreeMap<String, Vec<u8>>,
            query_failure_keys: BTreeSet<String>,
            token: &str,
        ) -> Self {
            let query_failures = query_failure_keys
                .into_iter()
                .map(|key| (key, ("9999", "系统异常")))
                .collect::<MockQueryFailures>();
            Self::start_with_query_failure_responses(
                entries_by_parent,
                file_bodies_by_id,
                query_failures,
                token,
            )
            .await
        }

        async fn start_with_query_failure_responses(
            entries_by_parent: BTreeMap<String, Vec<Value>>,
            file_bodies_by_id: BTreeMap<String, Vec<u8>>,
            query_failures: MockQueryFailures,
            token: &str,
        ) -> Self {
            let download_routes_by_operation =
                default_download_routes_by_operation(&file_bodies_by_id);
            Self::start_with_options(
                entries_by_parent,
                file_bodies_by_id,
                download_routes_by_operation,
                MockUploadFailures::new(),
                query_failures,
                token,
            )
            .await
        }

        async fn start_with_options(
            entries_by_parent: BTreeMap<String, Vec<Value>>,
            file_bodies_by_id: BTreeMap<String, Vec<u8>>,
            download_routes_by_operation: MockDownloadRoutes,
            upload_failures_by_part_index: MockUploadFailures,
            query_failures: MockQueryFailures,
            token: &str,
        ) -> Self {
            let requests = Arc::new(Mutex::new(Vec::new()));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind mock dispatcher listener");
            let addr = listener.local_addr().expect("mock dispatcher local addr");
            let base_url = format!("http://{addr}");
            let state = MockDispatcherState {
                token: token.to_string(),
                base_url: base_url.clone(),
                entries_by_parent: Arc::new(entries_by_parent),
                file_bodies_by_id: Arc::new(Mutex::new(file_bodies_by_id)),
                download_routes_by_operation: Arc::new(download_routes_by_operation),
                created_entries_by_parent: Arc::new(Mutex::new(BTreeMap::new())),
                next_created_directory_id: Arc::new(Mutex::new(0)),
                next_created_file_id: Arc::new(Mutex::new(0)),
                uploads_by_unique_id: Arc::new(Mutex::new(BTreeMap::new())),
                upload_failures_by_part_index: Arc::new(Mutex::new(upload_failures_by_part_index)),
                query_failures: Arc::new(query_failures),
                deleted_ids: Arc::new(Mutex::new(BTreeSet::new())),
                requests: requests.clone(),
            };

            let app = Router::new()
                .route("/wohome/dispatcher", post(mock_dispatcher))
                .route("/openapi/client/upload2C", post(mock_upload))
                .route("/download/{id}", get(mock_download))
                .with_state(state);
            let task = tokio::spawn(async move {
                axum::serve(listener, app)
                    .await
                    .expect("mock dispatcher should stay available");
            });

            Self {
                base_url,
                requests,
                _task: task,
            }
        }

        fn requests(&self) -> Vec<Value> {
            self.requests
                .lock()
                .expect("mock dispatcher requests")
                .clone()
        }

        async fn wait_for_upload_requests(&self, min_count: usize, wait_for: Duration) {
            timeout(wait_for, async {
                loop {
                    let count = self
                        .requests()
                        .into_iter()
                        .filter(|request| request["kind"] == "upload")
                        .count();
                    if count >= min_count {
                        return;
                    }
                    sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("expected upload requests before timeout");
        }
    }

    fn default_download_routes_by_operation(
        file_bodies_by_id: &BTreeMap<String, Vec<u8>>,
    ) -> MockDownloadRoutes {
        let identity_routes = file_bodies_by_id
            .keys()
            .map(|id| (id.clone(), id.clone()))
            .collect::<BTreeMap<_, _>>();

        BTreeMap::from([
            (
                GET_DOWNLOAD_URL_OPERATION.to_string(),
                identity_routes.clone(),
            ),
            (
                GET_DOWNLOAD_URL_V2_OPERATION.to_string(),
                identity_routes.clone(),
            ),
            (GET_DOWNLOAD_URL_V3_OPERATION.to_string(), identity_routes),
        ])
    }

    fn mock_entry_name(entry: &Value) -> Option<&str> {
        entry["name"]
            .as_str()
            .or_else(|| entry["directoryName"].as_str())
            .or_else(|| entry["fileName"].as_str())
    }

    async fn mock_dispatcher(
        State(state): State<MockDispatcherState>,
        Json(payload): Json<Value>,
    ) -> Json<Value> {
        let operation = payload["header"]["key"]
            .as_str()
            .expect("dispatcher operation in mock request");

        let ciphertext = payload["body"]["param"]
            .as_str()
            .expect("encrypted request body");
        let decrypted =
            aes_cbc_decrypt_base64(ciphertext, &state.token).expect("decrypt mock request body");
        let mut request_body: Value =
            serde_json::from_str(&decrypted).expect("parse mock request body JSON");
        if let Value::Object(ref mut map) = request_body {
            map.insert(
                "__operation".to_string(),
                Value::String(operation.to_string()),
            );
        }
        state
            .requests
            .lock()
            .expect("record mock request")
            .push(request_body.clone());

        let (rsp_code, rsp_desc, response_data) = match operation {
            QUERY_ALL_FILES_OPERATION => {
                let parent_directory_id = request_body["parentDirectoryId"]
                    .as_str()
                    .expect("parentDirectoryId in mock request");
                let page_num = request_body["pageNum"]
                    .as_u64()
                    .expect("pageNum in mock request") as usize;
                let page_size = request_body["pageSize"]
                    .as_u64()
                    .expect("pageSize in mock request") as usize;
                let space_type = request_body["spaceType"].as_str().unwrap_or("0");
                let family_id = request_body["familyId"].as_str().unwrap_or("");
                let scoped_parent_key = if space_type == "1" && !family_id.is_empty() {
                    format!("family:{family_id}:{parent_directory_id}")
                } else {
                    parent_directory_id.to_string()
                };
                if let Some((code, description)) = state.query_failures.get(&scoped_parent_key) {
                    (*code, *description, None)
                } else {
                    let mut entries = state
                        .entries_by_parent
                        .get(&scoped_parent_key)
                        .or_else(|| state.entries_by_parent.get(parent_directory_id))
                        .cloned()
                        .unwrap_or_default();
                    if let Some(created_entries) = state
                        .created_entries_by_parent
                        .lock()
                        .expect("mock created entries")
                        .get(&scoped_parent_key)
                        .cloned()
                    {
                        entries.extend(created_entries);
                    }
                    let deleted_ids = state.deleted_ids.lock().expect("mock deleted id set");
                    let files = entries
                        .into_iter()
                        .filter(|entry| {
                            !entry["id"]
                                .as_str()
                                .is_some_and(|id| deleted_ids.contains(id))
                        })
                        .skip(page_num * page_size)
                        .take(page_size)
                        .collect::<Vec<_>>();
                    (
                        "0000",
                        "成功",
                        Some(json!({
                            "files": files,
                            "systemDirs": [],
                        })),
                    )
                }
            }
            APP_QUERY_USER_OPERATION => (
                "0000",
                "成功",
                Some(json!({
                    "userId": "mock-user",
                    "realUserId": "mock-real-user",
                    "usageInfo": {
                        "capacity": 2048u64,
                        "available": 512u64,
                    }
                })),
            ),
            QUERY_FAMILY_GROUPS_OPERATION => (
                "0000",
                "成功",
                Some(json!({
                    "familyGroups": [
                        {
                            "familyId": "family-001",
                            "name": "Mock Family"
                        }
                    ]
                })),
            ),
            GET_DOWNLOAD_URL_OPERATION
            | GET_DOWNLOAD_URL_V2_OPERATION
            | GET_DOWNLOAD_URL_V3_OPERATION => {
                let fid_list = request_body["fidList"]
                    .as_array()
                    .expect("fidList in mock download request");
                let Some(identifier) = fid_list.iter().find_map(Value::as_str) else {
                    panic!("mock download request should contain a string identifier");
                };
                match state
                    .download_routes_by_operation
                    .get(operation)
                    .and_then(|routes| routes.get(identifier))
                    .cloned()
                    .or_else(|| {
                        state
                            .file_bodies_by_id
                            .lock()
                            .expect("mock file bodies")
                            .contains_key(identifier)
                            .then(|| identifier.to_string())
                    }) {
                    Some(target_id) => (
                        "0000",
                        "成功",
                        Some(Value::Array(vec![json!({
                            "downloadUrl": format!("{}/download/{}", state.base_url, target_id)
                        })])),
                    ),
                    None => ("9999", "系统异常", None),
                }
            }
            CREATE_DIRECTORY_OPERATION => {
                let parent_directory_id = request_body["parentDirectoryId"]
                    .as_str()
                    .expect("parentDirectoryId in mock create request");
                let directory_name = request_body["directoryName"]
                    .as_str()
                    .expect("directoryName in mock create request");
                let space_type = request_body["spaceType"].as_str().unwrap_or("0");
                let family_id = request_body["familyId"].as_str().unwrap_or("");
                let scoped_parent_key = if space_type == "1" && !family_id.is_empty() {
                    format!("family:{family_id}:{parent_directory_id}")
                } else {
                    parent_directory_id.to_string()
                };

                let mut visible_entries = state
                    .entries_by_parent
                    .get(&scoped_parent_key)
                    .or_else(|| state.entries_by_parent.get(parent_directory_id))
                    .cloned()
                    .unwrap_or_default();
                if let Some(created_entries) = state
                    .created_entries_by_parent
                    .lock()
                    .expect("mock created entries")
                    .get(&scoped_parent_key)
                    .cloned()
                {
                    visible_entries.extend(created_entries);
                }

                if let Some(existing) = visible_entries.into_iter().find(|entry| {
                    entry["type"].as_u64() == Some(0)
                        && mock_entry_name(entry).is_some_and(|name| name == directory_name)
                }) {
                    (
                        "0000",
                        "成功",
                        Some(json!({
                            "id": existing["id"].clone(),
                            "directoryName": directory_name,
                        })),
                    )
                } else {
                    let mut next_id = state
                        .next_created_directory_id
                        .lock()
                        .expect("mock next created directory id");
                    *next_id += 1;
                    let created_id = format!("created-dir-{}", *next_id);
                    drop(next_id);

                    let created_entry = json!({
                        "id": created_id,
                        "name": directory_name,
                        "type": 0,
                        "parentDirectoryId": parent_directory_id,
                    });
                    state
                        .created_entries_by_parent
                        .lock()
                        .expect("mock created entries")
                        .entry(scoped_parent_key)
                        .or_default()
                        .push(created_entry.clone());

                    (
                        "0000",
                        "成功",
                        Some(json!({
                            "id": created_entry["id"].clone(),
                            "directoryName": directory_name,
                        })),
                    )
                }
            }
            DELETE_FILE_OPERATION => {
                let dir_ids = request_body["dirList"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|value| value.as_str().map(str::to_string))
                    .collect::<Vec<_>>();
                let file_ids = request_body["fileList"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|value| value.as_str().map(str::to_string))
                    .collect::<Vec<_>>();
                let mut deleted_ids = state.deleted_ids.lock().expect("mock deleted id set");
                for id in dir_ids.iter().chain(file_ids.iter()) {
                    deleted_ids.insert(id.clone());
                }
                ("0000", "成功", Some(json!({ "deleted": true })))
            }
            RENAME_FILE_OR_DIRECTORY_OPERATION | COPY_FILE_OPERATION | MOVE_FILE_OPERATION => {
                ("0000", "成功", Some(json!({ "ok": true })))
            }
            other => panic!("unexpected mock dispatcher operation: {other}"),
        };
        let encrypted_response = response_data
            .map(|response_data| {
                Value::String(
                    aes_cbc_encrypt_base64(
                        &serde_json::to_string(&response_data).expect("encode mock response"),
                        &state.token,
                    )
                    .expect("encrypt mock response"),
                )
            })
            .unwrap_or(Value::Null);

        Json(json!({
            "STATUS": "200",
            "RSP": {
                "RSP_CODE": rsp_code,
                "RSP_DESC": rsp_desc,
                "DATA": encrypted_response,
            }
        }))
    }

    async fn mock_download(
        State(state): State<MockDispatcherState>,
        Path(id): Path<String>,
    ) -> impl IntoResponse {
        match state
            .file_bodies_by_id
            .lock()
            .expect("mock file bodies")
            .get(&id)
        {
            Some(body) => ResponseTuple(StatusCode::OK, body.clone()),
            None => ResponseTuple(StatusCode::NOT_FOUND, Vec::new()),
        }
    }

    async fn mock_upload(
        State(state): State<MockDispatcherState>,
        mut multipart: axum::extract::Multipart,
    ) -> Json<Value> {
        let mut fields = BTreeMap::new();
        let mut file_bytes = Vec::new();
        let mut file_field_name = None;

        while let Some(field) = multipart
            .next_field()
            .await
            .expect("parse mock upload field")
        {
            let name = field.name().unwrap_or("").to_string();
            if name == DEFAULT_UNICOM_UPLOAD_FILE_FIELD_NAME {
                file_field_name = Some(name);
                file_bytes = field
                    .bytes()
                    .await
                    .expect("read mock upload file bytes")
                    .to_vec();
            } else {
                fields.insert(
                    name,
                    field.text().await.expect("read mock upload field text"),
                );
            }
        }

        let unique_id = fields
            .get("uniqueId")
            .cloned()
            .unwrap_or_else(|| "missing-unique-id".to_string());
        let file_name = fields
            .get("fileName")
            .cloned()
            .unwrap_or_else(|| "missing-name".to_string());
        let parent_directory_id = fields
            .get("directoryId")
            .cloned()
            .unwrap_or_else(|| "0".to_string());
        let total_parts = fields
            .get("totalPart")
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(1);
        let part_index = fields
            .get("partIndex")
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(1);
        let file_size = fields
            .get("fileSize")
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(file_bytes.len() as u64);
        let file_info = fields.get("fileInfo").cloned().unwrap_or_default();
        let space_type = fields
            .get("spaceType")
            .cloned()
            .unwrap_or_else(|| "0".to_string());
        let family_id = fields.get("familyId").cloned().unwrap_or_default();
        let scope_parent_key = if space_type == "1" && !family_id.trim().is_empty() {
            format!("family:{family_id}:{parent_directory_id}")
        } else {
            parent_directory_id.clone()
        };

        state
            .requests
            .lock()
            .expect("record mock request")
            .push(json!({
                "kind": "upload",
                "uniqueId": unique_id,
                "fileName": file_name,
                "directoryId": parent_directory_id,
                "totalPart": total_parts,
                "partIndex": part_index,
                "partSize": fields.get("partSize").cloned().unwrap_or_default(),
                "fileSize": file_size,
                "channel": fields.get("channel").cloned().unwrap_or_default(),
                "fileInfo": file_info,
                "fileBytes": file_bytes.len(),
                "fileFieldName": file_field_name,
                "spaceType": space_type,
                "familyId": family_id,
            }));

        let should_fail = {
            let mut failures = state
                .upload_failures_by_part_index
                .lock()
                .expect("mock upload failures");
            match failures.get_mut(&part_index) {
                Some(remaining) if *remaining > 0 => {
                    *remaining -= 1;
                    true
                }
                _ => false,
            }
        };
        if should_fail {
            return Json(json!({
                "code": 503,
                "message": "transient upload failure"
            }));
        }

        let mut uploads = state.uploads_by_unique_id.lock().expect("mock uploads");
        let completed_upload = {
            let upload = uploads
                .entry(unique_id.clone())
                .or_insert_with(|| MockUploadAssembly {
                    file_name: file_name.clone(),
                    parent_directory_id: parent_directory_id.clone(),
                    scope_parent_key: scope_parent_key.clone(),
                    total_parts,
                    file_size,
                    parts: BTreeMap::new(),
                });
            upload.parts.insert(part_index, file_bytes);
            if part_index >= upload.total_parts || upload.parts.len() as u64 >= upload.total_parts {
                let mut body = Vec::new();
                for chunk in upload.parts.values() {
                    body.extend_from_slice(chunk);
                }
                Some((
                    upload.file_name.clone(),
                    upload.parent_directory_id.clone(),
                    upload.scope_parent_key.clone(),
                    upload.file_size,
                    body,
                ))
            } else {
                None
            }
        };

        if let Some((
            upload_file_name,
            upload_parent_directory_id,
            upload_scope_parent_key,
            upload_file_size,
            body,
        )) = completed_upload
        {
            uploads.remove(&unique_id);
            let mut next_file_id = state
                .next_created_file_id
                .lock()
                .expect("mock next created file id");
            *next_file_id += 1;
            let created_id = format!("created-file-{}", *next_file_id);
            drop(next_file_id);
            let suffix = upload_file_name
                .rsplit_once('.')
                .map(|(_, suffix)| suffix.to_string())
                .unwrap_or_default();

            let created_entry = json!({
                "id": created_id.clone(),
                "name": upload_file_name,
                "type": 1,
                "parentDirectoryId": upload_parent_directory_id,
                "fileSize": upload_file_size,
                "updateTime": "20260426120000",
                "suffix": suffix,
            });
            state
                .created_entries_by_parent
                .lock()
                .expect("mock created entries")
                .entry(upload_scope_parent_key)
                .or_default()
                .push(created_entry);

            state
                .file_bodies_by_id
                .lock()
                .expect("mock file bodies")
                .insert(created_id.clone(), body);

            return Json(json!({
                "code": 0,
                "message": "ok",
                "data": {
                    "fid": created_id,
                    "wcFileId": format!("wc-{unique_id}"),
                    "fileVersion": "1"
                }
            }));
        }

        Json(json!({
            "code": 0,
            "message": "ok",
            "data": {
                "partIndex": part_index,
                "totalPart": total_parts
            }
        }))
    }

    struct ResponseTuple(StatusCode, Vec<u8>);

    impl IntoResponse for ResponseTuple {
        fn into_response(self) -> axum::response::Response {
            (self.0, Body::from(self.1)).into_response()
        }
    }

    fn mock_unicom_adapter(base_url: &str, token: &str) -> UnicomBlobAdapter {
        UnicomBlobAdapter::new(UnicomConfig {
            base_url: base_url.to_string(),
            token_source: TokenSource::Static {
                bearer: token.to_string(),
            },
            outbound_ip_family: OutboundIpFamily::Auto,
            cookie_header: None,
            user_agent: "carrier-cloud-blob-gateway/test".to_string(),
            browser_profile: None,
            request_timeout_secs: 10,
            request_origin: Some("https://pan.wo.cn".to_string()),
            request_referer: Some("https://pan.wo.cn/".to_string()),
            request_header_client_id: "1001000021".to_string(),
            request_header_app_version: "5g-h5".to_string(),
            dispatcher_client_id: "1001000021".to_string(),
            dispatcher_channel: "wohome".to_string(),
            dispatcher_secret: "Py1J67PAQoCb8Iel".to_string(),
            refresh_token: None,
            refresh_client_id: None,
            refresh_client_secret: None,
            refresh_on_rsp_codes: None,
            health_probe_operation: QUERY_ALL_FILES_OPERATION.to_string(),
            health_probe_style: "wohome-secret".to_string(),
            health_probe_body_json:
                "{\"spaceType\":\"0\",\"parentDirectoryId\":\"0\",\"pageNum\":0,\"pageSize\":50,\"sortRule\":0}"
                    .to_string(),
            family_id: None,
            family_space_type: "1".to_string(),
            family_root_directory_id: "0".to_string(),
            root_prefix: None,
            upload_url: format!("{base_url}/openapi/client/upload2C"),
            upload_chunk_size_bytes: DEFAULT_UNICOM_UPLOAD_CHUNK_SIZE_BYTES,
            max_single_upload_bytes: None,
            max_single_download_bytes: None,
            native_capability_catalog_path: None,
        })
        .expect("unicom test adapter should build")
    }

    fn mock_unicom_adapter_with_chunk_size(
        base_url: &str,
        token: &str,
        upload_chunk_size_bytes: u64,
    ) -> UnicomBlobAdapter {
        UnicomBlobAdapter::new(UnicomConfig {
            upload_chunk_size_bytes,
            ..mock_unicom_adapter(base_url, token).config
        })
        .expect("unicom test adapter should build")
    }

    fn mock_unicom_adapter_with_root_prefix(
        base_url: &str,
        token: &str,
        root_prefix: &str,
    ) -> UnicomBlobAdapter {
        UnicomBlobAdapter::new(UnicomConfig {
            root_prefix: Some(root_prefix.to_string()),
            ..mock_unicom_adapter(base_url, token).config
        })
        .expect("unicom test adapter should build")
    }

    #[test]
    fn user_visible_object_key_strips_managed_prefix() {
        let adapter = mock_unicom_adapter_with_root_prefix("http://x", "t", "ccbg-managed");
        let managed = format!("ccbg-managed/{UNICOM_ROOT_CONTAINER}/folder/file.txt");
        assert_eq!(
            adapter
                .user_visible_object_key(UNICOM_ROOT_CONTAINER, &managed)
                .expect("stripped key"),
            "folder/file.txt"
        );
    }

    #[test]
    fn user_visible_object_key_rejects_outside_managed_root() {
        let adapter = mock_unicom_adapter_with_root_prefix("http://x", "t", "ccbg-managed");
        let foreign = format!("foreign-root/{UNICOM_ROOT_CONTAINER}/folder/file.txt");
        assert!(
            adapter
                .user_visible_object_key(UNICOM_ROOT_CONTAINER, &foreign)
                .is_err()
        );
    }

    #[test]
    fn user_visible_object_key_rejects_empty_key() {
        let adapter = mock_unicom_adapter_with_root_prefix("http://x", "t", "ccbg-managed");
        assert!(
            adapter
                .user_visible_object_key(UNICOM_ROOT_CONTAINER, "")
                .is_err()
        );
    }

    #[test]
    fn user_visible_object_key_rejects_empty_strip_result() {
        let adapter = mock_unicom_adapter_with_root_prefix("http://x", "t", "ccbg-managed");
        let folder_marker = format!("ccbg-managed/{UNICOM_ROOT_CONTAINER}/");
        assert!(
            adapter
                .user_visible_object_key(UNICOM_ROOT_CONTAINER, &folder_marker)
                .is_err()
        );
    }

    fn sample_entries() -> BTreeMap<String, Vec<Value>> {
        BTreeMap::from([
            (
                "0".to_string(),
                vec![
                    json!({
                        "id": "dir-docs",
                        "name": "docs",
                        "type": 0,
                        "parentDirectoryId": "0",
                    }),
                    json!({
                        "id": "dir-media",
                        "name": "media",
                        "type": 0,
                        "parentDirectoryId": "0",
                    }),
                    json!({
                        "id": "dir-docs-archive",
                        "name": "docs-archive",
                        "type": 0,
                        "parentDirectoryId": "0",
                    }),
                    json!({
                        "id": "file-root",
                        "name": "zzz-root.txt",
                        "type": 1,
                        "parentDirectoryId": "0",
                        "fileSize": "7",
                        "updateTime": "20260425101010",
                        "suffix": "txt",
                    }),
                ],
            ),
            (
                "dir-docs".to_string(),
                vec![
                    json!({
                        "id": "file-alpha",
                        "name": "alpha.txt",
                        "type": 1,
                        "parentDirectoryId": "dir-docs",
                        "fileSize": 5,
                        "updateTime": "20260425123045",
                        "suffix": "txt",
                    }),
                    json!({
                        "id": "file-beta",
                        "name": "beta.json",
                        "type": 1,
                        "parentDirectoryId": "dir-docs",
                        "fileSize": "6",
                        "updateTime": "20260425123100",
                        "suffix": "json",
                    }),
                    json!({
                        "id": "dir-nested",
                        "name": "nested",
                        "type": 0,
                        "parentDirectoryId": "dir-docs",
                    }),
                ],
            ),
            (
                "dir-nested".to_string(),
                vec![json!({
                    "id": "file-zeta",
                    "name": "zeta.log",
                    "type": 1,
                    "parentDirectoryId": "dir-nested",
                    "fileSize": 9,
                    "updateTime": "20260425150000",
                    "suffix": "log",
                })],
            ),
            (
                "dir-docs-archive".to_string(),
                vec![json!({
                    "id": "file-archive",
                    "name": "old.txt",
                    "type": 1,
                    "parentDirectoryId": "dir-docs-archive",
                    "fileSize": 8,
                    "updateTime": "20260425110000",
                    "suffix": "txt",
                })],
            ),
            (
                "dir-media".to_string(),
                vec![json!({
                    "id": "file-photo",
                    "name": "photo.png",
                    "type": 1,
                    "parentDirectoryId": "dir-media",
                    "fileSize": 11,
                    "updateTime": "20260425140000",
                    "suffix": "png",
                })],
            ),
            (
                "family:family-001:0".to_string(),
                vec![
                    json!({
                        "id": "family-dir",
                        "name": "shared",
                        "type": 0,
                        "parentDirectoryId": "0",
                    }),
                    json!({
                        "id": "family-file",
                        "name": "family-note.txt",
                        "type": 1,
                        "parentDirectoryId": "0",
                        "fileSize": 12,
                        "updateTime": "20260425170000",
                        "suffix": "txt",
                    }),
                ],
            ),
        ])
    }

    fn sample_file_bodies() -> BTreeMap<String, Vec<u8>> {
        BTreeMap::from([
            ("file-root".to_string(), b"root!!!".to_vec()),
            ("file-alpha".to_string(), b"alpha".to_vec()),
            ("file-beta".to_string(), b"123456".to_vec()),
            ("file-zeta".to_string(), b"123456789".to_vec()),
            ("file-photo".to_string(), b"hello-photo".to_vec()),
            ("file-archive".to_string(), b"old-arch".to_vec()),
            ("family-file".to_string(), b"family-notes".to_vec()),
        ])
    }

    #[test]
    fn dispatcher_sign_matches_frontend_formula() {
        assert_eq!(
            dispatcher_sign("AppQueryUser", 1_714_212_345_678, 123_456, "api-user", ""),
            "b153e4d2392c71a96a445185ef8fa315"
        );
    }

    #[test]
    fn aes_roundtrip_truncates_long_secret_like_frontend() {
        let plaintext = r#"{"directoryId":"0","clientId":"1001000021"}"#;
        let secret = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let encrypted = aes_cbc_encrypt_base64(plaintext, secret).expect("encrypt payload");
        assert_eq!(
            aes_cbc_decrypt_base64(&encrypted, secret).expect("decrypt payload"),
            plaintext
        );
    }

    #[test]
    fn decrypts_real_query_all_files_payload() {
        let ciphertext = "YwYbyyw2efzIt1qglFdM/Qcammj3gHr+9rxpwAoNRg2I4xtpo5kgni1XbpZKC4SS8gP6YohCOr0Z8tb+gJIDOq3MVcKpojBSD2YYqgAGBfUnDg524lRzKzrTpaIKDT3R6mASeabxDgpbkh/a5qCCGQ==";
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let plaintext =
            aes_cbc_decrypt_base64(ciphertext, token).expect("decrypt real QueryAllFiles request");
        assert_eq!(
            plaintext,
            r#"{"spaceType":"0","parentDirectoryId":"0","pageNum":0,"pageSize":50,"sortRule":0,"clientId":"1001000021"}"#
        );
    }

    #[test]
    fn wohome_secret_payload_encrypts_client_id_inside_body() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let payload = build_wohome_dispatcher_payload(
            "GetSearchDirectory",
            "wohome",
            "1001000021",
            token,
            json!({ "directoryId": "0" }),
            "secret",
        )
        .expect("build payload");

        assert_eq!(payload["header"]["key"], "GetSearchDirectory");
        assert_eq!(payload["body"]["secret"], Value::Bool(true));
        assert!(payload["body"].get("clientId").is_none());

        let ciphertext = payload["body"]["param"]
            .as_str()
            .expect("ciphertext in payload");
        let decrypted =
            aes_cbc_decrypt_base64(ciphertext, token).expect("decrypt wohome dispatcher payload");
        let decrypted: Value =
            serde_json::from_str(&decrypted).expect("parse wohome decrypted body");

        assert_eq!(decrypted["directoryId"], "0");
        assert_eq!(decrypted["clientId"], "1001000021");
    }

    #[test]
    fn api_user_payload_keeps_client_id_outside_ciphertext() {
        let payload = build_api_user_dispatcher_payload(
            "AppQueryUser",
            "api-user",
            "1001000003",
            "Py1J67PAQoCb8Iel",
            json!({ "accessToken": "abc" }),
        )
        .expect("build payload");

        assert_eq!(payload["body"]["clientId"], "1001000003");
        assert_eq!(payload["body"]["secret"], Value::Bool(true));

        let ciphertext = payload["body"]["param"]
            .as_str()
            .expect("ciphertext in payload");
        let decrypted = aes_cbc_decrypt_base64(ciphertext, "Py1J67PAQoCb8Iel")
            .expect("decrypt api-user dispatcher payload");
        let decrypted: Value =
            serde_json::from_str(&decrypted).expect("parse api-user decrypted body");

        assert_eq!(decrypted["accessToken"], "abc");
    }

    #[tokio::test]
    async fn list_containers_exposes_root_bucket_and_uses_query_all_files() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let server = MockServer::start(sample_entries(), sample_file_bodies(), token).await;
        let adapter = mock_unicom_adapter(&server.base_url, token);

        let containers = adapter
            .list_containers()
            .await
            .expect("list mock Unicom containers");

        assert_eq!(containers.len(), 2);
        assert_eq!(containers[0].name, UNICOM_ROOT_CONTAINER);
        assert_eq!(containers[1].name, UNICOM_FAMILY_CONTAINER);

        let requests = server.requests();
        assert!(
            requests
                .iter()
                .any(|request| request["__operation"] == QUERY_FAMILY_GROUPS_OPERATION)
        );
        assert!(requests.iter().any(
            |request| request["__operation"] == QUERY_ALL_FILES_OPERATION
                && request["spaceType"] == "0"
        ));
        assert!(requests.iter().any(
            |request| request["__operation"] == QUERY_ALL_FILES_OPERATION
                && request["spaceType"] == "1"
                && request["familyId"] == "family-001"
        ));
    }

    #[tokio::test]
    async fn health_reports_personal_and_family_scopes() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let server = MockServer::start(sample_entries(), sample_file_bodies(), token).await;
        let adapter = mock_unicom_adapter(&server.base_url, token);

        let health = adapter
            .health()
            .await
            .expect("unicom health should succeed");

        assert!(matches!(health.status, HealthStatus::Healthy));
        assert_eq!(health.scopes.len(), 2);
        assert_eq!(health.scopes[0].kind, StorageScopeKind::Personal);
        assert!(health.scopes[0].writable);
        assert_eq!(
            health.scopes[0]
                .capacity
                .as_ref()
                .and_then(|capacity| capacity.total_bytes),
            Some(2048)
        );
        assert_eq!(health.scopes[1].kind, StorageScopeKind::Family);
        assert!(health.scopes[1].writable);
        assert_eq!(
            health.scopes[1].container.as_deref(),
            Some(UNICOM_FAMILY_CONTAINER)
        );
        assert!(
            health
                .notes
                .iter()
                .any(|note| note.contains("family_root_entry_count=2"))
        );

        let operations = server
            .requests()
            .into_iter()
            .filter_map(|request| request["__operation"].as_str().map(str::to_string))
            .collect::<Vec<_>>();
        assert!(
            operations
                .iter()
                .any(|operation| operation == APP_QUERY_USER_OPERATION)
        );
        assert!(
            operations
                .iter()
                .any(|operation| operation == QUERY_FAMILY_GROUPS_OPERATION)
        );
    }

    #[tokio::test]
    async fn health_degrades_when_family_scope_probe_fails_after_personal_scope_succeeds() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let server = MockServer::start_with_query_failures(
            sample_entries(),
            sample_file_bodies(),
            BTreeSet::from(["family:family-001:0".to_string()]),
            token,
        )
        .await;
        let adapter = mock_unicom_adapter(&server.base_url, token);

        let health = adapter
            .health()
            .await
            .expect("unicom health should still return payload");

        assert!(matches!(health.status, HealthStatus::Degraded));
        assert_eq!(health.scopes.len(), 1);
        assert_eq!(health.scopes[0].kind, StorageScopeKind::Personal);
        assert!(
            health
                .notes
                .iter()
                .any(|note| note.contains("family_root_probe_failed="))
        );
    }

    #[tokio::test]
    async fn health_surfaces_remediation_for_unicom_invalid_login_rsp_code() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let server = MockServer::start_with_query_failure_responses(
            sample_entries(),
            sample_file_bodies(),
            BTreeMap::from([("0".to_string(), ("1001", "无效登录信息"))]),
            token,
        )
        .await;
        let adapter = mock_unicom_adapter(&server.base_url, token);

        let health = adapter
            .health()
            .await
            .expect("unicom health should return invalid-login payload");

        assert!(
            health
                .notes
                .iter()
                .any(|note| note.contains("RSP_CODE=1001"))
        );
        assert!(
            health
                .notes
                .iter()
                .any(|note| note.contains("remediation=China Unicom token is likely stale"))
        );
    }

    #[tokio::test]
    async fn provider_completion_report_marks_unicom_as_full() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let server = MockServer::start(sample_entries(), sample_file_bodies(), token).await;
        let adapter = mock_unicom_adapter(&server.base_url, token);
        let health = adapter.health().await.expect("unicom health");
        let capabilities = adapter.capabilities();

        let report = assert_provider_completion(
            "unicom",
            ProviderCompletionExpectation {
                auth_session: CompletionDimensionStatus::Full,
                scope_discovery: CompletionDimensionStatus::Full,
                native_read_path: CompletionDimensionStatus::Full,
                native_write_path: CompletionDimensionStatus::Full,
                object_actions: CompletionDimensionStatus::Full,
                health_catalog_docs: CompletionDimensionStatus::Full,
            },
            ProviderCompletionObserved {
                health,
                capabilities,
                auth_material_confirmed: true,
                native_read_roundtrip: true,
                native_write_roundtrip: true,
                create_directory_supported: true,
                writable_scope_coverage: CompletionDimensionStatus::Full,
                supports_rename: true,
                supports_copy: true,
                supports_move: true,
                probe_catalog_confirmed: true,
                capability_catalog_present: true,
                browser_flow_catalog_present: true,
                docs_synced: true,
            },
            ProviderCompletionAssertions { strict: true },
        );
        assert_eq!(report.coverage_full, 6);
    }

    #[tokio::test]
    async fn list_objects_recurses_and_applies_prefix_limit() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let server = MockServer::start(sample_entries(), sample_file_bodies(), token).await;
        let adapter = mock_unicom_adapter(&server.base_url, token);

        let all_objects = adapter
            .list_objects(ListObjectsRequest {
                container: Some(UNICOM_ROOT_CONTAINER.to_string()),
                prefix: None,
                limit: None,
            })
            .await
            .expect("list all mock Unicom objects");

        let all_keys = all_objects
            .iter()
            .map(|object| object.key.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            all_keys,
            vec![
                "docs-archive/old.txt",
                "docs/alpha.txt",
                "docs/beta.json",
                "docs/nested/zeta.log",
                "media/photo.png",
                "zzz-root.txt",
            ]
        );
        assert_eq!(all_objects[1].size, 5);
        assert_eq!(
            all_objects[1].last_modified.as_deref(),
            Some("2026-04-25T12:30:45.000Z")
        );
        assert_eq!(all_objects[1].content_type.as_deref(), Some("text/plain"));

        let limited_objects = adapter
            .list_objects(ListObjectsRequest {
                container: Some(UNICOM_ROOT_CONTAINER.to_string()),
                prefix: Some("docs/".to_string()),
                limit: Some(1),
            })
            .await
            .expect("list mock Unicom objects with prefix and limit");

        assert_eq!(limited_objects.len(), 1);
        assert_eq!(limited_objects[0].key, "docs/alpha.txt");

        let requests = server.requests();
        let requested_parents = requests
            .iter()
            .filter_map(|request| request["parentDirectoryId"].as_str())
            .collect::<Vec<_>>();
        assert!(requested_parents.contains(&"0"));
        assert!(requested_parents.contains(&"dir-docs"));
        assert!(requested_parents.contains(&"dir-nested"));
    }

    #[tokio::test]
    async fn list_objects_prefix_is_segment_boundary_aware() {
        // Regression (finding #10): prefix "docs/" must match only the "docs"
        // directory, not the sibling "docs-archive" directory.
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let server = MockServer::start(sample_entries(), sample_file_bodies(), token).await;
        let adapter = mock_unicom_adapter(&server.base_url, token);

        // Exact directory prefix (with trailing slash) must not leak the sibling.
        let with_trailing_slash = adapter
            .list_objects(ListObjectsRequest {
                container: Some(UNICOM_ROOT_CONTAINER.to_string()),
                prefix: Some("docs/".to_string()),
                limit: None,
            })
            .await
            .expect("list with docs/ prefix should succeed")
            .into_iter()
            .map(|object| object.key)
            .collect::<Vec<_>>();
        assert_eq!(
            with_trailing_slash,
            vec!["docs/alpha.txt", "docs/beta.json", "docs/nested/zeta.log"]
        );

        // No trailing slash, exact directory name: per S3 raw-substring prefix
        // semantics this ALSO matches the sibling "docs-archive" subtree, so
        // both are returned. Callers wanting only the "docs" directory must
        // pass "docs/" (with the trailing slash).
        let no_slash = adapter
            .list_objects(ListObjectsRequest {
                container: Some(UNICOM_ROOT_CONTAINER.to_string()),
                prefix: Some("docs".to_string()),
                limit: None,
            })
            .await
            .expect("list with docs prefix should succeed")
            .into_iter()
            .map(|object| object.key)
            .collect::<Vec<_>>();
        assert_eq!(
            no_slash,
            vec![
                "docs-archive/old.txt",
                "docs/alpha.txt",
                "docs/beta.json",
                "docs/nested/zeta.log",
            ]
        );

        // A raw sibling name must still be reachable via its own prefix.
        let archive = adapter
            .list_objects(ListObjectsRequest {
                container: Some(UNICOM_ROOT_CONTAINER.to_string()),
                prefix: Some("docs-archive/".to_string()),
                limit: None,
            })
            .await
            .expect("list with docs-archive/ prefix should succeed")
            .into_iter()
            .map(|object| object.key)
            .collect::<Vec<_>>();
        assert_eq!(archive, vec!["docs-archive/old.txt"]);

        // Empty prefix matches everything (directory walk must be unrestricted).
        let all = adapter
            .list_objects(ListObjectsRequest {
                container: Some(UNICOM_ROOT_CONTAINER.to_string()),
                prefix: None,
                limit: None,
            })
            .await
            .expect("list all should succeed")
            .into_iter()
            .map(|object| object.key)
            .collect::<Vec<_>>();
        assert_eq!(all.len(), 6);
        assert!(all.contains(&"docs/alpha.txt".to_string()));
        assert!(all.contains(&"docs-archive/old.txt".to_string()));

        // A file-prefix (partial object key) still works as a plain substring prefix.
        let file_prefix = adapter
            .list_objects(ListObjectsRequest {
                container: Some(UNICOM_ROOT_CONTAINER.to_string()),
                prefix: Some("docs/alpha".to_string()),
                limit: None,
            })
            .await
            .expect("list with partial file prefix should succeed")
            .into_iter()
            .map(|object| object.key)
            .collect::<Vec<_>>();
        assert_eq!(file_prefix, vec!["docs/alpha.txt"]);
    }

    #[tokio::test]
    async fn family_container_routes_list_and_read_through_family_scope() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let server = MockServer::start(sample_entries(), sample_file_bodies(), token).await;
        let adapter = mock_unicom_adapter(&server.base_url, token);

        let objects = adapter
            .list_objects(ListObjectsRequest {
                container: Some(UNICOM_FAMILY_CONTAINER.to_string()),
                prefix: None,
                limit: None,
            })
            .await
            .expect("family objects should list");
        assert_eq!(
            objects
                .into_iter()
                .map(|object| object.key)
                .collect::<Vec<_>>(),
            vec!["family-note.txt".to_string()]
        );

        let payload = adapter
            .get_object(UNICOM_FAMILY_CONTAINER, "family-note.txt")
            .await
            .expect("family object should download");
        assert_eq!(
            payload
                .body
                .collect()
                .await
                .expect("body should collect")
                .as_ref(),
            b"family-notes"
        );

        let requests = server.requests();
        let family_queries = requests
            .iter()
            .filter(|request| request["__operation"] == QUERY_ALL_FILES_OPERATION)
            .filter(|request| request["spaceType"] == "1")
            .collect::<Vec<_>>();
        assert!(
            family_queries
                .iter()
                .any(|request| request["parentDirectoryId"] == "0"
                    && request["familyId"] == "family-001")
        );
        let family_download = requests
            .iter()
            .find(|request| {
                request["__operation"] == GET_DOWNLOAD_URL_OPERATION
                    && request["fidList"][0] == "family-file"
            })
            .expect("family download request should be recorded");
        assert_eq!(family_download["spaceType"], "1");
        assert_eq!(family_download["familyId"], "family-001");
    }

    #[tokio::test]
    async fn family_container_put_and_delete_roundtrip_through_family_scope() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let server = MockServer::start(sample_entries(), sample_file_bodies(), token).await;
        let adapter = mock_unicom_adapter(&server.base_url, token);

        let body = Bytes::from_static(b"family write");
        let put = adapter
            .put_object(PutObjectRequest {
                container: UNICOM_FAMILY_CONTAINER.to_string(),
                key: "shared/new.txt".to_string(),
                body: body.clone().into(),
                size: Some(12),
                content_type: Some("text/plain".to_string()),
                preferred_upload_part_size_bytes: None,
            })
            .await
            .expect("family put should succeed");
        assert_eq!(put.etag.as_deref(), Some("created-file-1"));

        let uploaded = adapter
            .get_object(UNICOM_FAMILY_CONTAINER, "shared/new.txt")
            .await
            .expect("family uploaded object should download");
        assert_eq!(
            uploaded
                .body
                .collect()
                .await
                .expect("family uploaded body should collect")
                .as_ref(),
            body.as_ref()
        );

        adapter
            .delete_object(UNICOM_FAMILY_CONTAINER, "shared/new.txt")
            .await
            .expect("family delete should succeed");

        let error = adapter
            .head_object(UNICOM_FAMILY_CONTAINER, "shared/new.txt")
            .await
            .expect_err("deleted family object should no longer resolve");
        assert!(matches!(error, blob_core::BlobError::NotFound(_)));

        let requests = server.requests();
        let create_requests = requests
            .iter()
            .filter(|request| request["__operation"] == CREATE_DIRECTORY_OPERATION)
            .collect::<Vec<_>>();
        assert_eq!(create_requests.len(), 0);

        let upload_requests = requests
            .iter()
            .filter(|request| request["kind"] == "upload")
            .collect::<Vec<_>>();
        assert_eq!(upload_requests.len(), 1);
        assert_eq!(upload_requests[0]["spaceType"], "1");
        assert_eq!(upload_requests[0]["familyId"], "family-001");
        assert_eq!(upload_requests[0]["directoryId"], "family-dir");

        let delete_request = requests
            .iter()
            .find(|request| request["__operation"] == DELETE_FILE_OPERATION)
            .expect("family delete request should be recorded");
        assert_eq!(delete_request["spaceType"], "1");
        assert_eq!(delete_request["familyId"], "family-001");
    }

    #[tokio::test]
    async fn head_and_get_object_use_precise_lookup_and_download_url_flow() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let server = MockServer::start(sample_entries(), sample_file_bodies(), token).await;
        let adapter = mock_unicom_adapter(&server.base_url, token);

        let object = adapter
            .head_object(UNICOM_ROOT_CONTAINER, "docs/alpha.txt")
            .await
            .expect("head mock Unicom object");
        assert_eq!(object.key, "docs/alpha.txt");
        assert_eq!(object.size, 5);
        assert_eq!(object.content_type.as_deref(), Some("text/plain"));

        let payload = adapter
            .get_object(UNICOM_ROOT_CONTAINER, "docs/alpha.txt")
            .await
            .expect("download mock Unicom object");
        assert_eq!(payload.info.key, "docs/alpha.txt");
        assert_eq!(
            payload
                .body
                .collect()
                .await
                .expect("body should collect")
                .as_ref(),
            b"alpha"
        );

        let requests = server.requests();
        let operations = requests
            .iter()
            .filter_map(|request| request["__operation"].as_str())
            .collect::<Vec<_>>();
        assert!(operations.contains(&QUERY_ALL_FILES_OPERATION));
        assert!(operations.contains(&GET_DOWNLOAD_URL_OPERATION));
        let download_request = requests
            .iter()
            .find(|request| request["__operation"] == GET_DOWNLOAD_URL_OPERATION)
            .expect("download request should be recorded");
        assert_eq!(download_request["fidList"][0], "file-alpha");
        assert_eq!(download_request["spaceType"], "0");
    }

    #[tokio::test]
    async fn get_object_falls_back_to_fid_and_v2_download_operation() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let mut entries = sample_entries();
        let docs_entries = entries
            .get_mut("dir-docs")
            .expect("docs directory should exist in sample entries");
        let alpha_entry = docs_entries
            .iter_mut()
            .find(|entry| entry["id"] == "file-alpha")
            .expect("alpha entry should exist");
        alpha_entry["fid"] = Value::String("fid-alpha".to_string());

        let download_routes = BTreeMap::from([(
            GET_DOWNLOAD_URL_V2_OPERATION.to_string(),
            BTreeMap::from([("fid-alpha".to_string(), "file-alpha".to_string())]),
        )]);
        let server = MockServer::start_with_download_routes(
            entries,
            sample_file_bodies(),
            download_routes,
            token,
        )
        .await;
        let adapter = mock_unicom_adapter(&server.base_url, token);

        let payload = adapter
            .get_object(UNICOM_ROOT_CONTAINER, "docs/alpha.txt")
            .await
            .expect("download mock Unicom object through fid/v2 fallback");
        assert_eq!(payload.info.key, "docs/alpha.txt");
        assert_eq!(
            payload
                .body
                .collect()
                .await
                .expect("body should collect")
                .as_ref(),
            b"alpha"
        );

        let requests = server.requests();
        let download_requests = requests
            .iter()
            .filter(|request| {
                matches!(
                    request["__operation"].as_str(),
                    Some(
                        GET_DOWNLOAD_URL_OPERATION
                            | GET_DOWNLOAD_URL_V2_OPERATION
                            | GET_DOWNLOAD_URL_V3_OPERATION
                    )
                )
            })
            .collect::<Vec<_>>();
        assert!(!download_requests.is_empty());
        assert_eq!(download_requests[0]["fidList"][0], "fid-alpha");
        assert!(
            download_requests
                .iter()
                .any(|request| request["__operation"] == GET_DOWNLOAD_URL_OPERATION)
        );
        let v2_request = download_requests
            .iter()
            .find(|request| request["__operation"] == GET_DOWNLOAD_URL_V2_OPERATION)
            .expect("GetDownloadUrlV2 request should be recorded");
        assert_eq!(v2_request["fidList"][0], "fid-alpha");
    }

    #[tokio::test]
    async fn ensure_directory_path_reuses_existing_directories_without_create_calls() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let server = MockServer::start(sample_entries(), sample_file_bodies(), token).await;
        let adapter = mock_unicom_adapter(&server.base_url, token);

        let directory_id = adapter
            .ensure_directory_path("docs/nested")
            .await
            .expect("existing directory path should resolve");
        assert_eq!(directory_id, "dir-nested");

        let create_requests = server
            .requests()
            .into_iter()
            .filter(|request| request["__operation"] == CREATE_DIRECTORY_OPERATION)
            .collect::<Vec<_>>();
        assert!(create_requests.is_empty());
    }

    #[tokio::test]
    async fn ensure_directory_path_creates_missing_segments_via_native_catalog() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let server = MockServer::start(sample_entries(), sample_file_bodies(), token).await;
        let adapter = mock_unicom_adapter(&server.base_url, token);

        let directory_id = adapter
            .ensure_directory_path("docs/incoming/2026")
            .await
            .expect("missing directory path should be created");
        assert_eq!(directory_id, "created-dir-2");

        let requests = server.requests();
        let create_requests = requests
            .iter()
            .filter(|request| request["__operation"] == CREATE_DIRECTORY_OPERATION)
            .collect::<Vec<_>>();
        assert_eq!(create_requests.len(), 2);

        assert_eq!(create_requests[0]["isCouldRepeat"], 1);
        assert_eq!(create_requests[0]["spaceType"], "0");
        assert_eq!(create_requests[0]["parentDirectoryId"], "dir-docs");
        assert_eq!(create_requests[0]["directoryName"], "incoming");

        assert_eq!(create_requests[1]["isCouldRepeat"], 1);
        assert_eq!(create_requests[1]["spaceType"], "0");
        assert_eq!(create_requests[1]["parentDirectoryId"], "created-dir-1");
        assert_eq!(create_requests[1]["directoryName"], "2026");
    }

    #[tokio::test]
    async fn put_object_uploads_chunks_and_exposes_uploaded_file() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let server = MockServer::start(sample_entries(), sample_file_bodies(), token).await;
        let adapter = mock_unicom_adapter_with_chunk_size(&server.base_url, token, 4);

        assert!(adapter.capabilities().write);

        let body = Bytes::from_static(b"hello unicom upload");
        let result = adapter
            .put_object(PutObjectRequest {
                container: UNICOM_ROOT_CONTAINER.to_string(),
                key: "uploads/incoming/hello.txt".to_string(),
                body: body.clone().into(),
                size: Some(body.len() as u64),
                content_type: Some("text/plain".to_string()),
                preferred_upload_part_size_bytes: None,
            })
            .await
            .expect("upload mock Unicom object");
        assert_eq!(result.etag.as_deref(), Some("created-file-1"));

        let uploaded = adapter
            .get_object(UNICOM_ROOT_CONTAINER, "uploads/incoming/hello.txt")
            .await
            .expect("download uploaded mock Unicom object");
        assert_eq!(uploaded.info.size, body.len() as u64);
        assert_eq!(
            uploaded
                .body
                .collect()
                .await
                .expect("uploaded body should collect")
                .as_ref(),
            body.as_ref()
        );

        let requests = server.requests();
        let create_requests = requests
            .iter()
            .filter(|request| request["__operation"] == CREATE_DIRECTORY_OPERATION)
            .collect::<Vec<_>>();
        assert_eq!(create_requests.len(), 2);
        assert_eq!(create_requests[0]["directoryName"], "uploads");
        assert_eq!(create_requests[1]["directoryName"], "incoming");

        let upload_requests = requests
            .iter()
            .filter(|request| request["kind"] == "upload")
            .collect::<Vec<_>>();
        assert_eq!(upload_requests.len(), 5);
        assert_eq!(upload_requests[0]["totalPart"], 5);
        assert_eq!(upload_requests[0]["partIndex"], 1);
        assert_eq!(upload_requests[4]["partIndex"], 5);
        assert_eq!(upload_requests[4]["fileBytes"], 3);
        assert_eq!(upload_requests[0]["channel"], "wocloud");
        let file_info = upload_requests[0]["fileInfo"]
            .as_str()
            .expect("upload fileInfo should be recorded");
        let decrypted_file_info =
            aes_cbc_decrypt_base64(file_info, token).expect("decrypt upload fileInfo");
        let decrypted_file_info: Value =
            serde_json::from_str(&decrypted_file_info).expect("parse upload fileInfo JSON");
        assert_eq!(decrypted_file_info["spaceType"], "0");
        assert_eq!(decrypted_file_info["fileName"], "hello.txt");
        assert_eq!(decrypted_file_info["fileSize"], body.len() as u64);
        assert_eq!(decrypted_file_info["fileType"], "4");
        assert_eq!(decrypted_file_info["directoryId"], "created-dir-2");
        assert!(
            decrypted_file_info["batchNo"]
                .as_str()
                .is_some_and(|value| value.len() == 32)
        );
    }

    #[tokio::test]
    async fn managed_root_maps_user_keys_under_single_provider_folder() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let server = MockServer::start(sample_entries(), sample_file_bodies(), token).await;
        let adapter = mock_unicom_adapter_with_root_prefix(&server.base_url, token, "ccbg-managed");

        let body = Bytes::from_static(b"managed root");
        adapter
            .put_object(PutObjectRequest {
                container: UNICOM_ROOT_CONTAINER.to_string(),
                key: "notes/status.txt".to_string(),
                body: body.clone().into(),
                size: Some(body.len() as u64),
                content_type: Some("text/plain".to_string()),
                preferred_upload_part_size_bytes: None,
            })
            .await
            .expect("managed-root upload should succeed");

        let listed = adapter
            .list_objects(ListObjectsRequest {
                container: Some(UNICOM_ROOT_CONTAINER.to_string()),
                prefix: None,
                limit: None,
            })
            .await
            .expect("managed-root list should succeed");
        assert!(
            listed
                .iter()
                .any(|object| object.key == "notes/status.txt" && object.size == body.len() as u64)
        );
        assert!(
            !listed
                .iter()
                .any(|object| object.key.contains("ccbg-managed"))
        );

        let uploaded = adapter
            .get_object(UNICOM_ROOT_CONTAINER, "notes/status.txt")
            .await
            .expect("managed-root get should resolve user key");
        assert_eq!(
            uploaded
                .body
                .collect()
                .await
                .expect("managed-root body should collect")
                .as_ref(),
            body.as_ref()
        );

        let create_requests = server
            .requests()
            .into_iter()
            .filter(|request| request["__operation"] == CREATE_DIRECTORY_OPERATION)
            .collect::<Vec<_>>();
        assert_eq!(create_requests.len(), 3);
        assert_eq!(create_requests[0]["directoryName"], "ccbg-managed");
        assert_eq!(create_requests[1]["directoryName"], UNICOM_ROOT_CONTAINER);
        assert_eq!(create_requests[2]["directoryName"], "notes");
    }

    #[tokio::test]
    async fn put_object_accepts_body_without_explicit_size() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let server = MockServer::start(sample_entries(), sample_file_bodies(), token).await;
        let adapter = mock_unicom_adapter_with_chunk_size(&server.base_url, token, 8);

        let body = Bytes::from_static(b"size inferred");
        let result = adapter
            .put_object(PutObjectRequest {
                container: UNICOM_ROOT_CONTAINER.to_string(),
                key: "uploads/inferred.txt".to_string(),
                body: body.clone().into(),
                size: None,
                content_type: None,
                preferred_upload_part_size_bytes: None,
            })
            .await
            .expect("upload without explicit size should succeed");
        assert_eq!(result.etag.as_deref(), Some("created-file-1"));

        let uploaded = adapter
            .get_object(UNICOM_ROOT_CONTAINER, "uploads/inferred.txt")
            .await
            .expect("download uploaded inferred-size object");
        assert_eq!(
            uploaded
                .body
                .collect()
                .await
                .expect("uploaded inferred-size body should collect")
                .as_ref(),
            body.as_ref()
        );
    }

    #[tokio::test]
    async fn put_object_streams_known_size_body_before_later_chunks_arrive() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let server = MockServer::start(sample_entries(), sample_file_bodies(), token).await;
        let adapter = mock_unicom_adapter_with_chunk_size(&server.base_url, token, 4);
        let (sender, receiver) = mpsc::channel(4);

        sender
            .send(Ok(Bytes::from_static(b"hell")))
            .await
            .expect("first chunk should enqueue");

        let upload_task = tokio::spawn(async move {
            adapter
                .put_object(PutObjectRequest {
                    container: UNICOM_ROOT_CONTAINER.to_string(),
                    key: "uploads/streamed/chunked.txt".to_string(),
                    body: ObjectBody::from_stream(stream::unfold(receiver, |mut receiver| async move {
                        receiver.recv().await.map(|item| (item, receiver))
                    })),
                    size: Some(8),
                    content_type: Some("text/plain".to_string()),
                preferred_upload_part_size_bytes: None,
                })
                .await
        });

        server
            .wait_for_upload_requests(1, Duration::from_secs(2))
            .await;

        sender
            .send(Ok(Bytes::from_static(b"o123")))
            .await
            .expect("second chunk should enqueue");
        drop(sender);

        let result = upload_task
            .await
            .expect("upload task should join")
            .expect("streaming upload should succeed");
        assert_eq!(result.etag.as_deref(), Some("created-file-1"));

        let uploaded = server
            .requests()
            .into_iter()
            .filter(|request| request["kind"] == "upload")
            .collect::<Vec<_>>();
        assert_eq!(uploaded.len(), 2);
        assert_eq!(uploaded[0]["partIndex"], 1);
        assert_eq!(uploaded[0]["fileBytes"], 4);
        assert_eq!(uploaded[1]["partIndex"], 2);
        assert_eq!(uploaded[1]["fileBytes"], 4);
    }

    #[tokio::test]
    async fn put_object_retries_retryable_upload_chunk_failures() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let server = MockServer::start_with_upload_failures(
            sample_entries(),
            sample_file_bodies(),
            BTreeMap::from([(3, 1)]),
            token,
        )
        .await;
        let adapter = mock_unicom_adapter_with_chunk_size(&server.base_url, token, 4);

        let body = Bytes::from_static(b"hello unicom upload");
        let result = adapter
            .put_object(PutObjectRequest {
                container: UNICOM_ROOT_CONTAINER.to_string(),
                key: "uploads/retry/hello.txt".to_string(),
                body: body.clone().into(),
                size: Some(body.len() as u64),
                content_type: Some("text/plain".to_string()),
                preferred_upload_part_size_bytes: None,
            })
            .await
            .expect("upload should retry transient chunk failure");
        assert_eq!(result.etag.as_deref(), Some("created-file-1"));

        let uploaded = adapter
            .get_object(UNICOM_ROOT_CONTAINER, "uploads/retry/hello.txt")
            .await
            .expect("download uploaded retry object");
        assert_eq!(
            uploaded
                .body
                .collect()
                .await
                .expect("uploaded retry body should collect")
                .as_ref(),
            body.as_ref()
        );

        let requests = server.requests();
        let upload_requests = requests
            .iter()
            .filter(|request| request["kind"] == "upload")
            .collect::<Vec<_>>();
        assert_eq!(upload_requests.len(), 6);
        assert_eq!(
            upload_requests
                .iter()
                .filter(|request| request["partIndex"] == 3)
                .count(),
            2
        );
        assert_eq!(
            upload_requests
                .iter()
                .filter(|request| request["partIndex"] == 1)
                .count(),
            1
        );
        assert_eq!(
            upload_requests
                .iter()
                .filter(|request| request["partIndex"] == 5)
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn put_object_fails_after_exhausting_retryable_upload_chunk_failures() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let server = MockServer::start_with_upload_failures(
            sample_entries(),
            sample_file_bodies(),
            BTreeMap::from([(2, 3)]),
            token,
        )
        .await;
        let adapter = mock_unicom_adapter_with_chunk_size(&server.base_url, token, 4);

        let error = adapter
            .put_object(PutObjectRequest {
                container: UNICOM_ROOT_CONTAINER.to_string(),
                key: "uploads/retry-fail/hello.txt".to_string(),
                body: Bytes::from_static(b"hello unicom upload").into(),
                size: Some(19),
                content_type: Some("text/plain".to_string()),
                preferred_upload_part_size_bytes: None,
            })
            .await
            .expect_err("upload should fail after retry budget is exhausted");
        let blob_core::BlobError::Upstream(message) = error else {
            panic!("expected upstream error from exhausted retries");
        };
        assert!(message.contains("upload2C hello.txt part 2/5 failed after 3 attempts"));
        assert!(message.contains("code=503"));

        let requests = server.requests();
        let upload_requests = requests
            .iter()
            .filter(|request| request["kind"] == "upload")
            .collect::<Vec<_>>();
        assert_eq!(
            upload_requests
                .iter()
                .filter(|request| request["partIndex"] == 2)
                .count(),
            3
        );
        assert_eq!(
            upload_requests
                .iter()
                .filter(|request| request["partIndex"] == 3)
                .count(),
            0
        );
    }

    #[tokio::test]
    async fn delete_object_uses_native_delete_file_dispatcher() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let server = MockServer::start(sample_entries(), sample_file_bodies(), token).await;
        let adapter = mock_unicom_adapter(&server.base_url, token);

        assert!(adapter.capabilities().delete);

        adapter
            .delete_object(UNICOM_ROOT_CONTAINER, "docs/alpha.txt")
            .await
            .expect("delete mock Unicom object");

        let error = adapter
            .head_object(UNICOM_ROOT_CONTAINER, "docs/alpha.txt")
            .await
            .expect_err("deleted object should no longer resolve");
        assert!(matches!(error, blob_core::BlobError::NotFound(_)));

        let requests = server.requests();
        let delete_request = requests
            .iter()
            .find(|request| request["__operation"] == DELETE_FILE_OPERATION)
            .expect("DeleteFile request should be recorded");
        assert_eq!(delete_request["spaceType"], "0");
        assert_eq!(delete_request["vipLevel"], 0);
        assert_eq!(delete_request["dirList"], Value::Array(vec![]));
        assert_eq!(
            delete_request["fileList"],
            Value::Array(vec![json!("file-alpha")])
        );
    }

    #[tokio::test]
    async fn rename_object_uses_native_rename_dispatcher() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let server = MockServer::start(sample_entries(), sample_file_bodies(), token).await;
        let adapter = mock_unicom_adapter(&server.base_url, token);

        adapter
            .rename_object(RenameObjectRequest {
                container: UNICOM_ROOT_CONTAINER.to_string(),
                key: "docs/alpha.txt".to_string(),
                new_key: "docs/renamed.txt".to_string(),
            })
            .await
            .expect("rename should succeed");

        let requests = server.requests();
        let rename_request = requests
            .iter()
            .find(|request| request["__operation"] == RENAME_FILE_OR_DIRECTORY_OPERATION)
            .expect("RenameFileOrDirectory request should be recorded");
        assert_eq!(rename_request["spaceType"], "0");
        assert_eq!(rename_request["type"], 1);
        assert_eq!(rename_request["id"], "file-alpha");
        assert_eq!(rename_request["name"], "renamed.txt");
        assert_eq!(rename_request["fileType"], "4");
    }

    #[tokio::test]
    async fn copy_object_uses_native_copy_dispatcher() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let server = MockServer::start(sample_entries(), sample_file_bodies(), token).await;
        let adapter = mock_unicom_adapter(&server.base_url, token);

        adapter
            .copy_object(CopyObjectRequest {
                source_container: UNICOM_ROOT_CONTAINER.to_string(),
                source_key: "docs/alpha.txt".to_string(),
                destination_container: UNICOM_ROOT_CONTAINER.to_string(),
                destination_key: "media/alpha.txt".to_string(),
            })
            .await
            .expect("copy should succeed");

        let requests = server.requests();
        let copy_request = requests
            .iter()
            .find(|request| request["__operation"] == COPY_FILE_OPERATION)
            .expect("CopyFile request should be recorded");
        assert_eq!(copy_request["sourceType"], "0");
        assert_eq!(copy_request["targetType"], "0");
        assert_eq!(copy_request["targetDirId"], "dir-media");
        assert_eq!(copy_request["dirList"], Value::Array(vec![]));
        assert_eq!(
            copy_request["fileList"],
            Value::Array(vec![json!("file-alpha")])
        );
    }

    #[tokio::test]
    async fn copy_object_rejects_destination_rename() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let server = MockServer::start(sample_entries(), sample_file_bodies(), token).await;
        let adapter = mock_unicom_adapter(&server.base_url, token);

        let error = adapter
            .copy_object(CopyObjectRequest {
                source_container: UNICOM_ROOT_CONTAINER.to_string(),
                source_key: "docs/alpha.txt".to_string(),
                destination_container: UNICOM_ROOT_CONTAINER.to_string(),
                destination_key: "media/copied-alpha.txt".to_string(),
            })
            .await
            .expect_err("copy rename should be blocked");

        assert!(
            error
                .to_string()
                .contains("keeping the same basename at the destination")
        );
        let requests = server.requests();
        assert!(
            requests
                .iter()
                .all(|request| request["__operation"] != COPY_FILE_OPERATION)
        );
    }

    #[tokio::test]
    async fn move_object_uses_native_move_dispatcher_with_family_source_hint() {
        let token = "341e39ff-91a6-4a86-9a98-6cd41501b2a8";
        let server = MockServer::start(sample_entries(), sample_file_bodies(), token).await;
        let adapter = mock_unicom_adapter(&server.base_url, token);

        adapter
            .move_object(MoveObjectRequest {
                source_container: UNICOM_FAMILY_CONTAINER.to_string(),
                source_key: "family-note.txt".to_string(),
                destination_container: UNICOM_ROOT_CONTAINER.to_string(),
                destination_key: "docs/moved-family-note.txt".to_string(),
            })
            .await
            .expect("move should succeed");

        let requests = server.requests();
        let move_request = requests
            .iter()
            .find(|request| request["__operation"] == MOVE_FILE_OPERATION)
            .expect("MoveFile request should be recorded");
        assert_eq!(move_request["sourceType"], "1");
        assert_eq!(move_request["targetType"], "0");
        assert_eq!(move_request["targetDirId"], "dir-docs");
        assert_eq!(move_request["fromFamilyId"], "family-001");
        assert_eq!(move_request["dirList"], Value::Array(vec![]));
        assert_eq!(
            move_request["fileList"],
            Value::Array(vec![json!("family-file")])
        );

        let rename_request = requests
            .iter()
            .find(|request| request["__operation"] == RENAME_FILE_OR_DIRECTORY_OPERATION)
            .expect("RenameFileOrDirectory request should be recorded after move filename change");
        assert_eq!(rename_request["spaceType"], "0");
        assert_eq!(rename_request["type"], 1);
        assert_eq!(rename_request["id"], "family-file");
        assert_eq!(rename_request["name"], "moved-family-note.txt");
    }

    // ---- wopan access-token refresh (api-user AppRefreshToken) tests ----

    #[derive(Clone)]
    struct RefreshMockState {
        refresh_params: Arc<Mutex<Vec<Value>>>,
        wohome_calls: Arc<Mutex<u32>>,
    }

    async fn refresh_mock_dispatcher(
        State(state): State<RefreshMockState>,
        Json(payload): Json<Value>,
    ) -> impl IntoResponse {
        let channel = payload["header"]["channel"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if channel == "api-user" {
            let param = payload["body"]["param"].as_str().unwrap_or_default();
            let decrypted = aes_cbc_decrypt_base64(param, "XFmi9GS2hzk98jGX")
                .expect("refresh param should decrypt with the SDK secret");
            let request: Value =
                serde_json::from_str(&decrypted).expect("refresh param should be valid JSON");
            state.refresh_params.lock().unwrap().push(request);
            return Json(json!({
                "STATUS": "ok",
                "LOGID": "refresh-test",
                "RSP": {
                    "RSP_CODE": "0000",
                    "RSP_DESC": "success",
                    "DATA": {
                        "access_token": "fresh-access-token",
                        "token_type": "Bearer",
                        "refresh_token": "fresh-refresh-token",
                        "expires_in": 604800,
                        "scope": "all",
                    },
                },
            }))
            .into_response();
        }

        let mut calls = state.wohome_calls.lock().unwrap();
        *calls += 1;
        if *calls == 1 {
            Json(json!({
                "STATUS": "fail",
                "RSP": { "RSP_CODE": "9999", "RSP_DESC": "token expired" },
            }))
            .into_response()
        } else {
            Json(json!({
                "STATUS": "ok",
                "RSP": {
                    "RSP_CODE": "0000",
                    "RSP_DESC": "success",
                    "DATA": { "files": [] },
                },
            }))
            .into_response()
        }
    }

    async fn start_refresh_mock() -> (String, RefreshMockState) {
        let state = RefreshMockState {
            refresh_params: Arc::new(Mutex::new(Vec::new())),
            wohome_calls: Arc::new(Mutex::new(0)),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind refresh mock listener");
        let addr = listener.local_addr().expect("refresh mock local addr");
        let base_url = format!("http://{addr}");
        let app = Router::new()
            .route("/api-user/dispatcher", post(refresh_mock_dispatcher))
            .route("/wohome/dispatcher", post(refresh_mock_dispatcher))
            .with_state(state.clone());
        tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("refresh mock should stay available");
        });
        (base_url, state)
    }

    fn refresh_configured_adapter(base_url: &str) -> UnicomBlobAdapter {
        UnicomBlobAdapter::new(UnicomConfig {
            refresh_token: Some(TokenSource::Static {
                bearer: "legacy-refresh-token".to_string(),
            }),
            ..mock_unicom_adapter(base_url, "legacy-access-token").config
        })
        .expect("refresh adapter should build")
    }

    #[tokio::test]
    async fn refresh_access_token_updates_cache_and_returns_rotated_pair() {
        let (base_url, state) = start_refresh_mock().await;
        let adapter = refresh_configured_adapter(&base_url);

        let pair = adapter
            .refresh_access_token()
            .await
            .expect("refresh should succeed")
            .expect("refresh should return a rotated pair");

        assert_eq!(pair.access_token, "fresh-access-token");
        assert_eq!(pair.refresh_token.as_deref(), Some("fresh-refresh-token"));

        let params = state.refresh_params.lock().unwrap();
        assert_eq!(params.len(), 1, "exactly one api-user refresh call");
        assert_eq!(params[0]["refreshToken"], "legacy-refresh-token");
        assert_eq!(params[0]["clientSecret"], "XFmi9GS2hzk98jGX");

        assert_eq!(
            adapter.effective_access_token().expect("cached token"),
            "fresh-access-token",
            "the in-memory cache must serve the rotated access token"
        );
    }

    #[tokio::test]
    async fn dispatch_json_retries_once_after_refresh_on_refreshable_code() {
        let (base_url, state) = start_refresh_mock().await;
        let adapter = refresh_configured_adapter(&base_url);

        let result = adapter
            .dispatch_json(QUERY_ALL_FILES_OPERATION, json!({ "spaceType": "0" }))
            .await
            .expect("dispatch should succeed after an auto-refresh retry");

        assert_eq!(result.code, "0000");
        assert_eq!(
            *state.wohome_calls.lock().unwrap(),
            2,
            "one 9999 then one retry with the refreshed token"
        );
        assert_eq!(state.refresh_params.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn dispatch_json_does_not_retry_without_refresh_token() {
        let (base_url, _state) = start_refresh_mock().await;
        let adapter = mock_unicom_adapter(&base_url, "legacy-access-token");

        let error = adapter
            .dispatch_json(QUERY_ALL_FILES_OPERATION, json!({ "spaceType": "0" }))
            .await
            .expect_err("dispatch must still fail when no refresh token is configured");
        assert!(format!("{error}").contains("RSP_CODE=9999"));
    }

    #[test]
    fn extract_rsp_code_parses_upstream_code() {
        let refreshable =
            BlobError::Upstream("QueryAllFiles returned RSP_CODE=9999 (token expired)".to_string());
        assert_eq!(extract_rsp_code(&refreshable).as_deref(), Some("9999"));

        let other = BlobError::Upstream("network unreachable".to_string());
        assert_eq!(extract_rsp_code(&other), None);
    }
}
