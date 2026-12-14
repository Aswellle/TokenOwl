//! Preview assembly and the short-lived candidate handles consumed by the
//! commit path.
//!
//! The coordinator never persists a secret and never returns one: a preview
//! carries [`CandidateView`] only, and a handle maps back to the source row
//! so commit can re-read it. Handles are random, expire quickly, and are
//! removed on first use, so a renderer cannot enumerate source paths.

use super::model::{
    AgentImportPreview, CandidateStatus, CandidateView, PendingCandidate, RawCandidate, SourceView,
    WireProtocol, codes,
};
use super::normalize::{match_builtin, normalize_base_url};
use super::paths::PathResolver;
use super::sources;
use crate::providers::builtin::ManifestProfile;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Upper bound on one commit request. The UI imports a handful at a time;
/// a larger batch would only multiply keyring writes and provider requests.
pub const MAX_SELECTIONS: usize = 50;

/// A provider already present in `TokenOwl`, used to avoid importing the same
/// endpoint twice. Only non-secret connection facts are kept.
#[derive(Debug, Clone)]
pub struct ExistingProvider {
    pub provider_id: String,
    pub base_url: String,
    pub protocol: WireProtocol,
    pub account_label: Option<String>,
}

/// How a candidate relates to an existing provider row.
#[derive(Debug, Clone, Copy)]
pub enum ExistingMatch<'a> {
    None,
    Same(&'a ExistingProvider),
    Conflict(&'a ExistingProvider),
}

#[derive(Debug, Clone)]
pub struct Evaluation {
    pub status: CandidateStatus,
    /// Whether the endpoint matches a built-in manifest exactly. A built-in
    /// account takes its endpoints and wire format from the manifest.
    pub builtin: bool,
    pub provider_name: String,
    pub suggested_provider_id: String,
    pub matched_account_label: Option<String>,
    pub reason_code: Option<&'static str>,
}

/// Session-scoped handles for preview candidates. Cloning shares the map, so
/// every runtime copy sees the same handles.
#[derive(Default, Clone)]
pub struct ImportPreviewStore {
    pending: Arc<Mutex<HashMap<String, PendingCandidate>>>,
}

impl ImportPreviewStore {
    /// Stores a pending candidate and returns its opaque handle. Expired
    /// handles are pruned on the same lock so the map cannot grow without
    /// bound across repeated previews.
    pub fn insert(&self, candidate: PendingCandidate, now: u64) -> String {
        let id = format!("candidate-{}", nanoid::nanoid!(18));
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pending.retain(|_, entry| entry.expires_at > now);
        pending.insert(id.clone(), candidate);
        id
    }

    /// Reads a handle without consuming it (used by the LAN consent step).
    pub fn peek(&self, candidate_id: &str, now: u64) -> Result<PendingCandidate, &'static str> {
        let pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match pending.get(candidate_id) {
            Some(entry) if entry.expires_at > now => Ok(entry.clone()),
            Some(_) => Err(codes::CANDIDATE_EXPIRED),
            None => Err(codes::CANDIDATE_NOT_FOUND),
        }
    }

    /// Puts a handle back after a pre-flight failure (for example a missing
    /// LAN confirmation) so the user can confirm and retry without a rescan.
    pub fn restore(&self, candidate_id: String, candidate: PendingCandidate) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pending.entry(candidate_id).or_insert(candidate);
    }

    /// Consumes a handle. A second commit with the same id is rejected,
    /// which also makes a retried IPC call idempotent at the handle level.
    pub fn take(&self, candidate_id: &str, now: u64) -> Result<PendingCandidate, &'static str> {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match pending.remove(candidate_id) {
            Some(entry) if entry.expires_at > now => Ok(entry),
            Some(_) => Err(codes::CANDIDATE_EXPIRED),
            None => Err(codes::CANDIDATE_NOT_FOUND),
        }
    }
}

pub struct PreviewRequest<'a> {
    pub paths: &'a PathResolver,
    pub profiles: &'a [ManifestProfile],
    pub existing: &'a [ExistingProvider],
    pub now: u64,
}

/// Reads the complete allow-list and builds the secret-free preview. Every
/// source is reported even when it is absent or unreadable, so the UI can
/// explain what was and was not detected.
pub fn build_preview(
    request: &PreviewRequest<'_>,
    store: &ImportPreviewStore,
) -> AgentImportPreview {
    let expires_at = request.now.saturating_add(super::model::PREVIEW_TTL_SECS);
    let mut source_views = Vec::new();
    let mut candidates = Vec::new();

    for source in sources::sources() {
        let read = source.read(request.paths);
        source_views.push(SourceView {
            id: source.id().to_owned(),
            name: source.display_name().to_owned(),
            detected: !matches!(
                read.state,
                super::model::SourceState::NotFound | super::model::SourceState::NotScanned
            ),
            state: read.state,
            candidate_count: read.candidates.len(),
            error_code: read.error_code.map(str::to_owned),
            notices: read.notices.iter().map(|code| (*code).to_owned()).collect(),
        });
        for raw in read.candidates {
            let evaluation = evaluate(&raw, request.profiles, request.existing);
            let safe_base_host = normalize_base_url(&raw.base_url)
                .ok()
                .map(|endpoint| endpoint.safe_host);
            let selected_by_default =
                evaluation.status == CandidateStatus::New && raw.credential.is_some();
            let candidate_id = store.insert(
                PendingCandidate {
                    source_id: raw.source_id,
                    source_ref: raw.source_ref.clone(),
                    fingerprint: raw.source_fingerprint.clone(),
                    expires_at,
                },
                request.now,
            );
            candidates.push(CandidateView {
                candidate_id,
                source_id: raw.source_id.to_owned(),
                source_name: source.display_name().to_owned(),
                agent_kind: raw.agent_kind.to_owned(),
                label: raw.display_name,
                provider_name: evaluation.provider_name,
                suggested_provider_id: evaluation.suggested_provider_id,
                safe_base_host,
                protocol: raw.protocol.as_str().to_owned(),
                agent_wire_mode: raw.agent_wire_mode,
                models: raw.models,
                credential_state: raw.credential_state,
                status: evaluation.status,
                matched_account_label: evaluation.matched_account_label,
                reason_code: evaluation.reason_code.map(str::to_owned),
                warnings: raw.warnings,
                selected_by_default,
            });
        }
    }

    AgentImportPreview {
        generated_at: request.now,
        expires_at,
        sources: source_views,
        candidates,
    }
}

/// Decides a candidate's status without touching a secret. The same function
/// runs at commit so preview and commit cannot disagree.
pub fn evaluate(
    raw: &RawCandidate,
    profiles: &[ManifestProfile],
    existing: &[ExistingProvider],
) -> Evaluation {
    let builtin = match_builtin(profiles, &raw.base_url, raw.protocol);
    let provider_name = builtin.map_or_else(|| "Custom".to_owned(), |profile| profile.name.clone());
    let suggested_provider_id = builtin.map_or_else(
        || "generic.openai_compatible".to_owned(),
        |profile| profile.id.clone(),
    );
    let existing_match = match_existing(raw, existing);
    let matched_account_label = match existing_match {
        ExistingMatch::Same(provider) | ExistingMatch::Conflict(provider) => {
            provider.account_label.clone()
        }
        ExistingMatch::None => None,
    };

    let (status, reason_code) = match raw.status_hint {
        Some(CandidateStatus::OauthOnly) => (CandidateStatus::OauthOnly, raw.reason_code),
        Some(CandidateStatus::Unsupported) => (CandidateStatus::Unsupported, raw.reason_code),
        Some(CandidateStatus::RequiresReview) => (CandidateStatus::RequiresReview, raw.reason_code),
        _ if raw.protocol == WireProtocol::Unknown => (
            CandidateStatus::Unsupported,
            Some(codes::PROTOCOL_UNSUPPORTED),
        ),
        _ => match existing_match {
            ExistingMatch::Same(_) => (CandidateStatus::AlreadyExists, None),
            ExistingMatch::Conflict(_) => (
                CandidateStatus::Conflict,
                Some(codes::ENDPOINT_PROTOCOL_MISMATCH),
            ),
            ExistingMatch::None if raw.credential.is_none() => (
                CandidateStatus::MissingCredential,
                Some(codes::CREDENTIAL_MISSING),
            ),
            ExistingMatch::None => (CandidateStatus::New, None),
        },
    };

    Evaluation {
        status,
        builtin: builtin.is_some(),
        provider_name,
        suggested_provider_id,
        matched_account_label,
        reason_code,
    }
}

fn match_existing<'a>(raw: &RawCandidate, existing: &'a [ExistingProvider]) -> ExistingMatch<'a> {
    let Ok(normalized) = normalize_base_url(&raw.base_url) else {
        return ExistingMatch::None;
    };
    let mut conflict = None;
    for provider in existing {
        let Ok(current) = normalize_base_url(&provider.base_url) else {
            continue;
        };
        if current.url != normalized.url {
            continue;
        }
        if provider.protocol == raw.protocol {
            return ExistingMatch::Same(provider);
        }
        conflict = Some(provider);
    }
    conflict.map_or(ExistingMatch::None, ExistingMatch::Conflict)
}

/// Re-reads one source and returns the exact candidate the handle referred
/// to. A changed file, a removed row, or a changed fingerprint fails closed
/// instead of importing a value the user did not preview.
pub fn reread_candidate(
    paths: &PathResolver,
    pending: &PendingCandidate,
) -> Result<RawCandidate, &'static str> {
    let source = sources::find_source(pending.source_id).ok_or(codes::CANDIDATE_CHANGED)?;
    let read = source.read(paths);
    let candidate = read
        .candidates
        .into_iter()
        .find(|candidate| candidate.source_ref == pending.source_ref)
        .ok_or(codes::CANDIDATE_CHANGED)?;
    if candidate.source_fingerprint != pending.fingerprint {
        return Err(codes::CANDIDATE_CHANGED);
    }
    Ok(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::importers::model::PREVIEW_TTL_SECS;
    use std::path::{Path, PathBuf};

    const TOKEN: &str = "TEST_IMPORT_TOKEN";

    fn temp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tokenowl-coordinator-{tag}-{}-{}",
            std::process::id(),
            nanoid::nanoid!(6)
        ));
        std::fs::create_dir_all(dir.join(".claude")).expect("dir");
        dir
    }

    fn resolver(home: &Path) -> PathResolver {
        PathResolver::new(
            Some(home.to_path_buf()),
            Some(home.join(".config")),
            Some(home.join(".local").join("share")),
            Some(home.to_path_buf()),
            Some(home.to_path_buf()),
        )
    }

    fn write_claude(home: &Path, base_url: &str) {
        std::fs::write(
            home.join(".claude").join("settings.json"),
            format!(
                r#"{{"env":{{"ANTHROPIC_BASE_URL":"{base_url}","ANTHROPIC_AUTH_TOKEN":"{TOKEN}","ANTHROPIC_MODEL":"claude-sonnet"}}}}"#
            ),
        )
        .expect("settings");
    }

    fn request<'a>(
        paths: &'a PathResolver,
        profiles: &'a [ManifestProfile],
        existing: &'a [ExistingProvider],
        now: u64,
    ) -> PreviewRequest<'a> {
        PreviewRequest {
            paths,
            profiles,
            existing,
            now,
        }
    }

    fn profiles() -> Vec<ManifestProfile> {
        crate::providers::builtin::all_manifest_profiles(None).0
    }

    #[test]
    fn the_preview_never_carries_the_secret_or_the_full_path() {
        let home = temp_home("secret");
        write_claude(&home, "https://relay.example.com/v1");
        let paths = resolver(&home);
        let profiles = profiles();
        let store = ImportPreviewStore::default();
        let preview = build_preview(&request(&paths, &profiles, &[], 1_000), &store);
        let candidate = preview
            .candidates
            .iter()
            .find(|candidate| candidate.source_id == "claude-code")
            .expect("candidate");
        assert_eq!(candidate.status, CandidateStatus::New);
        assert_eq!(
            candidate.credential_state,
            crate::importers::model::CredentialState::Present
        );
        assert!(candidate.selected_by_default);
        assert_eq!(
            candidate.safe_base_host.as_deref(),
            Some("relay.example.com")
        );
        let json = serde_json::to_string(&preview).expect("serialize");
        assert!(!json.contains(TOKEN));
        assert!(!json.contains("/v1"), "the endpoint path must stay in Rust");
        assert!(!json.contains("settings.json"));
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn existing_endpoints_are_not_offered_twice_and_protocol_conflicts_are_flagged() {
        let home = temp_home("existing");
        write_claude(&home, "https://relay.example.com/v1");
        let paths = resolver(&home);
        let profiles = profiles();
        let store = ImportPreviewStore::default();
        let same = ExistingProvider {
            provider_id: "anthropic:account-1".to_owned(),
            base_url: "https://relay.example.com/v1".to_owned(),
            protocol: WireProtocol::Anthropic,
            account_label: Some("Existing relay".to_owned()),
        };
        let preview = build_preview(&request(&paths, &profiles, &[same], 1_000), &store);
        let candidate = preview
            .candidates
            .iter()
            .find(|candidate| candidate.source_id == "claude-code")
            .expect("candidate");
        assert_eq!(candidate.status, CandidateStatus::AlreadyExists);
        assert_eq!(
            candidate.matched_account_label.as_deref(),
            Some("Existing relay")
        );
        assert!(!candidate.selected_by_default);

        let conflict = ExistingProvider {
            provider_id: "openai:account-2".to_owned(),
            base_url: "https://relay.example.com/v1".to_owned(),
            protocol: WireProtocol::OpenAiCompatible,
            account_label: None,
        };
        let store = ImportPreviewStore::default();
        let preview = build_preview(&request(&paths, &profiles, &[conflict], 1_000), &store);
        let candidate = preview
            .candidates
            .iter()
            .find(|candidate| candidate.source_id == "claude-code")
            .expect("candidate");
        assert_eq!(candidate.status, CandidateStatus::Conflict);
        assert_eq!(
            candidate.reason_code.as_deref(),
            Some(codes::ENDPOINT_PROTOCOL_MISMATCH)
        );
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn handles_expire_and_are_single_use() {
        let home = temp_home("handles");
        write_claude(&home, "https://relay.example.com/v1");
        let paths = resolver(&home);
        let profiles = profiles();
        let store = ImportPreviewStore::default();
        let preview = build_preview(&request(&paths, &profiles, &[], 1_000), &store);
        let handle = preview
            .candidates
            .iter()
            .find(|candidate| candidate.source_id == "claude-code")
            .expect("candidate")
            .candidate_id
            .clone();
        let pending = store.peek(&handle, 1_000).expect("peek");
        let reread = reread_candidate(&paths, &pending).expect("reread");
        assert_eq!(reread.source_id, "claude-code");
        assert!(store.take(&handle, 1_000).is_ok());
        assert_eq!(
            store.take(&handle, 1_000).unwrap_err(),
            codes::CANDIDATE_NOT_FOUND
        );

        let store = ImportPreviewStore::default();
        let preview = build_preview(&request(&paths, &profiles, &[], 1_000), &store);
        let handle = preview
            .candidates
            .iter()
            .find(|candidate| candidate.source_id == "claude-code")
            .expect("candidate")
            .candidate_id
            .clone();
        assert_eq!(
            store
                .take(&handle, 1_000 + PREVIEW_TTL_SECS + 1)
                .unwrap_err(),
            codes::CANDIDATE_EXPIRED
        );
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn a_changed_fingerprint_fails_closed() {
        let home = temp_home("changed");
        write_claude(&home, "https://relay.example.com/v1");
        let paths = resolver(&home);
        let profiles = profiles();
        let store = ImportPreviewStore::default();
        let preview = build_preview(&request(&paths, &profiles, &[], 1_000), &store);
        let handle = preview
            .candidates
            .iter()
            .find(|candidate| candidate.source_id == "claude-code")
            .expect("candidate")
            .candidate_id
            .clone();
        let mut pending = store.peek(&handle, 1_000).expect("peek");
        pending.fingerprint = "stale".to_owned();
        assert_eq!(
            reread_candidate(&paths, &pending).unwrap_err(),
            codes::CANDIDATE_CHANGED
        );
        let _ = std::fs::remove_dir_all(home);
    }
}
