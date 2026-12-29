//! Long content and thumbnails in the Files list (DW-0420b, DW-0421): a folder of 212 items, names
//! longer than a row, the letters that jump to a name, and the pictures of the board's fixture.
//!
//! - **Names** longer than [`NAME_MAX`] characters are shortened in the middle, so the start, the
//!   number and the extension stay ([`shortened`], the board's rule); the pointer over one shows
//!   the whole name. A name that still does not fit its column is cut in the middle too.
//! - **Letters** typed in the list jump to the first name that starts with them ([`State::type_to`]).
//! - **Order**: names are compared without their accents and without case ([`sort_key`]), so
//!   "Sé Cathedral" stands before "Sintra".
//! - **The list stays one lazy list**: `list.rs` realises only the rows in view (`virtual_rows`);
//!   nothing here builds a row that is not shown.
//! - **Pictures**: a thumbnail's pixels are the engine's, and come here by `ThumbSource::pixels`, asked
//!   for by the rows around the view only. The board's six stand-in pictures come from a FIXTURE
//!   `ThumbSource` only ([`TripThumbs`]); `ThumbSource::sample`'s default says none.

use std::time::{Duration, Instant};

use super::source::BoardDrive;
use crate::State;
use crate::frames::global::grid::{ThumbSource, pictured};
use crate::source::{DriveItem, DriveSource, Listing, SourceError, StorageSummary};
use crate::theme::tokens::Theme;
use crate::ui::{file_row, global_icons, grid_tiles, kit};
use rune::{Color, El, Tx, el};

#[cfg(test)]
pub use crate::ui::file_row::{NAME_MAX, shortened};

/// A file's size in the list: one decimal under 10 ("4.0 MB"), and no ".0" from 10 up ("112 MB").
pub fn size_words(bytes: i64) -> String {
    let words = crate::source::format_size(bytes);
    // ".0" or ",0", as the regional format writes it (`ui::region`).
    let zero = format!("{}0 ", crate::ui::region::current().decimal);
    match words.split_once(zero.as_str()) {
        Some((whole, unit)) if whole.len() >= 2 => format!("{whole} {unit}"),
        _ => words,
    }
}

/// What names are ordered by, a letter at a time: lower case, accents left out.
fn sort_chars(name: &str) -> impl Iterator<Item = char> + '_ {
    name.chars().flat_map(char::to_lowercase).map(|c| match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => 'a',
        'ç' => 'c',
        'è' | 'é' | 'ê' | 'ë' => 'e',
        'ì' | 'í' | 'î' | 'ï' => 'i',
        'ñ' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' => 'o',
        'ù' | 'ú' | 'û' | 'ü' => 'u',
        'ý' | 'ÿ' => 'y',
        other => other,
    })
}

/// What names are ordered by: lower case, accents left out.
pub fn sort_key(name: &str) -> String {
    sort_chars(name).collect()
}

/// The order of two names by their [`sort_key`]s, without building either.
pub(super) fn compare_names(a: &str, b: &str) -> std::cmp::Ordering {
    sort_chars(a).cmp(sort_chars(b))
}

/// Whether `name` starts with `wanted` (a [`sort_key`]), by what [`sort_key`] would say, without building the key of a
/// name: a key typed in a folder of thousands of rows asks this of each row up to the one it stops at.
pub(super) fn starts_with_key(name: &str, wanted: &str) -> bool {
    let mut letters = sort_chars(name);
    wanted.chars().all(|w| letters.next() == Some(w))
}

/// The letters typed in the list, and when the last one came.
#[derive(Default)]
pub struct Typed {
    letters: String,
    at: Option<Instant>,
}

/// Letters typed further apart than this start a new word.
const TYPING_PAUSE: Duration = Duration::from_millis(1000);

impl State {
    /// Letters typed in the list: the first name that starts with them is selected and shown.
    /// `false`: nothing was typed that a name could start with.
    pub fn type_to(&mut self, typed: &str, tx: &mut Tx) -> bool {
        if typed.trim().is_empty() && self.actions.typed.letters.is_empty() {
            return false;
        }
        let now = Instant::now();
        let typing = &mut self.actions.typed;
        if typing.at.is_none_or(|at| now.duration_since(at) > TYPING_PAUSE) {
            typing.letters.clear();
        }
        typing.at = Some(now);
        typing.letters.push_str(&sort_key(typed));
        let wanted = typing.letters.clone();
        let Some(row) = self
            .listing
            .items
            .iter()
            .position(|item| starts_with_key(&item.name, &wanted))
        else {
            return true;
        };
        self.select_only(row);
        // A grid's tiles have their own keys.
        if crate::frames::global::grid::on(self) {
            // Tiles are realised by line (dc-038): scroll to the line's key, the tile itself may not exist yet.
            let first = row - row % self.global.grid.columns.max(1);
            tx.scroll_into_view(format!("grid-line-{}", self.listing.items[first].id));
        } else {
            tx.scroll_into_view(format!("row-{}", row.wrapping_sub(self.actions.board_first_row)));
        }
        true
    }
}

/// The tile of row `row` when its file is of a kind with thumbnails. A source of real pictures: the file's own
/// ([`own_tile`]). A board fixture: its stand-in picture, and a video's mark. `None`: the list's own tile.
pub fn picture_tile(s: &State, k: &str, row: usize, item: &DriveItem, t: &Theme) -> Option<El> {
    if !item.has_thumbnail {
        return None;
    }
    let thumbs = s.global.grid.thumbs.as_ref();
    if thumbs.real() {
        return Some(own_tile(s, k, row, item, t));
    }
    let sample = thumbs.sample(&item.id)?;
    let mut tile = grid_tiles::sample(
        el().key(format!("{k}-tile"))
            .size(22.0, 22.0)
            .radius(crate::theme::tokens::radius::MD)
            .clip_rounded(6.0)
            .center(),
        sample,
    );
    if thumbs.video_length(&item.id).is_some() {
        tile = tile.child(kit::glyph(format!("{k}-icon"), &global_icons::PLAY, 10.0, Color::WHITE));
    }
    Some(tile)
}

/// The file's own picture in its row, a video's with the play mark. Until it is here, for a row far from the view and
/// for a PDF: the icon of its kind. Only a row near the view asks.
fn own_tile(s: &State, k: &str, row: usize, item: &DriveItem, t: &Theme) -> El {
    let grid = &s.global.grid;
    if pictured(item) && grid.row_is_near(row) {
        grid.note_asked(&s.listing.folder.id, &item.id);
        if let Some(pixels) = grid.thumbs.pixels(&item.id) {
            let tile = file_row::tile_frame(k).pixels_fit(&pixels, rune::SurfaceFit::Fill);
            return if item.mime.as_deref().is_some_and(|m| m.starts_with("video/")) {
                tile.child(kit::glyph(format!("{k}-icon"), &global_icons::PLAY, 10.0, Color::WHITE))
            } else {
                tile
            };
        }
    }
    file_row::icon_tile(k, crate::theme::file_icons::icon_for_item(item), t)
}

// ---- the board's fixture ----

/// Rows 139 to 170 of Lisbon trip's 212, as the board draws them (DW-0420b): name, which of the
/// six stand-in pictures (0: a document), changed, size in KB, on this PC, a video's length.
const BOARD_ROWS: [(&str, u8, &str, i64, bool, &str); 32] = [
    (
        "Miradouro da Graça 0139.heic",
        2,
        "2026-10-11T10:00:00Z",
        3686,
        false,
        "",
    ),
    (
        "Miradouro de Santa Luzia, the tiled terrace above Alfama at golden hour 0140.heic",
        5,
        "2026-10-11T10:00:00Z",
        4301,
        false,
        "",
    ),
    (
        "Miradouro de Santa Luzia 0141.heic",
        1,
        "2026-10-11T10:00:00Z",
        3994,
        false,
        "",
    ),
    (
        "Museu Nacional do Azulejo — opening hours, tickets and the floor plan we used.pdf",
        0,
        "2026-10-11T10:00:00Z",
        1126,
        true,
        "",
    ),
    (
        "Padrão dos Descobrimentos 0143.heic",
        6,
        "2026-10-11T10:00:00Z",
        3379,
        false,
        "",
    ),
    ("Pastéis de Belém 0144.heic", 4, "2026-10-11T10:00:00Z", 2970, false, ""),
    (
        "Ponte 25 de Abril from the ferry 0145.mov",
        3,
        "2026-10-12T10:00:00Z",
        114688,
        false,
        "1:12",
    ),
    (
        "Praça do Comércio 0146.heic",
        2,
        "2026-10-12T10:00:00Z",
        3789,
        false,
        "",
    ),
    ("Rossio station 0147.heic", 1, "2026-10-12T10:00:00Z", 3174, false, ""),
    ("Rua Augusta arch 0148.heic", 5, "2026-10-12T10:00:00Z", 4096, false, ""),
    ("Sé Cathedral 0149.heic", 6, "2026-10-12T10:00:00Z", 3584, false, ""),
    ("Sé Cathedral 0150.heic", 2, "2026-10-12T10:00:00Z", 3482, false, ""),
    (
        "Sintra, Pena Palace 0151.heic",
        5,
        "2026-10-12T10:00:00Z",
        4198,
        false,
        "",
    ),
    (
        "Sintra, Pena Palace 0152.heic",
        1,
        "2026-10-12T10:00:00Z",
        3891,
        false,
        "",
    ),
    (
        "Sintra, the train back 0153.mov",
        3,
        "2026-10-12T10:00:00Z",
        98304,
        false,
        "0:48",
    ),
    (
        "Sunset at Cais do Sodré 0154.heic",
        6,
        "2026-10-12T10:00:00Z",
        3277,
        false,
        "",
    ),
    (
        "Sunset at Cais do Sodré 0155.heic",
        4,
        "2026-10-12T10:00:00Z",
        3686,
        false,
        "",
    ),
    (
        "Tagus from the ferry 0156.heic",
        2,
        "2026-10-12T10:00:00Z",
        4506,
        false,
        "",
    ),
    ("Tasca do Chico 0157.heic", 1, "2026-10-12T10:00:00Z", 2867, false, ""),
    ("Tickets and receipts.pdf", 0, "2026-10-12T10:00:00Z", 640, true, ""),
    ("Time Out Market 0158.heic", 5, "2026-10-13T10:00:00Z", 3379, false, ""),
    ("Time Out Market 0159.heic", 6, "2026-10-13T10:00:00Z", 3994, false, ""),
    ("Torre de Belém 0160.heic", 4, "2026-10-13T10:00:00Z", 4096, false, ""),
    ("Torre de Belém 0161.heic", 2, "2026-10-13T10:00:00Z", 3584, false, ""),
    ("Tram 28 at Graça 0162.heic", 3, "2026-10-13T10:00:00Z", 3789, false, ""),
    (
        "Tram 28 at Graça 0163.mov",
        1,
        "2026-10-13T10:00:00Z",
        59392,
        false,
        "0:31",
    ),
    ("Tram 28 climbing 0164.heic", 5, "2026-10-13T10:00:00Z", 3174, false, ""),
    ("Tram 28 climbing 0165.heic", 6, "2026-10-13T10:00:00Z", 3072, false, ""),
    (
        "Viewpoint at dusk 0166.heic",
        4,
        "2026-10-13T10:00:00Z",
        4403,
        false,
        "",
    ),
    (
        "Viewpoint at dusk 0167.heic",
        2,
        "2026-10-13T10:00:00Z",
        3994,
        false,
        "",
    ),
    (
        "Wall tiles in Alfama 0168.heic",
        1,
        "2026-10-13T10:00:00Z",
        2765,
        false,
        "",
    ),
    (
        "Wall tiles in Alfama 0169.heic",
        5,
        "2026-10-13T10:00:00Z",
        3277,
        false,
        "",
    ),
];

/// The row DW-0420b starts at: 138 items stand before it.
pub const BOARD_FIRST_ROW: usize = 138;
const TRIP: &str = "f-lisbon";

fn id_of(name: &str) -> String {
    let digits: String = name.chars().filter(char::is_ascii_digit).collect();
    match digits.len() {
        4 => format!("l-{digits}"),
        _ => format!(
            "l-{}",
            sort_key(name).replace(|c: char| !c.is_ascii_alphanumeric(), "-")
        ),
    }
}

fn trip_file(name: &str, picture: u8, modified: &str, kb: i64, on_pc: bool) -> DriveItem {
    let video = name.ends_with(".mov");
    DriveItem {
        id: id_of(name),
        parent_id: Some(TRIP.into()),
        name: name.into(),
        is_folder: false,
        size: Some(kb * 1024),
        child_count: None,
        modified_at: modified.into(),
        mime: Some(
            match (picture, video) {
                (0, _) => "application/pdf",
                (_, true) => "video/quicktime",
                _ => "image/heic",
            }
            .into(),
        ),
        has_thumbnail: picture > 0,
        shared_type: None,
        shared_badges: Vec::new(),
        pc_status: Some(if on_pc { "on_this_pc" } else { "online_only" }.into()),
        is_protected: false,
    }
}

/// The 180 items around the board's 32: the same kind of names, numbered, so that 138 stand
/// before "Miradouro" and 42 after "Wall tiles" when sorted by name. Ten of them are on this PC
/// (the board's status line: "12 on this PC").
fn around() -> Vec<DriveItem> {
    const BEFORE: [&str; 6] = [
        "Alfama streets",
        "Bairro Alto at night",
        "Castelo de S\u{e3}o Jorge",
        "Elevador de Santa Justa",
        "Feira da Ladra",
        "LX Factory",
    ];
    const AFTER: [&str; 2] = ["Xabregas riverside", "Zambujeira day trip"];
    let numbered = |place: &str, n: usize| {
        let on_pc = n % 14 == 5 && n <= BOARD_FIRST_ROW;
        trip_file(
            &format!("{place} {n:04}.heic"),
            (n % 6) as u8 + 1,
            "2026-10-09T10:00:00Z",
            3_200 + (n as i64 % 9) * 130,
            on_pc,
        )
    };
    let before = (1..=BOARD_FIRST_ROW).map(|n| numbered(BEFORE[(n - 1) * BEFORE.len() / BOARD_FIRST_ROW], n));
    let after = (170..212).map(|n| numbered(AFTER[(n - 170) * AFTER.len() / 42], n));
    before.chain(after).collect()
}

/// The board's drive with Lisbon trip as DW-0420b has it: 212 items.
pub struct LongTrip(BoardDrive);

impl LongTrip {
    pub fn new() -> Self {
        LongTrip(BoardDrive::new())
    }
}

impl Default for LongTrip {
    fn default() -> Self {
        Self::new()
    }
}

impl DriveSource for LongTrip {
    fn list(&self, folder_id: Option<&str>) -> Result<Listing, SourceError> {
        let mut listing = self.0.list(folder_id)?;
        if folder_id == Some(TRIP) {
            listing.items = around();
            listing.items.extend(
                BOARD_ROWS
                    .iter()
                    .map(|&(name, picture, modified, kb, on_pc, _)| trip_file(name, picture, modified, kb, on_pc)),
            );
        }
        Ok(listing)
    }

    fn storage(&self) -> Option<StorageSummary> {
        self.0.storage()
    }
}

/// The board's pictures of Lisbon trip: every thumbnail has arrived, each is one of the board's
/// six stand-ins, and a video says how long it is. A fixture: an engine hands over pixels.
pub struct TripThumbs;

impl ThumbSource for TripThumbs {
    fn arrived(&self, _: &str) -> bool {
        true
    }
    fn video_length(&self, id: &str) -> Option<String> {
        if id == "tram28" {
            return Some("0:41".into());
        }
        BOARD_ROWS
            .iter()
            .find(|row| !row.5.is_empty() && id_of(row.0) == id)
            .map(|row| row.5.to_string())
    }
    fn sample(&self, id: &str) -> Option<u8> {
        match id {
            // DW-0421's four.
            "alfama" => Some(1),
            "belem" => Some(2),
            "tram28" => Some(3),
            "sunset" => Some(4),
            // DW-0426: the two files that upload, as the board pictures them.
            "up-miradouro" => Some(6),
            "up-ponte" => Some(2),
            _ => BOARD_ROWS
                .iter()
                .find(|row| row.1 > 0 && id_of(row.0) == id)
                .map(|row| row.1)
                .or_else(|| {
                    // The items around the board's rows: by their number.
                    let n: usize = id.strip_prefix("l-")?.parse().ok()?;
                    Some((n % 6) as u8 + 1)
                }),
        }
    }
}

/// The board frames of this file, by frame id.
pub const SCENES: &[crate::ui::gate::Scene<State>] = &[
    // DW-0421: Lisbon trip as a grid, its thumbnails arrived, Alfama.heic selected.
    ("DW-0421", |s| {
        use crate::frames::global::samples::TripByDate;
        s.show_detail_pane = false;
        s.source = Box::new(TripByDate::new());
        (s.listing, s.list_error) = crate::load(s.source.as_ref(), None);
        s.actions = super::Actions::new(Box::new(TripByDate::files()));
        s.open_folder(Some(TripByDate::FOLDER.to_string()));
        s.global = crate::frames::global::Ui::default();
        s.global.grid.thumbs = Box::new(TripThumbs);
        crate::frames::global::grid::set(s, true);
        if let Some(row) = s.listing.items.iter().position(|i| i.id == "alfama") {
            s.select_only(row);
        }
    }),
    // DW-0420b: Lisbon trip's 212 items from row 139 on, the long name selected. The gate draws
    // one frame and cannot scroll, so the frame is drawn from its first row (`board_first_row`).
    ("DW-0420b", |s| {
        s.show_detail_pane = false;
        s.source = Box::new(LongTrip::new());
        (s.listing, s.list_error) = crate::load(s.source.as_ref(), None);
        s.actions = super::Actions::new(Box::new(super::source::FilesFixture::default()));
        s.open_folder(Some(TRIP.to_string()));
        s.global = crate::frames::global::Ui::default();
        s.global.grid.thumbs = Box::new(TripThumbs);
        if let Some(row) = s.listing.items.iter().position(|i| i.id == "l-0140") {
            s.select_only(row);
        }
        s.actions.board_first_row = BOARD_FIRST_ROW;
    }),
];

#[cfg(test)]
#[path = "list_pictures_tests.rs"]
mod list_pictures_tests;
