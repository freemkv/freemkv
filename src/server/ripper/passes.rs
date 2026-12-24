//! The server's side of the engine's recovery passes (one multipass implementation, the
//! engine's, used by the CLI, the app and the server). The host owns the held drive: it
//! brings it back after a USB bridge crash and un-wedges it before each patch pass; keeping
//! the passes going past a failed or wedged pass (autorip 1.7.7) is the run's
//! `MultipassOpts`. The sink narrates every pass into the device log and the pass tiles,
//! and measures the loss the abort gate decides on from the promoted mapfile.

use super::session::{self, DriveSession, drop_session, rediscover_drive};
use super::state::{
    self, PassContext, PassProgressState, push_pass_state, set_pass_progress, update_state_with,
};
use super::{log_init_recovery_failure, open_drive_with_backoff};
use crate::server::util::{BYTES_PER_GIB, BYTES_PER_MIB, MILLIS_PER_SEC};
use freemkv_engine::RecoveryEvent;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

/// Pass 1 attempts before transport-failure recovery gives up.
pub(super) const MAX_PASS1_ATTEMPTS: u32 = 10;

/// The held drive the passes read, and what the server does between them.
pub(super) struct ServerPassHost<'a> {
    pub(super) device: &'a str,
    pub(super) device_path: &'a str,
    pub(super) session: &'a mut DriveSession,
    /// The device's halt flag (the drive's), which ends a recovery wait.
    pub(super) halt: Arc<AtomicBool>,
    pub(super) user_halt: Arc<AtomicBool>,
    pub(super) delay_secs: u64,
    /// Pass 1's attempt count so far (set on a transport fault).
    pub(super) attempt: u32,
    /// The sweep's transport recovery gave up, or its attempts ran out (the
    /// recovery-exhausted messages apply).
    pub(super) gave_up: bool,
    /// A Stop ended a transport recovery.
    pub(super) halted: bool,
    /// What a lost drive must have again before it is read; `None`: opening it is enough.
    pub(super) bus: Option<BusEncrypted<'a>>,
}

/// A bus-encrypted disc, and what removes that encryption: the AACS host key, which only
/// `Disc::scan` sets up on a drive, or the drive's own unlocked firmware. A USB reset can
/// take either away, so a drive that lost its connection must have it again before a pass
/// reads on: its sectors would otherwise be stored still bus-encrypted, with no error.
pub(super) struct BusEncrypted<'a> {
    disc: &'a libfreemkv::Disc,
    /// The drive's firmware removes it; else the host key does.
    firmware: bool,
    /// The options the rip scans with.
    opts: &'a dyn Fn() -> libfreemkv::ScanOptions,
    /// A patch pass lost the drive (set by the sink); the next one checks it first.
    lost: Arc<AtomicBool>,
    /// That check failed: the passes read this instead of the drive.
    refused: Option<NoDrive>,
}

// What came of setting up a lost drive again.
#[derive(Debug, PartialEq, Eq)]
enum Rescan {
    Ready,
    Stopped,
    /// Why the drive must not be read on.
    Refused(String),
}

impl<'a> BusEncrypted<'a> {
    /// `disc` as it was scanned on `drive`; `None` when it has no bus encryption to remove.
    pub(super) fn of(
        disc: &'a libfreemkv::Disc,
        drive: &libfreemkv::Drive,
        opts: &'a dyn Fn() -> libfreemkv::ScanOptions,
        lost: Arc<AtomicBool>,
    ) -> Option<Self> {
        use libfreemkv::BusRoute::{Firmware, HostCert};
        let firmware = match disc.bus_route(drive)? {
            Firmware(_) => true,
            HostCert => false,
            _ => return None,
        };
        let encrypted = disc.aacs.as_ref().is_some_and(|a| a.bus_encryption);
        encrypted.then_some(Self {
            disc,
            firmware,
            opts,
            lost,
            refused: None,
        })
    }

    // Whether `drive`, just opened and initialised, removes the bus encryption again.
    fn set_up(&self, drive: &mut libfreemkv::Drive, halt: &libfreemkv::Halt) -> Rescan {
        if !self.firmware {
            return self.rescan(drive, halt);
        }
        // `init` also succeeds on a drive whose unlock it was refused.
        match drive.unlocked_by() {
            Some(_) => Rescan::Ready,
            None => Rescan::Refused("the drive's firmware could not be unlocked again".into()),
        }
    }

    fn rescan(&self, drive: &mut libfreemkv::Drive, halt: &libfreemkv::Halt) -> Rescan {
        let opts = libfreemkv::ScanOptions {
            halt: Some(halt.clone()),
            ..(self.opts)()
        };
        let scanned = libfreemkv::Disc::scan(drive, &opts);
        if halt.is_cancelled() {
            return Rescan::Stopped;
        }
        match scanned {
            Ok(again) => self.verdict(&again, again.bus_route(drive)),
            Err(e) => Rescan::Refused(format!("the scan failed (E{})", e.code())),
        }
    }

    // Whether the drive that scanned as `again`, its bus barrier removed by `route`, reads the
    // same disc as well as the first one did.
    fn verdict(&self, again: &libfreemkv::Disc, route: Option<libfreemkv::BusRoute>) -> Rescan {
        use libfreemkv::BusRoute::{Firmware, HostCert};
        let hash = |disc: &libfreemkv::Disc| disc.aacs.as_ref().map(|a| a.disc_hash.clone());
        if hash(again) != hash(self.disc) {
            return Rescan::Refused("the drive holds another disc".into());
        }
        // A scan that no longer sees the bus encryption would not say that its key is missing.
        let sees_it = again.aacs.as_ref().is_some_and(|a| a.bus_encryption);
        match route {
            Some(HostCert | Firmware(_)) if sees_it => Rescan::Ready,
            _ => Rescan::Refused("the drive did not give its bus key again".into()),
        }
    }
}

/// Stands in for a drive that must not be read on: every read fails as on a dead bus, so a
/// patch pass ends as it does when the drive is gone.
struct NoDrive;

impl libfreemkv::SectorSource for NoDrive {
    fn read_sectors(
        &mut self,
        _lba: u32,
        _count: u16,
        _buf: &mut [u8],
        _recovery: bool,
    ) -> libfreemkv::Result<usize> {
        Err(libfreemkv::Error::ScsiError {
            opcode: 0x28,
            status: libfreemkv::scsi::SCSI_STATUS_TRANSPORT_FAILURE,
            sense: None,
        })
    }
}

impl freemkv_engine::PassHost for ServerPassHost<'_> {
    fn reader(&mut self) -> &mut dyn libfreemkv::SectorSource {
        match self.bus.as_mut().and_then(|h| h.refused.as_mut()) {
            Some(none) => none,
            None => &mut self.session.drive,
        }
    }

    // Pass 1 with transport-failure recovery: the Initio USB-SATA bridge crashes on damaged
    // sectors, causing a USB re-enumeration (sg device renumbers). Re-open the drive at its
    // new path; the engine sweeps again, resuming the mapfile, while attempts remain.
    fn recover_transport(&mut self, attempt: u32, _e: &libfreemkv::Error) -> bool {
        self.attempt = attempt;
        let recovered = self.recover(attempt);
        self.gave_up = !recovered && !self.halted;
        if recovered {
            // The next attempt; past `MAX_PASS1_ATTEMPTS` the engine stops sweeping.
            self.attempt = attempt + 1;
            if self.attempt > MAX_PASS1_ATTEMPTS {
                crate::server::log::device_log(self.device, "Pass 1: max attempts reached");
                self.gave_up = true;
            }
        }
        recovered
    }

    // Un-wedge the drive in SOFTWARE before each retry pass: grinding a bad cluster leaves it
    // in a HARDWARE_ERROR wedge needing a power-cycle. spin_cycle() does that WITHOUT ejecting
    // (slot-loading drive).
    fn before_patch(&mut self, pass: u32) {
        if let Err(e) = self.session.drive.spin_cycle() {
            // spin_cycle's SCSI command failed (dead bus / file-backed resume). Fall back to
            // a short passive idle for SOME recovery time — a bridge transport fault
            // self-recovers in ~15s of idle.
            crate::server::log::device_log(
                self.device,
                &format!("drive spin-cycle before pass {pass} failed ({e}); settling 15 s instead"),
            );
            // Short idle in 1 s slices so a user halt stays responsive.
            for _ in 0..15 {
                if self.user_halt.load(Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        } else {
            crate::server::log::device_log(
                self.device,
                &format!("drive spin-cycled (soft un-wedge, no eject) before pass {pass}"),
            );
        }
        self.set_up_if_lost(pass);
    }
}

// A failed patch pass ended the retries (`OnPatchFailure::Finish`); the rip continues
// with what was read. Logs the failure's category and the action it calls for.
fn log_patch_failure(device: &str, user_halt: &AtomicBool, pass: u32, e: &libfreemkv::Error) {
    // Categorize the failure for debugging
    let error_category = if e.code() == 4000 {
        "SCSI_ERROR"
    } else if e.code() >= 6000 && e.code() < 7000 {
        "DISC_READ_ERROR"
    } else if e.code() >= 1000 && e.code() < 2000 {
        "DEVICE_ERROR"
    } else {
        &format!("ERROR_CODE_{}", e.code())
    };

    let sense_info = e.scsi_sense().map(|s| {
        format!(
            "sense_key={:02x} ASC={:02x} ASCQ={:02x}",
            s.sense_key, s.asc, s.ascq
        )
    });

    if user_halt.load(Ordering::Relaxed) {
        crate::server::log::device_log(
            device,
            &format!(
                "PASS {} CANCELLED: user halt category={} error_code={}",
                pass,
                error_category,
                e.code()
            ),
        );

        if let Some(info) = sense_info {
            crate::server::log::device_log(device, &info);
        }
    } else {
        crate::server::log::device_log(
            device,
            &format!(
                "PASS {} FAILED: strategy=patch_recovery category={} error_code={} {}",
                pass,
                error_category,
                e.code(),
                sense_info.unwrap_or_default()
            ),
        );

        // Log which recovery phase failed
        crate::server::log::device_log(
            device,
            &format!(
                "STRATEGY_FAILURE: patch_recovery FAILED at disc.patch() with category={} (sense_key={:?}, ASC={:?})",
                error_category,
                e.scsi_sense().map(|s| s.sense_key),
                e.scsi_sense().map(|s| s.asc)
            ),
        );

        // Provide actionable guidance based on error type
        if e.is_scsi_transport_failure() {
            crate::server::log::device_log(
                device,
                "ACTION_REQUIRED: Transport failure detected — USB bridge crashed. Eject disc and power-cycle drive before retrying.",
            );
        } else if e.scsi_sense().is_some_and(|s| s.is_hardware_error()) {
            crate::server::log::device_log(
                device,
                "ACTION_REQUIRED: Drive hardware error detected — drive may be failing. Consider replacing optical drive.",
            );
        } else if e.scsi_sense().is_some_and(|s| s.asc == 0x20) {
            crate::server::log::device_log(
                device,
                "ACTION_REQUIRED: ILLEGAL REQUEST (ASC=0x20) — drive firmware wedged. Power-cycle USB drive to clear state.",
            );
        }
    }
}

// The drive at `path` opened anew and initialised, under `halt`.
fn reopen(path: &str, halt: &libfreemkv::Halt) -> libfreemkv::Result<libfreemkv::Drive> {
    let mut drive = super::open_rip_drive(path)?;
    drive.attach(halt);
    drive.wait_ready()?;
    drive.init()?;
    if let Err(e) = drive.probe_disc() {
        tracing::warn!(path, error = %e, "drive probe_disc failed (continuing)");
    }
    Ok(drive)
}

impl ServerPassHost<'_> {
    // The last patch pass ended on a transport fault. libfreemkv may have reopened the drive
    // underneath, but whatever removed the bus encryption may be gone.
    fn set_up_if_lost(&mut self, pass: u32) {
        let Some(bus) = &mut self.bus else {
            return;
        };
        if !bus.lost.swap(false, Ordering::Relaxed) {
            return;
        }
        crate::server::log::device_log(
            self.device,
            &format!("PASS {pass}: the last pass lost the drive; setting it up again first"),
        );
        let halt = libfreemkv::Halt::from_arc(self.user_halt.clone());
        let set_up = if self.session.drive.unlocked_by().is_some() {
            // The held handle keeps the name of an unlock that is gone: only a new one tells.
            match reopen(&self.session.device_path, &halt) {
                Ok(mut drive) => {
                    let set_up = bus.set_up(&mut drive, &halt);
                    if set_up == Rescan::Ready {
                        self.session.drive = drive;
                    }
                    set_up
                }
                Err(_) if halt.is_cancelled() => Rescan::Stopped,
                Err(e) => Rescan::Refused(format!("the drive did not open again (E{})", e.code())),
            }
        } else {
            bus.set_up(&mut self.session.drive, &halt)
        };
        bus.refused = match set_up {
            // The engine sees a Stop itself, before this pass reads.
            Rescan::Ready | Rescan::Stopped => None,
            Rescan::Refused(why) => {
                crate::server::log::device_log(
                    self.device,
                    &format!(
                        "PASS {pass}: {why}. Its sectors would stay bus-encrypted, so no more is read from the drive in this rip"
                    ),
                );
                Some(NoDrive)
            }
        };
    }

    // Drop the stale drive, wait for the USB re-enumeration, re-open the drive at its
    // original path or a shifted sg number. `false` when it cannot be brought back.
    fn recover(&mut self, attempt: u32) -> bool {
        // Transport failure — bridge crashed: drop the stale drive, wait for the USB
        // re-enumeration, re-open on the new path.
        crate::server::log::device_log(
            self.device,
            &format!(
                "Pass 1 attempt {attempt}: transport failure (bridge crash), waiting for USB re-enumeration"
            ),
        );
        drop_session(self.device);

        // Wait for USB re-enumeration (delay snapshotted at the top of
        // `rip_disc`), then re-discover the drive at its original path or a
        // shifted sg number. A Stop ends either wait.
        let recovery_halt = libfreemkv::Halt::from_arc(self.halt.clone());
        // Rediscover from where the drive is NOW: an earlier recovery may have moved it
        // off the original sg node, which another drive may since have taken.
        let current = self.session.device_path.clone();
        let new_path = if session::sleep_unless_halted(
            &recovery_halt,
            std::time::Duration::from_secs(self.delay_secs),
        ) {
            rediscover_drive(self.device, &current, &recovery_halt)
        } else {
            None
        };
        if recovery_halt.is_cancelled() {
            crate::server::log::device_log(
                self.device,
                "Pass 1 cancelled (halt) during transport-failure recovery",
            );
            self.halted = true;
            return false;
        }
        let Some(p) = new_path.as_deref() else {
            crate::server::log::device_log(
                self.device,
                "Pass 1: could not re-discover drive after transport failure strategy=usb_re_enumeration FAILED",
            );
            crate::server::log::device_log(
                self.device,
                &format!(
                    "STRATEGY_FAILURE: usb_re_enumeration FAILED — no valid drive path found from {current} (an sgN path is also probed at its neighbouring sg numbers)"
                ),
            );
            return false;
        };
        if p == current {
            crate::server::log::device_log(
                self.device,
                &format!("Pass 1 attempt {attempt}: drive still at {p}, attempting re-open"),
            );
        } else {
            crate::server::log::device_log(
                self.device,
                &format!(
                    "Pass 1 attempt {attempt}: drive rediscovered at {p} (was {current}, original={}), attempting re-open",
                    self.device_path
                ),
            );
        }

        // Retry Drive::open with exponential backoff (firmware may not be ready yet; a
        // same-sg re-enumeration leaves it just as cold as a shifted one).
        let mut drive = match open_drive_with_backoff(self.device, attempt, p, self.delay_secs) {
            Some(d) => d,
            None => return false,
        };

        if let Err(e) = drive.wait_ready() {
            crate::server::log::device_log(
                self.device,
                &format!(
                    "Pass 1 attempt {attempt}: Drive::wait_ready({}) failed strategy=transport_failure_recovery error={} — recovery path exhausted",
                    p,
                    e.code()
                ),
            );

            let failure_category = if e.code() == 4000 {
                "SCSI_ERROR"
            } else {
                &format!("ERROR_CODE_{}", e.code())
            };

            crate::server::log::device_log(
                self.device,
                &format!(
                    "STRATEGY_FAILURE: transport_failure_recovery FAILED at Drive::wait_ready category={} error_code={}",
                    failure_category,
                    e.code()
                ),
            );

            return false;
        }

        if let Err(e) = drive.init() {
            crate::server::log::device_log(
                self.device,
                &format!(
                    "Pass 1 attempt {attempt}: Drive::init({}) failed strategy=transport_failure_recovery error={} sense_key={:?} ASC={:?} — recovery path exhausted",
                    p,
                    e.code(),
                    e.scsi_sense().map(|s| s.sense_key),
                    e.scsi_sense().map(|s| s.asc)
                ),
            );

            // A wedged firmware needs a power-cycle, shifted sg or not.
            log_init_recovery_failure(self.device, &e);

            return false;
        }

        // Engage disc-type read mode before any read
        // (idempotent); mirrors scan_disc and the other
        // open paths, which all call probe_disc() after init().
        if let Err(e) = drive.probe_disc() {
            tracing::warn!(device = %self.device, error = %e, "drive probe_disc failed (continuing)");
        }

        if let Some(bus) = &self.bus {
            crate::server::log::device_log(
                self.device,
                &format!(
                    "Pass 1 attempt {attempt}: setting up the removal of the disc's bus encryption again"
                ),
            );
            match bus.set_up(&mut drive, &recovery_halt) {
                Rescan::Ready => {}
                Rescan::Stopped => {
                    crate::server::log::device_log(
                        self.device,
                        "Pass 1 cancelled (halt) during transport-failure recovery",
                    );
                    self.halted = true;
                    return false;
                }
                Rescan::Refused(why) => {
                    crate::server::log::device_log(
                        self.device,
                        &format!(
                            "STRATEGY_FAILURE: transport_failure_recovery FAILED: {why}. Sectors read now would stay bus-encrypted, so the pass ends here; a new start goes on from what was read."
                        ),
                    );
                    return false;
                }
            }
        }

        self.session.drive = drive;
        self.session.device_path = p.to_string();

        crate::server::log::device_log(
            self.device,
            &format!(
                "Pass 1 attempt {attempt}: transport_failure_recovery SUCCESS — resuming from mapfile at {p}"
            ),
        );
        true
    }
}

/// The passes' narration: the device log, the pass tiles, and the loss at the promotion.
pub(super) struct ServerPassSink<'a> {
    pub(super) ctx: &'a PassContext,
    pub(super) title: &'a libfreemkv::DiscTitle,
    pub(super) bps: f64,
    pub(super) total_passes: u8,
    pub(super) is_iso: bool,
    pub(super) mapfile: &'a std::path::Path,
    pub(super) user_halt: Arc<AtomicBool>,
    /// A patch pass ended on a transport fault (see [`BusEncrypted`]).
    pub(super) lost: Arc<AtomicBool>,
    pass: AtomicU8,
    state: Mutex<PassProgressState>,
}

impl<'a> ServerPassSink<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        ctx: &'a PassContext,
        title: &'a libfreemkv::DiscTitle,
        bps: f64,
        total_passes: u8,
        is_iso: bool,
        mapfile: &'a std::path::Path,
        user_halt: Arc<AtomicBool>,
    ) -> Self {
        ServerPassSink {
            ctx,
            title,
            bps,
            total_passes,
            is_iso,
            mapfile,
            user_halt,
            lost: Arc::new(AtomicBool::new(false)),
            pass: AtomicU8::new(1),
            state: Mutex::new(PassProgressState::new()),
        }
    }

    fn device(&self) -> &str {
        &self.ctx.device
    }

    fn reset_pass(&self, pass: u32) {
        self.pass
            .store(pass.min(u8::MAX as u32) as u8, Ordering::Relaxed);
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = PassProgressState::new();
    }

    // Runs every read block (~64 KB); throttled to a 250 ms UI push (libfreemkv's snapshot
    // republish cadence). Tracks the last sample for ETA.
    fn pass_progress(&self, p: &libfreemkv::progress::PassProgress) {
        {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            s.last_work_done = p.work_done;
            s.last_work_total = p.work_total;
            if s.last_update.elapsed().as_millis() < 250 {
                return;
            }
        }
        let pass = self.pass.load(Ordering::Relaxed);
        push_pass_state(self.ctx, p, self.bps, pass, self.total_passes, &self.state);
    }

    fn milestone(&self, e: &RecoveryEvent<'_>) {
        let device = self.device();
        let total_passes = self.total_passes;
        match *e {
            RecoveryEvent::PassStart { pass: 1, .. } => {
                // Pass 1: disc → ISO (fast sweep, skip-forward on failure).
                crate::server::log::device_log(
                    device,
                    &format!("Pass 1/{total_passes}: disc → ISO"),
                );
                set_pass_progress(self.ctx, 1, total_passes, 0, 0, 0);
                self.reset_pass(1);
            }
            RecoveryEvent::PassStart {
                pass,
                good,
                pending,
                unreadable,
            } => {
                let p = pass.min(u8::MAX as u32) as u8;
                // Flip the UI to the new pass BEFORE the settle, so the tile shows
                // "pass N · retrying · 0%" immediately instead of carrying the prior
                // pass's stale 99% through the drive settle.
                set_pass_progress(self.ctx, p, total_passes, good, pending, unreadable);
                self.reset_pass(pass);
                // Paint the map at pass start, BEFORE the settle. Otherwise the bar sits
                // all-green until the patch loop's first emission — most visible on resume.
                if let Some(snap) = freemkv_engine::progress_snapshot_from_mapfile(
                    self.mapfile,
                    Some(self.title),
                    libfreemkv::progress::PassKind::Trim { reverse: true },
                    self.ctx.bytes_total_disc,
                ) {
                    push_pass_state(self.ctx, &snap, self.bps, p, total_passes, &self.state);
                }
                crate::server::log::device_log(
                    device,
                    &format!(
                        "PASS {pass}/{total_passes}: retrying bad ranges (bpt=1) bytes_pending={pending}"
                    ),
                );
            }
            RecoveryEvent::PassDone {
                pass: 1,
                good,
                unreadable,
                pending,
                ..
            } => crate::server::log::device_log(
                device,
                &format!(
                    "Pass 1 done: {:.2} GB good, {:.2} MB unreadable, {:.2} MB pending",
                    good as f64 / BYTES_PER_GIB,
                    unreadable as f64 / BYTES_PER_MIB,
                    pending as f64 / BYTES_PER_MIB,
                ),
            ),
            RecoveryEvent::PassDone {
                pass,
                unreadable,
                pending,
                recovered,
                wedged,
                halted,
                ..
            } => {
                if wedged {
                    self.lost.store(true, Ordering::Relaxed);
                }
                let exit_str = if halted {
                    " (halt)"
                } else if wedged {
                    " (DRIVE WEDGED: fast-fail sense — retries aborted, needs spin-cycle/power-cycle)"
                } else {
                    ""
                };
                // All three buckets: recovered this pass, still-pending, and given-up
                // unreadable (0 until the promotion).
                crate::server::log::device_log(
                    device,
                    &format!(
                        "Pass {pass} done: recovered {:.2} MB this pass; {:.2} MB still bad, {:.2} MB unreadable{exit_str}",
                        recovered as f64 / BYTES_PER_MIB,
                        pending as f64 / BYTES_PER_MIB,
                        unreadable as f64 / BYTES_PER_MIB,
                    ),
                );
            }
            RecoveryEvent::PatchesStart { max, pending } => crate::server::log::device_log(
                device,
                // Patch passes are 2..=max+1 (pass 1 is the sweep).
                &format!(
                    "PASS 2-{}: retry loop starting max_retries={max} bytes_pending={pending}",
                    max + 1
                ),
            ),
            RecoveryEvent::Stopped { pass } => crate::server::log::device_log(
                device,
                &format!("PASS {pass} STOPPED: user halt before retry pass"),
            ),
            RecoveryEvent::MapUnreadable { pass, error } => crate::server::log::device_log(
                device,
                &format!("PASS {pass}: could not read the mapfile ({error}); running it"),
            ),
            RecoveryEvent::Converged { pass } => {
                // ISO needs the whole disc clean, MKV/M2TS only the muxed title.
                let scope_label = if self.is_iso {
                    "whole disc"
                } else {
                    "muxed title"
                };
                crate::server::log::device_log(
                    device,
                    &format!(
                        "PASS {pass} SKIPPED: {scope_label} is 100% recovered in mapfile — proceeding to mux"
                    ),
                );
            }
            RecoveryEvent::NoProgress { pass, recovered } => {
                crate::server::log::device_log(
                    device,
                    &format!(
                        "PASS {pass} STOPPED: strategy=patch_recovery exhausted — no progress (recovered={} MB) after all retry attempts",
                        recovered as f64 / BYTES_PER_MIB
                    ),
                );
                crate::server::log::device_log(
                    device,
                    "STRATEGY_FAILURE: patch_recovery exhausted — drive cannot recover more data from bad sectors with current settings",
                );
                crate::server::log::device_log(
                    device,
                    "RECOVERY_GUIDANCE: Consider increasing max_retries or abort_on_lost_secs if tolerating some data loss is acceptable.",
                );
            }
            RecoveryEvent::Promoted { map, intact } => self.promoted(map, intact),
            RecoveryEvent::PatchFailed { pass, error } => {
                log_patch_failure(device, &self.user_halt, pass, error)
            }
            RecoveryEvent::LossUnmeasured { .. } => {
                // The engine's verdict aborts: the loss can't be measured without the mapfile.
                crate::server::log::device_log(
                    device,
                    "Recovery mapfile could not be loaded to verify loss — forcing abort (cannot confirm a clean rip)",
                );
                tracing::error!(
                    device = %device,
                    mapfile = %self.mapfile.display(),
                    "end_of_recovery_promote: mapfile load failed at abort-decision point; forcing abort (loss unquantifiable)"
                );
            }
            _ => {}
        }
    }

    // The promoted mapfile (NonTrimmed → Unreadable after the final retry pass): re-derive the
    // damage fields for the UI before the marker snapshot reads them. The loss verdict is the
    // engine's.
    fn promoted(&self, map: &freemkv_engine::Mapfile, intact: bool) {
        let device = self.device();
        tracing::info!(
            device = %device,
            bytes_unreadable = map.stats().bytes_unreadable,
            "end_of_recovery_promote: NonTrimmed -> Unreadable after final retry pass"
        );
        if !intact {
            tracing::error!(
                device = %device,
                "end_of_recovery_promote: damage record is \
                 incomplete — treating loss as unquantifiable"
            );
        }
        let (
            promoted_bad_ranges,
            promoted_num_bad,
            promoted_truncated,
            promoted_total_lost_ms,
            promoted_largest_gap_ms,
        ) = state::build_bad_ranges(map, self.title, self.bps);
        let promoted_main_title_bad = map.ranges_with(&[freemkv_engine::SectorStatus::Unreadable]);
        let promoted_main_bad_bytes =
            libfreemkv::disc::bytes_bad_in_title(self.title, &promoted_main_title_bad);
        let promoted_main_lost_ms = if self.bps > 0.0 {
            promoted_main_bad_bytes as f64 * MILLIS_PER_SEC / self.bps
        } else {
            0.0
        };
        let promoted_errors = (map.stats().bytes_unreadable / 2048) as u32;
        update_state_with(device, |s| {
            s.errors = promoted_errors;
            s.total_lost_ms = promoted_total_lost_ms;
            s.main_lost_ms = promoted_main_lost_ms;
            s.bad_ranges = promoted_bad_ranges;
            s.num_bad_ranges = promoted_num_bad;
            s.bad_ranges_truncated = promoted_truncated;
            s.largest_gap_ms = promoted_largest_gap_ms;
        });
    }
}

impl freemkv_engine::Sink for ServerPassSink<'_> {
    // The engine's own pass lines go to the trace; the device log is narrated from the
    // milestones in the server's words.
    fn log(&self, _level: freemkv_engine::Level, msg: &str) {
        tracing::debug!(target: "autorip::passes", device = %self.ctx.device, "{msg}");
    }

    fn event(&self, e: &freemkv_engine::Event<'_>) {
        match e {
            freemkv_engine::Event::Pass(p) => self.pass_progress(p),
            freemkv_engine::Event::Recovery(r) => self.milestone(r),
            _ => {}
        }
    }

    fn should_cancel(&self) -> bool {
        self.user_halt.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
#[path = "passes_tests.rs"]
mod tests;
