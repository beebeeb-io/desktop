//! The log lines of a support bundle (fa2-support, item 13): the app's own log, read back and cleaned once more on the
//! way into the file. Every secret below is invented.

use super::*;

const HOME: &str = "/Users/alice";

fn homes() -> Vec<String> {
    vec![HOME.to_string()]
}

fn clean(line: &str) -> String {
    redact_log_line(line, &homes())
}

const STAMP: &str = "2026-12-14T13:08:32Z WARN beebeeb_engine::runner";

/// Lines as the app's own log writes them (the owner's Mac, 2026-12-14): nothing in them is a secret, so nothing
/// changes.
#[test]
fn an_ordinary_line_of_the_apps_own_log_is_kept_word_for_word() {
    for line in [
        "2026-12-14T13:08:32Z WARN beebeeb_drive::engine_host files: the open failed: macOS <…> no location",
        "2026-12-14T13:15:02Z WARN beebeeb_engine::api_client::client bulk GET: the body was cut; reading it again error=error decoding response body path=<redacted> attempt=1",
        "2026-12-14T13:14:50Z INFO beebeeb_engine::engine_bridge::syncflow sync_tick: re-snapshot requested (gap recovery); bootstrapping cursor=<code> asked_by=unknown (asked before the reason was kept)",
        "2026-12-14T05:25:00Z INFO beebeeb_drive::office_log office typing: key to pixels presses=64 p50_ms=10 p95_ms=45",
        "2026-12-14T13:07:40Z WARN beebeeb_engine::desktop_search search-index request cap reached; no further shard requests until the window slides cap=400 window_secs=600",
        "2026-12-14T12:53:14Z INFO beebeeb_engine::app::viewer_edit_api viewer save queued queued_after_ms=104",
        "2026-12-03T00:01:05Z WARN beebeeb_engine::engine_bridge::syncflow sync_tick: re-snapshot failed again; pulling ops and running the queue without it failures=24 reason=network",
    ] {
        assert_eq!(clean(line), line);
    }
}

#[test]
fn a_token_a_key_and_a_bearer_value_do_not_survive() {
    let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.c2lnbmF0dXJlLW5vdC1yZWFs";
    let hex = "3f2a9c41d7e8b5a60c1f9e2d4b7a8c3e5f6071829a3b4c5d6e7f8091a2b3c4d5";
    let token = "tk9AbCdEf1GhIjKlMnOpQrSt2UvWxYz";
    let plain_base64 = "QWJjZGVmZ2hpamtsbW5vcHFyc3R1dnd4eXpBQkNERUZHSElKS0xNTg";
    for (line, secret) in [
        (format!("{STAMP} sync tick failed Bearer {token}"), token),
        (format!("{STAMP} sync tick failed session_token={token}"), token),
        (
            format!("{STAMP} sync tick failed Authorization: Bearer {jwt} again"),
            jwt,
        ),
        (format!("{STAMP} the answer held {jwt} twice"), jwt),
        (format!("{STAMP} sync tick failed token: {token} refused"), token),
        (format!("{STAMP} loaded the key {hex} for the vault"), hex),
        (format!("{STAMP} a value {token} came back"), token),
        (format!("{STAMP} a value {plain_base64} came back"), plain_base64),
        (format!("{STAMP} cookie={token}; other=1"), token),
    ] {
        let cleaned = clean(&line);
        assert!(!cleaned.contains(secret), "{secret} survived: {cleaned}");
        assert!(
            cleaned.starts_with("2026-12-14T13:08:32Z WARN beebeeb_engine::runner"),
            "{cleaned}"
        );
    }
}

/// The words of an ordinary line that only look a little like a credential label stay.
#[test]
fn a_plain_word_such_as_session_or_key_does_not_hide_the_word_after_it() {
    let line = format!("{STAMP} session ended; key to pixels took 12 ms token count=3");
    let cleaned = clean(&line);
    assert!(cleaned.contains("session ended"), "{cleaned}");
    assert!(cleaned.contains("key to pixels"), "{cleaned}");
}

#[test]
fn an_email_address_does_not_survive() {
    for email in ["anna.smit@example.eu", "anna=smit@example.eu", "mailto:anna@example.eu"] {
        let cleaned = clean(&format!("{STAMP} could not send to {email} now"));
        assert!(!cleaned.contains("anna"), "{cleaned}");
        assert!(!cleaned.contains("example.eu"), "{cleaned}");
        assert!(cleaned.ends_with("now"), "{cleaned}");
    }
    let cleaned = clean(&format!("{STAMP} mail to (anna@example.eu), then more"));
    assert!(!cleaned.contains("anna"), "{cleaned}");
}

#[test]
fn a_web_address_with_a_query_or_a_login_does_not_survive() {
    for url in [
        "https://api.beebeeb.io/v1/files?token=abcdef123456&user=anna",
        "https://s3.example.eu/bucket/key?X-Amz-Signature=aa11bb22cc33&X-Amz-Credential=zz",
        "https://anna:hunter2@host.example/x",
        "http://127.0.0.1:3001/v1/me?session=zzz",
        "https://beebeeb.io/path#fragment-with-anna",
    ] {
        let cleaned = clean(&format!("{STAMP} GET {url} failed"));
        for gone in ["abcdef123456", "anna", "hunter2", "X-Amz", "zzz", "?", "fragment"] {
            assert!(!cleaned.contains(gone), "{gone} survived in {cleaned}");
        }
        assert!(cleaned.ends_with("failed"), "{cleaned}");
    }
    // No scheme, but a query: the part after the question mark goes.
    let cleaned = clean(&format!("{STAMP} asked files?token=abcdef123456&user=anna then"));
    assert!(
        !cleaned.contains("abcdef123456") && !cleaned.contains("anna"),
        "{cleaned}"
    );
}

#[test]
fn the_home_folder_becomes_a_tilde_and_no_name_below_it_stays() {
    let cleaned = clean(&format!(
        "{STAMP} could not write /Users/alice/Library/Containers/io.beebeeb.app/Data/Documents/Tax/2025/aangifte.pdf: Permission denied"
    ));
    for gone in ["alice", "Users", "aangifte", "Tax", "Containers"] {
        assert!(!cleaned.contains(gone), "{gone} survived in {cleaned}");
    }
    assert!(cleaned.contains("~"), "the home is a tilde: {cleaned}");
    assert!(
        cleaned.ends_with("Permission denied"),
        "what the OS said stays: {cleaned}"
    );
    // The home itself.
    let cleaned = clean(&format!("{STAMP} home is /Users/alice and nothing else"));
    assert!(!cleaned.contains("alice"), "{cleaned}");
    assert!(cleaned.contains("home is ~ and nothing else"), "{cleaned}");
}

/// A home this PC names with a space in it: the whole name is replaced before the line is cut into words.
#[test]
fn a_home_folder_with_a_space_in_its_name_goes_whole() {
    let homes = vec!["/Users/Anna Smit".to_string()];
    let cleaned = redact_log_line(&format!("{STAMP} root is /Users/Anna Smit/Documents done"), &homes);
    assert!(!cleaned.contains("Anna") && !cleaned.contains("Smit"), "{cleaned}");
    assert!(!cleaned.contains("Documents"), "{cleaned}");
}

/// A home that is not this PC's: a path is a path wherever it starts.
#[test]
fn a_path_outside_the_home_and_a_windows_path_become_a_marker() {
    for path in [
        "/Users/bob/Documents/x.pdf",
        "/home/carol/notes.txt",
        "C:\\Users\\dave\\Desktop\\x.docx",
        "\\\\server\\share\\x",
        "/var/folders/ab/cd/T/x",
    ] {
        let cleaned = clean(&format!("{STAMP} opened {path} ok"));
        for gone in [
            "bob",
            "carol",
            "dave",
            "server",
            "folders",
            "x.pdf",
            "Documents",
            "Desktop",
        ] {
            assert!(!cleaned.contains(gone), "{gone} survived in {cleaned}");
        }
    }
}

/// A folder name with a space after a slash: the words of it that follow the last slash go too (the path runs to the
/// next word that ends in a colon, or to the end).
#[test]
fn the_last_word_of_a_path_with_a_space_in_its_name_does_not_stay() {
    let cleaned = clean(&format!(
        "{STAMP} opened /Users/alice/Documents/Medical Records: Access is denied"
    ));
    assert!(
        !cleaned.contains("Medical") && !cleaned.contains("Records"),
        "{cleaned}"
    );
    assert!(cleaned.ends_with("Access is denied"), "{cleaned}");
    let cleaned = clean(&format!("{STAMP} opened /Users/alice/Documents/Medical Records"));
    assert!(
        !cleaned.contains("Medical") && !cleaned.contains("Records"),
        "{cleaned}"
    );
}

#[test]
fn twelve_plain_words_in_a_row_are_a_recovery_phrase_and_do_not_survive() {
    let phrase = "abandon ability able about above absent absorb abstract absurd abuse access accident";
    let cleaned = clean(&format!("{STAMP} line 7: {phrase}. then 8 more"));
    for word in phrase.split(' ') {
        assert!(!cleaned.contains(word), "{word} survived in {cleaned}");
    }
    assert!(cleaned.contains("line 7:") && cleaned.ends_with("8 more"), "{cleaned}");
    // With commas between them, or in a row with a word either side of them, they are the same twelve words.
    let commas = phrase.replace(' ', ", ");
    let cleaned = clean(&format!("{STAMP} line 7: {commas} 8"));
    for word in phrase.split(' ') {
        assert!(!cleaned.contains(word), "{word} survived in {cleaned}");
    }
    // Eleven are an ordinary sentence.
    let eleven = "abandon ability able about above absent absorb abstract absurd abuse access";
    assert!(clean(&format!("{STAMP} {eleven}")).ends_with(eleven));
}

#[test]
fn an_opaque_id_stays() {
    let id = "0b9d5a52-7f0e-4c9e-8a6f-1f2f3a4b5c6d";
    assert!(clean(&format!("{STAMP} op {id} failed")).contains(id));
}

#[test]
fn control_characters_and_private_use_characters_are_blanked_and_a_line_is_cut() {
    let cleaned = clean(&format!("{STAMP} bell\u{7}ring\u{E000}mark\r\nnext"));
    assert!(!cleaned.contains(['\u{7}', '\u{E000}', '\r', '\n']), "{cleaned:?}");
    let long = format!("{STAMP} {}", "x1 ".repeat(1000));
    assert!(
        clean(&long).chars().count() <= LOG_LINE_MAX_CHARS,
        "{}",
        clean(&long).chars().count()
    );
}

#[test]
fn cleaning_twice_changes_nothing() {
    let token = "tk9AbCdEf1GhIjKlMnOpQrSt2UvWxYz";
    for line in [
        format!("{STAMP} sync tick failed Bearer {token}"),
        format!("{STAMP} mail to anna@example.eu at https://x.example/a?b=c in /Users/alice/Documents/x.pdf"),
        format!("{STAMP} saw abandon ability able about above absent absorb abstract absurd abuse access accident"),
    ] {
        let once = clean(&line);
        assert_eq!(clean(&once), once, "from {line}");
    }
}

#[test]
fn the_tail_keeps_the_newest_lines_within_both_caps() {
    let lines: Vec<String> = (0..5000)
        .map(|i| format!("2026-12-14T13:08:32Z INFO beebeeb_engine::runner sync tick finished count={i}"))
        .collect();
    let tail = redact_log_tail(&lines, &homes());
    assert_eq!(tail.len(), LOG_MAX_LINES);
    assert!(tail[0].ends_with("count=4000"), "{}", tail[0]);
    assert!(tail.last().unwrap().ends_with("count=4999"));

    // Long lines: the bytes decide, not the count.
    let long: Vec<String> = (0..2000)
        .map(|i| {
            format!(
                "2026-12-14T13:08:32Z INFO beebeeb_engine::runner {} n={i}",
                "x1 ".repeat(150)
            )
        })
        .collect();
    let tail = redact_log_tail(&long, &homes());
    let bytes: usize = tail.iter().map(String::len).sum();
    assert!(bytes <= LOG_MAX_BYTES, "{bytes}");
    assert!(tail.len() < LOG_MAX_LINES, "{}", tail.len());
    assert!(tail.last().unwrap().ends_with("n=1999"));
    assert!(tail.len() > 100, "{}", tail.len());
}

#[test]
fn an_empty_or_blank_line_is_left_out_of_the_tail() {
    let lines = vec![
        String::new(),
        "   ".to_string(),
        format!("{STAMP} one"),
        "\u{7}".to_string(),
    ];
    assert_eq!(redact_log_tail(&lines, &homes()), vec![format!("{STAMP} one")]);
}

#[test]
fn this_pcs_home_is_among_the_prefixes_when_it_has_one() {
    let homes = home_prefixes();
    if let Some(home) = dirs::home_dir() {
        let home = home.to_string_lossy().trim_end_matches(['/', '\\']).to_string();
        if home.len() > 2 {
            assert!(homes.contains(&home), "{homes:?}");
        }
    }
    assert!(
        homes.iter().all(|h| h.len() > 2 && !h.ends_with(['/', '\\'])),
        "{homes:?}"
    );
}
