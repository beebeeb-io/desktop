//! A Sync anyway kept over a restart: written to the settings of this computer (not of an account) when a lift
//! begins, removed when it ends, on a thread of its own so the tick never waits for the disk. A settings file that
//! cannot be read or written leaves the lift in memory only.
//!
//! The network of a metered lift is never written by name: it is hashed with a random value of this computer, and
//! the hashes are what [`Anyway::apply`] compares.

use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Anyway, PausedFor, PowerState};
use crate::config::DesktopConfig;
use crate::identity::EngineIdentity;

/// The lift as `desktop.toml` holds it. `hold` is [`PausedFor::code`], as text, so a value that is not known here
/// never stops the settings from being read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptLift {
    pub hold: String,
    /// The hash of the network of a metered lift.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
}

impl Anyway {
    /// What of this is written. A metered lift on a network that is not known cannot be told apart from another
    /// one after a restart, so it is not.
    fn kept(&self) -> Option<KeptLift> {
        match self {
            Anyway::Lifting { hold, connection } if *hold == PausedFor::BatterySaver || connection.is_some() => {
                Some(KeptLift {
                    hold: hold.code().to_string(),
                    connection: connection.clone(),
                })
            }
            _ => None,
        }
    }

    /// The lift a start takes up. [`Anyway::apply`] then ends it unless the same hold stands, on the same network.
    fn from_kept(kept: Option<&KeptLift>) -> Self {
        let Some(kept) = kept else {
            return Anyway::Off;
        };
        let hold = [PausedFor::Metered, PausedFor::BatterySaver]
            .into_iter()
            .find(|hold| hold.code() == kept.hold);
        match hold {
            Some(hold) if hold == PausedFor::BatterySaver || kept.connection.is_some() => Anyway::Lifting {
                hold,
                connection: kept.connection.clone(),
            },
            _ => Anyway::Off,
        }
    }
}

/// `os`, with the name of its network replaced by the hash of it.
struct Hashed<'a> {
    os: &'a dyn PowerState,
    salt: &'a str,
}

impl PowerState for Hashed<'_> {
    fn network_metered(&self) -> bool {
        self.os.network_metered()
    }
    fn battery_saver(&self) -> bool {
        self.os.battery_saver()
    }
    fn connection(&self) -> Option<String> {
        self.os.connection().map(|name| {
            let mut hasher = Sha256::new();
            hasher.update(self.salt.as_bytes());
            hasher.update([0]);
            hasher.update(name.as_bytes());
            hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
        })
    }
}

struct State {
    anyway: Anyway,
    /// The random value of this computer: the settings' one, else made when first needed.
    salt: Option<String>,
}

impl State {
    fn salt(&mut self) -> String {
        self.salt
            .get_or_insert_with(|| format!("{:032x}", rand::random::<u128>()))
            .clone()
    }
}

static STATE: Mutex<State> = Mutex::new(State {
    anyway: Anyway::Off,
    salt: None,
});

/// Whose settings file it is: set by [`restore`]. Before that nothing is written.
static HOME: OnceLock<&'static EngineIdentity> = OnceLock::new();

/// One write at a time, each of what stands when it runs: a late one never puts an ended lift back.
static SAVING: Mutex<()> = Mutex::new(());

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The start: takes up the lift the settings hold, once for the life of the program.
pub fn restore(identity: &'static EngineIdentity) {
    if HOME.set(identity).is_err() {
        return;
    }
    let Ok(config) = DesktopConfig::load_for(identity) else {
        return;
    };
    let mut state = state();
    if state.anyway == Anyway::Off {
        state.anyway = Anyway::from_kept(config.sync_anyway_lift.as_ref());
        state.salt = config.sync_anyway_salt.or(state.salt.take());
    }
}

/// The person pressed Sync anyway: the next tick lifts the hold that stands (if one does), until it changes.
pub fn sync_anyway() {
    let mut state = state();
    if state.anyway == Anyway::Off {
        state.anyway = Anyway::Asked;
    }
}

/// `hold` less what a Sync anyway lifts, keeping the settings in step with a lift that began or ended.
pub(super) fn apply(hold: Option<PausedFor>, os: &dyn PowerState) -> Option<PausedFor> {
    let (held, changed) = {
        let mut state = state();
        let salt = state.salt();
        let before = state.anyway.kept();
        let held = state.anyway.apply(hold, &Hashed { os, salt: &salt });
        (held, state.anyway.kept() != before)
    };
    if changed {
        save_soon();
    }
    held
}

fn save_soon() {
    let Some(identity) = HOME.get().copied() else {
        return;
    };
    let started = std::thread::Builder::new()
        .name("sync-anyway".to_string())
        .spawn(move || {
            let _one = SAVING.lock().unwrap_or_else(PoisonError::into_inner);
            let (lift, salt) = {
                let state = state();
                (state.anyway.kept(), state.salt.clone())
            };
            if DesktopConfig::update_for(identity, |config| (put(config, lift, salt), ())).is_err() {
                tracing::warn!("the choice to sync anyway could not be saved");
            }
        });
    if started.is_err() {
        tracing::warn!("the choice to sync anyway could not be saved");
    }
}

/// Puts `lift` in `config`; whether that changed it.
fn put(config: &mut DesktopConfig, lift: Option<KeptLift>, salt: Option<String>) -> bool {
    let salt = if lift.is_some() {
        salt
    } else {
        config.sync_anyway_salt.clone()
    };
    let changed = config.sync_anyway_lift != lift || config.sync_anyway_salt != salt;
    config.sync_anyway_lift = lift;
    config.sync_anyway_salt = salt;
    changed
}

#[cfg(test)]
mod tests {
    use super::super::{FakePower, decide};
    use super::*;

    const SALT: &str = "salt";

    fn on(metered: bool, saver: bool, connection: &str) -> FakePower {
        FakePower {
            metered,
            saver,
            connection: Some(connection.to_string()),
        }
    }

    fn tick(anyway: &mut Anyway, os: &FakePower) -> Option<PausedFor> {
        anyway.apply(decide(Some(true), os), &Hashed { os, salt: SALT })
    }

    /// A Sync anyway on `os`, written to a settings file and read back as a start reads it.
    fn after_a_restart(os: &FakePower) -> (Anyway, String) {
        let mut anyway = Anyway::Asked;
        assert_eq!(tick(&mut anyway, os), None);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.toml");
        DesktopConfig::update_at(&path, |config| (put(config, anyway.kept(), Some(SALT.to_string())), ())).unwrap();
        let read = DesktopConfig::load_from(&path).unwrap();
        (
            Anyway::from_kept(read.sync_anyway_lift.as_ref()),
            std::fs::read_to_string(&path).unwrap(),
        )
    }

    #[test]
    fn a_lift_is_kept_over_a_start_without_the_name_of_the_network() {
        let phone = on(true, false, "Phone hotspot");
        let (mut anyway, text) = after_a_restart(&phone);
        assert_eq!(tick(&mut anyway, &phone), None);
        assert!(!text.contains("Phone hotspot"));
        let low = on(false, true, "Home");
        let (mut anyway, _) = after_a_restart(&low);
        assert_eq!(tick(&mut anyway, &low), None);
    }

    #[test]
    fn a_kept_lift_holds_once_the_mode_was_off() {
        let low = on(false, true, "Home");
        let (mut anyway, _) = after_a_restart(&low);
        assert_eq!(tick(&mut anyway, &on(false, false, "Home")), None);
        assert_eq!(anyway.kept(), None);
        assert_eq!(tick(&mut anyway, &low), Some(PausedFor::BatterySaver));
    }

    #[test]
    fn a_kept_lift_holds_on_another_network() {
        let (mut anyway, _) = after_a_restart(&on(true, false, "Phone hotspot"));
        assert_eq!(
            tick(&mut anyway, &on(true, false, "Train wifi")),
            Some(PausedFor::Metered)
        );
        assert_eq!(anyway.kept(), None);
    }

    #[test]
    fn a_settings_file_that_does_not_read_holds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("desktop.toml");
        std::fs::write(&path, "sync_anyway_lift = [").unwrap();
        let read = DesktopConfig::load_from(&path);
        assert!(read.is_err());
        let mut anyway = Anyway::from_kept(read.ok().and_then(|config| config.sync_anyway_lift).as_ref());
        assert_eq!(
            tick(&mut anyway, &on(false, true, "Home")),
            Some(PausedFor::BatterySaver)
        );
    }
}
