//! The upgrade of a lower photo preview (dm-160 declares it, dm-162 fills it): the original (a local copy, or downloaded
//! into memory) decoded at the setting's px, a preview made at it, sealed, stored on the server and kept here
//! ([`Engine::remake_preview_for`]).
//!
//! One upgrade runs at a time, on its own thread. A start for another photo waits behind it: at most [`WAITING_MAX`]
//! wait, and the oldest is dropped (it is Idle again) when one more comes. A lock, a sign-out or another account ends
//! the running one and empties the line ([`Upgrader::stop_all`], and every look at the session turn).
//!
//! The original is a `Zeroizing` buffer in memory: never written to a file, wiped when the decode is done. A HEIC or a
//! RAW is decoded in the confined helper (macOS: the Office service's ImageIO, Windows: the media helper), a JPEG, PNG
//! or WebP by the engine's own decoder.
//!
//! Must not: log a name, a path, an id or a byte value. A failure carries a kind only.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use beebeeb_engine::account::SessionGeneration;
use beebeeb_engine::app::photo_previews_api::PreviewsRefused;
use beebeeb_engine::app::viewer_api::OpenFileError;
use beebeeb_engine::app::{CredentialStores, Engine};
use beebeeb_engine::photo_previews::encode::{self, Upright};
use beebeeb_engine::photo_previews::PreviewSetting;
use zeroize::Zeroizing;

#[cfg(test)]
#[path = "preview_upgrade_tests.rs"]
mod tests;

/// The largest original that is held in memory for an upgrade (the viewer's own limit, `photos.rs`).
pub const ORIGINAL_MAX: u64 = 256 * 1024 * 1024;

/// How many starts wait behind the running one.
pub const WAITING_MAX: usize = 3;

/// Where the original comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpgradeFrom {
    /// The copy in the sync folder on this PC.
    LocalCopy,
    /// Downloaded into memory.
    Download,
}

/// Why an upgrade did not finish. Fixed words only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpgradeFailed {
    /// No network.
    Offline,
    /// Beebeeb refused the preview, or the session ended.
    Refused,
    /// The file is not this account's here (not synced, no access, or changed meanwhile).
    NotYours,
    /// The original is over [`ORIGINAL_MAX`].
    TooLarge,
    /// The original did not decode.
    Undecodable,
}

/// Where one file's upgrade is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpgradeState {
    Idle,
    Running { done: u64, total: u64 },
    Done,
    Failed(UpgradeFailed),
}

/// The upgrades of lower previews, one per file.
pub trait PreviewUpgrades {
    /// Start upgrading `file_id` to `setting`'s px; `false`: nothing was started (nothing is signed in, or no px).
    fn start(&self, file_id: &str, setting: PreviewSetting, from: UpgradeFrom) -> bool;
    fn state(&self, file_id: &str) -> UpgradeState;
}

/// Starts nothing, answers Idle.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoUpgrades;

impl PreviewUpgrades for NoUpgrades {
    fn start(&self, _file_id: &str, _setting: PreviewSetting, _from: UpgradeFrom) -> bool {
        false
    }

    fn state(&self, _file_id: &str) -> UpgradeState {
        UpgradeState::Idle
    }
}

/// What the engine knows of the file that is upgraded.
pub struct OriginalFacts {
    pub name: String,
    /// The version the local state holds (what `remake_preview_for` checks).
    pub version: i64,
    pub bytes: u64,
}

/// What the job asks of the engine. The app's is [`EngineUpgrades`]; a test's is a fake.
pub trait UpgradeEngine: Send + Sync + 'static {
    /// The session turn. Never waits.
    fn session(&self) -> SessionGeneration;
    /// A session is in memory (not locked, not signed out). Never waits.
    fn signed_in(&self) -> bool;
    fn facts(&self, session: SessionGeneration, file_id: &str) -> Option<OriginalFacts>;
    /// The copy on this PC, read. `None`: none, or not readable. No network.
    fn local_copy(&self, session: SessionGeneration, file_id: &str, max: u64) -> Option<Zeroizing<Vec<u8>>>;
    /// Download into memory; `progress(done, total)`; `cancel` stops it.
    fn download(
        &self,
        file_id: &str,
        max: u64,
        progress: &(dyn Fn(u64, u64) + Send + Sync + 'static),
        cancel: &AtomicBool,
    ) -> Result<Zeroizing<Vec<u8>>, UpgradeFailed>;
    /// Make, seal, send and keep the preview at `px`.
    fn remake(
        &self,
        session: SessionGeneration,
        file_id: &str,
        version: i64,
        upright: &Upright,
        px: u32,
    ) -> Result<(), UpgradeFailed>;
    /// Wake the window: a state moved.
    fn wake(&self);
}

/// Turns the original into the upright picture the preview is made of.
pub trait UpgradeDecoder: Send + Sync + 'static {
    /// `bytes` (named `name`) at most `px` a side. `None`: it did not decode. BLOCKS: a helper; a worker's.
    fn decode(&self, bytes: &[u8], name: &str, px: u32) -> Option<Upright>;
}

#[derive(Clone)]
struct Queued {
    file_id: String,
    setting: PreviewSetting,
    from: UpgradeFrom,
}

struct Running {
    number: u64,
    file_id: String,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
struct Inner {
    session: Option<SessionGeneration>,
    numbers: u64,
    running: Option<Running>,
    waiting: VecDeque<Queued>,
    states: HashMap<String, UpgradeState>,
}

struct Shared<E: UpgradeEngine, D: UpgradeDecoder> {
    engine: Arc<E>,
    decoder: Arc<D>,
    inner: Mutex<Inner>,
}

/// The upgrades on an engine and a decoder.
pub struct Upgrader<E: UpgradeEngine, D: UpgradeDecoder> {
    shared: Arc<Shared<E, D>>,
}

impl<E: UpgradeEngine, D: UpgradeDecoder> Upgrader<E, D> {
    pub fn new(engine: Arc<E>, decoder: Arc<D>) -> Self {
        Self {
            shared: Arc::new(Shared {
                engine,
                decoder,
                inner: Mutex::new(Inner::default()),
            }),
        }
    }

    /// Lock, sign-out, account switch: the running upgrade is stopped, the line and every state are wiped.
    pub fn stop_all(&self) {
        let mut inner = self.shared.lock();
        wipe(&mut inner);
        inner.session = Some(self.shared.engine.session());
    }
}

impl<E: UpgradeEngine, D: UpgradeDecoder> Shared<E, D> {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Everything held goes when the session turned or is gone.
    fn look(&self, inner: &mut Inner) {
        let now = self.engine.session();
        if inner.session != Some(now) || !self.engine.signed_in() {
            wipe(inner);
            inner.session = Some(now);
        }
    }

    /// Starts the next waiting one, if none runs.
    fn go(self: &Arc<Self>, inner: &mut Inner) {
        while inner.running.is_none() {
            let Some(job) = inner.waiting.pop_front() else { return };
            inner.numbers += 1;
            let number = inner.numbers;
            let cancel = Arc::new(AtomicBool::new(false));
            let Some(session) = inner.session else { return };
            inner.running = Some(Running {
                number,
                file_id: job.file_id.clone(),
                cancel: cancel.clone(),
            });
            inner
                .states
                .insert(job.file_id.clone(), UpgradeState::Running { done: 0, total: 0 });
            let me = self.clone();
            let id = job.file_id.clone();
            let started = std::thread::Builder::new()
                .name("preview-upgrade".into())
                .spawn(move || {
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        me.work(number, session, &job, &cancel)
                    }))
                    .unwrap_or(Err(UpgradeFailed::Refused));
                    me.finish(number, &cancel, outcome);
                });
            if started.is_err() {
                inner.running = None;
                inner.states.insert(id, UpgradeState::Failed(UpgradeFailed::Refused));
            }
        }
    }

    fn alive(&self, session: SessionGeneration, cancel: &AtomicBool) -> bool {
        let ok = !cancel.load(Ordering::SeqCst) && self.engine.session() == session && self.engine.signed_in();
        if !ok {
            cancel.store(true, Ordering::SeqCst);
        }
        ok
    }

    fn work(
        self: &Arc<Self>,
        number: u64,
        session: SessionGeneration,
        job: &Queued,
        cancel: &Arc<AtomicBool>,
    ) -> Result<(), UpgradeFailed> {
        let engine = &self.engine;
        let facts = engine.facts(session, &job.file_id).ok_or(UpgradeFailed::NotYours)?;
        if facts.bytes > ORIGINAL_MAX {
            return Err(UpgradeFailed::TooLarge);
        }
        if !self.alive(session, cancel) {
            return Err(UpgradeFailed::Refused);
        }
        let local = match job.from {
            UpgradeFrom::LocalCopy => engine.local_copy(session, &job.file_id, ORIGINAL_MAX),
            UpgradeFrom::Download => None,
        };
        let original = match local {
            Some(bytes) => bytes,
            // No copy here (freed, or never kept): the download is the way left.
            None => {
                let me = self.clone();
                let flag = cancel.clone();
                let id = job.file_id.clone();
                let progress = move |done: u64, total: u64| {
                    if !me.alive(session, &flag) {
                        return;
                    }
                    let mut inner = me.lock();
                    if inner.running.as_ref().is_some_and(|run| run.number == number) {
                        inner.states.insert(id.clone(), UpgradeState::Running { done, total });
                    }
                    drop(inner);
                    me.engine.wake();
                };
                engine.download(&job.file_id, ORIGINAL_MAX, &progress, cancel)?
            }
        };
        if !self.alive(session, cancel) {
            return Err(UpgradeFailed::Refused);
        }
        let upright = self
            .decoder
            .decode(&original, &facts.name, job.setting.px)
            .ok_or(UpgradeFailed::Undecodable)?;
        drop(original);
        // A lock while it decoded: nothing is sent.
        if !self.alive(session, cancel) {
            return Err(UpgradeFailed::Refused);
        }
        engine.remake(session, &job.file_id, facts.version, &upright, job.setting.px)
    }

    fn finish(self: &Arc<Self>, number: u64, cancel: &AtomicBool, outcome: Result<(), UpgradeFailed>) {
        let mut inner = self.lock();
        if inner.running.as_ref().is_some_and(|run| run.number == number) {
            // Stopped (a lock, a wipe): nothing is said of it.
            let stopped = cancel.load(Ordering::SeqCst);
            let run = inner.running.take();
            if let Some(run) = run {
                if stopped {
                    inner.states.remove(&run.file_id);
                } else {
                    let state = match outcome {
                        Ok(()) => UpgradeState::Done,
                        Err(kind) => UpgradeState::Failed(kind),
                    };
                    inner.states.insert(run.file_id, state);
                }
            }
            self.look(&mut inner);
            self.go(&mut inner);
        }
        drop(inner);
        self.engine.wake();
    }
}

/// Stops the running one and forgets the line and the states.
fn wipe(inner: &mut Inner) {
    if let Some(run) = inner.running.take() {
        run.cancel.store(true, Ordering::SeqCst);
    }
    inner.waiting.clear();
    inner.states.clear();
}

impl<E: UpgradeEngine, D: UpgradeDecoder> PreviewUpgrades for Upgrader<E, D> {
    fn start(&self, file_id: &str, setting: PreviewSetting, from: UpgradeFrom) -> bool {
        if setting.px == 0 || !self.shared.engine.signed_in() {
            return false;
        }
        let mut inner = self.shared.lock();
        self.shared.look(&mut inner);
        if inner.running.as_ref().is_some_and(|run| run.file_id == file_id)
            || inner.waiting.iter().any(|queued| queued.file_id == file_id)
        {
            return true;
        }
        inner.states.remove(file_id);
        inner.waiting.push_back(Queued {
            file_id: file_id.to_string(),
            setting,
            from,
        });
        while inner.waiting.len() > WAITING_MAX {
            // The oldest of the waiting ones is dropped.
            if inner.running.is_some() {
                if let Some(dropped) = inner.waiting.pop_front() {
                    inner.states.remove(&dropped.file_id);
                }
            } else {
                break;
            }
        }
        self.shared.go(&mut inner);
        true
    }

    fn state(&self, file_id: &str) -> UpgradeState {
        let mut inner = self.shared.lock();
        self.shared.look(&mut inner);
        inner.states.get(file_id).copied().unwrap_or(UpgradeState::Idle)
    }
}

/// The app's engine, as the job asks of it.
pub struct EngineUpgrades<C: CredentialStores>(pub Arc<Engine<C>>);

fn open_failed(error: OpenFileError) -> UpgradeFailed {
    match error {
        OpenFileError::Offline => UpgradeFailed::Offline,
        OpenFileError::TooLarge { .. } | OpenFileError::OverLimit => UpgradeFailed::TooLarge,
        OpenFileError::NotYours
        | OpenFileError::NothingSynced
        | OpenFileError::NotFound
        | OpenFileError::NoAccess
        | OpenFileError::ChangedWhileOpening => UpgradeFailed::NotYours,
        _ => UpgradeFailed::Refused,
    }
}

fn previews_failed(error: PreviewsRefused) -> UpgradeFailed {
    match error {
        PreviewsRefused::Offline => UpgradeFailed::Offline,
        _ => UpgradeFailed::Refused,
    }
}

impl<C: CredentialStores> UpgradeEngine for EngineUpgrades<C> {
    fn session(&self) -> SessionGeneration {
        self.0.session_turn()
    }

    fn signed_in(&self) -> bool {
        self.0.has_session()
    }

    fn facts(&self, session: SessionGeneration, file_id: &str) -> Option<OriginalFacts> {
        if self.0.session_turn() != session {
            return None;
        }
        let library = self.0.photos_library().ok()?;
        let photo = library
            .photos
            .iter()
            .find(|photo| photo.id == file_id && !photo.video)?;
        Some(OriginalFacts {
            name: photo.name.clone(),
            version: photo.versions,
            bytes: photo.bytes,
        })
    }

    fn local_copy(&self, session: SessionGeneration, file_id: &str, max: u64) -> Option<Zeroizing<Vec<u8>>> {
        self.0
            .local_picture_copy_for(session, file_id, max)
            .ok()
            .flatten()?
            .read()
    }

    fn download(
        &self,
        file_id: &str,
        max: u64,
        progress: &(dyn Fn(u64, u64) + Send + Sync + 'static),
        cancel: &AtomicBool,
    ) -> Result<Zeroizing<Vec<u8>>, UpgradeFailed> {
        self.0
            .open_file_in_memory(file_id, max, progress, cancel)
            .map(|opened| opened.bytes)
            .map_err(open_failed)
    }

    fn remake(
        &self,
        session: SessionGeneration,
        file_id: &str,
        version: i64,
        upright: &Upright,
        px: u32,
    ) -> Result<(), UpgradeFailed> {
        self.0
            .remake_preview_for(session, file_id, version, upright, px)
            .map(|_| ())
            .map_err(previews_failed)
    }

    fn wake(&self) {
        self.0.wake_host();
    }
}

/// The app's decoder: a HEIC or a RAW in the confined helper, the rest by the engine's.
pub struct HostDecoder;

impl UpgradeDecoder for HostDecoder {
    fn decode(&self, bytes: &[u8], name: &str, px: u32) -> Option<Upright> {
        if super::media::HelperPicture::of_name(name).is_some() {
            return helper_decode(bytes, name, px).and_then(upright_of);
        }
        if !encode::decodable(name) {
            return None;
        }
        encode::decode(bytes).ok()
    }
}

/// A decoded picture (RGBA, already upright) as the engine's [`Upright`], through an in-memory PNG that is wiped.
fn upright_of(picture: super::thumbs::Thumbs) -> Option<Upright> {
    let mut png_bytes = Zeroizing::new(Vec::with_capacity(picture.rgba.len() / 2));
    {
        let mut encoder = png::Encoder::new(&mut *png_bytes, picture.width, picture.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(&picture.rgba).ok()?;
        writer.finish().ok()?;
    }
    encode::decode(&png_bytes).ok()
}

#[cfg(target_os = "macos")]
fn helper_decode(bytes: &[u8], name: &str, px: u32) -> Option<super::thumbs::Thumbs> {
    use beebeeb_office_protocol::office::PictureKind;
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    let kind = match ext.as_str() {
        "heic" => PictureKind::Heic,
        "heif" => PictureKind::Heif,
        "dng" => PictureKind::Dng,
        "cr2" => PictureKind::Cr2,
        "cr3" => PictureKind::Cr3,
        "nef" => PictureKind::Nef,
        "arw" => PictureKind::Arw,
        "raf" => PictureKind::Raf,
        "orf" => PictureKind::Orf,
        "rw2" => PictureKind::Rw2,
        _ => return None,
    };
    super::thumbs::mac::decode_at(bytes, kind, px)
}

#[cfg(not(target_os = "macos"))]
fn helper_decode(bytes: &[u8], _name: &str, px: u32) -> Option<super::thumbs::Thumbs> {
    let decoded = super::media::decode_picture(bytes, px).ok()?;
    (decoded.width > 0 && decoded.height > 0).then(|| super::thumbs::Thumbs {
        width: decoded.width,
        height: decoded.height,
        rgba: decoded.rgba,
    })
}
