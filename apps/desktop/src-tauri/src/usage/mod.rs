//! Local AI-coding-agent usage sources.
//!
//! This is a separate data domain from the remote API quota pipeline: local
//! session records describe what coding agents consumed on this machine,
//! never what a provider's key-level API reports. The two never merge into
//! one number.
//!
//! Privacy contract (docs/05, goal spec): every source is opt-in, read-only,
//! restricted to its known directories, scanned incrementally with a
//! resumable cursor, and deduplicated idempotently. Prompt bodies, source
//! snippets, environment values, and raw log files are never read into
//! persistence, IPC, or logs — only token counts, model names, timestamps,
//! and session identifiers. Nothing here uploads anything anywhere.

use serde::{Deserialize, Serialize};
use std::io::{BufRead, Read as _, Seek as _};
use std::path::Path;

/// One normalized local usage observation. All token fields stay separate —
/// cache tokens are never folded into input or output — and a missing value
/// stays `None`, never zero.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalUsageEvent {
    /// Deterministic dedup key within the source (the record's own uuid or
    /// an equivalent stable identity). Never a hash of message content.
    pub source_event_id: String,
    /// RFC 3339 UTC instant of the record.
    pub occurred_at: String,
    pub session_id: Option<String>,
    pub model: Option<String>,
    /// The tool's own project identifier (its encoded project directory
    /// name); never an absolute filesystem path.
    pub project_ref: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    /// No local price table ships with the app, so cost is always unknown
    /// until a real price source exists — never estimated into existence.
    pub cost_estimate: Option<f64>,
}

/// A scan cursor: byte offset into one file, keyed by a stable hash of the
/// file's path, a fingerprint of the file's head, and a fingerprint of the
/// bytes immediately before the offset. Appending leaves all three
/// unchanged, so the next scan resumes; replacing or rewriting the file
/// changes at least one, so the scan restarts instead of misreading from a
/// stale offset. The path itself is deliberately not persisted: the cursor
/// only needs identity, and a full local path would leak the user's directory
/// layout into `SQLite`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanCursor {
    pub file_id: String,
    pub offset: u64,
    /// Fingerprint of the first [`HEAD_SIGNATURE_BYTES`] bytes.
    pub signature: String,
    /// Fingerprint of the last [`ANCHOR_BYTES`] bytes before `offset`.
    pub anchor: String,
    /// Parser-owned state to restore at the resume point, so a resumed scan
    /// sees what a whole-file scan would have accumulated — a running total
    /// to difference against, or a counter that keeps event identities
    /// stable. Opaque here; absent on cursors written before it existed and
    /// on sources whose parser needs none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail_state: Option<String>,
}

/// Bytes that identify a file's head. Any replacement or truncation at the
/// start changes this, while appends leave it alone.
const HEAD_SIGNATURE_BYTES: usize = 4 * 1024;
/// Bytes immediately before the cursor that prove the file's tail still
/// matches what was already read.
const ANCHOR_BYTES: u64 = 256;

/// Stable identity of one source file for cursor matching. FNV-1a is used
/// because it never changes between releases, unlike a randomized hasher.
pub fn file_identity(file: &Path) -> String {
    format!("{:016x}", fnv1a64(file.to_string_lossy().as_bytes()))
}

/// Fingerprint of the first `min(offset, HEAD_SIGNATURE_BYTES)` bytes, or
/// `None` when the file cannot be read. Limiting the range to bytes the scan
/// already consumed keeps an append from changing the fingerprint.
fn head_signature(path: &Path, offset: u64) -> Option<String> {
    let length = offset.min(u64::try_from(HEAD_SIGNATURE_BYTES).unwrap_or(u64::MAX));
    let handle = std::fs::File::open(path).ok()?;
    let mut head = Vec::new();
    handle.take(length).read_to_end(&mut head).ok()?;
    Some(format!("{:016x}:{}", fnv1a64(&head), head.len()))
}

/// Fingerprint of the bytes immediately before `offset`. `offset == 0` hashes
/// the empty slice, which is a valid anchor for a fresh file.
fn anchor_at(path: &Path, offset: u64) -> Option<String> {
    let start = offset.saturating_sub(ANCHOR_BYTES);
    let length = offset - start;
    let mut handle = std::fs::File::open(path).ok()?;
    handle.seek(std::io::SeekFrom::Start(start)).ok()?;
    let mut tail = Vec::new();
    handle.take(length).read_to_end(&mut tail).ok()?;
    if u64::try_from(tail.len()).unwrap_or(0) != length {
        return None;
    }
    Some(format!("{:016x}", fnv1a64(&tail)))
}

/// The cursor a completed file scan leaves behind, when the file is still
/// readable at that offset.
fn cursor_after_scan(file: &Path, offset: u64) -> Option<ScanCursor> {
    Some(ScanCursor {
        file_id: file_identity(file),
        offset,
        signature: head_signature(file, offset)?,
        anchor: anchor_at(file, offset)?,
        tail_state: None,
    })
}

/// Outcome of scanning one source.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanOutcome {
    pub source_id: String,
    pub scanned_files: usize,
    pub events: Vec<LocalUsageEvent>,
    /// Cursors after this scan, one per complete file read. Persisting these
    /// makes the next scan resume at the last complete line instead of
    /// re-reading every file.
    pub cursors: Vec<ScanCursor>,
    /// Files skipped for being too large, unreadable, or malformed — with a
    /// stable reason, never file content and never an absolute path.
    pub skipped: Vec<String>,
    pub errors: Vec<String>,
}

/// Hard caps protecting the scanner (and the user) from runaway files.
pub const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Lines longer than this cannot be a usage record worth keeping.
const MAX_LINE_BYTES: usize = 256 * 1024;

/// Stable, dependency-free FNV-1a 64: the dedup and identity hashes must not
/// change between app versions, which a randomized hasher would not honor.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Reads one line, keeping at most [`MAX_LINE_BYTES`] payload bytes in
/// `buffer` while still consuming the whole line. Returns
/// `(bytes_consumed, complete, truncated)`: `complete` is false when the
/// file ended without a trailing newline, which is how a scan avoids
/// parsing — and then skipping past — a half-written record, and `truncated`
/// is true when payload bytes had to be dropped because the line is longer
/// than the cap.
fn read_bounded_line(
    reader: &mut impl BufRead,
    buffer: &mut Vec<u8>,
) -> std::io::Result<(usize, bool, bool)> {
    buffer.clear();
    let mut total = 0usize;
    let mut truncated = false;
    loop {
        let (consumed, newline) = {
            let available = reader.fill_buf()?;
            if available.is_empty() {
                return Ok((total, false, truncated));
            }
            let newline = available.iter().position(|byte| *byte == b'\n');
            // The payload in this chunk is everything before the newline (or
            // the whole chunk while the line continues). Only payload bytes
            // count against the cap, and only their loss truncates — a line
            // whose payload exactly fills the cap is complete, not oversized.
            let payload = newline.unwrap_or(available.len());
            let keep = payload.min(MAX_LINE_BYTES.saturating_sub(buffer.len()));
            if keep > 0 {
                buffer.extend_from_slice(&available[..keep]);
            }
            truncated = truncated || payload > keep;
            let consumed = newline.map_or(available.len(), |position| position + 1);
            (consumed, newline.is_some())
        };
        total += consumed;
        reader.consume(consumed);
        if newline {
            return Ok((total, true, truncated));
        }
    }
}

/// The persisted cursor that still describes this file: same identity, not
/// past the end, and the head and the bytes before the offset both match.
/// `None` means the file is new, or was replaced or rewritten since the
/// cursor was written.
pub(crate) fn matching_cursor<'a>(
    file: &Path,
    cursors: &'a [ScanCursor],
) -> Option<&'a ScanCursor> {
    let metadata = std::fs::metadata(file).ok()?;
    let identity = file_identity(file);
    cursors.iter().find(|cursor| {
        cursor.file_id == identity
            && cursor.offset <= metadata.len()
            && head_signature(file, cursor.offset).as_deref() == Some(cursor.signature.as_str())
            && anchor_at(file, cursor.offset).as_deref() == Some(cursor.anchor.as_str())
    })
}

/// Where a scan of this file would resume: zero unless a cursor matches the
/// file identity, its head fingerprint, its length bound, and the bytes just
/// before the recorded offset. Also used by parsers that need to know whether
/// they are seeing the whole session or only its tail.
pub(crate) fn resume_start(file: &Path, cursors: &[ScanCursor]) -> u64 {
    matching_cursor(file, cursors).map_or(0, |cursor| cursor.offset)
}

/// Scans one JSONL file incrementally: resumes from the cursor that matches
/// the file identity and signature, parses only complete lines, and records
/// the resulting cursor. A file larger than [`MAX_FILE_BYTES`] is skipped
/// without being opened.
///
/// `on_line` receives the line text (without its terminator) and the line's
/// byte offset; the offset is stable across scans and is what per-line dedup
/// identities should use.
///
/// Returns the index of the cursor pushed onto `outcome.cursors`, so the
/// parser can attach its [`ScanCursor::tail_state`] to it; `None` when the
/// file was skipped or unreadable.
pub(crate) fn scan_jsonl_file(
    file: &Path,
    cursors: &[ScanCursor],
    outcome: &mut ScanOutcome,
    on_line: impl FnMut(&str, u64),
) -> Option<usize> {
    scan_jsonl_file_capped(file, cursors, outcome, MAX_FILE_BYTES, on_line)
}

/// [`scan_jsonl_file`] with an explicit total-size cap. The Magpie ledger is
/// append-only and legitimately larger than a session file, so its reader
/// raises the cap without weakening the agent-session scanner.
pub(crate) fn scan_jsonl_file_capped(
    file: &Path,
    cursors: &[ScanCursor],
    outcome: &mut ScanOutcome,
    max_file_bytes: u64,
    mut on_line: impl FnMut(&str, u64),
) -> Option<usize> {
    // `symlink_metadata` does not follow links. The sources are restricted to
    // known directories; a symlink wearing a `.jsonl` name would otherwise
    // read a file from outside that tree. Refuse it rather than follow.
    let Ok(metadata) = std::fs::symlink_metadata(file) else {
        return None;
    };
    if !metadata.is_file() {
        outcome
            .skipped
            .push(format!("{}: not a regular file", file_label(file)));
        return None;
    }
    if metadata.len() > max_file_bytes {
        outcome
            .skipped
            .push(format!("{}: file exceeds the size cap", file_label(file)));
        return None;
    }
    let start = resume_start(file, cursors);
    let Ok(mut handle) = std::fs::File::open(file) else {
        outcome
            .errors
            .push(format!("{}: file is unreadable", file_label(file)));
        return None;
    };
    if handle.seek(std::io::SeekFrom::Start(start)).is_err() {
        outcome
            .errors
            .push(format!("{}: file is not seekable", file_label(file)));
        return None;
    }
    let mut reader = std::io::BufReader::new(handle);
    let mut buffer = Vec::new();
    let mut offset = start;
    loop {
        let Ok((total, complete, truncated)) = read_bounded_line(&mut reader, &mut buffer) else {
            outcome
                .errors
                .push(format!("{}: read failed", file_label(file)));
            break;
        };
        if total == 0 {
            break;
        }
        if !complete {
            // A half-written trailing record stays for the next scan; its
            // bytes are not consumed because the cursor stops before it.
            break;
        }
        let line_start = offset;
        offset += u64::try_from(total).unwrap_or(u64::MAX);
        if truncated {
            // Oversized line: consume it, never parse a truncated record.
            outcome
                .skipped
                .push(format!("{}: line exceeds the size cap", file_label(file)));
            continue;
        }
        let text = String::from_utf8_lossy(&buffer);
        let text = text.trim_end_matches(['\n', '\r']);
        if !text.is_empty() {
            on_line(text, line_start);
        }
    }
    let cursor = cursor_after_scan(file, offset)?;
    outcome.cursors.push(cursor);
    outcome.scanned_files += 1;
    Some(outcome.cursors.len() - 1)
}

/// Largest zstd window a compressed source may declare. Codex's rollouts
/// declare a few megabytes at most; the bound keeps a crafted frame from
/// making the decoder reserve its default 128 MiB.
const MAX_ZSTD_WINDOW_BYTES: u64 = 32 * 1024 * 1024;

/// Scans a zstd-compressed JSONL file: the same line discipline as
/// [`scan_jsonl_file`], over the decompressed bytes. The compressed file must
/// stay under [`MAX_FILE_BYTES`] and the decompressed content under the same
/// cap, so a file cannot inflate without limit through the decoder. The
/// cursor records the compressed file, so an unchanged file is recognized on
/// the next scan without decoding it again.
pub(crate) fn scan_zstd_jsonl_file(
    file: &Path,
    outcome: &mut ScanOutcome,
    on_line: impl FnMut(&str, u64),
) -> Option<usize> {
    scan_zstd_jsonl_file_capped(file, outcome, MAX_FILE_BYTES, on_line)
}

fn scan_zstd_jsonl_file_capped(
    file: &Path,
    outcome: &mut ScanOutcome,
    max_decompressed_bytes: u64,
    mut on_line: impl FnMut(&str, u64),
) -> Option<usize> {
    let label = file_label(file);
    let Ok(metadata) = std::fs::symlink_metadata(file) else {
        return None;
    };
    if !metadata.is_file() {
        outcome.skipped.push(format!("{label}: not a regular file"));
        return None;
    }
    if metadata.len() > MAX_FILE_BYTES {
        outcome
            .skipped
            .push(format!("{label}: file exceeds the size cap"));
        return None;
    }
    let Ok(handle) = std::fs::File::open(file) else {
        outcome.errors.push(format!("{label}: file is unreadable"));
        return None;
    };
    let mut source = std::io::BufReader::new(handle);
    let Ok(frames) = ZstdFrames::new(&mut source) else {
        outcome
            .errors
            .push(format!("{label}: compressed file is not a zstd stream"));
        return None;
    };
    let mut buffered = std::io::BufReader::new(frames);
    let mut reader = (&mut buffered).take(max_decompressed_bytes);
    let mut buffer = Vec::new();
    let mut offset = 0u64;
    loop {
        let Ok((total, complete, truncated)) = read_bounded_line(&mut reader, &mut buffer) else {
            outcome.errors.push(format!("{label}: read failed"));
            break;
        };
        if total == 0 {
            break;
        }
        if !complete {
            // A compressed file is complete on disk, so a trailing line
            // without its newline means the file was cut short.
            outcome
                .skipped
                .push(format!("{label}: trailing record is incomplete"));
            break;
        }
        let line_start = offset;
        offset += u64::try_from(total).unwrap_or(u64::MAX);
        if truncated {
            outcome
                .skipped
                .push(format!("{label}: line exceeds the size cap"));
            continue;
        }
        let text = String::from_utf8_lossy(&buffer);
        let text = text.trim_end_matches(['\n', '\r']);
        if !text.is_empty() {
            on_line(text, line_start);
        }
    }
    if reader.limit() == 0 {
        outcome.skipped.push(format!(
            "{label}: decompressed content exceeds the size cap"
        ));
    }
    let cursor = cursor_after_scan(file, metadata.len())?;
    outcome.cursors.push(cursor);
    outcome.scanned_files += 1;
    Some(outcome.cursors.len() - 1)
}

/// A zstd stream read frame by frame. `FrameDecoder` decodes one frame at a
/// time, so each finished frame is followed by an attempt to start the next;
/// an empty or undecodable tail ends the stream once at least one frame has
/// been read, while a file that is not a zstd stream at all is an error.
struct ZstdFrames<'a, R: std::io::Read> {
    source: &'a mut R,
    decoder: ruzstd::decoding::FrameDecoder,
    frames: usize,
}

impl<'a, R: std::io::Read> ZstdFrames<'a, R> {
    fn new(source: &'a mut R) -> std::io::Result<Self> {
        let mut decoder = ruzstd::decoding::FrameDecoder::new();
        decoder.set_max_window_size(MAX_ZSTD_WINDOW_BYTES);
        let mut frames = Self {
            source,
            decoder,
            frames: 0,
        };
        frames.start_frame()?;
        Ok(frames)
    }

    /// Starts the next frame; `Ok(false)` once the stream has no more.
    fn start_frame(&mut self) -> std::io::Result<bool> {
        match self.decoder.init(&mut *self.source) {
            Ok(()) => {
                self.frames += 1;
                Ok(true)
            }
            Err(error) if self.frames == 0 => Err(std::io::Error::other(error)),
            Err(_) => Ok(false),
        }
    }
}

impl<R: std::io::Read> std::io::Read for ZstdFrames<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if self.decoder.can_collect() > 0 {
                return self.decoder.read(buf);
            }
            if self.decoder.is_finished() {
                return if self.start_frame()? {
                    continue;
                } else {
                    Ok(0)
                };
            }
            self.decoder
                .decode_blocks(
                    &mut *self.source,
                    ruzstd::decoding::BlockDecodingStrategy::UptoBlocks(1),
                )
                .map_err(std::io::Error::other)?;
        }
    }
}

/// A file name safe to show in UI skip/error summaries. Absolute paths never
/// leave the scanner: the source contract promises the user's directory
/// layout is not collected.
pub(crate) fn file_label(file: &Path) -> String {
    file.file_name().map_or_else(
        || "unknown file".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

pub mod claude_code;
pub mod codex;
pub mod magpie;
pub mod opencode;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv1a64_is_stable_and_collision_free_for_our_keys() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_ne!(fnv1a64(b"abc"), fnv1a64(b"abd"));
    }

    /// The scan is restricted to its known directories: a symlink inside one
    /// must not pull in a file from outside the tree.
    #[test]
    fn symlinked_files_are_refused_not_followed() {
        let dir = std::env::temp_dir().join(format!(
            "tokenowl-usagelink-{}-{}",
            std::process::id(),
            nanoid::nanoid!(6)
        ));
        std::fs::create_dir_all(&dir).expect("dir");
        let target = dir.join("outside.jsonl");
        std::fs::write(&target, "{\"secret\":\"outside\"}\n").expect("write target");
        let link = dir.join("linked.jsonl");
        #[cfg(unix)]
        let created = std::os::unix::fs::symlink(&target, &link).is_ok();
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_file(&target, &link).is_ok();
        #[cfg(not(any(unix, windows)))]
        let created = false;
        if !created {
            // Unprivileged Windows cannot create symlinks; nothing to verify.
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }

        let mut outcome = ScanOutcome {
            source_id: "test".to_owned(),
            scanned_files: 0,
            events: Vec::new(),
            cursors: Vec::new(),
            skipped: Vec::new(),
            errors: Vec::new(),
        };
        scan_jsonl_file(&link, &[], &mut outcome, |_, _| {
            panic!("a symlinked file must never be parsed");
        });
        assert_eq!(outcome.scanned_files, 0);
        assert!(
            outcome
                .skipped
                .iter()
                .any(|reason| reason.contains("not a regular file")),
            "got {:?}",
            outcome.skipped
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A line whose payload exactly fills the cap is a complete record, not
    /// an oversized one: only lines *longer* than the cap are skipped, and
    /// the scan keeps reading the lines behind a skipped one.
    #[test]
    fn a_line_exactly_the_cap_is_parsed_and_longer_ones_are_skipped() {
        let dir = std::env::temp_dir().join(format!(
            "tokenowl-usageline-{}-{}",
            std::process::id(),
            nanoid::nanoid!(6)
        ));
        std::fs::create_dir_all(&dir).expect("dir");

        let mut outcome = ScanOutcome {
            source_id: "test".to_owned(),
            scanned_files: 0,
            events: Vec::new(),
            cursors: Vec::new(),
            skipped: Vec::new(),
            errors: Vec::new(),
        };
        let mut seen: Vec<String> = Vec::new();

        let exact = dir.join("exact.jsonl");
        let payload = "x".repeat(MAX_LINE_BYTES);
        std::fs::write(&exact, format!("{payload}\n{{\"tail\":true}}\n")).expect("write");
        scan_jsonl_file(&exact, &[], &mut outcome, |line, _offset| {
            seen.push(line.to_owned());
        });
        assert_eq!(
            seen.len(),
            2,
            "the cap-filling line and its tail both parse"
        );
        assert_eq!(seen[0].len(), MAX_LINE_BYTES);
        assert!(outcome.skipped.is_empty(), "nothing was oversized");
        assert_eq!(outcome.errors, Vec::<String>::new());

        seen.clear();
        outcome.skipped.clear();
        let oversized = dir.join("oversized.jsonl");
        std::fs::write(&oversized, format!("{payload}y\n{{\"tail\":true}}\n")).expect("write");
        scan_jsonl_file(&oversized, &[], &mut outcome, |line, _offset| {
            seen.push(line.to_owned());
        });
        assert_eq!(seen.len(), 1, "only the tail parses");
        assert_eq!(seen[0], "{\"tail\":true}");
        assert_eq!(outcome.skipped.len(), 1);
        assert!(outcome.skipped[0].contains("line exceeds the size cap"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A zstd stream as a real tool writes it (generated with the reference
    /// library at level 3) and its plain twin, so the compressed scan can be
    /// checked against the plain one line for line.
    const ZSTD_FIXTURE: &[u8] =
        include_bytes!("../../tests/fixtures/codex/rollout-compressed.jsonl.zst");
    const PLAIN_FIXTURE: &str = include_str!("../../tests/fixtures/codex/rollout-compressed.jsonl");

    fn outcome() -> ScanOutcome {
        ScanOutcome {
            source_id: "test".to_owned(),
            scanned_files: 0,
            events: Vec::new(),
            cursors: Vec::new(),
            skipped: Vec::new(),
            errors: Vec::new(),
        }
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "tokenowl-zstd-{name}-{}-{}",
            std::process::id(),
            nanoid::nanoid!(6)
        ))
    }

    #[test]
    fn a_zstd_file_scans_to_the_same_lines_as_its_plain_twin() {
        let dir = temp_dir("twin");
        std::fs::create_dir_all(&dir).expect("dir");
        let compressed = dir.join("rollout.jsonl.zst");
        std::fs::write(&compressed, ZSTD_FIXTURE).expect("write zst");

        let mut lines = Vec::new();
        let mut outcome = outcome();
        let index = scan_zstd_jsonl_file(&compressed, &mut outcome, |line, offset| {
            lines.push((line.to_owned(), offset));
        });
        assert_eq!(index, Some(0), "exactly one cursor was pushed");
        assert_eq!(outcome.scanned_files, 1);
        assert_eq!(outcome.errors, Vec::<String>::new());
        assert_eq!(outcome.skipped, Vec::<String>::new());
        let plain: Vec<&str> = PLAIN_FIXTURE.lines().collect();
        let plain_len = PLAIN_FIXTURE.len() as u64;
        assert_eq!(lines.len(), plain.len(), "every decompressed line parses");
        for ((line, offset), expected) in lines.iter().zip(plain) {
            assert_eq!(line, expected);
            assert!(*offset < plain_len, "offsets count decompressed bytes");
        }
        // The cursor describes the compressed file on disk, not the content
        // it inflated to.
        assert_eq!(
            outcome.cursors[0].offset,
            u64::try_from(ZSTD_FIXTURE.len()).unwrap()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The decompressed cap is a safety bound: content that inflates past it
    /// is cut off and reported, while the lines before the cut still parse.
    #[test]
    fn a_zstd_file_inflating_past_the_cap_is_cut_off_and_reported() {
        let dir = temp_dir("cap");
        std::fs::create_dir_all(&dir).expect("dir");
        let compressed = dir.join("rollout.jsonl.zst");
        std::fs::write(&compressed, ZSTD_FIXTURE).expect("write zst");
        let plain_len = PLAIN_FIXTURE.len() as u64;
        assert!(plain_len > 1_000, "the fixture is large enough to cut");

        let mut lines = Vec::new();
        let mut outcome = outcome();
        scan_zstd_jsonl_file_capped(&compressed, &mut outcome, 1_000, |line, _offset| {
            lines.push(line.to_owned());
        });
        assert!(
            !lines.is_empty() && lines.len() < PLAIN_FIXTURE.lines().count(),
            "only the lines before the cut parse, got {}",
            lines.len()
        );
        assert!(
            outcome
                .skipped
                .iter()
                .any(|reason| reason.contains("decompressed content exceeds the size cap")),
            "got {:?}",
            outcome.skipped
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_that_is_not_a_zstd_stream_is_reported_not_parsed() {
        let dir = temp_dir("invalid");
        std::fs::create_dir_all(&dir).expect("dir");
        let not_zstd = dir.join("rollout.jsonl.zst");
        std::fs::write(&not_zstd, "{\"type\":\"session_meta\"}\n").expect("write");

        let mut outcome = outcome();
        let index = scan_zstd_jsonl_file(&not_zstd, &mut outcome, |_, _| {
            panic!("a non-zstd file must never be parsed")
        });
        assert_eq!(index, None);
        assert_eq!(outcome.scanned_files, 0);
        assert_eq!(outcome.cursors, Vec::new());
        assert_eq!(outcome.errors.len(), 1);
        assert!(outcome.errors[0].contains("not a zstd stream"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
