//! The log, read back for a support bundle (fa2-support, item 13): the newest lines of the two files, each through the
//! app's own allow-list once more, so a bundle never holds a word the log's rules would not write today (a line an
//! older build wrote under older rules, or a file that was edited).
//!
//! The lines then go to the engine, which cleans them a last time (`diagnostic_redaction::redact_log_tail`:
//! credentials, email addresses, web addresses, paths, the home folder as `~`) and cuts them to the bundle's caps.
//!
//! What a line must look like: `<2026-11-15T07:41:09Z> <ERROR|WARN|INFO> <target> <message and fields>`; a line that
//! does not is left out. In the message and the fields every word must be one the allow-list writes as it is (a word
//! of the log calls, a number, a version, a marker the log writes, a standard HTTP reason); a word-run that is not
//! becomes one `<…>`. Nothing is read from the network or written anywhere.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use super::redact::{self, vocabulary};
use super::{FILE_NAME, OLD_FILE_NAME};

/// The most lines handed to the bundle; the engine cuts to its own caps.
pub const REPORT_LINES: usize = 1000;
/// The most bytes read of the two files together.
pub const REPORT_READ_BYTES: u64 = 256 * 1024;

/// The words of the markers the log writes in place of what it removed (`<redacted>`, `custom:<name>`,
/// `<body omitted>`), and the mask itself (`<…>`).
const MARKER_WORDS: &[&str] = &[
    "redacted", "name", "host", "phrase", "custom", "body", "omitted", "url", "email", "path", "secret", "code", "id",
    "…",
];

/// The newest lines of this app's own log, oldest first. Empty when no file log is installed in this process.
pub fn tail_for_report() -> Vec<String> {
    super::dir()
        .map(|dir| tail_in(dir, REPORT_LINES, REPORT_READ_BYTES))
        .unwrap_or_default()
}

/// The newest `max_lines` lines of the log in `dir`, reading at most `max_bytes` of its two files together (the
/// current file first, then the older half for what is left), each line through [`clean_line`]. A read that starts in
/// the middle of a line leaves that line out; so does a line that is not finished.
pub(crate) fn tail_in(dir: &Path, max_lines: usize, max_bytes: u64) -> Vec<String> {
    let mut budget = max_bytes;
    let mut newest: Vec<String> = Vec::new();
    let mut older: Vec<String> = Vec::new();
    if let Some((lines, read)) = read_lines(&dir.join(FILE_NAME), budget) {
        budget = budget.saturating_sub(read);
        newest = lines;
    }
    if newest.len() < max_lines
        && budget > 0
        && let Some((lines, _)) = read_lines(&dir.join(OLD_FILE_NAME), budget)
    {
        older = lines;
    }
    let all: Vec<String> = older
        .into_iter()
        .chain(newest)
        .filter_map(|line| clean_line(&line))
        .collect();
    let from = all.len().saturating_sub(max_lines);
    all[from..].to_vec()
}

/// The whole lines in the last `max_bytes` of `path`, and how many bytes were read.
fn read_lines(path: &Path, max_bytes: u64) -> Option<(Vec<String>, u64)> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(max_bytes);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::with_capacity((len - start) as usize);
    file.take(max_bytes).read_to_end(&mut bytes).ok()?;
    let read = bytes.len() as u64;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text.split('\n').collect();
    // The last piece is what follows the last line end: empty, or a line that is not finished.
    lines.pop();
    // Started in the middle of a line: that one is not whole.
    if start > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    Some((lines.into_iter().map(str::to_string).collect(), read))
}

/// One line of the log through the allow-list once more. `None`: it does not have the shape of a log line.
pub(crate) fn clean_line(line: &str) -> Option<String> {
    let mut parts = line.splitn(4, ' ');
    let (stamp, level, target) = (parts.next()?, parts.next()?, parts.next()?);
    let rest = parts.next().unwrap_or("");
    if !is_stamp(stamp) || !matches!(level, "ERROR" | "WARN" | "INFO") || !is_target(target) {
        return None;
    }
    let mut out = format!("{stamp} {level} {target}");
    let mut masked = false;
    for token in rest.split_whitespace() {
        if token_is_known(token) {
            out.push(' ');
            out.push_str(token);
            masked = false;
        } else if !masked {
            out.push(' ');
            out.push_str(vocabulary::MASKED);
            masked = true;
        }
    }
    Some(out)
}

/// `2026-11-15T07:41:09Z`.
fn is_stamp(stamp: &str) -> bool {
    let b = stamp.as_bytes();
    b.len() == 20
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':',
            19 => *c == b'Z',
            _ => c.is_ascii_digit(),
        })
}

/// The module path a line names: `beebeeb_engine::runner`.
fn is_target(target: &str) -> bool {
    !target.is_empty()
        && target.len() <= 120
        && target
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ':'))
}

/// Whether every word of a token is one the allow-list writes as it is. A number of a field that is a plain metric
/// keeps its digits (`bytes=5242880`), by the writer's own rule.
fn token_is_known(token: &str) -> bool {
    if let Some((key, value)) = token.split_once('=')
        && value.len() > 5
        && value.bytes().all(|b| b.is_ascii_digit())
    {
        return vocabulary::words(key).all(word_is_known)
            && !redact::denied_numeric_name(key)
            && redact::number(key, value.to_string()) == value;
    }
    vocabulary::words(token).all(word_is_known)
}

fn word_is_known(word: &str) -> bool {
    vocabulary::writes_as_is(word)
        || MARKER_WORDS.contains(&word.to_lowercase().as_str())
        || vocabulary::is_reason_word(word)
}
