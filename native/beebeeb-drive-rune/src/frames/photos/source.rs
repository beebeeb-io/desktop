//! `PhotosSource`: what the Photos frames ask of the engine, and the board's fixture.
//!
//! The frames draw only what a source hands them: days and their photos, thumbnails as decoded
//! pixels, the devices and folders Photos shows, and what one open photo is. The fixture holds
//! exactly the board's sample content (DW-0601 to DW-0611, DW-0116); the engine lane writes the
//! real one (the PR body lists the engine call behind each method).

use std::sync::OnceLock;

use rune::Pixels;

/// One photo or video of the library. Stable for as long as the item exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PhotoId(pub u64);

/// The shape a thumbnail is asked in: the frames never crop or scale a photo themselves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// A grid tile, the open photo's place in the strip, a dialog's tile.
    Square,
    /// A grid tile of more screen pixels than a [`Shape::Square`] holds.
    SquareLarge,
    /// A neighbour in the strip (36 x 52).
    Strip,
    /// The stored preview, at the photo's own proportions.
    Preview,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Photo,
    /// A video and its length in seconds.
    Video(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Photo {
    pub id: PhotoId,
    pub kind: Kind,
    /// Still uploading from its device (the arrow on the tile).
    pub uploading: bool,
    pub bytes: u64,
}

/// One day of the timeline: its title ("Today", "12 October · Lisbon") and how many items it has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Day {
    pub title: String,
    pub len: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    Phone,
    Tablet,
}

/// A device whose backup Photos can show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub name: String,
    pub kind: DeviceKind,
    pub photos: u64,
    /// Whether Photos shows it (the Photo sources dialog).
    pub shown: bool,
}

/// A folder from Files that Photos shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub name: String,
    /// "212 items, with its subfolders".
    pub detail: String,
    pub shown: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub photos: u64,
    pub videos: u64,
    pub bytes: u64,
}

/// What the devices' backups are doing: "Anna's iPhone is backing up 12 photos" and
/// "last backup 09:12".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupStatus {
    pub now: String,
    pub last: String,
}

/// One thumbnail of the strip under an open photo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StripItem {
    pub id: PhotoId,
    pub current: bool,
}

/// One open photo or video, as the viewer shows it. Holds a name: its `Debug` prints none of its words.
#[derive(Clone, PartialEq, Eq)]
pub struct Viewing {
    pub id: PhotoId,
    pub kind: Kind,
    /// "Today 09:12".
    pub taken: String,
    /// "Anna's iPhone".
    pub device: String,
    /// "Harbour.heic"; a video shows its length instead.
    pub name: String,
    /// "4K HEIC".
    pub preview_format: String,
    pub original_bytes: u64,
    /// Its place in the library, from 1, and the library's size.
    pub position: (u64, u64),
    /// The neighbours in reach, in order, the open one among them.
    pub strip: Vec<StripItem>,
    /// Milliseconds played, for a video.
    pub played_ms: u32,
}

impl std::fmt::Debug for Viewing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Viewing")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// What the viewer says of a photo whose stored preview is older or smaller than the account's setting asks for
/// (DW-0605 chip + DW-0608 pill; undrawn, built as the owner's 2026-12-04 line says).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OlderPreview {
    /// Another person's photo: only its owner can make a better preview. The notice only.
    Notice,
    /// A better preview is being made.
    Making,
    /// An own photo that is online only: a button starts the upgrade with a download. `size` is the setting's
    /// ("4K", "2K"), never fixed.
    Make { size: &'static str },
}

impl OlderPreview {
    /// The notice's words, with the setting's size where the preview is being made or offered.
    pub fn words(&self) -> &'static str {
        match self {
            Self::Notice => "Older preview \u{00B7} only its owner can make a better one",
            Self::Making => "Older preview \u{00B7} a better one is being made",
            Self::Make { .. } => "Older preview",
        }
    }

    /// The button's words: `Make 4K preview`.
    pub fn button(&self) -> Option<String> {
        match self {
            Self::Make { size } => Some(format!("Make {size} preview")),
            _ => None,
        }
    }
}

/// The chip's words: the stored preview's real size and format ("Preview \u{00B7} 4K HEIC"), or "Preview" while only
/// the thumbnail shows (`format` empty).
pub fn chip_words(format: &str) -> String {
    if format.is_empty() {
        "Preview".into()
    } else {
        format!("Preview \u{00B7} {format}")
    }
}

/// One line of the Details dialog. `mono`: a figure, drawn in the machine face.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Detail {
    pub label: &'static str,
    pub value: String,
    pub mono: bool,
    /// Opens something (Version history).
    pub opens: bool,
}

/// Which source a change in the Photo sources dialog is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceRef {
    Device(usize),
    Folder(usize),
}

/// Why a change was not made, or was not even asked. The window says it in words, never as a code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Left {
    /// Backups and service folders cannot change.
    Protected,
    /// It needs a connection, and there is none.
    Offline,
    /// Nothing is connected that could do it: no session, or an item this source does not hold.
    Unavailable,
    /// It was tried and did not work.
    Failed,
    /// A change of one of these is still on its way: nothing was sent a second time.
    InFlight,
    /// It was not done, and asking again changes nothing.
    ForGood,
    /// Undo came too late: it is in the Trash of who shared it.
    OwnersTrash,
    /// Somebody else shared it: only they can move or delete it.
    SomebodyElses,
    /// It goes for everybody and Undo could not bring it back: the window asks first. Nothing was sent.
    AskFirst,
}

/// What a source that answers later says a change did, once Beebeeb or this PC answered. Per item: `None`: it was
/// made; otherwise why this item was left as it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answered {
    Trashed(Vec<(PhotoId, Option<Left>)>),
    Restored(Vec<(PhotoId, Option<Left>)>),
    Kept {
        id: PhotoId,
        keep: bool,
        left: Option<Left>,
    },
}

/// What the download of the open photo's original did ([`Pumped::originals`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OriginalAnswer {
    /// This much of this many bytes has arrived.
    Progress { id: PhotoId, done: u64, total: u64 },
    /// The original is here, decoded ([`PhotosSource::original`] has it).
    Done(PhotoId),
    /// The original did not come (offline, refused, the session ended): the download failed; the preview stays.
    Failed(PhotoId),
    /// The original is here (downloaded, or the copy this PC holds) and no picture could be made of it: the show failed;
    /// the preview stays. Said apart from [`OriginalAnswer::Failed`]: the words of the two are not the same.
    CannotShow(PhotoId),
}

/// What the window draws in the library's place while there is none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Loaded {
    /// The library is here (it may be empty).
    #[default]
    Ready,
    Loading,
    /// Nobody is signed in, or the vault is locked.
    SignedOut,
    SessionEnded,
    /// Nothing has synced to this PC yet: Photos shows what this PC knows of the account.
    NothingSynced,
    /// What this PC holds is another account's.
    NotThisAccounts,
    Failed,
}

/// What [`PhotosSource::pump`] took in.
#[derive(Debug, Default)]
pub struct Pumped {
    /// Something the window draws changed: read the days again.
    pub changed: bool,
    /// With `changed`: pictures arrived and nothing else moved. The window is drawn again; the days, the selection and
    /// the open photo are as they were.
    pub only_pictures: bool,
    /// Something is still on its way: look again soon.
    pub busy: bool,
    pub answered: Vec<Answered>,
    /// What the open photo's original download did since the last pump: it arrives here, with the rest of what
    /// the pump took in, never around it.
    pub originals: Vec<OriginalAnswer>,
}

pub trait PhotosSource {
    /// `false`: nothing answers yet (`Unwired`), and the view draws the shell's "not built yet"
    /// frame instead of a library of sample photos.
    fn wired(&self) -> bool {
        true
    }
    /// `true`: a change is only ASKED in the call; what it did arrives through [`Self::pump`], and the window draws
    /// nothing before that. `false` (a fixture): the change is made in the call.
    fn answers_later(&self) -> bool {
        false
    }
    /// Whether Photos is on screen, said at every poll before [`Self::pump`]: a source that follows what only its
    /// view draws does so only then.
    fn on_screen(&mut self, _shown: bool) {}
    /// What stands in the library's place.
    fn loaded(&self) -> Loaded {
        Loaded::Ready
    }
    /// The Photos section came on screen: read the library if it is missing or old. Never called from a draw.
    fn opened(&mut self) {}
    /// What this PC knows of the account changed (a sync check finished): read the library again.
    fn refresh(&mut self) {}
    /// The same, said just before [`Self::opened`]: what is held is not fresh, however short ago it was read.
    fn outdated(&mut self) {}
    /// Nobody opened Photos yet in this session and the window has nothing else to do: have the library and the newest
    /// pictures at hand, so the first opening shows them at once. Said once, and once more when the account's first file
    /// list came in after it.
    fn ahead(&mut self) {}
    /// The gate or the account changed: nothing of the earlier one is kept.
    fn forget(&mut self) {}
    /// Take in what arrived since the last call (the window's poll).
    fn pump(&mut self) -> Pumped {
        Pumped::default()
    }
    fn devices(&self) -> Vec<Device>;
    fn folders(&self) -> Vec<Folder>;
    /// Shows or hides a source (Photo sources, Done).
    fn set_shown(&mut self, source: SourceRef, shown: bool);
    /// Adds the folder `folder_id` of Files to Photo sources (Add a folder…, once the folder picker chose one). It
    /// shows in [`Self::folders`] once the engine answered, never before. `false`: nothing sent.
    fn add_folder(&mut self, _folder_id: &str) -> bool {
        false
    }
    /// Takes a folder out of Photo sources (Remove): its photos show again. Nothing is moved or deleted. A device:
    /// nothing.
    fn remove_folder(&mut self, _source: SourceRef) {}
    /// A folder change (add, remove, switch) was refused since the last call: `true`, once. The window says so.
    fn folder_refused(&mut self) -> bool {
        false
    }
    /// The files behind these photos, for Move… (names and ids; Files' folder dialog moves them). `None`: a photo
    /// is not held, or nothing is connected that could say.
    fn file_items(&self, _ids: &[PhotoId]) -> Option<Vec<crate::source::DriveItem>> {
        None
    }
    /// The names that lie beside the photo in its folder, as far as the library knows them: Rename refuses one of them.
    fn beside(&self, id: PhotoId) -> Vec<String> {
        let own = self.file_items(&[id]).and_then(|items| items.into_iter().next());
        let Some(own) = own else { return Vec::new() };
        // One by one: a photo that is not held makes `file_items` answer `None` for all it was asked about.
        let others = self.every(None).into_iter().filter(|(other, _)| *other != id);
        others
            .filter_map(|(other, _)| self.file_items(&[other]))
            .flatten()
            .filter(|item| item.id != own.id && item.parent_id == own.parent_id)
            .map(|item| item.name)
            .collect()
    }
    /// The photo's own file in the Beebeeb folder on this PC (read on open: a placeholder hydrates then), while sync is
    /// on and the photo has one. `None`: sync is off, the photo has no file there (a device backup), or nothing is
    /// connected that could say. Send a copy hands this path to the Share sheet and never writes a temp copy.
    fn kept_path(&self, _id: PhotoId) -> Option<std::path::PathBuf> {
        None
    }
    /// The totals of what shows, or of one device (`devices()` index).
    fn totals(&self, device: Option<usize>) -> Totals;
    fn backup_status(&self) -> Option<BackupStatus>;
    /// The status line's words: where the photos come from.
    fn origin(&self) -> String;
    /// The days, newest first.
    fn days(&self, device: Option<usize>) -> Vec<Day>;
    /// Item `index` of day `day`.
    fn photo(&self, device: Option<usize>, day: usize, index: usize) -> Option<Photo>;
    /// Every item of the days with its size, in their order. Asks for no picture and no length.
    fn every(&self, device: Option<usize>) -> Vec<(PhotoId, u64)> {
        let days = self.days(device);
        days.iter()
            .enumerate()
            .flat_map(|(day, d)| (0..d.len).filter_map(move |index| self.photo(device, day, index)))
            .map(|photo| (photo.id, photo.bytes))
            .collect()
    }
    /// Is the photo in the library now? Unlike [`Self::viewing`], which is for the open photo, it asks for nothing.
    fn holds(&self, id: PhotoId) -> bool {
        self.viewing(id).is_some()
    }
    /// A thumbnail as decoded pixels. `None`: not there yet (the tile shows its placeholder).
    fn thumbnail(&self, id: PhotoId, shape: Shape) -> Option<Pixels>;
    fn viewing(&self, id: PhotoId) -> Option<Viewing>;
    fn details(&self, id: PhotoId) -> Vec<Detail>;
    /// Whether the original is kept on this PC.
    fn kept_offline(&self, id: PhotoId) -> bool;
    /// Of a kept original: are its bytes here? On a Mac Finder may still have to download it.
    fn kept_is_here(&self, _id: PhotoId) -> bool {
        true
    }
    /// `Ok`: made (a fixture) or accepted ([`Self::answers_later`]). `Err`: nothing was asked.
    fn keep_offline(&mut self, id: PhotoId, keep: bool) -> Result<(), Left>;
    /// Whether the account may delete the photo: not one somebody shared itself, nor one shared to be looked at only.
    fn can_trash(&self, _id: PhotoId) -> bool {
        true
    }
    /// Whether somebody shared the photo itself: only they can move or delete it.
    fn shared_itself(&self, _id: PhotoId) -> bool {
        false
    }
    /// Moves items to Beebeeb's Trash; `restore` brings them back (Undo). `Ok` and `Err` as [`Self::keep_offline`].
    fn trash(&mut self, ids: &[PhotoId]) -> Result<(), Left>;
    fn restore(&mut self, ids: &[PhotoId]) -> Result<(), Left>;
    /// Can Undo bring back this photo, which was moved to Trash? `false`: it is somebody else's and already in its
    /// owner's Trash.
    fn can_restore(&self, _id: PhotoId) -> bool {
        true
    }
    /// Starts downloading the original of `id` into memory (one at a time; the earlier one stops). Progress and the
    /// end arrive through [`Self::pump`]. `false`: nothing is started (a fixture, a video, too large, locked).
    fn download_original(&mut self, _id: PhotoId) -> bool {
        false
    }
    /// w31: why the original of `id` is not downloaded at all on this PC (a format no decoder here opens, such as
    /// HEIC or a RAW): the words to say. `None`: it can be asked for. Nothing is downloaded to find out.
    fn original_refused(&self, _id: PhotoId) -> Option<&'static str> {
        None
    }
    /// w31: whether the photos in view hold a file this PC cannot show at any size (HEIC, RAW): Photos then says so
    /// at the top. Only the stored thumbnail of such a file shows.
    fn holds_unshowable(&self) -> bool {
        false
    }
    /// dm-159: the stored preview of the open photo `id` is older or smaller than the account's setting: what the
    /// viewer says and offers. `None`: nothing (current, unknown, not asked yet). Never waits.
    fn older_preview(&self, _id: PhotoId) -> Option<OlderPreview> {
        None
    }
    /// dm-159: the Make button: upgrade the preview of `id` (the original is downloaded for it). `false`: nothing
    /// was started.
    fn make_preview(&mut self, _id: PhotoId) -> bool {
        false
    }
    /// Stops the original's download and wipes what is held of it. The preview is untouched.
    fn stop_original(&mut self, _id: PhotoId) {}
    /// The decoded original of `id`, once it is here.
    fn original(&self, _id: PhotoId) -> Option<Pixels> {
        None
    }
    /// Whether a press on Play of the video `id` can start it here (a player, playback on this PC, the video): the
    /// stage draws the play button only then, and says it cannot otherwise. A format the player cannot decode is
    /// the player's to say, after the press.
    fn can_play_video(&self, _id: PhotoId) -> bool {
        false
    }
    /// Plays the video `id` in the shell's player and hands the player to the stage (DW-0611). `None` (the
    /// default): a photo, no player, or no playback on this PC; the stage keeps its poster and "Open in another
    /// app".
    fn play_video(&mut self, _id: PhotoId) -> Option<crate::media::player::PlayerHandle> {
        None
    }
}

// ---------------------------------------------------------------------------
// The fixture
// ---------------------------------------------------------------------------

const MB: u64 = 1_000_000;
const GB: u64 = 1_000 * MB;

/// The board's six sample photos (`.mk-ph1` to `.mk-ph6`), exported from the board by
/// `scripts/export-photos.mjs` in the three shapes the board draws them.
static SAMPLE_FILES: [[&[u8]; 3]; 6] = [
    [
        include_bytes!("assets/photo-1-square.png"),
        include_bytes!("assets/photo-1-strip.png"),
        include_bytes!("assets/photo-1-preview.png"),
    ],
    [
        include_bytes!("assets/photo-2-square.png"),
        include_bytes!("assets/photo-2-strip.png"),
        include_bytes!("assets/photo-2-preview.png"),
    ],
    [
        include_bytes!("assets/photo-3-square.png"),
        include_bytes!("assets/photo-3-strip.png"),
        include_bytes!("assets/photo-3-preview.png"),
    ],
    [
        include_bytes!("assets/photo-4-square.png"),
        include_bytes!("assets/photo-4-strip.png"),
        include_bytes!("assets/photo-4-preview.png"),
    ],
    [
        include_bytes!("assets/photo-5-square.png"),
        include_bytes!("assets/photo-5-strip.png"),
        include_bytes!("assets/photo-5-preview.png"),
    ],
    [
        include_bytes!("assets/photo-6-square.png"),
        include_bytes!("assets/photo-6-strip.png"),
        include_bytes!("assets/photo-6-preview.png"),
    ],
];

fn decode(file: &[u8]) -> Pixels {
    let mut reader = png::Decoder::new(std::io::Cursor::new(file))
        .read_info()
        .expect("a bundled sample photo is a PNG");
    let mut buf = vec![0; reader.output_buffer_size().expect("a bundled sample photo is small")];
    let info = reader.next_frame(&mut buf).expect("a bundled sample photo decodes");
    assert_eq!(info.bit_depth, png::BitDepth::Eight, "a bundled sample photo is 8 bit");
    let count = (info.width * info.height) as usize;
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf[..count * 4].to_vec(),
        png::ColorType::Rgb => buf[..count * 3]
            .as_chunks::<3>().0.iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        other => panic!("a bundled sample photo is RGB or RGBA, not {other:?}"),
    };
    let pixels = Pixels::new();
    pixels.set(info.width, info.height, rgba);
    pixels
}

/// The decoded samples, shared by every fixture of the process.
fn sample(number: u8, shape: Shape) -> Pixels {
    static SAMPLES: OnceLock<Vec<[Pixels; 3]>> = OnceLock::new();
    let all = SAMPLES.get_or_init(|| SAMPLE_FILES.iter().map(|files| files.map(decode)).collect());
    let column = match shape {
        Shape::Square | Shape::SquareLarge => 0,
        Shape::Strip => 1,
        Shape::Preview => 2,
    };
    all[usize::from(number - 1) % all.len()][column].clone()
}

/// The board's names, in one place: the fixture and the tests read them from here.
pub mod board {
    pub const DAYS: [&str; 3] = ["Today", "Sunday", "12 October \u{00B7} Lisbon"];
    /// The sample photo of each tile of DW-0601, by day.
    pub const TILES: [[u8; 7]; 3] = [[1, 2, 3, 4, 5, 6, 1], [4, 5, 6, 1, 2, 3, 4], [2, 3, 4, 5, 6, 1, 2]];
    /// The strip of DW-0605 as (day, index) of DW-0601's tiles, the open photo fifth.
    pub const STRIP: [(usize, usize); 9] = [(0, 2), (0, 3), (0, 5), (0, 6), (0, 4), (0, 1), (1, 5), (1, 2), (1, 0)];
    /// Harbour.heic, the photo DW-0605 opens.
    pub const HARBOUR: (usize, usize) = (0, 4);
    /// The video DW-0611 plays.
    pub const VIDEO: (usize, usize) = (1, 4);
    /// The three photos DW-0602 has checked.
    pub const CHECKED: [(usize, usize); 3] = [(0, 0), (0, 3), (1, 2)];
    pub const LIBRARY: u64 = 12_430;
}

fn id_of(day: usize, index: usize) -> PhotoId {
    PhotoId((day * 1000 + index) as u64)
}

fn place_of(id: PhotoId) -> (usize, usize) {
    ((id.0 / 1000) as usize, (id.0 % 1000) as usize)
}

/// The board's library: three days of seven, three devices, one folder from Files.
pub struct FixturePhotos {
    empty: bool,
    devices: Vec<Device>,
    folders: Vec<Folder>,
    trashed: Vec<PhotoId>,
    kept: Vec<PhotoId>,
    /// The board's older-preview state (DW-0605c): what the viewer says, and the chip's format words.
    older: Option<OlderPreview>,
    stored: Option<String>,
    /// A photo with no stored preview and no thumbnail (a test's): the stage has nothing to draw.
    no_picture: bool,
}

impl FixturePhotos {
    pub fn new() -> FixturePhotos {
        let device = |name: &str, kind, photos| Device {
            name: name.into(),
            kind,
            photos,
            shown: true,
        };
        FixturePhotos {
            empty: false,
            // In the order of the pills (DW-0601); the dialog lists them in its own order.
            devices: vec![
                device("Anna's iPhone", DeviceKind::Phone, 12_418),
                device("Old iPhone", DeviceKind::Phone, 8_204),
                device("iPad", DeviceKind::Tablet, 4_120),
            ],
            folders: vec![Folder {
                name: "Lisbon trip".into(),
                detail: "212 items, with its subfolders".into(),
                shown: true,
            }],
            trashed: Vec::new(),
            kept: Vec::new(),
            older: None,
            stored: None,
            no_picture: false,
        }
    }

    /// A library whose open photo has no preview and no thumbnail.
    #[cfg(test)]
    pub fn without_pictures(self) -> FixturePhotos {
        FixturePhotos { no_picture: true, ..self }
    }

    /// The board's older-preview state: the stored preview is `stored` ("2K JPEG") and `older` is said.
    pub fn with_older(self, stored: &str, older: OlderPreview) -> FixturePhotos {
        FixturePhotos {
            older: Some(older),
            stored: Some(stored.into()),
            ..self
        }
    }

    /// DW-0116: the same account with nothing backed up yet.
    pub fn empty() -> FixturePhotos {
        FixturePhotos {
            empty: true,
            ..FixturePhotos::new()
        }
    }

    /// Every drawn photo comes from the first device: the board names no other for any of them.
    fn shows(&self, device: Option<usize>) -> bool {
        !self.empty && device.is_none_or(|d| d == 0) && self.devices[0].shown
    }

    fn day_items(&self, day: usize) -> Vec<PhotoId> {
        (0..board::TILES[day].len())
            .map(|i| id_of(day, i))
            .filter(|id| !self.trashed.contains(id))
            .collect()
    }

    fn sample_number(id: PhotoId) -> u8 {
        let (day, index) = place_of(id);
        board::TILES[day % 3][index % 7]
    }
}

impl PhotosSource for FixturePhotos {
    fn devices(&self) -> Vec<Device> {
        self.devices.clone()
    }

    fn folders(&self) -> Vec<Folder> {
        self.folders.clone()
    }

    fn set_shown(&mut self, source: SourceRef, shown: bool) {
        match source {
            SourceRef::Device(i) => {
                if let Some(device) = self.devices.get_mut(i) {
                    device.shown = shown;
                }
            }
            SourceRef::Folder(i) => {
                if let Some(folder) = self.folders.get_mut(i) {
                    folder.shown = shown;
                }
            }
        }
    }

    fn totals(&self, device: Option<usize>) -> Totals {
        if self.empty {
            return Totals::default();
        }
        match device {
            // The board's figures for the whole library (DW-0601).
            None => Totals {
                photos: board::LIBRARY,
                videos: 842,
                bytes: 216 * GB,
            },
            // For one device the board gives its photo count only (DW-0604).
            Some(i) => Totals {
                photos: self.devices.get(i).map_or(0, |d| d.photos),
                videos: 0,
                bytes: 0,
            },
        }
    }

    fn backup_status(&self) -> Option<BackupStatus> {
        (!self.empty).then(|| BackupStatus {
            now: "Anna's iPhone is backing up 12 photos".into(),
            last: "last backup 09:12".into(),
        })
    }

    fn origin(&self) -> String {
        concat!("Photos from Anna's iPhone, Old iPhone and iPad \u{00B7} none from ", beebeeb_engine::device_word!()).into()
    }

    fn days(&self, device: Option<usize>) -> Vec<Day> {
        if !self.shows(device) {
            return Vec::new();
        }
        (0..board::DAYS.len())
            .map(|day| Day {
                title: board::DAYS[day].into(),
                len: self.day_items(day).len(),
            })
            .filter(|day| day.len > 0)
            .collect()
    }

    fn photo(&self, device: Option<usize>, day: usize, index: usize) -> Option<Photo> {
        if !self.shows(device) {
            return None;
        }
        // `day` counts the days that still have items.
        let day = (0..board::DAYS.len())
            .filter(|&d| !self.day_items(d).is_empty())
            .nth(day)?;
        let id = *self.day_items(day).get(index)?;
        let (_, tile) = place_of(id);
        let place = (day, tile);
        Some(Photo {
            id,
            kind: if place == (0, 2) || place == board::VIDEO {
                Kind::Video(24)
            } else {
                Kind::Photo
            },
            uploading: place == (0, 0) || place == (0, 1),
            // DW-0602: three photos are 42 MB. Harbour.heic is 30.9 MB (DW-0605).
            bytes: if place == board::HARBOUR { 30_900_000 } else { 14 * MB },
        })
    }

    fn thumbnail(&self, id: PhotoId, shape: Shape) -> Option<Pixels> {
        // DW-0611 draws the playing video with the third sample.
        if self.no_picture && shape == Shape::Preview {
            return None;
        }
        let number = if place_of(id) == board::VIDEO && shape == Shape::Preview {
            3
        } else {
            FixturePhotos::sample_number(id)
        };
        Some(sample(number, shape))
    }

    fn viewing(&self, id: PhotoId) -> Option<Viewing> {
        let (day, index) = place_of(id);
        if day >= board::DAYS.len() || index >= 7 || self.trashed.contains(&id) {
            return None;
        }
        let place = (day, index);
        let strip = board::STRIP
            .iter()
            .map(|&(d, i)| id_of(d, i))
            .filter(|other| !self.trashed.contains(other));
        // The board draws ONE strip, around Harbour.heic, in every viewer frame; a photo that
        // is not in it is shown alone.
        let in_strip = board::STRIP.contains(&place);
        let strip: Vec<StripItem> = if in_strip || place == board::VIDEO {
            let current = if in_strip {
                id
            } else {
                id_of(board::HARBOUR.0, board::HARBOUR.1)
            };
            strip
                .map(|other| StripItem {
                    id: other,
                    current: other == current,
                })
                .collect()
        } else {
            vec![StripItem { id, current: true }]
        };
        let video = place == board::VIDEO || place == (0, 2);
        Some(Viewing {
            id,
            kind: if video { Kind::Video(24) } else { Kind::Photo },
            // The board gives a time for two items; the others show their day.
            taken: if place == board::HARBOUR {
                "Today 09:12".into()
            } else if place == board::VIDEO {
                "Sunday 14:20".into()
            } else {
                board::DAYS[day].into()
            },
            device: "Anna's iPhone".into(),
            name: if place == board::HARBOUR {
                "Harbour.heic".into()
            } else {
                String::new()
            },
            preview_format: if self.no_picture {
                "No preview".into()
            } else {
                self.stored.clone().unwrap_or_else(|| "4K HEIC".into())
            },
            original_bytes: if place == board::HARBOUR { 30_900_000 } else { 14 * MB },
            // DW-0605: Harbour.heic is "Photo 1 of 12,430".
            position: (
                if place == board::HARBOUR {
                    1
                } else {
                    (day * 7 + index + 1) as u64
                },
                board::LIBRARY,
            ),
            strip,
            played_ms: if place == board::VIDEO { 9_120 } else { 0 },
        })
    }

    fn details(&self, id: PhotoId) -> Vec<Detail> {
        if place_of(id) != board::HARBOUR {
            return Vec::new();
        }
        let line = |label, value: &str, mono, opens| Detail {
            label,
            value: value.into(),
            mono,
            opens,
        };
        vec![
            line("Taken", "Today, 09:12", true, false),
            line("From", "Anna's iPhone", false, false),
            line("Camera", "Sony A7R V, 35 mm", false, false),
            line("Size", "9504 \u{00D7} 6336, 30.9 MB", true, false),
            line("Preview", "4K HEIC, 1.0 MB", false, false),
            line("Where", "Backups / Anna's iPhone", false, false),
            line("Version history", "1 version", false, true),
        ]
    }

    fn older_preview(&self, id: PhotoId) -> Option<OlderPreview> {
        self.older.clone().filter(|_| place_of(id) == board::HARBOUR)
    }

    fn make_preview(&mut self, id: PhotoId) -> bool {
        let offered = matches!(self.older_preview(id), Some(OlderPreview::Make { .. }));
        if offered {
            self.older = Some(OlderPreview::Making);
        }
        offered
    }

    fn kept_offline(&self, id: PhotoId) -> bool {
        self.kept.contains(&id)
    }

    fn keep_offline(&mut self, id: PhotoId, keep: bool) -> Result<(), Left> {
        self.kept.retain(|other| *other != id);
        if keep {
            self.kept.push(id);
        }
        Ok(())
    }

    fn trash(&mut self, ids: &[PhotoId]) -> Result<(), Left> {
        for id in ids {
            if !self.trashed.contains(id) {
                self.trashed.push(*id);
            }
        }
        Ok(())
    }

    fn restore(&mut self, ids: &[PhotoId]) -> Result<(), Left> {
        self.trashed.retain(|id| !ids.contains(id));
        Ok(())
    }
}

/// A library of `count` photos, 40 to a day: what the grid's virtual rows are measured with.
/// Not the board's content: it is never drawn in a gated frame; only the tests build one.
#[cfg_attr(not(test), allow(dead_code))]
pub struct LargePhotos {
    count: usize,
}

#[cfg_attr(not(test), allow(dead_code))]
impl LargePhotos {
    pub const PER_DAY: usize = 40;

    pub fn new(count: usize) -> LargePhotos {
        LargePhotos { count }
    }
}

impl PhotosSource for LargePhotos {
    fn devices(&self) -> Vec<Device> {
        Vec::new()
    }
    fn folders(&self) -> Vec<Folder> {
        Vec::new()
    }
    fn set_shown(&mut self, _: SourceRef, _: bool) {}
    fn totals(&self, _: Option<usize>) -> Totals {
        Totals {
            photos: self.count as u64,
            videos: 0,
            bytes: 0,
        }
    }
    fn backup_status(&self) -> Option<BackupStatus> {
        None
    }
    fn origin(&self) -> String {
        String::new()
    }
    fn days(&self, _: Option<usize>) -> Vec<Day> {
        (0..self.count.div_ceil(LargePhotos::PER_DAY))
            .map(|day| Day {
                title: format!("Day {}", day + 1),
                len: (self.count - day * LargePhotos::PER_DAY).min(LargePhotos::PER_DAY),
            })
            .collect()
    }
    fn photo(&self, _: Option<usize>, day: usize, index: usize) -> Option<Photo> {
        let n = day * LargePhotos::PER_DAY + index;
        (index < LargePhotos::PER_DAY && n < self.count).then_some(Photo {
            id: PhotoId(n as u64),
            kind: Kind::Photo,
            uploading: false,
            bytes: MB,
        })
    }
    fn thumbnail(&self, id: PhotoId, shape: Shape) -> Option<Pixels> {
        Some(sample((id.0 % 6) as u8 + 1, shape))
    }
    fn viewing(&self, _: PhotoId) -> Option<Viewing> {
        None
    }
    fn details(&self, _: PhotoId) -> Vec<Detail> {
        Vec::new()
    }
    fn kept_offline(&self, _: PhotoId) -> bool {
        false
    }
    fn keep_offline(&mut self, _: PhotoId, _: bool) -> Result<(), Left> {
        Ok(())
    }
    fn trash(&mut self, _: &[PhotoId]) -> Result<(), Left> {
        Ok(())
    }
    fn restore(&mut self, _: &[PhotoId]) -> Result<(), Left> {
        Ok(())
    }
}

/// The source of a build that ships before the engine lane has wired Photos: it answers
/// nothing, and the view draws the shell's "not built yet" frame instead of sample photos.
#[allow(dead_code)]
pub struct Unwired;

impl PhotosSource for Unwired {
    fn wired(&self) -> bool {
        false
    }
    fn devices(&self) -> Vec<Device> {
        Vec::new()
    }
    fn folders(&self) -> Vec<Folder> {
        Vec::new()
    }
    fn set_shown(&mut self, _source: SourceRef, _shown: bool) {}
    fn totals(&self, _device: Option<usize>) -> Totals {
        Totals::default()
    }
    fn backup_status(&self) -> Option<BackupStatus> {
        None
    }
    fn origin(&self) -> String {
        String::new()
    }
    fn days(&self, _device: Option<usize>) -> Vec<Day> {
        Vec::new()
    }
    fn photo(&self, _device: Option<usize>, _day: usize, _index: usize) -> Option<Photo> {
        None
    }
    fn thumbnail(&self, _id: PhotoId, _shape: Shape) -> Option<Pixels> {
        None
    }
    fn viewing(&self, _id: PhotoId) -> Option<Viewing> {
        None
    }
    fn details(&self, _id: PhotoId) -> Vec<Detail> {
        Vec::new()
    }
    fn kept_offline(&self, _id: PhotoId) -> bool {
        false
    }
    fn keep_offline(&mut self, _id: PhotoId, _keep: bool) -> Result<(), Left> {
        Err(Left::Unavailable)
    }
    fn trash(&mut self, _ids: &[PhotoId]) -> Result<(), Left> {
        Err(Left::Unavailable)
    }
    fn restore(&mut self, _ids: &[PhotoId]) -> Result<(), Left> {
        Err(Left::Unavailable)
    }
}
