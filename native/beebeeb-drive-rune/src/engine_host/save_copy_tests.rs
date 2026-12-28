//! Tests of `save_copy`: a file of their own, since one of them makes a state database.

use std::cell::Cell;

use super::*;

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

#[test]
fn save_copy_writes_the_whole_file_in_chunks_and_leaves_no_part_file() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("a.bin");
    let data: Vec<u8> = (0..(CHUNK * 2 + 17)).map(|i| (i % 251) as u8).collect();
    std::fs::write(&src, &data).unwrap();
    let dest = dir.path().join("copy.bin");
    let seen = std::sync::Mutex::new(0u64);
    let progress = |done: u64, _| *seen.lock().unwrap() = done;
    place(&dest, &|| true, &AtomicBool::new(false), |out| {
        copy_stream(&src, out, &|| true, &AtomicBool::new(false), &progress)
    })
    .unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), data);
    assert_eq!(*seen.lock().unwrap(), data.len() as u64);
    assert_eq!(names(dir.path()), ["a.bin", "copy.bin"]);
}

/// A saved copy of a share's file carries the mark of a download with its bytes as they were; a copy of an own
/// file, and of an item with no row, carries none.
#[cfg(windows)]
#[test]
fn save_copy_marks_a_copy_from_a_share_and_no_other() {
    use beebeeb_engine::state_db::{FileEntry, FileStatus, ItemKind};
    use beebeeb_engine::windows_cf::mark_of_web::{ZONE_STREAM_CONTENT, zone_stream_path};

    let dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    for (id, namespace) in [("own", Namespace::MyFiles), ("shared", Namespace::SharedWithMe)] {
        let entry = FileEntry {
            file_id: id.to_string(),
            path: format!("/{id}.exe"),
            status: FileStatus::CloudOnly,
            size_bytes: 5,
            modified_at: 1_794_000_000,
            content_hash: None,
            remote_updated_at: 1_794_000_000,
            parent_id: None,
            item_kind: ItemKind::File,
        };
        db.upsert_file_with_contract(&entry, |contract| {
            contract.item_kind = entry.item_kind.clone();
            contract.namespace = namespace;
        })
        .unwrap();
    }
    let out = tempfile::tempdir().unwrap();
    for (id, marked) in [("own", false), ("shared", true), ("no-row", false)] {
        let dest = out.path().join(format!("{id}.exe"));
        let from_a_share = is_from_a_share(&db, id);
        place_copy(&dest, from_a_share, &|| true, &AtomicBool::new(false), |out| {
            out.write_all(b"whole").map_err(|_| SaveRefused::Failed)
        })
        .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"whole", "{id}");
        let mark = std::fs::read_to_string(zone_stream_path(&dest)).ok();
        assert_eq!(mark.as_deref(), marked.then_some(ZONE_STREAM_CONTENT), "{id}");
    }
}

#[test]
fn save_copy_a_failed_copy_leaves_no_partial_file() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("copy.bin");
    let end = place(&dest, &|| true, &AtomicBool::new(false), |out| {
        out.write_all(b"half").unwrap();
        Err(SaveRefused::Failed)
    });
    assert_eq!(end, Err(SaveRefused::Failed));
    assert!(names(dir.path()).is_empty());
    // A source that is not there fails the same way.
    let end = place(&dest, &|| true, &AtomicBool::new(false), |out| {
        copy_stream(
            &dir.path().join("gone"),
            out,
            &|| true,
            &AtomicBool::new(false),
            &|_, _| {},
        )
    });
    assert_eq!(end, Err(SaveRefused::Failed));
    assert!(names(dir.path()).is_empty());
}

#[test]
fn save_copy_a_failed_replace_keeps_the_file_that_was_there() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("copy.bin");
    std::fs::write(&dest, b"old").unwrap();
    let end = place(&dest, &|| true, &AtomicBool::new(false), |_| Err(SaveRefused::Offline));
    assert_eq!(end, Err(SaveRefused::Offline));
    assert_eq!(std::fs::read(&dest).unwrap(), b"old");
    assert_eq!(names(dir.path()), ["copy.bin"]);
}

#[test]
fn save_copy_after_sign_out_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("copy.bin");
    let ran = Cell::new(false);
    let end = place(&dest, &|| false, &AtomicBool::new(false), |_| {
        ran.set(true);
        Ok(())
    });
    assert_eq!(end, Err(SaveRefused::NotSignedIn));
    assert!(!ran.get(), "nothing was started");
    assert!(names(dir.path()).is_empty());
}

#[test]
fn save_copy_a_sign_out_while_copying_removes_what_was_written() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("a.bin");
    std::fs::write(&src, vec![7u8; CHUNK * 3]).unwrap();
    let dest = dir.path().join("copy.bin");
    let asked = Cell::new(0);
    // The session holds for the start and the first chunk, then ends.
    let still = || {
        asked.set(asked.get() + 1);
        asked.get() <= 3
    };
    let cancel = AtomicBool::new(false);
    let end = place(&dest, &still, &cancel, |out| {
        copy_stream(&src, out, &still, &cancel, &|_, _| {})
    });
    assert_eq!(end, Err(SaveRefused::NotSignedIn));
    assert_eq!(names(dir.path()), ["a.bin"]);
}

#[test]
fn save_copy_a_cancel_removes_the_part_file() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("a.bin");
    std::fs::write(&src, vec![7u8; CHUNK * 2]).unwrap();
    let dest = dir.path().join("copy.bin");
    let cancel = AtomicBool::new(false);
    let progress = |_, _| cancel.store(true, Ordering::SeqCst);
    let end = place(&dest, &|| true, &cancel, |out| {
        copy_stream(&src, out, &|| true, &cancel, &progress)
    });
    assert_eq!(end, Err(SaveRefused::Cancelled));
    assert_eq!(names(dir.path()), ["a.bin"]);
}

#[test]
fn save_copy_refuses_a_destination_inside_the_sync_root() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("Beebeeb");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    assert!(inside_root(&root.join("copy.bin"), &root));
    assert!(inside_root(&root.join("sub").join("copy.bin"), &root));
    assert!(!inside_root(&dir.path().join("copy.bin"), &root));
    // A sibling that only shares the prefix is outside.
    assert!(!inside_root(&dir.path().join("Beebeeb2").join("c.bin"), &root));
    assert!(SaveRefused::InSyncRoot.words().contains("outside the Beebeeb folder"));
}

#[test]
fn save_copy_words_name_no_file_and_the_cap_in_megabytes() {
    assert!(SaveRefused::TooLarge { limit: IN_MEMORY_MAX }.words().contains("64 MB"));
    assert!(SaveRefused::Failed.words().starts_with("Not saved"));
}

/// Inner half of the sandbox proof: runs only in the child that `sandbox-exec` starts.
#[test]
fn sandbox_child_save() {
    let Some(dest) = std::env::var_os("BB_SANDBOX_DEST") else {
        return;
    };
    let dest = PathBuf::from(dest);
    let end = place(&dest, &|| true, &AtomicBool::new(false), |out| {
        write_all(out, b"whole", &|| true, &AtomicBool::new(false))
    });
    assert_eq!(end, Ok(()), "the save was refused inside the sandbox");
    assert_eq!(std::fs::read(&dest).unwrap(), b"whole");
}

/// The real save function, in a macOS sandbox that allows writing exactly the chosen file and the temp folder.
#[cfg(target_os = "macos")]
#[test]
fn save_copy_works_when_only_the_chosen_path_and_temp_may_be_written() {
    let base = tempfile::tempdir().unwrap();
    let base_path = base.path().canonicalize().unwrap();
    let (out, tmp) = (base_path.join("out"), base_path.join("tmp"));
    std::fs::create_dir_all(&out).unwrap();
    std::fs::create_dir_all(&tmp).unwrap();
    let dest = out.join("saved.txt");
    let profile = format!(
        "(version 1)(allow default)(deny file-write* (subpath \"{o}\"))(allow file-write* (literal \"{d}\"))(allow file-write* (subpath \"{t}\"))",
        o = out.display(),
        d = dest.display(),
        t = tmp.display()
    );
    let exe = std::env::current_exe().unwrap();
    let run = std::process::Command::new("/usr/bin/sandbox-exec")
        .args(["-p", &profile])
        .arg(exe)
        .args([
            "--exact",
            "engine_host::save_copy::tests::sandbox_child_save",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("BB_SANDBOX_DEST", &dest)
        .env("TMPDIR", &tmp)
        .output();
    let Ok(run) = run else { return };
    let err = String::from_utf8_lossy(&run.stderr);
    if err.contains("sandbox_apply") {
        return; // the sandbox cannot be applied here (already sandboxed)
    }
    assert!(run.status.success(), "{}{}", String::from_utf8_lossy(&run.stdout), err);
    assert_eq!(names(&out), ["saved.txt"]);
    assert!(names(&tmp).is_empty(), "the part file was left in temp");
}

#[test]
fn a_copy_into_the_chosen_path_that_fails_gives_the_old_bytes_back() {
    let dir = tempfile::tempdir().unwrap();
    let part = dir.path().join("part");
    std::fs::write(&part, b"the whole new copy").unwrap();
    let half_then_fail = |part: &Path, out: &mut File| {
        let bytes = std::fs::read(part)?;
        out.write_all(&bytes[..bytes.len() / 2])?;
        Err(std::io::Error::other("the disk is full"))
    };
    // Replace: the person chose a file that was there.
    let dest = dir.path().join("copy.bin");
    std::fs::write(&dest, b"the earlier copy").unwrap();
    assert_eq!(replace_by_copy(&part, &dest, half_then_fail), Err(SaveRefused::Failed));
    assert_eq!(std::fs::read(&dest).unwrap(), b"the earlier copy", "never a truncated file");
    // A new name: gone again.
    let fresh = dir.path().join("fresh.bin");
    assert_eq!(replace_by_copy(&part, &fresh, half_then_fail), Err(SaveRefused::Failed));
    assert!(!fresh.exists());
    // A whole copy lands.
    let whole = |part: &Path, out: &mut File| {
        let mut input = File::open(part)?;
        std::io::copy(&mut input, out).map(|_| ())
    };
    replace_by_copy(&part, &dest, whole).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"the whole new copy");
}
