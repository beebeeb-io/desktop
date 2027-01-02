//! The app's side.

use std::ffi::CString;
use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use objc2_foundation::NSBundle;

use super::requirement;
use super::xpc::{
    ACCEPTED, ANSWER, ARCHIVE, Connection, Dictionary, Raw, SIGNATURE, VERSION, xpc_connection_create,
    xpc_connection_resume, xpc_connection_send_message_with_reply, xpc_connection_set_event_handler,
    xpc_connection_set_peer_code_signing_requirement,
};
use crate::{Accepted, MacRefusal, Request, SERVICE_SUFFIX};

/// Copying, checking and unpacking takes seconds; a check may ask Apple over the network.
const ANSWER_BOUND: Duration = Duration::from_secs(300);

/// Asks the service in this app's bundle to install an update. Blocks until it is checked (never call it on the main
/// thread).
///
/// After `Ok` the app has to quit, within [`crate::finish::QUIT_BOUND`]: only then is it replaced and started again.
/// After `Err` nothing changed, and nothing will.
pub fn install(request: Request) -> Result<Accepted, MacRefusal> {
    let unavailable = MacRefusal::ServiceUnavailable;
    let app = NSBundle::mainBundle()
        .bundleIdentifier()
        .ok_or(unavailable)?
        .to_string();
    let service = format!("{app}{SERVICE_SUFFIX}");
    let connection = connect(&service).ok_or(unavailable)?;

    let message = Dictionary::new().ok_or(unavailable)?;
    message.set_file(ARCHIVE, &request.archive);
    message
        .set(SIGNATURE, &request.signature)
        .ok_or(MacRefusal::BadSignature)?;
    message.set(VERSION, &request.version).ok_or(MacRefusal::BadSignature)?;

    let (answered, answer) = mpsc::channel();
    let handler = RcBlock::new(move |reply: Raw| {
        // SAFETY: the object the system hands a reply handler, alive for this call.
        let text = unsafe { Dictionary::message(reply) }.and_then(|reply| reply.text(ANSWER));
        let _ = answered.send(text);
    });
    // SAFETY: a resumed connection, a dictionary and a block the call copies; a null queue is the system's own.
    unsafe {
        xpc_connection_send_message_with_reply(connection.raw(), message.raw(), std::ptr::null_mut(), &handler);
    }
    match answer.recv_timeout(ANSWER_BOUND).ok().flatten().as_deref() {
        Some(ACCEPTED) => Ok(Accepted {
            version: request.version,
        }),
        Some(code) => Err(MacRefusal::from_code(code).unwrap_or(unavailable)),
        None => Err(unavailable),
    }
}

fn connect(service: &str) -> Option<Connection> {
    let requirement = requirement(service)?;
    let name = CString::new(service).ok()?;
    let nothing = RcBlock::new(|_: Raw| {});
    // SAFETY: terminated strings and a block, all copied by the calls; the connection is new, gets its handler and its
    // requirement before it is resumed, and is owned by the value returned.
    unsafe {
        let connection = xpc_connection_create(name.as_ptr(), std::ptr::null_mut());
        if connection.is_null() {
            return None;
        }
        xpc_connection_set_event_handler(connection, &nothing);
        let checked = xpc_connection_set_peer_code_signing_requirement(connection, requirement.as_ptr()) == 0;
        xpc_connection_resume(connection);
        let connection = Connection::owned(connection);
        checked.then_some(connection)
    }
}
