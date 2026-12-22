//! Which names Windows itself refuses for a placeholder, asked on the machine the test runs on. Newer Windows 11 allows
//! some names every older one keeps for devices (`aux.txt`), so the answers are printed with the build number and only
//! what `case_place::windows_allows` promises is asserted: a name it calls refused is refused here too, and one it
//! allows that Windows refuses is learned from Windows' own answer (`NameRefused`), never retried.
use super::*;
use crate::drive_v2::case_place::windows_allows;
use std::os::windows::ffi::OsStrExt;

struct Root {
    connected: Option<CF_CONNECTION_KEY>,
    root: std::path::PathBuf,
    _temp: tempfile::TempDir,
}

impl Root {
    /// A registered scratch root, connected with no callbacks (as the running app is connected).
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        std::fs::create_dir(&root).unwrap();
        crate::windows_cf::register_test_sync_root(&root).unwrap();
        let table = [CF_CALLBACK_REGISTRATION {
            Type: CF_CALLBACK_TYPE_NONE,
            Callback: None,
        }];
        let root_wide: Vec<u16> = root.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        // SAFETY: the path and the table outlive the call; no callback is registered.
        let key = unsafe { CfConnectSyncRoot(PCWSTR(root_wide.as_ptr()), table.as_ptr(), None, CF_CONNECT_FLAG_NONE) }
            .expect("connect the scratch root");
        Self {
            connected: Some(key),
            root,
            _temp: temp,
        }
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        if let Some(key) = self.connected.take() {
            // SAFETY: the key of the connection made in `new`, disconnected once.
            let _ = unsafe { CfDisconnectSyncRoot(key) };
        }
        crate::windows_cf::unregister_any_sync_root(&self.root).unwrap();
    }
}

/// Reserved device names, alone and with an extension; names that end in a dot or a space; and, to compare, names with
/// a refused character and ordinary ones.
const NAMES: &[&str] = &[
    "con", "CON", "prn", "aux", "nul", "com0", "com1", "com9", "com\u{b9}", "lpt0", "lpt1", "lpt9", "lpt\u{b9}",
    "conin$", "conout$", "clock$", "con.txt", "prn.txt", "aux.txt", "aux.c", "nul.txt", "nul.tar.gz", "com1.txt",
    "lpt1.txt", "con .txt", "name.", "name..", "name.txt.", "name ", "name .", ".", "..", " lead.txt", ".hidden",
    "say \"hi\".txt", "a:b", "why?", "a|b", "a<b", "a>b", "a*b", "tab\t", "plain.txt",
];

#[test]
fn names_windows_refuses_for_a_placeholder() {
    let version = std::process::Command::new("cmd").args(["/c", "ver"]).output().unwrap();
    println!("windows: {}", String::from_utf8_lossy(&version.stdout).trim());
    let r = Root::new();
    let mut allowed_but_refused = Vec::new();
    for (i, &name) in NAMES.iter().enumerate() {
        for is_dir in [false, true] {
            // A folder of its own, so one name never meets another's entry.
            let parent = r.root.join(format!("p{i}{}", if is_dir { "d" } else { "f" }));
            std::fs::create_dir(&parent).unwrap();
            let id = "a1700000-0000-4000-8000-0000000000aa";
            let made = placeholders::mint(&parent, id, name, 5, 1_700_000_000, is_dir, false);
            let refused = matches!(&made, Err(e) if e.is::<placeholders::NameRefused>());
            let answer = match &made {
                Ok(true) => "created".to_string(),
                Ok(false) => "already there".to_string(),
                Err(_) if refused => "REFUSED (invalid name)".to_string(),
                Err(e) => format!("FAILED {e}"),
            };
            let listed: Vec<String> = std::fs::read_dir(&parent)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            // The way the app, and most programs, reach it: an ordinary path, which Windows may read as another name.
            let reached = match std::fs::symlink_metadata(parent.join(name)) {
                Ok(m) if m.is_dir() == is_dir && (is_dir || m.len() == 5) => "yes".to_string(),
                Ok(_) => "reads something else".to_string(),
                Err(e) => format!("no ({:?})", e.raw_os_error()),
            };
            let kind = if is_dir { "folder" } else { "file" };
            println!("{name:?} {kind}: {answer}; listed {listed:?}; reached by its path: {reached}");
            if !windows_allows(name) {
                assert!(made.is_err() && listed.is_empty(), "{name:?} {kind} is marked not allowed but was {answer}");
            } else if made.is_err() {
                allowed_but_refused.push(format!("{name:?} {kind}"));
            }
            if name == "plain.txt" {
                assert!(matches!(made, Ok(true)), "an ordinary name is created: {answer}");
            }
        }
    }
    println!("refused here, not in windows_allows: {allowed_but_refused:?}");
}
