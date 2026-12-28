//! The sync root's registration, split out of `windows_cf/mod.rs` (LD-0105: the file-size ratchet):
//! who registers (the app's provider, or a test's [`QA_PROVIDER`]), the Win32 hydration policy and
//! its read-back (LD-0105 S7), the Explorer registration's stable Id, and whether an existing
//! Explorer registration is kept ([`shell_step`]: always).

use std::os::windows::ffi::OsStrExt;

use windows::Win32::Storage::CloudFilters::*;
use windows::core::*;

use super::PROVIDER_VERSION;

/// Who registers a sync root: the name and version Windows shows, and the provider GUID.
#[derive(Debug, Clone, Copy)]
pub struct SyncProvider {
    pub name: &'static str,
    pub version: &'static str,
    pub guid: GUID,
}

/// The app's own provider, from its identity: the real app and the test build register under
/// different names and GUIDs, so a test build never takes over the real app's sync root. Never used by
/// a unit test (LD-0105 rule: a test registers its own root with [`QA_PROVIDER`], so nothing a test does
/// can touch the person's Beebeeb registration).
pub fn app_provider(identity: &'static crate::identity::EngineIdentity) -> SyncProvider {
    SyncProvider {
        name: identity.cloud_files_provider_name(),
        version: PROVIDER_VERSION,
        guid: GUID::from_u128(identity.cloud_files_provider_guid()),
    }
}

/// The identity every test sync root registers with: its own name and GUID (minted 2026-11-05 for
/// LD-0105, `2e0cdc60-1a9c-48f3-81c9-3e402af235b0`), never the app's.
#[cfg(any(test, feature = "test-support"))]
pub const QA_PROVIDER: SyncProvider = SyncProvider {
    name: "BeebeebQA",
    version: PROVIDER_VERSION,
    guid: GUID::from_u128(0x2e0cdc60_1a9c_48f3_81c9_3e402af235b0),
};

/// Register a TEST sync root (tests only): [`QA_PROVIDER`], today's policies.
#[cfg(test)]
pub(crate) fn register_test_sync_root(sync_root_path: &std::path::Path) -> anyhow::Result<()> {
    register_test_sync_root_with(sync_root_path, HYDRATION_POLICY)
}

/// [`register_test_sync_root`] with a hydration policy of the test's own.
#[cfg(test)]
pub(crate) fn register_test_sync_root_with(
    sync_root_path: &std::path::Path,
    hydration: CF_HYDRATION_POLICY_PRIMARY,
) -> anyhow::Result<()> {
    // 0x80070001 (ERROR_INVALID_FUNCTION) and 0x80070490 (ERROR_NOT_FOUND, "Element not found", for a folder that was
    // made a moment ago) from CfRegisterSyncRoot are a transient shell/filter-driver state on a freshly created folder:
    // retry a few times, then fail with the class named so a flake is not mistaken for a bug.
    let transient = |error: &anyhow::Error| {
        let text = format!("{error:?}").to_lowercase();
        ["80070001", "80070490"].iter().any(|code| text.contains(code))
    };
    let mut last = None;
    for attempt in 0..5u64 {
        match super::register_sync_root_with(sync_root_path, &QA_PROVIDER, hydration) {
            Ok(()) => return Ok(()),
            Err(error) if transient(&error) => {
                last = Some(error);
                std::thread::sleep(std::time::Duration::from_millis(200 * (attempt + 1)));
            }
            Err(error) => return Err(error),
        }
    }
    Err(last.unwrap().context(
        "test fixture: CfRegisterSyncRoot kept failing with 0x80070001 or 0x80070490 (transient environment state, not a product failure)",
    ))
}

/// Repeat-run harness helper (tests only): how many of `roots` still report a Cloud Files registration. A run that
/// leaves any behind makes the next run's registration flake, so fixtures assert this is 0 after cleanup.
#[cfg(any(test, feature = "test-support"))]
#[allow(dead_code)]
pub(crate) fn leftover_sync_roots(roots: &[std::path::PathBuf]) -> usize {
    roots.iter().filter(|root| registered_provider_name(root).is_ok()).count()
}

/// LD-0105 S7 (W1): the Win32 hydration policy. `PROGRESSIVE` completes a reader's IO as soon as its
/// bytes arrive and keeps hydrating in the background; `PARTIAL`, used up to 0.8.21, is documented
/// "not currently supported". Re-registering with `CF_REGISTER_FLAG_UPDATE` on every engine start
/// moves an existing root over in place; no unregister, no provider-version bump (a bump would run
/// the WinRT Unregister, and an unregister deletes every cloud-only placeholder).
pub const HYDRATION_POLICY: CF_HYDRATION_POLICY_PRIMARY = CF_HYDRATION_POLICY_PROGRESSIVE;

/// LD-0105 S7: the Win32 hydration policy read back from Windows after both registrations, so a
/// later step (the streaming path, W2) can tell whether `PROGRESSIVE` really is in effect. `None`
/// until [`connect_root`] has read it; a root whose policy is anything else keeps the whole-file path.
pub(super) static HYDRATION_IN_EFFECT: std::sync::Mutex<Option<(u16, u16)>> = std::sync::Mutex::new(None);

/// LD-0105 S7: is the connected root's hydration policy, as Windows reports it, `PROGRESSIVE` with
/// no modifier? `false` when it was not read.
#[allow(dead_code)] // read by the streaming path (W2)
pub fn progressive_in_effect() -> bool {
    hydration_policy_is_ours(
        *HYDRATION_IN_EFFECT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

/// Pure: is `(primary, modifier)` the policy this build registers?
pub fn hydration_policy_is_ours(read_back: Option<(u16, u16)>) -> bool {
    read_back == Some((HYDRATION_POLICY.0, CF_HYDRATION_POLICY_MODIFIER_NONE.0))
}

/// The Win32 hydration policy `(primary, modifier)` Windows holds for the sync root at `path`
/// (`CfGetSyncRootInfoByPath`, standard info). Reads only; fetches nothing.
pub fn hydration_policy_of(path: &std::path::Path) -> anyhow::Result<(u16, u16)> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // The standard info is a fixed struct followed by the variable-length sync-root identity; 8 KiB
    // holds both (our identity is empty). u64 elements keep the buffer aligned for the struct.
    let mut buffer = vec![0u64; 1024];
    // SAFETY: `wide` is NUL-terminated and outlives the call; the buffer is writable for its stated length.
    unsafe {
        CfGetSyncRootInfoByPath(
            PCWSTR(wide.as_ptr()),
            CF_SYNC_ROOT_INFO_STANDARD,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 8) as u32,
            None,
        )
    }
    .map_err(|e| anyhow::anyhow!("CfGetSyncRootInfoByPath (standard): {e}"))?;
    // SAFETY: on success the buffer starts with a CF_SYNC_ROOT_STANDARD_INFO, and it is 8-byte aligned.
    let info = unsafe { &*(buffer.as_ptr() as *const CF_SYNC_ROOT_STANDARD_INFO) };
    Ok((info.HydrationPolicy.Primary.0, info.HydrationPolicy.Modifier.0))
}

/// The name of the provider Windows has `path` registered to as a Cloud Files sync root, or the HRESULT of the
/// read that failed. Reads only. `sync_root_owner::registration_of` decides what a failure means (two codes say
/// "not a sync root"; any other is not an answer).
pub fn registered_provider_name(path: &std::path::Path) -> std::result::Result<String, i32> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut buffer = vec![0u64; 1024];
    // SAFETY: as in `hydration_policy_of`: a NUL-terminated path and a writable buffer of the stated length.
    unsafe {
        CfGetSyncRootInfoByPath(
            PCWSTR(wide.as_ptr()),
            CF_SYNC_ROOT_INFO_STANDARD,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 8) as u32,
            None,
        )
    }
    .map_err(|error| error.code().0)?;
    // SAFETY: on success the buffer starts with a CF_SYNC_ROOT_STANDARD_INFO, and it is 8-byte aligned.
    let info = unsafe { &*(buffer.as_ptr() as *const CF_SYNC_ROOT_STANDARD_INFO) };
    let name = info.ProviderName;
    let len = name.iter().position(|unit| *unit == 0).unwrap_or(name.len());
    Ok(String::from_utf16_lossy(&name[..len]))
}

/// Remove `root`'s Cloud Files registration (every cloud-only placeholder in it goes with it). Refused, with
/// nothing changed, when the folder is registered to another provider than `identity`'s or its registration
/// cannot be read: one app never unregisters another's sync folder (review of #309, P2-3).
pub fn unregister_sync_root(identity: &crate::identity::EngineIdentity, root: &std::path::Path) -> anyhow::Result<()> {
    crate::sync_root_owner::check(identity, root).map_err(|refusal| anyhow::anyhow!(refusal))?;
    unregister_any_sync_root(root)
}

/// [`unregister_sync_root`] without the owner check: for this crate's tests, whose roots are the QA provider's.
pub(crate) fn unregister_any_sync_root(root: &std::path::Path) -> anyhow::Result<()> {
    let wide: Vec<u16> = root.as_os_str().encode_wide().chain(Some(0)).collect();
    if let Err(error) = unsafe { CfUnregisterSyncRoot(PCWSTR(wide.as_ptr())) } {
        use windows::Win32::Foundation::{ERROR_CLOUD_FILE_NOT_UNDER_SYNC_ROOT, ERROR_NOT_A_CLOUD_FILE};
        if error.code() != HRESULT::from_win32(ERROR_CLOUD_FILE_NOT_UNDER_SYNC_ROOT.0)
            && error.code() != HRESULT::from_win32(ERROR_NOT_A_CLOUD_FILE.0)
        {
            return Err(error.into());
        }
    }
    // Prove the Cloud Files registration itself is gone, independently of the
    // Explorer/WinRT registration and its per-user registry metadata.
    let mut buffer = vec![0u64; 1024];
    let result = unsafe {
        CfGetSyncRootInfoByPath(
            PCWSTR(wide.as_ptr()),
            CF_SYNC_ROOT_INFO_BASIC,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 8) as u32,
            None,
        )
    };
    match result {
        Err(error)
            if error.code()
                == HRESULT::from_win32(windows::Win32::Foundation::ERROR_CLOUD_FILE_NOT_UNDER_SYNC_ROOT.0)
                || error.code() == HRESULT::from_win32(windows::Win32::Foundation::ERROR_NOT_A_CLOUD_FILE.0) =>
        {
            Ok(())
        }
        Err(error) => Err(anyhow::anyhow!("Could not verify Cloud Files unregister: {error}")),
        Ok(()) => Err(anyhow::anyhow!("Cloud Files registration remains after unregister")),
    }
}

/// Stable, deterministic 64-bit FNV-1a hash of the sync-root path bytes.
///
/// Used only to mint the WinRT shell-registration `Id` (see
/// [`shell_sync_root_id`]). FNV-1a is chosen because it is tiny, dependency
/// free, and — critically — STABLE across releases and machines (a fixed
/// algorithm with fixed constants), which is exactly what the shell `Id`
/// requires: the same sync root must hash to the same Id on every launch so
/// re-registration is idempotent and [`unregister_shell_sync_root`] can
/// reconstruct the Id from the persisted sync-root path alone.
fn fnv1a64(bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

/// The stable WinRT shell-registration `Id` for a given sync root.
///
/// ## Id scheme — `Beebeeb!<fnv1a64(sync_root)>` (chosen + why)
///
/// `StorageProviderSyncRootManager::Register` keys every shell entry by this
/// string Id; `Unregister` takes the same Id. So the Id MUST be:
///
/// 1. **Stable across releases/launches** — a re-register of the same root must
///    hit the same entry (idempotent), and sign-out must be able to unregister
///    it. We derive it purely from the sync-root path, which is persisted in
///    `desktop.toml` (`DesktopConfig.sync_root`) and is the one piece of
///    identity reachable from BOTH `register_shell_sync_root(sync_root)` and the
///    sign-out path (`clear_session`, which has only the config, not the running
///    engine). A fixed FNV-1a of the path is fully deterministic.
/// 2. **Forward-compatible with multi-account** — each account maps to its own
///    sync-root folder, so distinct accounts naturally hash to distinct Ids
///    without any schema change here. When real multi-account lands, the same
///    function keeps working per-root; if a SID/account component is later wanted
///    for nav-pane grouping it can be appended as a third `!`-segment
///    (`Beebeeb!<sid>!<account>`) without disturbing existing single-account Ids.
///
/// We deliberately do NOT embed the Windows user SID here (the OneDrive
/// `OneDrive!<sid>!Business1` form): pulling the SID needs extra Win32 token +
/// authorization features and an unsafe `GetTokenInformation`/`ConvertSidToStringSidW`
/// dance, and `Register` accepts a plain `provider!stableid` Id for a
/// single-account provider. The path hash gives the same stability with zero
/// extra deps and trivial reconstruction at sign-out.
///
/// The `Beebeeb!` prefix namespaces the provider (mirrors OneDrive/ProtonDrive's
/// `<Provider>!…` convention) and is the Win32 provider name, so the two registrations read as the
/// same provider in tooling. The test build's ids start `BeebeebTest!`.
pub(super) fn shell_sync_root_id(
    identity: &'static crate::identity::EngineIdentity,
    sync_root: &std::path::Path,
) -> String {
    shell_sync_root_id_as(sync_root, identity.cloud_files_provider_name())
}

/// [`shell_sync_root_id`] for the provider called `provider_name` (a test root uses its own).
pub fn shell_sync_root_id_as(sync_root: &std::path::Path, provider_name: &str) -> String {
    // Normalise the path string the same way `register_sync_root` does (lossy
    // UTF-8 of the OS path) so the Id is computed from a canonical byte form and
    // both register + unregister agree.
    // A root reached through a junction, an 8.3 name or another case resolves to one form first
    // (LD-0116); an already-canonical drive path is unchanged, so existing installs keep their Id.
    let id_of = |path: &std::path::Path| {
        format!("{}!{:016x}", provider_name, fnv1a64(path.to_string_lossy().as_bytes()))
    };
    let id = id_of(&canonical_root(sync_root));
    // 0.8.25 made the id from the path as the settings have it. A root it registered through a junction or in another
    // case keeps that one registration, also when it is removed: never a second one for the same folder.
    let written = id_of(sync_root);
    if written != id && !super::shell_key_exists(&id) && super::shell_key_exists(&written) {
        return written;
    }
    id
}

/// The root in its one canonical form (junction resolved, 8.3 name expanded, on-disk case, no `\\?\`
/// prefix on a drive path); as given when it cannot be resolved. Same rule as `engine_bridge::fs`'s
/// `canonical_root` (a private module, kept in step by hand). LD-0116.
fn canonical_root(path: &std::path::Path) -> std::path::PathBuf {
    match std::fs::canonicalize(path) {
        Ok(canon) => match canon.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
            Some(rest) if !rest.starts_with("UNC\\") => std::path::PathBuf::from(rest),
            _ => canon,
        },
        Err(_) => path.to_path_buf(),
    }
}

/// LD-0105 S7: what to do about the Explorer (WinRT) registration of a root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellStep {
    /// No registration for this root yet: register (first install, or after sign-out).
    Register,
    /// A registration exists: never unregistered. The word says which case, for the log; with
    /// `other_version_kept` the Explorer step registers over it in place (win-38), else it is kept as it is.
    Keep(&'static str),
}

/// LD-0105 S7 (review N-P2-1 (a)): `registered` is `None` when the root has no Explorer registration,
/// else its recorded version, `None` inside when it cannot be read. An existing registration is
/// NEVER unregistered here: `Unregister` deletes every cloud-only placeholder of the root (Microsoft
/// Learn, `CfUnregisterSyncRoot`), so neither an unreadable version (before: `""` ≠ the current
/// version, then Unregister on any start) nor an older one may cost the person their placeholders.
/// win-38: one of another readable version is updated by Register over the same Id, in place (measured
/// on the Windows test machine: Ok, the new version read back, every placeholder and pin unchanged).
/// The policies an existing registration carries are not in effect anyway: the Win32 registration,
/// re-applied with UPDATE on every start, is (measured on the Windows test machine: modifier 0, 2026-11-05).
pub fn shell_step(registered: Option<Option<&str>>) -> ShellStep {
    match registered {
        None => ShellStep::Register,
        Some(Some(version)) if version == PROVIDER_VERSION => ShellStep::Keep("current"),
        Some(Some(_)) => ShellStep::Keep("other_version_kept"),
        Some(None) => ShellStep::Keep("version_unreadable_kept"),
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    use crate::identity::{REAL, TEST};
    use crate::windows_cf::status_ui::status_ui_factory_clsid;
    use crate::windows_cf::thumbnail_provider::thumbnail_provider_clsid;

    fn root() -> &'static std::path::Path {
        std::path::Path::new(r"C:\Users\a\Beebeeb")
    }

    /// The real app registers as it always has: the provider's name and GUID, the Explorer id's prefix and the
    /// two COM classes, as literals. A change here orphans every existing install's placeholders.
    #[test]
    fn the_real_apps_cloud_files_identity_is_unchanged() {
        let provider = app_provider(&REAL);
        assert_eq!(provider.name, "Beebeeb");
        assert_eq!(provider.version, PROVIDER_VERSION);
        assert_eq!(provider.guid, GUID::from_u128(0xb33b33b0_5217_4c0a_9e3f_1f2a7c4d8e90));
        assert_eq!(
            shell_sync_root_id(&REAL, root()),
            shell_sync_root_id_as(root(), "Beebeeb")
        );
        assert!(shell_sync_root_id(&REAL, root()).starts_with("Beebeeb!"));
        assert_eq!(
            status_ui_factory_clsid(&REAL),
            GUID::from_u128(0xc0b3_3b33_5217_4c0a_9e3f_2f3b_8d5e_9fa1)
        );
        assert_eq!(
            thumbnail_provider_clsid(&REAL),
            GUID::from_u128(0xb2e0_a7d4_9c61_4f3a_8d2e_7a1c_5e9b_0f44)
        );
    }

    /// The test build is another provider: its own name, GUID, id prefix and COM classes, so connecting it never
    /// re-registers the real app's root or points the real app's `LocalServer32` at the test binary. It is not
    /// the unit tests' QA provider either.
    #[test]
    fn the_test_build_registers_as_its_own_provider() {
        let (test, real) = (app_provider(&TEST), app_provider(&REAL));
        assert_eq!(test.name, "BeebeebTest");
        assert_eq!(test.guid, GUID::from_u128(0x1876bd5b_c73c_452a_a40c_e2501f3de243));
        assert_ne!(test.guid, real.guid);
        assert_ne!(test.guid, QA_PROVIDER.guid);
        assert_ne!(test.name, QA_PROVIDER.name);
        let (test_id, real_id) = (shell_sync_root_id(&TEST, root()), shell_sync_root_id(&REAL, root()));
        assert!(test_id.starts_with("BeebeebTest!"), "{test_id}");
        assert_ne!(
            test_id, real_id,
            "the same folder under the two providers is two registrations"
        );
        assert_eq!(
            status_ui_factory_clsid(&TEST),
            GUID::from_u128(0xecbe203e_9c20_4ba7_babf_bfc6dad89f0e)
        );
        assert_eq!(
            thumbnail_provider_clsid(&TEST),
            GUID::from_u128(0x691049a8_86db_450a_885a_fde5b4dc1431)
        );
        assert_ne!(status_ui_factory_clsid(&TEST), status_ui_factory_clsid(&REAL));
        assert_ne!(thumbnail_provider_clsid(&TEST), thumbnail_provider_clsid(&REAL));
    }
}

#[cfg(test)]
mod canonical_id_tests {
    use super::*;

    /// A root reached through a junction gets the Id of the folder it points at (LD-0116).
    #[test]
    fn a_junction_to_the_root_has_the_same_shell_id() {
        let dir = std::env::temp_dir().join(format!("bb-canon-id-{}", std::process::id()));
        let real = dir.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let via = dir.join("via");
        let out = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"]).arg(&via).arg(&real).output().unwrap();
        assert!(out.status.success(), "mklink /J failed");
        assert_eq!(
            shell_sync_root_id_as(&via, "BeebeebQA"),
            shell_sync_root_id_as(&real, "BeebeebQA")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
