//! `Engine::export_support_bundle_into` end to end: a signed-in handle, a state database of the test's own with a
//! queued upload that failed, a sync folder, and the file the bundle writes read back. Ported from the old shell
//! crate's `diagnostics_export_tests.rs` (its mail-draft, partial-success and off-main-thread tests were Tauri-only).
//! Every name is invented.

use std::path::{Path, PathBuf};

use super::super::{Engine, EngineConfig};
use super::{AppFacts, FinderFacts, HOLDS, HostFacts, SystemFacts};
use crate::account::SessionTransition;
use crate::account_binding::Identity;
use crate::host::ChannelHost;
use crate::identity::TEST;
use crate::session::Session;
use crate::signin::memory_store::MemoryCredentials;
use crate::state_db::{FileEntry, FileStatus, ItemKind, OperationKind, PendingOperation, StateDb};

type TestEngine = Engine<MemoryCredentials>;

const OWNER: &str = "bundle-owner@example.eu";

fn signed_in_engine(slot: &str) -> TestEngine {
    let state_dir = crate::state_paths::init_for_test();
    let (host, _messages) = ChannelHost::new(|| {});
    let config = EngineConfig {
        account_id: slot.into(),
        state_dir,
        api_base: "http://127.0.0.1:9".into(),
    };
    let engine = Engine::open(&TEST, config, host, MemoryCredentials::default()).expect("the handle opens");
    {
        let _writes = engine.writes.write().unwrap();
        engine
            .acct
            .advance_session_generation_holding_session_write_lock(SessionTransition::Write);
        *engine.acct.session.lock().unwrap() = Some(Session {
            token: "an-invented-token".into(),
            master_key: [7; 32],
            email: Some(OWNER.into()),
        });
        engine.set_auth_present(true);
    }
    engine
}

/// A state database with one file at `name_path` and one queued upload of it that failed with `error`; the engine
/// reads it, and `root` is its configured sync folder.
fn seeded(engine: &TestEngine, dir: &Path, name_path: &str, error: &str, root: &Path) {
    let db_path = dir.join("state.db");
    let db = StateDb::open(&db_path).unwrap();
    db.upsert_file(&FileEntry {
        file_id: "f1".into(),
        path: name_path.into(),
        status: FileStatus::Local,
        size_bytes: 1,
        modified_at: 0,
        content_hash: None,
        remote_updated_at: 0,
        parent_id: None,
        item_kind: ItemKind::File,
    })
    .unwrap();
    db.enqueue_operation(&PendingOperation {
        op_id: "op-1".into(),
        kind: OperationKind::UploadVersion,
        file_id: Some("f1".into()),
        parent_id: None,
        target_path: Some(name_path.into()),
        metadata_json: None,
        payload_path: None,
        base_version: None,
        base_object_version_id: None,
        attempts: 0,
        max_attempts: 5,
        next_retry_at: 0,
        last_error: None,
        backup_source_key: None,
        created_at: 1,
        updated_at: 1,
    })
    .unwrap();
    db.record_operation_attempt("op-1", 1, 10, Some(error)).unwrap();
    db.set_owner(&Identity::new(None, Some(OWNER))).unwrap();
    engine.use_local_state_for_test(db_path);
    engine.use_sync_root_for_test(root.to_path_buf());
}

const STAMP: &str = "2026-12-14T13:08:32Z WARN beebeeb_engine::runner";

/// What the app's window hands the engine: the build, the system, Finder's state and the tail of the log.
fn host() -> HostFacts {
    HostFacts {
        app: AppFacts {
            version: "0.9.0-mac.46".into(),
            channel: "alpha".into(),
            commit: Some("a1b2c3d".into()),
        },
        system: SystemFacts {
            os: "macOS".into(),
            os_version: "15.2".into(),
            arch: "aarch64".into(),
        },
        finder: Some(FinderFacts {
            setup: "ready".into(),
            reason: None,
        }),
        log: vec![
            format!("{STAMP} sync tick failed error=error decoding response body"),
            format!("{STAMP} sync tick finished count=3"),
        ],
    }
}

/// The bundle the engine writes for that state, as a person would open it.
fn exported(engine: &TestEngine, folder: &Path) -> (PathBuf, serde_json::Value) {
    exported_with(engine, folder, &host())
}

fn exported_with(engine: &TestEngine, folder: &Path, facts: &HostFacts) -> (PathBuf, serde_json::Value) {
    let saved = engine
        .export_support_bundle_into(engine.session_turn(), folder, facts)
        .expect("the bundle is saved");
    let text = std::fs::read_to_string(&saved.path).unwrap();
    (saved.path, serde_json::from_str(&text).unwrap())
}

/// Ported from `bundle_has_no_path_or_known_name_and_reports_the_redaction_count` (task 1685): the whole file the user
/// reads before sending it, not one struct.
#[test]
fn bundle_has_no_path_or_known_name_and_reports_the_redaction_count() {
    let engine = signed_in_engine("an-invented-bundle-slot-1");
    let dir = tempfile::tempdir().unwrap();
    let root = Path::new("/Users/alice/Library/CloudStorage/Beebeeb-Drive");
    seeded(
        &engine,
        dir.path(),
        "Tax 2025/aangifte.pdf",
        "/Users/alice/Library/CloudStorage/Beebeeb-Drive/Tax 2025/aangifte.pdf failed Bearer abc.def.ghi",
        root,
    );
    let (path, bundle) = exported(&engine, dir.path());
    let text = std::fs::read_to_string(path).unwrap();
    for leaked in [
        "alice",
        "Users",
        "CloudStorage",
        "Beebeeb-Drive",
        "Tax 2025",
        "Tax",
        "aangifte",
        "abc.def.ghi",
    ] {
        assert!(!text.contains(leaked), "{leaked:?} leaked into the bundle:\n{text}");
    }
    assert_eq!(bundle["format"], 2);
    assert_eq!(bundle["queue"]["last_error_code"], "other");
    assert!(
        bundle["queue"]["last_error_redactions"].as_u64().unwrap() >= 2,
        "a path and a token were removed, the count must say so:\n{text}"
    );
    assert!(bundle["queue"]["last_error"].as_str().unwrap().contains("failed"));
}

/// Ported from `sync_root_components_are_scrubbed_even_when_the_error_names_only_the_root`: the error text names the
/// sync folder's own names with no path around them.
#[test]
fn sync_root_components_are_scrubbed_even_when_the_error_names_only_the_root() {
    let engine = signed_in_engine("an-invented-bundle-slot-2");
    let dir = tempfile::tempdir().unwrap();
    let root = Path::new("/Users/alice/Library/CloudStorage/Beebeeb-Drive");
    seeded(
        &engine,
        dir.path(),
        "a.txt",
        "sync root Beebeeb-Drive alice is not writable",
        root,
    );
    let (path, _) = exported(&engine, dir.path());
    let text = std::fs::read_to_string(path).unwrap();
    assert!(!text.contains("alice"), "{text}");
    assert!(!text.contains("Beebeeb-Drive"), "{text}");
}

/// Ported from `sync_root_components_reach_the_name_scan`: `folder` is an ordinary error word, so only the name scan
/// (fed the sync root) can remove it. This proves the extra-path plumbing of the export.
#[test]
fn sync_root_components_reach_the_name_scan() {
    let engine = signed_in_engine("an-invented-bundle-slot-3");
    let dir = tempfile::tempdir().unwrap();
    seeded(
        &engine,
        dir.path(),
        "a.txt",
        "sync root folder is not allowed",
        Path::new("/srv/folder"),
    );
    let (_, bundle) = exported(&engine, dir.path());
    let text = bundle["queue"]["last_error"].as_str().unwrap().to_string();
    assert_eq!(text, "sync root [name] is not allowed", "{text}");
}

/// 12-14: the signed Mac app is sandboxed, and `export_support_bundle_for` writes into the person's Downloads folder.
/// Without this entitlement the sandbox refuses that write ("The bundle could not be saved in your Downloads folder").
#[test]
fn the_mac_entitlements_let_the_app_write_the_bundle_to_downloads() {
    let plist = include_str!("../../../../packaging/macos/entitlements.plist");
    let body = plist.split("<dict>").nth(1).expect("the plist has a dict");
    let key = "<key>com.apple.security.files.downloads.read-write</key>";
    let at = body
        .find(key)
        .unwrap_or_else(|| panic!("entitlements.plist lacks {key}"));
    assert!(
        body[at + key.len()..].trim_start().starts_with("<true/>"),
        "the Downloads entitlement must be true"
    );
}

/// The export writes the one redacted JSON file into the folder and nothing else beside it.
#[test]
fn the_export_writes_one_json_file_and_nothing_else() {
    let engine = signed_in_engine("an-invented-bundle-slot-9");
    let state = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let root = Path::new("/Users/alice/Library/CloudStorage/Beebeeb-Drive");
    seeded(&engine, state.path(), "Tax 2025/aangifte.pdf", "failed", root);
    let (path, _) = exported(&engine, out.path());
    let names: Vec<_> = std::fs::read_dir(out.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 1, "{names:?}");
    assert!(names[0].starts_with("beebeeb-support-bundle-") && names[0].ends_with(".json"));
    assert_eq!(path.file_name().unwrap().to_string_lossy(), names[0]);
}

/// Item 13: the bundle was 244 bytes (`format` and the queue counts). Support needs the build, the system and what the
/// app was doing, and the last lines of its log.
#[test]
fn the_bundle_names_the_build_the_system_and_what_the_app_is_doing() {
    let engine = signed_in_engine("an-invented-bundle-slot-10");
    let state = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    seeded(
        &engine,
        state.path(),
        "a.txt",
        "failed",
        Path::new("/Users/alice/Library/CloudStorage/Beebeeb-Drive"),
    );
    let (_, bundle) = exported(&engine, out.path());
    let mut keys: Vec<_> = bundle.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["app", "format", "log", "queue", "state", "system"]);
    assert_eq!(bundle["format"], 2);
    assert_eq!(
        bundle["app"],
        serde_json::json!({"version": "0.9.0-mac.46", "channel": "alpha", "commit": "a1b2c3d"})
    );
    assert_eq!(
        bundle["system"],
        serde_json::json!({"os": "macOS", "os_version": "15.2", "arch": "aarch64"})
    );
    let state = &bundle["state"];
    assert_eq!(state["signed_in"], true);
    assert_eq!(state["gate"], "ready");
    assert_eq!(
        state["sync"],
        serde_json::json!({
            "state": "not_reported",
            "start": "not_asked",
            "refused": null,
            "paused": false,
            "offline": false,
            "session_ended": false,
            "last_error": "other",
            "explorer": "unknown",
        })
    );
    assert_eq!(state["finder"], serde_json::json!({"setup": "ready", "reason": null}));
    assert_eq!(
        state["lock"],
        serde_json::json!({"app_lock": "off", "after": "5 minutes"}),
        "app lock off (win-22: off until the person turns it on) and the five minutes nothing stored means"
    );
    let free = state["disk"]["free_gb"]
        .as_u64()
        .expect("the disk says how much is free");
    assert!(
        free < 10 || (free < 100 && free % 10 == 0) || free % 50 == 0,
        "free space in round numbers: {free}"
    );
    // The counts the bundle already had.
    assert_eq!(bundle["queue"]["queued"], 1);
    assert_eq!(
        bundle["log"],
        serde_json::json!([
            format!("{STAMP} sync tick failed error=error decoding response body"),
            format!("{STAMP} sync tick finished count=3"),
        ])
    );
}

/// Without a Finder (Windows, a host that has none) the page says so by leaving it out.
#[test]
fn a_host_with_no_finder_has_no_finder_in_the_state() {
    let engine = signed_in_engine("an-invented-bundle-slot-11");
    let state = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    seeded(&engine, state.path(), "a.txt", "failed", Path::new("/srv/x"));
    let mut facts = host();
    facts.finder = None;
    facts.app.commit = None;
    let (_, bundle) = exported_with(&engine, out.path(), &facts);
    assert!(bundle["state"]["finder"].is_null(), "{}", bundle["state"]);
    assert!(bundle["app"]["commit"].is_null(), "{}", bundle["app"]);
}

/// The scan the batch owner runs on the file in the guest: no token, key, email address, query or home folder, whatever
/// the host hands in, and none of what the engine itself holds (the session, the account's email, the master key).
#[test]
fn nothing_secret_reaches_the_file_whatever_the_host_hands_in() {
    let engine = signed_in_engine("an-invented-bundle-slot-12");
    let state = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let root = Path::new("/Users/alice/Library/CloudStorage/Beebeeb-Drive");
    seeded(&engine, state.path(), "Tax 2025/aangifte.pdf", "failed to write", root);
    let token = "tk9AbCdEf1GhIjKlMnOpQrSt2UvWxYz";
    let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.c2lnbmF0dXJlLW5vdC1yZWFs";
    let mut facts = host();
    facts.log = vec![
        format!("{STAMP} sync tick failed Bearer {token}"),
        format!("{STAMP} Authorization: Bearer {jwt}"),
        format!("{STAMP} could not send to anna.smit@example.eu now"),
        format!("{STAMP} GET https://api.beebeeb.io/v1/files?token=abcdef123456&user=anna failed"),
        format!("{STAMP} could not write /Users/alice/Documents/Tax 2025/aangifte.pdf: Permission denied"),
        format!("{STAMP} the vault key is 3f2a9c41d7e8b5a60c1f9e2d4b7a8c3e5f6071829a3b4c5d6e7f8091a2b3c4d5"),
    ];
    // A host that gets its words wrong writes none of them: only plain words go in.
    facts.app.version = "0.9.0 /Users/alice/x".into();
    facts.app.channel = "alpha anna@example.eu".into();
    facts.system.os_version = "https://x.example/?token=abcdef123456".into();
    facts.finder = Some(FinderFacts {
        setup: "ready".into(),
        reason: Some("/Users/alice/Library".into()),
    });
    let (path, bundle) = exported_with(&engine, out.path(), &facts);
    let text = std::fs::read_to_string(path).unwrap();
    for leaked in [
        token,
        jwt,
        "3f2a9c41d7e8",
        "anna",
        "alice",
        "Users",
        "example.eu",
        "abcdef123456",
        "aangifte",
        "Tax",
        "CloudStorage",
        OWNER,
        "bundle-owner",
        "an-invented-token",
        "x.example",
    ] {
        assert!(!text.contains(leaked), "{leaked:?} leaked into the bundle:\n{text}");
    }
    assert_eq!(bundle["app"]["version"], "unknown");
    assert_eq!(bundle["app"]["channel"], "unknown");
    assert_eq!(bundle["system"]["os_version"], "unknown");
    assert_eq!(bundle["state"]["finder"]["reason"], "unknown");
    // What is left of the log is still the log: the first words of each line stay.
    let log = bundle["log"].as_array().unwrap();
    assert_eq!(log.len(), 6);
    assert!(log.iter().all(|l| l.as_str().unwrap().starts_with(STAMP)), "{log:?}");
}

#[test]
fn the_log_in_the_file_is_kept_to_its_caps_and_the_newest_lines_stay() {
    let engine = signed_in_engine("an-invented-bundle-slot-13");
    let state = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    seeded(&engine, state.path(), "a.txt", "failed", Path::new("/srv/x"));
    let mut facts = host();
    facts.log = (0..5000)
        .map(|i| format!("{STAMP} sync tick finished count={i}"))
        .collect();
    let saved = engine
        .export_support_bundle_into(engine.session_turn(), out.path(), &facts)
        .unwrap();
    let text = std::fs::read_to_string(&saved.path).unwrap();
    let bundle: serde_json::Value = serde_json::from_str(&text).unwrap();
    let log = bundle["log"].as_array().unwrap();
    assert_eq!(log.len(), crate::diagnostic_redaction::LOG_MAX_LINES);
    assert!(log.last().unwrap().as_str().unwrap().ends_with("count=4999"));
    assert_eq!(saved.log_lines, 1000);
    assert_eq!(
        saved.bytes,
        text.len() as u64,
        "the size the line of the log says is the file's"
    );
    assert!(saved.bytes < 300 * 1024, "{}", saved.bytes);

    // Long lines: the byte cap decides, and the whole file stays near it.
    facts.log = (0..3000)
        .map(|i| format!("{STAMP} {} n={i}", "x1 ".repeat(150)))
        .collect();
    let saved = engine
        .export_support_bundle_into(engine.session_turn(), out.path(), &facts)
        .unwrap();
    assert!(saved.log_lines < 1000 && saved.log_lines > 100, "{}", saved.log_lines);
    assert!(saved.bytes <= 256 * 1024 + 4096, "{}", saved.bytes);
}

/// The words the dialog and the page print for "what is in the bundle" are the file's own sections, one for one.
#[test]
fn the_words_that_say_what_the_file_holds_are_the_sections_it_writes() {
    let engine = signed_in_engine("an-invented-bundle-slot-14");
    let state = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    seeded(&engine, state.path(), "a.txt", "failed", Path::new("/srv/x"));
    let (_, bundle) = exported(&engine, out.path());
    let mut written: Vec<&str> = bundle
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .filter(|key| *key != "format")
        .collect();
    written.sort_unstable();
    let mut said: Vec<&str> = HOLDS.iter().map(|(key, _)| *key).collect();
    said.sort_unstable();
    assert_eq!(
        written, said,
        "a section with no sentence, or a sentence for a section that is not there"
    );
    assert!(HOLDS.iter().all(|(_, words)| words.len() > 10 && !words.contains('{')));
}

#[test]
fn the_file_is_pretty_so_a_person_can_read_it_before_sending() {
    let engine = signed_in_engine("an-invented-bundle-slot-15");
    let state = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    seeded(&engine, state.path(), "a.txt", "failed", Path::new("/srv/x"));
    let (path, _) = exported(&engine, out.path());
    let text = std::fs::read_to_string(path).unwrap();
    assert!(
        text.starts_with("{\n  \"format\": 2,"),
        "{}",
        &text[..text.len().min(60)]
    );
    assert!(text.lines().count() > 30, "one line per fact, so it reads like a page");
}

/// Two bundles in one second are two files: the second never replaces, or fails over, the first.
#[test]
fn a_second_bundle_in_the_same_second_is_a_file_of_its_own() {
    let engine = signed_in_engine("an-invented-bundle-slot-16");
    let state = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    seeded(&engine, state.path(), "a.txt", "failed", Path::new("/srv/x"));
    let mut names = std::collections::BTreeSet::new();
    for _ in 0..4 {
        let saved = engine
            .export_support_bundle_into(engine.session_turn(), out.path(), &host())
            .expect("every press saves");
        names.insert(saved.file_name);
    }
    assert_eq!(names.len(), 4, "{names:?}");
    assert_eq!(std::fs::read_dir(out.path()).unwrap().count(), 4);
}
