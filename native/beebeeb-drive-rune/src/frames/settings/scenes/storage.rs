//! Scenes of the Storage pages (`--scene A-<frame>`, named after the design frame without size and theme): Storage,
//! Storage insights and Storage location. The -960 scenes are the same states, drawn by the leg at 960x640.

use crate::frames::settings::drive::{BoardDrive, Insights};
use crate::frames::settings::open_on;
use crate::frames::settings::source::BoardSettings;
use crate::ui::gate::Scene;
use crate::State;

const READ_FAILED: &str = "Can't reach Beebeeb right now.";

fn insights_are(s: &mut State, insights: Insights) {
    s.settings.drive = Box::new(BoardDrive::new().with_insights(insights));
}

fn storage(s: &mut State) {
    open_on(s, "DW-0712");
}

fn storage_unread(s: &mut State, insights: Insights) {
    insights_are(s, insights);
    open_on(s, "DW-0712");
    s.settings.pages.storage.blank = true;
}

fn storage_loading(s: &mut State) {
    storage_unread(s, Insights::Loading);
}

fn storage_error(s: &mut State) {
    storage_unread(
        s,
        Insights::Failed("Beebeeb could not read how much space you use.".into()),
    );
}

fn insights(s: &mut State) {
    open_on(s, "DW-0783");
}

fn insights_loading(s: &mut State) {
    insights_are(s, Insights::Loading);
    open_on(s, "DW-0783");
}

fn insights_empty(s: &mut State) {
    insights_are(s, Insights::Empty);
    open_on(s, "DW-0783");
}

fn insights_error(s: &mut State) {
    insights_are(s, Insights::Failed(READ_FAILED.into()));
    open_on(s, "DW-0783");
}

fn location(s: &mut State) {
    s.settings.pages.storage_location.open = false;
    open_on(s, "DW-0788");
}

fn location_menu(s: &mut State) {
    location(s);
    s.settings.pages.storage_location.open = true;
}

fn location_country(s: &mut State) {
    location(s);
    s.settings.choose_location(1);
}

fn location_unavailable(s: &mut State) {
    s.settings.source = Box::new(BoardSettings::new().with_location(2, true));
    location(s);
}

fn location_loading(s: &mut State) {
    s.settings.source = Box::new(BoardSettings::new().with_locations_failed());
    location(s);
    s.settings.pages.storage_location.loading = true;
}

fn location_error(s: &mut State) {
    s.settings.source = Box::new(BoardSettings::new().with_locations_failed());
    location(s);
}

pub const SCENES: &[Scene<State>] = &[
    ("A-storage", storage),
    ("A-storage-960", storage),
    ("A-storage-loading", storage_loading),
    ("A-storage-error", storage_error),
    ("A-insights", insights),
    ("A-insights-960", insights),
    ("A-insights-full", insights),
    ("A-insights-loading", insights_loading),
    ("A-insights-empty", insights_empty),
    ("A-insights-error", insights_error),
    ("A-location", location),
    ("A-location-960", location),
    ("A-location-menu", location_menu),
    ("A-location-country", location_country),
    ("A-location-unavailable", location_unavailable),
    ("A-location-loading", location_loading),
    ("A-location-error", location_error),
];
