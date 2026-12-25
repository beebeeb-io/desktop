//! The minimap's budget (ux-21): built once in 20 ms, redrawn in 2 ms; and what the picture and a press mean.

use std::time::Instant;

use super::*;
use crate::theme::tokens;

fn big() -> String {
    (0..10_000)
        .map(|i| format!("    let value_{i} = compute(\"text {i}\", {i}) + 1; // note\n"))
        .collect()
}

#[ignore = "timing: wall-clock build/redraw budget; runs in the non-blocking Timing tests job (scripts/ci-timing-tests.txt)"]
#[test]
fn budget_ten_thousand_lines() {
    let t = tokens::theme(false);
    let text = big();
    let start = Instant::now();
    let (rows, buf) = build(&text, "main.rs", &t);
    let built = start.elapsed();
    assert_eq!(rows, MAX_ROWS);
    assert_eq!(buf.len(), rows * WIDTH as usize * 4);
    let edit = rune::TextEdit::new(text);
    let _ = minimap(&edit, "main.rs", 0.0, &t);
    let start = Instant::now();
    for _ in 0..20 {
        let _ = minimap(&edit, "main.rs", 100.0, &t);
    }
    let redraw = start.elapsed() / 20;
    eprintln!("minimap build {built:?}, redraw {redraw:?}");
    // The budget is for an optimised build. Tests always run with debug assertions (the engine needs them), and a
    // plain `cargo test` is unoptimised, so those runs get a documented 10x allowance; the picture is still checked.
    let k: u128 = if cfg!(debug_assertions) { 10 } else { 1 };
    assert!(built.as_millis() <= 20 * k, "build took {built:?}");
    assert!(redraw.as_micros() <= 2_000 * k, "redraw took {redraw:?}");
}

#[test]
fn three_lines_three_rows() {
    let t = tokens::theme(false);
    let (rows, buf) = build("fn a() {}\n\n  let x = 1;", "a.rs", &t);
    assert_eq!(rows, 3);
    let row = |r: usize| &buf[r * WIDTH as usize * 4..(r + 1) * WIDTH as usize * 4];
    assert!(row(0).chunks(4).any(|p| p[3] > 0), "code is coloured");
    assert!(row(1).iter().all(|b| *b == 0), "an empty line stays clear");
    assert_eq!(row(2)[..8], [0u8; 8], "leading space stays clear");
    assert!(row(2).chunks(4).any(|p| p[3] > 0));
}

/// What is pressed comes in the middle of the view, and never further than the text goes.
#[test]
fn pressing_row_two_of_a_hundred_lines() {
    // 100 lines of 21 points in a view of 100: the text is 2,100 tall and scrolls 2,000.
    assert_eq!(scroll_at(2.5, 100.0, 100.0, 2_000.0, 100), 2.5);
    assert_eq!(scroll_at(1e9, 100.0, 100.0, 2_000.0, 100), 2_000.0);
    assert_eq!(scroll_at(-5.0, 100.0, 100.0, 2_000.0, 100), 0.0);
    assert_eq!(scroll_at(50.0, 100.0, 600.0, 0.0, 2), 0.0, "a text that fits does not scroll");
}

#[test]
fn the_box_is_at_the_end_when_the_text_is() {
    let (view, max, map) = (600.0, 5_400.0, 200.0);
    let (top, height) = box_at(max, view, content(view, max, 100), map);
    assert!((top + height - map).abs() < 0.01, "{top} + {height}");
    // A very long text: the box keeps its least height and stays on the map.
    let (top, height) = box_at(1e6, view, content(view, 1e6, 100), map);
    assert_eq!((top, height), (196.0, 4.0));
    // One line: the map is lower than that least height.
    assert_eq!(box_at(0.0, view, content(view, 0.0, 1), 2.0), (0.0, 2.0));
    assert_eq!(box_at(0.0, 0.0, 0.0, map), (0.0, map));
}

#[test]
fn wrapped_lines_count_by_their_real_height() {
    assert_eq!(scroll_at(100.0, 200.0, 600.0, 5_400.0, 100), 2_700.0);
}

#[test]
fn a_letter_is_lighter_than_the_text() {
    for dark in [false, true] {
        let (_, buf) = build("a", "a.txt", &tokens::theme(dark));
        assert!((1..=254).contains(&buf[3]), "alpha {}", buf[3]);
    }
}

/// A short file has a short map: its lines are not stretched over the editor's height.
#[test]
fn the_map_is_as_tall_as_its_lines_and_never_taller_than_the_editor() {
    assert_eq!(height_for(2, 600.0), 4.0);
    assert_eq!(height_for(100, 600.0), 200.0);
    assert_eq!(height_for(10_000, 600.0), 600.0);
}
