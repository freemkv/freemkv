//! Per-device drive sessions, halt/stop bookkeeping, and the registry
//! of in-flight rip threads.
//!
//! Each rip-thread spawn site allocates a single [`libfreemkv::Halt`]
//! token, registers it in [`HALTS`] keyed by device, and threads
//! `halt.clone()` through every cancellable phase (sweep / patch /
//! mux). The HTTP `/api/stop/{device}` handler looks up the device's
//! `Halt` and calls `.cancel()`; phase loops poll
//! `halt.is_cancelled()` at their tops.

use libfreemkv::Halt;
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::Duration;

// Global table of rip-thread JoinHandles keyed by device. Populated when the
// poll loop spawns the scan/rip thread; consumed by `join_rip_thread`
// (called from `handle_stop`, `eject_drive`, and the shutdown path).
static RIP_THREADS: once_cell::sync::Lazy<
    Mutex<std::collections::HashMap<String, JoinHandle<()>>>,
> = once_cell::sync::Lazy::new(|| Mutex::new(std::collections::HashMap::new()));

/// Outcome of attempting to register a rip-thread `JoinHandle`.
///
/// `register_rip_thread` returns `Err(RegisterError)` instead of
/// silently overwriting (and thus orphaning) a prior handle that is
/// still running. The variant carries the rejected handle back to the
/// caller so it is never dropped on the floor — `spawn_rip_thread`
/// joins it so the just-spawned worker can't leak, and a test can
/// inspect it.
#[derive(Debug)]
pub enum RegisterError {
    /// A prior rip thread for this device is still *running*. We refuse
    /// to overwrite it (dropping a running handle breaks
    /// drain-before-wipe — the v0.13.6 bug class). The new handle the
    /// caller passed in is returned untouched so the caller can reap it.
    PriorThreadRunning(JoinHandle<()>),
}

/// Register a rip-thread JoinHandle for `device`. The device map holds at
/// most one handle: if the prior one has finished, it is reaped and the
/// new one takes its place (`Ok(())`); if the prior one is still running,
/// it is left in place and this returns
/// `Err(RegisterError::PriorThreadRunning(handle))`, handing the caller's
/// handle back so it can be reaped instead of leaked.
///
/// Called (via [`spawn_rip_thread`]) from the poll-loop and web spawn
/// sites, and from `tests/server/halt_drain.rs`.
pub fn register_rip_thread(device: &str, handle: JoinHandle<()>) -> Result<(), RegisterError> {
    // Recover from poison instead of dropping the handle: a dropped
    // JoinHandle can never be reaped, breaking drain-before-wipe (v0.13.6
    // bug class). Same convention as update_state/is_busy/log.rs.
    let mut t = RIP_THREADS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(prior) = t.get(device) {
        if prior.is_finished() {
            // Safe to join under the lock: is_finished()==true means
            // join() won't block. Reap quietly — no warning.
            if let Some(prior) = t.remove(device)
                && let Err(e) = prior.join()
            {
                tracing::error!(
                    device = %device,
                    "reaped prior rip thread had panicked: {:?}", e
                );
            }
        } else {
            // A still-running prior would be orphaned by an overwrite.
            // Refuse and hand the new handle back to be reaped.
            tracing::warn!(
                device = %device,
                "register_rip_thread: prior rip thread still running — refusing to overwrite (the new worker will be drained)"
            );
            return Err(RegisterError::PriorThreadRunning(handle));
        }
    }
    t.insert(device.to_string(), handle);
    Ok(())
}

pub fn take_rip_thread(device: &str) -> Option<JoinHandle<()>> {
    // Recover from poison rather than `.ok()?`: a poisoned RIP_THREADS means a
    // worker panicked, exactly when `handle_stop` must still recover the
    // handle to drain before wiping staging (else v0.13.6 stop-without-drain).
    RIP_THREADS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(device)
}

/// Spawn a rip-related worker thread and register its `JoinHandle` in
/// `RIP_THREADS` atomically. Use this for every scan/rip code path —
/// `handle_stop` relies on the registration to drain the thread before
/// wiping staging. Bypassing this (`std::thread::spawn` directly)
/// reintroduces the v0.13.6 bug: stop returning before a handle was
/// registered.
///
/// `role` tags the OS thread name; `device` is the registration key.
/// Registration happens BEFORE the worker runs `f`.
pub fn spawn_rip_thread<F>(device: &str, role: &str, f: F) -> std::io::Result<()>
where
    F: FnOnce() + Send + 'static,
{
    // Nothing reopens admission once a stop begins, so a late request's rip is refused.
    if crate::server::SHUTDOWN.load(std::sync::atomic::Ordering::Acquire) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "the server is stopping",
        ));
    }
    let name = format!("{}-{}", role, device);
    // Per-thread span carrying build + device for the worker's whole life;
    // tracing spans are thread-local, so events from this crate AND from
    // libfreemkv (called synchronously here) can be attributed to a build.
    let span_build = crate::server::VERSION_LABEL;
    let span_device = device.to_string();
    let span_role = role.to_string();
    // Registration gate (see doc): `recv()` is `Ok` only if we won the slot;
    // `Err` means the sender was dropped (rejection, or an unwind between
    // spawn and decision), so the worker must abort before running `f`.
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    let wrapped = move || {
        if go_rx.recv().is_err() {
            // Not registered: another worker owns this device — abort here so
            // a duplicate `/api/rip` POST can't run a second rip.
            return;
        }
        let _span =
            tracing::info_span!("worker", build = span_build, device = %span_device, role = %span_role)
                .entered();
        f();
    };
    let handle = std::thread::Builder::new().name(name).spawn(wrapped)?;
    match register_rip_thread(device, handle) {
        // A stop that began meanwhile may already have looked for threads to join.
        Ok(()) if crate::server::SHUTDOWN.load(std::sync::atomic::Ordering::Acquire) => {
            drop(go_tx);
            if let Some(handle) = take_rip_thread(device) {
                let _ = handle.join();
            }
            Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "the server is stopping",
            ))
        }
        Ok(()) => {
            // Release the worker. A send error is impossible in practice (the
            // receiver cannot be dropped before its `recv` returns) and would
            // only mean the worker is already gone, so it is not actionable.
            let _ = go_tx.send(());
            Ok(())
        }
        Err(RegisterError::PriorThreadRunning(new_handle)) => {
            // A prior worker still owns the slot; we just spawned a duplicate.
            // Drop the gate's sender so it aborts at `recv` without touching
            // the incumbent's staging/Halt, join it, then fail the rollback.
            drop(go_tx);
            if let Err(e) = new_handle.join() {
                tracing::error!(
                    device = %device,
                    "duplicate-spawn worker panicked while being drained: {:?}", e
                );
            }
            Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "a rip thread is already running for this device",
            ))
        }
    }
}

/// Wait (up to `timeout`) for the rip thread for `device` to exit. Returns
/// `Ok(())` if the thread finished within the window or no thread was
/// registered; `Err(())` on timeout.
///
/// Best-effort drain: a timeout is a warning, not a fatal error — the
/// `Halt` was already cancelled by the stop path, so the thread will exit
/// eventually; the timeout just bounds how long the caller blocks.
///
/// The handle is POLLED IN PLACE, every 25 ms — it never leaves
/// `RIP_THREADS` for the duration of the wait.
#[allow(clippy::result_unit_err)]
pub fn join_rip_thread(device: &str, timeout: Duration) -> Result<(), ()> {
    let deadline = std::time::Instant::now() + timeout;
    let handle = loop {
        // One short lock per poll. `Observed` is computed under the lock and
        // the guard is dropped before we sleep, join, or return.
        enum Observed {
            /// No handle registered — nothing to drain.
            Absent,
            /// The registered handle is THIS thread (see the self-join note).
            SelfJoin,
            /// Removed under the same lock that saw it finished, so a worker
            /// registered after it is never the one taken.
            Finished(JoinHandle<()>),
            Running,
        }
        let observed = {
            // Recover from poison: a poisoned map means a worker panicked,
            // exactly when the stop path must still drain before staging is
            // touched. Same convention as everywhere else in this module.
            let mut t = RIP_THREADS.lock().unwrap_or_else(|e| e.into_inner());
            match t.get(device) {
                None => Observed::Absent,
                Some(h) if h.thread().id() == std::thread::current().id() => Observed::SelfJoin,
                Some(h) if h.is_finished() => match t.remove(device) {
                    Some(h) => Observed::Finished(h),
                    None => Observed::Absent,
                },
                Some(_) => Observed::Running,
            }
        };
        match observed {
            Observed::Absent => return Ok(()),
            // Self-join: we're *on* the registered rip thread (e.g. eject_drive
            // from rip_disc's own auto-eject tail). is_finished() can never
            // become true here, so return now and leave the handle registered.
            Observed::SelfJoin => return Ok(()),
            Observed::Finished(h) => break h,
            Observed::Running => {
                if std::time::Instant::now() >= deadline {
                    return Err(());
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    };
    // `is_finished() == true` guarantees `join()` returns without blocking.
    if let Err(e) = handle.join() {
        // join() returns Err(payload) if the thread panicked. The thread DID
        // finish (so we return Ok), but surface the panic so stop / eject /
        // shutdown don't treat a panicked rip as a clean exit.
        tracing::error!(device = %device, "rip thread panicked: {:?}", e);
    }
    Ok(())
}

/// Drain every known rip thread within a single shared `timeout`
/// budget (NOT per-device). The stop path cancels every device's
/// `Halt` token before this is called, so the threads are already
/// winding down in parallel — bounding each `join_rip_thread` by the
/// full `timeout` would let an N-drive shutdown block up to
/// N×`timeout`. Compute one deadline up front and hand each join the
/// time remaining against it, so a 4-drive shutdown is capped at 1×
/// `timeout` total.
pub fn join_all_rip_threads(timeout: Duration) -> bool {
    let devices: Vec<String> = RIP_THREADS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .keys()
        .cloned()
        .collect();
    // Cancel every active rip's halt FIRST, then join: cancelling makes the
    // rip return via its guard Drop impls, leaving a clean resumable dir —
    // otherwise a stale `.sweeping` reads as a crash. (Bitten 2026-06-30.)
    for device in &devices {
        if let Some(h) = device_halt(device) {
            h.cancel();
        }
    }
    let deadline = std::time::Instant::now() + timeout;
    let mut drained = true;
    for device in devices {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if join_rip_thread(&device, remaining).is_err() {
            drained = false;
            tracing::warn!(device = %device, "rip thread did not drain within timeout");
        }
    }
    drained
}

// Per-device cooperative-cancel tokens; the rip thread spawn site allocates one Halt per rip
// and stashes its clone here so the HTTP stop handler (and `eject_drive`) can find it.
static HALTS: once_cell::sync::Lazy<Mutex<std::collections::HashMap<String, Halt>>> =
    once_cell::sync::Lazy::new(|| Mutex::new(std::collections::HashMap::new()));

/// Stash the rip thread's [`Halt`] for later lookup by the stop /
/// eject paths. Called once at the top of every rip; any prior token
/// for the same device is dropped.
pub fn register_halt(device: &str, halt: Halt) {
    // Recover from poison: a silently-dropped registration means
    // /api/stop can never find this device's token, turning Stop into a
    // silent no-op. Recover-and-proceed (same convention as update_state).
    let mut halts = HALTS.lock().unwrap_or_else(|e| e.into_inner());
    halts.insert(device.to_string(), halt);
}

/// The device's registered [`Halt`], or a fresh one registered now if it has none, under one
/// acquisition of the `HALTS` lock: a job's one token, which carries a Stop already pressed.
pub fn adopt_halt(device: &str) -> Halt {
    let mut halts = HALTS.lock().unwrap_or_else(|e| e.into_inner());
    halts.entry(device.to_string()).or_default().clone()
}

/// Look up the device's currently-registered [`Halt`]. Returns `None`
/// if no rip thread is registered for `device`. Cloning the returned
/// token is cheap (Arc bump) — clones share the underlying flag with
/// the rip-side clones already threaded into sweep / patch / mux.
pub fn device_halt(device: &str) -> Option<Halt> {
    // Recover from poison: returning None on poison would make /api/stop a
    // silent no-op (it looks up the token through here). Recover-and-proceed.
    let halts = HALTS.lock().unwrap_or_else(|e| e.into_inner());
    halts.get(device).cloned()
}

/// Stop a device's rip thread and drain it: cancel the per-device [`Halt`]
/// token (which every rip-phase clone polls), then block until the thread
/// finishes or `timeout` elapses. Returns `true` if the thread drained
/// (finished, or there was none) within the budget, `false` on timeout.
///
/// This is the core of the HTTP `/api/stop` handler, extracted so the
/// stop→drain contract is testable by driving the REAL function rather
/// than a replica. `handle_stop` calls this, then layers on the
/// verify-worker drain + STATE reset specific to the web path.
pub fn stop_and_drain(device: &str, timeout: Duration) -> bool {
    if let Some(halt) = device_halt(device) {
        halt.cancel();
    }
    join_rip_thread(device, timeout).is_ok()
}

/// Atomically swap in a new [`Halt`] for `device`, carrying forward a Stop
/// that landed on the outgoing token. Under a SINGLE acquisition of the
/// `HALTS` lock this: reads the outgoing token's `is_cancelled()`, inserts
/// `new`, and — if the old token was already cancelled — cancels `new`.
///
/// Closes a TOCTOU race at the placeholder→real token swap in `rip_disc`:
/// doing read/insert/cancel as three separate steps let a concurrent
/// `/api/stop` landing between the read and the insert get lost, hanging
/// the drain. Holding the lock across all three serialises the two paths.
pub fn swap_halt_carrying_cancel(device: &str, new: Halt) {
    // Recover from poison (same convention as register_halt / device_halt):
    // a dropped swap would strand /api/stop on a token no phase loop reads.
    let mut halts = HALTS.lock().unwrap_or_else(|e| e.into_inner());
    let prior_cancelled = halts.get(device).map(|h| h.is_cancelled()).unwrap_or(false);
    if prior_cancelled {
        // Cancel BEFORE inserting so the token is already in its final state
        // when it becomes visible; a concurrent /api/stop now either sees the
        // old token (and we carry it) or the new cancelled one.
        new.cancel();
    }
    halts.insert(device.to_string(), new);
}

/// Drop the device's registered [`Halt`]. Called from the rip-thread
/// cleanup paths (every early-return branch in `rip_disc`) so a
/// subsequent rip on the same device starts with a fresh token.
pub fn unregister_halt(device: &str) {
    // Recover from poison rather than leaking a stale token that would
    // shadow the next rip's fresh Halt. Recover-and-proceed.
    let mut halts = HALTS.lock().unwrap_or_else(|e| e.into_inner());
    halts.remove(device);
}

/// Roll a device back to idle after a failed `spawn_rip_thread`, undoing
/// the claim identified by `claim_gen` (the value the caller's own
/// [`super::try_claim_active_checked`] returned) and nothing else. The
/// single rollback used by both web handlers and the disc-insert poll
/// loop; the disc is assumed still present.
///
/// Scoped to `claim_gen`, not a liveness check: a failed spawn may be this
/// device's own claim, or a duplicate that lost to a still-running
/// incumbent — rolling back unconditionally would vandalise the winner.
pub fn rollback_failed_spawn(device: &str, claim_gen: u64) {
    {
        // Recover-and-proceed on poison (module convention). Guard is dropped
        // before `unregister_halt` / `update_state` so no two locks are held.
        let s = super::STATE.lock().unwrap_or_else(|e| e.into_inner());
        let current = s.get(device).map(|r| r.claim_gen);
        if current != Some(claim_gen) {
            tracing::warn!(
                device = %device,
                rolling_back = claim_gen,
                in_force = ?current,
                "declining spawn rollback: the device has been re-claimed since \
                 (the spawn that failed was the duplicate, not the incumbent)"
            );
            return;
        }
    }
    super::unregister_halt(device);
    super::update_state(
        device,
        super::RipState {
            device: device.to_string(),
            status: "idle".to_string(),
            disc_present: true,
            ..Default::default()
        },
    );
}

// ─── Per-device drive session ──────────────────────────────────────────────

/// Why the scan's key resolve refused, and what it was asked with.
pub(super) struct BankedRefusal {
    pub(super) error: libfreemkv::Error,
    pub(super) asked: crate::engine::KeySnapshot,
    pub(super) scope: libfreemkv::keys::KeyScope,
}

// The error alone: the snapshot holds the key service's address.
impl std::fmt::Debug for BankedRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BankedRefusal")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl BankedRefusal {
    /// A scan's resolve as its session banks it: the key set, or the refusal.
    pub(super) fn bank(
        keys: super::KeyResult,
        asked: crate::engine::KeySnapshot,
        scope: libfreemkv::keys::KeyScope,
    ) -> (Option<libfreemkv::keys::KeyRing>, Option<Self>) {
        match keys {
            Ok(set) => (Some(set), None),
            Err(error) => (
                None,
                Some(Self {
                    error,
                    asked,
                    scope,
                }),
            ),
        }
    }

    /// Whether the refusal still answers for a rip of `scope` under `cfg`: the key sources gave
    /// it for that scope, it is not one that may pass (an outage, a rate limit, a keydb that
    /// would not load, a Stop, a read failure), and neither the key settings nor the keydb file
    /// changed since.
    pub(super) fn stands(
        &self,
        cfg: &crate::server::config::Config,
        scope: &libfreemkv::keys::KeyScope,
        halt: &libfreemkv::Halt,
    ) -> bool {
        use libfreemkv::error as c;
        let code = self.error.code();
        (7000..=7999).contains(&code)
            && !c::key_service_may_recover(code)
            && code != c::E_KEY_SERVICE_RATE_LIMITED
            && self.scope == *scope
            && self.asked == crate::server::keysource::key_snapshot_under(cfg, halt)
    }
}

/// Persistent drive session — survives across scan → rip transitions.
/// Dropped on eject, stop, or error.
pub(super) struct DriveSession {
    pub(super) drive: libfreemkv::Drive,
    pub(super) disc: Option<libfreemkv::Disc>,
    pub(super) scanned: bool,
    pub(super) probed: bool,
    pub(super) tmdb: Option<crate::server::tmdb::TmdbResult>,
    pub(super) device_path: String,
    /// scan_disc's final key-service verdict for a still-keyless disc, so rip_disc
    /// classifies from the key request's own outcome instead of re-probing.
    pub(super) key_verdict: Option<crate::server::keysource::ServiceReachability>,
    /// The rip's key set, resolved once right after the scan (KU §2.1); memory only.
    pub(super) keys: Option<libfreemkv::keys::KeyRing>,
    /// Why the scan's resolve refused (no key, a key-source failure, …), when it did.
    pub(super) key_error: Option<BankedRefusal>,
    /// The sectors the scan's key resolve read off the disc, so a later resolve (an outage
    /// retry, the rip's re-resolve) asks the sources without reading the disc again.
    pub(super) key_reads: crate::server::keysource::KeyReads,
}

/// Global drive sessions — one per device.
static SESSIONS: once_cell::sync::Lazy<Mutex<std::collections::HashMap<String, DriveSession>>> =
    once_cell::sync::Lazy::new(|| Mutex::new(std::collections::HashMap::new()));

// Last-known disc identity per device (UDF Volume Identifier). Kept separate from
// `DriveSession` so it OUTLIVES the session for `rediscover_drive`.
static DISC_IDENTITY: once_cell::sync::Lazy<Mutex<std::collections::HashMap<String, String>>> =
    once_cell::sync::Lazy::new(|| Mutex::new(std::collections::HashMap::new()));

pub(super) fn take_session(device: &str) -> Option<DriveSession> {
    // Recover-and-proceed on poison (matching store_session / register_halt):
    // returning None here would have the caller open a fresh drive even though
    // a usable session was sitting under the poisoned lock.
    SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(device)
}

// Record (or clear) the device's cached disc identity for the rediscovery path. An empty
// `volume_id` still CLEARS any previous entry (skipping the write would leave a stale
// identity).
pub(super) fn cache_disc_identity(device: &str, volume_id: &str) {
    let vid = volume_id.trim();
    // Recover-and-proceed on poison (module convention): a skipped clear is
    // a stale identity, which is worse than no identity.
    let mut ids = DISC_IDENTITY.lock().unwrap_or_else(|e| e.into_inner());
    if vid.is_empty() {
        ids.remove(device);
    } else {
        ids.insert(device.to_string(), vid.to_string());
    }
}

pub(super) fn store_session(device: &str, session: DriveSession) {
    // Cache the scanned disc's volume identifier before storing, so the
    // rediscovery path can match it after the session is dropped.
    cache_disc_identity(
        device,
        session
            .disc
            .as_ref()
            .map(|d| d.volume_id.as_str())
            .unwrap_or(""),
    );
    // Recover-and-proceed on poison (matching register_halt / register_rip_thread):
    // dropping the session silently would make session_is_scanned return false
    // and fire a redundant 10-30s re-scan (clearing TMDB metadata in the UI).
    SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(device.to_string(), session);
}

// macOS unpublishes a disc's IOMedia while this process holds the drive exclusively, so
// the registry probe reads a held disc as ejected; ask the drive through the held handle.
pub(super) fn held_drive_presence(device: &str) -> Option<libfreemkv::DiscPresence> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    // Recover-and-proceed on poison (module convention).
    let mut sessions = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    let session = sessions.get_mut(device)?;
    Some(presence_from_status(session.drive.drive_status()))
}

pub(super) fn presence_from_status(status: libfreemkv::DriveStatus) -> libfreemkv::DiscPresence {
    use libfreemkv::{DiscPresence, DriveStatus};
    match status {
        DriveStatus::DiscPresent => DiscPresence::Present,
        DriveStatus::NoDisc | DriveStatus::TrayOpen => DiscPresence::Absent,
        // Spinning up, or no answer (e.g. the handle's halt token was cancelled): settles nothing.
        DriveStatus::NotReady | DriveStatus::Unknown => DiscPresence::Settling,
    }
}

/// Stop releases the drive the idle session holds, so a stopped disc stays visible to
/// the presence probe. A device re-claimed since `entry_gen` belongs to a new job.
pub fn release_stopped_drive(device: &str, entry_gen: Option<u64>) {
    let current_gen = super::state::STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(device)
        .map(|rs| rs.claim_gen);
    if current_gen == entry_gen {
        drop_session(device);
    }
}

// Is a rip/scan worker for `device` still running? A fact `is_busy` cannot give: a worker
// writes its TERMINAL status, then keeps running its tail.
pub(super) fn rip_thread_running(device: &str) -> bool {
    // Recover-and-proceed on poison (module convention): a poisoned map means
    // a worker panicked, and reporting "nothing is running" there is the
    // permission-to-tear-down this predicate exists to withhold.
    RIP_THREADS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(device)
        .is_some_and(|h| !h.is_finished())
}

// Where a rip found its drive again after a USB re-enumeration, while it runs.
static MOVED_DRIVES: Mutex<std::collections::BTreeMap<String, String>> =
    Mutex::new(std::collections::BTreeMap::new());

// `device`'s rip goes on at `path`; `None` once it is over.
pub(super) fn note_drive_path(device: &str, path: Option<&str>) {
    let mut moved = MOVED_DRIVES.lock().unwrap_or_else(|e| e.into_inner());
    match path {
        Some(path) => moved.insert(device.to_string(), path.to_string()),
        None => moved.remove(device),
    };
}

pub(super) fn moved_drive_path(device: &str) -> Option<String> {
    let moved = MOVED_DRIVES.lock().unwrap_or_else(|e| e.into_inner());
    moved.get(device).cloned()
}

// Whether a worker holds the drive at node `device`, under this name or the one it had when
// its rip began.
pub(super) fn drive_in_use(device: &str) -> bool {
    let moved_here = || {
        let moved = MOVED_DRIVES.lock().unwrap_or_else(|e| e.into_inner());
        moved.values().any(|path| super::device_key(path) == device)
    };
    super::is_busy(device) || rip_thread_running(device) || moved_here()
}

// Evict per-device state on hot-unplug teardown: DISC_IDENTITY always, plus RIP_THREADS/HALTS
// only once the rip thread has exited. Returns true if a finished handle was reaped.
pub(super) fn forget_device_session_state(device: &str) -> bool {
    // Recover-and-proceed on poison (module convention): a skipped eviction
    // here is the unbounded growth this function exists to prevent.
    DISC_IDENTITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(device);
    let reaped = {
        let mut t = RIP_THREADS.lock().unwrap_or_else(|e| e.into_inner());
        if t.get(device).is_some_and(|h| h.is_finished()) {
            // is_finished() == true means join() cannot block, so joining
            // under the lock is safe (same argument as register_rip_thread).
            if let Some(h) = t.remove(device)
                && let Err(e) = h.join()
            {
                tracing::error!(
                    device = %device,
                    "reaped rip thread of a removed device had panicked: {:?}", e
                );
            }
            true
        } else {
            false
        }
    };
    // Take HALTS only after RIP_THREADS is released — never nest the two.
    if reaped {
        unregister_halt(device);
    }
    reaped
}

/// The UDF Volume Identifier last scanned for `device`, if any. Used by
/// `rediscover_drive` to verify a re-enumerated candidate carries the
/// SAME disc, not an unrelated one in a neighbouring drive.
pub(super) fn expected_volume_id(device: &str) -> Option<String> {
    // Recover-and-proceed on poison (module convention): `.ok()?` would return
    // None on a poisoned lock, driving `rediscover_drive` into its UNVERIFIED
    // branch where it can latch the wrong disc in a neighbouring drive.
    DISC_IDENTITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(device)
        .cloned()
}

// True iff `device` has a stored `DriveSession` with `scanned == true`. Lets
// `handle_rip_request` skip a redundant re-scan (which clears the TMDB poster/title).
pub(super) fn session_is_scanned(device: &str) -> bool {
    // Recover-and-proceed on poison (module convention): `.ok()` alone would
    // abandon this check forever after any panic elsewhere under SESSIONS.
    SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(device)
        .map(|sess| sess.scanned)
        .unwrap_or(false)
}

/// The key set and Volume ID the scan of `device`'s disc resolved (memory only): what an
/// inserted disc lends its staged image's resume.
pub(super) fn session_rip_keys(
    device: &str,
) -> (Option<libfreemkv::keys::KeyRing>, Option<[u8; 16]>) {
    let sessions = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(sess) = sessions.get(device) else {
        return (None, None);
    };
    let vid = sess.disc.as_ref().and_then(|d| d.aacs_volume_id());
    (sess.keys.clone(), vid)
}

pub(super) fn drop_session(device: &str) {
    // Recover-and-proceed on poison (matching store_session / take_session):
    // silently no-op'ing here would leak a stale DriveSession in the map, so a
    // later store_session would overwrite it and warn about a missing removal.
    SESSIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(device);
}

/// After a USB re-enumeration (bridge crash) the drive may have another device path. Probe
/// the original and then the other drives of the machine that no worker holds, for the one
/// that still has the disc. Returns its path.
pub(super) fn rediscover_drive(
    device: &str,
    original_path: &str,
    halt: &libfreemkv::Halt,
) -> Option<String> {
    #[cfg(test)]
    if let Some(path) = REDISCOVERED.with(|slot| slot.borrow_mut().take()) {
        return Some(path);
    }
    let others: Vec<String> = (super::poll_list_drives().into_iter())
        .map(|d| d.path)
        .filter(|p| {
            let node = super::device_key(p);
            p != original_path && (node == device || !drive_in_use(&node))
        })
        .collect();
    rediscover_drive_with(
        device,
        original_path,
        &others,
        expected_volume_id(device).as_deref(),
        |p| libfreemkv::disc_presence(std::path::Path::new(p)),
        probe_volume_id,
        || sleep_unless_halted(halt, SETTLE_PAUSE),
    )
}

#[cfg(test)]
thread_local! {
    // Where a test says the drive came back after a transport fault.
    pub(super) static REDISCOVERED: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// Sleep `dur`, waking early on `halt`; false if halted.
pub(super) fn sleep_unless_halted(halt: &libfreemkv::Halt, dur: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + dur;
    while !halt.is_cancelled() {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return true;
        }
        std::thread::sleep(left.min(libfreemkv::halt::WAIT_SLICE));
    }
    false
}

// Pause between re-probes of a candidate whose presence is still settling.
const SETTLE_PAUSE: std::time::Duration = std::time::Duration::from_secs(2);
const SETTLE_RETRIES: u32 = 10;

// `rediscover_drive` with its hardware I/O injected; `pause` returns false once halted.
fn rediscover_drive_with(
    device: &str,
    original_path: &str,
    others: &[String],
    expected_vid: Option<&str>,
    mut presence: impl FnMut(&str) -> libfreemkv::Result<libfreemkv::DiscPresence>,
    mut volume_id: impl FnMut(&str) -> Option<String>,
    mut pause: impl FnMut() -> bool,
) -> Option<String> {
    use libfreemkv::DiscPresence::{Present, Settling};
    // Stable disc identifier from the last scan. Another drive must carry the same disc
    // before we accept it, else one with an unrelated disc could win.
    for path in std::iter::once(original_path).chain(others.iter().map(String::as_str)) {
        let original = path == original_path;
        // The original node settling is our drive spinning up (the re-open path waits
        // for it); a settling neighbour is re-probed, bounded, until it settles.
        let mut answer = presence(path);
        let mut retries = 0;
        while !original && matches!(answer, Ok(Settling)) && retries < SETTLE_RETRIES {
            if !pause() {
                return None;
            }
            retries += 1;
            answer = presence(path);
        }
        let accept = match answer {
            Ok(Present) => true,
            Ok(Settling) => original,
            _ => false,
        };
        if !accept {
            continue;
        }

        // Same physical device node, so it's by definition the same drive: accept without
        // a disc-identity read, a redundant probe of a drive we already trust.
        if original {
            tracing::info!(
                device = %device,
                new_path = %path,
                "rediscovered drive after USB re-enumeration (path unchanged)"
            );
            return Some(path.to_string());
        }

        // Without an identity to compare, only the one other drive there is can be ours.
        let Some(expected) = expected_vid else {
            if others.len() > 1 {
                continue;
            }
            tracing::warn!(
                device = %device,
                new_path = %path,
                "rediscovered drive after USB re-enumeration (UNVERIFIED — no stored disc identity to confirm it is the same disc)"
            );
            return Some(path.to_string());
        };

        let probed = volume_id(path);
        if candidate_identity_confirmed(probed.as_deref(), expected) {
            let vid = probed.as_deref().unwrap_or_default();
            tracing::info!(
                device = %device,
                new_path = %path,
                volume_id = %vid_for_log(vid),
                "rediscovered drive after USB re-enumeration (disc identity confirmed)"
            );
            return Some(path.to_string());
        }
        match probed {
            Some(vid) => {
                tracing::warn!(
                    device = %device,
                    candidate = %path,
                    candidate_volume_id = %vid_for_log(&vid),
                    expected_volume_id = %vid_for_log(expected),
                    "skipping rediscovery candidate — disc identity mismatch (unrelated disc in another drive)"
                );
            }
            None => {
                tracing::warn!(
                    device = %device,
                    candidate = %path,
                    "skipping rediscovery candidate — could not read disc identity to confirm match"
                );
            }
        }
    }
    None
}

// Whether another drive's probed volume id confirms it carries the
// expected disc (`probed` is `None` if the identity read itself failed).
// Extracted from `rediscover_drive` for unit-testability without hardware I/O.
fn candidate_identity_confirmed(probed: Option<&str>, expected: &str) -> bool {
    probed == Some(expected)
}

// A disc-supplied UDF Volume Identifier, made safe to put in a log field — these `tracing`
// fields reach `autorip.log`/stderr unescaped, so a crafted disc could inject ANSI.
fn vid_for_log(vid: &str) -> String {
    crate::server::log::sanitize_log_msg(vid)
}

// Read the UDF Volume Identifier of the disc in the drive at `path`, for
// rediscovery identity matching. Returns None on any failure; the caller
// treats that as "not a confirmed match" and keeps probing.
fn probe_volume_id(path: &str) -> Option<String> {
    // TODO(step1-followup): NOT migrated to DiscSession, which treats
    // wait_ready/init failures as advisory instead of fail-fast-to-None —
    // folding it in would change rediscovery's short-circuit semantics.
    let mut drive = freemkv_engine::drive::open(std::path::Path::new(path)).ok()?;
    drive.wait_ready().ok()?;
    drive.init().ok()?;
    let id = libfreemkv::Disc::identify(&mut drive).ok()?;
    drive.close();
    let vid = id.volume_id.trim();
    if vid.is_empty() {
        None
    } else {
        Some(vid.to_string())
    }
}

#[cfg(test)]
#[path = "session_rediscover_tests.rs"]
mod rediscover_tests;

#[cfg(test)]
#[path = "session_rollback_tests.rs"]
mod rollback_tests;

#[cfg(test)]
#[path = "session_stop_release_tests.rs"]
mod stop_release_tests;
