//! The log lines of a support bundle (fa2-support, item 13): the tail of the app's own log, as its host read it back,
//! cleaned once more on the way into the file.
//!
//! The log file is already written through the app's own redaction (`log_file::redact`: an allow-list that masks every
//! word it does not know), and the host runs the lines through it again before it hands them over. This is the engine's
//! own last pass, so the bundle's file is clean whatever the host hands in. It removes, from each line:
//!
//! - a credential: the value after `Bearer`, `Authorization`, `token:` and the like, the value of a `key=value` pair
//!   whose key names a credential, a JWT, a long hex string (a key), a long run of letters and digits (a token), and
//!   twelve plain words in a row (a recovery phrase);
//! - an email address, and a web address whole (its query, its login and its fragment with it);
//! - a path: the user's home becomes `~`, and whatever is below it, or anywhere else, becomes `<path>` (a folder name
//!   can hold spaces, so a path runs to the next word that ends in a colon, or to the end of the line).
//!
//! What is kept: words, numbers, markers the app's own redaction wrote (`<redacted>`, `<path>`, `<…>`) and opaque ids
//! (UUIDs). Control characters and the private-use characters the redaction uses as markers are blanked.
//!
//! Must not: keep a line longer than [`LOG_LINE_MAX_CHARS`], more than [`LOG_MAX_LINES`] lines, or more than
//! [`LOG_MAX_BYTES`] of text (the newest lines win).

use super::*;

/// The most lines a bundle carries of the app's own log.
pub const LOG_MAX_LINES: usize = 1000;
/// The most bytes of the log a bundle carries, counted as the file holds them (quotes, comma and indent included).
pub const LOG_MAX_BYTES: usize = 256 * 1024;
/// The longest a line may be, in characters. The app's own log writes at most 400 for a message and 240 per field.
pub const LOG_LINE_MAX_CHARS: usize = 600;

/// What one line costs in the file beyond its text: indent, quotes, the comma and the line end.
const JSON_OVERHEAD: usize = 6;

/// One line of the log, cleaned. `homes` are the folders this PC calls home (see [`home_prefixes`]).
pub fn redact_log_line(line: &str, homes: &[String]) -> String {
    let mut text: String = line
        .chars()
        .map(|c| if c.is_control() || is_marker_char(c) { ' ' } else { c })
        .take(LOG_LINE_MAX_CHARS)
        .collect();
    // The home folder first, whole: its name can hold a space, which would cut it in two words below.
    let mut homes: Vec<&String> = homes.iter().filter(|home| home.len() > 2).collect();
    homes.sort_by_key(|home| std::cmp::Reverse(home.len()));
    for home in homes {
        text = text.replace(home.as_str(), "~");
    }
    let parts: Vec<&str> = text.split_whitespace().collect();
    let mut out: Vec<String> = Vec::with_capacity(parts.len());
    let mut armed = false;
    let mut at = 0;
    while at < parts.len() {
        let part = parts[at];
        // Twelve plain words in a row: the shape of a recovery phrase.
        let run = parts[at..].iter().take_while(|word| is_plain_word(word)).count();
        if run >= PHRASE_WORDS {
            out.push("<phrase>".into());
            at += run;
            armed = false;
            continue;
        }
        // The home folder itself is a tilde, and is all of it: nothing runs on from it.
        if is_home_alone(part) {
            out.push(part.to_string());
            at += 1;
            continue;
        }
        // A path that starts at a root: its name can hold spaces, so it runs on (see `path_end`).
        if starts_a_path(part) {
            let end = path_end(&parts, at);
            out.push(path_marker(part, parts[end]));
            at = end + 1;
            armed = false;
            continue;
        }
        at += 1;
        if armed {
            if is_label_word(part) || is_punctuation(part) {
                out.push(part.to_string());
            } else {
                out.push("<redacted>".into());
                armed = false;
            }
            continue;
        }
        if let Some((key, value)) = glued_credential(part) {
            // `authorization=Bearer abc`: the value is a label, and the credential is the next word.
            if is_label_word(value) {
                out.push(part.to_string());
                armed = true;
            } else {
                out.push(format!("{key}=<redacted>"));
            }
            continue;
        }
        if is_label_word(part) || is_credential_colon(part) {
            out.push(part.to_string());
            armed = true;
            continue;
        }
        out.push(scrub_part(part));
    }
    out.join(" ")
}

/// The newest lines of `lines` that fit [`LOG_MAX_LINES`] and [`LOG_MAX_BYTES`], each cleaned, oldest first. A line
/// that is blank once cleaned is left out.
pub fn redact_log_tail(lines: &[String], homes: &[String]) -> Vec<String> {
    let mut kept: Vec<String> = Vec::new();
    let mut bytes = 0usize;
    for line in lines.iter().rev() {
        let cleaned = redact_log_line(line, homes);
        if cleaned.is_empty() {
            continue;
        }
        let cost = cleaned.len() + cleaned.matches(['"', '\\']).count() + JSON_OVERHEAD;
        if kept.len() >= LOG_MAX_LINES || bytes + cost > LOG_MAX_BYTES {
            break;
        }
        bytes += cost;
        kept.push(cleaned);
    }
    kept.reverse();
    kept
}

/// The folders this PC calls home, longest first, as the lines could spell them: from the environment and from the
/// OS's own answer. A sandboxed app's home is its container, and the person's real home is not in the environment: a
/// path under it is caught as a path (`<path>`), not as a home.
pub fn home_prefixes() -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut add = |path: Option<String>| {
        if let Some(path) = path {
            let path = path.trim_end_matches(['/', '\\']).to_string();
            if path.len() > 2 && !found.contains(&path) {
                found.push(path);
            }
        }
    };
    add(dirs::home_dir().map(|home| home.to_string_lossy().into_owned()));
    add(std::env::var("HOME").ok());
    add(std::env::var("USERPROFILE").ok());
    found.sort_by_key(|home| std::cmp::Reverse(home.len()));
    found
}

/// The private-use characters the app's own redaction uses as markers while it works: never in a bundle.
fn is_marker_char(c: char) -> bool {
    ('\u{E000}'..='\u{F8FF}').contains(&c)
}

/// A recovery phrase is twelve words or more; each of its words is three to eight lowercase letters.
const PHRASE_WORDS: usize = 12;

/// Three to eight lowercase letters, with the punctuation around the word (a comma, a full stop, a bracket) left out of
/// the count: `abandon,` is a word of a phrase as `abandon` is.
fn is_plain_word(token: &str) -> bool {
    let core = token.trim_matches(|c: char| ",;.:!?()[]{}\"'`<>".contains(c));
    (3..=8).contains(&core.len()) && core.bytes().all(|b| b.is_ascii_lowercase())
}

/// Words that introduce a credential, with no colon needed.
fn is_label_word(part: &str) -> bool {
    let core = part.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    ["bearer", "authorization", "basic"]
        .iter()
        .any(|label| core.eq_ignore_ascii_case(label))
        && !part.contains('=')
}

/// `password:`, `token:` and the like: a label with its colon, then a value in the next word.
fn is_credential_colon(part: &str) -> bool {
    part.strip_suffix(':').is_some_and(is_credential_key)
}

fn is_punctuation(part: &str) -> bool {
    !part.chars().any(char::is_alphanumeric)
}

/// Words of a field name (split on `_`, `-` and `.`) that name a credential.
const CREDENTIAL_WORDS: &[&str] = &[
    "key",
    "keys",
    "token",
    "secret",
    "session",
    "cookie",
    "nonce",
    "salt",
    "pass",
    "password",
    "passphrase",
    "phrase",
    "mnemonic",
    "signature",
    "auth",
    "authorization",
    "bearer",
    "credential",
    "credentials",
    "jwt",
    "apikey",
    "seed",
    "otp",
    "pin",
    "code",
];

fn is_credential_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if ["passw", "token", "secret", "apikey", "cookie"]
        .iter()
        .any(|part| lower.contains(part))
    {
        return true;
    }
    lower
        .split(['_', '-', '.'])
        .filter(|word| !word.is_empty())
        .any(|word| CREDENTIAL_WORDS.contains(&word))
}

/// `key=value` or `key:value` glued in one word, with a key that names a credential: the key and the value's start.
fn glued_credential(part: &str) -> Option<(&str, &str)> {
    let at = part.find(['=', ':'])?;
    let (key, rest) = part.split_at(at);
    let value = &rest[1..];
    let plain_key = !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    // `::` is a path in Rust, not a pair; a pair has something after its delimiter.
    (plain_key && !value.is_empty() && !value.starts_with(':') && is_credential_key(key)).then_some((key, value))
}

/// Whether a word is the start of a path: a root, a drive, a share or the tilde the home became, with something below.
fn starts_a_path(part: &str) -> bool {
    let core = part.trim_start_matches(['(', '[', '{', '"', '\'', '`', '<']);
    let bytes = core.as_bytes();
    core.starts_with('/')
        || core.starts_with('\\')
        || core.starts_with("~/")
        || core.starts_with("~\\")
        || (bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'/' | b'\\'))
}

/// The tilde the home folder became, with nothing below it (and maybe a bracket or a comma around it).
fn is_home_alone(part: &str) -> bool {
    part.trim_matches([
        '(', '[', '{', '"', '\'', '`', '<', ')', ']', '}', '>', ',', ';', ':', '.',
    ]) == "~"
}

/// The last word of a path that starts at `parts[at]`. A name in it can hold spaces, so the path runs past the last
/// later word with a `/` or `\` in it, to the first word after that which ends in `:`; with none, to the end.
fn path_end(parts: &[&str], at: usize) -> usize {
    let last = (at..parts.len())
        .rev()
        .find(|&j| parts[j].contains(['/', '\\']))
        .unwrap_or(at);
    (last..parts.len())
        .find(|&j| {
            parts[j]
                .trim_end_matches([')', ']', '}', '"', '\'', '`', '>'])
                .ends_with(':')
        })
        .unwrap_or(parts.len() - 1)
}

/// What a path becomes: a path under the home keeps its tilde, every other is a marker. A colon that ended the path
/// (`last` is its last word) stays, so the words after it read as they did.
fn path_marker(first: &str, last: &str) -> String {
    let core = first.trim_start_matches(['(', '[', '{', '"', '\'', '`', '<']);
    let lead = &first[..first.len() - core.len()];
    let colon = if last
        .trim_end_matches([')', ']', '}', '"', '\'', '`', '>'])
        .ends_with(':')
    {
        ":"
    } else {
        ""
    };
    let body = if core.starts_with('~') { "~/<path>" } else { "<path>" };
    format!("{lead}{body}{colon}")
}

/// One word that is none of the above: judged for what it looks like.
fn scrub_part(part: &str) -> String {
    let (lead, core, trail) = edges(part);
    if core.is_empty() {
        return part.to_string();
    }
    // An email address is one word, even with an `=` in it (`anna=smit@example.eu`): never split at the `=`.
    if core.find('@').is_some_and(|at| core[at..].contains('.')) {
        return format!("{lead}<email>{trail}");
    }
    // A pair: the value is judged on its own, the key stays.
    if let Some((key, value)) = core.split_once('=')
        && !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        && !value.is_empty()
    {
        return format!("{lead}{key}={}{trail}", scrub_value(value));
    }
    format!("{lead}{}{trail}", scrub_value(core))
}

/// The word's leading punctuation, its core and its trailing punctuation.
fn edges(part: &str) -> (&str, &str, &str) {
    const EDGE: &[char] = &['(', ')', '"', '\'', '`', '[', ']', ',', ';', '<', '>', '{', '}', '!'];
    let start = part.len() - part.trim_start_matches(EDGE).len();
    let end = part.trim_end_matches(EDGE).len();
    if start >= end {
        return (part, "", "");
    }
    (&part[..start], &part[start..end], &part[end..])
}

fn scrub_value(core: &str) -> String {
    if is_uuid(core) {
        return core.to_string();
    }
    if core.contains("://") || core.to_ascii_lowercase().starts_with("mailto:") {
        return "<url>".into();
    }
    if core.find('@').is_some_and(|at| core[at..].contains('.')) {
        return "<email>".into();
    }
    // A query, with or without a scheme: what follows the question mark is gone.
    if let Some(at) = core.find('?')
        && core[at..].contains(['=', '&'])
    {
        return format!("{}?<query>", scrub_value(&core[..at]));
    }
    if core.contains('&') && core.contains('=') {
        return "<query>".into();
    }
    if core.contains(['/', '\\']) || core.starts_with('~') {
        return if core.starts_with('~') {
            "~/<path>".into()
        } else {
            "<path>".into()
        };
    }
    if is_jwt(core) || is_long_hex(core) || is_token(core) {
        return "<secret>".into();
    }
    core.to_string()
}

/// Three or more dot-separated base64url parts: the shape of a JWT.
fn is_jwt(core: &str) -> bool {
    core.len() >= 20
        && core.matches('.').count() >= 2
        && core.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-=".contains(&b))
        && core.split('.').all(|part| !part.is_empty())
}

/// Sixteen hex digits or more: an id, a hash or a key, and not an ordinary word.
fn is_long_hex(core: &str) -> bool {
    !core.starts_with("0x") && core.len() >= 16 && core.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A long run of letters, digits and `+_-=` with both letters and digits in it; or a very long run of letters.
fn is_token(core: &str) -> bool {
    let alphabet = core.bytes().all(|b| b.is_ascii_alphanumeric() || b"+_-=".contains(&b));
    let mixed = core.bytes().any(|b| b.is_ascii_digit()) && core.bytes().any(|b| b.is_ascii_alphabetic());
    alphabet
        && ((core.len() >= 20 && mixed)
            || (core.len() >= 32 && !core.contains(['_', '-']) && core.bytes().any(|b| b.is_ascii_uppercase())))
}
