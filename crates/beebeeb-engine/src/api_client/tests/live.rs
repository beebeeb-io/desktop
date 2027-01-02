//! The live line: what its bytes mean, however they are cut.

use super::super::live::{LiveLines, Said};

const CHANGE: &[u8] = b"id: 7\ndata: {\"seq_id\":7,\"op\":\"update\"}\n\n";

#[test]
fn a_line_of_the_change_log_says_change() {
    assert_eq!(LiveLines::default().feed(CHANGE), [Said::Change]);
}

#[test]
fn a_file_event_and_a_line_that_is_no_object_say_change() {
    let mut lines = LiveLines::default();
    assert_eq!(lines.feed(b"data: {\"type\":\"file.updated\"}\n"), [Said::Change]);
    assert_eq!(lines.feed(b"data: lagged\n"), [Said::Change]);
}

#[test]
fn a_line_cut_over_three_calls_is_read_once_it_is_whole() {
    let mut lines = LiveLines::default();
    assert_eq!(lines.feed(b"da"), []);
    assert_eq!(lines.feed(b"ta: {\"seq_"), []);
    assert_eq!(lines.feed(b"id\":7}\n"), [Said::Change]);
}

#[test]
fn a_carriage_return_at_the_end_is_no_part_of_the_line() {
    let mut lines = LiveLines::default();
    assert_eq!(lines.feed(b"id: 7\r\ndata: {\"seq_id\":7}\r\n\r\n"), [Said::Change]);
    assert_eq!(lines.feed(b"data: {\"type\":\"billing_updated\"}\r\n\r\n"), []);
}

#[test]
fn the_line_that_says_it_lives_says_nothing_else() {
    assert_eq!(LiveLines::default().feed(b": keep-alive\n\n:\n\n"), []);
}

#[test]
fn a_share_and_a_notification_say_shares() {
    let mut lines = LiveLines::default();
    assert_eq!(lines.feed(b"data: {\"type\":\"share.created\"}\n\n"), [Said::Shares]);
    assert_eq!(lines.feed(b"data: {\"type\":\"notification.created\"}\n\n"), [Said::Shares]);
}

#[test]
fn an_event_that_is_not_about_files_says_nothing() {
    assert_eq!(LiveLines::default().feed(b"data: {\"type\":\"billing_updated\"}\n\n"), []);
}

#[test]
fn a_line_past_the_cap_says_change_and_the_next_one_is_read_as_always() {
    let mut lines = LiveLines::default();
    let mut long = b"data: {\"type\":\"billing_updated\",\"more\":\"".to_vec();
    long.resize(70 * 1024, b'a');
    assert_eq!(lines.feed(&long), []);
    assert_eq!(lines.feed(b"\"}\n"), [Said::Change]);
    assert_eq!(lines.feed(b"data: {\"type\":\"billing_updated\"}\n"), []);
    assert_eq!(lines.feed(b"data: {\"type\":\"share.created\"}\n"), [Said::Shares]);
}

#[test]
fn two_changes_in_one_call_say_change_once_and_first() {
    let mut bytes = b"data: {\"type\":\"share.created\"}\n\n".to_vec();
    bytes.extend_from_slice(CHANGE);
    bytes.extend_from_slice(CHANGE);
    assert_eq!(LiveLines::default().feed(&bytes), [Said::Change, Said::Shares]);
}
