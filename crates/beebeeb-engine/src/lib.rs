//! The Beebeeb desktop engine without a UI toolkit.
//!
//! Everything here is plain Rust over the local state database: no `tauri`, no web view, no window. The Rune
//! shell (`native/beebeeb-drive-rune`) calls these modules directly.
//! Boundary, measurements and the extraction plan: `docs/superpowers/specs/2026-11-11-native-engine-boundary.md`.

// The test helpers behind `test-support` (in-memory databases, injected failures, `*_for_test` writers) never ship:
// a release build with the feature on does not compile. Tests build with debug assertions; a release does not.
// CI also checks the feature graph (`scripts/check-engine-boundary.sh`).
#[cfg(all(feature = "test-support", not(debug_assertions)))]
compile_error!(
    "beebeeb-engine: test-support is for tests only; it is on in a release build (enable it under [dev-dependencies] only)"
);

// First, with #[macro_use]: the OS-word macros (device_word!, file_manager!…) are macro-expanded, so only textual
// scope reaches them.
#[macro_use]
pub mod os_words;
pub mod account;
pub mod account_binding;
pub mod account_dto;
pub mod api_client;
pub mod app;
#[cfg(any(target_os = "windows", any(test, feature = "test-support")))]
pub mod auth_attempts;
pub mod auth_transport;
pub mod backup;
pub mod backup_actions;
pub mod backup_delete;
pub mod backup_protect;
#[cfg(any(target_os = "windows", any(test, feature = "test-support")))]
pub mod callback_gate;
pub mod cf_keepalive;
pub mod cf_range;
pub mod clipboard;
pub mod cloud_attrs;
pub mod config;
pub mod conflict;
pub mod content_record;
pub mod desktop_capabilities;
pub mod desktop_search;
pub mod diagnostic_redaction;
pub mod direct_download;
pub mod download_pin;
pub mod drive_v2;
pub mod engine_bridge;
pub mod engine_status;
pub mod explorer_command;
pub mod file_ops;
pub mod file_provider_port;
pub mod folder_digest;
pub mod follow_places;
pub mod finder_setup;
pub mod first_list_retry;
pub mod flushed;
#[cfg(any(target_os = "windows", target_os = "macos", any(test, feature = "test-support")))]
pub mod found_while_paused;
pub mod free_up_space;
pub mod give_back;
pub mod held_queue;
pub mod hexfmt;
pub mod host;
pub mod identity;
// The identity pin: where a per-app name may stand, in all three Rust trees.
#[cfg(test)]
mod identity_pin_tests;
#[cfg(unix)]
pub mod ipc_frame;
#[cfg(unix)]
pub mod ipc_socket;
#[cfg(unix)]
pub mod ipc_write_dedup;
pub mod keychain;
pub mod known_folder;
pub mod left_in_place;
pub mod link_health;
#[cfg(target_os = "linux")]
pub mod linux_fuse;
#[cfg(target_os = "linux")]
pub mod linux_thumbnail;
pub mod local_state;
pub mod lockfile;
pub mod moved_aside;
pub mod name_alias;
pub mod no_fetch_scope;
pub mod operation_failure;
pub mod os_state_reconcile;
#[cfg(any(target_os = "windows", target_os = "macos", any(test, feature = "test-support")))]
pub mod own_data_proof;
pub mod owner_keys;
#[cfg(target_os = "windows")]
pub mod passkey_windows;
pub mod path_safety;
pub mod photo_previews;
pub mod power;
pub mod reauth;
pub mod resnapshot_stage;
pub mod runner;
pub mod session;
#[cfg(any(target_os = "windows", any(test, feature = "test-support")))]
pub mod session_commands;
pub mod shared_folder_index;
pub mod sign_out;
pub(crate) mod shared_container;
pub mod signin;
#[cfg(any(test, feature = "test-support"))]
pub mod source_pin;
pub mod staged_payload;
pub mod state_db;
pub mod state_paths;
pub mod stored_path;
pub mod surfaces;
pub mod sync_activity;
pub mod sync_folder_rule;
pub mod sync_root_owner;
pub mod sync_root_port;
pub mod sync_view;
#[cfg(any(test, feature = "test-support"))]
pub mod test_api;
#[cfg(any(test, feature = "test-support"))]
pub mod test_sandbox;
pub mod preview_store;
pub mod thumb_cache;
pub mod transfer_progress;
pub mod unknown_check;
pub mod upload_finalization_plan;
pub mod vault_tree;
pub mod video_frame_source;
pub mod watcher;
#[cfg(target_os = "windows")]
pub mod windows_cf;
pub mod write_token;

/// Core's decimal size formatter: the app writes storage figures with it.
pub use beebeeb_types::format_compact;
#[cfg(any(test, feature = "direct-state-db"))]
pub use free_up_space::free_up_space_blocking;
#[cfg(target_os = "windows")]
pub use free_up_space::free_up_space_windows;
pub use local_state::{is_disposable_cache_path, purge_macos_hydrate_cache};
pub use path_safety::{is_contained, reject_unsafe_rel_path};
// LD-0105 D2 (W3): the one player allowlist. It lives under `windows_cf/` but is pure and compiled everywhere.
pub mod finder_show;
#[cfg(any(test, feature = "test-support"))]
pub mod source_census;
pub mod status_views;
#[path = "windows_cf/stream_players.rs"]
pub mod stream_players;
