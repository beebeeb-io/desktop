//! The running app's flyout from what the engine knows (`live.rs`): each state from its facts, in the
//! board's order, the rows and their times. The engine-backed source that gathers the facts is
//! `engine_host::tray`'s, tested there on real engines.

use chrono::{DateTime, Local as LocalTime, TimeZone};

use super::live::{self, Facts, Gate, Local, Progress, Report, Row, RowKind};
use super::source::{Action, Change, Changes, Hidden, MAX_ROWS, Origin, Snapshot, Status, Tile, What};
use crate::frames::global::source::size_words;

/// An invented app name: the sentences follow the build's identity, never a spelled-out one.
const NAME: &str = "Hive";

/// Thursday 12 November 2026, 15:30 on this PC's clock.
fn now() -> DateTime<LocalTime> {
    LocalTime
        .with_ymd_and_hms(2026, 11, 12, 15, 30, 0)
        .single()
        .expect("a time that exists")
}

fn ago(seconds: i64) -> i64 {
    now().timestamp() - seconds
}

const MIN: i64 = 60;
const HOUR: i64 = 60 * MIN;
const DAY: i64 = 24 * HOUR;

/// Signed in, unlocked, sync runs and its last check found nothing to do; nothing in the database.
fn ready() -> Facts {
    Facts {
        gate: Gate::Ready,
        session_ended: false,
        running: true,
        paused: false,
        report: Report::Idle,
        progress: Progress::default(),
        explorer_ready: false,
        local: Some(Local::default()),
        storage: None,
        unreadable: false,
        not_shared: None,
        update: None,
    }
}

fn with_local(facts: Facts, local: Local) -> Facts {
    Facts {
        local: Some(local),
        ..facts
    }
}

fn snap(facts: &Facts) -> Snapshot {
    live::snapshot(facts, NAME, now())
}

fn row(path: &str, at: i64, kind: RowKind) -> Row {
    Row {
        id: Some(format!("id-{path}")),
        path: path.to_string(),
        at,
        kind,
    }
}

/// Rows that name files: none of them may show while the gate is not Ready.
fn named_rows() -> Local {
    Local {
        rows: vec![row("/Plans/2027/ledger.ods", ago(2 * MIN), RowKind::Uploaded)],
        ..Local::default()
    }
}

/// DW-1212: "never a guess such as Up to date". Running, before the engine's first report (and after
/// a resume, which is no report), the flyout says Checking, also over what the database holds; the
/// first finished check makes it up to date.
#[test]
fn before_the_engines_first_report_the_flyout_says_checking_never_up_to_date() {
    let conflicts = Local {
        conflicts: 2,
        ..Local::default()
    };
    for report in [Report::Unknown, Report::Starting] {
        assert_eq!(
            snap(&Facts { report, ..ready() }).status,
            Status::Checking,
            "{report:?}"
        );
        assert_eq!(
            snap(&with_local(Facts { report, ..ready() }, conflicts.clone())).status,
            Status::Checking,
            "{report:?}: the database's conflicts wait for the check"
        );
    }
    assert_eq!(
        snap(&ready()).status,
        Status::UpToDate {
            files: None,
            last_change: None
        }
    );
    // A report that does not fit the switches (stopped, while running and not paused): not known.
    assert_eq!(
        snap(&Facts {
            report: Report::Quiet,
            ..ready()
        })
        .status,
        Status::Checking
    );
}

/// The session gate decides first. Only a signed-in, unlocked account shows file names; the
/// buttons that would do nothing are not drawn.
#[test]
fn the_gate_decides_before_anything_the_engine_reports_and_hides_every_name() {
    let empty_since = |name: &str| Changes::Empty {
        text: os(&format!("Changes show here once {name} syncs this PC.")),
    };
    let cases = [
        (
            Gate::SignedOut,
            false,
            Status::SignedOut,
            Changes::Hidden(Hidden::SignedOut),
            Some((Action::SignIn, true)),
        ),
        (
            Gate::Locked,
            true,
            Status::Locked,
            Changes::Hidden(Hidden::Locked),
            Some((Action::Unlock, true)),
        ),
        (
            Gate::Locked,
            false,
            Status::LockedSyncOff,
            Changes::Hidden(Hidden::Locked),
            Some((Action::Unlock, true)),
        ),
        (
            Gate::NeedsRecoveryPhrase,
            false,
            Status::NeedsRecoveryPhrase,
            Changes::Hidden(Hidden::NoKeys),
            None,
        ),
        (
            Gate::KeyStoreUnavailable,
            false,
            Status::KeysUnreadable,
            Changes::Hidden(Hidden::NoKeys),
            None,
        ),
        (
            Gate::NoPlan,
            false,
            Status::NoPlan { waiting: false },
            empty_since(NAME),
            Some((Action::ChoosePlan, true)),
        ),
    ];
    for (gate, running, status, changes, button) in cases {
        let facts = with_local(
            Facts {
                gate,
                running,
                ..ready()
            },
            named_rows(),
        );
        let snapshot = snap(&facts);
        assert_eq!(
            (&snapshot.status, &snapshot.changes, snapshot.button),
            (&status, &changes, button),
            "{gate:?}, running {running}"
        );
    }
    // The hidden list's sentence names the build's app.
    assert_eq!(
        Hidden::Locked.sentence(NAME),
        "Unlock Hive to see file names. Nothing shows while it's locked."
    );
}

/// DW-1201's order for a ready account, top to bottom: each state holds until the one above it
/// is gone. Every condition holds at the start; one is taken away per step.
#[test]
fn a_ready_accounts_states_follow_the_boards_order() {
    let mut facts = Facts {
        session_ended: true,
        paused: true,
        report: Report::Offline,
        storage: Some((95, 100)),
        ..ready()
    };
    let mut local = Local {
        unsent: 4,
        held_for_quota: 5,
        gave_up: 3,
        conflicts: 2,
        ..Local::default()
    };
    let step = |facts: &Facts, local: &Local| snap(&with_local(facts.clone(), local.clone()));

    let s = step(&facts, &local);
    assert_eq!((s.status, s.button), (Status::SignedOut, None), "session ended");
    facts.session_ended = false;
    let s = step(&facts, &local);
    assert_eq!(
        (s.status, s.button),
        (Status::Paused { waiting: 4 }, Some((Action::Resume, true)))
    );
    facts.paused = false;
    facts.running = false;
    let s = step(&facts, &local);
    assert_eq!((s.status, s.button), (Status::NotSyncing, None));
    facts.running = true;
    let s = step(&facts, &local);
    // Add storage opens the plans page in the browser.
    assert_eq!(
        (s.status, s.button),
        (Status::StorageFull { waiting: 5 }, Some((Action::AddStorage, true)))
    );
    local.held_for_quota = 0;
    let s = step(&facts, &local);
    // Try again reads the state again.
    assert_eq!((s.status, s.button), (Status::Offline, Some((Action::TryAgain, false))));
    facts.report = Report::ServerError;
    assert_eq!(step(&facts, &local).status, Status::Offline, "Beebeeb did not answer");
    facts.report = Report::Idle;
    let s = step(&facts, &local);
    assert_eq!(
        (s.status, s.button),
        (Status::Stopped { files: 3 }, Some((Action::ShowProblems, true)))
    );
    local.gave_up = 0;
    let s = step(&facts, &local);
    assert_eq!(
        (s.status, s.button),
        (Status::NeedsDecision { files: 2 }, Some((Action::Review, true)))
    );
    local.conflicts = 0;
    let s = step(&facts, &local);
    assert_eq!(
        (s.status, s.button),
        (
            Status::StorageAlmostFull {
                used: size_words(95),
                plan: size_words(100)
            },
            Some((Action::AddStorage, false))
        )
    );
    facts.storage = Some((89, 100));
    assert_eq!(
        step(&facts, &local).status,
        Status::UpToDate {
            files: None,
            last_change: None
        },
        "under 90% of the plan says nothing"
    );
}

/// An error on this PC that gave nothing up stops sync without a count: the title alone.
#[test]
fn an_error_on_this_pc_stops_sync_and_counts_nothing_it_does_not_know() {
    let s = snap(&Facts {
        report: Report::Failed,
        ..ready()
    });
    assert_eq!(s.status, Status::Stopped { files: 0 });
    assert_eq!(s.status.title(NAME), "Sync stopped");
    assert_eq!(s.status.line(NAME), None);
    let some = Status::Stopped { files: 3 };
    assert_eq!(some.title(NAME), "3 files didn't sync");
    assert_eq!(some.line(NAME).as_deref(), Some("Nothing was lost. The rest keeps syncing."));
    assert_eq!(Status::Stopped { files: 1 }.title(NAME), "1 file didn't sync");
    // A real stop with files given up is still a stop: nothing says that the rest goes on.
    let s = snap(&with_local(
        Facts {
            report: Report::Failed,
            ..ready()
        },
        Local {
            gave_up: 3,
            ..Local::default()
        },
    ));
    assert_eq!(s.status, Status::Stopped { files: 0 });
    assert_eq!(s.status.title(NAME), "Sync stopped");
    assert_eq!(s.status.line(NAME), None);
}

/// DW-1203 from the engine's numbers: what is left and how far the batch is, each only when the
/// engine said it; no time estimate and no speed (the engine reports no rate).
#[test]
fn syncing_shows_the_engines_numbers_and_nothing_it_did_not_report() {
    let progress = Progress {
        files_remaining: Some(6),
        bytes_total: Some(4_000_000),
        bytes_done: Some(1_000_000),
    };
    let s = snap(&Facts {
        report: Report::Syncing,
        progress,
        ..ready()
    });
    assert_eq!(
        (s.status.clone(), s.button),
        (
            Status::Syncing {
                files: 6,
                left: Some(size_words(3_000_000)),
                about: None,
                fraction: Some(0.25),
                speed: None,
            },
            Some((Action::Pause, false))
        )
    );
    assert_eq!(s.status.title(NAME), "Syncing 6 files");
    assert_eq!(s.status.line(NAME), Some(format!("{} left", size_words(3_000_000))));
    // Files moving under an older "idle" report: syncing, the count from the database, no numbers.
    let s = snap(&with_local(
        ready(),
        Local {
            moving: 2,
            ..Local::default()
        },
    ));
    assert_eq!(
        s.status,
        Status::Syncing {
            files: 2,
            left: None,
            about: None,
            fraction: None,
            speed: None,
        }
    );
    assert_eq!(s.status.line(NAME), None);
    // The numbers of an "idle" report are not a sync's.
    let s = snap(&Facts { progress, ..ready() });
    assert!(matches!(s.status, Status::UpToDate { .. }), "{:?}", s.status);
}

/// The rows in the board's words: what moves, what failed, what happened, each with its tile and
/// its time; a click hands back the engine's id, and a trashed file opens Trash.
#[test]
fn rows_say_what_happened_in_the_boards_words() {
    let dot = "\u{00B7}";
    let local = Local {
        rows: vec![
            row(
                "/Plans/2027/ledger.ods",
                ago(0),
                RowKind::Uploading { bytes: 8_100_000 },
            ),
            row("/clip.mov", ago(0), RowKind::Downloading { bytes: 0 }),
            row("/Plans/notes.txt", ago(MIN), RowKind::Failed),
            row("/Plans/2027/photo.heic", ago(2 * MIN), RowKind::Uploaded),
            row("/song.m4a", ago(3 * HOUR), RowKind::Downloaded),
            row("/Plans/back.txt", ago(4 * HOUR), RowKind::PutBack),
            Row {
                id: None,
                path: "/Plans/old.md".into(),
                at: ago(26 * HOUR),
                kind: RowKind::MovedToTrash,
            },
        ],
        ..Local::default()
    };
    let rows = match snap(&with_local(ready(), local)).changes {
        Changes::Rows { rows, complete } => {
            assert!(!complete, "seven rows are not the last 50");
            rows
        }
        other => panic!("rows, not {other:?}"),
    };
    let change = |id: &str, name: &str, tile, what, when: &str, in_trash| Change {
        id: id.to_string(),
        name: name.to_string(),
        tile,
        what,
        when: when.to_string(),
        in_trash,
    };
    let done = |text: String| What::Done {
        origin: Origin::ThisPc,
        text,
    };
    assert_eq!(
        rows,
        [
            change(
                "id-/Plans/2027/ledger.ods",
                "ledger.ods",
                Tile::Sheet,
                What::Moving {
                    text: format!("Uploading {dot} {}", size_words(8_100_000)),
                    fraction: None,
                    upload: true
                },
                "now",
                false
            ),
            change(
                "id-/clip.mov",
                "clip.mov",
                Tile::Video,
                What::Moving {
                    text: "Downloading".into(),
                    fraction: None,
                    upload: false
                },
                "now",
                false
            ),
            change(
                "id-/Plans/notes.txt",
                "notes.txt",
                Tile::Document,
                What::Failed {
                    text: "Couldn't sync this file".into()
                },
                "1 min",
                false
            ),
            change(
                "id-/Plans/2027/photo.heic",
                "photo.heic",
                Tile::Image,
                done(os(&format!("Uploaded from this PC {dot} 2027"))),
                "2 min",
                false
            ),
            change(
                "id-/song.m4a",
                "song.m4a",
                Tile::Audio,
                done(os(&format!("Downloaded to this PC {dot} Files"))),
                "3 h",
                false
            ),
            change(
                "id-/Plans/back.txt",
                "back.txt",
                Tile::Document,
                done("Put back from Trash".into()),
                "4 h",
                false
            ),
            change(
                "",
                "old.md",
                Tile::Trashed,
                done(os("Moved to Trash on this PC")),
                "Yesterday",
                true
            ),
        ]
    );
}

/// DW-1220: "up to 50 rows, newest first", and "That's the last 50 changes." only when the list
/// holds 50.
#[test]
fn the_list_holds_50_rows_at_most_and_ends_only_when_it_is_full() {
    let rows = |n: usize| Local {
        rows: (0..n)
            .map(|i| row(&format!("/Plans/f{i}.txt"), ago(i as i64 * MIN), RowKind::Uploaded))
            .collect(),
        ..Local::default()
    };
    for (n, shown, complete) in [(1, 1, false), (49, 49, false), (50, 50, true), (61, 50, true)] {
        match snap(&with_local(ready(), rows(n))).changes {
            Changes::Rows { rows, complete: ends } => {
                assert_eq!((rows.len(), ends), (shown, complete), "{n} rows");
                assert_eq!(rows[0].name, "f0.txt", "newest first");
            }
            other => panic!("rows, not {other:?}"),
        }
    }
    assert_eq!(
        snap(&ready()).changes,
        Changes::Empty {
            text: os("Changes show here once Hive syncs this PC.")
        },
        "no history yet"
    );
    assert_eq!(MAX_ROWS, 50);
}

/// DW-1202's line: the newest row's time after "last change".
#[test]
fn up_to_date_says_when_the_last_change_was() {
    let local = Local {
        rows: vec![
            row("/Plans/a.txt", ago(3 * HOUR), RowKind::Uploaded),
            row("/Plans/b.txt", ago(2 * MIN), RowKind::Downloaded),
        ],
        ..Local::default()
    };
    let s = snap(&with_local(ready(), local));
    assert_eq!(
        s.status,
        Status::UpToDate {
            files: None,
            last_change: Some("2 min ago".into())
        }
    );
    assert_eq!(s.status.line(NAME).as_deref(), Some("Last change 2 min ago"));
    assert_eq!(s.button, None);
}

/// The board's relative times (DW-1201), on this PC's clock.
#[test]
fn times_read_as_the_board_writes_them() {
    let year = 365 * DAY;
    for (at, when, last) in [
        (ago(0), "now", "just now"),
        (ago(59), "now", "just now"),
        (ago(MIN), "1 min", "1 min ago"),
        (ago(44 * MIN), "44 min", "44 min ago"),
        (ago(2 * HOUR), "2 h", "2 h ago"),
        (ago(DAY), "Yesterday", "yesterday"),
        (ago(3 * DAY), "Monday", "on Monday"),
        (ago(10 * DAY), "2 Nov", "on 2 Nov"),
        (ago(year), "12 Nov 2025", "on 12 Nov 2025"),
    ] {
        assert_eq!(live::when(at, now()), when);
        assert_eq!(live::last_change(at, now()), last);
    }
}

/// A file's tile from its name; an image is a glyph, never one of the board's sample photos.
#[test]
fn a_rows_tile_follows_the_files_kind() {
    for (name, tile) in [
        ("IMG_0001.HEIC", Tile::Image),
        ("plan.png", Tile::Image),
        ("clip.MOV", Tile::Video),
        ("call.m4a", Tile::Audio),
        ("rates.xlsx", Tile::Sheet),
        ("talk.key", Tile::Deck),
        ("site.tar.gz", Tile::Archive),
        ("notes.txt", Tile::Document),
        (".hidden", Tile::Document),
        ("README", Tile::Document),
    ] {
        assert_eq!(live::tile_for(name), tile, "{name}");
    }
}

/// 86: photo or video comes from the engine's one definition. Every extension the tray's own list had keeps
/// its tile, and camera RAW (which that list lacked, bar dng) is now a photo.
#[test]
fn photo_and_video_tiles_follow_the_engines_definition() {
    let old_images = [
        "jpg", "jpeg", "png", "gif", "webp", "heic", "heif", "avif", "bmp", "tif", "tiff", "dng", "svg",
    ];
    let old_videos = ["mp4", "m4v", "mov", "webm", "mkv", "avi", "3gp"];
    for ext in old_images {
        for name in [format!("a.{ext}"), format!("A.{}", ext.to_ascii_uppercase())] {
            assert_eq!(live::tile_for(&name), Tile::Image, "{name}");
        }
    }
    for ext in old_videos {
        for name in [format!("a.{ext}"), format!("A.{}", ext.to_ascii_uppercase())] {
            assert_eq!(live::tile_for(&name), Tile::Video, "{name}");
        }
    }
    for name in [
        "IMG_0001.CR3",
        "DSC_0001.nef",
        "DSC00001.ARW",
        "IMG_0001.heic",
        "x.cr2",
        "x.raf",
        "x.orf",
        "x.rw2",
    ] {
        assert_eq!(live::tile_for(name), Tile::Image, "{name}");
    }
    // The other kinds are untouched by the change.
    for (name, tile) in [
        ("a.aac", Tile::Audio),
        ("a.mp3", Tile::Audio),
        ("a.csv", Tile::Sheet),
        ("a.ppt", Tile::Deck),
        ("a.zip", Tile::Archive),
        ("a.pdf", Tile::Document),
        (".jpg", Tile::Document),
        ("a.", Tile::Document),
    ] {
        assert_eq!(live::tile_for(name), tile, "{name}");
    }
}

/// 090b: the engine's `paused` report with reason `metered` is "This PC is on a metered connection" with Sync
/// anyway; once the engine lifts its hold it reports a check again, and the flyout follows it.
#[test]
fn sync_anyway_is_offered_while_the_engine_holds_on_a_metered_connection() {
    let held = snap(&Facts {
        report: Report::Metered,
        ..ready()
    });
    assert_eq!(held.status, Status::WaitingMetered);
    assert_eq!(held.button, Some((Action::SyncAnyway, false)));
    // The same while the system saves its battery, in the engine's words.
    let saver = snap(&Facts {
        report: Report::Saver,
        ..ready()
    });
    assert_eq!(saver.status, Status::WaitingPower);
    assert_eq!(saver.button, Some((Action::SyncAnyway, false)));
    let words = beebeeb_engine::power::PausedFor::BatterySaver.words();
    assert_eq!(saver.status.line("Beebeeb").as_deref(), Some(words));
    // The person's own pause says Paused, never metered.
    let paused = snap(&Facts {
        paused: true,
        report: Report::Metered,
        ..ready()
    });
    assert!(matches!(paused.status, Status::Paused { .. }), "{:?}", paused.status);
    // Lifted: the engine syncs, and says so.
    let lifted = snap(&Facts {
        report: Report::Syncing,
        ..ready()
    });
    assert!(matches!(lifted.status, Status::Syncing { .. }), "{:?}", lifted.status);
}

fn os(board: &str) -> String {
    beebeeb_engine::os_words::for_this_os(board)
}

/// RC6: "Open in Finder" follows the macOS Finder setup's Ready state, locked or not.
#[test]
fn finder_ready_follows_the_macos_ready_state() {
    assert!(!live::finder_ready(false, false));
    assert!(live::finder_ready(false, true));
    assert!(live::finder_ready(true, false));
    let locked = snap(&Facts {
        gate: Gate::Locked,
        explorer_ready: live::finder_ready(false, true),
        ..ready()
    });
    assert!(locked.explorer_ready);
}

/// Dm-68: a download the transfer board holds says how far it is, with its fraction for a bar.
#[test]
fn a_download_under_way_says_its_percent_and_bytes() {
    assert_eq!(
        live::downloading_so_far(5_347_737, 11_840_437),
        "Downloading \u{00B7} 45% \u{00B7} 5.1 of 11.3 MB"
    );
    assert_eq!(
        live::downloading_so_far(0, 2048),
        "Downloading \u{00B7} 0% \u{00B7} 0 of 2 KB"
    );
    let local = Local {
        moving: 1,
        rows: vec![row(
            "/IMGL1558.jpg",
            ago(0),
            RowKind::DownloadingSoFar {
                done: 5_920_218,
                total: 11_840_437,
            },
        )],
        ..Local::default()
    };
    let Changes::Rows { rows, .. } = snap(&with_local(ready(), local)).changes else {
        panic!("rows");
    };
    match &rows[0].what {
        What::Moving { text, fraction, upload } => {
            assert_eq!(text, "Downloading \u{00B7} 49% \u{00B7} 5.6 of 11.3 MB");
            assert!(fraction.is_some_and(|f| (f - 0.5).abs() < 0.01));
            assert!(!upload);
        }
        other => panic!("a moving row, got {other:?}"),
    }
}

/// M11: the offer is in the flyout over the quieter states and under a decision; its button follows the press.
#[test]
fn an_offered_update_shows_in_the_flyout_in_the_boards_order() {
    use crate::shell::update_notice::{Stage, UpdateNotice};
    let update = Some(UpdateNotice::sample());
    let offered = Facts {
        update: update.clone(),
        ..ready()
    };
    let shown = snap(&offered);
    assert_eq!(shown.status, Status::UpdateAvailable(UpdateNotice::sample()));
    assert_eq!(shown.status.title(NAME), "Version 0.9.2 is available");
    assert_eq!(
        shown.button.map(|(action, _)| action.label()),
        Some("Restart to update")
    );
    // Over syncing and storage almost full; under a decision, offline and paused.
    let syncing = Facts {
        report: Report::Syncing,
        storage: Some((950, 1_000)),
        ..offered.clone()
    };
    assert!(matches!(snap(&syncing).status, Status::UpdateAvailable(..)));
    let decision = with_local(
        offered.clone(),
        Local {
            conflicts: 1,
            ..Local::default()
        },
    );
    assert!(matches!(snap(&decision).status, Status::NeedsDecision { .. }));
    let paused = Facts {
        paused: true,
        ..offered.clone()
    };
    assert!(matches!(snap(&paused).status, Status::Paused { .. }));
    // Worked on: the step's words and no button.
    let working = Facts {
        update: Some(UpdateNotice {
            stage: Stage::Working,
            says: Some("Checking the download's signature\u{2026}".into()),
            ..UpdateNotice::sample()
        }),
        ..ready()
    };
    let shown = snap(&working);
    assert_eq!(
        shown.status.line(NAME).as_deref(),
        Some("Checking the download's signature\u{2026}")
    );
    assert_eq!(shown.button, None);
    // Gone once nothing is offered.
    assert!(matches!(snap(&ready()).status, Status::UpToDate { .. }));
}
