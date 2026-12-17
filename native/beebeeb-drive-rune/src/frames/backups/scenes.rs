//! Scenes of the Backups page (`--scene A-<page>`, named after the design frame without size and theme). `A-win-…` is
//! the same scene rendered with `--skin win`; the 960 and dark frames are the same scene at another size and theme.
//! Fixture data only: the board's account (Anna Visser), with the numbers the design frames draw.

use super::source::{
    Backed, BackupsRoot, BackupsSource, Device, FileKind, FixtureSource, Folder, NotBackedUp, Part, Status,
};
use super::view::{render_as_offline, SkippedRow};
use super::{BackupsUi, Page};
use crate::ui::gate::Scene;
use crate::State;

/// What a scene varies on the fixture: the sample PC of the frames (Windows' known folders only where the skin is
/// Windows' own; the Mac app does not offer them), and the state the page is in.
#[derive(Clone, Copy, Default)]
struct Look {
    loading: bool,
    /// "Couldn't read this Mac's backup": no folders, a refusal.
    error: bool,
    /// The other devices could not be read.
    devices_failed: bool,
    empty: bool,
    running: bool,
    /// The device whose backup cannot be read (A-backup-device-unreadable).
    unreadable: bool,
    trash_asks_password: bool,
}

struct Scenic {
    inner: FixtureSource,
    look: Look,
    mac: bool,
}

const READ_FAILED: &str = "Nothing was changed. Your backed-up files are safe in Beebeeb.";

impl Scenic {
    fn new(look: Look) -> Scenic {
        let mac = crate::ui::skin::current() == crate::ui::skin::Skin::Mac;
        let inner = if look.running {
            FixtureSource::first_backup()
        } else {
            FixtureSource::board()
        };
        Scenic { inner, look, mac }
    }

    fn folder(name: &str, items: u32, size: &str) -> Folder {
        Folder {
            id: name.to_lowercase().replace(' ', "-"),
            name: name.into(),
            items,
            size: size.into(),
            scan: None,
            chosen_by_you: true,
            on: true,
            last_backup: Some(
                if name == "Projects" {
                    "Today, 09:28"
                } else {
                    "Today, 09:30"
                }
                .into(),
            ),
        }
    }
}

impl BackupsSource for Scenic {
    fn wired(&self, part: Part) -> bool {
        self.inner.wired(part)
    }
    fn loading(&self) -> bool {
        self.look.loading
    }
    fn refusal(&self) -> Option<&'static str> {
        self.look.error.then_some(READ_FAILED)
    }
    fn devices_failed(&self) -> bool {
        self.look.devices_failed
    }
    fn root(&self) -> BackupsRoot {
        let mut root = self.inner.root();
        if self.mac {
            root.device_folder = "Anna's MacBook Pro".into();
        }
        root
    }
    fn status(&self) -> Status {
        match (self.inner.status(), self.mac) {
            (Status::AllBackedUp { last, .. }, true) => Status::AllBackedUp {
                last,
                from_this_pc: "9.8 GB".into(),
            },
            (
                Status::Running {
                    total,
                    done,
                    minutes_left,
                    first,
                    ..
                },
                true,
            ) => Status::Running {
                folder: "Studio archive".into(),
                done,
                total,
                minutes_left,
                first,
            },
            (status, _) => status,
        }
    }
    fn folders(&self) -> Vec<Folder> {
        if self.look.error || self.look.empty {
            return Vec::new();
        }
        if self.mac {
            vec![
                Self::folder("Projects", 46, "640 MB"),
                Self::folder("Studio archive", 1_820, "9.2 GB"),
            ]
        } else {
            self.inner.folders()
        }
    }
    fn devices(&self) -> Vec<Device> {
        if self.look.empty || self.look.devices_failed {
            return Vec::new();
        }
        let mut devices = self.inner.devices();
        if self.look.unreadable {
            for d in devices.iter_mut().filter(|d| d.id == "ipad") {
                d.backed = Backed::Unreadable;
            }
        }
        devices
    }
    fn not_backed_up(&self) -> Vec<NotBackedUp> {
        if self.look.error || self.look.empty || self.look.running || self.look.devices_failed && false {
            return Vec::new();
        }
        let mut all = self.inner.not_backed_up();
        for f in &mut all {
            f.folder = "Projects".into();
            if self.mac && f.name.ends_with(".xlsx") {
                f.name = "Budget 2025.numbers".into();
                f.kind = FileKind::Document;
            }
        }
        all
    }
    fn mail_backup_on(&self) -> bool {
        false
    }
    fn skipped(&self) -> Vec<SkippedRow> {
        if self.look.error || self.look.empty || self.look.running {
            return Vec::new();
        }
        let sep = if self.mac { '/' } else { '\\' };
        ["node_modules", "target"]
            .iter()
            .map(|leaf| SkippedRow {
                path: format!("Projects{sep}app{sep}{leaf}"),
                rule: if *leaf == "target" {
                    "target beside Cargo.toml"
                } else {
                    "node_modules"
                }
                .into(),
            })
            .collect()
    }
    fn onedrive_folder_backup_on(&self) -> bool {
        !self.mac
    }
    fn trash_needs_password(&self) -> bool {
        self.look.trash_asks_password
    }
    fn back_up_now(&mut self) {}
    fn set_folder(&mut self, id: &str, on: bool) {
        self.inner.set_folder(id, on);
    }
    fn add_folder(&mut self, path: &str) -> bool {
        self.inner.add_folder(path)
    }
    fn remove_folder(&mut self, id: &str, move_copy_to_trash: bool) {
        self.inner.remove_folder(id, move_copy_to_trash);
    }
    fn retry(&mut self, id: &str) {
        self.inner.retry(id);
    }
    fn retry_all(&mut self) {
        self.inner.retry_all();
    }
    fn delete_device_backup(&mut self, id: &str, code: &str) -> bool {
        self.inner.delete_device_backup(id, code)
    }
}

fn open(s: &mut State, look: Look, offline: bool) {
    render_as_offline(offline);
    crate::frames::settings::go(s, "DW-0737");
    s.backups = BackupsUi::new(Some(Box::new(Scenic::new(look))));
}

fn plain(s: &mut State) {
    open(s, Look::default(), false);
}

fn stop(s: &mut State) {
    plain(s);
    s.backups.ask_stop_folder("projects");
}

fn trash(s: &mut State) {
    open(
        s,
        Look {
            trash_asks_password: true,
            ..Look::default()
        },
        false,
    );
    s.backups.ask_stop_folder("projects");
    s.backups.stop_folder(true);
}

fn failed(s: &mut State) {
    plain(s);
    s.backups.show(Page::Failures);
}

fn device(s: &mut State) {
    plain(s);
    s.backups.show(Page::Device("ipad".into()));
}

fn device_delete(s: &mut State) {
    device(s);
    s.backups.ask_delete_device("ipad");
}

fn device_unreadable(s: &mut State) {
    open(
        s,
        Look {
            unreadable: true,
            ..Look::default()
        },
        false,
    );
    s.backups.show(Page::Device("ipad".into()));
}

pub const SCENES: &[Scene<State>] = &[
    ("A-backups", plain),
    ("A-backups-960", plain),
    ("A-backups-full", plain),
    ("A-backups-running", |s| {
        open(
            s,
            Look {
                running: true,
                ..Look::default()
            },
            false,
        )
    }),
    ("A-backups-empty", |s| {
        open(
            s,
            Look {
                empty: true,
                ..Look::default()
            },
            false,
        )
    }),
    ("A-backups-loading", |s| {
        open(
            s,
            Look {
                loading: true,
                ..Look::default()
            },
            false,
        )
    }),
    ("A-backups-error", |s| {
        open(
            s,
            Look {
                error: true,
                ..Look::default()
            },
            false,
        )
    }),
    ("A-backups-offline", |s| {
        open(
            s,
            Look {
                devices_failed: true,
                ..Look::default()
            },
            true,
        )
    }),
    ("A-backups-stop", stop),
    ("A-backups-trash", trash),
    ("A-backup-failed", failed),
    ("A-backup-failed-960", failed),
    ("A-backup-device", device),
    ("A-backup-device-960", device),
    ("A-backup-device-delete", device_delete),
    ("A-backup-device-unreadable", device_unreadable),
];
