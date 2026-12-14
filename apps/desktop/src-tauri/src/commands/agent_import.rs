//! Read-only local agent import: preview and commit commands.
//!
//! Preview never carries a secret; commit re-reads the source, verifies the
//! candidate fingerprint, and only then runs the normal account-creation
//! path (keyring → provider → account). No source file or database is ever
//! written by this module.

use super::{AppHandle, AppRuntime, Arc, CommandError, State, unix_seconds};
use crate::importers::coordinator::{self, ExistingProvider, MAX_SELECTIONS, PreviewRequest};
use crate::importers::model::{
    AgentImportPreview, CandidateStatus, ImportItemResult, ImportOutcome, ImportSelection,
    WireProtocol, codes,
};
use crate::importers::paths::PathResolver;
use std::collections::{HashMap, HashSet};

/// Scans the fixed allow-list and returns a secret-free preview. File and
/// SQLite reads happen off the async workers; nothing outside this process
/// observes the scan.
#[tauri::command]
pub async fn agent_import_preview(
    state: State<'_, Arc<AppRuntime>>,
) -> Result<AgentImportPreview, CommandError> {
    let existing = existing_providers(state.inner())?;
    let (profiles, _) = crate::providers::builtin::all_manifest_profiles(Some(&state.data_dir));
    let store = state.import_previews.clone();
    let now = unix_seconds();
    tauri::async_runtime::spawn_blocking(move || {
        let paths = PathResolver::from_env();
        coordinator::build_preview(
            &PreviewRequest {
                paths: &paths,
                profiles: &profiles,
                existing: &existing,
                now,
            },
            &store,
        )
    })
    .await
    .map_err(|error| CommandError::InvalidInput(format!("import preview failed: {error}")))
}

/// Returns a one-time LAN consent token for a pending candidate, mirroring
/// the setup form's consent flow. The token is issued only after Rust
/// re-reads the source and re-classifies the exact target.
#[tauri::command]
pub async fn agent_import_lan_consent(
    candidate_id: String,
    state: State<'_, Arc<AppRuntime>>,
) -> Result<Option<String>, CommandError> {
    let now = unix_seconds();
    let pending = state
        .import_previews
        .peek(&candidate_id, now)
        .map_err(|code| CommandError::InvalidInput(code.to_owned()))?;
    let raw = coordinator::reread_candidate(&PathResolver::from_env(), &pending)
        .map_err(|code| CommandError::InvalidInput(code.to_owned()))?;
    let target = raw.base_url.clone();
    let is_lan = tauri::async_runtime::spawn_blocking(move || super::lan::resolves_to_lan(&target))
        .await
        .map_err(|error| {
            CommandError::InvalidInput(format!("LAN classification failed: {error}"))
        })?;
    if !is_lan {
        return Ok(None);
    }
    Ok(Some(state.lan_consents.begin(&raw.base_url, now)))
}

/// Imports the selected candidates. Each selection is independent: one
/// failure never rolls back or blocks the others, and the response carries a
/// stable code per item. Created accounts are refreshed best-effort.
#[tauri::command]
#[allow(clippy::too_many_lines)]
pub async fn agent_import_commit(
    app: AppHandle,
    selections: Vec<ImportSelection>,
    state: State<'_, Arc<AppRuntime>>,
) -> Result<Vec<ImportItemResult>, CommandError> {
    if selections.is_empty() {
        return Err(CommandError::InvalidInput(
            "select at least one candidate to import".to_owned(),
        ));
    }
    if selections.len() > MAX_SELECTIONS {
        return Err(CommandError::InvalidInput(format!(
            "at most {MAX_SELECTIONS} candidates can be imported at once"
        )));
    }
    let mut seen = HashSet::with_capacity(selections.len());
    for selection in &selections {
        if !seen.insert(selection.candidate_id.as_str()) {
            return Err(CommandError::InvalidInput(
                "duplicate candidate in the selection".to_owned(),
            ));
        }
    }

    let existing = existing_providers(state.inner())?;
    let (profiles, _) = crate::providers::builtin::all_manifest_profiles(Some(&state.data_dir));
    let paths = PathResolver::from_env();
    let mut results = Vec::with_capacity(selections.len());
    let mut created_ids = Vec::new();

    for selection in selections {
        let candidate_id = selection.candidate_id.clone();
        let fallback_label = selection.label.clone().unwrap_or_default();
        let now = unix_seconds();
        let pending = match state.import_previews.take(&candidate_id, now) {
            Ok(pending) => pending,
            Err(code) => {
                results.push(failed(candidate_id, String::new(), fallback_label, code));
                continue;
            }
        };
        let source_id = pending.source_id.to_owned();
        let pending_for_read = pending.clone();
        let paths_for_read = paths.clone();
        let raw = match tauri::async_runtime::spawn_blocking(move || {
            coordinator::reread_candidate(&paths_for_read, &pending_for_read)
        })
        .await
        {
            Ok(Ok(raw)) => raw,
            Ok(Err(code)) => {
                results.push(failed(candidate_id, source_id, fallback_label, code));
                continue;
            }
            Err(_) => {
                results.push(failed(
                    candidate_id,
                    source_id,
                    fallback_label,
                    codes::CANDIDATE_CHANGED,
                ));
                continue;
            }
        };

        let evaluation = coordinator::evaluate(&raw, &profiles, &existing);
        let label = selection
            .label
            .as_deref()
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .map_or_else(|| raw.display_name.clone(), str::to_owned);
        let base_url = raw.base_url.clone();

        match evaluation.status {
            CandidateStatus::AlreadyExists => {
                results.push(ImportItemResult {
                    candidate_id,
                    source_id,
                    label,
                    outcome: ImportOutcome::AlreadyExists,
                    account_id: None,
                    error_code: None,
                });
                continue;
            }
            CandidateStatus::New => {}
            CandidateStatus::Conflict => {
                results.push(failed_with_label(
                    candidate_id,
                    source_id,
                    label,
                    codes::ENDPOINT_PROTOCOL_MISMATCH,
                ));
                continue;
            }
            CandidateStatus::MissingCredential => {
                results.push(failed_with_label(
                    candidate_id,
                    source_id,
                    label,
                    codes::CREDENTIAL_MISSING,
                ));
                continue;
            }
            CandidateStatus::OauthOnly => {
                results.push(failed_with_label(
                    candidate_id,
                    source_id,
                    label,
                    codes::SUBSCRIPTION_ONLY,
                ));
                continue;
            }
            CandidateStatus::Unsupported => {
                results.push(failed_with_label(
                    candidate_id,
                    source_id,
                    label,
                    evaluation
                        .reason_code
                        .unwrap_or(codes::ENDPOINT_UNSUPPORTED),
                ));
                continue;
            }
            CandidateStatus::RequiresReview => {
                // Local proxies and custom headers are never imported
                // silently: the user must add them through the setup form,
                // where the LAN consent prompt and header review live.
                results.push(failed_with_label(
                    candidate_id,
                    source_id,
                    label,
                    evaluation
                        .reason_code
                        .unwrap_or(codes::CUSTOM_HEADERS_UNSUPPORTED),
                ));
                continue;
            }
        }

        let Some(credential) = raw.credential.as_ref() else {
            results.push(failed_with_label(
                candidate_id,
                source_id,
                label,
                codes::CREDENTIAL_MISSING,
            ));
            continue;
        };
        let Some(api_format) = raw.protocol.creation_format() else {
            results.push(failed_with_label(
                candidate_id,
                source_id,
                label,
                codes::PROTOCOL_UNSUPPORTED,
            ));
            continue;
        };

        // The setup form asks for consent before submitting; the import path
        // uses the same one-time token ledger. A token is issued by
        // `agent_import_lan_consent`, never synthesized here.
        let target = base_url.clone();
        let is_lan =
            tauri::async_runtime::spawn_blocking(move || super::lan::resolves_to_lan(&target))
                .await
                .unwrap_or(false);
        if is_lan && selection.lan_consent_token.is_none() {
            // Keep the handle alive so the dialog can confirm the LAN notice
            // and retry this candidate without a full rescan.
            state
                .import_previews
                .restore(candidate_id.clone(), pending.clone());
            results.push(failed_with_label(
                candidate_id,
                source_id,
                label,
                codes::LAN_CONSENT_REQUIRED,
            ));
            continue;
        }

        let api_key = credential.as_str().to_owned();
        let input = super::accounts::GenericOpenAiAccountInput {
            provider_id: evaluation.suggested_provider_id.clone(),
            label: label.clone(),
            base_url,
            api_key,
            quota_endpoint: None,
            usage_endpoint: None,
            balance_endpoint: None,
            lan_consent_token: selection.lan_consent_token.clone(),
            api_format: if evaluation.builtin {
                None
            } else {
                Some(api_format.to_owned())
            },
        };
        match super::accounts::create_account(state.inner(), input).await {
            Ok(view) => {
                created_ids.push(view.id.clone());
                results.push(ImportItemResult {
                    candidate_id,
                    source_id,
                    label,
                    outcome: ImportOutcome::Created,
                    account_id: Some(view.id),
                    error_code: None,
                });
            }
            Err(error) => {
                tracing::warn!(code = error.code(), "agent import account creation failed");
                results.push(failed_with_label(
                    candidate_id,
                    source_id,
                    label,
                    codes::ACCOUNT_CREATE_FAILED,
                ));
            }
        }
    }

    if !created_ids.is_empty()
        && let Err(error) =
            super::accounts::refresh_accounts_list(state.inner(), Some(&app), created_ids, false)
                .await
    {
        tracing::warn!(code = error.code(), "initial agent-import refresh failed");
    }

    Ok(results)
}

fn existing_providers(state: &AppRuntime) -> Result<Vec<ExistingProvider>, CommandError> {
    let repository = state.repository()?;
    let providers = repository.providers()?;
    let accounts = repository.accounts()?;
    let labels: HashMap<String, String> = accounts
        .into_iter()
        .map(|account| (account.provider_id, account.label))
        .collect();
    Ok(providers
        .into_iter()
        .map(|config| ExistingProvider {
            account_label: labels.get(&config.id).cloned(),
            protocol: WireProtocol::from(config.effective_wire_format()),
            base_url: config.base_url,
            provider_id: config.id,
        })
        .collect())
}

/// Kept for callers that already know the display label (a re-read failure
/// may not have one).
fn failed_with_label(
    candidate_id: String,
    source_id: String,
    label: String,
    code: &'static str,
) -> ImportItemResult {
    ImportItemResult {
        candidate_id,
        source_id,
        label,
        outcome: ImportOutcome::Failed,
        account_id: None,
        error_code: Some(code.to_owned()),
    }
}

fn failed(candidate_id: String, source_id: String, label: String, code: &str) -> ImportItemResult {
    ImportItemResult {
        candidate_id,
        source_id,
        label,
        outcome: ImportOutcome::Failed,
        account_id: None,
        error_code: Some(code.to_owned()),
    }
}
