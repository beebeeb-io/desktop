//! What does an idle engine cost with a large library? Makes a made-up one of N items, starts the real engine on it
//! (the runner's own loop: its 30 s tick, the heartbeat, the watcher, on Windows the Cloud Files folder) against a
//! fake server on loopback that has no changes, lets it idle, and prints what each tick used.
//!
//! It starts the runner itself (`EngineRunner`), not through `app::Engine`: the sign-in's key derivation takes 256 MB
//! once, which would hide the engine's own peak, and `Engine::open` pays the sign-outs an installed test app still owes
//! the server (they are in Windows' credential store) to whatever server it was given, here the fake.
//!
//! ```sh
//! cargo run --release --locked --config profile.release.debug-assertions=true --example big_library \
//!     --features test-support -- --items 341000 --settle 8 --ticks 10
//! ```
//!
//! How to run it on the build machines and how to read the numbers: `docs/BIG_LIBRARY.md`.
//!
//! Test tooling only. It needs `test-support`, which a release build refuses (`lib.rs`), and it is an example, which
//! no app links. The account, the names and the files are invented; nothing leaves this machine. It runs as the TEST
//! identity on a folder of its own, removes the folder and its Windows registration at the end, and exits 1 when the
//! run was not idle (something was sent, fetched or changed).

mod library;
mod meter;
#[cfg(windows)]
mod own_registry;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use beebeeb_engine::account_binding::Identity;
use beebeeb_engine::host::{ChannelHost, EngineEvent, HostMessage};
use beebeeb_engine::identity::TEST;
use beebeeb_engine::runner::{AbortOutcome, AuthHealth, EngineRunner, ResumeTicket};
use beebeeb_engine::state_db::StateDb;
use beebeeb_engine::state_paths;
use beebeeb_engine::test_api::fake_account::{FakeAccount, TEST_PHRASE, account_handler};
use beebeeb_engine::test_api::{FakeApi, Handler, Reply};
use zeroize::Zeroizing;

use library::Shape;
use meter::Reading;

/// The runner's debug lines too: one of them says that a full pass over the folder ran.
const LOGGED: &str = "beebeeb_engine=info,beebeeb_engine::runner=debug";
/// How many times the engine went over every placeholder (Windows), and whether it has no change journal, which makes
/// it do so on every tick. Read from its log, where it says both.
static FULL_PASSES: AtomicU64 = AtomicU64::new(0);
static NO_JOURNAL: AtomicBool = AtomicBool::new(false);

/// The engine's log on stderr, read on the way.
struct Log;

impl std::io::Write for Log {
    fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
        let text = String::from_utf8_lossy(line);
        if text.contains("placeholder passes ran") {
            FULL_PASSES.fetch_add(1, Ordering::Relaxed);
        }
        if text.contains("no change journal") {
            NO_JOURNAL.store(true, Ordering::Relaxed);
        }
        std::io::stderr().write(line)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

type Failure = Box<dyn std::error::Error>;

const EMAIL: &str = "library@example.invalid";
const PASSWORD: &str = "an invented password for the big library";
/// The first request of every tick, and of nothing else.
const TICK_ROUTE: &str = "GET /api/v1/shares/invites/incoming";
/// The first request of a push of the search index.
const PUSH_ROUTE: &str = "GET /api/v1/search-index/shards";
/// How often the CPU is looked at to find the end of a tick's work, and for how many looks it must be quiet.
const LOOK: Duration = Duration::from_millis(50);
const QUIET_LOOKS: u32 = 5;
/// No tick for this long: the engine is stuck or paused. Long, because the first one follows 341,000 placeholders.
const NO_TICK: Duration = Duration::from_secs(45 * 60);

struct Args {
    items: usize,
    settle: usize,
    ticks: usize,
    dir: Option<PathBuf>,
    refused: bool,
    generate_only: bool,
    clean: Option<PathBuf>,
}

const USAGE: &str = "usage: big_library [--items N] [--settle N] [--ticks N] [--dir NEW_FOLDER] [--no-refused-names] \
                     [--generate-only] | --clean FOLDER_OF_A_KILLED_RUN";

fn args() -> Result<Args, Failure> {
    let mut args = Args {
        items: 341_000,
        settle: 8,
        ticks: 10,
        dir: None,
        refused: true,
        generate_only: false,
        clean: None,
    };
    let mut given = std::env::args().skip(1);
    while let Some(arg) = given.next() {
        let mut value = || given.next().ok_or(USAGE);
        match arg.as_str() {
            "--items" => args.items = value()?.parse()?,
            "--settle" => args.settle = value()?.parse()?,
            "--ticks" => args.ticks = value()?.parse()?,
            "--dir" => args.dir = Some(std::path::absolute(value()?)?),
            "--no-refused-names" => args.refused = false,
            "--clean" => args.clean = Some(std::path::absolute(value()?)?),
            "--generate-only" => args.generate_only = true,
            _ => return Err(USAGE.into()),
        }
    }
    if args.items < 1_000 || args.ticks == 0 || args.settle == 0 {
        return Err("--items is at least 1000, --settle and --ticks at least 1".into());
    }
    if args.generate_only && args.dir.is_none() {
        return Err("--generate-only needs --dir".into());
    }
    Ok(args)
}

fn state_db(dir: &Path) -> PathBuf {
    state_paths::state_db_path_from_state_dir(&TEST.state_dir_in(&dir.join("local")))
}

fn sync_root(dir: &Path) -> PathBuf {
    dir.join("sync")
}

fn main() -> std::process::ExitCode {
    let result = args().and_then(|args| match &args.clean {
        Some(dir) => clean(dir),
        None if args.generate_only => generate(&args),
        None => run(&args),
    });
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("big_library: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn generate(args: &Args) -> Result<(), Failure> {
    let dir = args.dir.as_deref().ok_or(USAGE)?;
    let began = Instant::now();
    let shape = Shape::of(args.items, args.refused);
    library::write(&state_db(dir), &sync_root(dir), &shape)?;
    println!(
        "LIBRARY items={} folders={} files={} on_this_pc={} {} made_in_s={:.0}",
        args.items,
        shape.folders,
        shape.files,
        shape.local,
        library::describe(&state_db(dir))?,
        began.elapsed().as_secs_f64()
    );
    Ok(())
}

/// A file in every run's folder: `--clean` removes no folder without it.
const MARK: &str = "made-by-big-library";

/// The name of a run: the last part of its folder.
#[cfg(windows)]
fn run_name(dir: &Path) -> String {
    dir.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// Removes what a killed run left: its registration, its folder and (Windows) its registry key.
fn clean(dir: &Path) -> Result<(), Failure> {
    if !dir.join(MARK).is_file() {
        return Err("that is not the folder of a run".into());
    }
    drop(Scratch(dir.to_path_buf()));
    #[cfg(windows)]
    own_registry::remove(&run_name(dir));
    if dir.exists() {
        Err("part of the folder is still there".into())
    } else {
        Ok(())
    }
}

/// The folder of this run, removed when it ends, however it ends (not when the process is killed).
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            let root = sync_root(&self.0);
            if let Err(error) = beebeeb_engine::windows_cf::unregister_shell_sync_root(&TEST, &root) {
                eprintln!("big_library: the Explorer entry is still there: {error}");
            }
            if let Err(error) = beebeeb_engine::windows_cf::unregister_sync_root(&TEST, &root) {
                eprintln!("big_library: the folder is still registered: {error}");
            }
        }
        // The settings sandbox the test build makes beside the program (`test_sandbox`).
        if let Ok(me) = std::env::current_exe() {
            let _ = std::fs::remove_dir_all(me.with_file_name(format!("beebeeb-unit-{}", std::process::id())));
        }
        match std::fs::remove_dir_all(&self.0) {
            Ok(()) => println!("CLEAN the folder of this run is gone"),
            Err(error) => eprintln!("big_library: could not remove the folder of this run: {error}"),
        }
    }
}

/// When a tick began (its first request came in) and what the process had used by then.
type TickStarts = Arc<Mutex<Vec<(Instant, Reading)>>>;
type Routes = Arc<Mutex<BTreeMap<String, usize>>>;

/// The account's own server, with no changes, that notes each tick's start and counts the routes.
fn no_changes(account: Arc<FakeAccount>, starts: TickStarts, routes: Routes) -> Handler {
    // The check of the folder digests (after 15 minutes) would compare this library with the fake's empty tree.
    account.digests_as_old_server(true);
    let own = account_handler(account);
    Arc::new(move |request| {
        let route = request.route();
        if route == TICK_ROUTE {
            starts
                .lock()
                .expect("tick starts")
                .push((Instant::now(), meter::read()));
        }
        // One line for all sessions: the id in the path is new in every run.
        let named = if route.ends_with("/heartbeat") {
            "POST heartbeat".into()
        } else {
            route.clone()
        };
        *routes.lock().expect("routes").entry(named).or_default() += 1;
        if route == PUSH_ROUTE {
            // An unreadable manifest: the push of the search index (about 1,000 uploads at this size) stops there and
            // is tried again after a growing pause; a tick with such a try is printed and not measured. The index itself is built and compared on every tick as always.
            return Reply::bytes(200, b"not a manifest".to_vec());
        }
        own(request)
    })
}

/// A request only an engine that is not idle makes.
fn is_work(route: &str) -> bool {
    let sends = !route.starts_with("GET ");
    let allowed = [
        "/auth/",
        "/opaque/",
        "/clients/devices",
        "/clients/sessions",
        " heartbeat",
    ];
    (sends && !allowed.iter().any(|a| route.contains(a)))
        || route.contains("/sync/snapshot")
        || route.contains("/chunks/")
        || route.contains("/content")
        || route.starts_with("GET /api/v1/files")
}

fn run(args: &Args) -> Result<(), Failure> {
    if let Some(why) = TEST.refusal_on(std::env::consts::OS) {
        return Err(why.into());
    }
    // Windows makes at most 512 of the local files its own per tick; those ticks must not be measured.
    let making = Shape::of(args.items, args.refused).local.div_ceil(512) + 1;
    if cfg!(windows) && args.settle < making {
        return Err(format!("--settle must be at least {making} for this many items").into());
    }
    let me = std::env::current_exe()?;
    // Next to the program: on the build machines that is the target folder, on a disk with room.
    let dir = match &args.dir {
        Some(dir) => dir.clone(),
        None => me
            .parent()
            .ok_or("the program has a folder")?
            .join(format!("bl-{}", std::process::id())),
    };
    if dir.exists() {
        return Err("--dir names a folder that is there already; it would be removed at the end".into());
    }
    std::fs::create_dir_all(&dir)?;
    // Declared first, so it is dropped after `scratch`: the engine's classes are written and removed in this key.
    #[cfg(windows)]
    let _own_registry;
    let scratch = Scratch(dir.clone());
    std::fs::write(dir.join(MARK), "")?;
    #[cfg(windows)]
    {
        _own_registry = own_registry::OwnRegistry::new(&run_name(&dir))?;
    }
    // The engine's socket has one fixed name in this folder, and an installed test app has the same one: this run gets
    // a folder of its own, a short one (a socket's path has 108 characters).
    #[cfg(unix)]
    let sockets = tempfile::Builder::new().prefix("bl-").tempdir()?;
    #[cfg(unix)]
    // SAFETY: no other thread runs yet.
    unsafe {
        std::env::set_var("XDG_RUNTIME_DIR", sockets.path());
    }

    // Another process makes the library, so its memory is not in this one's peak.
    let mut make = std::process::Command::new(&me);
    make.arg("--generate-only")
        .arg("--items")
        .arg(args.items.to_string())
        .arg("--dir")
        .arg(&dir);
    if !args.refused {
        make.arg("--no-refused-names");
    }
    if !make.status()?.success() {
        return Err("the library was not made".into());
    }
    let before = library::counts(&state_db(&dir))?;

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(LOGGED)),
        )
        .with_ansi(false)
        .with_writer(|| Log)
        .init();

    let (account, _phrase) = FakeAccount::register(EMAIL, PASSWORD, TEST_PHRASE);
    let account = Arc::new(account);
    // The account's user id is new in every process, so the owner is written here and not by the generator.
    StateDb::open(state_db(&dir))?.set_owner(&Identity::new(Some(&account.user_id), Some(&account.email)))?;
    let token = account.session_token.clone();
    let (starts, routes) = (TickStarts::default(), Routes::default());
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let fake = FakeApi::start_on(listener, no_changes(account, starts.clone(), routes.clone()))?;

    state_paths::init_from_app_local_data_dir(&TEST, &dir.join("local"))?;
    let (host, messages) = ChannelHost::new(|| {});
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    meter::forget_peak();
    let base = meter::read();
    println!(
        "START engine off: private_mb={} handles={}",
        mb(base.private_bytes),
        base.handles
    );
    let started = Instant::now();
    let runner = {
        let _on = runtime.enter();
        EngineRunner::spawn(
            &TEST,
            host,
            fake.base.clone(),
            sync_root(&dir),
            Zeroizing::new(token),
            Zeroizing::new([7; 32]),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AuthHealth::default()),
            ResumeTicket::default(),
        )
    };

    let measured = watch(args, &starts, &routes, &messages, &runner, started);
    let stopped = runtime.block_on(runner.abort());
    drop(runtime);
    #[cfg(unix)]
    drop(sockets);
    let measured = measured?;

    let after = library::counts(&state_db(&dir))?;
    let routes = routes.lock().expect("routes").clone();
    println!("REQUESTS {routes:?}");
    println!("ROWS {after:?}");
    summary(args, &measured);
    drop(fake);
    drop(scratch);
    let work: Vec<&String> = routes.keys().filter(|route| is_work(route)).collect();
    if before != after || !work.is_empty() {
        return Err(format!("NOT IDLE: rows before {before:?}, after {after:?}, requests {work:?}").into());
    }
    if !matches!(stopped, AbortOutcome::Stopped) {
        return Err(format!("the engine did not end cleanly: {stopped:?}").into());
    }
    if measured.iter().any(|tick| tick.check_ms.is_none()) {
        return Err("a measured tick has no finished check: the engine did not reach the server".into());
    }
    if NO_JOURNAL.load(Ordering::Relaxed) {
        return Err(
            "this disk has no change journal: every tick was a full walk, which a person's PC does not do".into(),
        );
    }
    println!("IDLE no row changed, nothing was sent or fetched");
    Ok(())
}

/// One tick and the 30 s that belong to it: everything the process used until the next tick began.
struct Tick {
    /// From the tick's first request to "the check is done" (the status the window shows).
    /// `None`: no check ended before the next tick.
    check_ms: Option<u64>,
    /// From the tick's first request until the process went quiet: with the search index, which comes after the check.
    work_ms: u64,
    used: Reading,
    /// The highest memory since the settling ticks ended.
    peak_bytes: u64,
}

fn mb(bytes: u64) -> u64 {
    bytes / 1_048_576
}

/// When, after `from`, the process went quiet: the last busy look before [`QUIET_LOOKS`] quiet ones. `None`: never.
fn quiet_after(from: Instant, looks: &[(Instant, bool)]) -> Option<Instant> {
    let (mut busy_at, mut quiet) = (from, 0);
    for (at, busy) in looks.iter().filter(|(at, _)| *at > from) {
        (busy_at, quiet) = if *busy { (*at, 0) } else { (busy_at, quiet + 1) };
        if quiet == QUIET_LOOKS {
            return Some(busy_at);
        }
    }
    None
}

fn watch(
    args: &Args,
    starts: &TickStarts,
    routes: &Routes,
    messages: &std::sync::mpsc::Receiver<HostMessage>,
    runner: &EngineRunner,
    started: Instant,
) -> Result<Vec<Tick>, Failure> {
    let mut ticks = Vec::new();
    let mut last_check = None;
    let mut from = None::<(Instant, Reading)>;
    let mut index = 0usize;
    // Since the current tick began: when a check was done, and whether the process was busy at each look.
    let (mut checks, mut looks) = (Vec::<Instant>::new(), Vec::<(Instant, bool)>::new());
    let pushes = || {
        routes
            .lock()
            .expect("routes")
            .get(PUSH_ROUTE)
            .copied()
            .unwrap_or_default()
    };
    let (mut pushed, mut passed) = (0, 0);
    let (mut looked, mut cpu, mut peak) = (Instant::now(), meter::cpu_ms(), 0u64);
    loop {
        match messages.recv_timeout((looked + LOOK).saturating_duration_since(Instant::now())) {
            Ok(HostMessage::Event(EngineEvent::Status(status))) => {
                let ok_at = status.status.last_tick_ok_at;
                if ok_at.is_some() && ok_at != last_check {
                    last_check = ok_at;
                    checks.push(Instant::now());
                }
            }
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err("the engine ended by itself".into()),
        }
        let now = Instant::now();
        if now - looked < LOOK {
            continue;
        }
        let used = meter::cpu_ms();
        // Busy: at least half a core since the last look (Windows counts CPU in steps of about 16 ms).
        looks.push((now, (used - cpu) * 2 >= (now - looked).as_millis() as u64));
        (looked, cpu) = (now, used);
        // Linux keeps the peak itself, and reading it here would count as the engine's reads.
        if cfg!(windows) {
            peak = peak.max(meter::peak_now());
        }

        let Some(next) = starts.lock().expect("tick starts").get(index).copied() else {
            if !runner.is_running() {
                return Err("the engine ended by itself".into());
            }
            if from.map_or(started, |(at, _)| at).elapsed() > NO_TICK {
                return Err("no tick came: is the engine paused or stuck?".into());
            }
            continue;
        };
        if let Some((at, had)) = from {
            let check = checks.iter().copied().find(|check| *check >= at && *check < next.0);
            // Never quiet before the next tick: it worked all the time in between.
            let quiet = quiet_after(check.unwrap_or(at), &looks).unwrap_or(next.0);
            let ms = |end: Instant| (end - at).as_millis() as u64;
            peak = peak.max(meter::peak_now());
            let (push, passes) = (pushes(), FULL_PASSES.load(Ordering::Relaxed));
            let (tried_push, full_passes) = (push > pushed, passes - passed);
            (pushed, passed) = (push, passes);
            let note = match (index <= args.settle, tried_push) {
                (true, _) => " settling",
                (false, true) => " not_measured(search_push)",
                (false, false) => "",
            };
            let tick = Tick {
                check_ms: check.map(ms),
                work_ms: ms(quiet),
                used: Reading {
                    read_calls: next.1.read_calls - had.read_calls,
                    read_bytes: next.1.read_bytes - had.read_bytes,
                    cpu_ms: next.1.cpu_ms - had.cpu_ms,
                    ..next.1
                },
                peak_bytes: peak,
            };
            println!(
                "tick={index}{note} every_s={:.1} check_ms={} work_ms={} cpu_ms={} read_calls={} read_mb={:.1} private_mb={} peak_mb={} handles={} full_passes={full_passes}",
                (next.0 - at).as_secs_f64(),
                tick.check_ms.map_or("none".into(), |ms| ms.to_string()),
                tick.work_ms,
                tick.used.cpu_ms,
                tick.used.read_calls,
                tick.used.read_bytes as f64 / 1_048_576.0,
                mb(tick.used.private_bytes),
                mb(tick.peak_bytes),
                tick.used.handles,
            );
            if index == args.settle {
                println!("SETTLED startup_peak_mb={}", mb(peak));
                meter::forget_peak();
                peak = 0;
            }
            if note.is_empty() {
                ticks.push(tick);
            }
        } else {
            println!("FIRST TICK {:.1} s after the start", (next.0 - started).as_secs_f64());
        }
        if ticks.len() == args.ticks {
            return Ok(ticks);
        }
        checks.retain(|check| *check >= next.0);
        looks.retain(|(at, _)| *at >= next.0);
        from = Some(next);
        index += 1;
    }
}

fn middle(ticks: &[Tick], of: impl Fn(&Tick) -> u64) -> u64 {
    let mut all: Vec<u64> = ticks.iter().map(of).collect();
    all.sort_unstable();
    all[all.len() / 2]
}

fn summary(args: &Args, ticks: &[Tick]) {
    let (first, last) = (&ticks[0].used, &ticks[ticks.len() - 1].used);
    let cpu: u64 = ticks.iter().map(|t| t.used.cpu_ms).sum();
    println!(
        "RESULT os={} items={} ticks={} middle_check_ms={} middle_work_ms={} middle_cpu_ms={} most_cpu_ms={} cpu_s={:.1} \
         middle_read_calls={} middle_read_mb={:.1} private_mb={} idle_peak_mb={} handles={} handles_grew={:+} private_grew_mb={:+}",
        std::env::consts::OS,
        args.items,
        ticks.len(),
        middle(ticks, |t| t.check_ms.unwrap_or(0)),
        middle(ticks, |t| t.work_ms),
        middle(ticks, |t| t.used.cpu_ms),
        ticks.iter().map(|t| t.used.cpu_ms).max().unwrap_or(0),
        cpu as f64 / 1000.0,
        middle(ticks, |t| t.used.read_calls),
        middle(ticks, |t| t.used.read_bytes) as f64 / 1_048_576.0,
        mb(last.private_bytes),
        mb(ticks[ticks.len() - 1].peak_bytes),
        last.handles,
        last.handles as i64 - first.handles as i64,
        mb(last.private_bytes) as i64 - mb(first.private_bytes) as i64,
    );
}
