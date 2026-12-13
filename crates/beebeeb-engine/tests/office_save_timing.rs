//! Where an Office save's time goes (desktop mac-247): a 6 KB docx of the fake account, kept on this PC by a running
//! engine, saved as a new version through the engine's own upload path against the fake server. Prints the split;
//! asserts the save lands as version 2 within a second. Everything invented.

mod common;

#[cfg(not(target_os = "macos"))]
#[test]
fn a_six_kb_docx_saves_as_a_new_version_within_a_second() {
    use beebeeb_engine::app::SyncStart;
    use beebeeb_engine::app::viewer_api::LocalCopy;
    use beebeeb_engine::app::viewer_edit_api::{SaveEnd, last_save_timing};
    use std::time::Instant;
    use zeroize::Zeroizing;

    const ID: &str = "c2470000-0000-4000-8000-000000000001";
    // A stored zip of word/document.xml with a comment that pads it to 6 KB.
    fn docx(fill: u8) -> Vec<u8> {
        let names = ["[Content_Types].xml", "word/document.xml"];
        let mut out = Vec::new();
        let mut dir = Vec::new();
        for name in names {
            let at = out.len() as u32;
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&3u32.to_le_bytes());
            out.extend_from_slice(&3u32.to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(b"xyz");
            dir.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            dir.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            dir.extend_from_slice(&0u32.to_le_bytes());
            dir.extend_from_slice(&3u32.to_le_bytes());
            dir.extend_from_slice(&3u32.to_le_bytes());
            dir.extend_from_slice(&(name.len() as u16).to_le_bytes());
            dir.extend_from_slice(&[0; 8]);
            dir.extend_from_slice(&0u32.to_le_bytes());
            dir.extend_from_slice(&at.to_le_bytes());
            dir.extend_from_slice(name.as_bytes());
        }
        let dir_at = out.len() as u32;
        out.extend_from_slice(&dir);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&(dir.len() as u32).to_le_bytes());
        out.extend_from_slice(&dir_at.to_le_bytes());
        let comment = 6 * 1024 - out.len() - 2;
        out.extend_from_slice(&(comment as u16).to_le_bytes());
        out.extend(std::iter::repeat(fill).take(comment));
        out
    }

    let s = common::setup();
    let first = docx(b'a');
    s.account.add_file_with_content(ID, None, "Beebeeb editor test.docx", &first);
    s.sign_in();
    s.unlock();
    let folder = s.home.join("Beebeeb Test");
    assert_eq!(s.engine.start_sync(folder.clone()), Ok(SyncStart::Started));
    s.engine.use_sync_root_for_test(folder.clone());
    assert!(common::wait_for_rows(&s.state_db(), 8) >= 8);
    let session = s.engine.session_turn();
    let opening = s.engine.viewer_opening(session, ID);
    // Let the first tick settle, as it has by the time a person has typed.
    std::thread::sleep(std::time::Duration::from_secs(3));

    for round in 0..3u8 {
        let bytes = Zeroizing::new(docx(b'b' + round));
        let base = i64::from(round) + 1;
        let began = Instant::now();
        let saved = s.engine.save_office_for(session, ID, &bytes, base, opening);
        let total = began.elapsed().as_millis();
        let (encrypt_ms, upload_ms) = last_save_timing();
        eprintln!("office save test: round={round} total_ms={total} encrypt_ms={encrypt_ms} upload_ms={upload_ms} end={saved:?}");
        assert_eq!(saved.ok(), Some(SaveEnd::Saved { version: base + 1 }));
        assert!(total <= 1000, "save took {total} ms");
    }
    // The next open reads the bytes just saved, here (never the older version in the folder).
    let last = docx(b'b' + 2);
    let cancel = std::sync::atomic::AtomicBool::new(false);
    match s.engine.open_local_copy_in_memory(ID, 1 << 26, &cancel) {
        Ok(LocalCopy::Opened(copy)) => assert_eq!(copy.bytes.as_slice(), last.as_slice(), "the saved bytes are the local copy"),
        other => panic!("the next open is not local: {:?}", other.map(|_| ())),
    }
    s.engine.stop();
}

#[cfg(target_os = "macos")]
#[test]
fn the_test_build_is_refused_on_macos() {
    common::assert_the_test_build_is_refused();
}
