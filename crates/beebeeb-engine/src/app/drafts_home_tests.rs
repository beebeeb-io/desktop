//! What was typed in a file that is not here any more becomes a file of the account (`drafts_home.rs`), on the rig of a share
//! that ends.

use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use super::*;
use crate::app::drafts_home::DraftsHome;
use crate::app::office_recovery::{mark_text, split_name, stamp_draft};
use crate::engine_bridge::{set_shares_read_for_test, take_home_untold};

/// A zip with the two empty parts that make it a text document.
fn package() -> Zeroizing<Vec<u8>> {
    let names = ["[Content_Types].xml", "word/document.xml"];
    let (mut out, mut dir) = (Vec::new(), Vec::new());
    for name in names {
        let (at, len) = (out.len() as u32, (name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&[20, 0]);
        out.extend_from_slice(&[0; 20]); // flags, method, time, crc, sizes
        out.extend_from_slice(&len);
        out.extend_from_slice(&[0; 2]);
        out.extend_from_slice(name.as_bytes());
        dir.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        dir.extend_from_slice(&[20, 0, 20, 0]);
        dir.extend_from_slice(&[0; 20]);
        dir.extend_from_slice(&len);
        dir.extend_from_slice(&[0; 12]); // extra, comment, disk, attributes
        dir.extend_from_slice(&at.to_le_bytes());
        dir.extend_from_slice(name.as_bytes());
    }
    let (dir_at, dir_len) = (out.len() as u32, dir.len() as u32);
    out.extend_from_slice(&dir);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0, 2, 0, 2, 0]);
    out.extend_from_slice(&dir_len.to_le_bytes());
    out.extend_from_slice(&dir_at.to_le_bytes());
    out.extend_from_slice(&[0; 2]);
    Zeroizing::new(out)
}

/// When the shares were read is of the whole process and other tests read shares too: the times here lie ahead of theirs,
/// and only this test asks for an answer before that.
#[test]
fn a_draft_of_a_file_whose_share_ended_becomes_an_own_file_once_the_shares_were_read() {
    let pc = Pc::new(Uploaded::Protected);
    pc.db.set_sync_cursor(1).unwrap();
    let session = pc.engine.acct.session_generation();
    let typed = "typed and never saved\n";
    for id in [PLAN, MINE] {
        let draft = stamp_draft(None, Some(3), &mark_text(typed));
        pc.engine.put_office_snapshot_for(session, id, 1, &draft).unwrap();
    }
    pc.db.purge_ended_shares(&[], &[], 1).unwrap();
    assert!(pc.db.get_file(PLAN).unwrap().is_none() && pc.db.get_file(MINE).unwrap().is_some());
    // Written again after the row went: the name is the one the draft had.
    let again = stamp_draft(None, None, &mark_text(typed));
    pc.engine.put_office_snapshot_for(session, PLAN, 1, &again).unwrap();
    let plain = pc.engine.take_office_snapshot_for(session, PLAN).unwrap();
    assert!(split_name(&plain).0.is_some_and(|of| of.name == "plan.txt" && of.shared));

    let ids = [PLAN.to_string(), MINE.to_string()];
    let since = Instant::now() + Duration::from_secs(7200);
    let ask = || pc.engine.drafts_go_home(session, &ids, since, "Invented", "09.41");
    assert_eq!(ask(), DraftsHome::NotYet, "the shares were not read since");
    assert!(pc.engine.take_office_snapshot_for(session, PLAN).is_ok());
    let _ = take_home_untold();

    set_shares_read_for_test(since);
    assert_eq!(ask(), DraftsHome::Done(1));
    let made = pc.db.get_file_by_path("plan.txt").unwrap().expect("a new row at the top");
    assert_eq!(made.parent_id, None);
    assert_eq!(staged_bytes(&pc, &made.file_id), typed.as_bytes());
    assert!(pc.engine.take_office_snapshot_for(session, PLAN).is_err(), "its draft is gone");
    assert!(pc.engine.take_office_snapshot_for(session, MINE).is_ok(), "a file with a row keeps its draft");
    assert!(take_home_untold(), "it was in a share: the person is told");
    assert_eq!(ask(), DraftsHome::Done(0));
    pc.engine.discard_office_snapshot_for(session, MINE).unwrap();
}

/// A draft an older version kept names no file.
#[test]
fn a_draft_without_a_name_becomes_an_unsaved_document() {
    let pc = Pc::new(Uploaded::Protected);
    pc.db.set_sync_cursor(1).unwrap();
    let session = pc.engine.acct.session_generation();
    pc.db.purge_ended_shares(&[], &[], 1).unwrap();
    pc.engine.put_office_snapshot_for(session, NOTES, 1, &stamp_draft(None, Some(3), &package())).unwrap();
    let since = Instant::now();
    set_shares_read_for_test(since);
    let _ = take_home_untold();
    let ids = [NOTES.to_string()];
    let went = pc.engine.drafts_go_home(session, &ids, since, "Invented", "09.41");
    assert_eq!(went, DraftsHome::Done(1));
    let made = pc.db.get_file_by_path("Unsaved document.docx").unwrap().expect("a new row at the top");
    assert_eq!(staged_bytes(&pc, &made.file_id), package().as_slice());
    assert!(!take_home_untold(), "nothing says it was in a share");
}
