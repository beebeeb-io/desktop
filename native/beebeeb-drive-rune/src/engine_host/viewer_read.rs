//! Where an open file's bytes come from: the copy on this PC, when the local state says it is here, it really is,
//! and the engine says it is not behind the version Beebeeb has (`LocalCopy::Behind`); else the download.

use super::*;

/// What the local state said of the file's copy on this PC when the file was opened.
#[derive(Clone, Copy)]
pub(super) struct Recorded {
    /// Its bytes are here (`OpenFileFacts::on_this_pc`).
    pub(super) here: bool,
    /// The copy here is not settled with Beebeeb's version (`OpenFileFacts::unsettled_here`).
    pub(super) unsettled: bool,
}

fn ms_since(at: std::time::Instant) -> u64 {
    u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// What a read of the file's bytes came to: [`read_for`].
pub(super) struct Read {
    /// The session the bytes were read for.
    pub(super) session: SessionGeneration,
    pub(super) bytes: zeroize::Zeroizing<Vec<u8>>,
    /// Where they came from.
    pub(super) origin: Origin,
    /// `Some`: the bytes are the staged copy of a save that is waiting for its upload (the person saved the file
    /// here, and Beebeeb has not got it yet): the newest they saved, which no other copy of the file holds.
    pub(super) staged: Option<StagedSave>,
}

/// The file's bytes: the copy on this PC when the local state says it is here and it really is (no network at
/// all), else the download. The answer says which, and the session the bytes were read for. The buffer is the
/// engine's own, wiped when it is dropped. At most `max_bytes` are read (`IN_MEMORY_MAX` for the viewer's own kinds,
/// the Office contract's limit for an Office file).
///
/// The origin never says more than is known: a copy in sync by the local state is only that while sync runs
/// (with sync off nothing has compared it with Beebeeb since), and Beebeeb's version of a file whose copy here
/// is not settled with it may not be what is on this PC.
pub(super) fn read<E: ViewerEngine>(
    engine: &E,
    file_id: &str,
    recorded: Recorded,
    max_bytes: u64,
    progress: &(dyn Fn(u64, u64) + Send + Sync + 'static),
    cancel: &AtomicBool,
) -> Result<(SessionGeneration, zeroize::Zeroizing<Vec<u8>>, Origin), OpenFileError> {
    read_for(engine, file_id, recorded, None, max_bytes, progress, cancel)
        .map(|read| (read.session, read.bytes, read.origin))
}

/// [`read`], for the viewer's opening `opening` (the engine's epoch, [`ViewerEngine::begin_opening`]) when there is
/// one: a copy that is the staged copy of a save waiting for its upload is then carried on by that opening (its
/// saves go after it, and its landing is the opening's own), and the answer says it was read from there.
pub(super) fn read_for<E: ViewerEngine>(
    engine: &E,
    file_id: &str,
    recorded: Recorded,
    opening: Option<u64>,
    max_bytes: u64,
    progress: &(dyn Fn(u64, u64) + Send + Sync + 'static),
    cancel: &AtomicBool,
) -> Result<Read, OpenFileError> {
    let mut behind = false;
    // Dm-226: why an open went to the server, as words only (never a name, id or path).
    let mut why = if recorded.here {
        ""
    } else {
        "local state: no copy on this PC"
    };
    let began = std::time::Instant::now();
    let mut local_ms = 0;
    if recorded.here {
        let local = match opening {
            Some(opening) => engine.local_for(file_id, max_bytes, cancel, opening),
            None => engine.local(file_id, max_bytes, cancel),
        };
        local_ms = ms_since(began);
        match local? {
            LocalCopy::Opened(copy) => {
                // Dm-211: where the time of "bytes in hand" goes: `ms` is the engine's whole local read (state
                // lookup, session key, the file read). Numbers only, nothing of the file.
                tracing::info!(
                    ms = local_ms,
                    kb = copy.bytes.len() as u64 / 1024,
                    "office open: bytes in hand, local read"
                );
                let origin = match copy.copy {
                    OnThisPc::NotSentYet => Origin::ThisPc { unsent: true },
                    OnThisPc::InSync if engine.is_syncing() => Origin::ThisPc { unsent: false },
                    OnThisPc::InSync => Origin::ThisPcSyncOff,
                };
                return Ok(Read {
                    session: copy.session,
                    bytes: copy.bytes,
                    origin,
                    staged: copy.staged,
                });
            }
            // Not wholly on this PC after all, and in sync: the download is the way.
            LocalCopy::NotHere => why = "engine: no readable copy (NotHere)",
            // Behind the version Beebeeb has now (the engine's rule): Beebeeb's, said as not this PC's copy.
            LocalCopy::Behind => {
                behind = true;
                why = "engine: copy not provably the current version";
            }
        }
    }
    tracing::info!(why, "open: read goes to the server");
    eprintln!("open: read goes to the server: {why}");
    let fetching = std::time::Instant::now();
    let opened = engine.fetch(file_id, max_bytes, progress, cancel)?;
    tracing::info!(
        ms = local_ms,
        fetch_ms = ms_since(fetching),
        "office open: bytes in hand, download"
    );
    // A copy here with a change of its own not settled says the most: Beebeeb's version is not what is on this PC.
    // Only then is a copy behind it said as one this PC could not confirm (delta check of desktop#432, round 3).
    let origin = if recorded.unsettled {
        Origin::BeebeebNotThisPcs
    } else if behind {
        Origin::BeebeebUnconfirmedHere
    } else {
        Origin::Beebeeb
    };
    Ok(Read {
        session: opened.session,
        bytes: opened.bytes,
        origin,
        staged: None,
    })
}
