//! A settings file of nothing but zero bytes, and the order in which a save reaches the disk. Tests only.

use super::DesktopConfig;

#[test]
fn settings_of_zero_bytes_are_read_as_an_empty_file() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("desktop.toml");
    std::fs::write(&path, [0u8; 900]).expect("write");

    let cfg = DesktopConfig::load_from(&path).expect("read as an empty file");
    assert!(cfg.account_id.is_none());
    assert!(cfg.sync_root.is_none());

    DesktopConfig::update_at(&path, |cfg| {
        cfg.pause_sync = true;
        (true, ())
    })
    .expect("a change is saved");
    assert!(DesktopConfig::load_from(&path).expect("load").pause_sync);
}

#[test]
fn zero_bytes_behind_a_text_stay_an_error() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("desktop.toml");
    let mut bytes = b"pause_sync = true\n".to_vec();
    bytes.extend([0u8; 100]);
    std::fs::write(&path, &bytes).expect("write");

    assert!(DesktopConfig::load_from(&path).is_err());
    assert!(DesktopConfig::update_at(&path, |_| (true, ())).is_err());
    assert_eq!(std::fs::read(&path).expect("exists"), bytes);
}

#[test]
fn a_save_is_flushed_before_it_takes_its_name() {
    // A checkout on Windows may hold the source with its own line ends.
    let store = include_str!("store.rs").replace("\r\n", "\n");
    let start = store.find("pub(super) fn save_to(").expect("the write");
    let body = &store[start..];
    let body = &body[..body.find("\n    }\n").expect("its end")];
    let flushed = body.find("flushed::file(").expect("the bytes are flushed");
    let renamed = body.find("fs::rename(").expect("the file takes its name");
    let entry = body.find("flushed::entry(").expect("the name is flushed");
    assert!(flushed < renamed && renamed < entry, "{body}");
}
