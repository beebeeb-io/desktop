//! macOS: the File Provider bridge (`packaging/macos/FileProviderBridge.m`, compiled by `build.rs`) and its Rust
//! layer. One file per owner: `bridge` the C calls and their decoding, `ports` the Finder-setup ports, `removal` the
//! domain removal, `open` Open/Reveal in Finder, `materialise` the one call that makes Finder's copy of an item
//! present (dm-75), `lifecycle_log` the lifecycle log. Must not decide what Finder
//! shows (the engine does). File Provider logs only through `ExtensionLog`; nothing here logs a path, a name or OS
//! error text.

pub(crate) mod bridge;
pub(crate) mod lifecycle_log;
pub(crate) mod materialise;
pub(crate) mod open;
pub(crate) mod ports;
pub(crate) mod removal;

use beebeeb_engine::file_provider_port::{Container, FileProviderPort, WorkingSetSignalOutcome};
use beebeeb_engine::finder_setup::error::FpError;

/// The engine's port over the bridge: one working-set signal, a signal for one folder's listing (fix-all 2, item 12),
/// both through the one bridge gate, and (dm-72) the read of Finder's copy of an item.
pub struct FileProviderBridgePort;

impl FileProviderPort for FileProviderBridgePort {
    fn signal_working_set(&self) -> Result<WorkingSetSignalOutcome, FpError> {
        bridge::signal_working_set()
    }

    fn signal_container(&self, container: &Container) -> Result<(), FpError> {
        bridge::signal_container(container)
    }

    fn with_finder_copy(&self, item_id: &str, read: &mut dyn FnMut(&std::path::Path)) -> bool {
        bridge::with_finder_copy(item_id, read)
    }

    /// As long as the reconciler gives its own removal. A test build never touches the system's domain.
    fn remove_location(&self) -> Result<(), FpError> {
        #[cfg(test)]
        {
            Err(FpError::app(
                beebeeb_engine::finder_setup::error::app_code::UNEXPECTED_BRIDGE_RETURN,
                "not in a test",
            ))
        }
        #[cfg(not(test))]
        {
            ports::remove_location(
                std::sync::Arc::new(ports::SystemBridge),
                ports::BRIDGE_GATE_WAIT,
                beebeeb_engine::finder_setup::driver::op_limit(beebeeb_engine::finder_setup::core::Op::RemoveDomain),
                crate::engine_host::finder_setup::location_taken_out,
            )
        }
    }

    /// The answer the files' own rows get (`finder_state`), so a folder never says more than they do.
    fn copies_are_here(&self, item_ids: &[String]) -> Option<bool> {
        #[cfg(test)]
        {
            let _ = item_ids;
            None
        }
        #[cfg(not(test))]
        {
            Some(crate::engine_host::macos_downloaded::finder_state::all_here(item_ids))
        }
    }

    fn request_download(&self, item_id: &str) -> bool {
        #[cfg(test)]
        {
            let _ = item_id;
            false
        }
        #[cfg(not(test))]
        {
            materialise::request_download(item_id).is_ok()
        }
    }
}
