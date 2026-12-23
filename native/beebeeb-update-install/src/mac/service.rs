//! The service's side: answers its own app, prepares the update, and hands the rest to the finisher.

use std::ffi::OsStr;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use block2::RcBlock;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSDictionary, NSString, NSURL};

use super::host::{Exit, MacHost};
use super::xpc::{
    ACCEPTED, ANSWER, ARCHIVE, Dictionary, Raw, SIGNATURE, VERSION, xpc_connection_cancel, xpc_connection_get_pid,
    xpc_connection_resume, xpc_connection_send_message, xpc_connection_set_event_handler,
    xpc_connection_set_peer_code_signing_requirement, xpc_dictionary_get_remote_connection, xpc_main,
    xpc_transaction_begin, xpc_transaction_end,
};
use super::{note, requirement};
use crate::finish::{Plan, finish};
use crate::stage::{Installed, enclosing_app, prepare};
use crate::{Check, MacRefusal, Request, is_version};

/// The one argument the finisher is started with; what to do comes over its standard input.
const FINISH: &str = "--finish";
/// What the finisher says once it watches the app.
const READY: &str = "ready";

struct Service {
    app: PathBuf,
    /// The app's identifier: whose calls are answered.
    identifier: String,
    check: Box<dyn Check>,
}

static SERVICE: OnceLock<Service> = OnceLock::new();
/// One update at a time, until its finisher is done.
static BUSY: AtomicBool = AtomicBool::new(false);

/// The service's `main`. `check` decides whether an update may be trusted; every update goes through it.
pub fn serve(check: impl Check + 'static) -> ! {
    let exe = std::env::current_exe().and_then(|exe| exe.canonicalize()).ok();
    let Some((app, identifier)) = exe.as_deref().and_then(enclosing_app) else {
        eprintln!("beebeeb-update-install is a service of the Mac app");
        std::process::exit(2);
    };
    let mut arguments = std::env::args_os().skip(1);
    if arguments.next().as_deref() == Some(OsStr::new(FINISH)) && arguments.next().is_none() {
        std::process::exit(finisher(&app, &check));
    }
    let _ = SERVICE.set(Service {
        app,
        identifier,
        check: Box::new(check),
    });
    // SAFETY: a handler that lives as long as the process, which this call takes over.
    unsafe { xpc_main(new_connection) }
}

/// Every new connection: the system lets only our app's messages through, or the connection goes.
unsafe extern "C" fn new_connection(connection: Raw) {
    let gone = Arc::new(AtomicBool::new(false));
    let handler = RcBlock::new(move |event: Raw| {
        // SAFETY: the object the system hands the handler, alive for this call.
        match unsafe { Dictionary::message(event) } {
            Some(message) => answer(message, gone.clone()),
            // No message is an error: the app gave up waiting, or is gone.
            None => gone.store(true, Ordering::SeqCst),
        }
    });
    let requirement = SERVICE.get().and_then(|service| requirement(&service.identifier));
    // SAFETY: `connection` is new: it gets its handler (copied) and its requirement (copied) before it is resumed, as
    // every connection must be. Without a requirement in force it is cancelled before it can bring a message.
    unsafe {
        xpc_connection_set_event_handler(connection, &handler);
        let checked = requirement
            .is_some_and(|text| xpc_connection_set_peer_code_signing_requirement(connection, text.as_ptr()) == 0);
        if !checked {
            note("refused a connection: no signature requirement in force");
            xpc_connection_cancel(connection);
        }
        xpc_connection_resume(connection);
    }
}

/// Handles one message on a thread of its own, with a transaction open so the service is not taken for idle.
/// `gone` says that nobody waits for the answer any more.
fn answer(message: Dictionary, gone: Arc<AtomicBool>) {
    let Some(reply) = message.reply() else { return };
    // SAFETY: takes nothing; ended below.
    unsafe { xpc_transaction_begin() };
    let work = move || {
        let result = install(&message, &gone);
        let text = match &result {
            Ok(_) => ACCEPTED,
            Err(refusal) => refusal.code(),
        };
        note(&format!("update: {text}"));
        let _ = reply.set(ANSWER, text);
        // SAFETY: a live message and the answer made from it, sent on the connection the message came from.
        unsafe { xpc_connection_send_message(xpc_dictionary_get_remote_connection(message.raw()), reply.raw()) };
        if let Ok(mut finisher) = result {
            let _ = finisher.wait();
            BUSY.store(false, Ordering::SeqCst);
        }
        // SAFETY: ends the transaction begun above.
        unsafe { xpc_transaction_end() };
    };
    if std::thread::Builder::new().name("install".into()).spawn(work).is_err() {
        // SAFETY: as above; the message and its answer were dropped with the closure, which the app sees as a refusal.
        unsafe { xpc_transaction_end() };
    }
}

/// The whole of one call. `Ok` is the finisher, watching for the app to quit; [`BUSY`] then stays set until it is done.
fn install(message: &Dictionary, gone: &AtomicBool) -> Result<Child, MacRefusal> {
    if BUSY.swap(true, Ordering::SeqCst) {
        return Err(MacRefusal::ServiceUnavailable);
    }
    let result = (|| {
        let service = SERVICE.get().ok_or(MacRefusal::ServiceUnavailable)?;
        // SAFETY: the connection of a live message.
        let caller = unsafe { xpc_connection_get_pid(xpc_dictionary_get_remote_connection(message.raw())) };
        let request = Request {
            archive: message.file(ARCHIVE).ok_or(MacRefusal::BadArchive)?,
            signature: message.text(SIGNATURE).ok_or(MacRefusal::BadSignature)?,
            version: message.text(VERSION).ok_or(MacRefusal::BadSignature)?,
        };
        let installed = Installed {
            app: service.app.clone(),
            version: installed_version(&service.app).ok_or(MacRefusal::ServiceUnavailable)?,
        };
        let stage = prepare(&installed, &request, service.check.as_ref())?;
        let (folder, unpacked) = stage.names().ok_or(MacRefusal::SwapFailed)?;
        let plan = Plan {
            caller,
            folder: folder.into(),
            unpacked: unpacked.into(),
            from: installed.version,
            to: request.version,
        };
        let mut finisher = start_finisher(&plan, stage.lock()).map_err(|_| MacRefusal::SwapFailed)?;
        if gone.load(Ordering::SeqCst) {
            // An app that was not told of the update must not find itself replaced when it quits some time.
            let _ = finisher.kill();
            let _ = finisher.wait();
            return Err(MacRefusal::ServiceUnavailable);
        }
        stage.hand_over();
        Ok(finisher)
    })();
    if result.is_err() {
        BUSY.store(false, Ordering::SeqCst);
    }
    result
}

fn installed_version(app: &std::path::Path) -> Option<String> {
    info(app, "CFBundleShortVersionString").filter(|version| is_version(version))
}

/// A text from the app's `Info.plist`.
pub(super) fn info(app: &std::path::Path, key: &str) -> Option<String> {
    let plist = NSURL::fileURLWithPath(&NSString::from_str(app.join("Contents/Info.plist").to_str()?));
    // SAFETY: reads a property list; its values are looked at by class only.
    let plist = unsafe { NSDictionary::<NSString, AnyObject>::dictionaryWithContentsOfURL_error(&plist) }.ok()?;
    let text = plist.objectForKey(&NSString::from_str(key))?;
    text.downcast::<NSString>().ok().map(|text| text.to_string())
}

/// Starts this executable again in a session of its own, with the plan, and returns once it watches the app. `lock` is
/// left open in it, so the folder stays locked when this process ends.
fn start_finisher(plan: &Plan, lock: &std::fs::File) -> io::Result<Child> {
    let lock = lock.as_raw_fd();
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg(FINISH)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .current_dir("/");
    // SAFETY: two system calls that are allowed between fork and exec, on a descriptor open for all of this call.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() < 0 || libc::fcntl(lock, libc::F_SETFD, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    let ready = (|| {
        child.stdin.take()?.write_all(plan.encode().as_bytes()).ok()?;
        let mut line = String::new();
        BufReader::new(child.stdout.take()?).read_line(&mut line).ok()?;
        (line.trim_end() == READY).then_some(())
    })();
    if ready.is_none() {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::ErrorKind::Other.into());
    }
    Ok(child)
}

/// The finisher's `main`: only for the service of the same app that started it.
fn finisher(app: &std::path::Path, check: &dyn Check) -> i32 {
    if !started_by_this_executable() {
        return 2;
    }
    let mut text = String::new();
    if io::stdin().take(4096).read_to_string(&mut text).is_err() {
        return 2;
    }
    let Some(plan) = Plan::decode(&text) else { return 2 };
    // Watching before the app is told that it may quit.
    let Ok(exit) = Exit::watch(plan.caller) else { return 2 };
    if writeln!(io::stdout(), "{READY}")
        .and_then(|()| io::stdout().flush())
        .is_err()
    {
        return 2;
    }
    let outcome = finish(app, &plan, &MacHost { exit, check });
    note(&format!("finished: {outcome:?}"));
    0
}

fn started_by_this_executable() -> bool {
    // SAFETY: takes nothing.
    let parent = program(unsafe { libc::getppid() }).and_then(|parent| parent.canonicalize().ok());
    let own = std::env::current_exe().and_then(|exe| exe.canonicalize());
    parent.is_some_and(|parent| own.is_ok_and(|own| parent == own))
}

/// The file a process runs, where that file is now: the system follows it when a folder above it is renamed.
pub(super) fn program(pid: i32) -> Option<PathBuf> {
    let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: a buffer writable for the size given.
    let length = unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    (length > 0).then(|| PathBuf::from(OsStr::from_bytes(&buffer[..length as usize])))
}
