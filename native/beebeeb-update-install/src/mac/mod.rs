//! The parts only a Mac has: the messages between the app and its service, the finisher, and starting an app.
#![allow(unsafe_code)]

pub mod client;
mod host;
mod service;
mod xpc;

pub use service::serve;

use std::ffi::CString;

use crate::sys::note;

/// Code signed by our team under this identifier: what both ends of the connection ask of the other. The system checks
/// it for every message, against the process that sent it.
fn requirement(identifier: &str) -> Option<CString> {
    let team = crate::TEAM_ID;
    CString::new(format!(
        "anchor apple generic and certificate leaf[subject.OU] = \"{team}\" and identifier \"{identifier}\""
    ))
    .ok()
}
