//! The log read back for a support bundle (fa2-support, item 13): the newest lines of the two files, each through the
//! app's allow-list once more, and then through the engine's own last pass. Every secret below is invented.

use std::fs;
use std::path::Path;

use beebeeb_engine::diagnostic_redaction::{home_prefixes, redact_log_tail};

use super::report::{clean_line, tail_in};
use super::{AppLog, FILE_NAME, MAX_FILE_BYTES, OLD_FILE_NAME};

const STAMP: &str = "2026-12-14T13:08:32Z WARN beebeeb_engine::runner";

fn write(dir: &Path, name: &str, lines: &[String]) {
    let mut text = lines.join("\n");
    text.push('\n');
    fs::write(dir.join(name), text).unwrap();
}

/// What the real writer writes comes back word for word: this is the file the bundle reads.
#[test]
fn the_lines_the_log_writes_come_back_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let log = AppLog::open(dir.path(), MAX_FILE_BYTES).expect("the log opens");
    tracing::subscriber::with_default(log, || {
        tracing::warn!(target: "beebeeb_engine::runner", error = "search-index request cap reached", "desktop search index shard sync failed; retrying after a pause");
        tracing::info!(target: "beebeeb_engine::app::viewer_edit_api", queued_after_ms = 104_u64, "viewer save queued");
        tracing::warn!(target: "beebeeb_engine::api_client::client", path = "/v1/files/abc", attempt = 1_u64, "bulk GET: the body was cut; reading it again");
        tracing::info!(target: "beebeeb_engine::engine_bridge::syncflow", failures = 24_u64, reason = "network", "sync_tick: re-snapshot failed again");
        tracing::info!(target: "beebeeb_drive::office_log", presses = 64_u64, p50_ms = 10_u64, p95_ms = 45_u64, "office typing: key to pixels");
    });
    let written = fs::read_to_string(dir.path().join(FILE_NAME)).unwrap();
    assert_eq!(written.lines().count(), 5, "{written}");
    let read = tail_in(dir.path(), 1000, 256 * 1024);
    assert_eq!(
        read,
        written.lines().collect::<Vec<_>>(),
        "nothing the writer wrote was changed"
    );
    assert!(
        written.contains("path=<redacted>"),
        "the writer's own marker is in the file: {written}"
    );
}

/// A line from an older build, or one that was edited: a word the allow-list does not know is masked on the way out.
#[test]
fn a_word_the_allow_list_does_not_know_is_masked_in_a_line_read_back() {
    let line = format!("{STAMP} could not open Tax2025Report for annasmit with count=3");
    let cleaned = clean_line(&line).expect("a log line");
    assert!(
        !cleaned.contains("Tax2025Report") && !cleaned.contains("annasmit"),
        "{cleaned}"
    );
    assert!(cleaned.starts_with(&format!("{STAMP} could not open <…>")), "{cleaned}");
    assert!(cleaned.ends_with("count=3"), "{cleaned}");
    // Two unknown words in a row are one mask.
    let cleaned = clean_line(&format!("{STAMP} opened Medicalrecords Annasmit now")).unwrap();
    assert!(cleaned.ends_with("opened <…> now"), "{cleaned}");
}

#[test]
fn the_writers_markers_and_a_long_metric_stay() {
    for line in [
        format!(
            "{STAMP} failed path=<redacted> id=<id> host=<host> <name> <path>, <url> <email> <secret> <code> <phrase>"
        ),
        format!("{STAMP} macOS <…> no location custom:<name> <body omitted>"),
        format!("{STAMP} upload finished bytes=5242880 size=1234567"),
        format!("{STAMP} the answer was HTTP 502 Bad Gateway: <body omitted>"),
        format!("{STAMP} version 0.9.0 ready in 12 ms"),
    ] {
        assert_eq!(clean_line(&line).as_deref(), Some(line.as_str()));
    }
    // A long number of a field that is not a metric is a code, and is not kept.
    let cleaned = clean_line(&format!("{STAMP} cursor=1234567 next")).unwrap();
    assert!(!cleaned.contains("1234567"), "{cleaned}");
}

#[test]
fn a_line_that_is_not_a_log_line_is_dropped() {
    for line in [
        "",
        "just some words",
        "2026-12-14 13:08:32 WARN x y",
        "2026-12-14T13:08:32Z DEBUG beebeeb_engine::runner x",
        "2026-12-14T13:08:32Z WARN /Users/alice/x y",
        "2026-12-14T13:08:32Z WARN beebeeb_engine::runner",
    ] {
        // The last has the shape and nothing after it: it is a line with no message, and stays.
        let kept = clean_line(line);
        if line.ends_with("::runner") {
            assert_eq!(kept.as_deref(), Some(line));
        } else {
            assert_eq!(kept, None, "{line:?}");
        }
    }
}

#[test]
fn the_tail_is_the_newest_lines_of_the_two_files_and_never_a_cut_one() {
    let dir = tempfile::tempdir().unwrap();
    let old: Vec<String> = (0..10).map(|i| format!("{STAMP} older count={i}")).collect();
    let new: Vec<String> = (10..14).map(|i| format!("{STAMP} newer count={i}")).collect();
    write(dir.path(), OLD_FILE_NAME, &old);
    write(dir.path(), FILE_NAME, &new);
    let tail = tail_in(dir.path(), 1000, 256 * 1024);
    assert_eq!(tail.len(), 14, "the older half fills what the current file leaves");
    assert!(
        tail[0].ends_with("count=0") && tail[13].ends_with("count=13"),
        "{tail:?}"
    );
    let tail = tail_in(dir.path(), 6, 256 * 1024);
    assert_eq!(tail.len(), 6);
    assert!(
        tail[0].ends_with("count=8") && tail[5].ends_with("count=13"),
        "{tail:?}"
    );
    // A read that starts in the middle of a line leaves that line out.
    let one = format!("{STAMP} older count=0\n").len() as u64;
    let tail = tail_in(dir.path(), 1000, one * 2 + 5);
    assert!(
        tail.iter().all(|l| l.starts_with("2026-12-14T13:08:32Z WARN")),
        "{tail:?}"
    );
    assert!(tail.last().unwrap().ends_with("count=13"));
}

#[test]
fn a_folder_with_no_log_gives_no_lines() {
    let dir = tempfile::tempdir().unwrap();
    assert!(tail_in(dir.path(), 1000, 1024).is_empty());
    assert!(tail_in(&dir.path().join("nothing-here"), 1000, 1024).is_empty());
}

#[test]
fn a_current_file_that_fills_the_budget_leaves_the_older_half_unread() {
    let dir = tempfile::tempdir().unwrap();
    let new: Vec<String> = (0..50).map(|i| format!("{STAMP} newer count={i}")).collect();
    write(
        dir.path(),
        OLD_FILE_NAME,
        &["2026-12-14T13:08:32Z WARN beebeeb_engine::runner older".to_string()],
    );
    write(dir.path(), FILE_NAME, &new);
    let tail = tail_in(dir.path(), 50, 256 * 1024);
    assert_eq!(tail.len(), 50);
    assert!(tail.iter().all(|l| l.contains("newer")));
}

/// The scan the batch owner runs on the finished file: a log that holds, by whatever way, a token, an email address, a
/// path under the home folder and a web address with a query reaches the bundle with none of them.
#[test]
fn nothing_secret_survives_from_the_file_to_the_bundle() {
    let dir = tempfile::tempdir().unwrap();
    let token = "tk9AbCdEf1GhIjKlMnOpQrSt2UvWxYz";
    let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.c2lnbmF0dXJlLW5vdC1yZWFs";
    let home = std::env::var("HOME").unwrap_or_else(|_| "/Users/alice".into());
    let planted = vec![
        format!("{STAMP} sync tick failed Bearer {token}"),
        format!("{STAMP} the answer held {jwt} twice"),
        format!("{STAMP} could not send to anna.smit@example.eu now"),
        format!("{STAMP} GET https://api.beebeeb.io/v1/files?token=abcdef123456&user=anna failed"),
        format!("{STAMP} could not write {home}/Documents/Tax2025/aangifte.pdf: Permission denied"),
        format!("{STAMP} could not write /Users/alice/Documents/Tax2025/aangifte.pdf: Permission denied"),
        format!("{STAMP} the vault key is 3f2a9c41d7e8b5a60c1f9e2d4b7a8c3e5f6071829a3b4c5d6e7f8091a2b3c4d5"),
        format!("{STAMP} sync tick failed count=3"),
    ];
    write(dir.path(), FILE_NAME, &planted);
    let read = tail_in(dir.path(), 1000, 256 * 1024);
    let bundle = redact_log_tail(&read, &home_prefixes());
    let text = bundle.join("\n");
    for leaked in [
        token,
        jwt,
        "anna",
        "example.eu",
        "abcdef123456",
        "aangifte",
        "Tax2025",
        "alice",
        "3f2a9c41d7e8",
        "Documents",
    ] {
        assert!(!text.contains(leaked), "{leaked:?} reached the bundle:\n{text}");
    }
    assert!(
        !home.is_empty() && !text.contains(&home),
        "the home folder is not in it: {text}"
    );
    assert!(
        text.ends_with("sync tick failed count=3"),
        "an ordinary line stays: {text}"
    );
    assert!(bundle.len() >= 7, "the lines are still there: {bundle:?}");
}
