//! What Shared shows and what it can do: a small trait with the board's samples as its fixture.

use beebeeb_engine::app::shares_api::{OnlyYours, ShareRefused, Shared};
use super::parts::table::{Extra, Kind, Row, Thumb};
use crate::ui::file_list::PcState;
use zeroize::Zeroizing;

/// Someone wants to share something with the person (DW-0501's card).
#[derive(Clone, Debug, PartialEq)]
pub struct Invitation {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    /// "Lotte de Wit wants to share this folder"
    pub from_line: String,
    /// The row it becomes once accepted.
    pub row: Row,
}

/// A person on a share: initials and the board's avatar hue.
#[derive(Clone, Debug, PartialEq)]
pub struct Person {
    pub initials: String,
    pub hue: char,
}

/// Something the person shares with people (DW-0502, "With people").
#[derive(Clone, Debug, PartialEq)]
pub struct PeopleShare {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    /// The people, as People with access lists them.
    pub names: String,
    pub people: Vec<Person>,
    /// Not accepted yet.
    pub pending: bool,
    /// How much it holds, in words ("212 items"), when the source knows: People with access
    /// says it under the name (DW-0511).
    pub contents: Option<String>,
}

/// What a person may do with a share (DW-0512's switch, DW-0514's).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    View,
    Edit,
}

impl Access {
    /// The board's words: "Can view", "Can edit".
    pub fn words(self) -> &'static str {
        match self {
            Access::View => "Can view",
            Access::Edit => "Can edit",
        }
    }
}

/// The pronoun a sentence about a person uses (DW-0512b: "goes from his list"). Beebeeb does
/// not ask anyone for one: a person the engine lists is `They`; only the board's sample people
/// carry the board's own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pronoun {
    He,
    She,
    #[default]
    They,
}

impl Pronoun {
    /// "his", "her", "their".
    pub fn possessive(self) -> &'static str {
        match self {
            Pronoun::He => "his",
            Pronoun::She => "her",
            Pronoun::They => "their",
        }
    }
    /// "he", "she", "they".
    pub fn subject(self) -> &'static str {
        match self {
            Pronoun::He => "he",
            Pronoun::She => "she",
            Pronoun::They => "they",
        }
    }
    /// "him", "her", "them".
    pub fn object(self) -> &'static str {
        match self {
            Pronoun::He => "him",
            Pronoun::She => "her",
            Pronoun::They => "them",
        }
    }
}

/// One person on a share with people (DW-0511's rows, DW-0512's dialog).
#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    pub id: String,
    pub name: String,
    pub initials: String,
    /// The board's avatar hue (`.kit-avatar.hue-*`).
    pub hue: char,
    pub email: String,
    /// `None`: the owner, who can do everything.
    pub access: Option<Access>,
    /// The person using this app.
    pub you: bool,
    /// Invited and not signed up or accepted yet ("Invited, waiting").
    pub invited: bool,
    /// The person compared safety numbers with them. Only ever read here: nothing in this
    /// window computes or compares a safety number.
    pub compared: bool,
    pub pronoun: Pronoun,
}

impl Member {
    /// The name a sentence uses: the first word of the name ("Jonas").
    pub fn first_name(&self) -> &str {
        self.name.split_whitespace().next().unwrap_or(&self.name)
    }

    /// The row's second line (DW-0511): "You · Owner", "Can edit", "Can view · Invited, waiting".
    pub fn line(&self) -> String {
        let role = match (self.access, self.you) {
            (None, true) => "You \u{00B7} Owner".to_string(),
            (None, false) => "Owner".to_string(),
            (Some(access), _) => access.words().to_string(),
        };
        if self.invited {
            format!("{role} \u{00B7} Invited, waiting")
        } else {
            role
        }
    }
}

/// A link the person made (DW-0502, "Links").
#[derive(Clone, Debug, PartialEq)]
pub struct LinkShare {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    /// "Expires in 12 days", "Expired 3 Oct"
    pub line: String,
    pub expired: bool,
    pub has_password: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestState {
    Open,
    Closed,
    Expired,
}

/// A file request (DW-0503).
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub id: String,
    pub title: String,
    pub line: String,
    pub state: RequestState,
}

/// How far a source that answers late has got (the view draws each). A source that answers at once is `Ready`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Loaded {
    /// The lists are here (empty ones too).
    #[default]
    Ready,
    /// The first answer is on its way.
    Loading,
    /// Beebeeb could not be reached, and nothing was read.
    Offline,
    /// Beebeeb answered with an error, and nothing was read.
    Failed,
    /// Beebeeb no longer accepts this session.
    SessionEnded,
    /// No session in memory: signed out, or locked.
    SignedOut,
}

/// Something the view says once, over the lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    /// The control needs something this version does not have yet. Nothing was changed.
    NotAvailable,
    /// Beebeeb refused or could not be reached: the change was not made.
    ChangeRefused,
    /// A change to an item's people or links reached some of them only.
    ChangedPartly,
    /// Some of the people were taken off an item, not all of them.
    PeopleChangedPartly,
    /// Newer lists could not be read; what is shown may be out of date.
    RefreshFailed,
    /// Decline met an invitation that had been accepted already.
    AlreadyAccepted,
    /// "Remove from my list" met a file request that is still open.
    RequestStillOpen,
    /// Show in File Explorer met an item that is not kept on this PC.
    NotOnThisPc,
    /// View files met a request that has no folder of its own.
    NoFolder,
    /// An invitation did not end well after its dialog was closed: the words the dialog has for it.
    NotInvited(&'static str),
}

/// How an invitation sent with [`SharedSource::start_invite`] ended (DW-0514).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InviteResult {
    /// The invitation went out: they show as invited until they accept.
    Sent,
    /// They had a key: the item was shared with them at once.
    HasAccess,
    /// They accepted; the approval is still to come.
    WaitingForApproval,
    /// Their key is not the one the person compared safety numbers against: nothing was shared.
    KeyChanged,
    /// Nothing was shared, in the words to show.
    Refused(&'static str),
}

impl InviteResult {
    /// Whether the invitation reached Beebeeb: the dialog closes on these and only on these.
    pub fn sent(self) -> bool {
        matches!(self, Self::Sent | Self::HasAccess | Self::WaitingForApproval)
    }
}

/// What a person pressed in the safety-number dialogs (DW-0513, DW-0515), for the source to run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SafetyAsk {
    /// Work the number out.
    Number,
    /// "They match": the local mark.
    Matches,
    /// "They don't match": the local mark.
    Differs,
    /// "Share anyway" on a changed key: only ever started by that button.
    Anyway,
}

/// Where one person's safety call stands. The number is twelve groups of five digits: nothing else of a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SafetyState {
    Idle,
    /// Asked, not answered.
    Asking(SafetyAsk),
    Number(Vec<String>),
    /// The mark was written; `number` is the one compared.
    Marked { matched: bool, number: Vec<String> },
    /// "Share anyway" shared with them.
    Shared,
    /// "Share anyway" on a folder: the refused invite was withdrawn, nothing is shared.
    Withdrawn,
    /// Nothing was done, in the words to show.
    Refused(&'static str),
}

/// One change to a live link (DW-0511's Change expiry, Password).
#[derive(Clone, PartialEq)]
pub enum LinkEdit {
    /// Hours from now; `None` = never.
    Expiry(Option<u32>),
    /// `None` = remove the password.
    Password(Option<Zeroizing<String>>),
}

impl std::fmt::Debug for LinkEdit {
    /// Never names a password.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LinkEdit::Expiry(hours) => f.debug_tuple("Expiry").field(hours).finish(),
            LinkEdit::Password(Some(_)) => f.write_str("Password(set)"),
            LinkEdit::Password(None) => f.write_str("Password(remove)"),
        }
    }
}

/// What a new file request asks for (DW-0504).
#[derive(Clone, Debug, PartialEq)]
pub struct RequestForm {
    pub title: String,
    pub note: String,
    pub target_folder: Option<String>,
    pub max_files: Option<u32>,
    pub max_total_bytes: Option<u64>,
    pub expires_in_hours: Option<u32>,
}

/// What a row of Shared is, for the item behind it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowTarget {
    Item { id: String, is_folder: bool },
    Folder(String),
}

/// What [`SharedSource::pump`] took in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pumped {
    /// Something the view draws changed.
    pub changed: bool,
    /// A read or a change is still on its way: poll again.
    pub busy: bool,
    pub notice: Option<Notice>,
}

pub trait SharedSource {
    /// The last read found no way to Beebeeb and none is out: `refresh` reads again once it was reached
    /// (`shell::ask_again`). Only for lists someone looked at.
    fn unreached(&self) -> bool {
        false
    }
    /// `false`: nothing answers yet (`Unwired`), and the view draws the shell's "not built yet"
    /// frame instead of a section of sample values.
    fn wired(&self) -> bool {
        true
    }
    /// A number that changes whenever the answer's rows change; `None`: the source cannot say, so the view never
    /// holds a copy of its rows (a sample or a stub that changes under it).
    fn rev(&self) -> Option<u64> {
        None
    }
    /// "Try again" on a view that failed: read the list now, even if the last answer is not old.
    fn retry(&mut self) {
        self.opened();
    }
    fn invitations(&self) -> Vec<Invitation>;
    /// Shared with the person, newest first.
    fn with_me(&self) -> Vec<Row>;
    fn people_shares(&self) -> Vec<PeopleShare>;
    fn links(&self) -> Vec<LinkShare>;
    fn requests(&self) -> Vec<Request>;
    /// Accept an invitation: it joins `with_me`. `false`: no such invitation.
    fn accept(&mut self, id: &str) -> bool;
    /// Decline an invitation: it goes, and the sender sees that it was declined.
    fn decline(&mut self, id: &str) -> bool;
    /// Keep something shared with the person on this PC.
    fn keep_offline(&mut self, id: &str) -> bool;
    /// End a share with people or a link, straight away.
    fn stop_sharing(&mut self, id: &str) -> bool;
    /// Close a file request: no new uploads, what arrived stays.
    fn close_request(&mut self, id: &str) -> bool;
    /// Take a closed or expired request out of the list.
    fn remove_request(&mut self, id: &str) -> bool;
    /// The link row's link to the clipboard. The default answers "Not available yet" (`false`).
    fn copy_row_link(&mut self, _id: &str) -> bool {
        false
    }
    /// Change a live link's expiry or password. Default: not available.
    fn change_link(&mut self, _share_id: &str, _change: LinkEdit) -> bool {
        false
    }
    /// Change an open request's expiry (`None` = never). Default: not available.
    fn change_request_expiry(&mut self, _id: &str, _hours: Option<u32>) -> bool {
        false
    }
    /// Leave a share someone made with the person. Default: not available.
    fn leave(&mut self, _id: &str) -> bool {
        false
    }
    /// Whether Leave is offered for a row of "Shared with me": `false` where Beebeeb cannot do it yet.
    fn can_leave(&self, _id: &str) -> bool {
        true
    }
    /// Whether a link row's Copy link is offered: `false` where there is no link to copy again.
    fn can_copy_link(&self, _id: &str) -> bool {
        true
    }
    /// Whether a link row's Change expiry and Password are offered.
    fn can_change_link(&self, _id: &str) -> bool {
        true
    }
    /// Whether an open request's Change expiry is offered.
    fn can_change_request_expiry(&self) -> bool {
        true
    }
    /// Ask for the account's top-level folders, for New request.
    fn ask_folders(&mut self) {}
    /// The folders asked for last, once they are here: (id, name).
    fn take_folders(&mut self) -> Option<Vec<(String, String)>> {
        None
    }
    /// Make a file request. Default: not available.
    fn create_request(&mut self, _form: RequestForm) -> bool {
        false
    }
    /// A link a source made (a new request's) for the clipboard: only the window's `Tx` can put it there. Taken once.
    fn take_link(&mut self) -> Option<crate::frames::files::link::LinkText> {
        None
    }
    /// The item behind a row, when the source knows.
    fn target_of(&self, _id: &str) -> Option<RowTarget> {
        None
    }
    /// The shared folders with items only the person can open yet, as last read for this session.
    fn only_yours(&self) -> &[OnlyYours] {
        &[]
    }
    /// Whether the item `id` is shared by itself: with people, or by a link that still opens. `None`: not known. Rows
    /// ask while they are drawn, so it only looks at what the source holds.
    fn shared_by_itself(&self, id: &str) -> Option<bool> {
        Some(self.people_shares().iter().any(|share| share.id == id))
    }
    /// The same of one folder: what the window People lists.
    fn only_yours_of(&self, root_id: &str) -> Option<OnlyYours> {
        self.only_yours().iter().find(|folder| folder.root_id == root_id).cloned()
    }
    /// Read [`Self::only_yours`] again; one that is out already is followed by another. `false`: nothing to read with.
    fn only_yours_read(&mut self) -> bool {
        false
    }
    /// A check finished: read [`Self::only_yours`] again when something may have changed.
    fn only_yours_check(&mut self) {
        self.only_yours_read();
    }
    /// How many of those reads ended, good or failed; 0: none yet. One that was out when another was asked for is not
    /// counted: the next number is always a read begun after the last ask.
    fn only_yours_rev(&self) -> u64 {
        0
    }
    /// A read is on its way.
    fn only_yours_reading(&self) -> bool {
        false
    }
    /// The last read failed: the list is the one before it.
    fn only_yours_failed(&self) -> bool {
        false
    }
    /// A number that changes whenever [`Self::only_yours`] does; `None`: the source cannot say, so nothing worked out from
    /// it is kept.
    fn only_yours_mark(&self) -> Option<u64> {
        None
    }
    /// Share exactly these items of the folder `root_id`, as the question showed it (`shown`). Answered through
    /// [`Self::take_shared_answer`]. `false`: nothing was started.
    fn share_these(&mut self, _root_id: &str, _item_ids: &[String], _shown: &OnlyYours) -> bool {
        false
    }
    /// "Not now" to these items of the folder `root_id`.
    fn only_yours_not_now(&mut self, _root_id: &str, _item_ids: &[String]) -> bool {
        false
    }
    /// The answer to the last [`Self::share_these`], with its folder and [`Self::only_yours_rev`] when it came in.
    fn take_shared_answer(&mut self) -> Option<(String, Result<Shared, ShareRefused>, u64)> {
        None
    }
    /// The people of a share with people, the owner first (DW-0511). Empty: no such share.
    fn members(&self, share: &str) -> Vec<Member>;
    /// What one person may do with a share, changed at once (DW-0512). `false`: no such
    /// person on that share, or the owner.
    fn set_access(&mut self, share: &str, person: &str, access: Access) -> bool;
    /// A change of this person's access (or their removal) is on its way, or was made and the lists were not read again
    /// yet: the access they show is the one before it.
    fn access_changing(&self, _person: &str) -> bool {
        false
    }
    /// The last change of this person did not end well. Stays until their next change, or until the lists were read
    /// again by hand ([`Self::retry`]).
    fn access_failed(&self, _person: &str) -> bool {
        false
    }
    /// Of a change that failed ([`Self::access_failed`]): a part of it was made.
    fn access_failed_partly(&self, _person: &str) -> bool {
        false
    }
    /// Take one person off a share (DW-0512b): nothing new opens for them and the share goes
    /// from their list; copies they saved stay with them. `false`: no such person, or the owner.
    fn remove_access(&mut self, share: &str, person: &str) -> bool;
    /// Send an invitation to `email` for the share `share` (an item's id: also one not shared with anyone yet), with
    /// the access Beebeeb gives a new invitation. Answered later, through [`Self::invite_answer`]. `false`: refused
    /// at once (nothing typed, one for this share already on its way, or nothing to send it with); nothing was sent.
    fn start_invite(&mut self, _share: &str, _email: &str) -> bool {
        false
    }
    /// The next answer to a [`Self::start_invite`], with its share. Only answers of the session and account the
    /// invitation was sent under: any other is dropped before it gets here.
    fn invite_answer(&mut self) -> Option<(String, InviteResult)> {
        None
    }
    /// How far the lists have got. A source that answers at once is always `Ready`.
    fn loaded(&self) -> Loaded {
        Loaded::Ready
    }
    /// The Shared section opened: read the lists if they are missing or old.
    fn opened(&mut self) {}
    /// A sync check finished: what this PC knows of the account may have changed. `shown`: the lists are on the screen. A
    /// source that reads late reads lists that are not here yet once, those on the screen again, and the others now and
    /// then when someone looked at them in this session, or while there are items only the person can open yet
    /// ([`Self::shared_by_itself`]); otherwise the next opening reads.
    fn refresh(&mut self, _shown: bool) {}
    /// Take in what arrived since the last call (the window's poll).
    fn pump(&mut self) -> Pumped {
        Pumped::default()
    }
    /// The session or the account changed: drop every name, address and count at once.
    fn forget(&mut self) {}

    /// Whether this source works out safety numbers: `false`, the dialogs only record what was pressed.
    fn safety_wired(&self) -> bool {
        false
    }
    /// Run `ask` for the person `person` of `share`, once at a time per person; answered through
    /// [`Self::safety_state`] after a pump. `false`: nothing was started.
    fn safety_start(&mut self, _share: &str, _person: &str, _ask: SafetyAsk) -> bool {
        false
    }
    fn safety_state(&self, _share: &str, _person: &str) -> SafetyState {
        SafetyState::Idle
    }
    /// Forget what a person's last call ended in (a new comparison starts clean).
    fn safety_clear(&mut self, _share: &str, _person: &str) {}
    /// The person whose key stopped the last invitation to `share`: People warns over them.
    fn key_changed_person(&self, _share: &str) -> Option<String> {
        None
    }
}

/// The board's sample (DW-0501, DW-0502, DW-0503), or nothing at all (DW-0508, DW-0509, DW-0510).
#[derive(Default)]
pub struct BoardShared {
    invitations: Vec<Invitation>,
    with_me: Vec<Row>,
    people: Vec<PeopleShare>,
    /// The people of each share with people, by the share's id (DW-0511).
    members: Vec<(String, Vec<Member>)>,
    links: Vec<LinkShare>,
    requests: Vec<Request>,
    /// The answers to invitations sent, in order (the board answers at once).
    invite_answers: std::collections::VecDeque<(String, InviteResult)>,
    /// Files only the person can open yet, for the scenes of the window People.
    only_yours: Vec<OnlyYours>,
    /// A test's stand-in for an engine that works safety numbers out (never made by a build).
    #[cfg(test)]
    pub(crate) safety: Option<std::collections::HashMap<(String, String), SafetyState>>,
}

fn from(id: &str, name: &str, kind: Kind, date: &str, size: &str, who: (&str, &str, char), pc: PcState) -> Row {
    Row {
        id: id.into(),
        name: name.into(),
        kind,
        date: date.into(),
        size: size.into(),
        extra: Extra::Person {
            initials: who.0.into(),
            name: who.1.into(),
            hue: who.2,
        },
        pc: Some(pc),
        newer_not_opened: false,
        bytes: None,
        at: None,
    }
}

/// What the question before sharing asked the sample for: (what, folder, items).
#[cfg(test)]
type Asked = Vec<(&'static str, String, Vec<String>)>;
#[cfg(test)]
thread_local! {
    pub(crate) static ONLY_YOURS_ASKED: std::cell::RefCell<Asked> = const { std::cell::RefCell::new(Vec::new()) };
}

impl BoardShared {
    /// The sample, with these files only the person can open yet.
    pub fn with_only_yours(only_yours: Vec<OnlyYours>) -> Self {
        BoardShared {
            only_yours,
            ..Self::new()
        }
    }

    /// A test's link to another kind of item (the board's links are all to files).
    #[cfg(test)]
    pub(crate) fn set_link_kind(&mut self, id: &str, kind: Kind) {
        for link in self.links.iter_mut().filter(|l| l.id == id) {
            link.kind = kind;
        }
    }

    /// Share with someone by their email address (DW-0514); they show as invited until they
    /// accept. `false`: no such share, or they are on it already. The board's own: the engine path is
    /// `start_invite`.
    fn invite(&mut self, share: &str, email: &str, access: Access) -> bool {
        let email = email.trim();
        let Some(people) = self.people_of(share) else {
            return false;
        };
        if email.is_empty() || people.iter().any(|m| m.email.eq_ignore_ascii_case(email)) {
            return false;
        }
        people.push(Member {
            // Its own kind of id: never one of a member's (`m-…`), and one address is invited once.
            id: format!("invite-{}", email.to_ascii_lowercase()),
            name: email.to_string(),
            initials: initial_of(email),
            hue: 'e',
            email: email.to_string(),
            access: Some(access),
            you: false,
            invited: true,
            compared: false,
            pronoun: Pronoun::They,
        });
        self.sync_row(share);
        true
    }
    pub fn new() -> Self {
        let person = |initials: &str, hue: char| Person {
            initials: initials.into(),
            hue,
        };
        let share = |id: &str, name: &str, kind, names: &str, people, pending, contents: Option<&str>| PeopleShare {
            id: id.into(),
            name: name.into(),
            kind,
            names: names.into(),
            people,
            pending,
            contents: contents.map(Into::into),
        };
        // DW-0511 draws the people of Lisbon trip; the other shares' people are the ones their
        // rows name (DW-0502), with the access an invitation starts with (DW-0514: Can view).
        let member = |id: &str, name: &str, initials: &str, hue: char, email: &str, access: Option<Access>| Member {
            id: id.into(),
            name: name.into(),
            initials: initials.into(),
            hue,
            email: email.into(),
            access,
            you: access.is_none(),
            invited: false,
            compared: false,
            pronoun: Pronoun::They,
        };
        let anna = || member("m-anna", "Anna Visser", "AV", 'a', "anna@northwind.studio", None);
        let link = |id: &str, name: &str, kind, line: &str, expired| LinkShare {
            id: id.into(),
            name: name.into(),
            kind,
            line: line.into(),
            expired,
            has_password: line.ends_with("with password"),
        };
        let request = |id: &str, title: &str, line: &str, state| Request {
            id: id.into(),
            title: title.into(),
            line: line.into(),
            state,
        };
        BoardShared {
            only_yours: Vec::new(),
            invitations: vec![Invitation {
                id: "inv-autumn-shoot".into(),
                name: "Autumn shoot".into(),
                kind: Kind::Folder,
                from_line: "Lotte de Wit wants to share this folder".into(),
                // The board shows this invitation only as a card; once accepted it lists like the others,
                // with what the card says: the name and who shares it.
                row: Row {
                    id: "s-autumn-shoot".into(),
                    name: "Autumn shoot".into(),
                    kind: Kind::Folder,
                    date: String::new(),
                    size: String::new(),
                    extra: Extra::Person {
                        initials: "LW".into(),
                        name: "Lotte de Wit".into(),
                        hue: 'd',
                    },
                    pc: Some(PcState::OnlineOnly),
                    newer_not_opened: false,
                    bytes: None,
                    at: None,
                },
            }],
            with_me: vec![
                from(
                    "s-studio-assets",
                    "Studio assets",
                    Kind::Folder,
                    "30 Oct 2026",
                    "34 items",
                    ("JM", "Jonas Meier", 'c'),
                    PcState::OnlineOnly,
                ),
                from(
                    "s-brand-review",
                    "Brand review.pdf",
                    Kind::Document,
                    "27 Oct 2026",
                    "2.4 MB",
                    ("PS", "Priya Shah", 'c'),
                    PcState::Downloaded,
                ),
                from(
                    "s-harbourlight",
                    "Harbourlight shoot",
                    Kind::Folder,
                    "19 Oct 2026",
                    "118 items",
                    ("MJ", "Mara Jansen", 'e'),
                    PcState::OnlineOnly,
                ),
                from(
                    "s-rates-2026",
                    "Rates 2026.xlsx",
                    Kind::Sheet,
                    "12 Oct 2026",
                    "62 KB",
                    ("TL", "Tobias Lang", 'd'),
                    PcState::OnlineOnly,
                ),
            ],
            people: vec![
                share(
                    "p-lisbon",
                    "Lisbon trip",
                    Kind::Folder,
                    "Jonas Meier, Mia de Vries",
                    vec![person("JM", 'c'), person("MD", 'a')],
                    false,
                    Some("212 items"),
                ),
                share(
                    "p-invoices",
                    "Invoices 2026",
                    Kind::Folder,
                    "Priya Shah",
                    vec![person("PS", 'c')],
                    false,
                    None,
                ),
                share(
                    "p-contract",
                    "Contract draft.pdf",
                    Kind::Document,
                    "Sam Okafor",
                    vec![person("SO", 'b')],
                    true,
                    None,
                ),
            ],
            members: vec![
                (
                    "p-lisbon".into(),
                    vec![
                        anna(),
                        // The board's sentences about Jonas say "his" (DW-0512b).
                        Member {
                            pronoun: Pronoun::He,
                            ..member(
                                "m-jonas",
                                "Jonas Meier",
                                "JM",
                                'c',
                                "jonas@northwind.studio",
                                Some(Access::Edit),
                            )
                        },
                        Member {
                            invited: true,
                            ..member(
                                "m-mia",
                                "Mia de Vries",
                                "MD",
                                'a',
                                "mia@northwind.studio",
                                Some(Access::View),
                            )
                        },
                    ],
                ),
                (
                    "p-invoices".into(),
                    vec![
                        anna(),
                        member(
                            "m-priya",
                            "Priya Shah",
                            "PS",
                            'c',
                            "priya@northwind.studio",
                            Some(Access::View),
                        ),
                    ],
                ),
                (
                    "p-contract".into(),
                    vec![
                        anna(),
                        Member {
                            invited: true,
                            ..member(
                                "m-sam",
                                "Sam Okafor",
                                "SO",
                                'b',
                                "sam@northwind.studio",
                                Some(Access::View),
                            )
                        },
                    ],
                ),
            ],
            links: vec![
                link("l-budget", "Budget 2026.xlsx", Kind::Sheet, "Expires in 12 days", false),
                link(
                    "l-harbour",
                    "Harbour.heic",
                    Kind::Photo(Some(Thumb::BoardDusk)),
                    "Expires in 27 days, with password",
                    false,
                ),
                link("l-quote", "Quote 2025.pdf", Kind::Document, "Expired 3 Oct", true),
            ],
            requests: vec![
                request(
                    "r-contracts",
                    "Signed contracts",
                    "3 files \u{00B7} Into Documents",
                    RequestState::Open,
                ),
                request(
                    "r-selects",
                    "Shoot selects",
                    "12 of 50 files \u{00B7} Expires 14 Nov",
                    RequestState::Open,
                ),
                request(
                    "r-invoices",
                    "Invoices for Q3",
                    "5 files \u{00B7} Into Invoices 2026",
                    RequestState::Closed,
                ),
                request(
                    "r-logos",
                    "Logo files",
                    "No files \u{00B7} Expired 3 Oct",
                    RequestState::Expired,
                ),
            ],
            invite_answers: Default::default(),
            #[cfg(test)]
            safety: None,
        }
    }

    /// An account nobody has shared with and that shares nothing.
    pub fn empty() -> Self {
        BoardShared::default()
    }

    fn people_of(&mut self, share: &str) -> Option<&mut Vec<Member>> {
        self.members
            .iter_mut()
            .find(|(id, _)| id == share)
            .map(|(_, people)| people)
    }

    /// The share's row in By me names its people as People with access lists them.
    fn sync_row(&mut self, share: &str) {
        let others: Vec<Member> = self.members(share).into_iter().filter(|m| m.access.is_some()).collect();
        if let Some(row) = self.people.iter_mut().find(|p| p.id == share) {
            row.names = others.iter().map(|m| m.name.as_str()).collect::<Vec<_>>().join(", ");
            row.people = others
                .iter()
                .map(|m| Person {
                    initials: m.initials.clone(),
                    hue: m.hue,
                })
                .collect();
        }
    }
}

/// The initial an invited address shows until its person has a name: its first letter.
fn initial_of(email: &str) -> String {
    email
        .chars()
        .find(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase().to_string())
        .unwrap_or_default()
}

impl SharedSource for BoardShared {
    fn only_yours(&self) -> &[OnlyYours] {
        &self.only_yours
    }
    fn share_these(&mut self, _root_id: &str, _item_ids: &[String], _shown: &OnlyYours) -> bool {
        #[cfg(test)]
        ONLY_YOURS_ASKED.with_borrow_mut(|asked| asked.push(("share", _root_id.to_string(), _item_ids.to_vec())));
        true
    }
    fn only_yours_not_now(&mut self, _root_id: &str, _item_ids: &[String]) -> bool {
        #[cfg(test)]
        ONLY_YOURS_ASKED.with_borrow_mut(|asked| asked.push(("not now", _root_id.to_string(), _item_ids.to_vec())));
        true
    }
    fn invitations(&self) -> Vec<Invitation> {
        self.invitations.clone()
    }
    fn with_me(&self) -> Vec<Row> {
        self.with_me.clone()
    }
    fn people_shares(&self) -> Vec<PeopleShare> {
        self.people.clone()
    }
    fn links(&self) -> Vec<LinkShare> {
        self.links.clone()
    }
    fn requests(&self) -> Vec<Request> {
        self.requests.clone()
    }
    fn accept(&mut self, id: &str) -> bool {
        let Some(at) = self.invitations.iter().position(|i| i.id == id) else {
            return false;
        };
        let invitation = self.invitations.remove(at);
        self.with_me.insert(0, invitation.row);
        true
    }
    fn decline(&mut self, id: &str) -> bool {
        let before = self.invitations.len();
        self.invitations.retain(|i| i.id != id);
        self.invitations.len() != before
    }
    fn keep_offline(&mut self, id: &str) -> bool {
        match self.with_me.iter_mut().find(|r| r.id == id) {
            Some(row) => {
                row.pc = Some(PcState::AvailableOffline);
                true
            }
            None => false,
        }
    }
    fn stop_sharing(&mut self, id: &str) -> bool {
        let before = self.people.len() + self.links.len();
        self.people.retain(|p| p.id != id);
        self.links.retain(|l| l.id != id);
        self.people.len() + self.links.len() != before
    }
    fn close_request(&mut self, id: &str) -> bool {
        match self
            .requests
            .iter_mut()
            .find(|r| r.id == id && r.state == RequestState::Open)
        {
            Some(request) => {
                request.state = RequestState::Closed;
                true
            }
            None => false,
        }
    }
    fn remove_request(&mut self, id: &str) -> bool {
        let before = self.requests.len();
        self.requests.retain(|r| r.id != id || r.state == RequestState::Open);
        self.requests.len() != before
    }
    fn members(&self, share: &str) -> Vec<Member> {
        self.members
            .iter()
            .find(|(id, _)| id == share)
            .map(|(_, people)| people.clone())
            .unwrap_or_default()
    }
    fn set_access(&mut self, share: &str, person: &str, access: Access) -> bool {
        let Some(people) = self.people_of(share) else {
            return false;
        };
        match people.iter_mut().find(|m| m.id == person && m.access.is_some()) {
            Some(m) => {
                m.access = Some(access);
                true
            }
            None => false,
        }
    }
    fn remove_access(&mut self, share: &str, person: &str) -> bool {
        let Some(people) = self.people_of(share) else {
            return false;
        };
        let before = people.len();
        // The owner is never removed.
        people.retain(|m| m.id != person || m.access.is_none());
        let gone = people.len() != before;
        if gone {
            self.sync_row(share);
        }
        gone
    }
    /// The board's invitation: the address joins the share at once, with the access a new invitation gets
    /// (Can view), and the answer waits for the next poll.
    fn start_invite(&mut self, share: &str, email: &str) -> bool {
        if !self.invite(share, email, Access::View) {
            return false;
        }
        self.invite_answers.push_back((share.to_string(), InviteResult::Sent));
        true
    }
    fn invite_answer(&mut self) -> Option<(String, InviteResult)> {
        self.invite_answers.pop_front()
    }
    #[cfg(test)]
    fn safety_wired(&self) -> bool {
        self.safety.is_some()
    }
    /// Test double: answers at once with invented digits.
    #[cfg(test)]
    fn safety_start(&mut self, share: &str, person: &str, ask: SafetyAsk) -> bool {
        let key = (share.to_string(), person.to_string());
        let Some(map) = self.safety.as_mut() else {
            return false;
        };
        let held = match map.get(&key) {
            Some(SafetyState::Number(n)) => n.clone(),
            _ => Vec::new(),
        };
        let next = match ask {
            SafetyAsk::Number => SafetyState::Number((1..=12).map(|i| format!("{:05}", i * 111)).collect()),
            SafetyAsk::Matches => SafetyState::Marked { matched: true, number: held },
            SafetyAsk::Differs => SafetyState::Marked { matched: false, number: held },
            SafetyAsk::Anyway => SafetyState::Shared,
        };
        map.insert(key, next);
        if ask == SafetyAsk::Matches
            && let Some(m) = self.people_of(share).and_then(|p| p.iter_mut().find(|m| m.id == person))
        {
            m.compared = true;
        }
        true
    }
    #[cfg(test)]
    fn safety_state(&self, share: &str, person: &str) -> SafetyState {
        self.safety
            .as_ref()
            .and_then(|m| m.get(&(share.to_string(), person.to_string())).cloned())
            .unwrap_or(SafetyState::Idle)
    }
    #[cfg(test)]
    fn safety_clear(&mut self, share: &str, person: &str) {
        if let Some(m) = self.safety.as_mut() {
            m.remove(&(share.to_string(), person.to_string()));
        }
    }
}
