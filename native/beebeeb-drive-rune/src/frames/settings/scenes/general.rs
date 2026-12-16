//! Scenes of the General page and of About (`--scene A-general`, named after the design frame without size and theme;
//! the -960 ones are the same scene, the render leg draws them at 960x640). `A-win-general` and `A-win-about` are the
//! same scenes rendered with `--skin win`.

use crate::frames::settings::source::{
    About, BoardSettings, Channel, General, Locations, Notifications, OlderChannel, Press, RecentAlert, SettingsSource,
    ThemeChoice, Update, UpdateCheck,
};
use crate::frames::settings::{Dialog, MenuKind};
use crate::ui::gate::Scene;
use crate::State;

/// The board's sample with what a frame changes: the update on offer, the last check, the older channel.
struct Framed {
    inner: BoardSettings,
    update: Option<Update>,
    check: Option<UpdateCheck>,
    older: Option<OlderChannel>,
}

impl Framed {
    fn new() -> Self {
        Self { inner: BoardSettings::new(), update: None, check: None, older: None }
    }
}

impl SettingsSource for Framed {
    fn sample(&self) -> bool {
        true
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
        self.inner.notifications()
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
        let mut a = self.inner.about();
        if let Some(check) = &self.check {
            a.check = check.clone();
        }
        if self.older.is_some() {
            a.older = self.older.clone();
        }
        a
    }
    fn set_channel(&mut self, channel: Channel) {
        self.inner.set_channel(channel)
    }
    fn general(&self) -> General {
        let mut g = self.inner.general();
        if let Some(update) = &self.update {
            g.update = update.clone();
        }
        g
    }
    fn set_theme(&mut self, theme: ThemeChoice) {
        self.inner.set_theme(theme)
    }
}

fn account(s: &mut State) {
    s.account.source = Some(Box::new(crate::frames::account::source::BoardAccount::new()));
}

fn general(s: &mut State, source: Framed) {
    account(s);
    s.settings.source = Box::new(source);
    super::super::open_on(s, "DW-0701");
}

fn on_offer(press: Press, says: Option<&str>) -> Framed {
    Framed {
        update: Some(Update::Available {
            version: "0.9.2".into(),
            press,
            says: says.map(str::to_string),
        }),
        ..Framed::new()
    }
}

fn about(s: &mut State) {
    account(s);
    super::super::open_on(s, "DW-0751");
}

pub const SCENES: &[Scene<State>] = &[
    ("A-general", |s| general(s, Framed::new())),
    ("A-general-960", |s| general(s, Framed::new())),
    ("A-win-general", |s| general(s, Framed::new())),
    ("A-general-theme-menu", |s| {
        general(s, Framed::new());
        s.settings.toggle_menu(MenuKind::Theme);
    }),
    ("A-general-channel-menu", |s| {
        general(s, Framed::new());
        s.settings.toggle_menu(MenuKind::Channel);
    }),
    ("A-general-channel-older", |s| {
        general(
            s,
            Framed {
                older: Some(OlderChannel {
                    channel: Channel::Stable,
                    version: "0.8.9".into(),
                    runs: "0.9.1".into(),
                    from: Channel::Beta,
                }),
                ..Framed::new()
            },
        )
    }),
    ("A-general-update", |s| general(s, on_offer(Press::Restart, None))),
    ("A-general-update-failed", |s| {
        general(s, on_offer(Press::Retry, Some("The update didn't install. Beebeeb still works as before.")))
    }),
    ("A-general-check-failed", |s| {
        general(s, Framed { check: Some(UpdateCheck::Failed), ..Framed::new() })
    }),
    ("A-general-notes", |s| {
        general(s, on_offer(Press::Restart, None));
        s.settings.dialog = Some(Dialog::ReleaseNotes);
    }),
    ("A-general-toast", |s| {
        general(s, Framed::new());
        s.settings.toast = Some("Could not open that page");
    }),
    ("A-about", about),
    ("A-about-960", about),
    ("A-win-about", about),
    ("A-about-copied", |s| {
        about(s);
        s.settings.toast = Some("Copied");
    }),
];
