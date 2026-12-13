# ADR-007 Review Evidence — Telecom family OpenAPI auto-refresh (2026-12-14)

**Reviewed change**: Telecom family-scope Cloud189 OpenAPI `AccessToken`
auto-refresh via `POST /api/oauth2/refreshToken.do` + review-round hardening.
**Base**: `93b5b62` (pre-telecom). **Reviewed HEAD**: `2aa779c`.
**Range**: `93b5b62..2aa779c` (contains `08f8fec` initial telecom refresh,
`fd0700d` review-gate UTF-8 decode fix, `16c41a2` deploy record, `2aa779c`
review-round hardening).

## Gate status

- `scripts/check-review-gate.py --base 93b5b62` → **GATE_FIRES** (exit 1):
  M1 954 lines, M2 4 crates, M3 `CCBG_` contract, M4 security (auth),
  M5 hot path (spool), M6 dependency manifest (`provider-telecom/Cargo.toml`).
- Required high-tier reviewers per ADR-007 §3 for M3/M4: glm-5.3, kimi-k3,
  astra. **User instruction overrides to two models** (kimi-k3 + glm-5.3)
  per the project governance directive; astra third review not performed.

## Review history (dual @max, `reasoning_effort=max`)

| Round | glm-5.3 | kimi-k3 | Notes |
|-------|---------|---------|-------|
| r1 | REJECT | REJECT | res_code via `json_lookup_string` mismatch; refresh_token not cache-first; persist aborting refresh; duplicated res_code blocks; magic strings; missing env docs; naming vs unicom; speculative casings. All fixed. |
| r2 | REJECT | REJECT | glm: duplicated `write_token_file`/persist across crates (fixed by hoisting to blob-core); redundant `expired` substring (fixed); empty-string semantics (fixed); CRLF phantom churn (prompt generator, fixed); unicom unrelated reformats (reverted); missing 401/negative tests (added). kimi: stale-identifier docs (fixed); gate UTF-8 (separate `fd0700d`); persist warn (added). |
| r3 | REJECT | REJECT | Same major both: `refresh_error_substrings_for` doc retained two stale `write_token_file` lines (fixed). Minors fixed: test-helper reuse; blob-core new API direct tests (added 4); token_cache precedence doc (added); write_token_file power-loss caveat (doc); doc counts (corrected); personal-scope nuance (doc); single-flight noted. |
| r4 | **APPROVE** | **APPROVE** | Only non-blocking minors remain (below). |

Verdict: **double APPROVE** at round 4.

## Evidence files

- `review-prompt.txt` — review request (holistic criteria + full unified diff).
- `change.diff` — the unified diff `93b5b62..working tree` captured for review.
- Round 1: `glm53.json`, `kimi-k3.json`, `kimi-k3-max.json`.
- Rounds 2-4: `glm53-max-r{2,3,4}.json`, `kimi-k3-max-r{2,3,4}.json`.
  Each is the per-model, per-round raw response (`decision`, `findings`,
  `summary`).

## Accepted non-blocking minors (round 4)

Recorded as accepted; none block the merge under ADR-007 (only majors gate):

1. **Persist File-source path not end-to-end tested in provider-telecom**
   (glm r4). All telecom refresh tests use `TokenSource::Static` (the `.49`
   deployment reality). The File-source persist path IS covered directly by
   the 4 new `blob-core` unit tests and indirectly by provider-unicom's
   File-source refresh tests. Accepted as cross-crate coverage.
2. **Numeric non-zero `res_code` refresh not directly tested** (kimi r4).
   `json_lookup_code` accepts string/numeric codes; the numeric branch is
   exercised by the `res_code: 0` success responses. A numeric non-zero code
   only triggers refresh when it is a configured substring, which the default
   list does not contain. Accepted.
3. **`TELECOM_REFRESH_REFERER_DEFAULT` naming** (glm r4). The referer has no
   config override, so `_DEFAULT` slightly overstates configurability; the
   constant is module-private and the suffix is harmless. Accepted.
4. **Error-text suffix idiom duplicated** in `refreshable_res_code_error` and
   `refresh_access_token` (glm r4). Two sites; mirrors the unicom precedent.
   Accepted.
5. **`requests → kinds` collection block repeated across three tests** (glm
   r4). Test-only duplication, inconsistent `&str`/`String` styles; low value
   to unify. Accepted.
6. **Unreachable `ok_or_else` Configuration branch** for a missing
   `refresh_token` source (glm r4). `should_auto_refresh` gates on the source
   being present, so the branch is defensive dead code. Retained as a safety
   net for future callers. Accepted.
7. **`CCBG_TELECOM_REFRESH_ON_ERROR_SUBSTRINGS` contains unquoted spaces** in
   `config/example.env` (kimi r4). The ccbg env loader is dotenv-style
   (`split_once('=')`, whole RHS preserved), so unquoted spaces parse
   correctly; quoting would break the loader. Accepted as correct for ccbg.
8. **`example.env` comment placement** above the five `CCBG_TELECOM_REFRESH_*`
   variables (kimi r4). `CCBG_TELECOM_REFRESH_TOKEN[_FILE]` have no defaults
   (enablement), the other three do; the comment says "override defaults",
   which is accurate for the three and mildly imprecise for the two.
   Accepted.
9. **Retry-wrapper skeleton duplicated** across `send_get_json` /
   `send_signed_form_value` (kimi r4). Two sites, mirrors provider-unicom;
   a shared helper would need a closure parameter. Accepted.
10. **Gate UTF-8 decode fix rides in the reviewed range** (`scripts/check-review-gate.py`, kimi r4). Committed separately as `fd0700d`; it appears in the range only because the base `93b5b62` predates it. Not a bundling violation of this change. Accepted.
11. **`ADR-007` / `docs/reviews/...` citations not in the reviewed delta at
    review time** (glm/kimi r4). The evidence directory is committed alongside
    (this README) and lands in the merged tree, resolving the dangling link.

## Traceability

- ADR-007: `docs/decisions/ADR-007-high-tier-review-gate.md`.
- Change & deployment: `docs/ccbg-remaining-work.md` (2026-12-14),
  `docs/reliability-remediation-todo.md` (Telecom family OpenAPI auto-refresh).
- Deployed `.49` (CT 104, 2026-12-14): initially `gatewayd 0.1.12`, sha `16502ade…`, PID `194113`; redeployed to the reviewed head `2aa779c` (sha `1305171a…`, PID `194777`, `NRestarts=0`, healthz `61080` healthy, SMB sidecar running). Data plane still degraded by the pre-existing Unicom `RSP_CODE=1001` (R5, operator credential capture).
  `NRestarts=0`, smoke PASS. Data plane still degraded by the pre-existing
  Unicom `RSP_CODE=1001` (R5, operator credential capture).
