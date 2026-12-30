//! The "local file list was rebuilt" notice (144c): the engine says it once (`take_rebuilt_notice`), the Files
//! window shows it as a calm banner with Dismiss, and once dismissed it does not come back, also not in a new window
//! over the same engine (a restart: the engine has said it already).

use super::protected::{poll, REBUILT_WORDS};
use crate::frames::files::source::{
    Account, ActionError, Change, Counts, Details, FilesSource, NoEngine, StorageSplit,
};
use crate::frames::files::tests::{click, find, runtime_of, settle};
use crate::source::DriveItem;
use crate::State;
use rune::Runtime;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

type R = Result<(), ActionError>;

/// The engine's flag: set once, taken once.
type Flag = Arc<Mutex<bool>>;

struct Says(Flag);

#[rustfmt::skip]
impl FilesSource for Says {
    fn counts(&self) -> Option<Counts> { None }
    fn account(&self) -> Option<Account> { None }
    fn storage_split(&self) -> Option<StorageSplit> { None }
    fn sync_state(&self) -> Option<String> { None }
    fn details(&self, item: &DriveItem, folder: &str) -> Details { NoEngine.details(item, folder) }
    fn changed_label(&self, _: &DriveItem) -> Option<String> { None }
    fn can_add(&self, _: Option<&str>) -> bool { true }
    fn sort_of(&self, _: Option<&str>) -> Option<crate::frames::files::Sort> { None }
    fn set_sort(&mut self, _: Option<&str>, _: crate::frames::files::Sort) {}
    fn trash(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn restore(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn duplicate(&mut self, _: &[DriveItem], _: &[&str]) -> R { Ok(()) }
    fn keep_offline(&mut self, _: &[DriveItem], _: bool) -> R { Ok(()) }
    fn copy_link(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn open(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn show_in_file_explorer(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn upload(&mut self, _: Option<&str>, _: &[PathBuf]) -> R { Ok(()) }
    fn new_folder(&mut self, _: Option<&str>, _: &str) -> R { Ok(()) }
    fn rename(&mut self, _: &DriveItem, _: &str) -> R { Ok(()) }
    fn move_to(&mut self, _: &[DriveItem], _: Option<&str>) -> R { Ok(()) }
    fn free_up_space(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn open_in_file_explorer(&mut self, _: Option<&str>) -> R { Ok(()) }
    fn changes(&mut self) -> Vec<Change> { Vec::new() }
    fn wake_after(&mut self, _: Duration) {}
    fn take_rebuilt_notice(&mut self) -> Option<String> { std::mem::take(&mut *(self.0).lock().unwrap()).then(|| "x".to_string()) }
}

fn window(flag: &Flag) -> Runtime<State> {
    let mut state = crate::init();
    state.actions.source = Box::new(Says(flag.clone()));
    let mut rt = runtime_of(state);
    frame(&mut rt);
    rt
}

fn frame(rt: &mut Runtime<State>) {
    rt.update(|s, _| {
        poll(s);
    });
    settle(rt);
}

#[test]
fn rebuilt_notice_shows_once_and_dismissed_stays_gone_across_restart() {
    let flag: Flag = Arc::new(Mutex::new(true));
    let mut rt = window(&flag);
    assert!(find(&rt, "banner").is_some(), "the notice is shown");
    assert_eq!(
        REBUILT_WORDS,
        concat!(
            "Beebeeb rebuilt its list of your files on ",
            beebeeb_engine::device_word!(),
            ". Nothing was lost; your files are on the server."
        )
    );
    click(&mut rt, "banner-dismiss");
    frame(&mut rt);
    assert!(find(&rt, "banner").is_none(), "dismissed: gone");
    frame(&mut rt);
    assert!(find(&rt, "banner").is_none(), "it does not come back");
    let rt = window(&flag);
    assert!(find(&rt, "banner").is_none(), "a restart: the engine said it already");
}

/// W327: the rebuilt-list notice ends with the account (a sign-out, another account), while a lock of the same
/// account keeps it. The new-app words (from 0.8.x) are about the app and stay until they were dismissed.
#[test]
fn the_rebuilt_list_notice_ends_with_the_account_and_a_new_app_notice_stays() {
    use super::protected::NEW_APP_WORDS;
    use crate::frames::files::reset::end_session;

    let mut s = crate::init();
    s.actions.protected.rebuilt = Some(REBUILT_WORDS.to_string());
    end_session(&mut s, false);
    assert_eq!(
        s.actions.protected.rebuilt.as_deref(),
        Some(REBUILT_WORDS),
        "a lock of the same account keeps it"
    );
    end_session(&mut s, true);
    assert_eq!(s.actions.protected.rebuilt, None, "a sign-out drops it");

    let mut s = crate::init();
    s.actions.protected.show_new_app_notice();
    end_session(&mut s, true);
    assert_eq!(
        s.actions.protected.rebuilt.as_deref(),
        Some(NEW_APP_WORDS),
        "the new-app words stay over a sign-out and another account"
    );
    s.actions.protected.dismiss_rebuilt();
    end_session(&mut s, true);
    assert_eq!(s.actions.protected.rebuilt, None, "dismissed stays gone");
}
