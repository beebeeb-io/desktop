//! Zero-knowledge lint over the sources: since win-14 `engine_host::log` writes to the log file, which
//! diagnostics reports carry. A `log(..)` line may carry words, kinds and counts, never a name, a path, an
//! email or key material. So every value formatted into a `log(..)` call under `engine_host` must be of a
//! shape that is fixed words or a count by construction (`.kind()`, `.words()`, `.len()`, a count), or be
//! listed in `REVIEWED` with the reason it is safe. A new `log(format!("{error}"))` fails here until it is
//! turned into words (the error's `words()`/`kind()`) or reviewed.

use std::path::{Path, PathBuf};

/// Calls ending in one of these hand back fixed words or a count.
const SAFE_SUFFIXES: &[&str] = &[
    ".kind()",
    ".words()",
    ".word()",
    ".len()",
    ".as_millis()",
    ".is_some()",
    ".is_none()",
];

/// Helper calls that map to fixed words or a count.
const SAFE_CALLS: &[&str] = &[
    "kind(",
    "words_of(",
    "refused_line(",
    "read_line(",
    "Shown::word(",
    // The updater's lines (win-05): fixed words, a build's version, a channel name, a status number.
    "setup_words(",
    "no_updater_words(",
];

/// Names that hold a count, a flag or a fixed word wherever they are formatted.
const SAFE_NAMES: &[&str] = &[
    "kind", "failed", "n", "bytes", "ms", "source", "word", "done", "total", "what",
];

/// (file, value) pairs reviewed by hand: the type is a fixed-word enum, a count, or a literal.
const REVIEWED: &[(&str, &str)] = &[
    // The engine's `AppLockRefused`, `PasskeyProblem`: enums whose payloads are counts and flags.
    ("setup_app_lock.rs", "refused:?"),
    // `ShareRefused`: an enum without payloads.
    ("shared.rs", "kind:?"),
    ("setup_passkey.rs", "problem:?"),
    // `OriginalFailed::Download(&'static str)`: a fixed word.
    ("photos.rs", "why"),
    // Counts and flags of the photo chip, the sample dates, the settings read.
    ("photos.rs", "counts.0"),
    ("photos.rs", "counts.1"),
    ("photos.rs", "view.asked"),
    ("photos.rs", "view.loading.is_some()"),
    ("photos.rs", "view.failed"),
    ("photos.rs", "on_its_way"),
    ("photos.rs", "shown == Some(Shown::Stored)"),
    ("photos.rs", "original_held"),
    ("photos.rs", "view.setting.as_ref().map_or(0, |s| s.px)"),
    (
        "photos.rs",
        "view.setting.as_ref().map_or(\"unknown\".to_string(), |s| s.enabled.to_string())",
    ),
    ("photos.rs", "self.thumbs.held(&photo.id, ThumbCut::Whole).is_some()"),
    (
        "photos.rs",
        "self.thumbs.held(&photo.id, ThumbCut::WholeMedium).is_some()",
    ),
    ("photos.rs", "BytesFrom::Held.word()"),
    ("photos.rs", "if self.failed { \"refused\" } else { \"answered\" }"),
    ("photos.rs", "if *always { \"no\" } else { \"maybe\" }"),
    // Counts.
    ("drive_settings.rs", "saved.bytes"),
    ("drive_settings.rs", "saved.log_lines"),
    ("preview_prefetch.rs", "done.thumbnails"),
    ("preview_prefetch.rs", "done.previews"),
    ("preview_prefetch.rs", "done.kept"),
    ("preview_prefetch.rs", "out.thumbnails"),
    ("preview_prefetch.rs", "out.previews"),
    ("preview_prefetch.rs", "out.kept"),
    // `done.end`: the fill's end, a fixed-word enum.
    ("preview_prefetch.rs", "done.end"),
    // `refused_line(..)` is built from `&'static str` kinds and counts.
    ("preview_prefetch.rs", "refused_line(&done.refused)"),
    ("preview_prefetch.rs", "refused_line(&out.refused)"),
    // A fixed message held in a variable of the launcher (`log(failed)`).
    ("launcher.rs", "failed"),
    // Byte counts of a stalled download.
    ("viewer_office/mac_preview.rs", "done"),
    ("viewer_office/mac_preview.rs", "total"),
    // The updater worker's lines, from `start_words`/`end_words` (win-05): fixed words, a version, a status number.
    ("settings/updates_worker.rs", "&words"),
];

fn sources(dir: &Path, into: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if path.is_dir() {
            if !name.contains("tests") {
                sources(&path, into);
            }
        } else if name.ends_with(".rs") && !name.ends_with("_tests.rs") && name != "tests.rs" {
            into.push(path);
        }
    }
}

/// The text between the parentheses that open at `open` (the index of `(`), strings skipped.
fn balanced(text: &str, open: usize) -> Option<&str> {
    let bytes = text.as_bytes();
    let (mut depth, mut i, mut in_string) = (0usize, open, false);
    while i < bytes.len() {
        let c = bytes[i];
        if in_string {
            if c == b'\\' {
                i += 1;
            } else if c == b'"' {
                in_string = false;
            }
        } else if c == b'"' {
            in_string = true;
        } else if c == b'(' {
            depth += 1;
        } else if c == b')' {
            depth -= 1;
            if depth == 0 {
                return Some(&text[open + 1..i]);
            }
        }
        i += 1;
    }
    None
}

/// Splits at top-level commas (not inside (), [], {} or a string).
fn split_args(body: &str) -> Vec<String> {
    let (mut parts, mut current, mut depth, mut in_string, mut escaped) =
        (Vec::new(), String::new(), 0i32, false, false);
    for c in body.chars() {
        if in_string {
            current.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_string = true;
                current.push(c);
            }
            '(' | '[' | '{' => {
                depth += 1;
                current.push(c);
            }
            ')' | ']' | '}' => {
                depth -= 1;
                current.push(c);
            }
            ',' if depth == 0 => parts.push(std::mem::take(&mut current)),
            _ => current.push(c),
        }
    }
    parts.push(current);
    parts
        .into_iter()
        .map(|p| p.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|p| !p.is_empty())
        .collect()
}

/// Every value one `log(..)` body formats: the inline `{name}` / `{name:?}` of the format string and the
/// arguments after it.
fn values(body: &str) -> Vec<String> {
    let body = body.trim();
    let Some(inner) = body.strip_prefix("format!(").and_then(|rest| rest.strip_suffix(')')) else {
        // `log("a literal")` formats nothing; `log(value)` formats the value.
        return if body.starts_with('"') {
            Vec::new()
        } else {
            vec![body.split_whitespace().collect::<Vec<_>>().join(" ")]
        };
    };
    let args = split_args(inner);
    let mut found = Vec::new();
    let template = &args[0];
    let mut rest = template.as_str();
    while let Some(open) = rest.find('{') {
        rest = &rest[open + 1..];
        if rest.starts_with('{') {
            rest = &rest[1..];
            continue;
        }
        let Some(close) = rest.find('}') else { break };
        let inside = &rest[..close];
        rest = &rest[close + 1..];
        // Only the placeholders of the template string, never a `{` of an expression after it.
        if !template.contains('"') || inside.is_empty() || inside.starts_with(':') {
            continue;
        }
        found.push(inside.to_string());
    }
    found.extend(args[1..].iter().cloned());
    found
}

fn is_safe(file: &str, value: &str) -> bool {
    let value = value.trim();
    if REVIEWED.iter().any(|(f, v)| *f == file && *v == value) {
        return true;
    }
    if value.contains(":?") || value.contains("{:?}") {
        return false;
    }
    SAFE_SUFFIXES.iter().any(|s| value.ends_with(s))
        || SAFE_CALLS.iter().any(|c| value.starts_with(c))
        || SAFE_NAMES.contains(&value)
        || value.parse::<i64>().is_ok()
}

/// Every unreviewed value of every `log(..)` call in `text`, as `line: value`.
fn unsafe_values(file: &str, text: &str) -> Vec<String> {
    let mut bad = Vec::new();
    let bytes = text.as_bytes();
    let mut from = 0;
    while let Some(at) = text[from..].find("log(") {
        let start = from + at;
        from = start + 4;
        let before = if start == 0 { b' ' } else { bytes[start - 1] };
        if before.is_ascii_alphanumeric() || before == b'_' || before == b'.' {
            continue;
        }
        // A declaration (`fn log(`) is not a call.
        if text[..start].trim_end().ends_with("fn") {
            continue;
        }
        let Some(body) = balanced(text, start + 3) else {
            continue;
        };
        let line = text[..start].matches('\n').count() + 1;
        for value in values(body) {
            // A value written as `x:?` inside the template stays `x:?`; one in the arguments has no `:?`.
            if !is_safe(file, &value) {
                bad.push(format!("{file}:{line}: {value}"));
            }
        }
    }
    bad
}

#[test]
fn engine_host_log_lines_carry_words_and_counts_only() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/engine_host");
    let mut files = Vec::new();
    sources(&root, &mut files);
    assert!(files.len() > 50, "the lint found no sources: {}", files.len());
    let mut bad = Vec::new();
    let mut calls = 0;
    for path in &files {
        let text = std::fs::read_to_string(path).unwrap();
        let file = path.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
        calls += text.matches("log(").count();
        bad.extend(unsafe_values(&file, &text));
    }
    assert!(calls > 300, "the lint saw too few log calls: {calls}");
    assert!(
        bad.is_empty(),
        "a log line formats a value that may carry a name, a path or an email (use the error's words()/kind(), or review it in REVIEWED):\n{}",
        bad.join("\n")
    );
}

#[test]
fn the_lint_flags_what_it_must_and_passes_what_it_may() {
    let leaky = r#"fn f() { log(format!("could not show ({error:?})")); log(format!("read ({error})")); log(format!("x ({})", e.message)); }"#;
    assert_eq!(unsafe_values("x.rs", leaky).len(), 3);
    let fine = r#"fn f() { log(format!("read ({})", error.words())); log("a fixed line"); log(format!("n {n}")); }"#;
    assert!(unsafe_values("x.rs", fine).is_empty());
}
