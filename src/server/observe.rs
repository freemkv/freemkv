//! Observability — single init point for the structured event log.
//!
//! Three sinks, written from the same tracing event stream:
//! `{AUTORIP_DIR}/logs/autorip.log` (daily-rolling, human-readable),
//! `{AUTORIP_DIR}/logs/autorip.jsonl` (size-capped, tailed by
//! `/api/debug`), and stderr (compact, captured by Docker).
//!
//! Filter level via `AUTORIP_LOG_LEVEL` (env-filter syntax). Default
//! [`FILTER_OFF`]: the daemon at info, the engine libraries at warn.
//!
//! The daemon's own events carry the module-path target `freemkv::server::…`
//! (they were `autorip::…` when it was its own crate), so every `autorip`
//! directive — built in or operator-supplied — is mirrored onto
//! `freemkv::server` (see [`with_server_targets`]). Explicit
//! `target: "autorip::…"` events are unchanged.

use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling;
use tracing_subscriber::reload;
use tracing_subscriber::{EnvFilter, Registry, fmt, layer::SubscriberExt, util::SubscriberInitExt};

// EnvFilter directive used when /api/debug is OFF (the normal state): the daemon at info, the
// engine libraries at warn, but for their one-off lines about a key lookup and a drive's open.
// /api/debug ON swaps in FILTER_ON.
const FILTER_OFF: &str = "autorip=info,freemkv::server=info,libfreemkv=warn,freemkv=warn,\
     freemkv::keysource=info,freemkv::drive=info";

// EnvFilter directive used when /api/debug is ON: debug globally, plus mux/stream/freemkv
// targets needed for drive + mux forensics.
const FILTER_ON: &str =
    "autorip=debug,freemkv::server=debug,libfreemkv=debug,freemkv=debug,mux=debug,stream=debug";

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

// Live-file size at which `autorip.jsonl` rotates to `autorip.jsonl.1`. Debug logging emits
// thousands of lines a minute, so the cap must hold a useful window of it; 256 MiB is 50x the
// system-log cap (log.rs) and bounds total disk use to about 512 MiB.
const JSONL_ROTATE_BYTES: u64 = 256 * 1024 * 1024;

/// Append-only file that rotates itself to `<path>.1` (replacing any older one) before a
/// write that would pass `limit`, then continues in a fresh file at `path`. Each `write` call
/// lands whole in one file, so a line is never split as long as callers write one line per
/// call (the tracing fmt layer does). Owned by the single non-blocking worker thread.
struct SizeCappedFile {
    path: std::path::PathBuf,
    limit: u64,
    file: Option<std::fs::File>,
    len: u64,
}

impl SizeCappedFile {
    fn open(path: std::path::PathBuf, limit: u64) -> std::io::Result<Self> {
        let file = Self::open_append(&path)?;
        let len = file.metadata()?.len();
        Ok(Self {
            path,
            limit,
            file: Some(file),
            len,
        })
    }

    // A writer that discards everything, for when the log file cannot be opened.
    fn disabled() -> Self {
        Self {
            path: std::path::PathBuf::new(),
            limit: u64::MAX,
            file: None,
            len: 0,
        }
    }

    fn open_append(path: &std::path::Path) -> std::io::Result<std::fs::File> {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
    }

    fn rotate(&mut self) -> std::io::Result<()> {
        let mut backup = self.path.clone().into_os_string();
        backup.push(".1");
        // Close the old handle first; a failed rename still reopens the live path below.
        self.file = None;
        let renamed = std::fs::rename(&self.path, &backup);
        self.file = Some(Self::open_append(&self.path)?);
        self.len = self
            .file
            .as_ref()
            .map_or(0, |f| f.metadata().map_or(0, |m| m.len()));
        renamed
    }
}

impl std::io::Write for SizeCappedFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.file.is_none() {
            return Ok(buf.len());
        }
        if self.len > 0 && self.len + buf.len() as u64 > self.limit {
            // A failed rotation must not drop the event; keep appending to whatever is open.
            let _ = self.rotate();
        }
        let f = self.file.as_mut().ok_or(std::io::ErrorKind::NotFound)?;
        f.write_all(buf)?;
        self.len += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self.file.as_mut() {
            Some(f) => f.flush(),
            None => Ok(()),
        }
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

    // Human-readable log: daily-rolled. Operators tailing for the day's
    // events get a manageable file size; older days archive to disk.
    let human_appender = rolling::daily(&log_dir, "autorip.log");
    let (human_writer, human_guard) = tracing_appender::non_blocking(human_appender);
    guards.push(human_guard);
    let human_layer = fmt::layer()
        .with_writer(human_writer)
        .with_ansi(false)
        .with_target(true)
        .with_thread_ids(true);

    // Machine-readable JSONL: size-capped, never date-rolled. `/api/debug` tails a stable
    // path, so the live file stays at `autorip.jsonl` and the previous one is `.1`.
    let json_appender = match SizeCappedFile::open(
        std::path::Path::new(&log_dir).join("autorip.jsonl"),
        JSONL_ROTATE_BYTES,
    ) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("autorip.jsonl unavailable, JSON log disabled: {e}");
            SizeCappedFile::disabled()
        }
    };
    let (json_writer, json_guard) = tracing_appender::non_blocking(json_appender);
    guards.push(json_guard);
    let json_layer = fmt::layer()
        .json()
        .with_writer(json_writer)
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
        let taken = std::mem::take(&mut *guards.lock().unwrap_or_else(|e| e.into_inner()));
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
