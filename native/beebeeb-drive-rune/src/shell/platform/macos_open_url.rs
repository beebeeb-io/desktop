//! Opens a web address (or a `mailto:` draft) in the default app on a Mac through `NSWorkspace openURL`. Sandbox-safe: no
//! child `open`, no `osascript`, no path registry (the Finder-location opener `macos_fp::open` is for files and
//! cannot open a web address, which is why Settings' web rows did nothing). The address is one `NSURL`, never a command
//! line. Only `https://`, `mailto:` and `x-apple.systempreferences:` open; `http://`, `file:` and the rest are refused. Logs a refusal in words,
//! never the address.

/// The seam: what the opener asks of the system. The real one is `NSWorkspace`; a test counts the asks.
pub(crate) trait Workspace {
    /// `true`: the system took the address to open it.
    fn open(&self, url: &str) -> bool;
}

/// `NSWorkspace.sharedWorkspace.openURL`.
#[allow(dead_code)] // no caller yet in every build; kept with its tests
pub(crate) struct NsWorkspace;

impl Workspace for NsWorkspace {
    fn open(&self, url: &str) -> bool {
        use objc2_app_kit::NSWorkspace;
        use objc2_foundation::{NSString, NSURL};
        let Some(url) = NSURL::URLWithString(&NSString::from_str(url)) else {
            return false;
        };
        #[allow(deprecated)]
        NSWorkspace::sharedWorkspace().openURL(&url)
    }
}

/// Whether the macOS opener takes this address: the schemes `signin::is_allowed_address` allows that mean something
/// on a Mac: `https://` (with a host), `mailto:` and `x-apple.systempreferences:` (System Settings: the Finder,
/// Notifications and Open at login rows). `http://` and `ms-settings:` stay refused here: no web page of the app
/// is plain `http`, and `ms-settings:` is Windows'.
pub(crate) fn is_openable(url: &str) -> bool {
    match url.strip_prefix("https://") {
        Some(rest) => !rest.is_empty() && !rest.starts_with('/'),
        None => {
            url.starts_with("mailto:")
                || url
                    .strip_prefix("x-apple.systempreferences:")
                    .is_some_and(|rest| !rest.is_empty())
        }
    }
}

/// Opens `url` through `workspace`. `Err(())`: refused or not opened (said in words in the log).
pub(crate) fn open_with(workspace: &dyn Workspace, url: &str) -> Result<(), ()> {
    if !is_openable(url) {
        crate::shell::host::log("web page: the address is not one the Mac opener takes");
        return Err(());
    }
    if workspace.open(url) {
        Ok(())
    } else {
        crate::shell::host::log("web page: macOS refused to open the address in the browser");
        Err(())
    }
}

/// Opens `url` in the default browser (or mail app).
#[allow(dead_code)] // no caller yet in every build; kept with its tests
pub(crate) fn open_url(url: &str) -> Result<(), ()> {
    open_with(&NsWorkspace, url)
}

#[cfg(test)]
thread_local! {
    /// The files `reveal_file` was asked to show on this thread (tests only: a test build shows nothing).
    pub(crate) static REVEALED: std::cell::RefCell<Vec<std::path::PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Shows an ordinary local file (one the app itself wrote, not a File Provider item) in Finder, selected, through
/// `NSWorkspace activateFileViewerSelectingURLs:`: one `NSURL`, never a child process. `false`: no usable path.
pub(crate) fn reveal_file(path: &std::path::Path) -> bool {
    use objc2_foundation::{NSString, NSURL};
    let Some(text) = path.to_str() else { return false };
    let url = NSURL::fileURLWithPath(&NSString::from_str(text));
    #[cfg(test)]
    {
        let _ = url;
        REVEALED.with(|r| r.borrow_mut().push(path.to_path_buf()));
    }
    #[cfg(not(test))]
    {
        use objc2_app_kit::NSWorkspace;
        use objc2_foundation::NSArray;
        NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&[url]));
    }
    true
}

#[cfg(test)]
thread_local! {
    /// The folders `open_folder` was asked to open on this thread (tests only: a test build opens nothing).
    pub(crate) static FOLDERS: std::cell::RefCell<Vec<std::path::PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Opens an ordinary local folder (one of the app's own, not a File Provider item) in Finder through
/// `NSWorkspace openURL:` with a file URL: never a child process. `false`: no usable path, or the system refused.
pub(crate) fn open_folder(path: &std::path::Path) -> bool {
    use objc2_foundation::{NSString, NSURL};
    let Some(text) = path.to_str() else { return false };
    let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(text), true);
    #[cfg(test)]
    {
        let _ = url;
        FOLDERS.with(|f| f.borrow_mut().push(path.to_path_buf()));
        true
    }
    #[cfg(not(test))]
    {
        use objc2_app_kit::NSWorkspace;
        #[allow(deprecated)]
        NSWorkspace::sharedWorkspace().openURL(&url)
    }
}

#[cfg(test)]
#[path = "macos_open_url_tests.rs"]
mod tests;
