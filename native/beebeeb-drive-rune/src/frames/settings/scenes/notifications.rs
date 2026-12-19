//! Scenes of the Notifications page (`--scene A-notifications`, named after the design frame without size and theme).
//! `A-win-notifications` is the same scene rendered with `--skin win`; the 960 frames are the same page at 960 x 640.
//! Fixture data only: the board's account and the board's alerts, as the design frames draw them.

use crate::frames::settings::source::{
    About, BoardSettings, Channel, General, Locations, Notifications, Pumped, ReadState, RecentAlert, SettingsSource,
    ThemeChoice,
};
use crate::ui::gate::Scene;
use crate::State;

/// The board's source, with the reads a scene wants to be out or failed.
pub(in crate::frames::settings) struct Sample {
    pub inner: BoardSettings,
    /// Every account switch is still being asked for (the page's shape in grey).
    pub loading: bool,
    /// What Recent notifications' read says.
    pub recent: ReadState,
}

impl SettingsSource for Sample {
    fn sample(&self) -> bool {
        self.inner.sample()
    }
    fn wired(&self, pane: crate::frames::settings::Pane) -> bool {
        self.inner.wired(pane)
    }
    fn updates_available(&self) -> bool {
        self.inner.updates_available()
    }
    fn opens(&self, frame: &str) -> bool {
        self.inner.opens(frame)
    }
    fn recent_state(&self) -> ReadState {
        self.recent
    }
    fn alerts_state(&self, group: usize) -> ReadState {
        if self.loading {
            ReadState::Loading
        } else {
            self.inner.alerts_state(group)
        }
    }
    fn notifications_unconfirmed(&self) -> bool {
        self.inner.notifications_unconfirmed()
    }
    fn pump(&mut self) -> Pumped {
        Pumped::default()
    }
    fn mark_recent_seen(&mut self) {
        self.inner.mark_recent_seen()
    }
    fn check_for_updates(&mut self) {
        self.inner.check_for_updates()
    }
    fn restart_to_update(&mut self) {
        self.inner.restart_to_update()
    }
    fn recent_alerts(&self) -> Vec<(String, Vec<RecentAlert>)> {
        self.inner.recent_alerts()
    }
    fn notifications(&self) -> Notifications {
        let mut n = self.inner.notifications();
        if self.loading {
            for (_, alerts) in &mut n.groups {
                for a in alerts {
                    a.on = None;
                }
            }
        }
        n
    }
    fn set_allow_notifications(&mut self, on: bool) {
        self.inner.set_allow_notifications(on)
    }
    fn set_alert(&mut self, group: usize, index: usize, on: bool) {
        self.inner.set_alert(group, index, on)
    }
    fn locations(&self) -> Option<Locations> {
        self.inner.locations()
    }
    fn choose_location(&mut self, index: usize) -> bool {
        self.inner.choose_location(index)
    }
    fn set_only_here(&mut self, on: bool) {
        self.inner.set_only_here(on)
    }
    fn reload_locations(&mut self) {
        self.inner.reload_locations()
    }
    fn about(&self) -> About {
        self.inner.about()
    }
    fn set_channel(&mut self, channel: Channel) {
        self.inner.set_channel(channel)
    }
    fn general(&self) -> General {
        self.inner.general()
    }
    fn set_theme(&mut self, theme: ThemeChoice) {
        self.inner.set_theme(theme)
    }
}

/// Opens `frame` over `source`, with the board's person in the sidebar.
pub(in crate::frames::settings) fn open(s: &mut State, frame: &'static str, source: Sample) {
    s.account.source = Some(Box::new(crate::frames::account::source::BoardAccount::new()));
    s.settings.source = Box::new(source);
    super::super::open_on(s, frame);
}

pub(in crate::frames::settings) fn board() -> Sample {
    Sample {
        inner: BoardSettings::new(),
        loading: false,
        recent: ReadState::Ready,
    }
}

pub const SCENES: &[Scene<State>] = &[
    // NTF-01..11: the page as the design draws it; the 960 and full frames are the same state.
    ("A-notifications", |s| open(s, "DW-0750", board())),
    ("A-notifications-960", |s| open(s, "DW-0750", board())),
    ("A-notifications-full", |s| open(s, "DW-0750", board())),
    // The page's shape in grey while the switches are asked for.
    ("A-notifications-loading", |s| {
        open(
            s,
            "DW-0750",
            Sample {
                loading: true,
                ..board()
            },
        )
    }),
    // NTF-13: off in the OS, the choices kept and dimmed, with Open System Settings.
    ("A-notifications-off", |s| {
        let inner = BoardSettings::new().with_notifications_off_in_windows();
        open(s, "DW-0750", Sample { inner, ..board() })
    }),
    // NTF-12: Beebeeb could not be reached for the account's alerts; this Mac's still work.
    ("A-notifications-offline", |s| {
        let inner = BoardSettings::new().with_account_alerts_not_read();
        open(s, "DW-0750", Sample { inner, ..board() })
    }),
];
