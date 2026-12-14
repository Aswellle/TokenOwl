//! Domain model for read-only local agent configuration import.
//!
//! Raw candidates keep the secret in [`CredentialValue`], which is neither
//! serializable nor printable. Only the coordinator turns a batch of raw
//! candidates into the secret-free preview DTO; no `RawCandidate` ever crosses
//! the IPC boundary.

use crate::credentials::CredentialValue;
use crate::domain::provider::WireFormat;
use serde::{Serialize, Serializer};

/// Bounds protecting the preview from pathological configuration files.
pub const MAX_CANDIDATES_PER_SOURCE: usize = 200;
pub const MAX_MODELS_PER_CANDIDATE: usize = 64;
pub const MAX_MODEL_ID_CHARS: usize = 128;
pub const MAX_DISPLAY_NAME_CHARS: usize = 80;
pub const MAX_SOURCE_REF_CHARS: usize = 200;
/// A preview is a short-lived snapshot; commit re-reads the source.
pub const PREVIEW_TTL_SECS: u64 = 120;

/// Why a candidate can or cannot be imported. Serialized in `snake_case` for
/// the hand-written TypeScript union.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateStatus {
    New,
    AlreadyExists,
    Conflict,
    MissingCredential,
    OauthOnly,
    Unsupported,
    RequiresReview,
}

/// Credential presence only — never the value, a prefix, or a hash.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialState {
    Present,
    Missing,
    NotApplicable,
    Unknown,
}

/// The wire protocol a candidate's endpoint speaks. Mirrors the frontend
/// union (`openai-compatible` / `anthropic` / `google-ai` / `unknown`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireProtocol {
    OpenAiCompatible,
    Anthropic,
    GoogleAi,
    Unknown,
}

impl WireProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "openai-compatible",
            Self::Anthropic => "anthropic",
            Self::GoogleAi => "google-ai",
            Self::Unknown => "unknown",
        }
    }

    /// Creation-time `api_format` value understood by
    /// `commands::accounts::resolve_new_account` for a custom provider.
    pub fn creation_format(self) -> Option<&'static str> {
        match self {
            Self::OpenAiCompatible => Some("openai_compatible"),
            Self::Anthropic => Some("anthropic"),
            Self::GoogleAi => Some("gemini"),
            Self::Unknown => None,
        }
    }
}

impl Serialize for WireProtocol {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl From<WireFormat> for WireProtocol {
    fn from(format: WireFormat) -> Self {
        match format {
            WireFormat::OpenAiCompatible => Self::OpenAiCompatible,
            WireFormat::Anthropic => Self::Anthropic,
            WireFormat::GoogleAi => Self::GoogleAi,
        }
    }
}

/// One source's detection state. `Partial` means the file/database was read
/// but some records were skipped; `Error` means nothing usable was read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceState {
    Ready,
    #[default]
    NotFound,
    Partial,
    Error,
    NotScanned,
}

/// Stable error/reason codes. Messages stay in the UI copy; raw parser
/// errors, paths, and values never cross IPC.
pub mod codes {
    pub const SOURCE_NOT_FOUND: &str = "SOURCE_NOT_FOUND";
    pub const SOURCE_PERMISSION_DENIED: &str = "SOURCE_PERMISSION_DENIED";
    pub const SOURCE_BUSY: &str = "SOURCE_BUSY";
    pub const SOURCE_FORMAT_UNSUPPORTED: &str = "SOURCE_FORMAT_UNSUPPORTED";
    pub const SOURCE_PARSE_FAILED: &str = "SOURCE_PARSE_FAILED";
    pub const SOURCE_TOO_LARGE: &str = "SOURCE_TOO_LARGE";
    pub const SOURCE_SCHEMA_UNSUPPORTED: &str = "SOURCE_SCHEMA_UNSUPPORTED";
    pub const SUBSCRIPTION_ONLY: &str = "SUBSCRIPTION_ONLY";
    pub const CREDENTIAL_MISSING: &str = "CREDENTIAL_MISSING";
    pub const ENDPOINT_UNSUPPORTED: &str = "ENDPOINT_UNSUPPORTED";
    pub const ENDPOINT_PROTOCOL_MISMATCH: &str = "ENDPOINT_PROTOCOL_MISMATCH";
    pub const PROTOCOL_UNSUPPORTED: &str = "PROTOCOL_UNSUPPORTED";
    pub const CUSTOM_HEADERS_UNSUPPORTED: &str = "CUSTOM_HEADERS_UNSUPPORTED";
    pub const LOCAL_PROXY_ENDPOINT: &str = "LOCAL_PROXY_ENDPOINT";
    pub const CANDIDATE_EXPIRED: &str = "CANDIDATE_EXPIRED";
    pub const CANDIDATE_CHANGED: &str = "CANDIDATE_CHANGED";
    pub const CANDIDATE_NOT_FOUND: &str = "CANDIDATE_NOT_FOUND";
    pub const LAN_CONSENT_REQUIRED: &str = "LAN_CONSENT_REQUIRED";
    pub const ACCOUNT_CREATE_FAILED: &str = "ACCOUNT_CREATE_FAILED";
}

/// One normalized provider candidate. This type is Rust-only.
#[derive(Clone)]
pub struct RawCandidate {
    pub source_id: &'static str,
    pub source_ref: String,
    pub agent_kind: &'static str,
    pub display_name: String,
    pub base_url: String,
    pub protocol: WireProtocol,
    /// The agent's own request mode (`chat`, `responses`, `messages`).
    pub agent_wire_mode: Option<String>,
    /// Header name only; values never leave the reader.
    pub api_key_header: Option<String>,
    /// The secret, when the source contains one. Dropped when the preview is
    /// built; commit re-reads the source instead of retaining it.
    pub credential: Option<CredentialValue>,
    pub credential_state: CredentialState,
    pub models: Vec<String>,
    /// Field names that could not be represented safely (never values).
    pub unsupported_fields: Vec<String>,
    pub warnings: Vec<String>,
    /// A status the reader can decide without comparing against `TokenOwl`'s
    /// existing accounts (OAuth-only, custom headers, local proxy, …).
    pub status_hint: Option<CandidateStatus>,
    pub reason_code: Option<&'static str>,
    /// In-memory source fingerprint: identifies the file/row version without
    /// hashing the secret into anything persisted.
    pub source_fingerprint: String,
}

impl std::fmt::Debug for RawCandidate {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RawCandidate")
            .field("source_id", &self.source_id)
            .field("source_ref", &self.source_ref)
            .field("agent_kind", &self.agent_kind)
            .field("display_name", &self.display_name)
            .field("base_url", &self.base_url)
            .field("protocol", &self.protocol)
            .field("agent_wire_mode", &self.agent_wire_mode)
            .field("api_key_header", &self.api_key_header)
            .field(
                "credential",
                &self.credential.as_ref().map(|_| "<redacted>"),
            )
            .field("credential_state", &self.credential_state)
            .field("models", &self.models)
            .field("unsupported_fields", &self.unsupported_fields)
            .field("warnings", &self.warnings)
            .field("status_hint", &self.status_hint)
            .field("reason_code", &self.reason_code)
            .field("source_fingerprint", &self.source_fingerprint)
            .finish()
    }
}

/// The outcome of reading one source.
#[derive(Debug, Clone, Default)]
pub struct SourceRead {
    pub state: SourceState,
    pub error_code: Option<&'static str>,
    /// Source-level notices (stable codes) such as "subscription only".
    pub notices: Vec<&'static str>,
    pub candidates: Vec<RawCandidate>,
}

impl SourceRead {
    pub fn not_found() -> Self {
        Self {
            state: SourceState::NotFound,
            error_code: Some(codes::SOURCE_NOT_FOUND),
            ..Self::default()
        }
    }

    pub fn error(code: &'static str) -> Self {
        Self {
            state: SourceState::Error,
            error_code: Some(code),
            ..Self::default()
        }
    }

    pub fn ready(candidates: Vec<RawCandidate>) -> Self {
        Self {
            state: SourceState::Ready,
            candidates,
            ..Self::default()
        }
    }
}

/// A source descriptor surfaced in previews.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceView {
    pub id: String,
    pub name: String,
    pub detected: bool,
    pub state: SourceState,
    pub candidate_count: usize,
    pub error_code: Option<String>,
    pub notices: Vec<String>,
}

/// Secret-free candidate DTO.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateView {
    pub candidate_id: String,
    pub source_id: String,
    pub source_name: String,
    pub agent_kind: String,
    pub label: String,
    pub provider_name: String,
    pub suggested_provider_id: String,
    pub safe_base_host: Option<String>,
    pub protocol: String,
    pub agent_wire_mode: Option<String>,
    pub models: Vec<String>,
    pub credential_state: CredentialState,
    pub status: CandidateStatus,
    pub matched_account_label: Option<String>,
    pub reason_code: Option<String>,
    pub warnings: Vec<String>,
    pub selected_by_default: bool,
}

/// The whole preview payload.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentImportPreview {
    pub generated_at: u64,
    pub expires_at: u64,
    pub sources: Vec<SourceView>,
    pub candidates: Vec<CandidateView>,
}

/// A user's selection references a short-lived opaque handle, never a path
/// or secret.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportSelection {
    pub candidate_id: String,
    pub label: Option<String>,
    /// One-time LAN confirmation token from the existing consent flow.
    #[serde(default)]
    pub lan_consent_token: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportOutcome {
    Created,
    AlreadyExists,
    Failed,
}

/// Per-selection result. Failed items carry a stable code, never a secret.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportItemResult {
    pub candidate_id: String,
    pub source_id: String,
    pub label: String,
    pub outcome: ImportOutcome,
    pub account_id: Option<String>,
    pub error_code: Option<String>,
}

/// Keeps a selected candidate's identity for the commit-time re-read. No
/// secret is retained between preview and commit.
#[derive(Debug, Clone)]
pub struct PendingCandidate {
    pub source_id: &'static str,
    pub source_ref: String,
    pub fingerprint: String,
    pub expires_at: u64,
}
