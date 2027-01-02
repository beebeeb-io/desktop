//! The few calls of `<xpc/xpc.h>` this crate uses, and an owner for its objects.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use block2::Block;

pub(super) type Raw = *mut c_void;

unsafe extern "C" {
    static _xpc_type_dictionary: c_void;

    pub(super) fn xpc_main(handler: unsafe extern "C" fn(Raw)) -> !;
    pub(super) fn xpc_transaction_begin();
    pub(super) fn xpc_transaction_end();

    pub(super) fn xpc_connection_create(name: *const c_char, queue: Raw) -> Raw;
    pub(super) fn xpc_connection_set_event_handler(connection: Raw, handler: &Block<dyn Fn(Raw)>);
    /// macOS 12: refuses every message of a peer whose signature does not meet the requirement.
    pub(super) fn xpc_connection_set_peer_code_signing_requirement(
        connection: Raw,
        requirement: *const c_char,
    ) -> c_int;
    pub(super) fn xpc_connection_resume(connection: Raw);
    pub(super) fn xpc_connection_cancel(connection: Raw);
    pub(super) fn xpc_connection_get_pid(connection: Raw) -> c_int;
    pub(super) fn xpc_connection_send_message(connection: Raw, message: Raw);
    pub(super) fn xpc_connection_send_message_with_reply(
        connection: Raw,
        message: Raw,
        queue: Raw,
        handler: &Block<dyn Fn(Raw)>,
    );

    fn xpc_dictionary_create(keys: *const *const c_char, values: *const Raw, count: usize) -> Raw;
    fn xpc_dictionary_create_reply(original: Raw) -> Raw;
    pub(super) fn xpc_dictionary_get_remote_connection(dictionary: Raw) -> Raw;
    fn xpc_dictionary_set_string(dictionary: Raw, key: *const c_char, value: *const c_char);
    fn xpc_dictionary_get_string(dictionary: Raw, key: *const c_char) -> *const c_char;
    fn xpc_dictionary_set_fd(dictionary: Raw, key: *const c_char, fd: c_int);
    fn xpc_dictionary_dup_fd(dictionary: Raw, key: *const c_char) -> c_int;

    fn xpc_get_type(object: Raw) -> *const c_void;
    fn xpc_retain(object: Raw) -> Raw;
    fn xpc_release(object: Raw);
}

/// The keys of the two messages.
pub(super) const ARCHIVE: &CStr = c"archive";
pub(super) const SIGNATURE: &CStr = c"signature";
pub(super) const VERSION: &CStr = c"version";
/// The answer: [`ACCEPTED`], or a refusal's code.
pub(super) const ANSWER: &CStr = c"answer";
pub(super) const ACCEPTED: &str = "accepted";

/// A dictionary this process holds a reference to.
pub(super) struct Dictionary(Raw);

// SAFETY: an XPC object may be used and released from any thread; this value holds one reference to it.
unsafe impl Send for Dictionary {}

impl Dictionary {
    pub(super) fn new() -> Option<Self> {
        // SAFETY: no keys and no values, as the count says.
        Self::owned(unsafe { xpc_dictionary_create(std::ptr::null(), std::ptr::null(), 0) })
    }

    /// Of an event or a reply handler's object: `None` when it is an error instead of a message.
    ///
    /// # Safety
    /// `object` is an XPC object that lives during the call.
    pub(super) unsafe fn message(object: Raw) -> Option<Self> {
        // SAFETY: as the caller promises; the reference taken is released on drop.
        unsafe { (xpc_get_type(object) == &raw const _xpc_type_dictionary).then(|| Self(xpc_retain(object))) }
    }

    /// The message that answers this one; `None` when no answer was asked for.
    pub(super) fn reply(&self) -> Option<Self> {
        // SAFETY: a live dictionary.
        Self::owned(unsafe { xpc_dictionary_create_reply(self.0) })
    }

    fn owned(object: Raw) -> Option<Self> {
        (!object.is_null()).then_some(Self(object))
    }

    pub(super) fn raw(&self) -> Raw {
        self.0
    }

    pub(super) fn set(&self, key: &CStr, value: &str) -> Option<()> {
        let value = CString::new(value).ok()?;
        // SAFETY: a live dictionary and terminated strings, copied by the call.
        unsafe { xpc_dictionary_set_string(self.0, key.as_ptr(), value.as_ptr()) };
        Some(())
    }

    pub(super) fn text(&self, key: &CStr) -> Option<String> {
        // SAFETY: a live dictionary; the string belongs to it and is copied here. Null when absent or no string.
        unsafe {
            let text = xpc_dictionary_get_string(self.0, key.as_ptr());
            if text.is_null() {
                None
            } else {
                CStr::from_ptr(text).to_str().ok().map(str::to_owned)
            }
        }
    }

    pub(super) fn set_file(&self, key: &CStr, file: &File) {
        // SAFETY: a live dictionary and an open descriptor, duplicated by the call.
        unsafe { xpc_dictionary_set_fd(self.0, key.as_ptr(), file.as_raw_fd()) };
    }

    pub(super) fn file(&self, key: &CStr) -> Option<File> {
        // SAFETY: a live dictionary; the descriptor returned is a new one, owned here. Negative when there is none.
        unsafe {
            let fd = xpc_dictionary_dup_fd(self.0, key.as_ptr());
            if fd < 0 {
                return None;
            }
            // Not for the finisher this process starts.
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            Some(File::from(OwnedFd::from_raw_fd(fd)))
        }
    }
}

impl Drop for Dictionary {
    fn drop(&mut self) {
        // SAFETY: the one reference this value holds.
        unsafe { xpc_release(self.0) };
    }
}

/// The app's connection to its service; cancelled when dropped.
pub(super) struct Connection(Raw);

impl Connection {
    /// # Safety
    /// `connection` is a new connection made by `xpc_connection_create`, already resumed.
    pub(super) unsafe fn owned(connection: Raw) -> Self {
        Self(connection)
    }

    pub(super) fn raw(&self) -> Raw {
        self.0
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: a resumed connection, cancelled and released once.
        unsafe {
            xpc_connection_cancel(self.0);
            xpc_release(self.0);
        }
    }
}
