//! Scenes of the `diagnostics` page (`--scene A-<page>`, named after the design frame without size and theme): the page,
//! its states, Get help, and the report dialog's forms. The 960 scenes are the same state; the render leg sets the size.

use crate::frames::settings::{diagnostics, drive, open_on};
use crate::ui::gate::Scene;
use crate::State;

/// The page with the sample measurements, before any export.
fn page(s: &mut State) {
    open_on(s, "DW-0790");
}

/// No measurements yet, and no log folder.
fn empty(s: &mut State) {
    page(s);
    s.settings.pages.diagnostics.shown = Some(diagnostics::Diagnostics::default());
    s.settings.pages.diagnostics.no_log = true;
}

/// The export failed: the notice says why, with Try again; the rest stays.
fn failed(s: &mut State) {
    page(s);
    let mut shown = s.settings.drive.diagnostics();
    shown.bundle =
        diagnostics::Bundle::Failed("The file could not be written in that folder. Choose another one.".into());
    s.settings.pages.diagnostics.shown = Some(shown);
}

/// The export was saved and the email app is opening.
fn saved(s: &mut State) {
    open_on(s, "DW-0790");
    s.settings.drive = Box::new(drive::BoardDrive::new().with_bundle_saved());
}

fn help(s: &mut State) {
    open_on(s, "DW-0782c");
}

fn report(s: &mut State) {
    open_on(s, "DW-0782");
}

fn report_saved(s: &mut State) {
    open_on(s, "DW-0782");
    s.settings.drive = Box::new(drive::BoardDrive::new().with_bundle_saved());
}

/// Crash notice > Send a report: the dialog with the crash record attached.
fn report_crash(s: &mut State) {
    open_on(s, "DW-0782");
    s.settings.crash_record = Some(crate::log_file::crash::CrashRecord {
        text: crate::log_file::crash::render("0.9.0", Some("main"), "sync/engine.rs", 412, "2026-12-14T09:12:00Z"),
        path: std::path::PathBuf::from("crash-1793956320.txt"),
    });
}

pub const SCENES: &[Scene<State>] = &[
    ("A-diagnostics", page),
    ("A-diagnostics-960", page),
    ("A-diagnostics-empty", empty),
    ("A-diagnostics-failed", failed),
    ("A-diagnostics-help", help),
    ("A-diagnostics-saved", saved),
    ("A-general-report", report),
    ("A-general-report-960", report),
    ("A-general-report-saved", report_saved),
    ("A-general-report-crash", report_crash),
];
