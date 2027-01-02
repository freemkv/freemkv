//! Observability — single init point for the structured event log.
//!
//! Three sinks, written from the same tracing event stream:
//! `{AUTORIP_DIR}/logs/autorip.log` (human-readable) and
//! `{AUTORIP_DIR}/logs/autorip.jsonl` (tailed by `/api/debug`), both
//! size-capped, and stderr (compact, captured by Docker).
//!
//! Filter level via `AUTORIP_LOG_LEVEL` (env-filter syntax). Default
//! [`FILTER_OFF`]: the daemon at info, the engine libraries at warn.
//!
//! The daemon's own events carry the module-path target `freemkv::server::…`
//! (they were `autorip::…` when it was its own crate), so every `autorip`
//! directive — built in or operator-supplied — is mirrored onto
//! `freemkv::server` (see [`with_server_targets`]). Explicit
//! `target: "autorip::…"` events are unchanged.

use crate::server::util::locked;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::reload;
use tracing_subscriber::{EnvFilter, Registry, fmt, layer::SubscriberExt, util::SubscriberInitExt};

// EnvFilter directive used when /api/debug is OFF (the normal state): the daemon at info, the
// engine libraries at warn, but for their one-off lines about a key lookup and a drive's open.
// /api/debug ON swaps in FILTER_ON.
const FILTER_OFF: &str = "autorip=info,freemkv::server=info,libfreemkv=warn,freemkv=warn,\
     freemkv::keysource=info,freemkv::drive=info,udf=warn,titles=warn,css=warn,aacs=warn,\
     menus=warn,drive=warn,packetizer=warn,mpeg=warn,mkv=warn,mp4=warn";

// EnvFilter directive used when /api/debug is ON: debug globally, plus mux/stream/freemkv
// targets needed for drive + mux forensics.
const FILTER_ON: &str = "autorip=debug,freemkv::server=debug,libfreemkv=debug,freemkv=debug,\
     mux=debug,stream=debug,udf=debug,titles=debug,css=debug,aacs=debug,\
     menus=debug,drive=debug,packetizer=debug,mpeg=debug,mkv=debug,mp4=debug";

/// Mirror every `autorip` directive in `spec` onto `freemkv::server`, so an
/// operator's `AUTORIP_LOG_LEVEL=autorip=debug` still reaches the daemon's
/// module-path events. Other directives pass through untouched.
fn with_server_targets(spec: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for d in spec.split(',') {
        out.push(d.to_string());
        let t = d.trim();
        if let Some(rest) = t.strip_prefix("autorip")
            && (rest.is_empty()
                || rest.starts_with('=')
                || rest.starts_with("::")
                || rest.starts_with('['))
        {
            out.push(format!("freemkv::server{rest}"));
        }
    }
    out.join(",")
}

// Size at which a log file rotates to `.1`. Debug logging emits thousands of lines a minute, so
// the cap must hold a useful window of it; 256 MiB is 50x the system-log cap (log.rs) and bounds
// each of the two logs to about 512 MiB.
const LOG_ROTATE_BYTES: u64 = 256 * 1024 * 1024;

/// Append-only file that rotates itself to `<path>.1` (replacing any older one) before a
/// write that would pass `limit`, then continues in a fresh file at `path`. Each `write` call
/// lands whole in one file, so a line is never split as long as callers write one line per
/// call (the tracing fmt layer does). Owned by the single non-blocking worker thread.
/// Opened with the first line, and again with the next one after a failure, so a disk that was full
/// or a folder that was read-only does not end the log.
struct SizeCappedFile {
    path: std::path::PathBuf,
    limit: u64,
    // The open file and its length.
    file: Option<(std::fs::File, u64)>,
}

fn open_append(path: &std::path::Path) -> std::io::Result<(std::fs::File, u64)> {
    let file = std::fs::File::options()
        .create(true)
        .append(true)
        .open(path)?;
    let len = file.metadata()?.len();
    Ok((file, len))
}

impl std::io::Write for SizeCappedFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let add = buf.len() as u64;
        let full = |&(_, len): &(_, u64)| len > 0 && len + add > self.limit;
        if self.file.as_ref().is_some_and(full) {
            // Closed before the rename. A failed one must not drop the line: it is appended.
            self.file = None;
            let mut backup = self.path.clone().into_os_string();
            backup.push(".1");
            let _ = std::fs::rename(&self.path, backup);
        }
        let (file, len) = match self.file {
            Some(ref mut open) => open,
            None => self.file.insert(open_append(&self.path)?),
        };
        file.write_all(buf)?;
        *len += add;
        Ok(buf.len())
    }

    // Nothing is buffered.
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Worker guards for the non-blocking file appenders. Must outlive the
/// process — flushed on drop. Stored in a static so `init()` can be called
/// from `main` without the caller having to thread guards through.
static GUARDS: once_cell::sync::OnceCell<std::sync::Mutex<Vec<WorkerGuard>>> =
    once_cell::sync::OnceCell::new();

// Reload handle for the active EnvFilter, set by `init()` and swapped by
// `set_debug()`. Absent when init failed or AUTORIP_LOG_LEVEL was set
// explicitly, in which case `set_debug` becomes a no-op.
static RELOAD_HANDLE: once_cell::sync::OnceCell<reload::Handle<EnvFilter, Registry>> =
    once_cell::sync::OnceCell::new();

/// Initialize the tracing stack. Returns nothing.
///
/// Contract: call exactly once, early in `main`, before any threads are spawned. A sequential
/// second call is a no-op, but this is not a synchronization barrier.
pub fn init() {
    if GUARDS.get().is_some() {
        return;
    }

    let log_dir = log_dir();
    let _ = std::fs::create_dir_all(&log_dir);

    // Honour AUTORIP_LOG_LEVEL if set explicitly; /api/debug becomes a
    // no-op on the filter then (operator directive wins). Otherwise
    // install FILTER_OFF with a reload handle for /api/debug to use.
    let env_override = std::env::var("AUTORIP_LOG_LEVEL")
        .ok()
        .filter(|s| !s.is_empty());
    // An unparsable directive is reported (the sinks are not up yet, so on stderr) and ignored,
    // leaving the default filter AND the /api/debug toggle in force.
    let env_filter = env_override
        .as_deref()
        .and_then(|s| match parse_override(s) {
            Ok(f) => Some(f),
            Err(e) => {
                eprintln!("AUTORIP_LOG_LEVEL {s:?} ignored, using the default filter: {e}");
                None
            }
        });
    let overridden = env_filter.is_some();
    let initial_filter = env_filter.unwrap_or_else(|| EnvFilter::new(FILTER_OFF));
    let (filter, reload_handle) = reload::Layer::new(initial_filter);
    let reload_handle = if overridden {
        None
    } else {
        Some(reload_handle)
    };

    let stderr_layer = fmt::layer()
        .with_writer(std::io::stderr)
        .with_target(false)
        .with_ansi(false)
        .compact();

    let mut guards: Vec<WorkerGuard> = Vec::new();

    let mut writer = |name: &str| {
        let path = std::path::Path::new(&log_dir).join(name);
        if let Err(e) = open_append(&path) {
            eprintln!("{} cannot be written: {e}", path.display());
        }
        let (writer, guard) = tracing_appender::non_blocking(SizeCappedFile {
            path,
            limit: LOG_ROTATE_BYTES,
            file: None,
        });
        guards.push(guard);
        writer
    };

    let human_layer = fmt::layer()
        .with_writer(writer("autorip.log"))
        .with_ansi(false)
        .with_target(true)
        .with_thread_ids(true);

    let json_layer = fmt::layer()
        .json()
        .with_writer(writer("autorip.jsonl"))
        .with_target(true)
        .with_thread_ids(true);

    tracing_subscriber::registry()
        .with(filter)
        .with(stderr_layer)
        .with(human_layer)
        .with(json_layer)
        .init();

    if let Some(h) = reload_handle {
        let _ = RELOAD_HANDLE.set(h);
    }
    let _ = GUARDS.set(std::sync::Mutex::new(guards));
}

/// Flush the file sinks before the process exits or execs. Each appender's
/// flush is bounded (about a second), so a hung log disk cannot hold the exit;
/// events logged afterwards are dropped. A second call does nothing.
pub fn flush_before_exit() {
    if let Some(guards) = GUARDS.get() {
        let taken = std::mem::take(&mut *locked(guards));
        drop(taken);
    }
}

// The operator's `AUTORIP_LOG_LEVEL` spec as a filter (`autorip` directives mirrored onto the
// daemon's module targets), or why it does not parse.
fn parse_override(spec: &str) -> Result<EnvFilter, String> {
    EnvFilter::try_new(with_server_targets(spec)).map_err(|e| e.to_string())
}

/// Swap the active EnvFilter at runtime. Called by `/api/debug` to
/// flip between FILTER_OFF and FILTER_ON. No-op if `AUTORIP_LOG_LEVEL`
/// was set explicitly at startup (the operator's directive wins) or if
/// init() failed.
///
/// Returns `true` when the swap was applied, `false` when the handle
/// is absent (env override, init failure) so the caller can surface
/// the no-op in the API response.
pub fn set_debug(enabled: bool) -> bool {
    let Some(handle) = RELOAD_HANDLE.get() else {
        return false;
    };
    swap_filter(handle, enabled)
}

// Point `handle` at FILTER_ON or FILTER_OFF; `true` when the swap took.
fn swap_filter(handle: &reload::Handle<EnvFilter, Registry>, enabled: bool) -> bool {
    let directive = if enabled { FILTER_ON } else { FILTER_OFF };
    let new_filter = match EnvFilter::try_new(directive) {
        Ok(f) => f,
        Err(_) => return false,
    };
    handle.reload(new_filter).is_ok()
}

fn log_dir() -> String {
    // `<autorip_dir>/logs` — the same base as config/log, so all sinks agree on one
    // writable directory.
    format!("{}/logs", crate::server::config::default_autorip_dir())
}

/// Path of the JSONL stream — exposed so the web `/api/debug` endpoint
/// can tail it without re-deriving the layout.
pub fn json_log_path() -> String {
    format!("{}/autorip.jsonl", log_dir())
}

#[cfg(test)]
#[path = "observe_tests.rs"]
mod tests;
