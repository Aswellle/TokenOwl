//! The explicit source allow-list and shared read helpers.
//!
//! Every reader opens one known file or database. There is no directory
//! walk, no glob search, and no environment-script execution anywhere in
//! this module tree.

pub mod alma;
pub mod cc_switch;
pub mod claude_code;
pub mod codex;
pub mod gemini_cli;
pub mod opencode;

use super::model::{
    MAX_DISPLAY_NAME_CHARS, MAX_MODEL_ID_CHARS, MAX_MODELS_PER_CANDIDATE, SourceRead, codes,
};
use super::paths::PathResolver;
use std::path::Path;

/// Hard cap on any configuration file read by the importer.
pub const MAX_CONFIG_BYTES: u64 = 8 * 1024 * 1024;
/// Hard cap for a SQLite row's JSON payload.
pub const MAX_ROW_BYTES: usize = 512 * 1024;

/// A read failure with a stable reason code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadError {
    NotFound,
    PermissionDenied,
    TooLarge,
    NotRegular,
    Unreadable,
}

impl ReadError {
    pub fn code(self) -> &'static str {
        match self {
            Self::NotFound => codes::SOURCE_NOT_FOUND,
            Self::PermissionDenied => codes::SOURCE_PERMISSION_DENIED,
            Self::TooLarge => codes::SOURCE_TOO_LARGE,
            Self::NotRegular | Self::Unreadable => codes::SOURCE_FORMAT_UNSUPPORTED,
        }
    }

    pub fn into_source_read(self) -> SourceRead {
        if self == Self::NotFound {
            SourceRead::not_found()
        } else {
            SourceRead::error(self.code())
        }
    }
}

/// Reads one known regular file as UTF-8 text, refusing symlinks and files
/// over [`MAX_CONFIG_BYTES`].
pub fn read_text(path: Option<&Path>) -> Result<String, ReadError> {
    let path = path.ok_or(ReadError::NotFound)?;
    let metadata = std::fs::symlink_metadata(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => ReadError::NotFound,
        std::io::ErrorKind::PermissionDenied => ReadError::PermissionDenied,
        _ => ReadError::Unreadable,
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(ReadError::NotRegular);
    }
    if metadata.len() > MAX_CONFIG_BYTES {
        return Err(ReadError::TooLarge);
    }
    let bytes = std::fs::read(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => ReadError::NotFound,
        std::io::ErrorKind::PermissionDenied => ReadError::PermissionDenied,
        _ => ReadError::Unreadable,
    })?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned())
}

/// Opens a SQLite source with the read-only flag and a connection-local
/// `query_only` guard. `TokenOwl` never migrates, writes, or checkpoints the
/// source database; SQLite itself may create a transient `-shm` while a WAL
/// database is read, but the importer never asks for a write.
pub fn open_sqlite_read_only(path: &Path) -> Result<rusqlite::Connection, &'static str> {
    use rusqlite::{Connection, OpenFlags};
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(map_sqlite_open_error)?;
    let _ = connection.busy_timeout(std::time::Duration::from_millis(1_500));
    let _ = connection.pragma_update(None, "query_only", true);
    Ok(connection)
}

pub fn map_sqlite_open_error(error: rusqlite::Error) -> &'static str {
    use rusqlite::ErrorCode;
    match error.sqlite_error_code() {
        Some(ErrorCode::CannotOpen | ErrorCode::ReadOnly | ErrorCode::PermissionDenied) => {
            codes::SOURCE_PERMISSION_DENIED
        }
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => codes::SOURCE_BUSY,
        _ => codes::SOURCE_FORMAT_UNSUPPORTED,
    }
}

/// A process-lifetime source fingerprint: file size, mtime, and identity.
/// It never hashes the secret and is only kept in the in-memory preview map.
pub fn fingerprint_file(path: Option<&Path>, source_ref: &str) -> String {
    let (len, modified) =
        path.and_then(|path| std::fs::metadata(path).ok())
            .map_or((0, 0), |metadata| {
                let modified = metadata
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |duration| duration.as_nanos());
                (metadata.len(), modified)
            });
    fingerprint_parts(&[source_ref, &len.to_string(), &modified.to_string()])
}

/// FNV-1a over non-secret identity components. Stable across releases.
pub fn fingerprint_parts(parts: &[&str]) -> String {
    let joined = parts.join("\u{1f}");
    format!("{:016x}", crate::usage::fnv1a64(joined.as_bytes()))
}

/// Trims, deduplicates, and bounds model identifiers. Control characters are
/// rejected: they can corrupt terminal/UI output and never belong in a model
/// id. Order is preserved.
pub fn clean_models(values: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut models = Vec::new();
    for value in values {
        let trimmed = value.trim();
        if trimmed.is_empty()
            || trimmed.chars().count() > MAX_MODEL_ID_CHARS
            || trimmed.chars().any(char::is_control)
        {
            continue;
        }
        if !models.iter().any(|existing| existing == trimmed) {
            models.push(trimmed.to_owned());
        }
        if models.len() >= MAX_MODELS_PER_CANDIDATE {
            break;
        }
    }
    models
}

/// A display label bounded in characters and stripped of control characters.
pub fn clean_label(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let cleaned: String = trimmed
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_DISPLAY_NAME_CHARS)
        .collect();
    (!cleaned.trim().is_empty()).then(|| cleaned.trim().to_owned())
}

/// One reader in the explicit allow-list.
pub trait AgentConfigSource: Send + Sync {
    fn id(&self) -> &'static str;
    fn display_name(&self) -> &'static str;
    fn read(&self, paths: &PathResolver) -> SourceRead;
}

/// The complete allow-list, in display order. Adding a source requires a new
/// reader and an entry here; no dynamic discovery exists.
pub fn sources() -> Vec<Box<dyn AgentConfigSource>> {
    vec![
        Box::new(claude_code::ClaudeCodeSource),
        Box::new(codex::CodexSource),
        Box::new(cc_switch::CcSwitchSource),
        Box::new(opencode::OpenCodeSource),
        Box::new(alma::AlmaSource),
        Box::new(gemini_cli::GeminiCliSource),
    ]
}

pub fn find_source(id: &str) -> Option<Box<dyn AgentConfigSource>> {
    sources().into_iter().find(|source| source.id() == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models_are_trimmed_deduplicated_and_bounded() {
        let models = clean_models([
            " gpt-5 ".to_owned(),
            "gpt-5".to_owned(),
            String::new(),
            "bad\nmodel".to_owned(),
            "x".repeat(MAX_MODEL_ID_CHARS + 1),
            "claude-sonnet".to_owned(),
        ]);
        assert_eq!(models, vec!["gpt-5", "claude-sonnet"]);
    }

    #[test]
    fn labels_strip_control_characters_and_stop_at_the_cap() {
        let label = clean_label("  A\u{0}B  ").expect("label");
        assert_eq!(label, "AB");
        assert!(clean_label("   ").is_none());
        assert!(
            clean_label(&"字".repeat(MAX_DISPLAY_NAME_CHARS + 10))
                .expect("label")
                .chars()
                .count()
                <= MAX_DISPLAY_NAME_CHARS
        );
    }

    #[test]
    fn forbidden_agents_are_not_in_the_allow_list() {
        let ids: Vec<&str> = sources().iter().map(|source| source.id()).collect();
        assert_eq!(
            ids,
            vec![
                "claude-code",
                "codex",
                "cc-switch",
                "opencode",
                "alma",
                "gemini-cli"
            ]
        );
    }
}
