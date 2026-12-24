//! The question about the person's own new files in a folder they share (W17; DW-0520 to DW-0535b).
//!
//! One question per folder and batch, with the words of the board's INDEX. The engine supplies what is in the
//! folder ([`OnlyYours`], from `Engine::files_only_yours`); this file holds what the person chose, which screen
//! shows (the question, sharing, the result, a failure, the list changed, no answer yet) and the words.
//!
//! State lives on `SharedUi`'s fields (`dialogs::Fields::only_yours`); the dialog is `Dialog::OnlyYours`. A scene
//! fills it with the board's sample ([`sample`]); nothing here computes a key or calls the engine.
//!
//! The module is loaded from `dialogs/mod.rs` (`#[path]`), since `frames/shared/mod.rs` is not this piece's file.
//! `FRAMES` holds the scenes by frame id; registering it in `frames::scenes` is a one-line glue that is still open.

use std::collections::{BTreeMap, BTreeSet};

use beebeeb_engine::app::shares_api::{Access, OnlyYours, OnlyYoursItem, Person, WhyNot};

use crate::State;
use crate::frames::shared::Tab;
use crate::frames::shared::dialogs::Dialog;

/// Words fixed by the board's INDEX (never built from a file name or an address).
pub const WHO: &str = "Who gets access";
pub const NOT_NOW: &str = "Not now";
pub const CLOSE: &str = "Close";
#[allow(dead_code)]
pub const TRY_AGAIN: &str = "Try again";
#[allow(dead_code)]
pub const REVIEW: &str = "Review\u{2026}";
pub const LINK_TITLE: &str = "Anyone with the link";
pub const LINK_SUB: &str = "Whoever has the link to this folder, also people you don't know";
pub const ACCESS_VIEW: &str = "Can view";
pub const ACCESS_EDIT: &str = "Can edit";
pub const INVITED: &str = "Invited, waiting";
pub const UPLOADING: &str = "Still uploading. You can share it when that is done.";
pub const FILE_REQUEST: &str = "Sent to you through a file request. It can't be shared here.";
pub const NAME_UNREADABLE: &str = "Beebeeb can't read this file's name, so it can't be shared here.";
pub const CHANGED_PEOPLE: &str = "The list of people has changed";
pub const CHANGED_FILES: &str = "The files have changed";
pub const CHANGED_AGAIN: &str = "Nothing is shared yet. Look at the list again.";
pub const FAIL_OFFLINE: &str = "Not shared: you're offline";
pub const FAIL_DROPPED: &str = "Not shared: the connection dropped";
pub const FAIL_WRONG: &str = "Not shared: something went wrong";
pub const UNANSWERED_TITLE: &str = "We don't know yet if this worked";
pub const UNANSWERED_BODY: &str =
    "The connection dropped while sharing. Beebeeb looks again when you're back online. Your files are safe.";

/// One folder's question and the person's ticks.
#[derive(Clone, Debug, PartialEq)]
pub struct Ask {
    pub shown: OnlyYours,
    /// The item ids ticked (shareable items only). Starts with every shareable item.
    pub chosen: BTreeSet<String>,
    /// Sample details for a scene ("2.4 MB", "Folder \u{00B7} 4 files"); empty for a real answer.
    pub detail: BTreeMap<String, String>,
    /// The person moved these into the folder (the "You moved ..." words).
    pub moved: bool,
    /// Already shared before this round (part shared): (shared, of) for the line at the top.
    pub already: Option<(usize, usize)>,
}

/// Whether `item` lies inside `folder` in the shared folder's tree.
fn inside(folder: &OnlyYoursItem, item: &OnlyYoursItem) -> bool {
    folder.is_folder && item.rel_path.starts_with(&format!("{}/", folder.rel_path))
}

impl Ask {
    /// The question about every shareable item ticked, in path order.
    pub fn all_ticked(mut shown: OnlyYours) -> Self {
        shown.items.sort_by(|a, b| a.rel_path.split('/').cmp(b.rel_path.split('/')));
        let chosen = shown.items.iter().filter(|i| i.can_share.is_ok()).map(|i| i.id.clone()).collect();
        Ask {
            shown,
            chosen,
            detail: BTreeMap::new(),
            moved: false,
            already: None,
        }
    }
    pub fn able(&self) -> Vec<&OnlyYoursItem> {
        self.shown.items.iter().filter(|i| i.can_share.is_ok()).collect()
    }
    pub fn unable(&self) -> Vec<&OnlyYoursItem> {
        self.shown.items.iter().filter(|i| i.can_share.is_err()).collect()
    }
    /// How many listed folders stand above `item` in the list.
    pub fn folders_above(&self, item: &OnlyYoursItem) -> usize {
        self.shown.items.iter().filter(|f| inside(f, item)).count()
    }
    /// Whether a listed, sharable folder above `item` is left out of `chosen`.
    pub fn left_out_above(&self, item: &OnlyYoursItem) -> bool {
        self.shown
            .items
            .iter()
            .any(|f| inside(f, item) && f.can_share.is_ok() && !self.chosen.contains(&f.id))
    }
    pub fn chosen_items(&self) -> Vec<&OnlyYoursItem> {
        self.shown
            .items
            .iter()
            .filter(|i| i.can_share.is_ok() && self.chosen.contains(&i.id) && !self.left_out_above(i))
            .collect()
    }
    pub fn chosen_ids(&self) -> Vec<String> {
        self.chosen_items().into_iter().map(|i| i.id.clone()).collect()
    }
    pub fn chosen_count(&self) -> usize {
        self.chosen_items().len()
    }
    pub fn able_count(&self) -> usize {
        self.able().len()
    }
    pub fn single(&self) -> bool {
        self.shown.items.len() == 1
    }
    pub fn folders(&self) -> usize {
        self.shown.items.iter().filter(|i| i.is_folder).count()
    }
    pub fn files(&self) -> usize {
        self.shown.items.iter().filter(|i| !i.is_folder).count()
    }
    pub fn all_chosen(&self) -> bool {
        self.able().iter().all(|i| self.chosen.contains(&i.id))
    }
    pub fn none_chosen(&self) -> bool {
        self.chosen_count() == 0
    }
    pub fn toggle(&mut self, id: &str) {
        let Some(item) = self.shown.items.iter().find(|i| i.id == id && i.can_share.is_ok()).cloned() else {
            return;
        };
        if self.chosen.remove(id) {
            if item.is_folder {
                let inside_ids: Vec<String> = self
                    .shown
                    .items
                    .iter()
                    .filter(|i| inside(&item, i))
                    .map(|i| i.id.clone())
                    .collect();
                for gone in inside_ids {
                    self.chosen.remove(&gone);
                }
            }
            return;
        }
        if self.left_out_above(&item) {
            return;
        }
        if item.is_folder {
            let inside_ids: Vec<String> = self
                .shown
                .items
                .iter()
                .filter(|i| inside(&item, i) && i.can_share.is_ok())
                .map(|i| i.id.clone())
                .collect();
            self.chosen.extend(inside_ids);
        }
        self.chosen.insert(id.to_string());
    }
    pub fn toggle_all(&mut self) {
        if self.all_chosen() {
            self.chosen.clear();
        } else {
            self.chosen = self.able().into_iter().map(|i| i.id.clone()).collect();
        }
    }
    /// The sample detail of an item, if a scene gave one.
    pub fn detail_of(&self, id: &str) -> Option<&str> {
        self.detail.get(id).map(String::as_str)
    }
}

/// What is above the list (a failure, the list changed, part shared).
#[derive(Clone, Debug, PartialEq)]
pub enum Banner {
    Offline,
    Dropped,
    Failed,
    /// People changed: somebody left (their name, when known).
    Left(Option<String>),
    FilesChanged,
    Part,
}

/// What the dialog shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Screen {
    #[default]
    Ask,
    Busy,
    /// Sharing was sent and no answer came (DW-0529b).
    Unanswered,
    /// The last answer's line (DW-0528's toast words; shown by the shell, kept here for scenes).
    Done(String),
}

/// Rows of "Only you can open" in the People window for one shared folder (filled by the scene or a read).
#[derive(Clone, Debug, PartialEq)]
pub struct PeopleFiles {
    pub root_id: String,
    /// (name, detail) of files not shared yet.
    pub rows: Vec<(String, String)>,
}

/// The question's state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Held {
    pub asks: Vec<Ask>,
    pub at: usize,
    pub screen: Screen,
    pub banner: Option<Banner>,
    pub busy: bool,
    /// Items done of all, while sharing (DW-0527's progress).
    pub progress: Option<(usize, usize)>,
    /// People added since the question opened (DW-0530's "New").
    pub new_people: Vec<String>,
    /// People whose access changed since the question opened ("Changed").
    pub changed_people: Vec<String>,
    /// The People window's "Only you can open" rows, by folder.
    pub people_files: Vec<PeopleFiles>,
}

impl Held {
    pub fn single(shown: OnlyYours) -> Self {
        let mut held = Held::default();
        held.asks.push(Ask::all_ticked(shown));
        held
    }
    pub fn current(&self) -> Option<&Ask> {
        self.asks.get(self.at)
    }
    pub fn current_mut(&mut self) -> Option<&mut Ask> {
        self.asks.get_mut(self.at)
    }
    pub fn many_folders(&self) -> bool {
        self.asks.len() > 1
    }
    pub fn last(&self) -> bool {
        self.at + 1 >= self.asks.len()
    }
    /// Not now: the current folder's items stay as they are and the next folder asks; `true` when none is left.
    pub fn not_now(&mut self) -> bool {
        self.banner = None;
        self.new_people.clear();
        self.changed_people.clear();
        if self.last() {
            Some(())
        } else {
            self.at += 1;
            self.screen = Screen::Ask;
            None
        }
        .is_some()
    }
    pub fn people_files_of(&self, root_id: &str) -> Option<&PeopleFiles> {
        self.people_files.iter().find(|p| p.root_id == root_id)
    }
}

/// Why an item can't be shared, in the board's words.
pub fn why_not(why: &WhyNot) -> String {
    match why {
        WhyNot::Uploading => UPLOADING.to_string(),
        WhyNot::AddedBySomebodyElse(name) => format!("Added by {name}. Only {name} can share it."),
        WhyNot::FileRequest => FILE_REQUEST.to_string(),
        WhyNot::NameUnreadable => NAME_UNREADABLE.to_string(),
    }
}

/// The second line of an item's row: why not when it can't be shared, else its sample detail (if any).
pub fn item_sub(a: &Ask, item: &OnlyYoursItem) -> String {
    match &item.can_share {
        Err(why) => why_not(why),
        Ok(()) => a.detail_of(&item.id).unwrap_or("").to_string(),
    }
}

fn count(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "Share this file?", "Share 5 new files?", "Share this folder and what is in it?".
pub fn title(a: &Ask) -> String {
    if a.single() {
        let item = &a.shown.items[0];
        return if item.is_folder {
            "Share this folder and what is in it?".into()
        } else {
            "Share this file?".into()
        };
    }
    if a.folders() > 0 && a.files() > 0 {
        return "Share these folders and files?".into();
    }
    if a.folders() > 0 {
        return if a.moved {
            format!("Share {} folders?", count(a.able_count()))
        } else {
            format!("Share {} new folders?", count(a.able_count()))
        };
    }
    if a.already.is_some() || a.moved {
        format!("Share {} files?", count(a.able_count()))
    } else {
        format!("Share {} new files?", count(a.able_count()))
    }
}

/// The line under the title: why these items are here, with "Folder 1 of 2 · " before it for several folders.
pub fn why(held: &Held, a: &Ask) -> String {
    let folder = &a.shown.folder_name;
    let single = a.single();
    let sentence = match (a.moved, single) {
        (false, true) => format!("You put it in {folder}, a folder you share."),
        (false, false) => format!("You put them in {folder}, a folder you share."),
        (true, true) => format!("You moved it to {folder}, a folder you share."),
        (true, false) => format!("You moved them to {folder}, a folder you share."),
    };
    if held.many_folders() {
        format!("Folder {} of {} \u{00B7} {sentence}", held.at + 1, held.asks.len())
    } else {
        sentence
    }
}

/// The list's heading.
pub fn heading(a: &Ask) -> &'static str {
    if a.single() {
        if a.shown.items[0].is_folder { "Folder" } else { "File" }
    } else if a.folders() > 0 && a.files() > 0 {
        "Folders and files"
    } else if a.folders() > 0 {
        "Folder"
    } else {
        "Files"
    }
}

/// The total at the right of the list's heading ("3 of 5 chosen", "2 chosen, 2 can't be shared").
pub fn total(a: &Ask) -> Option<String> {
    if a.single() {
        return None;
    }
    let cant = a.unable().len();
    if cant > 0 {
        Some(format!("{} chosen, {cant} can't be shared", a.chosen_count()))
    } else {
        Some(format!("{} of {} chosen", a.chosen_count(), a.shown.items.len()))
    }
}

/// The All row's words; `None` when the board draws no All row (one file, a folder question).
pub fn all_row(a: &Ask) -> Option<String> {
    if a.single() || a.folders() > 0 {
        return None;
    }
    let cant = a.unable().len();
    let able = a.able_count();
    Some(match (cant, able) {
        (0, _) => format!("All {} files", count(a.shown.items.len())),
        (_, 2) => "Both files you can share".into(),
        _ => format!("All {} files you can share", count(able)),
    })
}

/// The line above the buttons (what Not now or leaving some out means).
pub fn caption(a: &Ask) -> String {
    let folder = &a.shown.folder_name;
    let cant = a.unable().len();
    let single = a.single();
    if cant > 0 {
        let one = cant == 1;
        let (verb, them) = if one { ("stays", "it") } else { ("stay", "them") };
        return format!(
            "Not now: the {cant} {} {verb} in {folder} and only you can open {them}. You can share {them} later.",
            if one { "file" } else { "files" }
        );
    }
    let left_out = !a.all_chosen();
    if left_out && !single {
        return format!("What you leave out stays in {folder} and only you can open it. You can share it later.");
    }
    if single {
        return format!("Not now: it stays in {folder} and only you can open it. You can share it later.");
    }
    format!("Not now: they stay in {folder} and only you can open them. You can share them later.")
}

/// The Share button's words ("Share", "Share file", "Share 5 files", "Share 2 folders and 4 files").
pub fn share_words(a: &Ask) -> String {
    if a.none_chosen() {
        return "Share".into();
    }
    if a.single() {
        return if a.shown.items[0].is_folder { "Share folder".into() } else { "Share file".into() };
    }
    let chosen = a.chosen_items();
    let folders = chosen.iter().filter(|i| i.is_folder).count();
    let files = chosen.len() - folders;
    if folders > 0 && files > 0 {
        let f = if folders == 1 { "folder".into() } else { format!("{folders} folders") };
        let g = if files == 1 { "file".into() } else { format!("{files} files") };
        format!("Share {f} and {g}")
    } else if folders > 0 {
        format!("Share {folders} folders")
    } else {
        format!("Share {files} files")
    }
}

/// "1 person", "2 people", "12 people and a link".
pub fn people_count(people: usize, by_link: bool) -> String {
    let base = if people == 1 { "1 person".to_string() } else { format!("{people} people") };
    if by_link {
        format!("{base} and a link")
    } else {
        base
    }
}

pub fn access_words(may: Access) -> &'static str {
    match may {
        Access::View => ACCESS_VIEW,
        Access::Edit => ACCESS_EDIT,
    }
}

/// "5 files shared with Jonas Meier and Mia de Vries" (or "with 12 people", "and anyone with the link").
pub fn shared_line(files: usize, people: &[Person], by_link: bool) -> String {
    let what = if files == 1 { "1 file".to_string() } else { format!("{} files", count(files)) };
    let who = match people.len() {
        0 => String::new(),
        1 => people[0].name_or_email.clone(),
        2 => format!("{} and {}", people[0].name_or_email, people[1].name_or_email),
        n => format!("{n} people"),
    };
    let who = match (who.is_empty(), by_link) {
        (true, true) => "anyone with the link".to_string(),
        (true, false) => "you".to_string(),
        (false, true) => format!("{who} and anyone with the link"),
        (false, false) => who,
    };
    format!("{what} shared with {who}")
}

/// The line after Not now: "Not shared. Only you can open these 3 files." / "... Day 3 plan.pdf.".
#[allow(dead_code)]
pub fn not_shared_line(a: &Ask) -> String {
    if a.single() {
        format!("Not shared. Only you can open {}.", a.shown.items[0].name)
    } else {
        let chosen = a.chosen_count();
        if a.folders() > 0 && a.files() == 0 {
            format!("Not shared. Only you can open these {chosen} folders.")
        } else {
            format!("Not shared. Only you can open these {chosen} files.")
        }
    }
}

/// Under both failures: "Nobody else can open these files. They are safe in Lisbon trip.".
#[allow(dead_code)]
pub fn safe_line(a: &Ask) -> String {
    let folder = &a.shown.folder_name;
    if a.single() && !a.shown.items[0].is_folder {
        format!("Nobody else can open this file. It is safe in {folder}.")
    } else {
        format!("Nobody else can open these files. They are safe in {folder}.")
    }
}

/// Part shared: "1,000 of 1,200 files shared".
pub fn part_line(shared: usize, of: usize) -> String {
    format!("{} of {} files shared", count(shared), count(of))
}

/// Part shared: "The other 200 are not shared. Nobody else can open those. They are safe in Lisbon trip.".
pub fn part_safe(rest: usize, folder: &str) -> String {
    format!(
        "The other {} are not shared. Nobody else can open those. They are safe in {folder}.",
        count(rest)
    )
}

/// The banner's title and body for a screen, if any.
pub fn banner_words(banner: &Banner, by_link: bool, folder: &str, rest: usize) -> (String, String) {
    let _ = by_link;
    match banner {
        Banner::Offline => (FAIL_OFFLINE.into(), String::new()),
        Banner::Dropped => (FAIL_DROPPED.into(), String::new()),
        Banner::Failed => (FAIL_WRONG.into(), String::new()),
        Banner::Left(Some(name)) => (
            format!("{name} no longer has access."),
            CHANGED_AGAIN.into(),
        ),
        Banner::Left(None) => (CHANGED_PEOPLE.into(), CHANGED_AGAIN.into()),
        Banner::FilesChanged => (CHANGED_FILES.into(), CHANGED_AGAIN.into()),
        Banner::Part => (
            part_line(rest, rest),
            part_safe(rest, folder),
        ),
    }
}

/// The words of the button that opens the question from People: "Share these 3 files…" / "Share this file…".
pub fn people_share_words(rows: usize, single_folder: bool) -> String {
    match (rows, single_folder) {
        (1, true) => "Share this folder\u{2026}".into(),
        (1, false) => "Share this file\u{2026}".into(),
        _ => format!("Share these {rows} files\u{2026}"),
    }
}

// ---- scenes (the board's samples; nothing here reads a key or a server) ----

#[allow(dead_code)]
fn person(name: &str, may: Access) -> Person {
    Person {
        name_or_email: name.into(),
        may,
    }
}

fn item(id: &str, name: &str, rel: &str, folder: bool, can: bool) -> OnlyYoursItem {
    OnlyYoursItem {
        id: id.into(),
        name: name.into(),
        rel_path: rel.into(),
        is_folder: folder,
        can_share: if can { Ok(()) } else { Err(WhyNot::NameUnreadable) },
    }
}

fn lisbon(items: Vec<OnlyYoursItem>) -> OnlyYours {
    OnlyYours {
        root_id: "p-lisbon".into(),
        folder_name: "Lisbon trip".into(),
        people: vec![person("Jonas Meier", Access::Edit), person("Mia de Vries", Access::View)],
        by_link: false,
        items,
    }
}

fn five_files() -> Vec<OnlyYoursItem> {
    vec![
        item("f1", "Day 1 plan.pdf", "", false, true),
        item("f2", "Day 2 plan.pdf", "", false, true),
        item("f3", "Day 3 plan.pdf", "", false, true),
        item("f4", "Tickets.pdf", "", false, true),
        item("f5", "Map.png", "", false, true),
    ]
}

fn scene_ask(s: &mut State, held: Held) {
    crate::frames::shared::scenes::dw_0502(s);
    let ui = &mut s.frames.shared;
    ui.fields.access_menu = None;
    ui.dialog = Some(Dialog::OnlyYours);
    ui.fields.only_yours = held;
}

fn sizes(a: &mut Ask) {
    for (id, d) in [("f1", "1.2 MB"), ("f2", "0.8 MB"), ("f3", "2.4 MB"), ("f4", "310 KB"), ("f5", "480 KB")] {
        a.detail.insert(id.into(), d.into());
    }
}

/// DW-0520: one file put in a shared folder.
pub fn dw_0520(s: &mut State) {
    scene_ask(s, Held::single(lisbon(vec![item("f3", "Day 3 plan.pdf", "", false, true)])));
}

/// DW-0520b: one folder put in a shared folder.
pub fn dw_0520b(s: &mut State) {
    scene_ask(s, Held::single(lisbon(vec![item("f6", "Receipts", "", true, true)])));
}

/// DW-0521: five files, three of five chosen.
pub fn dw_0521(s: &mut State) {
    let mut held = Held::single(lisbon(five_files()));
    if let Some(a) = held.current_mut() {
        sizes(a);
        a.chosen.remove("f4");
        a.chosen.remove("f5");
    }
    scene_ask(s, held);
}

/// DW-0521b: five files, all chosen.
pub fn dw_0521b(s: &mut State) {
    let mut held = Held::single(lisbon(five_files()));
    if let Some(a) = held.current_mut() {
        sizes(a);
    }
    scene_ask(s, held);
}

/// DW-0521c: five hundred files, all chosen (the long list scrolls).
pub fn dw_0521c(s: &mut State) {
    let items: Vec<OnlyYoursItem> = (0..500)
        .map(|i| item(&format!("f{i}"), &format!("Day {} plan.pdf", i + 1), "", false, true))
        .collect();
    let mut held = Held::single(lisbon(items));
    if let Some(a) = held.current_mut() {
        a.detail.insert("f0".into(), "2.4 MB".into());
        a.detail.insert("f1".into(), "1.1 MB".into());
    }
    scene_ask(s, held);
}

/// DW-0522: a folder and what is in it.
pub fn dw_0522(s: &mut State) {
    let items = vec![
        item("d1", "Receipts", "Receipts", true, true),
        item("f1", "Ferry.pdf", "Receipts/Ferry.pdf", false, true),
        item("d2", "Hotel", "Hotel", true, true),
        item("f2", "Invoice.pdf", "Hotel/Invoice.pdf", false, true),
        item("f3", "City tax.pdf", "Hotel/City tax.pdf", false, true),
        item("f4", "Museum.pdf", "Museum.pdf", false, true),
    ];
    let mut held = Held::single(lisbon(items));
    if let Some(a) = held.current_mut() {
        a.detail.insert("d1".into(), "Folder \u{00B7} 4 files".into());
        a.detail.insert("d2".into(), "Folder \u{00B7} 2 files".into());
        a.detail.insert("f1".into(), "410 KB".into());
        a.detail.insert("f2".into(), "1.8 MB".into());
        a.detail.insert("f3".into(), "90 KB".into());
        a.detail.insert("f4".into(), "640 KB".into());
    }
    scene_ask(s, held);
}

/// DW-0523: five files moved into a shared folder.
pub fn dw_0523(s: &mut State) {
    let mut held = Held::single(lisbon(five_files()));
    if let Some(a) = held.current_mut() {
        sizes(a);
        a.moved = true;
        a.chosen.remove("f5");
    }
    scene_ask(s, held);
}

/// DW-0523b: folders and files together.
pub fn dw_0523b(s: &mut State) {
    let items = vec![
        item("d1", "Receipts", "Receipts", true, true),
        item("d2", "Hotel", "Hotel", true, true),
        item("f1", "Ferry.pdf", "Receipts/Ferry.pdf", false, true),
        item("f2", "Museum.pdf", "Museum.pdf", false, true),
    ];
    let mut held = Held::single(lisbon(items));
    if let Some(a) = held.current_mut() {
        a.chosen.remove("f2");
    }
    scene_ask(s, held);
}

/// DW-0534: the first of two folders asks.
pub fn dw_0534(s: &mut State) {
    let mut held = Held::single(lisbon(five_files()));
    if let Some(a) = held.current_mut() {
        sizes(a);
    }
    held.asks.push(Ask::all_ticked(OnlyYours {
        root_id: "p-porto".into(),
        folder_name: "Porto".into(),
        people: vec![person("Jonas Meier", Access::Edit)],
        by_link: false,
        items: vec![item("g1", "Tram.pdf", "", false, true)],
    }));
    scene_ask(s, held);
}

/// DW-0535: some files can't be shared (uploading, file request).
pub fn dw_0535(s: &mut State) {
    let items = vec![
        item("f1", "Ferry tickets.pdf", "", false, true),
        item("f2", "Trip budget.xlsx", "", false, true),
        OnlyYoursItem {
            id: "f3".into(),
            name: "Boarding pass.pdf".into(),
            rel_path: String::new(),
            is_folder: false,
            can_share: Err(WhyNot::Uploading),
        },
        OnlyYoursItem {
            id: "f4".into(),
            name: "Signed waiver.pdf".into(),
            rel_path: String::new(),
            is_folder: false,
            can_share: Err(WhyNot::FileRequest),
        },
    ];
    let mut held = Held::single(lisbon(items));
    if let Some(a) = held.current_mut() {
        a.chosen.remove("f3");
        a.chosen.remove("f4");
    }
    scene_ask(s, held);
}

/// DW-0527: sharing under way.
pub fn dw_0527(s: &mut State) {
    let mut held = Held::single(lisbon(five_files()));
    if let Some(a) = held.current_mut() {
        sizes(a);
    }
    held.screen = Screen::Busy;
    held.busy = true;
    held.progress = Some((2, 5));
    scene_ask(s, held);
}

/// DW-0528: five files shared with two people.
pub fn dw_0528(s: &mut State) {
    let mut held = Held::single(lisbon(five_files()));
    let people = held.asks[0].shown.people.clone();
    held.asks.clear();
    held.screen = Screen::Done(shared_line(5, &people, false));
    scene_ask(s, held);
}

/// DW-0529: sharing failed: offline.
pub fn dw_0529(s: &mut State) {
    let mut held = Held::single(lisbon(five_files()));
    if let Some(a) = held.current_mut() {
        sizes(a);
    }
    held.banner = Some(Banner::Offline);
    scene_ask(s, held);
}

/// DW-0529b: the connection dropped while sharing and no answer came.
pub fn dw_0529b(s: &mut State) {
    let mut held = Held::single(lisbon(five_files()));
    if let Some(a) = held.current_mut() {
        sizes(a);
    }
    held.screen = Screen::Unanswered;
    scene_ask(s, held);
}

/// DW-0530: the list of people changed since the question opened.
pub fn dw_0530(s: &mut State) {
    let mut held = Held::single(lisbon(five_files()));
    if let Some(a) = held.current_mut() {
        sizes(a);
        a.shown.people.push(person("Lotte de Wit", Access::View));
    }
    held.new_people.push("Lotte de Wit".into());
    held.banner = Some(Banner::Left(None));
    scene_ask(s, held);
}

/// DW-0525: the People window with its "Only you can open" files.
fn people_scene(s: &mut State) -> &mut Held {
    crate::frames::shared::scenes::dw_0511(s);
    let ui = &mut s.frames.shared;
    ui.fields.access_menu = None;
    ui.fields.only_yours.people_files = vec![PeopleFiles {
        root_id: "p-lisbon".into(),
        rows: vec![
            ("Day 1 plan.pdf".into(), "1.2 MB \u{00B7} added today".into()),
            ("Day 2 plan.pdf".into(), "0.8 MB \u{00B7} added today".into()),
            ("Day 3 plan.pdf".into(), "2.4 MB \u{00B7} added today".into()),
        ],
    }];
    &mut ui.fields.only_yours
}

/// DW-0525: People with the files only you can open.
pub fn dw_0525(s: &mut State) {
    let _ = people_scene(s);
}

/// DW-0525b: People with an invited person waiting.
pub fn dw_0525b(s: &mut State) {
    dw_0525(s);
}

/// DW-0525c: the access dropdown open on Jonas's row.
pub fn dw_0525c(s: &mut State) {
    dw_0525(s);
    s.frames.shared.fields.access_menu = Some("m-jonas".into());
}

/// DW-0535b: one file still uploading, the reason on its row.
pub fn dw_0535b(s: &mut State) {
    let items = vec![OnlyYoursItem {
        id: "f3".into(),
        name: "Boarding pass.pdf".into(),
        rel_path: String::new(),
        is_folder: false,
        can_share: Err(WhyNot::Uploading),
    }];
    let mut held = Held::single(lisbon(items));
    if let Some(a) = held.current_mut() {
        a.chosen.clear();
    }
    scene_ask(s, held);
}

/// DW-0536b: the same picture with no mark on the row (the choice: People window, no mark).
pub fn dw_0536b(s: &mut State) {
    crate::frames::shared::scenes::dw_0502(s);
}

/// DW-0532: the flyout by the clock with the question waiting (DW-0532b: two shared folders).
fn tray_scene(s: &mut State, folders: &[(&str, u32)]) {
    use crate::shell::tray::{EngineState, NotShared, TrayInputs};
    let mut inputs = TrayInputs {
        signed_in: true,
        engine: EngineState::Idle,
        files_remaining: Some(0),
        not_shared: folders
            .iter()
            .map(|(folder, files)| NotShared {
                folder: (*folder).to_string(),
                files: *files,
                somebody_else: false,
            })
            .collect(),
        ..TrayInputs::default()
    };
    inputs.conflicts = 0;
    s.tray = Some(crate::frames::tray::Ui::following(&inputs));
}

/// DW-0532: one shared folder with three files only you can open yet.
pub fn dw_0532(s: &mut State) {
    tray_scene(s, &[("Lisbon trip", 3)]);
}

/// DW-0532b: two shared folders, four files in all.
pub fn dw_0532b(s: &mut State) {
    tray_scene(s, &[("Lisbon trip", 3), ("Invoices 2026", 1)]);
}

/// The scenes by frame id.
pub const FRAMES: &[crate::ui::gate::Scene<State>] = &[
    ("DW-0520", dw_0520),
    ("DW-0520b", dw_0520b),
    ("DW-0521", dw_0521),
    ("DW-0521b", dw_0521b),
    ("DW-0521c", dw_0521c),
    ("DW-0522", dw_0522),
    ("DW-0523", dw_0523),
    ("DW-0523b", dw_0523b),
    ("DW-0525", dw_0525),
    ("DW-0525b", dw_0525b),
    ("DW-0525c", dw_0525c),
    ("DM-0525", dw_0525),
    ("DM-0525b", dw_0525b),
    ("DM-0525c", dw_0525c),
    ("DW-0532", dw_0532),
    ("DW-0532b", dw_0532b),
    ("DM-0532", dw_0532),
    ("DM-0532b", dw_0532b),
    ("DW-0527", dw_0527),
    ("DW-0528", dw_0528),
    ("DW-0529", dw_0529),
    ("DW-0529b", dw_0529b),
    ("DW-0530", dw_0530),
    ("DW-0534", dw_0534),
    ("DW-0535", dw_0535),
    ("DW-0535b", dw_0535b),
    ("DM-0535b", dw_0535b),
    ("DW-0536b", dw_0536b),
    ("DM-0536b", dw_0536b),
    ("DM-0520", dw_0520),
    ("DM-0520b", dw_0520b),
    ("DM-0521", dw_0521),
    ("DM-0521b", dw_0521b),
    ("DM-0521c", dw_0521c),
    ("DM-0522", dw_0522),
    ("DM-0523", dw_0523),
    ("DM-0523b", dw_0523b),
    ("DM-0527", dw_0527),
    ("DM-0528", dw_0528),
    ("DM-0529", dw_0529),
    ("DM-0529b", dw_0529b),
    ("DM-0530", dw_0530),
    ("DM-0534", dw_0534),
    ("DM-0535", dw_0535),
];

/// The tab the question scenes are drawn over (used by tests).
#[allow(dead_code)]
pub fn tab_of(s: &State) -> Tab {
    s.frames.shared.tab
}

