//! Library facade for the freemkv-gui binary.
//!
//! Exists so integration tests under `tests/` can reach the same modules the
//! binary uses. Keep purely declarative — no logic lives here.
//!
//! The AppKit shell is deliberately absent: `settings` and `engine` must build
//! and be testable on any platform, which is what keeps the logic out of the
//! platform-specific half. The Win32 shell below does not break that rule —
//! it is `cfg(all(feature = "gui", target_os = "windows"))`, so everywhere the rule is checked
//! (macOS, Linux CI's portable-core build) it compiles to nothing at all.

/// The launch decision plus the two steps every desktop launch performs first.
/// Portable and Win32/AppKit-free on purpose — the routing is the part that
/// can be wrong without a window to look at, so it must be testable here.
pub mod app_entry;
// The artifact lock the CLI and the GUI take on an ISO (stop design v5 §2.5).
mod artifact_lock;
/// What a finished `disc:// -> iso://` copy still has to tell the user about
/// unrecovered sectors — the ONE renderer both shells use. Declared here as
/// well as in `main.rs` (same reason as `file_identity` below).
pub mod disc_copy_verdict;
pub mod engine;
/// Whether two paths name the same file — the ONE definition both shells use
/// to refuse a rip whose destination is its own source. Declared here as well
/// as in `main.rs` (same reason as `title_identity` below): the CLI's `pipe`
/// and the GUI's `engine` are separate compilations, and each having its own
/// answer is how the GUI came to miss a hardlinked destination the CLI
/// refuses.
pub mod file_identity;
/// The hardened keydb downloader (SSRF guard, zero redirects, body cap).
/// Declared here as well as in `main.rs` because `settings.rs` — the GUI's
/// Update-keydb path — lives in this tree and could not otherwise reach it.
pub mod keydb_fetch;
#[cfg(test)]
pub(crate) mod ku_fixture;
#[cfg(test)]
#[allow(dead_code)]
mod ku_fixtures;
/// What a finished mux still has to tell the user — the ONE renderer both
/// shells use for a completed-but-lossy export. Declared here as well as in
/// `main.rs`, same reason as `title_identity`.
pub mod lossy;
pub mod memory;
/// The Level↔code messaging standard. Declared here as well as in `main.rs`
/// (same reason as `keydb_fetch` above) so `tests/messaging_contract.rs` can
/// call the REAL `level_for` instead of keeping its own copy-pasted stub —
/// which is exactly what it did before this: a local `fn level_for` that
/// always returned `Level::Error` regardless of its argument, asserted
/// against the literal it had just returned. That assertion could never fail,
/// no matter what the real `messaging::level_for` did.
pub mod messaging;
/// The front ends' one key rule: the CLI, the app and the server each build the engine's
/// `Plan` with its keys from `plan_core::key_params`. Declared here as well
/// as in `main.rs` (same reason as `title_identity`).
pub mod plan_core;
#[cfg(test)]
mod plan_parity_tests;
pub mod platform;
pub mod rip_keys;
pub mod settings;
pub mod sources;
// The i18n string facade — the core (`ui`) localizes through it, so the lib
// target needs it too (it is just a re-export of `freemkv_i18n`).
pub mod strings;
/// What a title NUMBER refers to across a re-scan — the ONE definition both
/// shells share. Declared here as well as in `main.rs` (same reason as
/// `strings`): the CLI's `pipe` and the GUI's `engine` are separate
/// compilations, and each having its own answer to "is this the same title?"
/// is exactly how they came to disagree.
pub mod title_identity;
pub mod ui;
/// The unlocker that claims a drive. Declared here as well as in `main.rs`: the CLI's
/// report and the server's log name it by one rule.
pub mod unlocker;
// The Windows shell's DPI→geometry arithmetic. Not `cfg(windows)` on purpose:
// gating it would make its unit tests unrunnable anywhere but Windows.
pub mod win_layout;
// The Windows menu bar and accelerator table as data, ungated for the same reason.
pub mod win_menu;
// qa's GUI gate checks, which both desktop shells run in a debug build; ungated likewise.
pub mod gui_gate;
// The GTK shell's toolkit-free glue, ungated for the same reason.
pub mod linux_glue;

// ── Server shell — `--features server` ONLY ─────────────────────────────────
// The rip daemon + web UI (`freemkv server`), in the lib so the binary and the
// integration tests under tests/server/ share one module graph.
#[cfg(feature = "server")]
pub mod server;

// ── Win32 shell — WINDOWS ONLY ──────────────────────────────────────────────
// Lives here so the windowed image can reach the same shell from one
// compilation; `main.rs` builds it once per target, not per binary.
#[cfg(all(feature = "gui", target_os = "windows"))]
pub mod win_app;
#[cfg(all(feature = "gui", target_os = "windows"))]
pub mod windows;

// ── GTK4 + libadwaita shell — LINUX GLIBC ONLY ──────────────────────────────
// Symmetric with the Windows shell above; the musl CLI skips (Cargo.toml dep
// gate matches).
#[cfg(all(feature = "gui", target_os = "linux", target_env = "gnu"))]
pub mod linux;
#[cfg(all(feature = "gui", target_os = "linux", target_env = "gnu"))]
pub mod linux_app;
#[cfg(test)]
mod selection_test_fixtures;
