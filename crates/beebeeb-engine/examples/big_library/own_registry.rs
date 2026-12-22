//! Windows: this process's own `HKEY_CURRENT_USER`. The engine writes its two Explorer classes there under fixed ids,
//! and its stop removes them; an installed test build of the app uses the same ids for the same user, and would lose
//! them to a run of this tool. So the key is replaced, for this process alone, by an empty one that goes at the end.

use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_ALL_ACCESS, REG_OPTION_NON_VOLATILE, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW,
    RegOverridePredefKey,
};
use windows::core::{HSTRING, PCWSTR};

pub struct OwnRegistry {
    name: HSTRING,
    key: HKEY,
}

impl OwnRegistry {
    pub fn new() -> windows::core::Result<Self> {
        let name = HSTRING::from(format!("Software\\Beebeeb big library {}", std::process::id()));
        let mut key = HKEY::default();
        // SAFETY: `name` and `key` outlive the calls; the key is this run's own.
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &name,
                0,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_ALL_ACCESS,
                None,
                &mut key,
                None,
            )
            .ok()?;
            let own = Self { name, key };
            RegOverridePredefKey(HKEY_CURRENT_USER, key).ok()?;
            Ok(own)
        }
    }
}

impl Drop for OwnRegistry {
    fn drop(&mut self) {
        // SAFETY: gives the real key back first, then removes the one this run made, by its own name.
        let gone = unsafe {
            let _ = RegOverridePredefKey(HKEY_CURRENT_USER, HKEY::default());
            let _ = RegCloseKey(self.key);
            RegDeleteTreeW(HKEY_CURRENT_USER, &self.name).ok()
        };
        if let Err(error) = gone {
            eprintln!("big_library: the registry key of this run is still there: {error}");
        }
    }
}
