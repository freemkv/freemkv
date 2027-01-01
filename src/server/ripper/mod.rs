//! Rip orchestrator — drive poll loop + scan/rip/eject entry points.
//!
//! State types, thread/halt bookkeeping, and staging-dir helpers live in
//! sibling sub-modules (`state`, `session`, `staging`). The high-level
//! orchestration — `drive_poll_loop`, `scan_disc`, `rip_disc`,
//! `eject_drive` — stays here. The `mux` sub-module holds the active
//! parallel mux "highway" (consumer/producer split + watchdog); the
//! multipass recovery runs in the engine (`freemkv_engine::run_with`), driven
//! through `passes::ServerPassHost`.

pub(crate) mod card_plan;
mod jobs;
pub(crate) mod mux;
mod passes;
pub mod resume;
mod session;
pub mod staging;
pub mod state;

// Re-export every symbol the crate/tests address as `crate::server::ripper::*`.
// `#[allow(unused_imports)]` stays: the binary build doesn't use every
// re-export, but `lib.rs` and `tests/` do.
#[allow(unused_imports)]
pub(crate) use session::adopt_halt;
#[allow(unused_imports)]
pub use session::{
    RegisterError, device_halt, join_all_rip_threads, join_rip_thread, register_halt,
    register_rip_thread, release_stopped_drive, rollback_failed_spawn, spawn_rip_thread,
    stop_and_drain, swap_halt_carrying_cancel, take_rip_thread, unregister_halt,
};
#[allow(unused_imports)]
pub use state::{
    BadRange, Resumable, RipState, STATE, TitlePlanView, device_known, hold_stopped_disc, is_busy,
    release_stopped_disc, set_stop_cooldown, try_claim_active, try_claim_active_checked,
    update_state, update_state_with,
};

/// Persist an operator title correction onto the current disc's staging entry.
/// Active files never move; naming is resolved when the job is delivered.
pub fn retitle_staging_for_device(
    cfg: &Arc<RwLock<Config>>,
    device: &str,
    expected_job: &str,
    metadata: staging::UserMetadata,
) -> std::io::Result<u64> {
    let c = cfg.read().unwrap_or_else(|e| e.into_inner()).clone();
    let (dir, row) = correction_dir(&c, device, expected_job)?;
    staging::save_user_metadata_for_device(
        &dir,
        metadata,
        &row.disc_identity,
        &row.disc_label,
        device,
    )
}

/// One job's scanned titles, as the Titles dialog lists them.
pub(crate) struct ScannedTitles {
    pub job: String,
    pub titles: Vec<libfreemkv::DiscTitle>,
}

// The last scans by job, so the dialog lists a disc's titles while it rips or holds.
static SCANNED: std::sync::Mutex<Vec<Arc<ScannedTitles>>> = std::sync::Mutex::new(Vec::new());
const SCANNED_KEEP: usize = 8;

fn remember_titles(job: &str, titles: &[libfreemkv::DiscTitle]) {
    remember_in(
        &mut SCANNED.lock().unwrap_or_else(|e| e.into_inner()),
        job,
        titles,
    );
}

fn remember_in(scanned: &mut Vec<Arc<ScannedTitles>>, job: &str, titles: &[libfreemkv::DiscTitle]) {
    scanned.retain(|s| s.job != job);
    scanned.push(Arc::new(ScannedTitles {
        job: job.to_string(),
        titles: titles.to_vec(),
    }));
    let over = scanned.len().saturating_sub(SCANNED_KEEP);
    scanned.drain(..over);
}

/// The titles `job` was last scanned with, if this process scanned it.
pub(crate) fn scanned_titles(job: &str) -> Option<Arc<ScannedTitles>> {
    (SCANNED.lock().unwrap_or_else(|e| e.into_inner()).iter())
        .find(|s| s.job == job)
        .cloned()
}

#[cfg(test)]
pub(crate) fn remember_titles_for_test(job: &str, titles: &[libfreemkv::DiscTitle]) {
    remember_titles(job, titles);
}

// The live row's job dir, for a correction to `expected_job`: refused when the disc changed,
// is not identified yet, or the staging share is not there to take it.
fn correction_dir(
    c: &Config,
    device: &str,
    expected_job: &str,
) -> std::io::Result<(std::path::PathBuf, RipState)> {
    let row = STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(device)
        .cloned()
        .ok_or_else(|| std::io::Error::other("unknown device"))?;
    if row.job_id.is_empty()
        || row.job_id != expected_job
        || !row.disc_present
        || row.status == "scanning"
    {
        return Err(std::io::Error::other(
            "the disc changed or is not identified yet; refresh and try again",
        ));
    }
    let dir = jobs::path(std::path::Path::new(&c.staging_dir), &row.job_id)
        .map_err(std::io::Error::other)?;
    // As rip_disc: under an unmounted share the correction would land on local disk.
    if crate::server::health::share_unmounted(&dir) {
        return Err(std::io::Error::other(
            "the staging network share is not mounted; the correction was not saved",
        ));
    }
    crate::server::config::staging_root_ready(c)
        .map_err(|p| std::io::Error::other(staging_problem_text(&p)))?;
    create_job_dir(&dir)
        .map_err(|e| std::io::Error::new(e.kind(), format!("cannot create staging: {e}")))?;
    Ok((dir, row))
}

/// Persist the operator's titles (`None` = automatic) onto the current disc's staging entry,
/// then show them on the card and replan its episodes. Returns the committed revision.
pub fn pick_titles_for_device(
    cfg: &Arc<RwLock<Config>>,
    device: &str,
    expected_job: &str,
    expected_revision: Option<u64>,
    pick: Option<(Vec<crate::title_identity::TitleIdentity>, Vec<usize>)>,
) -> std::io::Result<u64> {
    let c = cfg.read().unwrap_or_else(|e| e.into_inner()).clone();
    let (dir, row) = correction_dir(&c, device, expected_job)?;
    if expected_revision.is_some_and(|expected| expected != row.metadata_revision) {
        return Err(std::io::Error::other(
            "the disc's title or titles changed meanwhile; refresh and choose again",
        ));
    }
    let (identities, indices) = pick.unzip();
    let revision = staging::save_title_pick(
        &dir,
        identities,
        staging::PickOrigin::Device {
            identity: &row.disc_identity,
            label: &row.disc_label,
            device,
        },
        expected_revision,
        |_| Ok(()),
    )?;
    // The card's plan as the rip will resolve it now: the pick runs as chosen, and clearing
    // it brings back the automatic plan (or its suggestion to confirm).
    let confirm = scanned_titles(expected_job).and_then(|scan| {
        let request = TitleRequest {
            media: card_media(&row),
            pick: indices.clone(),
            pick_mismatch: false,
        };
        (request.run(&c, &scan.titles, ScopeMode::capture(&c)).err())
            .and_then(|error| error.confirm().cloned())
    });
    update_state_with(device, |s| {
        s.publish_title_pick(expected_job, revision, indices.clone(), confirm)
    });
    card_plan::repick(expected_job, revision, indices);
    Ok(revision)
}

// The resolved metadata a live card shows, enough to resolve its titles.
pub(crate) fn card_media(row: &RipState) -> MediaMetadata {
    MediaMetadata {
        title: row.tmdb_title.clone(),
        year: row.tmdb_year,
        kind: row.plan.media_kind,
        season: row.plan.season,
        disc: row.plan.disc,
        episode_start: row.episode_start,
        ..MediaMetadata::default()
    }
}

// Internal-use imports for the orchestrator code that lives in this
// file. Sub-module-private helpers (`pub(super)`) are reachable from
// here because we are the parent of `state` / `session` / `staging`.

use crate::server::util::{BYTES_PER_GIB, MILLIS_PER_SEC};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use crate::server::config::Config;
use crate::server::keysource::KeyReads;
use crate::server::planner::{MediaMetadata, ScopeMode, TitleRequest};

// Live-drive structure scan options: lookup-free, plus the key sources for a host certificate.
// With capture_without_keys an unreadable AACS key file does not stop the scan: the disc is
// captured raw (libfreemkv records E7031 and refuses keys).
pub(crate) fn scan_opts_for(cfg: &Config) -> libfreemkv::ScanOptions {
    libfreemkv::ScanOptions {
        raw_copy: cfg.capture_without_keys,
        ..crate::server::keysource::drive_scan_opts(cfg)
    }
}

// Scan-phase watchdog: emits a WARN every 15s while structure scan / key resolve are in flight,
// so a wedged drive is visible instead of leaving the UI stuck silently.
struct ScanWatchdog {
    active: Arc<AtomicBool>,
    // Coarse phase marker the watcher reports: 0 = scan, 1 = resolve_keys.
    phase: Arc<std::sync::atomic::AtomicU8>,
}

impl ScanWatchdog {
    fn arm(device: &str) -> Self {
        let active = Arc::new(AtomicBool::new(true));
        let phase = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let active_w = active.clone();
        let phase_w = phase.clone();
        let device = device.to_string();
        let owner = device.clone();
        let spawned = std::thread::Builder::new()
            .name("scan-watchdog".into())
            .spawn(move || {
                let start = std::time::Instant::now();
                let mut warned = false;
                // A due deadline, not `elapsed % 15`: sleep overshoot can skip an exact multiple.
                let mut next_warn = 15;
                while active_w.load(Ordering::Relaxed) {
                    // Poll in short slices so the guard drop is observed
                    // promptly, but only WARN on 15s boundaries.
                    std::thread::sleep(Duration::from_secs(1));
                    if !active_w.load(Ordering::Relaxed) {
                        break;
                    }
                    let elapsed = start.elapsed().as_secs();
                    if elapsed >= next_warn {
                        next_warn = (elapsed / 15 + 1) * 15;
                        let last_phase = match phase_w.load(Ordering::Relaxed) {
                            0 => "scan",
                            _ => "resolve_keys",
                        };
                        tracing::warn!(
                            device = %device,
                            elapsed_secs = elapsed,
                            last_phase,
                            "scan still running"
                        );
                        crate::server::log::device_log(
                            &device,
                            &format!(
                                "Still scanning ({}s elapsed, phase={})...",
                                elapsed, last_phase
                            ),
                        );
                        warned = true;
                    }
                }
                if warned {
                    tracing::info!(
                        device = %device,
                        elapsed_secs = start.elapsed().as_secs(),
                        "scan watchdog stood down (scan/resolve returned)"
                    );
                }
            });
        if let Err(e) = spawned {
            tracing::warn!(device = %owner, error = %e, "scan watchdog could not start");
            crate::server::log::device_log(
                &owner,
                &format!(
                    "The scan watchdog could not start ({e}); a stuck scan will not be reported"
                ),
            );
        }
        Self { active, phase }
    }

    /// Mark that the key-resolve phase has begun, so the WARN reports it.
    fn enter_resolve(&self) {
        self.phase.store(1, Ordering::Relaxed);
    }
}

impl Drop for ScanWatchdog {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Relaxed);
    }
}

/// Whether the disc's main feature (first title) carries an MVC dependent
/// (right-eye) view — i.e. a Blu-ray 3D rip. Drives the `.mk3d` output
/// extension so media servers/players recognise the file as stereoscopic 3D.
pub(crate) fn disc_is_3d(disc: &libfreemkv::Disc) -> bool {
    disc.titles.first().is_some_and(|t| {
        t.streams
            .iter()
            .any(|s| matches!(s, libfreemkv::Stream::Video(v) if v.is_mvc_dependent()))
    })
}

// True when a mux-construction `io::Error` is a user Stop (E6010) vs a structural failure.
pub(crate) fn is_halt_error(e: &std::io::Error) -> bool {
    freemkv_engine::error_code(e) == Some(libfreemkv::error::E_HALTED)
}

// A staged image's up-front key refusal (KU §3.2): no key (E7022/E7032), FMTS forensic keys
// (E7026), a key source failed (E7028–30, E7035–41, E8xxx), or only the disc's VID can
// finish (E7034). The image is not at fault in any of them.
pub(crate) fn is_key_refusal(e: &libfreemkv::Error) -> bool {
    is_key_refusal_code(e.code())
}

fn is_key_refusal_code(code: u16) -> bool {
    use libfreemkv::error as c;
    matches!(
        code,
        c::E_NO_DISC_KEY
            | c::E_WHOLE_DISC_KEY_MISSING
            | c::E_FMTS_KEY_MISSING
            | c::E_AACS_VID_NEEDS_DISC
            | c::E_AACS_KEY_FILE_UNREADABLE
    ) || is_key_source_failure_code(code)
}

// A key source failed instead of answering: the key service (E7028–30, E7035–41) or the
// keydb (E8xxx). That says nothing about the disc.
fn is_key_source_failure_code(code: u16) -> bool {
    libfreemkv::error::is_key_service_failure(code) || (8000..=8999).contains(&code)
}

// The code of a key refusal (see `is_key_refusal`) carried through an `io::Error`, e.g. a
// mux's `TitleDone(Err)`; `None` for anything else.
pub(crate) fn io_key_refusal(e: &std::io::Error) -> Option<u16> {
    freemkv_engine::error_code(e).filter(|&code| is_key_refusal_code(code))
}

// True when a mux-construction `io::Error` is a missing-FMTS-forensic-key error (E7026): base
// AACS keys resolved but online forensic keys did not.
pub(crate) fn is_fmts_key_missing_error(e: &std::io::Error) -> bool {
    freemkv_engine::error_code(e) == Some(libfreemkv::error::E_FMTS_KEY_MISSING)
}

// What the rip muxes from: the staged ISO (multipass, opened through the
// engine at mux time) or the live drive (single-pass).
enum MuxSource {
    StagedImage,
    Drive(Box<dyn libfreemkv::SectorSource>),
}

// Rebind the frozen presentation after scanning the staged image.
fn image_title_index(
    image: &libfreemkv::Disc,
    title: &libfreemkv::DiscTitle,
) -> libfreemkv::Result<usize> {
    let expected = crate::title_identity::TitleIdentity::of(title);
    let mut matches =
        image.titles.iter().enumerate().filter(|(_, candidate)| {
            crate::title_identity::TitleIdentity::of(candidate) == expected
        });
    match (matches.next(), matches.next()) {
        (Some((index, _)), None) => Ok(index),
        _ => Err(libfreemkv::Error::IoError {
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "Selected presentation is missing or ambiguous in the staged image",
            ),
        }),
    }
}

// Output file extension for a rip of `disc`: `mk3d` for a 3D main
// feature (RFC 9559 §27.18.3), `m2ts` for TS passthrough, else `mkv`.
// `.mk3d` is byte-identical Matroska; only the extension differs.
pub(crate) fn output_extension_for(output_format: &str, disc: &libfreemkv::Disc) -> &'static str {
    match output_format {
        "m2ts" => "m2ts",
        _ if disc_is_3d(disc) => "mk3d",
        _ => "mkv",
    }
}

// libfreemkv output URL scheme for a rip (`mkv`/`m2ts`); distinct from
// output_extension_for since libfreemkv has no `mk3d://` scheme — using
// the `mk3d` extension as scheme fails the mux with StreamUrlInvalid.
pub(crate) fn output_scheme_for(output_format: &str) -> &'static str {
    match output_format {
        "m2ts" => "m2ts",
        _ => "mkv",
    }
}

// The rip's key set, or why its resolve refused (KU §2.1). Memory only.
type KeyResult = Result<libfreemkv::keys::KeyRing, libfreemkv::Error>;

// Resolve the rip's key set off the live drive, once (see `keysource::resolve_drive_keys`).
// `reads` are the scan's: a retry is served the sectors the scan already read off the disc.
fn resolve_rip_keys(
    device: &str,
    cfg: &Config,
    drive: &mut libfreemkv::Drive,
    disc: &libfreemkv::Disc,
    scope: &libfreemkv::keys::KeyScope,
    seed: Option<&libfreemkv::keys::KeyRing>,
    reads: &mut KeyReads,
) -> KeyResult {
    let halt = device_halt(device);
    crate::server::keysource::resolve_drive_keys(
        cfg,
        disc,
        &mut reads.over(drive),
        scope.clone(),
        seed,
        halt.as_ref(),
    )
}

// What a rip of `disc` decrypts (KU §2.5): the whole disc for an ISO output (delivered
// decrypted, as the CLI and GUI deliver one), else the selected feature and every
// episode a TV plan fans out to. A review hold does not authorize a fallback title.
fn rip_key_scope(
    disc: &libfreemkv::Disc,
    cfg: &Config,
    request: &TitleRequest,
) -> libfreemkv::keys::KeyScope {
    if output_is_iso_image(&cfg.output_format) {
        return libfreemkv::keys::KeyScope::WholeDisc;
    }
    if disc.titles.is_empty() {
        return libfreemkv::keys::KeyScope::None;
    }
    libfreemkv::keys::KeyScope::Titles(request.scope(cfg, &disc.titles, ScopeMode::capture(cfg)))
}

/// The engine plan for a server rip of the drive at `device_path` writing `dest` (an
/// output URL), its keys by the one rule every front end shares. It selects the main
/// feature as the CLI and app do, decrypts (the server has no raw option), and recovers
/// over passes when `max_retries` asks for them.
pub fn server_plan(cfg: &Config, device_path: &str, dest: &str) -> freemkv_engine::Plan {
    freemkv_engine::Plan {
        source: format!("disc://{device_path}"),
        dest: dest.to_string(),
        titles: freemkv_engine::Selection::MainMovie,
        streams: freemkv_engine::StreamChoice::default(),
        raw: false,
        multipass: uses_multipass(cfg.max_retries),
        keys: crate::plan_core::key_params(&crate::server::keysource::key_settings(cfg)),
        force: false,
    }
}

// The plan a single-pass rip runs: the server plan, muxing the title the rip chose.
fn single_pass_plan(
    cfg: &Config,
    device_path: &str,
    dest: &str,
    title: usize,
) -> freemkv_engine::Plan {
    freemkv_engine::Plan {
        titles: freemkv_engine::Selection::Titles(vec![title]),
        ..server_plan(cfg, device_path, dest)
    }
}

/// The server's log line for the plan a rip runs. Exhaustive on purpose (anti-drift §2): a
/// field added to the engine's `Plan` fails to compile here until the server handles it.
pub fn plan_line(p: &freemkv_engine::Plan) -> String {
    let freemkv_engine::Plan {
        source,
        dest,
        titles,
        streams,
        raw,
        multipass,
        keys,
        force,
    } = p;
    let freemkv_engine::KeyParamsData {
        keydb_path,
        key_url,
        key_auth,
        online_only,
        // Not read by the engine: the sources above give the certificates too.
        cert_keydb: _,
    } = keys;
    format!(
        "plan: {source} -> {dest} titles={titles:?} streams_all={} raw={raw} multipass={multipass} \
         force={force} keydb={} online={} auth={} online_only={online_only}",
        streams.is_all(),
        keydb_path.is_some(),
        key_url.is_some(),
        key_auth.is_some(),
    )
}

// Whether the rip can decrypt what it produces: no scope needs no key; otherwise the set's
// status (CSS and clear discs as the library reads them).
fn rip_keyed(
    disc: &libfreemkv::Disc,
    scope: &libfreemkv::keys::KeyScope,
    keys: &KeyResult,
) -> bool {
    use libfreemkv::keys::DecryptStatus as S;
    if *scope == libfreemkv::keys::KeyScope::None || !disc.encrypted {
        return true;
    }
    keys.as_ref().is_ok_and(|set| {
        matches!(
            freemkv_engine::keys::key_status(disc, set),
            S::Ready | S::NotEncrypted | S::ForensicPending
        )
    })
}

// Human-readable key readiness for the dashboard tile: "Ready to rip", "Capture without keys —
// …", or "Missing keys — <reason>". The tile keys its action button off the "Missing keys"
// prefix. `error` is why the rip's resolve refused, if it did.
fn key_readiness(
    disc: &libfreemkv::Disc,
    keyed: bool,
    error: Option<&libfreemkv::Error>,
    capture_without_keys: bool,
    online: Option<crate::server::keysource::ServiceReachability>,
) -> String {
    if keyed {
        return "Ready to rip".to_string();
    }
    if capture_without_keys {
        return "Capture without keys — no decryption".to_string();
    }
    // What the service said outranks everything below: the verdict knows the HTTP status,
    // which the refusal's code does not carry.
    if let Some(reach) = online {
        if let Some(status) = key_service_transient_status(reach) {
            return status;
        }
        if let Some(reason) = key_service_no_key_reason(reach) {
            return format!("Missing keys — {reason}");
        }
    }
    // Prefer the disc's own AACS error (`disc.aacs_error`) over the resolve's refusal: it's
    // the true cause (e.g. E7025 bus key unavailable) and renders via the shared
    // `freemkv_i18n` catalog, matching the CLI.
    use libfreemkv::error as ec;
    let reason = if let Some(err) = disc.aacs_error.as_ref() {
        freemkv_i18n::error_message(u32::from(err.code()))
    } else {
        match error {
            Some(e) if matches!(e.code(), ec::E_NO_DISC_KEY | ec::E_WHOLE_DISC_KEY_MISSING) => {
                "no key source has a key for this disc".to_string()
            }
            Some(e) => strip_error_prefix(&aacs_failure_message(Some(e))).to_string(),
            // No refusal yet keyless (e.g. an encrypted disc with no readable key file).
            None => {
                let msg = keyless_failure_message(disc);
                strip_error_prefix(&msg).to_string()
            }
        }
    };
    format!("Missing keys — {reason}")
}

// What the pre-rip FMTS forensic-key gate should do, given whether the complete map resolved
// and the operator's capture setting.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum FmtsGate {
    /// The forensic keys came with the rip's set — rip normally.
    Proceed,
    /// Map incomplete but the operator opted into capture-without-keys — sweep the
    /// raw ISO now, defer the forensic mux until the keys are available.
    CaptureOnly,
    /// Map incomplete and capture-without-keys is off — do not rip (skip the disc).
    Skip,
}

/// Pure decision for the FMTS pre-rip gate (crypto/drive resolution is done by
/// the rip's up-front key set; this is just the policy).
fn fmts_gate_decision(map_resolved: bool, capture_without_keys: bool) -> FmtsGate {
    if map_resolved {
        FmtsGate::Proceed
    } else if capture_without_keys {
        FmtsGate::CaptureOnly
    } else {
        FmtsGate::Skip
    }
}

// Side-effect routing for each FMTS gate outcome, split out as a pure, unit-testable function.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
struct FmtsGatePlan {
    defer_forensic_mux: bool,
    quarantine: bool,
}

// An image captured before (`has_image`) waits for its keys and stays resumable.
fn fmts_gate_plan(gate: FmtsGate, has_image: bool) -> FmtsGatePlan {
    match gate {
        FmtsGate::Proceed => FmtsGatePlan {
            defer_forensic_mux: false,
            quarantine: false,
        },
        FmtsGate::CaptureOnly => FmtsGatePlan {
            defer_forensic_mux: true,
            quarantine: false,
        },
        FmtsGate::Skip => FmtsGatePlan {
            defer_forensic_mux: false,
            quarantine: !has_image,
        },
    }
}

// ─── Online key service: DOWN vs genuine no-key ─────────────────────────────
// A failed key service refuses the resolve with its own error code; these helpers word it
// from the HTTP status, when there was one, and bounded-retry a transient outage.
const KEY_SERVICE_RETRY_ATTEMPTS: u32 = 3;

/// `key_status` / `last_error` text for a key service we never reached at all
/// (connection refused, DNS failure, timeout, TLS error). The ONLY outcome for
/// which "temporary, we'll retry" is an honest thing to say.
const KEY_SERVICE_UNREACHABLE_STATUS: &str = "Key service unreachable — autorip could not \
    connect to the online key service, so it never said anything about this disc. \
    Nothing is known yet about whether this disc has a key. This is usually temporary; \
    press Rip to try again. (no reply received)";

/// `key_status` / `last_error` text for a rate-limited (quota) key service.
const KEY_SERVICE_QUOTA_STATUS: &str = "Key service busy — the online key service is \
    refusing requests for now because too many have been sent. It has not looked at this \
    disc yet. Waiting and trying again should work. (service replied HTTP 429)";

/// `key_status` / `last_error` text for HTTP 422: the service WAS reached, is
/// licensed, and definitively resolved no key for this disc after exhausting
/// every candidate source. Retrying cannot change the answer — saying "the
/// service was down, wait a few minutes" here sends the operator into an
/// endless retry on a disc that will never resolve.
const KEY_SERVICE_NO_KEY_REASON: &str = "the online key service answered and has no key \
    for this disc. It searched every source it has before answering, so trying again \
    will not change the result. To keep a copy anyway, turn on \"capture without keys\" \
    to save the disc as an encrypted image; otherwise try a different key source. \
    (service replied HTTP 422)";

/// Resume-path text for HTTP 422: the ISO is already captured, so no capture advice.
const KEY_SERVICE_NO_KEY_DEFERRED: &str = "The online key service answered and has no key \
    for this disc yet; the ISO is kept for when one becomes available, e.g. through a key \
    database update. (service replied HTTP 422)";

/// `key_status` / `last_error` text for HTTP 404: the service's contract gives a disc it has
/// no key for and an access token it does not accept the same reply, so name both.
const KEY_SERVICE_UNLICENSED_REASON: &str = "the online key service has no key for this disc, \
    or did not accept the access token configured for it: it sends the same reply for both. \
    Check the Keyserver URL and Keyserver API Secret in Settings; if they are right, try a \
    different key source. (service replied HTTP 404)";

/// `key_status` / `last_error` text for a key service we never asked, because
/// the configured URL is unusable (empty, wrong scheme, SSRF-blocked).
const KEY_SERVICE_NOT_ASKED_REASON: &str = "the online key service was never contacted \
    because the address configured for it cannot be used. Fix the key-service address in \
    Settings. (no request was sent)";

/// Reason text for HTTP 401 / 403: the service rejected the configured credentials.
fn key_service_unauthorized_reason(code: u16) -> String {
    format!(
        "the online key service rejected the credentials configured for it, so it never \
         looked for a key for this disc. Fix the Keyserver API Secret in Settings — \
         trying again without changing it will not help. (service replied HTTP {code})"
    )
}

/// Reason text for an unexpected non-2xx status: say plainly that we do not
/// know, and quote the status, rather than guessing at a cause.
fn key_service_unexpected_reason(code: u16) -> String {
    format!(
        "the online key service replied with something autorip does not recognise, so \
         nothing is known about this disc's key. Check the key-service address in Settings, \
         and report this if it keeps happening. (service replied HTTP {code})"
    )
}

/// Status text for a key service that failed on its own side (HTTP 5xx) — it
/// was reached, but never got as far as an answer about this disc.
fn key_service_server_error_status(code: u16) -> String {
    format!(
        "Key service error — the online key service is reachable but is failing on its own \
         side, so it never said anything about this disc. This is usually temporary; press \
         Rip to try again. (service replied HTTP {code})"
    )
}

// Should the rip re-attempt online key resolution before proceeding? Fires only for an
// ENCRYPTED disc the online key service left with NO keys, with capture-without-keys off.
fn should_retry_online_keys(
    uses_online: bool,
    capture_without_keys: bool,
    encrypted: bool,
    keys_missing: bool,
) -> bool {
    uses_online && !capture_without_keys && encrypted && keys_missing
}

/// Backoff before the Nth (1-based) online-key retry: 8s, 16s, 32s (capped).
fn key_service_backoff(attempt: u32) -> std::time::Duration {
    let shift = attempt.saturating_sub(1).min(3);
    std::time::Duration::from_secs(8u64.saturating_mul(1u64 << shift))
}

/// Map a TRANSIENT reachability verdict — one where the service never gave a
/// verdict about this disc — to its own standalone operator-facing status line.
/// `None` for every verdict that IS an answer about this disc (including the
/// definitive 422 no-key): those are not outages and must not borrow outage
/// wording. See [`key_service_no_key_reason`] for their text.
fn key_service_transient_status(
    reach: crate::server::keysource::ServiceReachability,
) -> Option<String> {
    use crate::server::keysource::ServiceReachability;
    match reach {
        ServiceReachability::Unreachable => Some(KEY_SERVICE_UNREACHABLE_STATUS.to_string()),
        ServiceReachability::ServerError(code) => Some(key_service_server_error_status(code)),
        ServiceReachability::RateLimited => Some(KEY_SERVICE_QUOTA_STATUS.to_string()),
        ServiceReachability::Answered
        | ServiceReachability::NoKeyForDisc
        | ServiceReachability::NotLicensed
        | ServiceReachability::Unauthorized(_)
        | ServiceReachability::Unexpected(_)
        | ServiceReachability::NotAsked => None,
    }
}

/// Map a TERMINAL verdict — the service delivered an answer (or was never askable) — to the
/// reason clause shown after the "Missing keys — " prefix. `None` for an ordinary 2xx no-key
/// (keep the generic text) and for the transient verdicts, which get
/// [`key_service_transient_status`] instead.
fn key_service_no_key_reason(
    reach: crate::server::keysource::ServiceReachability,
) -> Option<String> {
    use crate::server::keysource::ServiceReachability;
    match reach {
        ServiceReachability::NoKeyForDisc => Some(KEY_SERVICE_NO_KEY_REASON.to_string()),
        ServiceReachability::NotLicensed => Some(KEY_SERVICE_UNLICENSED_REASON.to_string()),
        ServiceReachability::Unauthorized(code) => Some(key_service_unauthorized_reason(code)),
        ServiceReachability::Unexpected(code) => Some(key_service_unexpected_reason(code)),
        ServiceReachability::NotAsked => Some(KEY_SERVICE_NOT_ASKED_REASON.to_string()),
        ServiceReachability::Answered
        | ServiceReachability::Unreachable
        | ServiceReachability::ServerError(_)
        | ServiceReachability::RateLimited => None,
    }
}

// Record a TERMINAL key-service verdict structurally, status code and all —
// the machine-greppable copy of what the user-facing string carries in its
// trailing parenthetical.
fn log_terminal_key_verdict(reach: crate::server::keysource::ServiceReachability) {
    tracing::info!(
        phase = "key_resolve",
        verdict = ?reach,
        http_status = reach.http_status(),
        retryable = false,
        "online key service delivered a definitive verdict for this disc — not retrying"
    );
}

// What a refused key resolution was, before anything is asked of the key service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyRefusal {
    /// A Stop landed (E6010): no verdict, no probe, no retry.
    Stopped,
    /// The disc, drive, transport or filesystem failed (E1xxx–E6xxx, E9xxx), e.g. an E6000
    /// read failure: the key service was never the question, so its reachability says
    /// nothing about this disc.
    NotKeyService,
    /// A key-source outcome (the AACS and keydb classes, E7xxx–E8xxx): what the service said.
    KeyService,
}

// Classify a refused key resolution by the error itself.
fn key_refusal(e: &libfreemkv::Error) -> KeyRefusal {
    let halted = match e {
        libfreemkv::Error::Halted => true,
        libfreemkv::Error::IoError { source } => libfreemkv::error::is_halt(source),
        _ => false,
    };
    if halted {
        KeyRefusal::Stopped
    } else if (7000..=8999).contains(&e.code()) {
        KeyRefusal::KeyService
    } else {
        KeyRefusal::NotKeyService
    }
}

// The key service's verdict on `refused`, or `None` when the refusal is not one it gave (a
// Stop, or the disc failing): only a key-source outcome is classified by reachability, from
// the real decode's answer, probing only when that decode made no HTTP call.
fn refusal_verdict(
    device: &str,
    refused: &libfreemkv::Error,
    decode_reach: Option<crate::server::keysource::ServiceReachability>,
    probe: &dyn Fn() -> crate::server::keysource::ServiceReachability,
) -> Option<crate::server::keysource::ServiceReachability> {
    match key_refusal(refused) {
        KeyRefusal::Stopped => {
            crate::server::log::device_log(device, "Stopped during key resolution.");
            None
        }
        KeyRefusal::NotKeyService => {
            crate::server::log::device_log(
                device,
                &format!(
                    "Key resolution failed reading the disc, not at the key service — \
                     not retrying the key service: {refused}"
                ),
            );
            tracing::info!(
                phase = "key_resolve",
                error = %refused,
                retryable = false,
                "key resolution failed on the disc, not the key service — no service verdict"
            );
            None
        }
        KeyRefusal::KeyService => Some(decode_reach.unwrap_or_else(probe)),
    }
}

// Classify the key service after a refused online resolution and bounded-retry a transient
// outage. The verdict is `Some` whenever the key service answered (or never could) and the
// rip is still keyless; `None` for a Stop or a refusal that was not the service's.
fn retry_online_keys_on_outage(
    device: &str,
    cfg: &Config,
    drive: &mut libfreemkv::Drive,
    (disc, scope): (&libfreemkv::Disc, &libfreemkv::keys::KeyScope),
    refused: libfreemkv::Error,
    decode_reach: Option<crate::server::keysource::ServiceReachability>,
    reads: &mut KeyReads,
) -> (
    KeyResult,
    Option<crate::server::keysource::ServiceReachability>,
) {
    // Each retry re-asks the sources over the scan's reads: no second read of the disc.
    let attempt = || {
        let result = resolve_rip_keys(device, cfg, drive, disc, scope, None, reads);
        // Consume THIS retry's decode outcome immediately (before the next loop
        // overwrites it), so the re-classify reads the real POST.
        (
            result,
            crate::server::keysource::take_online_decode_reachability(),
        )
    };
    retry_keys_with(
        device,
        refused,
        decode_reach,
        attempt,
        &|| crate::server::keysource::probe_online_reachability(cfg),
        |backoff| wait_unless_stopped(device, backoff),
    )
}

// `retry_online_keys_on_outage` over its effects: `attempt` re-runs the acquisition and
// returns its decode verdict, `probe` asks the service's reachability, `wait` sleeps a
// backoff and is `false` once a Stop lands (the tests inject all three).
fn retry_keys_with(
    device: &str,
    refused: libfreemkv::Error,
    decode_reach: Option<crate::server::keysource::ServiceReachability>,
    mut attempt: impl FnMut() -> (
        KeyResult,
        Option<crate::server::keysource::ServiceReachability>,
    ),
    probe: &dyn Fn() -> crate::server::keysource::ServiceReachability,
    mut wait: impl FnMut(Duration) -> bool,
) -> (
    KeyResult,
    Option<crate::server::keysource::ServiceReachability>,
) {
    // Classify from the REAL decode's HTTP outcome — no second empty probe (its
    // 0-byte POST to the POST-only `/decode` logged a spurious `404` after every
    // real no-key). Probe only when the decode made no HTTP answer (`None`).
    let Some(reach) = refusal_verdict(device, &refused, decode_reach, probe) else {
        return (Err(refused), None);
    };
    if !reach.is_transient() {
        // The service ANSWERED about this disc (or could never be asked). No
        // retry — a 422 "no key for this disc" took the server ~30s of
        // exhausting every candidate source; repeating it changes nothing.
        log_terminal_key_verdict(reach);
        return (Err(refused), Some(reach));
    }
    crate::server::log::device_log(
        device,
        "Online key service appears DOWN (not a missing key) — retrying key resolution.",
    );
    let mut last = refused;
    let mut last_reach = reach;
    for n in 1..=KEY_SERVICE_RETRY_ATTEMPTS {
        if crate::server::SHUTDOWN.load(Ordering::Relaxed) {
            break;
        }
        let backoff = key_service_backoff(n);
        crate::server::log::device_log(
            device,
            &format!(
                "Key-service retry {n}/{KEY_SERVICE_RETRY_ATTEMPTS} in {}s...",
                backoff.as_secs()
            ),
        );
        if !wait(backoff) {
            crate::server::log::device_log(device, "Stopped during the key-service retry wait.");
            return (Err(last), Some(last_reach));
        }
        // Re-attempt the acquisition — the real retry against the service.
        let (result, retry_reach) = attempt();
        match result {
            Ok(set) => {
                crate::server::log::device_log(
                    device,
                    "Key service recovered — keys resolved on retry.",
                );
                return (Ok(set), None);
            }
            Err(e) => last = e,
        }
        // Still no key — is the service back (genuine no-key now) or still down? A Stop
        // keeps the outage verdict (as during the wait); a disc failure has none.
        last_reach = match key_refusal(&last) {
            KeyRefusal::Stopped => {
                crate::server::log::device_log(device, "Stopped during the key-service retry.");
                return (Err(last), Some(last_reach));
            }
            _ => match refusal_verdict(device, &last, retry_reach, probe) {
                Some(r) => r,
                None => return (Err(last), None),
            },
        };
        if !last_reach.is_transient() {
            let line = match last_reach {
                crate::server::keysource::ServiceReachability::NoKeyForDisc => {
                    "Key service answered but has no key — genuine missing key for this disc."
                }
                _ => "Key service is reachable again but gave no key — not retrying.",
            };
            crate::server::log::device_log(device, line);
            log_terminal_key_verdict(last_reach);
            return (Err(last), Some(last_reach));
        }
    }
    crate::server::log::device_log(
        device,
        "Key service still unavailable after retries — leaving disc in a retryable state \
         (a later insert / rescan will pick it up). Not ejecting.",
    );
    (Err(last), Some(last_reach))
}

// Sleep `backoff` on the device's Halt; `false` once its Stop lands (plain sleep with none).
fn wait_unless_stopped(device: &str, backoff: Duration) -> bool {
    match device_halt(device) {
        Some(halt) => session::sleep_unless_halted(&halt, backoff),
        None => {
            std::thread::sleep(backoff);
            true
        }
    }
}

// Verdict rip_disc seeds the outage classifier with: this rip's fresh decode verdict, else
// the one scan_disc banked on the reused session. `None` makes the classifier probe.
fn rip_seed_verdict(
    fresh_decode: Option<crate::server::keysource::ServiceReachability>,
    scanned: Option<crate::server::keysource::ServiceReachability>,
) -> Option<crate::server::keysource::ServiceReachability> {
    fresh_decode.or(scanned)
}

// Does the rip need one fresh resolve before classifying? Only for a config-class verdict
// BANKED by the scan (Settings may have changed since); never after rip_disc's own resolve.
fn seed_needs_reresolve(
    fresh_decode: Option<crate::server::keysource::ServiceReachability>,
    banked: Option<crate::server::keysource::ServiceReachability>,
) -> bool {
    use crate::server::keysource::ServiceReachability as R;
    fresh_decode.is_none()
        && matches!(
            banked,
            Some(R::Unauthorized(_) | R::NotAsked | R::NotLicensed | R::Unexpected(_))
        )
}

// Whether a disc without keys is still copied, to be muxed once it has them. An ISO output is
// decrypted as it is copied, so it cannot be.
fn captures_without_keys(cfg: &Config) -> bool {
    cfg.capture_without_keys && !output_is_iso_image(&cfg.output_format)
}

const ISO_NEEDS_KEYS: &str = "An ISO output cannot be captured without keys: it is decrypted as \
    it is copied. Choose MKV or M2TS output to save the disc for later.";

// `last_error` for a keyless disc not ripped with capture-without-keys off.
// `msg` may already carry the "No keys — " lead; drop it rather than print it twice.
fn keyless_not_ripping_error(msg: &str) -> String {
    match msg.strip_prefix("No keys — ") {
        Some(reason) => format!("No keys — not ripping: {reason}"),
        None => format!("No keys — not ripping. {msg}"),
    }
}

// The verdict on a rip that found no key and asked no key service, because online mode has no
// usable address. Nothing is sent to learn it. `None` for any other refusal.
fn unasked_service_verdict(
    cfg: &Config,
    refused: Option<&libfreemkv::Error>,
) -> Option<crate::server::keysource::ServiceReachability> {
    use libfreemkv::error as c;
    let no_key =
        refused.is_some_and(|e| matches!(e.code(), c::E_NO_DISC_KEY | c::E_WHOLE_DISC_KEY_MISSING));
    (no_key && crate::server::keysource::online_url_unusable(cfg))
        .then_some(crate::server::keysource::ServiceReachability::NotAsked)
}

// Why a rip has no keys: what the key service said, else the disc's own key failure, else
// why the key sources refused, with its code.
fn keyless_rip_message(
    disc: &libfreemkv::Disc,
    refused: Option<&libfreemkv::Error>,
    verdict: Option<crate::server::keysource::ServiceReachability>,
) -> String {
    match verdict.and_then(key_service_no_key_reason) {
        Some(reason) => format!("No keys — {reason}"),
        None if disc.aacs_error.is_none() && refused.is_some() => aacs_failure_message(refused),
        None => keyless_failure_message(disc),
    }
}

use session::{
    BankedRefusal, DriveSession, drive_in_use, drop_session, rip_thread_running,
    session_is_scanned, store_session, take_session,
};
use staging::staging_free_bytes;
use state::{PassContext, PassProgressState, is_in_cooldown, push_pass_state};

// ─── Poll loop ─────────────────────────────────────────────────────────────

const POLL_INTERVAL_SECS: u64 = 5;

// Extract the trailing path component (`sg4` from `/dev/sg4`, `disk2`
// from `/dev/disk2`, `CdRom0` from `\\.\CdRom0`) for use as a device
// key: autorip's state map keys by this short name, not the full path.
fn device_key(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_string()
}

// Tear down per-device state for a drive that vanished from the enumeration (hot-unplug);
// deferred while its worker is still live.
fn forget_removed_device(device: &str) -> bool {
    // TOCTOU fix: re-check liveness and drop the STATE row in ONE critical
    // section (the old split check→remove let a rip dispatched in the gap lose its
    // live row). `rip_thread_running` locks RIP_THREADS not STATE, so this is safe.
    {
        let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if s.get(device).is_some_and(state::row_is_busy) || rip_thread_running(device) {
            tracing::warn!(
                device = %device,
                "drive vanished from enumeration while a worker still holds it — \
                 deferring teardown to preserve the double-rip guard"
            );
            return false;
        }
        s.remove(device);
    }
    drop_session(device);
    // No eject/scan boundary fires here, so the device's in-memory log
    // ring would otherwise linger for the container's lifetime. Evict it
    // like archive_device_log does on the planned-eject path.
    crate::server::log::forget_device(device);
    // Evict the remaining per-device maps so nothing accumulates as device
    // paths churn; `forget_device_state`'s doc has the authoritative inventory.
    state::forget_device_state(device);
    true
}

/// How the poll loop reacts to a failed disc probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProbeFailure {
    Pending,
    /// Absent from the enumeration: unplugged, left for the next rescan.
    HotUnplug,
    /// Newly found enumerated but not answering: warn and surface the wedge in the UI.
    NewWedge,
    /// Already reported wedged: stay quiet until it answers or is removed.
    KnownWedge,
}

// Probe-failure bookkeeping for the poll loop. A wedge is remembered until the drive answers or
// is removed, an unplug suspect until the next rescan; neither is re-enumerated meanwhile, so a
// failing drive can't force `list_drives` (INQUIRY to every drive, busy ones too) every tick.
#[derive(Default)]
struct ProbeFailTracker {
    failures: std::collections::HashMap<String, u8>,
    wedged: std::collections::HashSet<String>,
    unplug_suspect: std::collections::HashSet<String>,
    /// This tick's latest enumeration, always taken before the probe being classified.
    tick_enum: Option<Vec<String>>,
}

impl ProbeFailTracker {
    fn begin_tick(&mut self) {
        self.tick_enum = None;
    }

    fn on_rescan(&mut self, fresh: Vec<String>) {
        self.unplug_suspect.clear();
        self.tick_enum = Some(fresh);
    }

    /// The drive answered, or it was torn down: forget any failure recorded for it.
    fn clear(&mut self, device: &str) {
        self.failures.remove(device);
        self.wedged.remove(device);
        self.unplug_suspect.remove(device);
    }

    fn on_probe_err(
        &mut self,
        device: &str,
        path: &str,
        enumerate: impl FnOnce() -> Vec<String>,
    ) -> ProbeFailure {
        // Three consecutive failures span at least two poll intervals (10 seconds).
        let failures = self.failures.entry(device.to_string()).or_default();
        *failures = failures.saturating_add(1);
        if *failures < 3 {
            return ProbeFailure::Pending;
        }
        self.classify_probe_err(device, path, enumerate)
    }

    fn classify_probe_err(
        &mut self,
        device: &str,
        path: &str,
        enumerate: impl FnOnce() -> Vec<String>,
    ) -> ProbeFailure {
        if self.wedged.contains(device) {
            return ProbeFailure::KnownWedge;
        }
        if self.unplug_suspect.contains(device) {
            return ProbeFailure::HotUnplug;
        }
        // An older snapshot proves absence, but only one taken after this failed probe may
        // declare a wedge: the drive could have been unplugged in between.
        let listed = |snap: &Vec<String>| snap.iter().any(|p| p == path);
        let present = match self.tick_enum.as_ref().map(listed) {
            Some(false) => false,
            _ => listed(self.tick_enum.insert(enumerate())),
        };
        if present {
            self.wedged.insert(device.to_string());
            ProbeFailure::NewWedge
        } else {
            self.unplug_suspect.insert(device.to_string());
            ProbeFailure::HotUnplug
        }
    }
}

/// What one poll tick does about a disc it can see in a drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InsertTick {
    /// Run the auto-scan / auto-rip trigger for this disc now.
    dispatch: bool,
    /// Carry this device into the next tick's "already seen" set.
    latch: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AutoResumeAction {
    Fresh,
    Sweep,
    Remux,
}

fn auto_resume_action(resumable: Option<Resumable>) -> AutoResumeAction {
    match resumable {
        Some(Resumable::Sweep) => AutoResumeAction::Sweep,
        Some(Resumable::Remux) => AutoResumeAction::Remux,
        None => AutoResumeAction::Fresh,
    }
}

// Whether `mode` is a disc insertion's (the on-insert setting), not the operator's.
fn insert_mode(mode: crate::server::web::ResumeMode) -> bool {
    matches!(
        mode,
        crate::server::web::ResumeMode::Fresh | crate::server::web::ResumeMode::Prefer
    )
}

fn auto_insert_rip_mode(on_insert: &str) -> Option<crate::server::web::ResumeMode> {
    match on_insert {
        "rip" => Some(crate::server::web::ResumeMode::Fresh),
        "resume" => Some(crate::server::web::ResumeMode::Prefer),
        _ => None,
    }
}

// Fresh unattended rip (1.7.7): reset this disc's capture (identity and corrections kept)
// and sweep. Staging the mux worker owns, another drive leases, or that can't be read, or
// a held delivery, stands down; an empty dir is removed only under the job lease.
fn auto_rip_fresh(cfg: &Arc<RwLock<Config>>, device: &str, device_path: &str) {
    if staging_hold_stands_down(cfg, device, GuardFor::Insert) {
        return;
    }
    rip_disc_inner(cfg, device, device_path, false, true, false);
}

// Decide both halves of a tick's response to an observed disc; the two answers must agree.
// `dispatch` is suppressed during the post-Stop cooldown.
fn insert_tick(is_new_insert: bool, in_cooldown: bool) -> InsertTick {
    let dispatch = is_new_insert && !in_cooldown;
    InsertTick {
        dispatch,
        // Latch what this tick dispatched, plus anything already latched (a
        // resident disc, which must keep NOT re-triggering). The only case
        // left unlatched is the one the cooldown deferred.
        latch: dispatch || !is_new_insert,
    }
}

/// A poll tick's reaction to one drive's presence answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PollAction {
    /// No disc: drop a known session (`removed`) and show the drive idle.
    Absent { removed: bool },
    /// Presence not settled: neither an insert nor a removal.
    Hold { latch: bool },
    /// A disc is loaded.
    Present(InsertTick),
}

impl PollAction {
    /// Carry this device into the next tick's "already seen" set.
    fn latch(self) -> bool {
        match self {
            PollAction::Absent { .. } => false,
            PollAction::Hold { latch } => latch,
            PollAction::Present(t) => t.latch,
        }
    }

    /// Show the drive idle this tick, replacing any stale tile (e.g. a cleared wedge).
    fn shows_idle(self) -> bool {
        matches!(
            self,
            PollAction::Absent { .. } | PollAction::Hold { latch: false }
        )
    }
}

// One drive's tick: whether the disc counts as a new insert, and the action. An insert
// held for its staging folder is replayed as an insert once the folder is there.
fn presence_tick(
    device: &str,
    presence: libfreemkv::DiscPresence,
    had_disc: bool,
    cfg: &Arc<RwLock<Config>>,
    now: u64,
    in_cooldown: bool,
) -> (bool, PollAction) {
    let mut latched = had_disc;
    if presence == libfreemkv::DiscPresence::Present && staging_held(device) {
        let c = cfg.read().unwrap_or_else(|e| e.into_inner()).clone();
        if staging_hold_lifted(device, &c, now) {
            latched = false;
        }
    }
    (!latched, poll_action(presence, latched, in_cooldown))
}

/// Whether the disc the poll loop last saw in `device` is still the one in it. As in 1.7.7,
/// a medium change (Eject, or the drive's UNIT ATTENTION 28h) or an unanswered probe ends
/// that insertion, so after a fault an eject and re-insert starts the rip again; a medium
/// change also ends a Stop's hold. A probe failure never ends a finished rip's insertion,
/// so a bus glitch cannot re-rip a delivered disc. A drive a worker holds is never probed
/// and the insert claim refuses a busy drive, so no rip starts twice.
fn same_insertion(
    device: &str,
    probe: &libfreemkv::Result<libfreemkv::DiscPresence>,
    had_disc: bool,
) -> bool {
    let changed = state::take_medium_changed(device)
        || probe.as_ref().is_err_and(|e| {
            e.scsi_sense()
                .is_some_and(|s| s.is_unit_attention() && s.asc == ASC_MEDIUM_CHANGED)
        });
    if changed {
        state::release_stopped_disc(device);
        state::clear_finished_insertion(device);
    }
    let failed = probe.is_err() && !state::rip_finished(device);
    had_disc && !changed && !failed
}

// SPC-4 ASC 28h: NOT READY TO READY CHANGE, MEDIUM MAY HAVE CHANGED.
const ASC_MEDIUM_CHANGED: u8 = 0x28;

/// One probed drive's tick.
#[derive(Debug)]
enum ProbedTick<'a> {
    /// The drive answered: the presence acted on, whether its disc is a new insert, and
    /// what to do about it.
    Answered {
        presence: libfreemkv::DiscPresence,
        is_new_insert: bool,
        action: PollAction,
    },
    /// The probe failed. `keep`: the insertion it was tracking goes on (a finished
    /// disc's glitch, `same_insertion`); otherwise it has ended.
    Failed {
        error: &'a libfreemkv::Error,
        keep: bool,
    },
}

impl ProbedTick<'_> {
    /// Carry this device into the next tick's "already seen" set.
    fn latch(&self) -> bool {
        match self {
            ProbedTick::Answered { action, .. } => action.latch(),
            ProbedTick::Failed { keep, .. } => *keep,
        }
    }
}

fn probed_tick<'a>(
    device: &str,
    probe: &'a libfreemkv::Result<libfreemkv::DiscPresence>,
    had_disc: bool,
    cfg: &Arc<RwLock<Config>>,
    now: u64,
    in_cooldown: bool,
) -> ProbedTick<'a> {
    let had_disc = same_insertion(device, probe, had_disc);
    let presence = match probe {
        Ok(p) => state::stopped_disc_presence(device, *p),
        Err(error) => {
            return ProbedTick::Failed {
                error,
                keep: had_disc,
            };
        }
    };
    let (is_new_insert, action) = presence_tick(device, presence, had_disc, cfg, now, in_cooldown);
    ProbedTick::Answered {
        presence,
        is_new_insert,
        action,
    }
}

fn poll_action(
    presence: libfreemkv::DiscPresence,
    had_disc: bool,
    in_cooldown: bool,
) -> PollAction {
    match presence {
        libfreemkv::DiscPresence::Present => {
            PollAction::Present(insert_tick(!had_disc, in_cooldown))
        }
        libfreemkv::DiscPresence::Absent => PollAction::Absent { removed: had_disc },
        // Settling (a disc re-spinning, or a tray closing empty): keep whatever we had.
        _ => PollAction::Hold { latch: had_disc },
    }
}

// Replace a device's row with the poll loop's view unless a worker has claimed it, checked
// and written under one STATE lock (a claim landing in between must not be clobbered).
fn publish_poll_row(device: &str, row: RipState) -> bool {
    let mut published = false;
    update_state_with(device, |cur| {
        if state::row_is_busy(cur) {
            return;
        }
        let claim_gen = cur.claim_gen;
        *cur = RipState { claim_gen, ..row };
        published = true;
    });
    published
}

// Clear only the poller's warning, leaving worker errors and active jobs intact.
fn clear_probe_error(row: &mut RipState, presence: libfreemkv::DiscPresence) {
    if row.status == "error"
        && row
            .last_error
            .starts_with("Drive communication failed repeatedly (")
    {
        row.last_error.clear();
        row.status = "idle".to_string();
        match presence {
            libfreemkv::DiscPresence::Present => row.disc_present = true,
            libfreemkv::DiscPresence::Absent => row.disc_present = false,
            _ => {}
        }
    }
}

// The drives the poll loop watches; a test may stand in its own.
fn poll_list_drives() -> Vec<libfreemkv::DriveInfo> {
    #[cfg(test)]
    if let Some(fake) = FAKE_POLL.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        return fake.drives.clone();
    }
    libfreemkv::list_drives()
}

// One presence probe of the drive at `path`, and whether it reported a medium change.
fn poll_presence(path: &str) -> libfreemkv::Result<(libfreemkv::DiscPresence, bool)> {
    #[cfg(test)]
    if let Some(fake) = FAKE_POLL.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        return (fake.presence)(path);
    }
    libfreemkv::disc_presence_probe(std::path::Path::new(path))
        .map(|p| (p.presence, p.medium_changed))
}

#[cfg(test)]
struct FakePoll {
    drives: Vec<libfreemkv::DriveInfo>,
    presence: fn(&str) -> libfreemkv::Result<(libfreemkv::DiscPresence, bool)>,
}

#[cfg(test)]
static FAKE_POLL: std::sync::Mutex<Option<FakePoll>> = std::sync::Mutex::new(None);

/// Poll drives for disc insertion. Only triggers on state change
/// (no disc → disc present), not on disc already being there.
///
/// autorip never touches hardware paths, sysfs, SCSI, or USB directly; the lib's
/// `list_drives()` / `disc_presence(path)` do the platform enumeration and disc-presence probe
/// (no internal recovery). autorip just iterates the snapshot, tracks logical state
/// (idle/scanning/ripping/cooldown), and spawns rip threads.
pub fn drive_poll_loop(cfg: &Arc<RwLock<Config>>) {
    // Re-enumerate drives every RESCAN_INTERVAL_SECS so a USB unplug+replug
    // (which may rename the device node) is detected without a container restart.
    const RESCAN_INTERVAL_SECS: u64 = 30;
    // Startup staging scan: quarantine terminally-failed dirs, preserve
    // resumable ones. Resume is recomputed on demand via find_resumable_for_disc.
    {
        let c = cfg.read().unwrap_or_else(|e| e.into_inner());
        let hints = staging::resume_or_quarantine_staging(&c.staging_dir);
        tracing::info!(
            staging_dir = %c.staging_dir,
            entries = hints.len(),
            "staging resume scan complete"
        );
        for hint in &hints {
            // Classify for the log only (resume itself is recomputed on
            // demand via find_resumable_for_disc); no map is retained.
            let class = resume::classify_resume(
                hint,
                effective_abort_secs(&c.output_format, c.abort_on_lost_secs),
            );
            tracing::info!(
                dir = %hint.dir.display(),
                action = ?hint.action,
                classification = ?class,
                "staging resume hint"
            );
        }
    }

    let initial_drives = poll_list_drives();
    let mut drive_paths: Vec<String> = initial_drives.iter().map(|d| d.path.clone()).collect();
    for d in &initial_drives {
        tracing::info!(
            device = %device_key(&d.path),
            path = %d.path,
            drive = %crate::strings::drive_list_line(d),
            vendor = %d.vendor,
            model = %d.model,
            firmware = %d.firmware,
            "drive enumerated"
        );
    }
    let mut last_rescan = std::time::Instant::now();

    let mut had_disc: std::collections::HashSet<String> = std::collections::HashSet::new();
    // Drives whose tray has been looked at: a disc found at the first look was there before.
    let mut looked_at: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut probe_fail = ProbeFailTracker::default();
    let mut device_first_seen: std::collections::HashMap<String, std::time::Instant> =
        std::collections::HashMap::new();
    let initial_seen = std::time::Instant::now()
        .checked_sub(std::time::Duration::from_secs(60))
        .unwrap_or_else(std::time::Instant::now);
    for d in &initial_drives {
        let key = device_key(&d.path);
        device_first_seen.insert(key, initial_seen);
    }

    tracing::info!(
        interval_secs = POLL_INTERVAL_SECS,
        drive_count = drive_paths.len(),
        "drive poll loop starting"
    );

    while !crate::server::SHUTDOWN.load(Ordering::Relaxed) {
        probe_fail.begin_tick();
        // Periodic hot-plug reconcile: re-enumerate drives and diff against
        // the cached path list. New devices start being polled; removed devices
        // have their session cleared so the UI doesn't show a phantom drive.
        if last_rescan.elapsed().as_secs() >= RESCAN_INTERVAL_SECS {
            last_rescan = std::time::Instant::now();
            let fresh = poll_list_drives();
            let fresh_paths: Vec<String> = fresh.iter().map(|d| d.path.clone()).collect();
            probe_fail.on_rescan(fresh_paths.clone());
            // Added: in fresh but not in drive_paths.
            for d in &fresh {
                if !drive_paths.contains(&d.path) {
                    let key = device_key(&d.path);
                    device_first_seen
                        .entry(key)
                        .or_insert(std::time::Instant::now());
                    tracing::info!(
                        device = %device_key(&d.path),
                        path = %d.path,
                        drive = %crate::strings::drive_list_line(d),
                        vendor = %d.vendor,
                        model = %d.model,
                        firmware = %d.firmware,
                        "drive enumerated (hot-plug)"
                    );
                }
            }
            // Removed: in drive_paths but not in fresh_paths. A busy drive's
            // teardown is deferred by forget_removed_device, so its path is
            // carried into the new drive_paths for the next rescan to retry.
            let mut deferred_removals: Vec<String> = Vec::new();
            for path in &drive_paths {
                if !fresh_paths.contains(path) {
                    let device = device_key(path);
                    tracing::info!(device = %device, path = %path, "drive removed (hot-unplug)");
                    if !forget_removed_device(&device) {
                        deferred_removals.push(path.clone());
                        continue;
                    }
                    had_disc.remove(&device);
                    looked_at.remove(&device);
                    probe_fail.clear(&device);
                    device_first_seen.remove(&device);
                }
            }
            drive_paths = fresh_paths;
            drive_paths.extend(deferred_removals);
        }

        {
            let mut current_with_disc: std::collections::HashSet<String> =
                std::collections::HashSet::new();

            for path in &drive_paths {
                // A stop is noticed between drives, not after a whole tick of them: the
                // stop deadline is already counting.
                if crate::server::SHUTDOWN.load(Ordering::Relaxed) {
                    break;
                }
                let device = device_key(path);

                // Don't probe drives a worker still holds. `rip_thread_running`
                // covers eject_drive's tail that `is_busy` alone misses, where
                // probing would overwrite a terminal STATE row with a bogus error.
                if drive_in_use(&device) {
                    current_with_disc.insert(device.clone());
                    continue;
                }

                if device_first_seen
                    .get(&device)
                    .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(60))
                {
                    continue;
                }

                // One TUR per drive; `Err` is an unresponsive or unplugged drive,
                // `Settling` (spin-up, tray closing) changes nothing this tick.
                let probe = match session::held_drive_presence(&device) {
                    Some(p) => Ok(p),
                    None => poll_presence(path).map(|(presence, medium_changed)| {
                        // A 28h the probe re-polled away: the disc may have been swapped.
                        if medium_changed {
                            state::note_medium_changed(&device);
                        }
                        presence
                    }),
                };
                // One is_in_cooldown read for both halves: asking twice could
                // straddle the expiry and dispatch without latching.
                let tick = probed_tick(
                    &device,
                    &probe,
                    had_disc.contains(&device),
                    cfg,
                    crate::server::util::epoch_secs(),
                    is_in_cooldown(&device),
                );
                if tick.latch() {
                    current_with_disc.insert(device.clone());
                }
                let (is_new_insert, resident, action) = match tick {
                    ProbedTick::Answered {
                        presence,
                        is_new_insert,
                        action,
                    } => {
                        probe_fail.clear(&device);
                        update_state_with(&device, |row| clear_probe_error(row, presence));
                        let settled = presence != libfreemkv::DiscPresence::Settling;
                        let resident = settled && looked_at.insert(device.clone());
                        (is_new_insert, resident, action)
                    }
                    ProbedTick::Failed { error: e, .. } => {
                        // A drive gone from the enumeration is unplugged, not wedged: skip
                        // the tile and let the next rescan clean up.
                        let enumerate = || poll_list_drives().into_iter().map(|d| d.path).collect();
                        let class = probe_fail.on_probe_err(&device, path, enumerate);
                        if class == ProbeFailure::Pending {
                            continue;
                        }
                        if class == ProbeFailure::HotUnplug {
                            tracing::debug!(
                                device = %device,
                                path = %path,
                                error = %e,
                                "disc_presence failed and drive is absent from enumeration — hot-unplug, not a firmware wedge; deferring to rescan"
                            );
                            continue;
                        }
                        if class == ProbeFailure::NewWedge {
                            tracing::warn!(
                                device = %device,
                                path = %path,
                                error = %e,
                                "disc_presence repeatedly failed — drive communication error"
                            );
                            // Surface the wedge in the UI; the Ok(_) arm clears it once the
                            // drive recovers. A worker that claimed the drive since the busy
                            // check explains the failed probe: no wedge, keep its tile.
                            let shown = publish_poll_row(
                                &device,
                                RipState {
                                    device: device.clone(),
                                    status: "error".to_string(),
                                    disc_present: had_disc.contains(&device),
                                    last_error: format!(
                                        "Drive communication failed repeatedly ({}). Retrying automatically.",
                                        e
                                    ),
                                    ..Default::default()
                                },
                            );
                            if !shown {
                                probe_fail.clear(&device);
                            }
                        } else {
                            tracing::debug!(
                                device = %device,
                                error = %e,
                                "disc_presence still failing"
                            );
                        }
                        continue;
                    }
                };
                if action.shows_idle() {
                    publish_poll_row(
                        &device,
                        RipState {
                            device: device.clone(),
                            status: "idle".to_string(),
                            ..Default::default()
                        },
                    );
                }
                let tick = match action {
                    PollAction::Present(tick) => tick,
                    PollAction::Hold { .. } => {
                        tracing::debug!(device = %device, "disc presence settling; no insert or removal");
                        continue;
                    }
                    PollAction::Absent { removed } => {
                        state::clear_finished_insertion(&device);
                        if removed {
                            tracing::info!(device = %device, "disc removed");
                            drop_session(&device);
                        }
                        forget_staging_hold(&device);
                        continue;
                    }
                };

                if is_new_insert && tick.dispatch {
                    tracing::info!(device = %device, "disc inserted");
                } else if is_new_insert {
                    tracing::debug!(
                        device = %device,
                        "disc present during the post-stop cooldown; \
                         deferring the insert trigger to the next tick"
                    );
                }

                if tick.dispatch {
                    let on_insert = cfg
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .on_insert
                        .clone();

                    if on_insert == "nothing" {
                        let row = RipState {
                            device: device.clone(),
                            status: "idle".to_string(),
                            disc_present: true,
                            ..Default::default()
                        };
                        // The session is the last disc's: a rip would read this one by it.
                        if publish_poll_row(&device, row) {
                            drop_session(&device);
                        }
                        continue;
                    }

                    // Claim like /api/scan and /api/rip do (try_claim_active_checked):
                    // the old separate check+set was a TOCTOU letting two rip
                    // threads claim one drive.
                    let Some(claim_gen) = state::try_claim_insert(&device) else {
                        continue;
                    };

                    tracing::info!(
                        device = %device,
                        on_insert = %on_insert,
                        "spawning scan/rip thread"
                    );

                    // try_claim_active already set status/disc_present under
                    // the STATE lock, so no separate update_state is needed.

                    let cfg = cfg.clone();
                    let dev_path = path.clone();
                    let device_for_thread = device.clone();

                    // Allocate the rip's Halt token at spawn so /api/stop can
                    // find it via device_halt even before rip_disc starts;
                    // rip_disc and the cleanup paths unregister it on exit.
                    register_halt(&device, libfreemkv::Halt::new());

                    // Auto-rip may either force a fresh sweep or prefer
                    // resumable staging state, as selected in settings.
                    let auto_mode = auto_insert_rip_mode(&on_insert);
                    let cfg_for_thread = cfg.clone();
                    let dev_path_for_thread = dev_path.clone();
                    if let Err(e) = spawn_rip_thread(&device, "rip", move || {
                        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            scan_disc_for(&cfg, &device_for_thread, &dev_path, true);
                            if let Some(mode) = auto_mode {
                                let cancelled = device_halt(&device_for_thread)
                                    .map(|h| h.is_cancelled())
                                    .unwrap_or(false);
                                // A failed scan has said why; a second one would only repeat it.
                                if !cancelled
                                    && session_is_scanned(&device_for_thread)
                                    && !(resident
                                        && finished_disc_stands_down(&cfg, &device_for_thread))
                                {
                                    handle_rip_request(
                                        &cfg_for_thread,
                                        &device_for_thread,
                                        &dev_path_for_thread,
                                        mode,
                                    );
                                }
                            }
                            unregister_halt(&device_for_thread);
                        }))
                        .is_err()
                        {
                            tracing::error!(
                                device = %device_for_thread,
                                "scan/rip thread panicked"
                            );
                            crate::server::log::device_log(&device_for_thread, "Thread panicked");
                            drop_session(&device_for_thread);
                            unregister_halt(&device_for_thread);
                            update_state(
                                &device_for_thread,
                                RipState {
                                    device: device_for_thread.clone(),
                                    status: "error".to_string(),
                                    last_error: "Internal error (panic)".to_string(),
                                    ..Default::default()
                                },
                            );
                        }
                    }) {
                        tracing::warn!(
                            device = %device,
                            error = %e,
                            "failed to spawn rip thread"
                        );
                        // A bare warn here would leak the Halt and wedge the
                        // device in "scanning" forever; mirror the web
                        // handlers' rollback instead.
                        rollback_failed_spawn(&device, claim_gen);
                    }
                } else if !is_new_insert && !is_busy(&device) {
                    let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(rs) = s.get_mut(&device) {
                        rs.disc_present = true;
                    }
                }
            }

            had_disc = current_with_disc;
        }

        // SHUTDOWN-responsive sleep — break early on signal so SIGTERM
        // doesn't have to wait the full 5 s tick to take effect.
        for _ in 0..(POLL_INTERVAL_SECS * 10) {
            if crate::server::SHUTDOWN.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    tracing::info!("drive poll loop stopping");
}

// ─── Scan ──────────────────────────────────────────────────────────────
// Push an "error" state after a poisoned config lock forced an early
// return; without this the tile stays wedged in "scanning" forever.
fn mark_config_lock_poisoned(device: &str, op: &str) {
    crate::server::log::device_log(device, &format!("{op} aborted: config lock poisoned"));
    update_state(
        device,
        RipState {
            device: device.to_string(),
            status: "error".to_string(),
            disc_present: true,
            last_error: "Internal error: config lock poisoned".to_string(),
            ..Default::default()
        },
    );
}

/// Scan a disc — open, init, identify, TMDB, full scan. Stores session for rip.
pub fn scan_disc(cfg: &Arc<RwLock<Config>>, device: &str, device_path: &str) {
    scan_disc_for(cfg, device, device_path, false);
}

// The scan's session on the drive at `device_path`; a test may hand it a drive instead. The
// scan's own options (`scan_opts_for`) bring the key sources.
fn open_scan_session(
    device_path: &str,
    halt: &libfreemkv::Halt,
) -> freemkv_engine::Result<libfreemkv::DiscSession> {
    #[cfg(test)]
    if let Some(mut drive) = SCAN_DRIVE.with(|slot| slot.borrow_mut().take()) {
        drive.attach(halt);
        return Ok(libfreemkv::DiscSession::from_drive(drive));
    }
    freemkv_engine::drive::open_session_with(
        libfreemkv::DeviceTarget::Path(std::path::PathBuf::from(device_path)),
        libfreemkv::KeySpec::default(),
        halt,
    )
}

// Whether a Stop landed on `device`'s scan. Its row is then idle, not an error.
fn scan_stopped(device: &str, halt: &libfreemkv::Halt) -> bool {
    if !halt.is_cancelled() {
        return false;
    }
    crate::server::log::device_log(device, "Scan stopped.");
    update_state(
        device,
        RipState {
            device: device.to_string(),
            status: "idle".to_string(),
            disc_present: true,
            ..Default::default()
        },
    );
    true
}

// A rip's own open of the drive at `device_path`.
fn open_rip_drive(
    device_path: &str,
    halt: &libfreemkv::Halt,
) -> freemkv_engine::Result<libfreemkv::Drive> {
    let mut drive = open_drive_at(device_path)?;
    drive.attach(halt);
    Ok(drive)
}

// The drive at `device_path`; a test may hand over one instead.
fn open_drive_at(device_path: &str) -> freemkv_engine::Result<libfreemkv::Drive> {
    #[cfg(test)]
    if let Some(drive) = SCAN_DRIVE.with(|slot| slot.borrow_mut().take()) {
        return Ok(drive);
    }
    freemkv_engine::drive::open(std::path::Path::new(device_path))
}

#[cfg(test)]
thread_local! {
    static SCAN_DRIVE: std::cell::RefCell<Option<libfreemkv::Drive>> =
        const { std::cell::RefCell::new(None) };
}

// `scan_disc`; `insert` when the disc's insertion started it, not the operator.
fn scan_disc_for(cfg: &Arc<RwLock<Config>>, device: &str, device_path: &str, insert: bool) {
    // Snapshot Config and drop the read guard immediately (see rip_disc):
    // scans can take 10-30s on damaged discs, long enough to block a
    // racing settings POST.
    let cfg_read = match cfg.read() {
        Ok(c) => c.clone(),
        Err(_) => {
            mark_config_lock_poisoned(device, "Scan");
            return;
        }
    };

    // The scan names the disc's job afresh. An unverified job it leaves holding nothing goes.
    if let Some(previous) = state::begin_scan(device) {
        drop_empty_unverified_job(std::path::Path::new(&cfg_read.staging_dir), &previous);
    }
    update_state(
        device,
        RipState {
            device: device.to_string(),
            status: "scanning".to_string(),
            disc_present: true,
            ..Default::default()
        },
    );

    crate::server::log::archive_device_log(device);
    crate::server::log::device_log(device, "Opening drive...");

    // A Stop finds the scan through the device's token; every drive command checks it.
    let halt = device_halt(device).unwrap_or_default();

    // Drive open + SCSI bring-up runs inside the engine's session open; the owned
    // drive comes back out after the scan (into_drive), so the rest of
    // scan_disc is untouched.
    crate::server::log::device_log(device, "Initializing...");
    let opened = open_scan_session(device_path, &halt);
    if scan_stopped(device, &halt) {
        return;
    }
    let mut session = match opened {
        Ok(s) => s,
        Err(e) => {
            let msg = format_lib_error("Cannot open drive", &e);
            crate::server::log::device_log(device, &msg);
            update_state(
                device,
                RipState {
                    device: device.to_string(),
                    status: "error".to_string(),
                    last_error: msg,
                    ..Default::default()
                },
            );
            return;
        }
    };

    // Fast identify — disc name only, no playlists
    crate::server::log::device_log(device, "Identifying disc...");
    let identified = session.identify();
    if scan_stopped(device, &halt) {
        return;
    }
    let disc_id = match identified {
        Ok(id) => id,
        Err(e) => {
            let msg = format_lib_error("Could not read the disc", &e);
            crate::server::log::device_log(device, &msg);
            update_state(
                device,
                RipState {
                    device: device.to_string(),
                    status: "error".to_string(),
                    last_error: msg,
                    ..Default::default()
                },
            );
            return;
        }
    };

    let id_name = disc_id.name().to_string();

    crate::server::log::device_log(device, &format!("Disc: {}", id_name));

    // Show identify results immediately — no format badge until full scan confirms UHD vs BD.
    // TMDB is looked up after the staging job resolves, so a saved operator choice wins.
    update_state(
        device,
        RipState {
            device: device.to_string(),
            status: "scanning".to_string(),
            disc_present: true,
            disc_name: id_name.clone(),
            // The raw volume label, carried alongside the TMDB title from the
            // first state push onward: it is the only thing that distinguishes
            // the discs of a boxset, which all resolve to one title.
            disc_label: id_name.clone(),
            ..Default::default()
        },
    );

    // Full scan — titles, streams, AACS keys
    crate::server::log::device_log(device, "Scanning titles...");
    let scan_opts = scan_opts_for(&cfg_read);
    // Arm the scan-phase watchdog: WARNs every 15s while scan/resolve runs,
    // torn down by the drop-guard when this block returns.
    let scan_wd = ScanWatchdog::arm(device);
    let scan_t0 = std::time::Instant::now();
    tracing::info!(device = %device, "scan: begin");
    let scanned = session.scan(scan_opts).map(|_| ());
    if scan_stopped(device, &halt) {
        return;
    }
    if let Err(e) = scanned {
        let msg = format_lib_error("Disc scan", &e);
        crate::server::log::device_log(device, &msg);
        update_state(
            device,
            RipState {
                device: device.to_string(),
                status: "error".to_string(),
                last_error: msg,
                ..Default::default()
            },
        );
        return;
    }
    // Decompose the session into the owned disc + live drive the rest of
    // scan_disc (the key resolve, unlocker matrix, store_session) uses.
    let Some(disc) = session.take_disc() else {
        let msg = "Disc scan failed: the scan produced no disc".to_string();
        crate::server::log::device_log(device, &msg);
        update_state(
            device,
            RipState {
                device: device.to_string(),
                status: "error".to_string(),
                last_error: msg,
                ..Default::default()
            },
        );
        return;
    };
    // into_drive is fallible: stage_drive_as_reader moves the drive out, so an
    // empty slot is reachable through ordinary API use rather than being a
    // caller error. Report it the same way a failed scan is reported.
    let mut drive = match session.into_drive() {
        Ok(d) => d,
        Err(e) => {
            let msg = format_lib_error("Disc scan", &e);
            crate::server::log::device_log(device, &msg);
            update_state(
                device,
                RipState {
                    device: device.to_string(),
                    status: "error".to_string(),
                    last_error: msg,
                    ..Default::default()
                },
            );
            return;
        }
    };
    tracing::info!(device = %device, elapsed_ms = scan_t0.elapsed().as_millis() as u64, "scan: structure done");

    let fingerprinted = jobs::fingerprint(&disc, &mut drive);
    if scan_stopped(device, &halt) {
        return;
    }
    let Some((identity, job_id, identity_warning)) =
        scan_staging_job(device, &cfg_read, fingerprinted, insert)
    else {
        return;
    };
    let saved_state = jobs::path(std::path::Path::new(&cfg_read.staging_dir), &job_id)
        .ok()
        .and_then(|path| staging::read_state(&path));
    let tmdb = saved_state
        .clone()
        .and_then(jobs::metadata_from_state)
        // A TMDB outage must not block a rip: keep the best guess it did give.
        .or_else(|| {
            crate::server::tmdb::best_effort(crate::server::tmdb::lookup(
                &id_name,
                &cfg_read.tmdb_api_key,
            ))
        });
    let display_name = tmdb
        .as_ref()
        .map(|m| m.title.clone())
        .unwrap_or_else(|| id_name.clone());
    let saved_revision = saved_state.as_ref().map_or(0, |s| s.metadata_revision);
    let saved_pick = saved_state.as_ref().and_then(|s| s.title_pick.clone());
    let saved_user_metadata = saved_state.and_then(|s| s.user_metadata);
    let operator_media = (saved_user_metadata.as_ref())
        .map(|m| m.as_media())
        .unwrap_or_default();
    update_state_with(device, |s| {
        s.restore_job_metadata(&job_id, &identity, saved_user_metadata, saved_revision);
    });

    // User-facing unlocker matrix — which unlockers RAN, emitted right after disc-identify and
    // BEFORE the keyserver (depends only on drive-init + scan state, not key resolution).
    {
        let matched =
            crate::unlocker::matched_unlocker(&disc.unlocker_matrix(&drive)).unwrap_or("none");
        crate::server::log::device_log(device, &format!("Unlocker: {matched}"));
    }

    // The rip's key set, resolved ONCE here, right after the scan, for every title the rip
    // produces (KU §2.1); memory only, it keys the whole rip. Online can take a minute or
    // two, so the status says so. A DVD's CSS needs no key source (the resolve is a no-op).
    let scan_name = disc
        .meta_title
        .clone()
        .unwrap_or_else(|| disc.volume_id.clone());
    // The plan as the rip will resolve it, shown on the card (kind, numbers, the pick, and
    // an episode set to confirm before the rip holds for it).
    let request = TitleRequest::new(
        MediaMetadata::resolve(
            &operator_media,
            tmdb.as_ref().map(MediaMetadata::from).as_ref(),
            &[&scan_name],
        ),
        saved_pick.as_deref(),
        &disc.titles,
    );
    let confirm = (request
        .run(&cfg_read, &disc.titles, ScopeMode::capture(&cfg_read))
        .err())
    .and_then(|error| error.confirm().cloned());
    remember_titles(&job_id, &disc.titles);
    update_state_with(device, |s| s.plan = TitlePlanView::of(&request, confirm));
    let key_scope = rip_key_scope(&disc, &cfg_read, &request);
    if announces_online_resolve(&cfg_read, &disc, &key_scope) {
        crate::server::log::device_log(device, "Communicating with online keyserver...");
        update_state_with(device, |s| {
            s.key_status = "Communicating with online keyserver…".to_string();
        });
    }
    scan_wd.enter_resolve();
    let resolve_t0 = std::time::Instant::now();
    tracing::info!(device = %device, "resolve_keys: begin");
    // Taken before the resolve: a change during it makes the rip ask again.
    let asked = crate::server::keysource::key_snapshot_under(&cfg_read, &halt);
    // Filled by this resolve and kept on the session: a retry (here or at the rip) reuses it.
    let mut key_reads = KeyReads::default();
    let keys = resolve_rip_keys(
        device,
        &cfg_read,
        &mut drive,
        &disc,
        &key_scope,
        None,
        &mut key_reads,
    );
    // Capture the real decode's reachability now, before anything else can overwrite the
    // per-thread slot — it classifies a no-key without a second empty probe.
    let decode_reach = crate::server::keysource::take_online_decode_reachability();
    tracing::info!(device = %device, elapsed_ms = resolve_t0.elapsed().as_millis() as u64, "resolve_keys: end");
    // Down-vs-no-key: bounded-retry a transient online outage rather than reporting a
    // permanent "no keys found". `key_reach` is `Some` only when the rip is still keyless.
    let (keys, key_reach) = match keys {
        Err(e) if crate::server::keysource::uses_online(&cfg_read) => {
            let at = (&disc, &key_scope);
            retry_online_keys_on_outage(
                device,
                &cfg_read,
                &mut drive,
                at,
                e,
                decode_reach,
                &mut key_reads,
            )
        }
        keys => (keys, None),
    };
    // Scan + resolve are done; stand the watchdog down explicitly (drop also
    // covers any early return above).
    drop(scan_wd);
    if scan_stopped(device, &halt) {
        drop_empty_unverified_job(std::path::Path::new(&cfg_read.staging_dir), &job_id);
        return;
    }
    // Every key-service outcome gets its OWN tile text — `key_readiness` picks
    // it from the verdict, which knows the HTTP status.
    let keyed = rip_keyed(&disc, &key_scope, &keys);
    let key_status = key_readiness(
        &disc,
        keyed,
        keys.as_ref().err(),
        captures_without_keys(&cfg_read),
        key_reach,
    );
    let (keys, key_error) = match keys {
        Ok(set) => (Some(set), None),
        Err(error) => {
            let scope = key_scope.clone();
            (
                None,
                Some(BankedRefusal {
                    error,
                    asked,
                    scope,
                }),
            )
        }
    };

    // Update format from full scan (UHD vs BD now known)
    let disc_name = disc
        .meta_title
        .as_deref()
        .unwrap_or(&disc.volume_id)
        .to_string();
    let disc_format = disc.format.id().to_string();
    let bus_encryption = disc
        .aacs
        .as_ref()
        .map_or("", crate::engine::bus_encryption_word);

    crate::server::log::device_log(
        device,
        &format!(
            "Scanned: {} ({}, {} titles{}{})",
            disc_name,
            disc_format,
            disc.titles.len(),
            if bus_encryption.is_empty() {
                ""
            } else {
                ", Bus Encryption Required: "
            },
            bus_encryption
        ),
    );

    // Extract title info before storing session
    let duration = disc
        .titles
        .first()
        .map(|t| crate::server::util::format_duration_hm(t.duration_secs))
        .unwrap_or_default();
    let codecs = disc.titles.first().map(format_codecs).unwrap_or_default();

    // Store session — drive stays open for rip
    // The rip Stops it by a token of its own: this one ends with the scan.
    drive.attach(&libfreemkv::Halt::new());
    store_session(
        device,
        DriveSession {
            drive,
            disc: Some(disc),
            scanned: true,
            probed: false,
            tmdb: tmdb.clone(),
            device_path: device_path.to_string(),
            key_verdict: key_reach,
            keys,
            key_error,
            key_reads,
        },
    );

    // 0.20.7: if resume-on-startup flipped this disc's staging dir to
    // `.failed` (restart loop), surface it on the dashboard before a fresh
    // rip; `failure_reason` overrides the normal idle status when present.
    let staging_disc = cfg_read.staging_device_dir(&job_id);
    let failure_reason = staging::read_failed_reason(std::path::Path::new(&staging_disc));
    let (status_str, last_error_str, failure_field) = match failure_reason.as_ref() {
        Some(r) => ("failed".to_string(), r.clone(), Some(r.clone())),
        None => ("idle".to_string(), String::new(), None),
    };

    // Does this disc have resumable partial staging? Drives the dashboard's
    // Resume-vs-Rip choice. Computed before `display_name` moves into the state.
    let resumable = resumable_for_job(&cfg_read, &job_id);

    update_state(
        device,
        RipState {
            device: device.to_string(),
            status: status_str,
            disc_present: true,
            disc_name: display_name,
            disc_label: id_name.clone(),
            job_id,
            disc_identity: identity,
            disc_format,
            bus_encryption: bus_encryption.to_string(),
            tmdb_title: tmdb.as_ref().map(|t| t.title.clone()).unwrap_or_default(),
            tmdb_year: tmdb.as_ref().map(|t| t.year).unwrap_or(0),
            tmdb_media_type: tmdb.as_ref().map(|t| t.media_type),
            tmdb_poster: tmdb
                .as_ref()
                .map(|t| t.poster_url.clone())
                .unwrap_or_default(),
            tmdb_overview: tmdb
                .as_ref()
                .map(|t| t.overview.clone())
                .unwrap_or_default(),
            duration,
            codecs,
            last_error: identity_warning.unwrap_or(last_error_str),
            failure_reason: failure_field,
            key_status,
            resumable,
            ..Default::default()
        },
    );
}

// The scanned disc's (identity, staging job, warning). Verified fingerprints may adopt one
// capture; unreadable samples get an isolated namespace and a warning, never a synthetic
// identity. `None` once the drive shows why not; `insert` as for `hold_for_staging`.
fn scan_staging_job(
    device: &str,
    cfg_read: &Config,
    fingerprinted: Result<String, String>,
    insert: bool,
) -> Option<(String, String, Option<String>)> {
    let staging_problem = || crate::server::config::staging_root_ready(cfg_read).err();
    match fingerprinted {
        Ok(identity) => {
            match jobs::locate(std::path::Path::new(&cfg_read.staging_dir), &identity) {
                Ok(job) => Some((identity, job, None)),
                Err(e) => {
                    // A staging folder that cannot be used is named, not a generic listing error.
                    if let Some(problem) = staging_problem() {
                        hold_for_staging(
                            device,
                            &problem,
                            crate::server::util::epoch_secs(),
                            insert,
                        );
                        return None;
                    }
                    update_state_with(device, |s| {
                        s.status = "error".into();
                        s.last_error = e;
                    });
                    None
                }
            }
        }
        Err(e) => {
            if let Some(problem) = staging_problem() {
                hold_for_staging(device, &problem, crate::server::util::epoch_secs(), insert);
                return None;
            }
            let job = match jobs::fresh_unverified_job(cfg_read) {
                Ok(job) => job,
                Err(alloc) => {
                    update_state_with(device, |s| {
                        s.status = "error".into();
                        s.last_error = alloc;
                    });
                    return None;
                }
            };
            let warning = format!(
                "Disc identity could not be verified ({e}); starting an isolated fresh capture. No existing staging job will be reused."
            );
            Some((String::new(), job, Some(warning)))
        }
    }
}

/// Where a mux writes `output_path`: the network target for a network output, else the
/// container's scheme (mkv/m2ts), NOT the file's extension (a 3D `.mk3d` muxes via `mkv://`).
pub(super) fn destination_url(
    output_format: &str,
    network_target: &str,
    output_path: &str,
) -> String {
    if staging::is_network_output(output_format, network_target) {
        format!("network://{network_target}")
    } else {
        format!("{}://{}", output_scheme_for(output_format), output_path)
    }
}

// An isolated unverified job allocated for an earlier scan: removed if it holds nothing
// (a non-recursive rmdir), so rescans of an unverifiable disc do not pile up empty jobs.
fn drop_empty_unverified_job(staging_root: &std::path::Path, job: &str) {
    if job.starts_with(staging::UNVERIFIED_JOB_PREFIX)
        && let Ok(dir) = jobs::path(staging_root, job)
    {
        let _ = std::fs::remove_dir(dir);
    }
}

// ─── Rip ───────────────────────────────────────────────────────────────────

/// Entry point for `/api/rip[?resume=yes|no]`. Scans the disc to
/// identify it, then dispatches to `resume_remux` or `rip_disc`
/// depending on the resume mode requested by the caller and the
/// presence of resumable staging state.
///
/// This is the *only* path that starts disk-writing work: the HTTP API / UI,
/// and disc insertion when `on_insert` is `rip` (`Fresh`) or `resume` (`Prefer`).
pub fn handle_rip_request(
    cfg: &Arc<RwLock<Config>>,
    device: &str,
    device_path: &str,
    mode: crate::server::web::ResumeMode,
) {
    // Skip the scan if already scanned since insertion — a redundant scan
    // clears the UI poster/title and re-runs TMDB for no benefit. Eject +
    // re-insert calls drop_session, so a stale session can't survive it.
    if !session_is_scanned(device) {
        scan_disc_for(cfg, device, device_path, insert_mode(mode));
    } else {
        crate::server::log::device_log(
            device,
            "Skipping redundant scan — disc already identified since insertion.",
        );
    }
    let cancelled = device_halt(device)
        .map(|h| h.is_cancelled())
        .unwrap_or(false);
    if cancelled {
        return;
    }
    // A failed scan left no identity, so every staging guard would pass blind; its error
    // state stands rather than sweeping into a dir nothing checked.
    if !session_is_scanned(device) {
        crate::server::log::device_log(device, "Not ripping: the disc scan did not complete.");
        return;
    }
    dispatch_rip_request(cfg, device, device_path, mode);
}

// Post-scan half of `handle_rip_request`: route the scanned disc by resume mode.
fn dispatch_rip_request(
    cfg: &Arc<RwLock<Config>>,
    device: &str,
    device_path: &str,
    mode: crate::server::web::ResumeMode,
) {
    let c = cfg.read().unwrap_or_else(|e| e.into_inner()).clone();
    if let Err(problem) = crate::server::config::staging_root_ready(&c) {
        let now = crate::server::util::epoch_secs();
        hold_for_staging(device, &problem, now, insert_mode(mode));
        drop_session(device);
        return;
    }
    let needs_capture = staging_job_for_device(device)
        .and_then(|job| staging::read_state(&std::path::Path::new(&c.staging_dir).join(job)))
        .is_some_and(|s| s.replan_required && s.needs_disc && !s.muxing);
    if mode != crate::server::web::ResumeMode::Wipe && needs_capture {
        // Rip and Resume are the operator's; the on-insert modes are not.
        let operator = matches!(
            mode,
            crate::server::web::ResumeMode::Default | crate::server::web::ResumeMode::Require
        );
        rip_disc_inner(cfg, device, device_path, true, false, operator);
        return;
    }
    // E7034: this disc is what its staged image waits for; finish that mux, never re-rip.
    if mode != crate::server::web::ResumeMode::Wipe
        && disc_staging_hold(cfg, device, false) == Some(StagingHold::NeedsDisc)
        && let Some(class) = find_resumable_for_disc(cfg, device)
    {
        crate::server::log::device_log(
            device,
            "Disc inserted for its staged image (E7034) — finishing the mux from the image",
        );
        resume::resume_remux(cfg, device, class);
        drop_session(device);
        return;
    }
    match mode {
        crate::server::web::ResumeMode::Require => {
            if resume_refused_by_staging(cfg, device) {
                return;
            }
            if resumable_for_device(cfg, device) == Some(Resumable::Sweep) {
                // Continue Pass N from the mapfile, re-reading only not-good
                // ranges instead of the whole disc; `passes = N` is the
                // recovery budget, nothing is ever abandoned as "dead".
                crate::server::log::device_log(
                    device,
                    "Resume requested: continuing partial sweep from mapfile",
                );
                rip_disc_inner(cfg, device, device_path, true, false, true);
            } else if let Some(class) = find_resumable_for_disc(cfg, device) {
                // Mapfile is 100% recovered — just re-mux the staged ISO, no
                // disc reads.
                crate::server::log::device_log(device, "Resume requested: re-muxing existing ISO");
                resume::resume_remux(cfg, device, class);
                drop_session(device);
            } else {
                crate::server::log::device_log(
                    device,
                    "Resume requested but no resumable staging state found for this disc",
                );
                update_state(
                    device,
                    RipState {
                        device: device.to_string(),
                        status: "error".to_string(),
                        last_error:
                            "Resume requested but no resumable staging state found for this disc"
                                .to_string(),
                        ..Default::default()
                    },
                );
                drop_session(device);
            }
        }
        crate::server::web::ResumeMode::Prefer => {
            // 1.7.7: continue a started disc, else rip fresh.
            if staging_hold_stands_down(cfg, device, GuardFor::Insert) {
                return;
            }
            match auto_resume_action(resumable_for_device(cfg, device)) {
                AutoResumeAction::Sweep => {
                    crate::server::log::device_log(
                        device,
                        "Auto-resume: continuing partial sweep from mapfile",
                    );
                    rip_disc(cfg, device, device_path, true);
                }
                AutoResumeAction::Remux => {
                    if let Some(class) = find_resumable_for_disc(cfg, device) {
                        crate::server::log::device_log(
                            device,
                            "Auto-resume: re-muxing existing ISO",
                        );
                        resume::resume_remux(cfg, device, class);
                        drop_session(device);
                    } else {
                        auto_rip_fresh(cfg, device, device_path);
                    }
                }
                AutoResumeAction::Fresh => auto_rip_fresh(cfg, device, device_path),
            }
        }
        crate::server::web::ResumeMode::Wipe => {
            // Never wipe a dir the mux worker is actively reading: an
            // in-flight `remove_dir_all` yanks the ISO out from under it,
            // permanently losing the staging dir with no retry possible.
            if disc_owned_by_worker(cfg, device) {
                crate::server::log::device_log(
                    device,
                    "Refusing to wipe staging: the mux worker is reading this disc's staged ISO (.ripped/.muxing). Wait for the mux to finish, then retry.",
                );
                update_state_with(device, |s| {
                    s.status = "error".to_string();
                    s.last_error =
                        "Cannot wipe: staged ISO is owned by the mux worker. Retry after mux completes."
                            .to_string();
                });
                drop_session(device);
                return;
            }
            rip_disc_inner(cfg, device, device_path, false, true, true);
        }
        crate::server::web::ResumeMode::Fresh => auto_rip_fresh(cfg, device, device_path),
        crate::server::web::ResumeMode::Default => {
            if !staging_hold_stands_down(cfg, device, GuardFor::InPlace) {
                rip_disc_inner(cfg, device, device_path, false, false, true);
            }
        }
    }
}

/// Why a non-destructive rip must leave this disc's existing staging dir alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StagingHold {
    /// The dir exists but could not be read cleanly: its lifecycle is unknown.
    Unreadable,
    /// Listed empty, but a non-recursive rmdir refused: the listing may be hiding files.
    UnconfirmedEmpty,
    /// Finished (`.completed` / `.done`): awaiting or past the mover.
    Completed,
    /// `.ripped` / `.muxing`: the mux worker is reading this ISO.
    OwnedByWorker,
    /// `.review`: finished output held for operator title confirmation.
    HeldForReview,
    /// `.aborted-loss`: swept ISO awaiting the operator's Accept / another pass.
    LossAborted,
    /// Another drive's rip, the mux worker or a delivery holds this job's lease.
    JobBusy,
    /// A staged image held for this disc (E7034): inserting it finishes the mux.
    NeedsDisc,
}

/// What the caller of [`staging_hold_stands_down`] is about to do to the staging dir.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GuardFor {
    /// Sweep in place (Default).
    InPlace,
    /// On-insert Rip / Resume: only staging owned by the mux worker, leased by another
    /// drive, or unreadable holds; an empty-looking listing is not trusted.
    Insert,
}

// Staging guards for Default and the on-insert modes (Fresh, Prefer). Returns true,
// after surfacing why, when this disc's staging must not be re-swept.
fn staging_hold_stands_down(cfg: &Arc<RwLock<Config>>, device: &str, purpose: GuardFor) -> bool {
    let hold = match disc_staging_hold(cfg, device, purpose == GuardFor::Insert) {
        None => return false,
        Some(
            StagingHold::Completed
            | StagingHold::LossAborted
            | StagingHold::HeldForReview
            | StagingHold::NeedsDisc,
        ) if purpose == GuardFor::Insert => return false,
        Some(hold) => hold,
    };
    let why = match hold {
        StagingHold::Completed => {
            crate::server::log::device_log(
                device,
                "Disc already ripped (.completed marker present) — skipping unattended re-rip. Click Rip to force a fresh rip.",
            );
            let prev = STATE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(device)
                .cloned();
            update_state(
                device,
                RipState {
                    device: device.to_string(),
                    status: "idle".to_string(),
                    disc_present: true,
                    disc_name: prev
                        .as_ref()
                        .map(|p| p.disc_name.clone())
                        .unwrap_or_default(),
                    disc_format: prev
                        .as_ref()
                        .map(|p| p.disc_format.clone())
                        .unwrap_or_default(),
                    tmdb_title: prev
                        .as_ref()
                        .map(|p| p.tmdb_title.clone())
                        .unwrap_or_default(),
                    tmdb_year: prev.as_ref().map(|p| p.tmdb_year).unwrap_or(0),
                    tmdb_poster: prev
                        .as_ref()
                        .map(|p| p.tmdb_poster.clone())
                        .unwrap_or_default(),
                    ..Default::default()
                },
            );
            drop_session(device);
            return true;
        }
        StagingHold::OwnedByWorker => {
            "Disc rip already staged and owned by the mux worker (.ripped/.muxing) — skipping unattended re-sweep."
        }
        StagingHold::LossAborted => {
            "Disc has a loss-aborted staged ISO awaiting an operator decision — NOT re-ripping. Use 'Accept damage' to deliver it, or 'Resume' to run another recovery pass."
        }
        StagingHold::HeldForReview => {
            "Disc has a finished rip held for title review — NOT re-ripping. Confirm or cancel it under Review first."
        }
        StagingHold::JobBusy => JOB_BUSY,
        StagingHold::NeedsDisc => {
            "This disc's staged image is waiting for it (E7034) but could not be resumed — NOT re-ripping. Use Resume to finish it."
        }
        StagingHold::Unreadable => {
            "Cannot read this disc's staging dir cleanly (staging share degraded?) — NOT re-ripping, so a finished rip can't be destroyed. Retry once staging is readable."
        }
        StagingHold::UnconfirmedEmpty => {
            "This disc's staging dir lists as empty but could not be removed (stale network-share listing?) — NOT wiping it. Retry once staging is readable, or use Rip to start over."
        }
    };
    crate::server::log::device_log(device, why);
    if hold == StagingHold::JobBusy && purpose == GuardFor::InPlace {
        // The operator asked for this rip: say so rather than going silently idle.
        refuse_with_error(device, JOB_BUSY_REFUSED);
        return true;
    }
    // The UI renders Accept/Resume on loss_aborted && !active.
    stand_down_idle(device, hold == StagingHold::LossAborted);
    true
}

// A disc that was in the drive before the server looked is no insert: its finished rip, not
// delivered yet, is kept. True after reporting so.
fn finished_disc_stands_down(cfg: &Arc<RwLock<Config>>, device: &str) -> bool {
    use StagingHold::{Completed, HeldForReview};
    matches!(
        disc_staging_hold(cfg, device, false),
        Some(Completed | HeldForReview)
    ) && staging_hold_stands_down(cfg, device, GuardFor::InPlace)
}

// The operator's Resume skips the insert guards (A6 covers finished dirs) but must not sweep
// over staging it can't read or another drive is sweeping. True after reporting why.
fn resume_refused_by_staging(cfg: &Arc<RwLock<Config>>, device: &str) -> bool {
    let why = match disc_staging_hold(cfg, device, false) {
        Some(StagingHold::Unreadable) => {
            "Cannot read this disc's staging dir cleanly (staging share degraded?) — not resuming. Retry once staging is readable."
        }
        Some(StagingHold::JobBusy) => JOB_BUSY_REFUSED,
        _ => return false,
    };
    crate::server::log::device_log(device, why);
    refuse_with_error(device, why);
    true
}

// The hold on the scanned disc's own staging dir, read fail-closed: a dir that exists but
// can't be snapshotted cleanly is `Unreadable`, never "nothing staged". `for_wipe` removes a
// dir that listed empty only if a non-recursive rmdir confirms it.
fn disc_staging_hold(
    cfg: &Arc<RwLock<Config>>,
    device: &str,
    for_wipe: bool,
) -> Option<StagingHold> {
    // Recover a poisoned lock instead of failing open.
    let cfg_read = cfg.read().unwrap_or_else(|e| e.into_inner()).clone();
    let job = staging_job_for_device(device)?;
    let root = std::path::Path::new(&cfg_read.staging_dir);
    let dir = root.join(&job);
    match std::fs::symlink_metadata(&dir) {
        Ok(_) => {}
        // A cold-cache lookup can miss an existing dir: confirm with the retrying listing.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return missing_dir_hold(read_staging_listing(root), &job, || {
                std::fs::symlink_metadata(root)
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            });
        }
        Err(_) => return Some(StagingHold::Unreadable),
    }
    // A Start over interrupted by a restart is finished here, not reported as unreadable;
    // one that removed the job (nothing to keep) leaves no staging to hold on.
    match staging::finish_interrupted_reset(&dir) {
        Ok(true)
            if std::fs::symlink_metadata(&dir)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            return None;
        }
        Ok(_) => {}
        Err(e) => crate::server::log::device_log(
            device,
            &format!("An interrupted Start over could not finish deleting the old capture: {e}"),
        ),
    }
    let snap = match staging::snapshot_staging_disc(&dir) {
        Some(s) if !s.had_entry_error && s.state_unreadable.is_none() => s,
        _ => return Some(StagingHold::Unreadable),
    };
    // An empty listing can be a cold-cache lie; only a non-recursive rmdir proves it empty.
    if for_wipe && snap.saw_no_entries {
        // Another drive may have just created this empty dir; remove it only under the lease.
        let lease = staging::job_lease(&dir);
        let Ok(_owner) = lease.try_lock() else {
            return Some(StagingHold::JobBusy);
        };
        return match std::fs::remove_dir(&dir) {
            Ok(()) => None,
            Err(_) => Some(StagingHold::UnconfirmedEmpty),
        };
    }
    snapshot_hold(&snap).or_else(|| job_busy(&dir).then_some(StagingHold::JobBusy))
}

// A job dir a stat did not find: gone only if a complete listing (or a missing root) agrees.
// A listing whose every pass hit an entry error may hide it, so it holds as unreadable.
fn missing_dir_hold(
    listing: Option<StagingListing>,
    job: &str,
    root_missing: impl FnOnce() -> bool,
) -> Option<StagingHold> {
    match listing {
        Some(l) if l.complete && !l.names.iter().any(|n| n == job) => None,
        None if root_missing() => None,
        _ => Some(StagingHold::Unreadable),
    }
}

// Why a rip stands down over a job someone else holds (see [`job_busy`]).
const JOB_BUSY: &str =
    "Another drive or the mux worker is using this disc's staging job right now — NOT re-ripping.";
const JOB_BUSY_REFUSED: &str = "Another drive or the mux worker is using this disc's staging job right now — active on another drive or worker; nothing was reset.";

// Error card for an operator request refused outright; releases the drive session.
fn refuse_with_error(device: &str, why: &str) {
    update_state_with(device, |s| {
        s.status = "error".to_string();
        s.last_error = why.to_string();
    });
    drop_session(device);
}

// Lease contention: a live rip (from before its wipe), mux or delivery owns the job.
fn job_busy(dir: &std::path::Path) -> bool {
    staging::job_lease(dir).try_lock().is_err()
}

// Pure: the hold a cleanly-read snapshot imposes. `.done` counts on its own for old-format
// dirs that crashed between the `.done` and `.completed` writes.
fn snapshot_hold(snap: &staging::StagingSnapshot) -> Option<StagingHold> {
    if snap.needs_disc && !snap.has_muxing {
        Some(StagingHold::NeedsDisc)
    } else if snap.has_ripped || snap.has_muxing {
        Some(StagingHold::OwnedByWorker)
    } else if snap.has_review {
        Some(StagingHold::HeldForReview)
    } else if snap.completed || snap.has_done {
        Some(StagingHold::Completed)
    } else if snap.has_aborted_loss {
        Some(StagingHold::LossAborted)
    } else {
        None
    }
}

// Leave a skipped disc idle (not stuck "scanning") and release its drive session.
pub(crate) fn stand_down_idle(device: &str, loss_aborted: bool) {
    update_state_with(device, |s| {
        s.status = "idle".to_string();
        s.disc_present = true;
        s.last_error.clear();
        s.loss_aborted = loss_aborted;
    });
    drop_session(device);
}

// Create staging job folder `dir`, one level under a staging root `staging_root_ready` passed:
// a missing root is never made here.
fn create_job_dir(dir: &std::path::Path) -> std::io::Result<()> {
    match std::fs::create_dir(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && dir.is_dir() => Ok(()),
        other => other,
    }
}

/// How often a rip held for its staging folder looks for it again, in seconds.
const STAGING_HOLD_RECHECK_SECS: u64 = 10;

// Drives whose rip waits for the staging folder, with when it was last looked for.
static STAGING_HELD: std::sync::Mutex<std::collections::BTreeMap<String, u64>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

// The staging folder `problem` names stops `device`'s rip, and the drive shows why. An
// insert's rip waits for the folder; an operator's is refused, to be retried.
fn hold_for_staging(
    device: &str,
    problem: &crate::server::health::Problem,
    now: u64,
    insert: bool,
) {
    if insert {
        STAGING_HELD
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(device.to_string(), now);
    }
    let text = staging_problem_text(problem);
    crate::server::log::device_log(device, &text);
    update_state_with(device, |s| {
        s.status = "error".into();
        s.last_error = text.clone();
    });
}

// rip_disc_inner's staging check: whether the folder stops this rip, held for an insert
// and refused for the operator's.
fn rip_held_for_staging(device: &str, cfg: &Config, operator: bool) -> bool {
    let Err(problem) = crate::server::config::staging_root_ready(cfg) else {
        return false;
    };
    hold_for_staging(
        device,
        &problem,
        crate::server::util::epoch_secs(),
        !operator,
    );
    true
}

// The drive's text for a staging folder that cannot be used: its path and the cause.
pub(super) fn staging_problem_text(problem: &crate::server::health::Problem) -> String {
    if problem.fault == crate::server::health::Fault::Missing {
        return problem.message.clone();
    }
    crate::strings::fmt_or(
        "error.staging.root_unusable",
        "staging folder {path} cannot be used: {detail}",
        &[
            ("path", &problem.path.display().to_string()),
            ("detail", &problem.detail),
        ],
    )
}

// Drop `device`'s waiting insert: a rip or scan started on it, or its disc changed.
pub(super) fn forget_staging_hold(device: &str) {
    STAGING_HELD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(device);
}

fn staging_held(device: &str) -> bool {
    STAGING_HELD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(device)
}

// Whether `device`'s held rip may start again: its staging folder is ready, looked for at
// most every `STAGING_HOLD_RECHECK_SECS` on a bounded probe, so a hung share stalls nothing.
fn staging_hold_lifted(device: &str, cfg: &Config, now: u64) -> bool {
    {
        let mut held = STAGING_HELD.lock().unwrap_or_else(|e| e.into_inner());
        let Some(last) = held.get_mut(device) else {
            return false;
        };
        if now < last.saturating_add(STAGING_HOLD_RECHECK_SECS) {
            return false;
        }
        *last = now;
    }
    let owned = cfg.clone();
    let probe = crate::server::health::bounded(
        std::path::Path::new(&cfg.staging_dir),
        Duration::from_secs(2),
        move || crate::server::config::staging_root_ready(&owned).is_ok(),
    );
    let ready = matches!(probe, crate::server::health::Bounded::Done(true));
    if ready {
        STAGING_HELD
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(device);
    }
    ready
}

// List the immediate-child basenames of the staging root with the same NFS cold-cache
// discipline as staging::snapshot_staging_disc; retries read_dir on error and unions results.
#[cfg(test)]
fn list_staging_basenames(staging_dir: &std::path::Path) -> Option<Vec<String>> {
    read_staging_listing(staging_dir).map(|listing| listing.names)
}

// A staging root's listing; `complete` is false when every pass hit an entry error.
pub(super) struct StagingListing {
    pub(super) names: Vec<String>,
    pub(super) complete: bool,
}

// `list_staging_basenames` with whether the union is complete (None: never opened).
pub(super) fn read_staging_listing(staging_dir: &std::path::Path) -> Option<StagingListing> {
    let mut saw_read_ok = false;
    // Insertion-ordered union of every basename observed across passes; the
    // set guards against duplicating a name seen in more than one pass.
    let mut union: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for attempt in 0..3 {
        if let Ok(entries) = std::fs::read_dir(staging_dir) {
            saw_read_ok = true;
            let mut had_entry_error = false;
            for entry in entries {
                match entry {
                    Ok(e) => {
                        if let Some(n) = e.path().file_name() {
                            let name = n.to_string_lossy().into_owned();
                            if seen.insert(name.clone()) {
                                union.push(name);
                            }
                        }
                    }
                    // Don't `.flatten()` away per-entry errors: a partial NFS
                    // degradation can error on one DirEntry while the dir is
                    // genuinely populated. Retry rather than trust this pass.
                    Err(_) => had_entry_error = true,
                }
            }
            if !had_entry_error {
                // Clean, complete listing — trust it immediately. We still
                // return the accumulated union: any name from a prior degraded
                // pass that this clean pass happened not to surface stays in.
                return Some(StagingListing {
                    names: union,
                    complete: true,
                });
            }
        }
        if attempt < 2 {
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }
    // Every pass that opened had an entry error: the union of every basename observed,
    // marked incomplete. Never opened: UNKNOWN (no listing → no match).
    saw_read_ok.then_some(StagingListing {
        names: union,
        complete: false,
    })
}

/// The staging job the scan resolved for the disc in `device` (`jobs::locate`,
/// or an isolated unverified job); None until a scan has identified it.
pub fn staging_job_for_device(device: &str) -> Option<String> {
    let s = STATE.lock().unwrap_or_else(|e| e.into_inner());
    s.get(device)
        .map(|rs| rs.job_id.clone())
        .filter(|job| !job.is_empty())
}

/// The scan's (job id, disc identity) read under one STATE lock; None until identified.
fn scan_ids(device: &str) -> Option<(String, String)> {
    let s = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let row = s.get(device)?;
    (!row.job_id.is_empty()).then(|| (row.job_id.clone(), row.disc_identity.clone()))
}

// Is the scanned disc's staging job OWNED by the mux worker (`.ripped` pending, or `.muxing`
// held)? Refuses a fresh sweep that would truncate the ISO the worker is reading.
fn disc_owned_by_worker(cfg: &Arc<RwLock<Config>>, device: &str) -> bool {
    let cfg_read = cfg.read().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(job) = staging_job_for_device(device) else {
        return false;
    };
    staging_disc_owned_by_worker(std::path::Path::new(&cfg_read.staging_dir), &job)
}

/// Pure core of `disc_owned_by_worker` over the job's own dir (no `STATE` reads).
fn staging_disc_owned_by_worker(staging_root: &std::path::Path, job: &str) -> bool {
    // NFS-resilient snapshot, not bare stats: a cold-cache miss of the marker
    // would let auto-rip O_TRUNC the ISO the worker is reading.
    staging::snapshot_staging_disc(&staging_root.join(job))
        .is_some_and(|snap| (snap.has_ripped && !snap.needs_disc) || snap.has_muxing)
}

// Is this staging dir blocked from drive-resume (Remux) by an owner, held, or terminal marker?
// Pure projection of the snapshot booleans so the H1/M3 skip rules are unit-testable.
fn resumable_dir_blocked(snap: &staging::StagingSnapshot) -> bool {
    // `completed` also blocks: with `keep_iso = true` the ISO survives past
    // completion, so a manual Require on a just-finished dir could otherwise
    // pass this gate and delete_partial_output would destroy the delivered MKV.
    (snap.has_ripped && !snap.needs_disc)
        || snap.has_muxing
        || snap.has_review
        || snap.has_failed
        || snap.completed
}

// The scanned disc's own staging job, if it is Remux-eligible: the `ResumeClass::Remux`
// payload, else None.
fn find_resumable_for_disc(cfg: &Arc<RwLock<Config>>, device: &str) -> Option<resume::ResumeClass> {
    let cfg_read = cfg.read().unwrap_or_else(|e| e.into_inner()).clone();
    let job = staging_job_for_device(device)?;
    let path = std::path::Path::new(&cfg_read.staging_dir).join(job);
    // Owned/held/terminal dirs are not drive-resumable (H1/M3).
    let snap = staging::snapshot_staging_disc(&path)?;
    if resumable_dir_blocked(&snap) || !snap.has_iso || !snap.has_mapfile {
        return None;
    }
    let (iso_path, mapfile_path) = resume::find_iso_and_mapfile(&path)?;
    let stats = freemkv_engine::Mapfile::load(&mapfile_path).ok()?.stats();
    if stats.bytes_pending != 0 {
        return None;
    }
    // Same truncation guard as classify_resume: a fully-swept mapfile can
    // outlive a truncated ISO (crash/OOM/disk-full); re-sweep instead.
    if std::fs::metadata(&iso_path).is_ok_and(|m| m.len() < stats.bytes_total) {
        return None;
    }
    // The ISO stem (what resume_remux names output from), unless state has a title.
    let stem = iso_path.file_stem()?.to_string_lossy().into_owned();
    let saved = staging::read_state(&path);
    let display_name = saved
        .as_ref()
        .filter(|s| !s.title.is_empty())
        .map_or(stem, |s| s.title.clone());
    Some(resume::ResumeClass::Remux {
        iso_path,
        mapfile_path,
        display_name,
        // Cold insert resume: confidence is whatever the job recorded, if any.
        title_confident: saved.as_ref().map(|s| s.title_confident),
    })
}

// True if `seg` is safe to use as a single staging-directory path segment: rejects empty,
// all-dots, path separators, absolute paths. Independent of the sanitizer on purpose.
fn is_safe_staging_segment(seg: &str) -> bool {
    !seg.is_empty()
        && !seg.chars().all(|c| c == '.')
        && !seg.contains('/')
        && !seg.contains('\\')
        && std::path::Path::new(seg).components().count() == 1
        && matches!(
            std::path::Path::new(seg).components().next(),
            Some(std::path::Component::Normal(_))
        )
}

// Whether staging job `job` is resumable and of what kind: Remux only when the
// mapfile is 100% Finished (no pending, no unreadable bytes), else Sweep.
fn resumable_for_job(cfg: &Config, job: &str) -> Option<Resumable> {
    let path = std::path::Path::new(&cfg.staging_dir).join(job);
    let st = staging::read_state(&path);
    if st.as_ref().is_some_and(|s| s.reset_in_progress) {
        return None;
    }
    if st
        .as_ref()
        .is_some_and(|s| s.replan_required && s.needs_disc && !s.muxing)
    {
        return Some(Resumable::Sweep);
    }
    if let Some(snap) = staging::snapshot_staging_disc(&path) {
        // Terminal, held or finished (the mover may be copying it): not
        // resumable, the operator must Wipe. Mirrors resumable_dir_blocked.
        if snap.has_failed || snap.has_review || snap.completed || snap.has_done {
            return None;
        }
        // Owned by the mux worker: a resume would race the worker's reads.
        if (snap.has_ripped && !snap.needs_disc) || snap.has_muxing {
            return None;
        }
    }
    let (_iso, mapfile_path) = resume::find_iso_and_mapfile(&path)?;
    let st = freemkv_engine::Mapfile::load(&mapfile_path).ok()?.stats();
    // Any not-good data (pending or Unreadable) is retryable; there is no
    // terminal "won't retry" state.
    Some(if st.bytes_pending == 0 && st.bytes_unreadable == 0 {
        Resumable::Remux
    } else {
        Resumable::Sweep
    })
}

/// STATE-reading wrapper of [`resumable_for_job`] for the scanned disc in `device`.
fn resumable_for_device(cfg: &Arc<RwLock<Config>>, device: &str) -> Option<Resumable> {
    let cfg_read = cfg.read().unwrap_or_else(|e| e.into_inner()).clone();
    resumable_for_job(&cfg_read, &staging_job_for_device(device)?)
}

// RAII guard that unregisters a device's halt-map entry on drop, so
// every `rip_disc` exit path (errors, normal tail, panics) cleans up
// the entry. See the v0.13.6 halt-map-leak class.
struct HaltGuard {
    device: String,
}

impl Drop for HaltGuard {
    fn drop(&mut self) {
        unregister_halt(&self.device);
        session::note_drive_path(&self.device, None);
    }
}

// RAII guard that clears the `.sweeping` in-progress marker on drop, held for the whole
// `rip_disc` body so every early-return branch and panic clears it.
struct SweepingGuard {
    staging: std::path::PathBuf,
}

impl Drop for SweepingGuard {
    fn drop(&mut self) {
        staging::clear_sweeping_marker(&self.staging);
    }
}

// Install this rip attempt's initial Halt, CARRYING the outgoing token's cancel so a Stop
// landing between the pre-call cancel check and this line isn't silently discarded.
fn install_rip_halt(device: &str) {
    swap_halt_carrying_cancel(device, libfreemkv::Halt::new());
}

// Report a post-mux failure that leaves the staging dir RESUMABLE (not `.failed`), and set a
// terminal `status` so `is_busy()` doesn't stick true forever.
fn abort_post_mux_preserving_staging(device: &str, log_line: &str, last_error: &str) {
    crate::server::log::device_log(device, log_line);
    update_state_with(device, |s| {
        // "error", not "failed": `failed` pairs with a `.failed` marker, and
        // neither call site here writes one. Matches the mux-time loss-abort
        // return above, the other resumable-but-over exit from this function.
        s.status = "error".to_string();
        if s.last_error.is_empty() {
            s.last_error = last_error.to_string();
        }
    });
}

// Fire the drive-free `rip_complete` webhook: disc read finished, drive free. FIRST of three
// pipeline hooks (rip → mux → move).
#[allow(clippy::too_many_arguments)]
fn fire_rip_complete_webhook(
    cfg: &Config,
    device: &str,
    display_name: &str,
    disc_format: &str,
    tmdb_poster: &str,
    tmdb_year: u16,
    duration: &str,
    codecs: &str,
    iso_path_str: &str,
) {
    let (errors, lost_video_secs) = {
        let s = state::STATE.lock().unwrap_or_else(|e| e.into_inner());
        s.get(device)
            .map(|rs| (rs.errors, rs.main_lost_ms / MILLIS_PER_SEC))
            .unwrap_or((0, 0.0))
    };
    let size_gb = std::fs::metadata(iso_path_str)
        .map(|m| m.len() as f64 / BYTES_PER_GIB)
        .unwrap_or(0.0);
    crate::server::webhook::send_rich(
        cfg,
        crate::server::webhook::WebhookEvent::Rip,
        &crate::server::webhook::RipEvent {
            event: "rip_complete",
            title: display_name,
            year: tmdb_year,
            format: disc_format,
            poster_url: tmdb_poster,
            duration,
            codecs,
            size_gb,
            speed_mbs: 0.0,
            elapsed_secs: 0.0,
            output_path: iso_path_str,
            errors,
            lost_video_secs,
        },
    );
}

/// Rip a disc. Reuses the existing drive session from scan_disc.
/// If no session exists, opens fresh (for on_insert=rip).
///
/// `resume_sweep` continues an existing partial sweep: when true, Pass 1's
/// first attempt runs with libfreemkv `SweepOptions.resume = true`, so the
/// existing ISO + mapfile are kept and only the missing (NonTrimmed /
/// non-tried) ranges are read. When false, Pass 1 starts fresh (the mapfile
/// is recreated and the ISO truncated) — the classic full sweep.
pub fn rip_disc(cfg: &Arc<RwLock<Config>>, device: &str, device_path: &str, resume_sweep: bool) {
    rip_disc_inner(cfg, device, device_path, resume_sweep, false, false);
}

fn rip_disc_inner(
    cfg: &Arc<RwLock<Config>>,
    device: &str,
    device_path: &str,
    resume_sweep: bool,
    wipe: bool,
    operator: bool,
) {
    // Rip has the mux slot first: a running Library remux stops and re-queues.
    let _mux_slot = crate::server::library::arbiter::claim_for_rip();
    // Replace the spawn site's fresh Halt with one backed by the drive's
    // halt-flag once open, so Stop also pre-empts in-flight Drive::read
    // calls; the swap carries a Stop already landed on the spawn-site token.
    install_rip_halt(device);

    // RAII cleanup for the halt-map entry: every exit path must drop this
    // device's Halt (leaking it was the v0.13.6 bug class). Idempotent, so
    // it composes safely with the eject path that also unregisters.
    let _halt_guard = HaltGuard {
        device: device.to_string(),
    };

    // Per-device log is archived/cleared at SCAN start, NOT here.

    // Snapshot Config and drop the read guard immediately (blocking it
    // queues GETs behind it on Linux's writer-priority RwLock).
    let cfg_read = match cfg.read() {
        Ok(c) => c.clone(),
        Err(_) => {
            // `_halt_guard` still unregisters the Halt token on return.
            mark_config_lock_poisoned(device, "Rip");
            return;
        }
    };

    // The scan's staging job: every step below works in exactly this dir.
    // One lock for both, so a rescan can't pair this job with another disc's identity.
    let (job_id, verified_identity) = match scan_ids(device) {
        Some((job, identity)) => (Ok(job), identity),
        None => (
            Err("The disc is not identified yet; rescan it and retry".to_string()),
            String::new(),
        ),
    };
    let job_path = job_id
        .clone()
        .and_then(|job| jobs::path(std::path::Path::new(&cfg_read.staging_dir), &job));
    let (job_id, job_path) = match (job_id, job_path) {
        (Ok(job), Ok(path)) => (job, path),
        (Err(e), _) | (_, Err(e)) => {
            update_state_with(device, |s| {
                s.status = "error".into();
                s.last_error = e;
            });
            return;
        }
    };
    let job_lease = staging::job_lease(&job_path);
    let Ok(_job_owner) = job_lease.try_lock() else {
        crate::server::log::device_log(device, JOB_BUSY);
        if operator {
            refuse_with_error(device, JOB_BUSY_REFUSED);
        } else {
            stand_down_idle(device, false);
        }
        return;
    };
    if wipe {
        let reset = if disc_owned_by_worker(cfg, device) {
            Err(std::io::Error::other(
                "the staged image is queued for muxing",
            ))
        } else {
            staging::reset_capture_preserving_metadata(&job_path, &verified_identity)
        };
        if let Err(e) = reset {
            update_state_with(device, |s| {
                s.status = "error".into();
                s.last_error = format!("Cannot reset capture: {e}");
            });
            return;
        }
    }

    // Preserve UI state. Recover a poisoned STATE lock rather than dropping it
    // (`.ok()` → None): the paired `update_state` below already recovers via
    // into_inner, so this reader must too or poison blanks the disc-card metadata.
    let prev = STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(device)
        .cloned();
    update_state(
        device,
        RipState {
            device: device.to_string(),
            status: "scanning".to_string(),
            disc_present: true,
            disc_name: prev
                .as_ref()
                .map(|p| p.disc_name.clone())
                .unwrap_or_default(),
            disc_format: prev
                .as_ref()
                .map(|p| p.disc_format.clone())
                .unwrap_or_default(),
            tmdb_title: prev
                .as_ref()
                .map(|p| p.tmdb_title.clone())
                .unwrap_or_default(),
            tmdb_year: prev.as_ref().map(|p| p.tmdb_year).unwrap_or(0),
            tmdb_poster: prev
                .as_ref()
                .map(|p| p.tmdb_poster.clone())
                .unwrap_or_default(),
            tmdb_overview: prev
                .as_ref()
                .map(|p| p.tmdb_overview.clone())
                .unwrap_or_default(),
            ..Default::default()
        },
    );

    // Reachability of the fresh-scan decode POST, set below when this rip
    // resolves keys just now. A reused session carries scan_disc's verdict instead.
    let mut resume_decode_reach: Option<crate::server::keysource::ServiceReachability> = None;
    let mut resolved_now = false;
    // Take the existing session, or open fresh
    let mut session = match take_session(device) {
        Some(s) if s.scanned => {
            crate::server::log::device_log(device, "Reusing drive session");
            s
        }
        existing => {
            // No session or not scanned — open fresh
            if existing.is_some() {
                drop_session(device);
            }
            crate::server::log::device_log(device, "Opening drive...");
            let scan_halt = device_halt(device).unwrap_or_default();
            let opened = open_rip_drive(device_path, &scan_halt);
            if scan_stopped(device, &scan_halt) {
                return;
            }
            let mut drive = match opened {
                Ok(d) => d,
                Err(e) => {
                    let msg = format_lib_error("Cannot open drive", &e);
                    crate::server::log::device_log(device, &msg);
                    update_state(
                        device,
                        RipState {
                            device: device.to_string(),
                            status: "error".to_string(),
                            last_error: msg,
                            ..Default::default()
                        },
                    );
                    return;
                }
            };
            if let Err(e) = drive.wait_ready() {
                tracing::warn!(device = %device, error = %e, "drive wait_ready failed (continuing)");
            }
            crate::server::log::device_log(device, "Initializing...");
            if let Err(e) = drive.init() {
                tracing::warn!(device = %device, error = %e, "drive init failed (continuing)");
            }
            // Engage the drive's disc-type read mode before any read. Idempotent.
            if let Err(e) = drive.probe_disc() {
                tracing::warn!(device = %device, error = %e, "drive probe_disc failed (continuing)");
            }

            let scan_opts = scan_opts_for(&cfg_read);
            crate::server::log::device_log(device, "Scanning titles...");
            // Scan-phase watchdog (same as scan_disc): WARNs every 15s while
            // scan/resolve runs, torn down by the drop-guard.
            let scan_wd = ScanWatchdog::arm(device);
            let scan_t0 = std::time::Instant::now();
            tracing::info!(device = %device, "scan: begin");
            let scanned = libfreemkv::Disc::scan(&mut drive, &scan_opts);
            if scan_stopped(device, &scan_halt) {
                return;
            }
            let disc = match scanned {
                Ok(d) => d,
                Err(e) => {
                    let msg = format_lib_error("Disc scan", &e);
                    crate::server::log::device_log(device, &msg);
                    update_state(
                        device,
                        RipState {
                            device: device.to_string(),
                            status: "error".to_string(),
                            last_error: msg,
                            ..Default::default()
                        },
                    );
                    return;
                }
            };
            tracing::info!(device = %device, elapsed_ms = scan_t0.elapsed().as_millis() as u64, "scan: structure done");
            let disc_name = disc
                .meta_title
                .as_deref()
                .unwrap_or(&disc.volume_id)
                .to_string();

            // A TMDB outage must not block a rip: keep the best guess it did give.
            let tmdb = crate::server::tmdb::best_effort(crate::server::tmdb::lookup(
                &disc_name,
                &cfg_read.tmdb_api_key,
            ));

            // The rip's key set, once, right after the scan (KU §2.1); see scan_disc.
            let matched = tmdb.as_ref().map(MediaMetadata::from);
            let media =
                MediaMetadata::resolve(&MediaMetadata::default(), matched.as_ref(), &[&disc_name]);
            let scope = rip_key_scope(&disc, &cfg_read, &TitleRequest::new(media, None, &[]));
            scan_wd.enter_resolve();
            resolved_now = true;
            let asked = crate::server::keysource::key_snapshot_under(&cfg_read, &scan_halt);
            let mut key_reads = KeyReads::default();
            let keys = resolve_rip_keys(
                device,
                &cfg_read,
                &mut drive,
                &disc,
                &scope,
                None,
                &mut key_reads,
            );
            // Capture the real decode's reachability from this fresh resolve so the outage
            // retry below classifies a no-key without a second empty probe.
            resume_decode_reach = crate::server::keysource::take_online_decode_reachability();
            drop(scan_wd);
            let (keys, key_error) = match keys {
                Ok(set) => (Some(set), None),
                Err(error) => (
                    None,
                    Some(BankedRefusal {
                        error,
                        asked,
                        scope,
                    }),
                ),
            };

            DriveSession {
                drive,
                disc: Some(disc),
                scanned: true,
                probed: false,
                tmdb,
                device_path: device_path.to_string(),
                key_verdict: None,
                keys,
                key_error,
                key_reads,
            }
        }
    };

    let disc = match session.disc.take() {
        Some(d) => d,
        None => {
            tracing::error!(
                device = %device,
                "DriveSession had no disc — every code path that builds a session must set Some(disc); reaching this branch is a logic bug"
            );
            crate::server::log::device_log(device, "Internal error: session has no disc");
            update_state(
                device,
                RipState {
                    device: device.to_string(),
                    status: "error".to_string(),
                    last_error: "Internal error: session has no disc".to_string(),
                    ..Default::default()
                },
            );
            drop_session(device);
            return;
        }
    };

    let disc_name = disc
        .meta_title
        .as_deref()
        .unwrap_or(&disc.volume_id)
        .to_string();
    let disc_format = disc.format.id().to_string();
    // Pass 1 reads the WHOLE DISC, so total must be capacity_bytes — using
    // titles[0].size_bytes was the v0.13.12 bug showing "0.0 GB / 0.0 GB".
    // Mux phase below re-derives its own total from the input stream.
    let total_bytes = if disc.capacity_bytes > 0 {
        disc.capacity_bytes
    } else {
        disc.titles.first().map(|t| t.size_bytes).unwrap_or(0)
    };

    // Freeze actual execution mode before a correction can alter the plan. The
    // scan's verified identity lands in the same first write, so an early return
    // never leaves an identity-less job that location refuses for good.
    if rip_held_for_staging(device, &cfg_read, operator) {
        return;
    }
    let started = if crate::server::health::share_unmounted(&job_path) {
        Err(std::io::Error::other(
            "staging network share is not mounted",
        ))
    } else {
        create_job_dir(&job_path).and_then(|()| {
            staging::begin_capture(&job_path, cfg_read.max_retries, &verified_identity)
        })
    };
    let saved_state = match started {
        Ok(st) => Some(st),
        Err(e) => {
            update_state_with(device, |s| {
                s.status = "error".into();
                s.last_error = format!("Cannot begin capture: {e}");
            });
            return;
        }
    };
    // RAII cleanup for Sweeping: terminal writers clear it first, so this only
    // fires on an early return or panic, never stranding the dir InProgress.
    let _sweeping_guard = SweepingGuard {
        staging: job_path.clone(),
    };
    let card_revision = saved_state.as_ref().map_or(0, |s| s.metadata_revision);
    let overridden = saved_state
        .as_ref()
        .is_some_and(|s| s.user_metadata.is_some());
    let operator_media = (saved_state.as_ref())
        .and_then(|s| s.user_metadata.as_ref())
        .map(|m| m.as_media())
        .unwrap_or_default();
    let saved_pick = saved_state.as_ref().and_then(|s| s.title_pick.clone());
    let saved_metadata = saved_state.and_then(jobs::metadata_from_state);
    // Saved metadata is a correction or an earlier confident match; else this scan's lookup.
    let tmdb_confident =
        saved_metadata.is_some() || jobs::lookup_confident(&disc_name, session.tmdb.as_ref());
    let tmdb_owned = saved_metadata.or_else(|| session.tmdb.clone());
    let tmdb = &tmdb_owned;
    let tmdb_title = tmdb.as_ref().map(|t| t.title.clone()).unwrap_or_default();
    let tmdb_year = tmdb.as_ref().map(|t| t.year).unwrap_or(0);
    let tmdb_poster = tmdb
        .as_ref()
        .map(|t| t.poster_url.clone())
        .unwrap_or_default();
    let tmdb_overview = tmdb
        .as_ref()
        .map(|t| t.overview.clone())
        .unwrap_or_default();
    // No TMDB result routes as a movie.
    let tmdb_media_type = tmdb.as_ref().map(|t| t.media_type).unwrap_or_default();
    // What the disc is (operator > TMDB > label) and the operator's titles, resolved once:
    // every scope below (keys, sweep, recovery, reserve, plan) reads this one request.
    let request = TitleRequest::new(
        MediaMetadata::resolve(
            &operator_media,
            tmdb.as_ref().map(MediaMetadata::from).as_ref(),
            &[&disc_name],
        ),
        saved_pick.as_deref(),
        &disc.titles,
    );
    remember_titles(&job_id, &disc.titles);
    let episode_start = request.media.episode_start;
    // TMDB numeric id (0 = no match). Persisted in the hand-off marker so a
    // consumer can enrich metadata by id later; the mover reads it back.
    let tmdb_id = tmdb.as_ref().map(|t| t.tmdb_id).unwrap_or(0);

    let display_name = if tmdb_title.is_empty() {
        disc_name.clone()
    } else {
        tmdb_title.clone()
    };
    // Confident = exact title match WITH a year; decides auto-file (.done) vs
    // hold-for-review (.review). No TMDB key means no match is ever possible,
    // so "no API key" counts as confident too, else every rip would review-hold.
    let title_confident = title_is_confident(
        &cfg_read.tmdb_api_key,
        overridden,
        &disc_name,
        &display_name,
        tmdb_year,
    );

    crate::server::log::device_log(
        device,
        &format!(
            "Disc: {} ({}, {} titles)",
            disc_name,
            disc_format,
            disc.titles.len()
        ),
    );

    if disc.titles.is_empty() {
        crate::server::log::device_log(device, "No titles found");
        update_state(
            device,
            RipState {
                device: device.to_string(),
                status: "error".to_string(),
                last_error: "No titles".to_string(),
                ..Default::default()
            },
        );
        return;
    }

    // An unproven TV episode set holds with a suggestion, never one movie-style output. The
    // title is the operator's pick, the first episode, or the engine's main movie (whole-disc
    // ISO selects none).
    let main_idx = match capture_title_index(&disc.titles, &cfg_read, &request) {
        Ok(index) => index,
        Err(error) => {
            hold_capture_selection(device, &job_path, &request, &error);
            return;
        }
    };
    update_state_with(device, |s| s.plan = TitlePlanView::of(&request, None));
    let title = disc.titles[main_idx].clone();
    let selected_identity = crate::title_identity::TitleIdentity::of(&title);
    let duration = crate::server::util::format_duration_hm(title.duration_secs);
    let codecs = format_codecs(&title);

    // Down-vs-no-key (rip path): the final key-service verdict. A TRANSIENT one
    // bounded-retries then parks the disc below; a terminal one names what the
    // service actually said instead of failing with a generic "no keys".
    let banked_verdict = session.key_verdict.take();
    let refusal = session.key_error.take();
    // The rip's key set, resolved once at the scan (KU §2.1). A scope that outgrew the scan's
    // (a title override made it a TV rip) tops up only the titles it lacks.
    let key_scope = rip_key_scope(&disc, &cfg_read, &request);
    let stop_token = device_halt(device).unwrap_or_default();
    // The scan's refusal answers for this rip only while nothing it rests on has changed.
    // One this rip was just given for the same scope is not asked again.
    let stale = refusal.as_ref().is_some_and(|r| match resolved_now {
        true => r.scope != key_scope,
        false => !r.stands(&cfg_read, &key_scope, &stop_token),
    });
    let reresolve = seed_needs_reresolve(resume_decode_reach, banked_verdict) || stale;
    let mut seed_verdict = rip_seed_verdict(resume_decode_reach, banked_verdict);
    // The scan's key reads: every resolve below is served what the scan already read.
    let mut key_reads = std::mem::take(&mut session.key_reads);
    // The scan's set when it covers the rip, forensic keys aside (a multipass rip asks for
    // Pending ones once, from its image).
    let mut rip_keys: KeyResult = match (session.keys.take(), refusal) {
        (Some(set), _) if freemkv_engine::keys::covers_scope(&set, &disc, &key_scope) => Ok(set),
        (None, Some(refusal)) => Err(refusal.error),
        (seed, _) => {
            let resolved = resolve_rip_keys(
                device,
                &cfg_read,
                &mut session.drive,
                &disc,
                &key_scope,
                seed.as_ref(),
                &mut key_reads,
            );
            // Classified by this resolve's own answer, not the scan's.
            seed_verdict = crate::server::keysource::take_online_decode_reachability();
            resolved
        }
    };
    let mut keyed = rip_keyed(&disc, &key_scope, &rip_keys);
    // Runs under capture-without-keys too: the fixed setting may still find the key.
    if reresolve && !keyed {
        // The operator may have fixed Settings or the keydb since the scan: resolve once with
        // what they are now.
        crate::server::log::device_log(
            device,
            "Re-resolving keys with the current key settings...",
        );
        if announces_online_resolve(&cfg_read, &disc, &key_scope) {
            update_state_with(device, |s| {
                s.key_status = "Communicating with online keyserver…".to_string();
            });
        }
        rip_keys = resolve_rip_keys(
            device,
            &cfg_read,
            &mut session.drive,
            &disc,
            &key_scope,
            None,
            &mut key_reads,
        );
        seed_verdict = crate::server::keysource::take_online_decode_reachability();
        keyed = rip_keyed(&disc, &key_scope, &rip_keys);
        let status = key_readiness(
            &disc,
            keyed,
            rip_keys.as_ref().err(),
            captures_without_keys(&cfg_read),
            seed_verdict,
        );
        update_state_with(device, |s| s.key_status = status);
    }
    let mut key_verdict: Option<crate::server::keysource::ServiceReachability> = None;
    if should_retry_online_keys(
        crate::server::keysource::uses_online(&cfg_read),
        captures_without_keys(&cfg_read),
        disc.encrypted,
        !keyed,
    ) && let Err(e) = rip_keys
    {
        let at = (&disc, &key_scope);
        let (retried, reach) = retry_online_keys_on_outage(
            device,
            &cfg_read,
            &mut session.drive,
            at,
            e,
            seed_verdict,
            &mut key_reads,
        );
        rip_keys = retried;
        key_verdict = reach;
        keyed = rip_keyed(&disc, &key_scope, &rip_keys);
    }
    // FMTS forensic keys missing (or Pending for a live single-pass mux, which cannot ask
    // later) go to the FMTS gate below, not the base no-key decision.
    let fmts_missing = matches!(rip_keys, Err(libfreemkv::Error::FmtsKeyMissing))
        || (!uses_multipass(cfg_read.max_retries)
            && rip_keys.as_ref().is_ok_and(|s| s.forensic_pending()));

    // No-keys decision: a keyless encrypted disc can still be swept to a raw
    // ISO (only the mux needs keys). `capture_without_keys` decides: enabled
    // → capture now, defer mux; disabled → don't rip, surface the reason.
    let keys_missing = !keyed && !fmts_missing;
    // Capture-without-keys skips the outage retry above, which would have said this.
    if keys_missing {
        key_verdict =
            key_verdict.or_else(|| unasked_service_verdict(&cfg_read, rip_keys.as_ref().err()));
    }
    let keyless_msg = if keys_missing {
        keyless_rip_message(&disc, rip_keys.as_ref().err(), key_verdict)
    } else {
        String::new()
    };
    if keys_missing {
        // A persistent outage is NOT a missing key: park in a retryable/pending
        // state so a later insert/rescan retries. ONLY transient verdicts park —
        // a definitive answer falls through below, re-asking cannot change it.
        if let Some(status_msg) = key_verdict.and_then(key_service_transient_status) {
            crate::server::log::device_log(device, &format!("Not ripping now — {status_msg}"));
            update_state_with(device, |s| {
                s.status = "idle".to_string();
                s.key_status = status_msg.clone();
                s.last_error = status_msg.clone();
            });
            unregister_halt(device);
            return;
        }
        let msg = &keyless_msg;
        if captures_without_keys(&cfg_read) {
            crate::server::log::device_log(
                device,
                &format!(
                    "{msg}\nNo keys yet — capturing to ISO; mux deferred until keys are available."
                ),
            );
        } else {
            let mut error = keyless_not_ripping_error(msg);
            let mut advice = "Enable \"capture without keys\" to save an ISO for later.";
            if cfg_read.capture_without_keys {
                advice = ISO_NEEDS_KEYS;
                error = format!("{error} {advice}");
            }
            crate::server::log::device_log(
                device,
                &format!("{msg}\nNo keys — not ripping. {advice}"),
            );
            update_state_with(device, |s| {
                s.status = "error".to_string();
                s.last_error = error;
            });
            unregister_halt(device);
            return;
        }
    }

    // Probe for speed — only needed for rip, not scan
    if !session.probed {
        crate::server::log::device_log(device, "Probing disc speed...");
        let _ = session.drive.probe_disc();
        session.probed = true;
    }

    // Detect the kernel-reported max batch size (fallback: 60 sectors).
    // Pre-fix this was hardcoded to 1, misleading the API's `current_batch`
    // display and making the mux phase read the ISO one sector at a time.
    let batch = libfreemkv::disc::detect_max_batch_sectors(device_path);
    let format = disc.content_format;

    let output_format = cfg_read.output_format.clone();

    // ISO output needs whole-disc-scoped abort accounting, but single-pass
    // streams only the selected title and never produces a whole-disc ISO.
    // Refuse the incoherent combination and point at multi-pass instead.
    if iso_output_needs_multipass(&output_format, cfg_read.max_retries) {
        crate::server::log::device_log(
            device,
            "ISO output requires multi-pass mode — single-pass streams only the \
             selected title and cannot capture a whole-disc image. Enable multi-pass \
             mode (Retry Passes > 0) to rip an ISO.",
        );
        update_state_with(device, |s| {
            s.status = "error".to_string();
            if s.last_error.is_empty() {
                s.last_error =
                    "ISO output requires multi-pass mode (enable Retry Passes).".to_string();
            }
        });
        unregister_halt(device);
        return;
    }

    let ext = output_extension_for(&output_format, &disc);

    // Same job the guards and begin_capture used; a rescan in between refuses.
    if staging_job_for_device(device).as_deref() != Some(job_id.as_str()) {
        update_state_with(device, |s| {
            s.status = "error".into();
            s.last_error =
                "The staging job changed before capture started; refresh and retry".into();
        });
        return;
    }
    let staging = cfg_read.staging_device_dir(&job_id);
    // Under an unmounted share the dir would be made on the container's own disk.
    if rip_held_for_staging(device, &cfg_read, operator) {
        unregister_halt(device);
        return;
    }
    let made = if crate::server::health::share_unmounted(std::path::Path::new(&staging)) {
        Err(std::io::Error::other("its network share is not mounted"))
    } else {
        create_job_dir(std::path::Path::new(&staging))
    };
    if let Err(e) = made {
        // Bail loudly instead of pressing on: a missing staging dir
        // makes the free-space preflight skip its check and the sweep
        // later dies with a confusing ENOENT/EACCES far from the cause.
        crate::server::log::device_log(
            device,
            &format!("Cannot create staging dir {staging}: {e}"),
        );
        update_state_with(device, |s| {
            s.status = "error".to_string();
            if s.last_error.is_empty() {
                s.last_error = format!("cannot create staging dir: {e}");
            }
        });
        unregister_halt(device);
        return;
    }
    // FILE names, NOT the dir basename — plain sanitize(display_name), no
    // `_2` disc suffix (the dir already separates discs). delete_partial_output
    // and the mover's TV/fallback delivery both key off this exact form.
    let filename = staged_output_name(&display_name, ext);
    let output_path = format!("{}/{}", staging, filename);
    // Intermediate-ISO + mapfile paths for multipass, derived once here
    // (previously rebuilt at ~5 scattered sites). Plain title, no disc
    // suffix — same reasoning as `filename` above.
    let iso_filename = format!(
        "{}.iso",
        crate::server::util::sanitize_path_compact(&display_name)
    );
    let existing_capture = resume::find_iso_and_mapfile(std::path::Path::new(&staging));
    let (iso_path_str, mapfile_path_str) = existing_capture
        .map(|(iso, map)| {
            (
                iso.to_string_lossy().into_owned(),
                map.to_string_lossy().into_owned(),
            )
        })
        .unwrap_or_else(|| {
            let iso = format!("{staging}/{iso_filename}");
            (iso.clone(), format!("{iso}.mapfile"))
        });
    let iso_filename = std::path::Path::new(&iso_path_str)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let mut capture_plan = capture_plan(&cfg_read, &disc.titles, &request, &filename);
    let mut superseded = Vec::new();
    // One Sweeping write governs the sweep+patch window (begin_capture already
    // stamped the identity); without it a crash mid-sweep leaves the dir ungoverned.
    if let Err(e) = staging::start_sweep(std::path::Path::new(&staging), |s| {
        staging::stamp_capture_label(s, &disc_name);
        s.output_format = Some(output_format.clone());
        superseded = staging::stamp_capture_plan(s, capture_plan.as_ref().map(|p| &p.outputs));
        s.origin_device = device.to_string();
        s.title = display_name.clone();
        s.tmdb_confident = tmdb_confident;
        s.year = tmdb_year;
        s.stamp_resolved(&request.media);
        s.tmdb_id = tmdb_id;
        s.tmdb_poster = tmdb_poster.clone();
        s.tmdb_overview = tmdb_overview.clone();
        s.max_retries = cfg_read.max_retries;
        if uses_multipass(cfg_read.max_retries) {
            s.iso_path = iso_path_str.clone();
            s.mapfile_path = mapfile_path_str.clone();
        }
    }) {
        update_state_with(device, |s| {
            s.status = "error".into();
            s.last_error = e.to_string();
        });
        return;
    }
    if let Some(Ok(outputs)) = capture_plan.as_ref().map(|p| &p.outputs) {
        card_plan::publish(
            &job_id,
            (&disc.titles, &disc_name, request.pick.as_deref()),
            &filename,
            std::path::Path::new(&mapfile_path_str),
            outputs,
            card_plan::Correction {
                cfg: cfg_read.clone(),
                revision: card_revision,
                media: request.media.clone(),
            },
        );
        // A correction can commit before the cache entry exists. Its handler
        // publishes STATE before enqueueing, so reconciling after publication
        // closes that gap without holding STATE while entering the card cache.
        card_plan::reconcile(&cfg_read, device, &job_id);
    }
    let keep: Vec<String> = match capture_plan.as_ref().map(|p| &p.outputs) {
        Some(Ok(plan)) => plan.iter().map(|o| o.filename.clone()).collect(),
        _ => vec![filename.clone()],
    };
    let map_leaf = std::path::Path::new(&mapfile_path_str)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let sources = [iso_filename.as_str(), map_leaf.as_str()];
    for stale in
        staging::superseded_partials(std::path::Path::new(&staging), &superseded, &keep, &sources)
    {
        if let Err(e) = std::fs::remove_file(&stale) {
            crate::server::log::device_log(
                device,
                &format!("superseded output {} was not removed: {e}", stale.display()),
            );
        }
    }
    let dest_url = destination_url(&output_format, &cfg_read.network_target, &output_path);

    // The file this rip delivers: an ISO output's deliverable is the image itself.
    let delivered_file = delivered_file_name(&output_format, &filename, &iso_filename).to_string();
    crate::server::log::device_log(
        device,
        &format!("Ripping {} to {}", display_name, delivered_file),
    );
    // A single-pass rip logs the server plan with the title it muxes; multipass logs below.
    if !uses_multipass(cfg_read.max_retries) {
        crate::server::log::device_log(
            device,
            &plan_line(&single_pass_plan(
                &cfg_read,
                device_path,
                &dest_url,
                main_idx,
            )),
        );
    }

    update_state(
        device,
        RipState {
            device: device.to_string(),
            status: "ripping".to_string(),
            disc_present: true,
            disc_name: display_name.clone(),
            // Set explicitly rather than relying on `update_state`'s carry —
            // an operator title override changes `disc_name` mid-flight, which
            // (correctly) suppresses the carry, and the label must survive it.
            disc_label: disc_name.clone(),
            disc_format: disc_format.clone(),
            output_file: delivered_file.clone(),
            tmdb_title: tmdb_title.clone(),
            tmdb_year,
            tmdb_media_type: tmdb.as_ref().map(|t| t.media_type),
            tmdb_poster: tmdb_poster.clone(),
            tmdb_overview: tmdb_overview.clone(),
            duration: duration.clone(),
            codecs: codecs.clone(),
            ..Default::default()
        },
    );

    // Per-title bitrate for lost-video-time display: the engine's one conversion.
    let title_bytes_per_sec: f64 = freemkv_engine::title_bytes_per_sec(&title);

    // Shared state read by event callbacks and the rip loop (copies atomics
    // into RipState every ~1s). The watchdog timestamp updates on ANY sector
    // event, not just frame writes, so skipped sectors aren't seen as stalled.
    let wd_last_frame = Arc::new(AtomicU64::new(crate::server::util::epoch_secs()));
    let latest_bytes_read = Arc::new(AtomicU64::new(0));
    let rip_last_lba = Arc::new(AtomicU64::new(0));
    let rip_current_batch = Arc::new(AtomicU16::new(batch));

    // Wire the drive's halt-flag into the per-device Halt token, swapping
    // the top-of-function placeholder for one viewing the same AtomicBool
    // the drive's recovery loops poll — so cancel() reaches libfreemkv too.
    let drive_halt_arc = session.drive.halt_flag();
    let halt_token = libfreemkv::Halt::from_arc(drive_halt_arc.clone());
    // Carry a Stop that landed on the OLD placeholder token during this
    // window, else the first click would cancel a token nobody reads again.
    // Check+insert+carry happens under one HALTS-lock acquisition (TOCTOU).
    swap_halt_carrying_cancel(device, halt_token.clone());
    // The drive's raw halt flag, read directly by the Stop checks below.
    let halt = drive_halt_arc;

    // Re-read under a poison-recovering lock, like every other cfg read in this file.
    let transport_recovery_delay_secs = cfg
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .transport_recovery_delay_secs;

    // The user-stop halt — the existing flag; the passes observe it through the engine.
    let user_halt = halt.clone();

    // Multi-pass (max_retries > 0) goes through an ISO intermediate before
    // mux; single-pass streams disc→MKV directly. Lifted out of the
    // multipass branch so the outer-scope mux loop can reference it.
    let total_passes: u8 = plan_passes(cfg_read.max_retries).total_passes;
    // Captured from the multipass branch so the mux call site can pass it
    // into MuxInputs for total-progress weighting; stays 0 in single-pass.
    let mut bytes_unreadable_at_mux: u64 = 0;
    // Damage snapshot from the final sweep/patch pass, carried forward into
    // every mux-phase push_state call so /api/state damage fields don't
    // zero out the moment mux starts. Defaults (all-zero) for direct mode.
    let mut sweep_damage_snapshot = mux::SweepDamageSnapshot::default();
    // In-title loss from the abort gate, hoisted so the final status=done
    // update reuses it instead of recomputing from whole-disc bytes_unreadable
    // (which inflates the card when out-of-title menus are scratched).
    let mut main_lost_ms = 0.0f64;
    let mut blank_notice = String::new();

    // FMTS CaptureOnly deferral: set when the rip's set lacks the forensic keys with
    // capture-without-keys on. Muxing now would emit garbage — defer and preserve the ISO.
    let mut defer_forensic_mux = false;

    // FMTS forensic keys came with the rip's up-front set (KU §5): the gate decides from it
    // before the sweep, instead of after an hour-long one. A multipass rip whose set left
    // them Pending proceeds: its image asks for them once at the mux (KU §5.4).
    if disc.format == libfreemkv::DiscFormat::Fmts && key_scope != libfreemkv::keys::KeyScope::None
    {
        let gate = fmts_gate_decision(!fmts_missing, captures_without_keys(&cfg_read));
        // Pure side-effect routing (unit-tested via `fmts_gate_plan`): CaptureOnly sets
        // the deferred-mux flag; Skip quarantines the staging dir. Driving both from the
        // plan keeps the gate's behavior mutation-verifiable.
        let plan = fmts_gate_plan(gate, std::path::Path::new(&iso_path_str).exists());
        defer_forensic_mux = plan.defer_forensic_mux;
        match gate {
            FmtsGate::Proceed => {
                crate::server::log::device_log(
                    device,
                    "FMTS: forensic keys resolved up front with the rip's key set.",
                );
            }
            FmtsGate::CaptureOnly => {
                // `defer_forensic_mux` is now set, so the mux-skip below (or
                // resume_remux's re-defer) arranges the deferral this log
                // promises — previously a no-op that muxed base-only garbage.
                crate::server::log::device_log(
                    device,
                    fmts_capture_only_log(uses_multipass(cfg_read.max_retries)),
                );
            }
            FmtsGate::Skip => {
                crate::server::log::device_log(
                    device,
                    "FMTS: forensic keys missing — not ripping. Enable \
                         \"capture without keys\" to save an ISO for later.",
                );
                // Clean up like every sibling early-failure exit (write
                // `.failed` + clear restart count) instead of leaving an
                // orphaned dir. Driven by plan.quarantine (unit-tested).
                if plan.quarantine {
                    let staging_disc_path = std::path::Path::new(&staging);
                    quarantine_or_log(
                        device,
                        staging_disc_path,
                        "FMTS forensic keys missing — not ripping.",
                    );
                    staging::clear_restart_count(staging_disc_path);
                }
                update_state_with(device, |s| {
                    s.status = "error".to_string();
                    s.last_error = "FMTS forensic keys missing — not ripping.".to_string();
                });
                unregister_halt(device);
                return;
            }
        }
    }

    // An ISO deliverable is decrypted in place by the passes, like the CLI's and GUI's.
    let iso_decrypts = output_is_iso_image(&cfg_read.output_format);
    // The bytes the sweep reads (its staged scope, else the whole disc): the total-progress
    // scale the mux phase continues on.
    let mut bytes_swept_total = disc.capacity_bytes;
    let mux_source = if uses_multipass(cfg_read.max_retries) {
        let iso_path = std::path::Path::new(&iso_path_str);
        let bytes_total_disc = (session.drive.read_capacity().unwrap_or(0) as u64) * 2048;

        // Pre-flight: require enough free space for the remaining ISO data and
        // the planned mux outputs, else a too-small disk ENOSPCs mid-rip.
        // AUTORIP_SKIP_DISKCHECK=1 bypasses this for diagnostics only.
        let skip_diskcheck =
            skip_diskcheck_value(std::env::var("AUTORIP_SKIP_DISKCHECK").ok().as_deref());
        if bytes_total_disc == 0 && !skip_diskcheck {
            // read_capacity() returned 0/unknown, so the image size is
            // uncomputable; tell the operator why the check didn't run.
            crate::server::log::device_log(
                device,
                "disk-space preflight skipped: drive reported unknown capacity (read_capacity=0); \
                 a too-small staging volume will ENOSPC mid-rip",
            );
        }
        if bytes_total_disc > 0 && !skip_diskcheck {
            let remaining_iso_bytes = if resume_sweep {
                resume_remaining_iso_bytes(
                    std::path::Path::new(&mapfile_path_str),
                    iso_path,
                    bytes_total_disc,
                )
            } else {
                None
            };
            let title_output_bytes =
                mux_output_reserve_bytes(&disc.titles, &cfg_read, &request, title.size_bytes);
            let required = disk_space_required_bytes(
                bytes_total_disc,
                title_output_bytes,
                remaining_iso_bytes,
            );
            if let Some(avail) = staging_free_bytes(&staging) {
                if avail < required {
                    let msg = disk_space_preflight_message(required, &staging, avail);
                    crate::server::log::device_log(device, &msg);
                    update_state_with(device, |s| {
                        s.status = "error".to_string();
                        s.last_error = msg.clone();
                    });
                    unregister_halt(device);
                    drop_session(device);
                    return;
                }
            } else {
                // statvfs failed (missing path / unmounted volume / non-POSIX
                // fs), so free space can't be computed; tell the operator why
                // rather than silently skipping. Mirrors the unknown-capacity branch.
                crate::server::log::device_log(
                    device,
                    &format!(
                        "disk-space preflight skipped: could not read free space at {} \
                         (path missing or volume not mounted?); a too-small or unmounted \
                         staging volume will ENOSPC mid-rip",
                        staging,
                    ),
                );
            }
        }

        // An MKV rip that discards its ISO after the mux sweeps only what the mux reads; an
        // ISO deliverable or a kept ISO sweeps the whole disc.
        let staged = staged_titles(&disc.titles, &cfg_read, &request, main_idx);
        let staging_scope = match sweep_scope(&cfg_read, &disc, &mut session.drive, &staged) {
            Ok(scope) => scope,
            Err(libfreemkv::Error::Halted) => {
                crate::server::log::device_log(
                    device,
                    "Rip stopped by user before the sweep — nothing read yet.",
                );
                unregister_halt(device);
                return;
            }
            Err(e) => {
                // Today's whole-disc sweep is always a safe staging image for the mux.
                crate::server::log::device_log(
                    device,
                    &format!(
                        "Could not map the muxed titles' sectors ({e}) — sweeping the whole disc."
                    ),
                );
                None
            }
        };
        let bytes_sweep = staging_scope
            .as_deref()
            .map_or(bytes_total_disc, scope_bytes);
        if staging_scope.is_some() {
            crate::server::log::device_log(
                device,
                &format!(
                    "Keep ISO is off: sweeping only the disc structure and the {} muxed {} \
                     — {:.1} GiB of {:.1} GiB.",
                    staged.len(),
                    crate::strings::plural(staged.len(), "title", "titles"),
                    bytes_sweep as f64 / BYTES_PER_GIB,
                    bytes_total_disc as f64 / BYTES_PER_GIB,
                ),
            );
            bytes_swept_total = bytes_sweep;
        }

        // Shared pass context + title reference for progress callbacks.
        let pass_ctx = PassContext {
            device: device.to_string(),
            display_name: display_name.clone(),
            disc_format: disc_format.clone(),
            tmdb_title: tmdb_title.clone(),
            tmdb_year,
            tmdb_poster: tmdb_poster.clone(),
            tmdb_overview: tmdb_overview.clone(),
            tmdb_media_type: tmdb.as_ref().map(|t| t.media_type),
            duration: duration.clone(),
            codecs: codecs.clone(),
            filename: delivered_file.clone(),
            batch,
            bytes_total_disc,
            bytes_sweep,
            max_retries: cfg_read.max_retries,
        };
        let title_for_progress = title.clone();
        let bps_progress = title_bytes_per_sec;

        // The engine's recovery over the held drive (shared with the CLI and app); `passes`
        // re-opens the drive and spin-cycles it. An ISO output decrypts; a staged image stays
        // raw for the mux, the rip's set stamping its identity.
        let mapfile_path = std::path::PathBuf::from(&mapfile_path_str);
        let pass_sink = passes::ServerPassSink::new(
            &pass_ctx,
            &title_for_progress,
            bps_progress,
            total_passes,
            output_is_iso_image(&cfg_read.output_format),
            &mapfile_path,
            user_halt.clone(),
        );
        let scan_opts = || scan_opts_for(&cfg_read);
        let setup =
            passes::DriveSetup::of(&disc, &session.drive, &scan_opts, pass_sink.lost.clone());
        let mut host = passes::ServerPassHost {
            device,
            device_path,
            session: &mut session,
            halt: halt.clone(),
            user_halt: user_halt.clone(),
            delay_secs: transport_recovery_delay_secs,
            attempt: 0,
            gave_up: false,
            halted: false,
            setup,
        };
        let plan = freemkv_engine::Plan {
            source: format!("disc://{device_path}"),
            dest: format!("iso://{iso_path_str}"),
            titles: freemkv_engine::Selection::Titles(recovery_titles(
                &disc.titles,
                &cfg_read,
                &request,
                main_idx,
            )),
            raw: !iso_decrypts,
            multipass: true,
            ..freemkv_engine::Plan::default()
        };
        crate::server::log::device_log(device, &plan_line(&plan));
        let with = freemkv_engine::RunWith {
            keys: rip_keys.as_ref().ok().cloned(),
            held: Some(freemkv_engine::Held::Host {
                disc: &disc,
                host: &mut host,
            }),
            // The server's recovery policy (autorip 1.7.7): bridge crashes re-sweep, a failed
            // patch pass keeps what was read, a wedged pass counts like any other.
            passes: Some(freemkv_engine::MultipassOpts {
                max_passes: u32::from(cfg_read.max_retries),
                abort_on_lost_secs: cfg_read.abort_on_lost_secs,
                is_iso_output: output_is_iso_image(&cfg_read.output_format),
                max_sweep_attempts: passes::MAX_PASS1_ATTEMPTS,
                resume_sweep: Some(resume_sweep),
                on_patch_failure: freemkv_engine::OnPatchFailure::Finish,
                after_wedge: freemkv_engine::AfterWedge::Continue,
            }),
            // The staged scope (None: the whole disc); its mapfile records it.
            scope: staging_scope.as_deref(),
            // The staged ISO carries no artifact lock: staging markers govern it.
            locked: true,
            halt: Some(halt_token.clone()),
            ..freemkv_engine::RunWith::default()
        };
        let recovered = freemkv_engine::run_with(&plan, with, &pass_sink);
        let (attempt, gave_up, halted_in_recovery) = (host.attempt, host.gave_up, host.halted);
        let (result, names) = match recovered {
            Ok(freemkv_engine::Report::Image {
                recovery: Some(r),
                names,
                ..
            }) => (r, names),
            Ok(_) => {
                tracing::error!(device = %device, "recovery returned no pass verdict");
                let msg = "Internal error: recovery returned no pass verdict";
                crate::server::log::device_log(device, msg);
                update_state_with(device, |s| {
                    s.status = "error".to_string();
                    s.last_error = msg.to_string();
                });
                unregister_halt(device);
                return;
            }
            // A Stop during a transport recovery was already logged.
            Err(_) if halted_in_recovery => return,
            Err(e) if halt.load(Ordering::Relaxed) => {
                crate::server::log::device_log(device, &format!("Pass 1 cancelled (halt): {e}"));
                // `_halt_guard` unregisters this device's Halt token on drop (i.e. on this
                // `return`); no explicit call needed.
                return;
            }
            Err(e) if !gave_up => {
                crate::server::log::device_log(device, &format!("Pass 1 failed: {e}"));
                let user_msg = pass1_last_error(&e);
                update_state(
                    device,
                    RipState {
                        device: device.to_string(),
                        status: "error".to_string(),
                        disc_present: true,
                        last_error: user_msg,
                        disc_name: display_name.clone(),
                        disc_format: disc_format.clone(),
                        tmdb_title: tmdb_title.clone(),
                        tmdb_year,
                        tmdb_poster: tmdb_poster.clone(),
                        tmdb_overview: tmdb_overview.clone(),
                        duration: duration.clone(),
                        codecs: codecs.clone(),
                        ..Default::default()
                    },
                );
                unregister_halt(device);
                return;
            }
            Err(e) => {
                // All attempts exhausted or unrecoverable.

                // Determine which recovery strategy failed and why
                let failure_reason = if attempt >= passes::MAX_PASS1_ATTEMPTS {
                    "transport_failure_recovery_exhausted".to_string()
                } else {
                    "unrecoverable_error".to_string()
                };

                crate::server::log::device_log(
                    device,
                    &format!(
                        "Pass 1: recovery failed at attempt {}/{}, strategy={}",
                        // `attempt` is already 1-based (incremented at the top
                        // of the loop), so print it directly — `attempt + 1`
                        // overcounted, yielding e.g. "12/10" at exhaustion.
                        attempt.min(passes::MAX_PASS1_ATTEMPTS),
                        passes::MAX_PASS1_ATTEMPTS,
                        failure_reason
                    ),
                );

                // format_pass_error turns sense data into an actionable
                // message (e.g. "power-cycle the drive"); fall back to plain
                // text only if no error was captured.
                let user_msg = pass1_last_error(&e);

                update_state(
                    device,
                    RipState {
                        device: device.to_string(),
                        status: "error".to_string(),
                        disc_present: true,
                        last_error: user_msg,
                        disc_name: display_name.clone(),
                        disc_format: disc_format.clone(),
                        tmdb_title: tmdb_title.clone(),
                        tmdb_year,
                        tmdb_poster: tmdb_poster.clone(),
                        tmdb_overview: tmdb_overview.clone(),
                        duration: duration.clone(),
                        codecs: codecs.clone(),
                        ..Default::default()
                    },
                );

                // Log recovery guidance for user action based on failure type
                if failure_reason == "transport_failure_recovery_exhausted" {
                    crate::server::log::device_log(
                        device,
                        &format!(
                            "RECOVERY_GUIDANCE: Transport failure recovery exhausted after {} attempts. Check logs for specific error category (SCSI_ERROR, DEVICE_ERROR). If ILLEGAL REQUEST errors present, drive firmware wedged — eject disc and power-cycle USB drive before retrying.",
                            passes::MAX_PASS1_ATTEMPTS
                        ),
                    );

                    crate::server::log::device_log(
                        device,
                        &format!(
                            "NEXT_STEPS: 1) Check /api/logs/{device} for STRATEGY_FAILURE entries. 2) Identify which phase failed (Drive::open/wait_ready/init). 3) If firmware wedged, power-cycle the drive and retry.",
                        ),
                    );
                } else {
                    crate::server::log::device_log(
                        device,
                        "RECOVERY_GUIDANCE: Unrecoverable error occurred before transport failure recovery could complete. Check logs for first ERROR entry to identify root cause.",
                    );
                }

                unregister_halt(device);
                return;
            }
        };
        let bytes_unreadable = result.unreadable_bytes;

        // End-of-recovery promotion (multi-pass only) ran in the engine; a user STOP skips it
        // so un-retried ranges stay resumable.
        if result.halted || user_halt.load(Ordering::Relaxed) {
            crate::server::log::device_log(
                device,
                "Rip stopped by user — preserving partial sweep for resume.",
            );
            unregister_halt(device);
            return;
        }

        if uses_multipass(cfg_read.max_retries) {
            // The engine's one loss verdict.
            main_lost_ms = result.main_lost_ms;
            let blank = blank_packs(std::path::Path::new(&mapfile_path_str));
            update_state_with(device, |s| {
                s.errors = s.errors.saturating_add(blank.sectors);
                s.notice.clone_from(&blank.notice);
            });
            blank_notice = blank.notice;

            // ISO output is whole-disc and must be byte-complete: the per-title
            // tolerance is ignored (forced to 0). MKV/M2TS use the configured value.
            let effective_abort =
                effective_abort_secs(&cfg_read.output_format, cfg_read.abort_on_lost_secs);
            if result.aborted_for_loss {
                let reason = format!(
                    "aborted: {}",
                    sweep_loss_text(
                        output_is_iso_image(&cfg_read.output_format),
                        result.lost_bytes,
                        main_lost_ms,
                        effective_abort,
                    )
                );
                crate::server::log::device_log(
                    device,
                    &format!("STRATEGY_FAILURE: abort_check FAILED — {reason}. {blank_notice}"),
                );

                crate::server::log::device_log(
                    device,
                    &if output_is_iso_image(&cfg_read.output_format) {
                        "RECOVERY_GUIDANCE: ISO output is a whole-disc image and requires 100% — abort_on_lost_secs does not apply (it is a MUXED-output setting, ignored for ISO). The loss is unrecoverable media: clean or replace the disc, or choose MKV output to tolerate non-title damage.".to_string()
                    } else if effective_abort == 0 {
                        "RECOVERY_GUIDANCE: abort_on_lost_secs=0 requires a perfect rip — ANY unrecoverable loss in the main movie aborts here. To let a rip complete despite some loss, RAISE abort_on_lost_secs to the number of seconds of main-movie loss you can tolerate (e.g. 5 or 30).".to_string()
                    } else {
                        format!(
                            "RECOVERY_GUIDANCE: abort_on_lost_secs={}s limit exceeded — raise abort_on_lost_secs further or accept the loss after disc recovery.",
                            effective_abort
                        )
                    },
                );
                let notice = iso_names_notice(device, names.as_ref());
                update_state_with(device, |s| {
                    s.status = "error".to_string();
                    // Surface the Accept-damage off-ramp: the complete ISO is on
                    // disk as a resumable `.aborted-loss`, so the operator can
                    // deliver it as-is instead of re-ripping.
                    s.loss_aborted = true;
                    if s.last_error.is_empty() {
                        s.last_error = reason.clone();
                    }
                    if !notice.is_empty() {
                        s.last_error = format!("{} {notice}", s.last_error);
                    }
                });
                // Record the abort as RESUMABLE `.aborted-loss`, not `.failed`:
                // deterministic media damage a plain re-rip won't fix.
                record_rip_loss_abort(device, std::path::Path::new(&staging), &reason);
                unregister_halt(device);
                return; // Skip mux entirely
            }

            crate::server::log::device_log(
                device,
                &recovery_line(
                    result.complete,
                    main_lost_ms,
                    effective_abort,
                    &blank_notice,
                ),
            );
        }

        // Mux gating: skip mux + return cleanly if user pressed stop.
        if user_halt.load(Ordering::Relaxed) {
            crate::server::log::device_log(device, "Rip cancelled — skipping mux.");
            unregister_halt(device);
            return;
        }
        // Passes are bounded only by stall watchdogs (per-pass cap removed).
        // ISO output: skip the title mux, hand over `<name>.iso` directly.
        if output_is_iso_image(&cfg_read.output_format) {
            let iso_path = std::path::Path::new(&iso_path_str);
            // Durability gate mirroring the MKV path: a crash must not leave a
            // `.done` pointing at a page-cache-only ISO. If fsync fails, withhold
            // the markers and preserve staging for retry.
            if !staging::durability_gate_passes(false, || staging::fsync_output_file(iso_path)) {
                abort_post_mux_preserving_staging(
                    device,
                    "Durability gate failed: could not fsync ISO image to stable storage; \
                     withholding .done/.completed and preserving staging for retry",
                    "ISO image not durable (fsync failed); rip preserved for retry",
                );
                unregister_halt(device);
                return;
            }
            let staging_path = std::path::Path::new(&staging);
            // Confident match → `state: Done`; otherwise `state: Review`. One
            // `state.json` transition carries mover metadata + the ISO output,
            // plus TV metadata so the mover can fold it under `Show (Year)/Season NN/`.
            let marker_name = staging::handoff_label(title_confident);
            let iso_leaf = iso_filename.clone();
            if let Err(e) = staging::mark_handoff(staging_path, title_confident, |s| {
                s.title = display_name.clone();
                s.disc_name = disc_name.clone();
                s.disc_format = disc_format.clone();
                s.year = tmdb_year;
                s.tmdb_id = tmdb_id;
                s.tmdb_poster = tmdb_poster.clone();
                s.tmdb_overview = tmdb_overview.clone();
                s.stamp_resolved(&request.media);
                s.outputs = vec![staging::Output {
                    filename: iso_leaf,
                    ..Default::default()
                }];
            }) {
                abort_post_mux_preserving_staging(
                    device,
                    &format!(
                        "{marker_name} state write failed ({e}); ISO is staged but the mover cannot pick it up"
                    ),
                    &format!("{marker_name} state write failed: {e}"),
                );
                unregister_halt(device);
                return;
            }
            staging::write_completed_marker(staging_path);
            staging::clear_restart_count(staging_path);
            crate::server::log::device_log(
                device,
                &format!("ISO output complete — disc image staged as {iso_filename}"),
            );
            let notice = iso_names_notice(device, names.as_ref());
            update_state_with(device, |s| {
                s.status = "done".to_string();
                s.output_file = iso_filename.clone();
                s.notice = format!("{notice} {}", s.notice).trim().to_string();
            });
            // Rip stage done (ISO delivery — no mux stage follows; the ISO is
            // the deliverable and the mover fires move_complete later). Fire
            // the drive-free hook at the eject decision point.
            fire_rip_complete_webhook(
                &cfg_read,
                device,
                &display_name,
                &disc_format,
                &tmdb_poster,
                tmdb_year,
                &duration,
                &codecs,
                &iso_path_str,
            );
            if should_auto_eject(cfg_read.auto_eject, device) {
                if let Some(h) = device_halt(device) {
                    h.cancel();
                }
                drop(session);
                let _ = eject_drive(device_path);
            } else {
                drop(session);
                unregister_halt(device);
            }
            return;
        }

        // v0.25.3 parallel pipeline hand-off: write `.ripped` so the muxer worker
        // picks up staging; mux/post-mux now runs in `remux_from_ripped_marker`.
        // Snapshot post-promotion damage into the marker for resume to restore.
        let marker_damage = sweep_damage_from_state(device);
        let marker = crate::server::muxer::RippedMarker {
            schema_version: crate::server::muxer::RIPPED_MARKER_SCHEMA,
            iso_path: iso_path_str.clone(),
            mapfile_path: mapfile_path_str.clone(),
            display_name: display_name.clone(),
            disc_format: disc_format.clone(),
            mkv_filename: filename.clone(),
            tmdb_title: tmdb_title.clone(),
            tmdb_year,
            tmdb_poster: tmdb_poster.clone(),
            tmdb_overview: tmdb_overview.clone(),
            // The resolved kind (a label-only TV disc is TV), which the resume hand-off files.
            tmdb_media_type: request.media.kind.unwrap_or(tmdb_media_type),
            max_retries: cfg_read.max_retries,
            abort_on_lost_secs: cfg_read.abort_on_lost_secs as u32,
            rip_elapsed_secs: 0.0, // mux worker re-derives elapsed from its own start
            rip_errors: 0,
            rip_lost_video_secs: main_lost_ms / MILLIS_PER_SEC,
            rip_last_sector: rip_last_lba.load(Ordering::Relaxed),
            origin_device: device.to_string(),
            sweep_errors: marker_damage.as_ref().map(|d| d.errors).unwrap_or(0),
            sweep_total_lost_ms: marker_damage
                .as_ref()
                .map(|d| d.total_lost_ms)
                .unwrap_or(0.0),
            sweep_main_lost_ms: marker_damage
                .as_ref()
                .map(|d| d.main_lost_ms)
                .unwrap_or(0.0),
            sweep_num_bad_ranges: marker_damage
                .as_ref()
                .map(|d| d.num_bad_ranges)
                .unwrap_or(0),
            sweep_largest_gap_ms: marker_damage
                .as_ref()
                .map(|d| d.largest_gap_ms)
                .unwrap_or(0.0),
            // Carry the fresh-rip confidence verdict (folds in the operator
            // override) so resume_remux doesn't second-guess a deliberate pick.
            title_confident,
        };
        // TV-routing metadata `RippedMarker` doesn't carry, plus the deliverable PLAN
        // (`outputs[]`), so it propagates through mux/resume into the mover.
        let replan = || {
            plan_with_season(
                &disc.titles,
                &cfg_read,
                &request,
                &filename,
                crate::server::tmdb::season_episodes,
            )
        };
        let planned = match capture_plan.take() {
            Some(start) => handoff_plan(start, replan),
            None => replan().outputs,
        };
        let plan = match planned {
            Ok(plan) => plan,
            Err(error) => {
                hold_failed_plan(
                    device,
                    std::path::Path::new(&staging),
                    (&iso_path_str, &mapfile_path_str),
                    rip_keys.as_ref().ok(),
                    &error,
                );
                return;
            }
        };
        let staging_path = std::path::Path::new(&staging);
        let inline_fallback = inline_mux_delivers(&plan);
        let handed = hand_off_or_keep(device, inline_fallback, || {
            hand_off_to_mux_worker(staging_path, &marker, rip_keys.as_ref().ok(), |s| {
                s.tmdb_id = tmdb_id;
                s.episode_start = episode_start;
                s.disc_name = disc_name.clone();
                s.stamp_resolved(&request.media);
                s.outputs = plan;
            })
        });
        if handed == HandOff::Kept {
            unregister_halt(device);
            return;
        }
        if handed == HandOff::Handed {
            crate::server::log::device_log(
                device,
                "Sweep + patch complete; handed off to mux worker via .ripped marker.",
            );
            // Status: "done" — the DISC READ is complete; mux is a SEPARATE phase
            // tracked via the synthetic `_mux` device, which can never revert
            // this tile back to "ripping" (previously it did). Carry damage fields too.
            let row = handoff_done_row(
                device,
                RipState {
                    device: device.to_string(),
                    output_file: filename.clone(),
                    disc_present: true,
                    disc_name: display_name.clone(),
                    disc_format: disc_format.clone(),
                    tmdb_title: tmdb_title.clone(),
                    tmdb_year,
                    tmdb_poster: tmdb_poster.clone(),
                    tmdb_overview: tmdb_overview.clone(),
                    duration: duration.clone(),
                    codecs: codecs.clone(),
                    notice: blank_notice,
                    ..Default::default()
                },
            );
            update_state(device, row);
            // Rip stage done: the ISO is staged and the drive is now free.
            // Fire the drive-free hook here, at the eject decision point,
            // BEFORE the separate mux worker later fires mux_complete.
            fire_rip_complete_webhook(
                &cfg_read,
                device,
                &display_name,
                &disc_format,
                &tmdb_poster,
                tmdb_year,
                &duration,
                &codecs,
                &iso_path_str,
            );
            if should_auto_eject(cfg_read.auto_eject, device) {
                // eject_drive handles drain + drop_session + unregister_halt
                // internally. Cancel the halt first so any in-flight work
                // exits cleanly before the eject SCSI command issues.
                if let Some(h) = device_halt(device) {
                    h.cancel();
                }
                drop(session);
                let _ = eject_drive(device_path);
            } else {
                drop(session);
                unregister_halt(device);
            }
            return;
        }

        // Fallback inline-mux path (only reached if the marker write
        // above failed). Closes drive, opens ISO, runs mux as before.
        crate::server::log::device_log(device, "Drive released; muxing ISO → MKV.");
        // Rip stage done even on the fallback path: the drive is released here,
        // before the inline mux runs, so fire the drive-free hook now (the
        // inline mux fires mux_complete when the .mkv is written, below).
        fire_rip_complete_webhook(
            &cfg_read,
            device,
            &display_name,
            &disc_format,
            &tmdb_poster,
            tmdb_year,
            &duration,
            &codecs,
            &iso_path_str,
        );
        drop(session);

        // Capture bytes_unreadable for the mux call site (outside this branch),
        // used to size the total-progress denominator once retries are done.
        bytes_unreadable_at_mux = bytes_unreadable;

        // Entering mux phase — push final mapfile state so the UI keeps the
        // bad-range list visible through mux and into the "done" view. The lib
        // builds the snapshot from the mapfile (autorip never parses it).
        let mux_state = std::sync::Mutex::new(PassProgressState::new());
        if let Some(snap) = freemkv_engine::progress_snapshot_from_mapfile(
            std::path::Path::new(&mapfile_path_str),
            Some(&title_for_progress),
            libfreemkv::progress::PassKind::Mux,
            pass_ctx.bytes_total_disc,
        ) {
            push_pass_state(
                &pass_ctx,
                &snap,
                bps_progress,
                total_passes,
                total_passes,
                &mux_state,
            );
        }
        // Snapshot the damage fields just written to STATE so mux carries them
        // forward each tick; without it, push_state's Default would zero them.
        sweep_damage_snapshot = sweep_damage_from_state(device).unwrap_or_default();
        MuxSource::StagedImage
    } else {
        MuxSource::Drive(Box::new(session.drive))
    };

    // Keyless-capture mux-skip: keys are missing, so muxing now would write
    // garbage — SKIP mux and PRESERVE staging for a deferred mux. Multipass
    // normally already returned via `.ripped`; single-pass has no ISO to defer to.
    if keys_missing || defer_forensic_mux {
        let msg = &keyless_msg;
        if uses_multipass(cfg_read.max_retries) {
            let (log_line, state_err) = if defer_forensic_mux {
                (
                    format!(
                        "Ripped to ISO — forensic keys unavailable, mux deferred. ISO + mapfile \
                         preserved in staging ({staging}); auto-resume will mux once keys are available."
                    ),
                    "Ripped to ISO — forensic keys unavailable, mux deferred.".to_string(),
                )
            } else {
                (
                    format!(
                        "Ripped to ISO — no keys, mux deferred. ISO + mapfile preserved in staging \
                         ({staging}); auto-resume will mux once keys are available. {msg}"
                    ),
                    format!("Ripped to ISO — no keys, mux deferred. {msg}"),
                )
            };
            crate::server::log::device_log(device, &log_line);
            update_state_with(device, |s| {
                s.status = "idle".to_string();
                s.last_error = state_err;
            });
        } else {
            let (log_line, state_err) = if defer_forensic_mux {
                (
                    "FMTS single-pass rip — forensic keys unavailable, cannot mux (no ISO captured). \
                     Enable multi-pass mode to capture a deferred-mux ISO."
                        .to_string(),
                    "Forensic keys unavailable — cannot mux. \
                     (multi-pass mode captures an ISO for deferred mux.)"
                        .to_string(),
                )
            } else {
                (
                    format!(
                        "Single-pass rip with no keys — cannot mux (no ISO captured). \
                         Enable multi-pass mode to capture a deferred-mux ISO. {msg}"
                    ),
                    format!(
                        "Cannot mux without keys. {msg} (multi-pass mode captures an ISO for deferred mux.)"
                    ),
                )
            };
            crate::server::log::device_log(device, &log_line);
            update_state_with(device, |s| {
                s.status = "error".to_string();
                s.last_error = state_err;
            });
        }
        unregister_halt(device);
        return;
    }

    // Debug log reader type for mux - confirms ISO vs drive source
    tracing::debug!(target: "mux", " mux using reader: {}", if uses_multipass(cfg_read.max_retries) { "ISO file (multipass)" } else { "physical drive" });

    // DiscStream gets the per-device `Halt` at construction; Stop interrupts `fill_extents` at
    // the next retry boundary (dense bad-sector regions).
    let mux_total_bytes = mux_progress_denominator(cfg_read.max_retries, total_bytes, &title);

    let _mux_span =
        tracing::span!(tracing::Level::TRACE, "rip_disc::run_mux", device=%device, total_bytes)
            .entered();
    let mux_input_errors = Arc::new(AtomicU32::new(0));
    let mux_inputs = mux::MuxInputs {
        device,
        display_name: display_name.clone(),
        disc_format: disc_format.clone(),
        tmdb_title: tmdb_title.clone(),
        tmdb_year,
        tmdb_poster: tmdb_poster.clone(),
        tmdb_overview: tmdb_overview.clone(),
        duration: duration.clone(),
        codecs: codecs.clone(),
        filename: filename.clone(),
        total_bytes: mux_total_bytes,
        title_bytes_per_sec,
        total_passes,
        bytes_total_disc: bytes_swept_total,
        max_retries: cfg_read.max_retries,
        bytes_unreadable_at_mux,
        dest_url: dest_url.clone(),
        batch,
        // Hand the mux watchdog the per-disc staging dir so its
        // hard-escalation path (5-minute stall → exit + Docker
        // restart) can bump `.restart_count` before exiting.
        staging_disc_dir: std::path::PathBuf::from(&staging),
        sweep_damage: sweep_damage_snapshot.clone(),
        default_audio_language: cfg_read.resolved_default_audio_language(),
    };
    let mux_atomics = mux::MuxAtomics {
        latest_bytes_read: latest_bytes_read.clone(),
        rip_last_lba: rip_last_lba.clone(),
        rip_current_batch: rip_current_batch.clone(),
        wd_last_frame: wd_last_frame.clone(),
        wd_bytes: Arc::new(AtomicU64::new(0)),
        input_errors: mux_input_errors,
    };

    let mux_outcome = match mux_source {
        MuxSource::StagedImage => {
            // Multipass: mux the staged ISO through the engine, keyed with what the
            // drive already resolved (FMTS forensic keys included) — no second lookup.
            let iso_path = std::path::Path::new(&iso_path_str);
            let staged_keys = match &rip_keys {
                Ok(set) => crate::server::keysource::StagedKeys::Rip(set.clone()),
                Err(_) => crate::server::keysource::StagedKeys::Resolve {
                    vid: disc
                        .aacs
                        .as_ref()
                        .map(|a| a.volume_id)
                        .filter(|v| *v != [0u8; 16]),
                },
            };
            let opened = crate::server::keysource::scan_staged(iso_path, &halt_token).and_then(
                |image_disc| {
                    let idx = image_title_index(&image_disc, &title)?;
                    crate::server::keysource::open_staged_image(
                        &cfg_read,
                        iso_path,
                        image_disc,
                        &[idx],
                        staged_keys,
                        Some(halt_token.clone()),
                    )
                    .map(|image| (image, idx))
                },
            );
            let (image, image_index) = match opened {
                Ok((image, index)) => {
                    crate::server::log::device_log(
                        device,
                        &format!(
                            "ISO opened successfully: {} sectors",
                            image.disc.capacity_sectors
                        ),
                    );
                    (image, index)
                }
                Err(libfreemkv::Error::Halted) => {
                    crate::server::log::device_log(
                        device,
                        "Rip stopped by user while keying the ISO — staging preserved for resume.",
                    );
                    unregister_halt(device);
                    return;
                }
                Err(e) if is_key_refusal(&e) => {
                    // Keys, not the image: keep the ISO for a resume, never `.failed`.
                    let msg = format_lib_error("Open ISO", &e);
                    crate::server::log::device_log(
                        device,
                        &format!("{msg}\nStaging preserved ({staging}) for a resume."),
                    );
                    update_state_with(device, |s| {
                        s.status = "error".to_string();
                        s.last_error = msg.clone();
                    });
                    unregister_halt(device);
                    return;
                }
                Err(e) => {
                    let msg = format_lib_error("Open ISO", &e);
                    crate::server::log::device_log(device, &msg);
                    // Cannot open the ISO for mux — this repeats every startup, so
                    // quarantine with `.failed` and let restart classify it terminal.
                    let staging_disc_path = std::path::Path::new(&staging);
                    quarantine_or_log(device, staging_disc_path, &msg);
                    staging::clear_restart_count(staging_disc_path);
                    update_state(
                        device,
                        RipState {
                            device: device.to_string(),
                            status: "failed".to_string(),
                            disc_present: true,
                            last_error: msg.clone(),
                            failure_reason: Some(msg),
                            disc_name: display_name,
                            disc_format,
                            tmdb_title,
                            tmdb_year,
                            tmdb_poster,
                            tmdb_overview,
                            duration,
                            codecs,
                            ..Default::default()
                        },
                    );
                    unregister_halt(device);
                    return;
                }
            };
            let iso_src = mux::IsoMuxSource {
                title_index: image_index,
                image: &image,
            };
            match mux::mux_iso(mux_inputs, iso_src, mux_atomics) {
                Ok(o) => o,
                Err(e) => {
                    // A Stop pressed during the CSS crack surfaces as `Error::Halted`
                    // — a user halt, not structural: preserve staging, no `.failed`.
                    if is_halt_error(&e) {
                        crate::server::log::device_log(
                            device,
                            "Rip stopped by user during mux setup — staging preserved for resume.",
                        );
                        unregister_halt(device);
                        return;
                    }
                    // A key refusal is not the image's fault: keep the ISO for a resume.
                    if io_key_refusal(&e).is_some() {
                        let msg =
                            format!("Mux refused for keys — staging preserved for a resume ({e}).");
                        crate::server::log::device_log(device, &msg);
                        update_state_with(device, |s| {
                            s.status = "error".to_string();
                            s.last_error = msg.clone();
                        });
                        unregister_halt(device);
                        return;
                    }
                    // A pipeline BUILD failure is structural and permanent — retries
                    // won't fix it. Quarantine with `.failed` (mirrors header-phase path below).
                    tracing::error!(target: "mux", device=%device, "image mux setup failed: {e}");
                    let msg = format!(
                        "Mux setup failed — the disc's title or stream layout could not be prepared for muxing. The source may be damaged or use an unsupported format ({e})."
                    );
                    crate::server::log::device_log(device, &msg);
                    let staging_disc_path = std::path::Path::new(&staging);
                    quarantine_or_log(device, staging_disc_path, &msg);
                    staging::clear_restart_count(staging_disc_path);
                    update_state_with(device, |s| {
                        s.status = "failed".to_string();
                        s.last_error = msg.clone();
                        s.failure_reason = Some(msg.clone());
                    });
                    unregister_halt(device);
                    return;
                }
            }
        }
        MuxSource::Drive(reader) => {
            // Drive single-pass path (STEP 4c-ii): live inline `DiscStream` via
            // `mux_stream`. Stays INLINE, not the prefetch highway, since
            // `fill_extents`' adaptive batch-retry only fires on the inline reader.
            let live_src = mux::LiveMuxSource {
                reader,
                title: libfreemkv::ScannedTitle {
                    title,
                    format,
                    disc_name: Some(
                        disc.meta_title
                            .clone()
                            .unwrap_or_else(|| disc.volume_id.clone()),
                    ),
                    volume_id: disc.volume_id.clone(),
                },
                keys: rip_keys.as_ref().ok().cloned(),
                skip_errors: skip_read_errors(&cfg_read.on_read_error),
            };
            match mux::mux_live(mux_inputs, live_src, mux_atomics) {
                Ok(o) => o,
                Err(e) => {
                    // Same classification as the multipass branch: a Stop pressed
                    // during the CSS crack surfaces as `Error::Halted` — a user
                    // halt, not structural: preserve staging, no `.failed`.
                    if is_halt_error(&e) {
                        crate::server::log::device_log(
                            device,
                            "Rip stopped by user during mux setup — staging preserved for resume.",
                        );
                        unregister_halt(device);
                        return;
                    }
                    // A build failure (or a scrambled-but-uncrackable CSS DVD →
                    // CssKeyMissing) is structural — retries won't fix it. Quarantine
                    // with `.failed` (mirrors the multipass branch and header-phase path).
                    tracing::error!(target: "mux", device=%device, "mux_stream (live) setup failed: {e}");
                    let msg = format!(
                        "Mux setup failed — the disc's title or stream layout could not be prepared for muxing. The source may be damaged or use an unsupported format ({e})."
                    );
                    crate::server::log::device_log(device, &msg);
                    let staging_disc_path = std::path::Path::new(&staging);
                    quarantine_or_log(device, staging_disc_path, &msg);
                    staging::clear_restart_count(staging_disc_path);
                    update_state_with(device, |s| {
                        s.status = "failed".to_string();
                        s.last_error = msg.clone();
                        s.failure_reason = Some(msg.clone());
                    });
                    unregister_halt(device);
                    return;
                }
            }
        }
    };

    // Output never opened: `None` is a clean stop (halt/EOF pre-headers) —
    // preserve as resumable. `Some(msg)` means the stream was structurally
    // unusable — quarantine + surface it rather than leaving a dir resume can't fix.
    let header_phase = header_phase_disposition(
        mux_outcome.output_opened,
        mux_outcome.finalize_error.as_deref(),
    );
    if let HeaderPhase::ResumableStop | HeaderPhase::Failed(_) = header_phase {
        unregister_halt(device);
        if let HeaderPhase::Failed(reason) = header_phase {
            crate::server::log::device_log(device, &format!("Mux failed: {reason}"));
            let staging_disc_path = std::path::Path::new(&staging);
            quarantine_or_log(
                device,
                staging_disc_path,
                &format!("mux header phase failed: {reason}"),
            );
            staging::clear_restart_count(staging_disc_path);
            let failure_reason = Some(format!("mux header phase failed: {reason}"));
            update_state(
                device,
                RipState {
                    device: device.to_string(),
                    status: "failed".to_string(),
                    disc_present: true,
                    disc_name: display_name.clone(),
                    disc_format: disc_format.clone(),
                    tmdb_title: tmdb_title.clone(),
                    tmdb_year,
                    tmdb_poster: tmdb_poster.clone(),
                    tmdb_overview: tmdb_overview.clone(),
                    duration: duration.clone(),
                    codecs: codecs.clone(),
                    last_error: failure_reason.clone().unwrap_or_default(),
                    failure_reason,
                    ..Default::default()
                },
            );
        }
        return;
    }

    // Clean up halt flag
    unregister_halt(device);

    let completed = mux_outcome.completed;
    let bytes_done = mux_outcome.bytes_done;
    let elapsed = mux_outcome.elapsed_secs;
    let speed = mux_outcome.speed_mbs;
    // 0.20.8 fix #1: if `MuxSink::close` failed in `output.finish()`, the MKV
    // is structurally invalid (unseekable). Quarantine with `.failed`; skipped
    // for halt/timeout/panic, which the existing "stopped" retry path handles.
    let finalize_error = mux_outcome.finalize_error.clone();
    // A hard producer read error is distinct from a user halt: both yield
    // `completed=false` with no `finalize_error`, but only halt falls through
    // to silent "stopped → idle" — a read failure must surface as an error.
    let read_error = mux_outcome.read_error.clone();
    // Undelivered streams are NOT re-reported here: `map_iso_mux_outcome`
    // already logs `undelivered_streams_note` into this same log, so a summary
    // copy would be a second, differently-worded line for one event.
    let mut final_errors = mux_outcome.errors;
    let final_last_sector = rip_last_lba.load(Ordering::Relaxed);
    let final_current_batch = rip_current_batch.load(Ordering::Relaxed);
    let mut final_lost_secs = mux_outcome.lost_video_secs;
    // Demux-time loss (fails decrypt at mux, or codec-skip zero-fills): the
    // in-title estimate single-pass/resume also fold in. Captured BEFORE the
    // multipass overwrite below replaces `final_lost_secs`; mux never aborts on it.
    let demux_lost_secs = mux_outcome.lost_video_secs;
    // In multipass mode the `input.errors` counter above counts ISO→MKV demux
    // skips (usually zero — ISO reads don't fail). The real bad-sector count
    // lives in the mapfile sidecar. Prefer that when present.
    if uses_multipass(cfg_read.max_retries)
        && let Ok(map) = freemkv_engine::Mapfile::load(std::path::Path::new(&mapfile_path_str))
    {
        let stats = map.stats();
        // Only Unreadable counts as "lost" — NonTried/NonTrimmed/NonScraped at
        // the end means the rip was interrupted, not those bytes damaged.
        let bad_bytes = stats.bytes_unreadable;
        final_errors = (bad_bytes / 2048) as u32;
        // Use the in-title-scoped loss already computed by abort_lost_ms() (same
        // gate used above). Whole-disc `bad_bytes / bps` inflates the 'done' card
        // when out-of-title menus/trailers are scratched but the gate accepted it.
        final_lost_secs = if main_lost_ms > 0.0 {
            main_lost_ms / MILLIS_PER_SEC
        } else {
            // Zero here means no bad sectors (or bytes_unreadable == 0); fall
            // back to the mux outcome's own lost_video_secs in that case.
            mux_outcome.lost_video_secs
        };
    }

    // Mux-time loss is gated against `abort_on_lost_secs` below (sole
    // enforcement point). Emit a final summary line so the log ends
    // clean, not on a stale progress tick; history snapshot reads LOGS.
    if completed {
        crate::server::log::device_log(
            device,
            &format!(
                "Mux complete: {:.1} GB in {}s ({:.1} MB/s avg)",
                bytes_done as f64 / BYTES_PER_GIB,
                elapsed.round() as u64,
                speed
            ),
        );
    } else if let Some(reason) = finalize_error.as_ref() {
        crate::server::log::device_log(device, &format!("Mux failed: {reason}"));
    }

    // What the mover files the finished output under: recorded at the hand-off, or with a loss
    // abort, whose file goes to the mover once the operator accepts the loss.
    let stamp_handoff = |s: &mut staging::DiscState| {
        s.title = display_name.clone();
        s.disc_name = disc_name.clone();
        s.disc_format = disc_format.clone();
        s.year = tmdb_year;
        s.tmdb_id = tmdb_id;
        s.tmdb_poster = tmdb_poster.clone();
        s.tmdb_overview = tmdb_overview.clone();
        s.title_confident = title_confident;
        s.stamp_resolved(&request.media);
        s.outputs = vec![staging::Output {
            filename: filename.clone(),
            title_index: main_idx,
            title_identity: Some(selected_identity.clone()),
            ..Default::default()
        }];
    };

    // ── Mux-time loss gate (a loss is a loss) ─────────────────────────────
    // Catches mux-time (decrypt/codec) loss the pre-mux gate can't see. Over
    // threshold → RESUMABLE `.aborted-loss`. ISO is exempt; only fires on mux-caused loss.
    {
        let effective_abort =
            effective_abort_secs(&cfg_read.output_format, cfg_read.abort_on_lost_secs);
        let read_lost_secs = main_lost_ms / MILLIS_PER_SEC;
        let total_lost_secs = read_lost_secs + demux_lost_secs;
        if mux_loss_aborts(
            completed,
            output_is_iso_image(&cfg_read.output_format),
            total_lost_secs,
            demux_lost_secs,
            effective_abort,
        ) {
            let reason = format!(
                "aborted: {} lost at mux, decrypt/codec ({})",
                fmt_loss(total_lost_secs * MILLIS_PER_SEC),
                fmt_threshold(effective_abort)
            );
            crate::server::log::device_log(device, &format!("{reason}. A loss is a loss."));
            let staging_path = std::path::Path::new(&staging);
            staging::mutate_state_if_present(staging_path, &stamp_handoff);
            record_rip_loss_abort(device, staging_path, &reason);
            update_state_with(device, |s| {
                s.status = "error".to_string();
                s.loss_aborted = true;
                if s.last_error.is_empty() {
                    s.last_error = reason;
                }
            });
            unregister_halt(device);
            return;
        }
    }

    // Write the staging markers (.done/.completed/.failed) the mover and resume
    // detector depend on. (The per-rip history record removed in 0.30.1 — see web.rs.)
    {
        if completed {
            // Durability gate: fsync the finished MKV/M2TS before any success marker,
            // since mux finish()'s bounded fsync returns Ok even on timeout/halt.
            // Skipped for network:// output; on failure, withhold markers and retry.
            let is_network = staging::is_network_output(&output_format, &cfg_read.network_target);
            if !staging::durability_gate_passes(is_network, || {
                staging::fsync_output_file(std::path::Path::new(&output_path))
            }) {
                abort_post_mux_preserving_staging(
                    device,
                    "Durability gate failed: could not fsync mux output to stable storage; \
                     withholding .done/.completed and preserving staging for retry",
                    "mux output not durable (fsync failed); rip preserved for retry",
                );
                return;
            }
            // Confident match → hand straight to the mover (.done). Otherwise HOLD
            // for review (.review) rather than auto-file under a guessed name; a
            // would-overwrite collision is still caught later by the mover's own guard.
            let marker_name = staging::handoff_label(title_confident);
            // One durable `state.json` transition: the staging-dir fsync is the
            // crash barrier, so a crash can't leave a dir without a hand-off.
            // Carries mover metadata + season/tmdb_id/disc.
            let staging_disc_path = std::path::Path::new(&staging);
            if let Err(e) =
                staging::mark_handoff(staging_disc_path, title_confident, &stamp_handoff)
            {
                // The MKV is staged, but the mover keys off this marker — without
                // it the file sits forever with no signal. Surface staged-but-unqueued.
                abort_post_mux_preserving_staging(
                    device,
                    &format!(
                        "{marker_name} marker write failed ({e}); MKV is staged but the mover cannot pick it up"
                    ),
                    &format!("MKV staged but {marker_name} marker write failed: {e}"),
                );
                // The hand-off marker never landed. Do NOT proceed to `.completed`:
                // that would look terminal-complete with no mover signal and no
                // resume re-run. Return early so a later attempt re-writes it.
                return;
            }
            if !title_confident {
                crate::server::log::device_log(
                    device,
                    &format!(
                        "Held for review: uncertain title match for \"{}\" — confirm/correct in the UI",
                        display_name
                    ),
                );
            }
            // `write_completed_marker` does NOT downgrade the `Done`/`Review`
            // state (resume's "finished" check covers both); it just releases the lock.
            staging::write_completed_marker(staging_disc_path);
            staging::clear_restart_count(staging_disc_path);
        } else if let Some(reason) = finalize_error.as_ref() {
            // 0.20.8 fix #1: `output.finish()` errored, so the MKV's Cues/
            // segment-size header wasn't written — unseekable/invalid. Quarantine
            // with `.failed` so mover skips it and resume treats it as terminal-failed.
            let staging_disc_path = std::path::Path::new(&staging);
            quarantine_or_log(
                device,
                staging_disc_path,
                &format!("mux finalize failed: {reason}"),
            );
            staging::clear_restart_count(staging_disc_path);
        }
    }

    if !completed {
        // 0.20.8 fix #1: a finalize error means the MKV is broken. Log +
        // surface `status="failed"` so the tile flips red with the reason;
        // otherwise fall through to "stopped → idle" (halt/write error/wedge).
        let (log_prefix, ui_status, ui_failure_reason) =
            incomplete_mux_status(finalize_error.as_deref(), read_error.as_deref());
        crate::server::log::device_log(
            device,
            &format!(
                "{}: {:.1} GB in {:.0}s ({:.0} MB/s), {} skipped (~{:.3}s lost)",
                log_prefix,
                bytes_done as f64 / BYTES_PER_GIB,
                elapsed,
                speed,
                final_errors,
                final_lost_secs,
            ),
        );
        update_state(
            device,
            RipState {
                device: device.to_string(),
                status: ui_status,
                disc_present: true,
                disc_name: display_name.clone(),
                disc_format: disc_format.clone(),
                errors: final_errors,
                lost_video_secs: final_lost_secs,
                last_sector: final_last_sector,
                current_batch: final_current_batch,
                preferred_batch: batch,
                tmdb_title: tmdb_title.clone(),
                tmdb_year,
                tmdb_poster: tmdb_poster.clone(),
                tmdb_overview: tmdb_overview.clone(),
                duration: duration.clone(),
                codecs: codecs.clone(),
                last_error: ui_failure_reason.clone().unwrap_or_default(),
                failure_reason: ui_failure_reason,
                ..Default::default()
            },
        );
        return;
    }

    // Done figures fold in demux-time loss like single-pass/resume do, so
    // identical rips match. Single-pass already equals demux/errors as-is;
    // multi-pass overwrote both with sweep-mapfile values, so add the demux figures.
    let (done_errors, done_lost_secs, done_demux_extra_ms) = done_headline(
        uses_multipass(cfg_read.max_retries),
        (final_errors, final_lost_secs),
        main_lost_ms,
        (mux_outcome.errors, demux_lost_secs),
    );

    crate::server::log::device_log(
        device,
        &format!(
            "Complete: {:.1} GB in {:.0}s ({:.0} MB/s), {} skipped (~{:.3}s lost)",
            bytes_done as f64 / BYTES_PER_GIB,
            elapsed,
            speed,
            done_errors,
            done_lost_secs,
        ),
    );

    update_state(
        device,
        RipState {
            device: device.to_string(),
            status: "done".to_string(),
            disc_present: true,
            disc_name: display_name.clone(),
            disc_format: disc_format.clone(),
            progress_pct: 100,
            errors: done_errors,
            lost_video_secs: done_lost_secs,
            last_sector: final_last_sector,
            current_batch: final_current_batch,
            preferred_batch: batch,
            output_file: staging.clone(),
            notice: format!("{blank_notice} {}", mux_outcome.notice)
                .trim()
                .to_string(),
            tmdb_title: tmdb_title.clone(),
            tmdb_year,
            tmdb_poster: tmdb_poster.clone(),
            tmdb_overview: tmdb_overview.clone(),
            duration: duration.clone(),
            codecs: codecs.clone(),
            // Carry sweep damage so the done card reflects it. Single-pass has no
            // mapfile, so the all-zero snapshot would starve classify_damage's
            // ms-branch; derive from `final_lost_secs` instead. Multipass keeps the real one.
            total_lost_ms: done_card_lost_ms(
                uses_multipass(cfg_read.max_retries),
                final_lost_secs,
                sweep_damage_snapshot.total_lost_ms,
                done_demux_extra_ms,
            ),
            // Single-pass has no mapfile, so `main_lost_ms` would stay 0.0 even
            // when the demux skipped in-title sectors; `final_lost_secs` already
            // holds that loss, so mirror the `total_lost_ms` branch above.
            main_lost_ms: done_card_lost_ms(
                uses_multipass(cfg_read.max_retries),
                final_lost_secs,
                sweep_damage_snapshot.main_lost_ms,
                done_demux_extra_ms,
            ),
            bad_ranges: sweep_damage_snapshot.bad_ranges.clone(),
            num_bad_ranges: sweep_damage_snapshot.num_bad_ranges,
            bad_ranges_truncated: sweep_damage_snapshot.bad_ranges_truncated,
            largest_gap_ms: sweep_damage_snapshot.largest_gap_ms,
            ..Default::default()
        },
    );

    // Prune intermediate ISO + mapfile unless keep_iso is set. Shared with the
    // resume/`.ripped` completion path (resume::resume_remux) so the
    // keep_iso=false reclaim can't diverge between the two completion routes.
    prune_intermediate_iso(
        device,
        std::path::Path::new(&iso_path_str),
        std::path::Path::new(&mapfile_path_str),
        cfg_read.max_retries,
        retain_intermediate_iso(cfg_read.keep_iso, &cfg_read.output_format),
    );

    crate::server::log::device_log(device, "Mux complete");
    // Mux stage: the `.mkv` now exists. In this inline-fallback path the rip
    // (drive-free) webhook already fired before the mux began; this is the
    // separate mux_complete notification.
    crate::server::webhook::send_rich(
        &cfg_read,
        crate::server::webhook::WebhookEvent::Mux,
        &crate::server::webhook::RipEvent {
            event: "mux_complete",
            title: &display_name,
            year: tmdb_year,
            format: &disc_format,
            poster_url: &tmdb_poster,
            duration: &duration,
            codecs: &codecs,
            size_gb: bytes_done as f64 / BYTES_PER_GIB,
            speed_mbs: speed,
            elapsed_secs: elapsed,
            output_path: &staging,
            // Sweep loss + demux loss (same combined figures as the done card)
            // so the completion notification reports the real loss in the
            // delivered MKV, not the sweep-mapfile-only subset.
            errors: done_errors,
            lost_video_secs: done_lost_secs,
        },
    );

    // Eject LAST: `eject_drive` archives the device log partway through, so
    // every remaining log line must be emitted first or it lands in the NEXT
    // rip's ring. Routed through `should_auto_eject`, where the eject-once rule lives.
    if should_auto_eject(cfg_read.auto_eject, device) {
        let _ = eject_drive(device_path);
    }
}

// Pure decision: should this completion path auto-eject the drive? Only when `auto_eject` is on
// AND the device is not a synthetic, underscore-prefixed worker (`_mux`, etc).
pub(crate) fn should_auto_eject(auto_eject: bool, device: &str) -> bool {
    auto_eject && !device.starts_with('_')
}

/// Eject the disc in `device_path`; the error says why the drive did not take it.
pub fn eject_drive(device_path: &str) -> Result<(), libfreemkv::Error> {
    let dev = device_key(device_path);
    let dev = dev.as_str();
    // Where a bridge crash put the drive during its rip; another may have its old node.
    let moved = session::moved_drive_path(dev);
    let device_path = moved.as_deref().unwrap_or(device_path);
    // Halt and drain any in-flight rip on this device BEFORE dropping
    // the session — otherwise the rip thread could still be inside a
    // libfreemkv call holding the Drive while we yank it.
    if let Some(halt) = device_halt(dev) {
        halt.cancel();
    }
    if join_rip_thread(dev, Duration::from_secs(60)).is_err() {
        tracing::warn!(device = %dev, "rip thread did not drain within 60s of eject");
    }
    // Stop design §2.5: eject through `finish` on the handle the idle session holds; with
    // none (or a dead one, e.g. after a USB re-enumeration) open the drive once.
    let held = take_session(dev).map(|s| s.drive);
    unregister_halt(dev);
    crate::server::log::archive_device_log(dev);
    // Pre-0.25.2 both branches here used `let _ =` and any failure was
    // invisible: the user-facing symptom was "auto_eject is set but the
    // disc stayed put, no log line, no idea why". Surface both.
    let mut first_failed = false;
    if let Some(d) = held {
        match libfreemkv::DiscSession::from_drive(d).finish(libfreemkv::Finish::Eject) {
            Ok(()) => return Ok(()),
            Err(e) => {
                first_failed = true;
                tracing::warn!(device = %dev, error = %e, "eject on the held handle failed; reopening")
            }
        }
    }
    let second = match freemkv_engine::drive::open(std::path::Path::new(device_path)) {
        Ok(drive) => libfreemkv::DiscSession::from_drive(drive).finish(libfreemkv::Finish::Eject),
        Err(e) => Err(e),
    };
    let verdict = eject_verdict(first_failed, second);
    if let Err(e) = &verdict {
        crate::server::log::device_log(dev, &format!("eject failed: {e}"));
        tracing::warn!(device = %dev, error = %e, "eject command failed");
    }
    verdict
}

// After a failed first eject, a re-open that finds the drive not ready or without a
// medium most likely means the tray already opened: that is an eject.
fn eject_verdict(
    first_failed: bool,
    second: Result<(), libfreemkv::Error>,
) -> Result<(), libfreemkv::Error> {
    match second {
        Err(e) if first_failed && no_medium(&e) => {
            tracing::info!(error = %e, "eject: drive not ready after a failed first eject; treating the tray as open");
            Ok(())
        }
        other => other,
    }
}

fn no_medium(e: &libfreemkv::Error) -> bool {
    matches!(e, libfreemkv::Error::DeviceNotReady { .. })
        || e.scsi_sense().is_some_and(|s| s.is_not_ready())
}

/// The operator's Eject. A disc that left the drive ends its insertion and any Stop's
/// hold on it, so the next disc in starts on_insert even if no poll saw the drive empty.
/// An error says why the drive did not take the eject.
pub fn operator_eject(device_path: &str) -> Result<(), libfreemkv::Error> {
    eject_drive(device_path)?;
    state::note_medium_changed(&device_key(device_path));
    Ok(())
}

// `sanitize_filename` / `format_duration` live in `util`.

pub(crate) fn format_codecs(title: &libfreemkv::DiscTitle) -> String {
    let mut parts = Vec::new();
    // Primary video
    for s in &title.streams {
        if let libfreemkv::Stream::Video(v) = s
            && !v.secondary
        {
            let mut desc = format!("{} {}", v.codec.name(), v.resolution);
            if v.hdr != libfreemkv::HdrFormat::Sdr {
                desc.push_str(&format!(" {}", v.hdr.name()));
            }
            parts.push(desc);
            break;
        }
    }
    // First primary audio only
    for s in &title.streams {
        if let libfreemkv::Stream::Audio(a) = s
            && !a.secondary
        {
            let mut audio = format!("{} {}", a.codec.name(), a.channels);
            // autorip is English-only — inline the purpose tags directly.
            if let Some(tag) = audio_purpose_tag(a.purpose) {
                audio.push_str(&format!(" {}", tag));
            }
            parts.push(audio);
            break;
        }
    }
    parts.join(" · ")
}

/// English purpose label for autorip rendering. None for Normal streams.
/// libfreemkv keeps strings out of the library; autorip is English-only so we
/// inline the words here rather than going through i18n.
fn audio_purpose_tag(p: libfreemkv::LabelPurpose) -> Option<&'static str> {
    match p {
        libfreemkv::LabelPurpose::Commentary => Some("Commentary"),
        libfreemkv::LabelPurpose::Descriptive => Some("Descriptive Audio"),
        libfreemkv::LabelPurpose::Score => Some("Score"),
        libfreemkv::LabelPurpose::Ime => Some("IME"),
        libfreemkv::LabelPurpose::Normal => None,
    }
}

// Pick the mux-phase progress denominator (percent + ETA). Multipass reads whole disc capacity;
// single-pass scopes to the title's extent sum instead, so its progress reaches 100%.
fn mux_progress_denominator(
    max_retries: u8,
    total_bytes: u64,
    title: &libfreemkv::DiscTitle,
) -> u64 {
    if uses_multipass(max_retries) {
        return total_bytes;
    }
    let extent_bytes: u64 = title
        .extents
        .iter()
        .map(|e| e.sector_count as u64 * 2048)
        .sum();
    if extent_bytes > 0 {
        extent_bytes
    } else {
        total_bytes
    }
}

// Whether mux-time (decrypt/codec) loss must quarantine the rip. SOLE enforcement point for
// mux-time loss (pre-mux gate only reads the mapfile Unreadable set).
fn mux_loss_aborts(
    completed: bool,
    is_iso: bool,
    total_lost_secs: f64,
    demux_lost_secs: f64,
    effective_abort: u64,
) -> bool {
    // Bind rather than write `!(demux_lost_secs > 0.0)`: clippy rejects that
    // negation, and `<= 0.0` is NOT equivalent — NaN comparisons are always
    // false, so `<=` would wrongly let NaN reach the threshold check.
    let mux_contributed_loss = demux_lost_secs > 0.0;
    if !completed || is_iso || !mux_contributed_loss {
        return false;
    }
    // `max` ignores NaN: a read loss that could not be timed must not hide the mux's.
    total_lost_secs.max(demux_lost_secs) > effective_abort as f64
}

// Does this `max_retries` setting select the MULTI-PASS rip route? One predicate for a decision
// taken in eight places along `rip_disc` that must all agree.
pub(crate) fn uses_multipass(max_retries: u8) -> bool {
    max_retries > 0
}

// The done card's `total_lost_ms` / `main_lost_ms`, in ONE place. Single-pass has no mapfile,
// so it carries `final_lost_secs` instead.
pub(super) fn done_card_lost_ms(
    multipass: bool,
    final_lost_secs: f64,
    snapshot_lost_ms: f64,
    demux_extra_ms: f64,
) -> f64 {
    if multipass {
        snapshot_lost_ms + demux_extra_ms
    } else {
        final_lost_secs * crate::server::util::MILLIS_PER_SEC
    }
}

// The done card's headline (errors, lost secs, demux extra ms). Single-pass `final_*` already
// are the mux figures. Multipass adds the demux figures to the sweep's: the in-title read loss
// (`read_lost_ms`), never `final_lost_secs`, which falls back to the demux loss itself.
fn done_headline(
    multipass: bool,
    (final_errors, final_lost_secs): (u32, f64),
    read_lost_ms: f64,
    (mux_errors, demux_lost_secs): (u32, f64),
) -> (u32, f64, f64) {
    if !multipass {
        return (final_errors, final_lost_secs, 0.0);
    }
    (
        final_errors.saturating_add(mux_errors),
        read_lost_ms / MILLIS_PER_SEC + demux_lost_secs,
        demux_lost_secs * MILLIS_PER_SEC,
    )
}

// Is the resolved title trustworthy enough to auto-file the finished rip, or must it be HELD
// for operator review? One disjunction decides `.done` vs `.review` for both routes.
fn title_is_confident(
    tmdb_api_key: &str,
    overridden: bool,
    disc_name: &str,
    display_name: &str,
    tmdb_year: u16,
) -> bool {
    tmdb_api_key.trim().is_empty()
        || overridden
        || crate::server::tmdb::is_confident_match(disc_name, display_name, tmdb_year)
}

// Quarantine a staging dir as `.failed`; if that did not persist (state.json
// unreadable, or staging unwritable) say so in the device log instead of
// silently carrying on as if the dir were terminal.
fn quarantine_or_log(device: &str, staging_disc_path: &std::path::Path, reason: &str) {
    if !staging::write_failed_marker(staging_disc_path, reason) {
        crate::server::log::device_log(
            device,
            &format!(
                "The .failed quarantine for {} did not persist (state.json unreadable or staging unwritable); the dir is left as-is for the operator.",
                staging_disc_path.display()
            ),
        );
    }
}

#[cfg(test)]
thread_local! {
    static REFUSE_HANDOFF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

// Hand the swept ISO to the mux worker: lend it the rip's key set (memory only, J6), record
// the deliverable plan while this rip still owns the dir, then flip state.json to Ripped,
// which lets the worker claim it. A failed hand-off takes the keys back.
fn hand_off_to_mux_worker(
    staging_path: &std::path::Path,
    marker: &crate::server::muxer::RippedMarker,
    keys: Option<&libfreemkv::keys::KeyRing>,
    plan: impl FnOnce(&mut staging::DiscState),
) -> std::io::Result<()> {
    #[cfg(test)]
    if REFUSE_HANDOFF.with(std::cell::Cell::get) {
        return Err(std::io::Error::other(
            "the hand-off is refused for this test",
        ));
    }
    let iso = std::path::Path::new(&marker.iso_path);
    if let Some(set) = keys {
        crate::server::keysource::hold_rip_keys(iso, set.clone());
    }
    // A new capture: a Stop of the one before it does not hold this one back.
    crate::server::muxer::release_stop_hold(staging_path);
    let written = staging::mutate_state(staging_path, staging::StagingState::Sweeping, plan)
        .and_then(|()| crate::server::muxer::write_marker(staging_path, marker));
    if written.is_err() {
        crate::server::keysource::forget_rip_keys(iso);
    }
    written
}

// Hold a finished capture whose plan only the operator can settle in Review, as a resume
// holds one (`resume::hold_in_review`), keeping the rip's keys for the remux its correction
// triggers. A hold that did not land leaves the capture as it was; its card and drive say so.
fn hold_capture_for_review(
    device: &str,
    staging_path: &std::path::Path,
    (iso, mapfile): (&str, &str),
    keys: Option<&libfreemkv::keys::KeyRing>,
    reason: &str,
) {
    let iso = std::path::Path::new(iso);
    let hint = crate::strings::get_or(
        "error.plan.review_retained",
        "The saved ISO and plan are retained.",
    );
    let paths = (staging_path, iso, std::path::Path::new(mapfile));
    let held = resume::hold_in_review(device, paths, reason, &hint);
    if held.is_ok()
        && let Some(set) = keys
    {
        crate::server::keysource::hold_rip_keys(iso, set.clone());
    }
    let status = resume::review_status(reason, &held);
    update_state_with(device, |s| {
        s.status = "error".into();
        s.last_error = status;
    });
}

// The capture's plan failed: hold it in Review and release the rip's halt. Nothing after the
// hold may rewrite the drive row, or a hold that was not saved loses its say.
fn hold_failed_plan(
    device: &str,
    staging_path: &std::path::Path,
    paths: (&str, &str),
    keys: Option<&libfreemkv::keys::KeyRing>,
    error: &crate::server::planner::PlanError,
) {
    hold_capture_for_review(
        device,
        staging_path,
        paths,
        keys,
        &selection_review_message(error),
    );
    staging::record_episode_confirm(staging_path, error.confirm());
    if let Some(confirm) = error.confirm() {
        update_state_with(device, |s| s.plan.confirm = Some(confirm.clone()));
    }
    unregister_halt(device);
}

// The sweep damage figures the passes pushed into `device`'s STATE row.
fn sweep_damage_from_state(device: &str) -> Option<mux::SweepDamageSnapshot> {
    let s = state::STATE.lock().unwrap_or_else(|e| e.into_inner());
    s.get(device).map(|rs| mux::SweepDamageSnapshot {
        errors: rs.errors,
        total_lost_ms: rs.total_lost_ms,
        main_lost_ms: rs.main_lost_ms,
        bad_ranges: rs.bad_ranges.clone(),
        num_bad_ranges: rs.num_bad_ranges,
        bad_ranges_truncated: rs.bad_ranges_truncated,
        largest_gap_ms: rs.largest_gap_ms,
    })
}

// The tile row at the `.ripped` hand-off: the disc read is done (100%) and the sweep damage
// stays on the card while the mux runs separately.
fn handoff_done_row(device: &str, card: RipState) -> RipState {
    let d = sweep_damage_from_state(device).unwrap_or_default();
    RipState {
        status: "done".to_string(),
        progress_pct: 100,
        errors: d.errors,
        total_lost_ms: d.total_lost_ms,
        main_lost_ms: d.main_lost_ms,
        bad_ranges: d.bad_ranges,
        num_bad_ranges: d.num_bad_ranges,
        bad_ranges_truncated: d.bad_ranges_truncated,
        largest_gap_ms: d.largest_gap_ms,
        ..card
    }
}

// The encrypted packs no key opens, blank in a finished copy. All of its sectors were read, so
// only the engine's count in the map's header tells of them (it has no public accessor).
struct BlankPacks {
    sectors: u32,
    // For the operator; empty when there are none.
    notice: String,
}

fn blank_packs(mapfile: &std::path::Path) -> BlankPacks {
    use std::io::BufRead as _;
    const UNIT_BYTES: u64 = 6144;
    let count = |map: std::fs::File| {
        (std::io::BufReader::new(map).lines().map_while(Result::ok))
            .take_while(|line| line.starts_with('#'))
            .find_map(|line| {
                let count = line.strip_prefix("# freemkv-blanked:")?;
                Some(count.trim().parse::<u64>().unwrap_or(1))
            })
    };
    let packs = (std::fs::File::open(mapfile).ok().and_then(count)).unwrap_or(0);
    let bytes = packs.saturating_mul(UNIT_BYTES);
    let notice = match packs {
        0 => String::new(),
        _ => format!(
            "The copy finished, but {packs} encrypted {} (about {:.2} MB) could not be decrypted and {} blank in it. Another pass does not change that; a fresh copy with the right keys can.",
            crate::strings::plural(packs as usize, "pack", "packs"),
            bytes as f64 / 1_000_000.0,
            crate::strings::plural(packs as usize, "is", "are"),
        ),
    };
    BlankPacks {
        sectors: u32::try_from(bytes / crate::server::util::SECTOR_BYTES).unwrap_or(u32::MAX),
        notice,
    }
}

// How a capture that goes on ended, for the log. Only a `complete` one is a clean rip.
fn recovery_line(complete: bool, lost_ms: f64, effective_abort: u64, blank: &str) -> String {
    // Beside blank packs NaN is the loss those cost, which has no time.
    if lost_ms > 0.0 || (lost_ms.is_nan() && blank.is_empty()) {
        let (lost, limit) = (fmt_loss(lost_ms), fmt_threshold(effective_abort));
        format!("Main movie loss after retries: {lost} ({limit}). {blank}")
    } else if !blank.is_empty() {
        blank.to_string()
    } else if complete {
        "All data recovered — proceeding with mux.".to_string()
    } else {
        "No loss in the main movie; the disc has unread sectors elsewhere.".to_string()
    }
}

// A kept `AACS` folder in the finished ISO, as the dashboard shows it; "" otherwise.
// Logged too: the card resets to idle when the disc leaves.
fn iso_names_notice(
    device: &str,
    names: Option<&libfreemkv::whole_disc::DecryptedNames>,
) -> String {
    let notice = crate::disc_copy_verdict::names_note(names, true).unwrap_or_default();
    if !notice.is_empty() {
        crate::server::log::device_log(device, &notice);
    }
    notice
}

// Record a rip's loss abort as `.aborted-loss`; a write that did not land is surfaced in the
// device log and as an operator card, never left to re-dispatch silently.
fn record_rip_loss_abort(device: &str, staging_disc_path: &std::path::Path, reason: &str) {
    if staging::mark_aborted_on_loss_reporting_landed(staging_disc_path, reason) {
        return;
    }
    crate::server::log::device_log(
        device,
        &format!(
            "The .aborted-loss marker for {} did not persist (staging unwritable?); the dir is left in its prior state.",
            staging_disc_path.display()
        ),
    );
    crate::server::muxer::record_error(
        &staging_disc_path.to_string_lossy(),
        reason,
        "the loss-abort marker could not be written to state.json (staging mount full / unwritable) — free space or fix permissions on the staging share",
    );
}

/// The legacy hand-off marker name (`.done`/`.review`). The completion paths now
/// transition `state.json` via [`staging::mark_handoff`] / [`staging::handoff_label`];
/// this is retained only for the tests that pin the `.done`/`.review` vocabulary.
#[cfg(test)]
fn handoff_marker_name(title_confident: bool) -> &'static str {
    if title_confident { ".done" } else { ".review" }
}

// A capture's titles under `planner::resolve_titles`: whole-disc ISO commits to none, a single
// pass muxes one title, a multipass capture runs the pick, a proven episode set or the main
// film. The rip checks it through `capture_title_index`.
#[cfg(test)]
fn check_capture_selection(
    titles: &[libfreemkv::DiscTitle],
    cfg: &Config,
    request: &TitleRequest,
) -> Result<(), crate::server::planner::PlanError> {
    capture_title_index(titles, cfg, request).map(|_| ())
}

fn capture_title_index(
    titles: &[libfreemkv::DiscTitle],
    cfg: &Config,
    request: &TitleRequest,
) -> Result<usize, crate::server::planner::PlanError> {
    // Whole-disc capture makes no presentation choice (title 0).
    request
        .run(cfg, titles, ScopeMode::capture(cfg))
        .map(|run| run.titles[0])
}

// A capture held before it reads anything: the title selection needs the operator. The
// episode suggestion is kept with the job and shown on the card for the confirm dialog; a
// saved pick that no longer matches the scan is cleared, so the next rip selects again.
fn hold_capture_selection(
    device: &str,
    job_path: &std::path::Path,
    request: &TitleRequest,
    error: &crate::server::planner::PlanError,
) {
    let reason = selection_review_message(error);
    crate::server::log::device_log(device, &reason);
    let mismatch = *error == crate::server::planner::PlanError::PickMismatch;
    if mismatch {
        staging::mutate_state_if_present(job_path, |s| s.title_pick = None);
    }
    let confirm = error.confirm().cloned();
    staging::record_episode_confirm(job_path, confirm.as_ref());
    update_state_with(device, |s| {
        s.status = "error".into();
        s.last_error = reason;
        s.plan = TitlePlanView::of(request, confirm);
        if mismatch {
            s.plan.title_pick = None;
        }
    });
}

/// The request a scan resolves with no operator correction: TMDB's `kind` (and id) over the
/// disc `label`, with an operator First episode `start`.
#[cfg(test)]
pub(crate) fn test_request(
    kind: crate::server::planner::MediaKind,
    label: &str,
    tmdb_id: u64,
    start: Option<u16>,
) -> TitleRequest {
    let operator = MediaMetadata {
        episode_start: start,
        ..MediaMetadata::default()
    };
    let matched = MediaMetadata {
        kind: Some(kind),
        tmdb_id,
        ..MediaMetadata::default()
    };
    TitleRequest {
        media: MediaMetadata::resolve(&operator, Some(&matched), &[label]),
        ..TitleRequest::default()
    }
}

// A held plan for the operator: why (E9086 and its reason, or the numbering), that nothing
// was guessed, and what the server UI can do about it.
fn selection_review_message(error: &crate::server::planner::PlanError) -> String {
    let reason = error.to_string();
    error.with_action(crate::strings::fmt_or(
        "error.plan.review_held",
        "Title selection needs review before muxing: {reason}. No fallback title was selected.",
        &[("reason", reason.trim_end_matches('.'))],
    ))
}

// Episode titles a plan fans out to in `mode`; empty = one movie-style output.
// Pure (no TMDB): the preflight sizes the same plan `plan_mux_outputs` later names.
fn fanout_episode_indices(
    titles: &[libfreemkv::DiscTitle],
    cfg: &Config,
    request: &TitleRequest,
    mode: ScopeMode,
) -> Vec<usize> {
    match request.run(cfg, titles, mode) {
        Ok(run) if run.episodes => run.titles,
        _ => Vec::new(),
    }
}

// The titles the retry passes must recover before they stop: every episode a TV plan muxes,
// not only the first. The main title leads, as the one progress reports.
fn recovery_titles(
    titles: &[libfreemkv::DiscTitle],
    cfg: &Config,
    request: &TitleRequest,
    main_idx: usize,
) -> Vec<usize> {
    let mut out = vec![main_idx];
    for index in fanout_episode_indices(titles, cfg, request, ScopeMode::capture(cfg)) {
        if !out.contains(&index) {
            out.push(index);
        }
    }
    out
}

// The titles a fresh rip's staged image must hold for its mux: the main feature, the TV plan's
// episodes, and title 0 (the image title a movie's resume muxes).
fn staged_titles(
    titles: &[libfreemkv::DiscTitle],
    cfg: &Config,
    request: &TitleRequest,
    main_idx: usize,
) -> Vec<usize> {
    let mut staged = fanout_episode_indices(titles, cfg, request, ScopeMode::capture(cfg));
    staged.extend([0, main_idx]);
    staged.retain(|&i| i < titles.len());
    staged.sort_unstable();
    staged.dedup();
    staged
}

/// The disc→ISO sweep's scope (`(lba, sectors)`), or `None` for the whole disc. An ISO
/// deliverable or a kept ISO (`keep_iso`) is a whole-disc image; an MKV rip whose ISO is
/// discarded after the mux stages only the disc's structure (UDF, nav, AACS files) and
/// `titles`, through the engine's `mkv_staging_scope` as the GUI stages it.
fn sweep_scope(
    cfg: &Config,
    disc: &libfreemkv::Disc,
    reader: &mut dyn libfreemkv::SectorSource,
    titles: &[usize],
) -> Result<Option<Vec<(u32, u32)>>, libfreemkv::Error> {
    if retain_intermediate_iso(cfg.keep_iso, &cfg.output_format) {
        return Ok(None);
    }
    freemkv_engine::mkv_staging_scope(disc, reader, titles, false)
}

// The bytes a sweep scope covers.
fn scope_bytes(scope: &[(u32, u32)]) -> u64 {
    scope
        .iter()
        .map(|&(_, sectors)| u64::from(sectors) * 2048)
        .sum()
}

// Staging bytes the mux phase writes before the ISO is pruned, for a fresh rip's plan.
fn mux_output_reserve_bytes(
    titles: &[libfreemkv::DiscTitle],
    cfg: &Config,
    request: &TitleRequest,
    selected_title_bytes: u64,
) -> u64 {
    let fanout = fanout_episode_indices(titles, cfg, request, ScopeMode::capture(cfg));
    mux_reserve_for(cfg, titles, &fanout, selected_title_bytes)
}

// Bytes muxed into staging for `fanout` episode titles (empty = one selected-title output).
// ISO output is the image itself; a network sink never lands in staging.
pub(super) fn mux_reserve_for(
    cfg: &Config,
    titles: &[libfreemkv::DiscTitle],
    fanout: &[usize],
    selected_title_bytes: u64,
) -> u64 {
    if output_is_iso_image(&cfg.output_format)
        || staging::is_network_output(&cfg.output_format, &cfg.network_target)
    {
        return 0;
    }
    if fanout.is_empty() {
        return selected_title_bytes;
    }
    fanout
        .iter()
        .filter_map(|&i| titles.get(i))
        .fold(0u64, |acc, t| acc.saturating_add(t.size_bytes))
}

// The staged leaf of a movie output (and the stem of its episodes): the title,
// sanitized, with no `_2` disc suffix. A replan names it the same way.
pub(crate) fn staged_output_name(display_name: &str, ext: &str) -> String {
    format!(
        "{}.{ext}",
        crate::server::util::sanitize_path_compact(display_name)
    )
}

// What a capture's hand-off to the mux worker came to.
#[derive(Debug, PartialEq, Eq)]
enum HandOff {
    Handed,
    /// It failed; the one-title plan is muxed inline instead.
    Inline,
    /// It failed for an episode fan-out: nothing is muxed, the capture stays staged.
    Kept,
}

// Hand the capture off. If that fails, only a plan the inline mux delivers (`inline`) falls
// back to it; an episode fan-out is never muxed as one title and stays staged for Resume.
fn hand_off_or_keep(
    device: &str,
    inline: bool,
    hand_off: impl FnOnce() -> std::io::Result<()>,
) -> HandOff {
    match hand_off() {
        Ok(()) => HandOff::Handed,
        Err(e) if !inline => {
            abort_post_mux_preserving_staging(
                device,
                &format!(
                    ".ripped marker write failed ({e}); the episode set is kept staged for Resume"
                ),
                &format!("hand-off to the mux worker failed: {e}"),
            );
            HandOff::Kept
        }
        Err(e) => {
            crate::server::log::device_log(
                device,
                &format!(".ripped marker write failed ({e}); falling back to inline mux"),
            );
            HandOff::Inline
        }
    }
}

// Whether the inline mux (one title) can deliver `plan`: never an episode fan-out.
fn inline_mux_delivers(plan: &[staging::Output]) -> bool {
    plan.len() <= 1
}

type PlanResult = Result<Vec<staging::Output>, crate::server::planner::PlanError>;

// A deliverable plan, and whether its episodes were numbered without TMDB's season.
struct CapturePlan {
    outputs: PlanResult,
    without_tmdb: bool,
}

// A multipass MKV capture's deliverable plan, decided at capture start: recorded then so a
// remux after a loss-abort or Stop can bind it; the hand-off commits it (`handoff_plan`).
fn capture_plan(
    cfg: &Config,
    titles: &[libfreemkv::DiscTitle],
    request: &TitleRequest,
    movie_filename: &str,
) -> Option<CapturePlan> {
    (uses_multipass(cfg.max_retries) && !output_is_iso_image(&cfg.output_format)).then(|| {
        plan_with_season(
            titles,
            cfg,
            request,
            movie_filename,
            crate::server::tmdb::season_episodes,
        )
    })
}

// The plan the hand-off commits: a start plan numbered without TMDB (down at capture start)
// is planned again, as 1.8.3 fetched the season here; the start plan stands when TMDB still
// has no season for it or the replan fails.
fn handoff_plan(start: CapturePlan, replan: impl FnOnce() -> CapturePlan) -> PlanResult {
    if !start.without_tmdb {
        return start.outputs;
    }
    match replan() {
        CapturePlan {
            outputs: Ok(outputs),
            without_tmdb: false,
        } => Ok(outputs),
        _ => start.outputs,
    }
}

// Decide the deliverables a captured disc produces: titles to mux out of the ISO + staging
// filename of each. One title → one output; an episode run → one per episode, `S{NN}E{MM}`.
fn plan_mux_outputs(
    titles: &[libfreemkv::DiscTitle],
    cfg: &Config,
    request: &TitleRequest,
    movie_filename: &str,
) -> PlanResult {
    plan_with_season(
        titles,
        cfg,
        request,
        movie_filename,
        crate::server::tmdb::season_episodes,
    )
    .outputs
}

// `plan_mux_outputs` with the TMDB season fetch (`season_episodes`) injected. Planned from the
// captured image, so the gates of a fresh capture (ISO, single pass) do not apply.
fn plan_with_season(
    titles: &[libfreemkv::DiscTitle],
    cfg: &Config,
    request: &TitleRequest,
    movie_filename: &str,
    season_episodes: impl FnOnce(u64, u16, &str) -> Vec<crate::server::tmdb::Episode>,
) -> CapturePlan {
    let plan = |outputs| CapturePlan {
        outputs,
        without_tmdb: false,
    };
    let run = match request.run(cfg, titles, ScopeMode::Mux) {
        Ok(run) => run,
        Err(e) => return plan(Err(e)),
    };
    if !run.episodes {
        let title_index = run.titles[0];
        return plan(Ok(vec![staging::Output {
            filename: movie_filename.to_string(),
            title_index,
            title_identity: Some(crate::title_identity::TitleIdentity::of(
                &titles[title_index],
            )),
            ..Default::default()
        }]));
    }
    let media = &request.media;
    let season_num = media.season.unwrap_or(1);
    // Numbering out of range fails before the blocking TMDB fetch.
    if let Err(e) =
        crate::server::planner::episode_start(run.titles.len(), media.disc, media.episode_start)
    {
        return plan(Err(e));
    }
    // TMDB episode list, best-effort (empty on any failure → sequential naming).
    let episodes = season_episodes(media.tmdb_id, season_num, &cfg.tmdb_api_key);
    CapturePlan {
        outputs: plan_episode_outputs(
            titles,
            &run.titles,
            (media.season, media.disc),
            &episodes,
            movie_filename,
            media.episode_start,
        ),
        without_tmdb: episodes.is_empty(),
    }
}

// Name the episode `indices` against the season's TMDB `episodes`.
fn plan_episode_outputs(
    titles: &[libfreemkv::DiscTitle],
    indices: &[usize],
    (season, disc): (Option<u16>, Option<u16>),
    episodes: &[crate::server::tmdb::Episode],
    movie_filename: &str,
    episode_start: Option<u16>,
) -> Result<Vec<staging::Output>, crate::server::planner::PlanError> {
    Ok(crate::server::planner::episode_outputs(
        indices,
        season.unwrap_or(1),
        disc,
        episodes,
        std::path::Path::new(movie_filename),
        episode_start,
    )?
    .into_iter()
    .map(|output| staging::Output {
        filename: output.filename,
        title_index: output.title_index,
        title_identity: Some(crate::title_identity::TitleIdentity::of(
            &titles[output.title_index],
        )),
        episode: output.episode,
        episode_name: output.episode_name,
        moved: false,
    })
    .collect())
}

// The FMTS CaptureOnly line: only a multipass rip captures an ISO to defer the mux to.
fn fmts_capture_only_log(multipass: bool) -> &'static str {
    if multipass {
        "FMTS: forensic keys unavailable — capturing raw ISO now \
         (Capture Discs Without Keys is on); mux deferred until keys arrive."
    } else {
        "FMTS: forensic keys unavailable — a single-pass rip captures no ISO to defer \
         the mux to, so nothing is ripped. Enable multi-pass mode to capture one."
    }
}

// The staging leaf a rip delivers: the ISO image for ISO output, else the muxed title file.
fn delivered_file_name<'a>(
    output_format: &str,
    filename: &'a str,
    iso_filename: &'a str,
) -> &'a str {
    if output_is_iso_image(output_format) {
        iso_filename
    } else {
        filename
    }
}

// Whether the rip's deliverable is the whole-disc ISO itself rather than a muxed MKV/M2TS
// title. Single predicate every deliverable / prune / mux-skip decision keys off.
pub(crate) fn output_is_iso_image(output_format: &str) -> bool {
    output_format == crate::server::config::OUTPUT_FORMAT_ISO
}

// Effective main-movie-loss tolerance for the abort gate. ISO output must be byte-complete, so
// `abort_on_lost_secs` is forced to 0 ("require 100%") for it.
fn effective_abort_secs(output_format: &str, configured: u64) -> u64 {
    freemkv_engine::effective_abort_secs(output_is_iso_image(output_format), configured)
}

/// Human-readable main-movie loss for UI / markers. Sub-second loss shows
/// milliseconds (so a 12 KB / ~1 ms gap reads as "1 ms", not a confusing
/// "0.00s"); a second or more shows seconds. NaN (unquantifiable) is spelled out.
fn fmt_loss(lost_ms: f64) -> String {
    if !lost_ms.is_finite() {
        "an unknown amount".to_string()
    } else if lost_ms < crate::server::util::MILLIS_PER_SEC {
        format!("{:.0} ms", lost_ms.max(0.0))
    } else {
        format!("{:.2}s", lost_ms / crate::server::util::MILLIS_PER_SEC)
    }
}

/// Human-readable abort threshold: 0 means "perfect rip required" (any loss
/// aborts), otherwise the configured seconds.
fn fmt_threshold(secs: u64) -> String {
    if secs == 0 {
        "perfect rip required".to_string()
    } else {
        format!("threshold {secs}s")
    }
}

// A capture's loss against its limit. An ISO is the whole disc: its loss is what could not be
// read anywhere on it, not time of the film.
fn sweep_loss_text(is_iso: bool, lost_bytes: u64, lost_ms: f64, effective_abort: u64) -> String {
    if is_iso {
        let sectors = lost_bytes / crate::server::util::SECTOR_BYTES;
        return format!(
            "{sectors} sectors of the disc could not be read (an ISO must be complete)"
        );
    }
    let (lost, limit) = (fmt_loss(lost_ms), fmt_threshold(effective_abort));
    format!("{lost} lost in main movie ({limit})")
}

/// Whether the intermediate ISO must be retained as the deliverable rather than
/// pruned. True when the operator asked to keep it (`keep_iso`) OR when ISO is
/// the selected output (the ISO *is* the deliverable — see `output_is_iso_image`).
fn retain_intermediate_iso(keep_iso: bool, output_format: &str) -> bool {
    keep_iso || output_is_iso_image(output_format)
}

// Whether an `output_format == "iso"` rip must be rejected because it was requested in
// single-pass mode: only multi-pass captures a real, whole-disc-scoped ISO.
fn iso_output_needs_multipass(output_format: &str, max_retries: u8) -> bool {
    output_is_iso_image(output_format) && !uses_multipass(max_retries)
}

// Multipass recovery-loop STRATEGY DECISIONS live in `freemkv-engine` (`multipass.rs`),
// shared with the CLI and GUI; the rest are reached only by this module's tests.
use freemkv_engine::plan_passes;
#[cfg(test)]
use freemkv_engine::{
    PatchDecision, bad_sector_statuses, end_of_recovery_promotion, patch_made_progress,
    patch_pass_decision, pre_pass_converged, scope_bad_bytes, scope_converged,
};

// Prune the disc-sized intermediate ISO and mapfile sidecar on a successful multipass
// completion, unless `keep_iso` is set. Shared by both completion routes.
fn prune_intermediate_iso(
    device: &str,
    iso_path: &std::path::Path,
    mapfile_path: &std::path::Path,
    max_retries: u8,
    keep_iso: bool,
) {
    if !uses_multipass(max_retries) || keep_iso {
        return;
    }
    let Some(staging_dir) = iso_path.parent() else {
        return;
    };
    let Some(pruned) =
        staging::prune_unless_replan_required(staging_dir, &[iso_path, mapfile_path])
    else {
        return;
    };
    // A lingering mapfile could be misread as a partial rip by the resume classifier on
    // next startup, so any unexpected removal error is surfaced, not swallowed.
    for (path, result) in pruned {
        let what = if path == iso_path { "ISO" } else { "mapfile" };
        match result {
            Ok(()) if path == iso_path => {
                crate::server::log::device_log(device, "Pruned intermediate ISO")
            }
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => crate::server::log::device_log(device, &format!("{what} prune warning: {e}")),
        }
    }
}

/// What the orchestrator must do with a mux outcome, decided from the header
/// phase alone.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum HeaderPhase<'a> {
    /// An output file was opened — carry on to the normal completion path
    /// (loss gate, fsync, `.done` / `.review`, `.completed`).
    Produced,
    /// No output was opened and no reason was recorded: a clean stop during the
    /// header read. Leave the staging dir resumable, write no marker.
    ResumableStop,
    /// No output was opened and the mux recorded why: the stream is
    /// structurally unusable. Quarantine (`.failed`) and surface it.
    Failed(&'a str),
}

// Route a mux outcome by its header phase. Folded into one predicate
// so `output_opened` is consulted EXACTLY once (a double-test bug
// previously sent a successful mux down the no-output path — rule 1).
fn header_phase_disposition(output_opened: bool, finalize_error: Option<&str>) -> HeaderPhase<'_> {
    match finalize_error {
        _ if output_opened => HeaderPhase::Produced,
        Some(reason) => HeaderPhase::Failed(reason),
        None => HeaderPhase::ResumableStop,
    }
}

// Does `on_read_error` mean "skip bad sectors" (zero-fill) or "stop"?
// Only `"skip"` enables concealment; anything else leaves errors
// surfacing on `/api/state` instead of being buried as complete.
fn skip_read_errors(on_read_error: &str) -> bool {
    on_read_error == "skip"
}

// Log prefix / status / last_error for a mux with `completed == false`: finalize_error (failed)
// > read_error (error) > neither (idle).
fn incomplete_mux_status(
    finalize_error: Option<&str>,
    read_error: Option<&str>,
) -> (String, String, Option<String>) {
    if let Some(reason) = finalize_error {
        (
            format!("Failed (mux finalize): {reason}"),
            "failed".to_string(),
            Some(format!("mux finalize failed: {reason}")),
        )
    } else if let Some(cause) = read_error {
        (
            format!("Failed (read error): {cause}"),
            "error".to_string(),
            Some(format!("rip stopped: read error — {cause}")),
        )
    } else {
        ("Stopped".to_string(), "idle".to_string(), None)
    }
}

// Operator-facing message for the "encrypted disc, no usable keys" failure, dispatched from the
// whole disc (prefers `css_error` over `aacs_error` when both could apply).
fn keyless_failure_message(disc: &libfreemkv::Disc) -> String {
    keyless_failure_message_for(disc.css_error.as_ref(), disc.aacs_error.as_ref())
}

// Whether the scan's key resolve asks the online key service, so the tile says
// "Communicating with online keyserver": online mode only, never for a DVD's CSS.
fn announces_online_resolve(
    cfg: &Config,
    disc: &libfreemkv::Disc,
    scope: &libfreemkv::keys::KeyScope,
) -> bool {
    crate::server::keysource::uses_online(cfg)
        && !matches!(disc.format, libfreemkv::DiscFormat::Dvd)
        && *scope != libfreemkv::keys::KeyScope::None
}

// What a deferral that waiting alone cannot end tells the operator to do. The mux worker takes
// a `queued` image up again when the key settings or the keydb change; any other needs a resume.
fn deferred_until_fixed(queued: bool) -> &'static str {
    if queued {
        "Staging preserved; it muxes by itself once the key settings or the keydb are fixed."
    } else {
        "Staging preserved; resume the rip to mux once the cause above is fixed."
    }
}

// (log line, state reason) for the resume path's keyless mux deferral, from the resume
// decode's verdict (`decode_reach`); probes only when that decode made no HTTP answer.
// A terminal verdict won't clear by waiting, so it must not promise an automatic mux.
pub(crate) fn deferred_keyless_texts(
    cfg: &Config,
    disc: &libfreemkv::Disc,
    decode_reach: Option<crate::server::keysource::ServiceReachability>,
    queued: bool,
) -> (String, String) {
    const LEAD: &str = "Ripped to ISO — no keys, mux deferred";
    let reach = crate::server::keysource::uses_online(cfg).then(|| {
        decode_reach.unwrap_or_else(|| crate::server::keysource::probe_online_reachability(cfg))
    });
    // A 422 here is not terminal: the ISO is kept, and a later key-DB update may bring the key.
    let terminal = reach
        .filter(|r| *r != crate::server::keysource::ServiceReachability::NoKeyForDisc)
        .and_then(key_service_no_key_reason);
    if let Some(reason) = terminal {
        return (
            format!("{LEAD}: {reason}\n{}", deferred_until_fixed(queued)),
            format!("{LEAD}: {reason}"),
        );
    }
    let msg = match reach {
        Some(crate::server::keysource::ServiceReachability::NoKeyForDisc) => {
            KEY_SERVICE_NO_KEY_DEFERRED.to_string()
        }
        r => r
            .and_then(key_service_transient_status)
            .unwrap_or_else(|| keyless_failure_message(disc)),
    };
    (
        format!(
            "{msg}\n{LEAD}. Staging preserved; will mux automatically once keys are available."
        ),
        format!("{LEAD}. {msg}"),
    )
}

// The key source failure `e` (its code and what to do) as the resume path's (log line, state
// reason), with the HTTP status when the resolve got one. As in `deferred_keyless_texts`, only
// a failure that can pass by itself promises an automatic mux.
pub(crate) fn deferred_source_failure_texts(
    e: &libfreemkv::Error,
    decode_reach: Option<crate::server::keysource::ServiceReachability>,
    queued: bool,
) -> (String, String) {
    use libfreemkv::error as c;
    let status = decode_reach
        .and_then(|r| r.http_status())
        .map(|code| format!(" (service replied HTTP {code})"))
        .unwrap_or_default();
    let reason = format!(
        "Ripped to ISO — no keys, mux deferred. {}{status}",
        aacs_failure_message(Some(e))
    );
    let passes = c::key_service_may_recover(e.code()) || e.code() == c::E_KEY_SERVICE_RATE_LIMITED;
    let next = if passes {
        "Staging preserved; will mux automatically once keys are available."
    } else {
        deferred_until_fixed(queued)
    };
    (format!("{reason}\n{next}"), reason)
}

/// CSS-over-AACS priority dispatch, split out from [`keyless_failure_message`]
/// so the `.or()` ordering (css_error preferred when both are set, and
/// consulted at all) is unit-testable without constructing a full `Disc`.
fn keyless_failure_message_for(
    css_error: Option<&libfreemkv::Error>,
    aacs_error: Option<&libfreemkv::Error>,
) -> String {
    aacs_failure_message(css_error.or(aacs_error))
}

// User-facing message for the "encrypted disc, no keys resolved" failure, dispatched code-based
// on `Disc::aacs_error`. Render format: `Error: E<code> <message>` via `error_line`.
fn aacs_failure_message(err: Option<&libfreemkv::Error>) -> String {
    use libfreemkv::error as ec;

    // CssKeyMissing is a CSS (DVD) crack failure, not an AACS resolution
    // failure — surface it with CSS-specific messaging before the AACS
    // numeric dispatch so the operator isn't pointed at a key source.
    if let Some(libfreemkv::Error::CssKeyMissing) = err {
        return error_line(
            ec::E_CSS_KEY_MISSING,
            "Could not unscramble the disc. This is a CSS-protected disc and no title \
             key could be recovered. The disc may be damaged or use an unsupported \
             protection variant.",
        );
    }

    // KeydbLoad is a structural pre-condition, not an AACS resolution failure —
    // handle it before the numeric dispatch. `path` is either the sentinel
    // (nothing configured) or a real path that failed to load (include it).
    if let Some(libfreemkv::Error::KeydbLoad { path }) = err {
        const KEYDB_SENTINEL: &str = "<no keydb in search paths>";
        if path == KEYDB_SENTINEL {
            return error_line(
                ec::E_KEYDB_LOAD,
                "No keys are available. Configure a key source in Settings.",
            );
        }
        return error_line(
            ec::E_KEYDB_LOAD,
            &format!(
                "A configured key source failed to load: {path}. Check that the path \
                 exists and is readable."
            ),
        );
    }

    let Some(e) = err else {
        // Defensive fallback. scan_with always sets aacs_error when
        // encrypted && aacs.is_none(); if we land here something is
        // structurally off (e.g. callers building Disc by hand).
        return "This disc is encrypted and no keys were found. Check the key source \
                in Settings."
            .to_string();
    };

    let code = e.code();
    match code {
        // E7000 — generic "everything tried, nothing worked" catch-all.
        ec::E_AACS_NO_KEYS => error_line(
            code,
            "No keys are available for this disc. It could not be resolved and no key \
             derivation path worked.",
        ),

        // Host cert rejected by the drive's HRL (codes 7003/7007/7015).
        // "Update keys" intentionally NOT suggested — the key source has the
        // cert, the drive HRL is blocking it; fresh keys don't change cert content.
        ec::E_AACS_CERT_REJECTED | ec::E_AACS_KEY_REJECTED | ec::E_AACS_HOST_CERT_REJECTED => {
            error_line(
                code,
                "The drive rejected every available host certificate. The drive needs a \
             firmware unrevoke or raw-read mode to rip this disc.",
            )
        }

        // The drive's own certificate failed: no host certificate can help.
        ec::E_AACS_CERT_VERIFY => error_line(
            code,
            "The drive's own AACS certificate could not be verified, so no host certificate \
             can unlock it. Try another drive.",
        ),

        // Drive does not support raw-read mode AND no host certs are
        // available for cert auth. Distinct from cert-rejected
        // because we never got far enough to attempt cert exchange.
        ec::E_AACS_RAW_READ_UNSUPPORTED => error_line(
            code,
            "The drive does not support raw-read mode and no usable host certificate \
             is available. This drive cannot rip this disc.",
        ),

        // VID retrieval failed (cert path: 7009/7010; raw-read path: 7017).
        // Either way the disc isn't in any key source, or Path 1 would have hit first.
        ec::E_AACS_VID_READ | ec::E_AACS_VID_MAC | ec::E_AACS_VID_UNAVAILABLE => error_line(
            code,
            "The drive did not return the disc Volume ID during AACS authentication, \
             so keys could not be derived and the disc could not be resolved.",
        ),

        // MK derivation failed. VID succeeded but no media key in the key
        // source walks this disc's MKB (7011) and no further fallback is
        // available (7018).
        ec::E_AACS_DATA_KEY | ec::E_AACS_MK_UNAVAILABLE => error_line(
            code,
            "The Volume ID was read, but no media key from any key source unlocks this \
             disc's media key block.",
        ),

        // Disc-hash lookup in a key source missed and no other path is
        // available. Typically downstream of VID being unavailable so
        // the derivation paths short-circuit.
        ec::E_AACS_VUK_NOT_IN_KEYDB => error_line(
            code,
            "This disc could not be resolved. Its disc hash was not found in any key \
             source.",
        ),

        // No host cert available — OEM auth can't run with nothing to
        // authenticate with. Distinct from cert-rejected: there a cert
        // existed but was HRL-blocked; here none was present.
        ec::E_AACS_NO_HOST_CERT => error_line(
            code,
            "No host certificate is available, so the OEM authentication route cannot \
             run.",
        ),

        // Drive identity didn't match any bundled profile, so the
        // per-drive CDB templates needed for the OEM VID route aren't
        // available.
        ec::E_DRIVE_PROFILE_MISSING => error_line(
            code,
            "This drive is not in the profile database, so the OEM Volume ID route \
             cannot run.",
        ),

        // Drive profile is present but carries no VID-retrieval CDB
        // template (older profile entry, or a drive class without an OEM
        // VID path).
        ec::E_VID_CDB_UNAVAILABLE => error_line(
            code,
            "This drive's profile has no Volume ID command (it is an older profile), \
             so the OEM Volume ID route cannot run.",
        ),

        // Key-SOURCE failures: the source never answered, so they must not read
        // as "no key". The status-less residual — where autorip holds the HTTP
        // status, `key_service_no_key_reason` reports that and beats these.
        ec::E_KEY_SERVICE_UNAVAILABLE => error_line(
            code,
            "The online key service did not answer, so nothing is known yet about \
             whether this disc has a key. Check the key-service address in Settings \
             and your network connection, then try again.",
        ),

        ec::E_KEY_SERVICE_UNAUTHORIZED => error_line(
            code,
            "The online key service rejected the credentials configured for it, so it \
             never looked for a key. Fix the key-service access token in Settings — \
             waiting will not help.",
        ),

        ec::E_KEY_SERVICE_RATE_LIMITED => error_line(
            code,
            "The online key service is refusing requests for now because too many have \
             been sent, so it never looked for a key. Wait a while and try again.",
        ),

        ec::E_KEY_SERVICE_URL_INVALID => error_line(
            code,
            "The key-service address in Settings is not usable, so the online key service \
             was not contacted and never looked for a key. Enter the address again; it \
             must start with https://.",
        ),

        ec::E_KEY_SERVICE_TOKEN_INVALID => error_line(
            code,
            "The key-service access token in Settings has characters that cannot be sent, \
             so the online key service was not contacted and never looked for a key. Enter \
             the token again.",
        ),

        ec::E_KEY_SERVICE_HOST_NOT_FOUND => error_line(
            code,
            "The online key service's address could not be found, so it was not contacted \
             and never looked for a key. Check the key-service address in Settings and \
             your network's DNS, then try again.",
        ),

        ec::E_KEY_SERVICE_TLS => error_line(
            code,
            "A secure connection to the online key service could not be made, so it never \
             looked for a key. Check for a proxy, VPN or firewall in the way, and that \
             this machine's clock is right.",
        ),

        ec::E_KEY_SERVICE_TIMEOUT => error_line(
            code,
            "The online key service did not answer in time, so nothing is known yet about \
             whether this disc has a key. Check your network connection, then try again.",
        ),

        ec::E_KEY_SERVICE_SERVER_ERROR => error_line(
            code,
            "The online key service failed with an error of its own and did not answer \
             whether this disc has a key. Wait a few minutes and try again.",
        ),

        ec::E_KEY_SERVICE_BAD_REPLY => error_line(
            code,
            "The online key service sent something that could not be read and did not \
             answer whether this disc has a key. Check the key-service address in \
             Settings, then try again.",
        ),

        ec::E_AACS_KEY_FILE_UNREADABLE => error_line(
            code,
            "This disc's AACS key file (Unit_Key_RO.inf) is missing or could not be read, \
             so no key can be checked against it. Clean the disc and try again; if it still \
             fails, the disc may be damaged.",
        ),

        // KU §3.2 up-front refusals: no key source holds a key that opens the content.
        ec::E_NO_DISC_KEY | ec::E_WHOLE_DISC_KEY_MISSING => error_line(
            code,
            "No key source has a key that opens this disc's content. Add or update a \
             key source in Settings.",
        ),

        ec::E_AACS_VID_NEEDS_DISC => error_line(code, VID_NEEDS_DISC_MESSAGE),

        // Host certs were offered, but every one failed a local check before any
        // drive round-trip — a key source problem, not a rejection (distinct from
        // E_AACS_NO_HOST_CERT: certs WERE present here).
        ec::E_AACS_NO_USABLE_HOST_CERT => error_line(
            code,
            "Host certificates were found in your key sources, but none of them is \
             usable. Refresh your key database and try again.",
        ),

        // Any other code (other 7xxx, or a non-AACS code on the aacs_error slot):
        // the shared catalog's line for it, never a generic one.
        _ => format!("Error: {}", catalog_message(e)),
    }
}

/// E7034 in words: the keys need the disc's Volume ID, which is read from the disc and
/// never saved (J6), so only the disc can finish the mux.
pub(crate) const VID_NEEDS_DISC_MESSAGE: &str = "Insert the disc to finish. This disc's keys \
     can only be finished with its Volume ID, which is read from the disc and never saved. \
     The ripped image is kept; inserting the disc muxes it without re-reading it.";

/// E7034 as the device tile and the mux worker's card show it (one string, so the card
/// de-dupes across ticks).
pub(crate) fn vid_needs_disc_text() -> String {
    format!(
        "E{} {VID_NEEDS_DISC_MESSAGE}",
        libfreemkv::error::E_AACS_VID_NEEDS_DISC
    )
}

// Render a user-facing error line in the locked rc.6 format:
// `Error: E<code> <message>`. Single source of the format so every
// operator-facing string in this module renders identically.
fn error_line(code: u16, message: &str) -> String {
    format!("Error: E{code} {message}")
}

// Strip the leading `Error: E<code> ` prefix from an `error_line`
// string, returning just the plain-English message (e.g. for the
// key-readiness tile). Unchanged if the prefix isn't present.
fn strip_error_prefix(s: &str) -> &str {
    let Some(rest) = s.strip_prefix("Error: E") else {
        return s;
    };
    // Skip the numeric code, then the single separating space.
    let after_code = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    after_code.strip_prefix(' ').unwrap_or(s)
}

// Operator-facing message for the multipass disk-space preflight failure; NOT a libfreemkv
// `Error`, rendered as-is in the UI banner.
fn disk_space_preflight_message(required: u64, staging: &str, avail: u64) -> String {
    format!(
        "Insufficient staging disk space — need ≥ {:.1} GiB free at {} (remaining disc image plus planned mux output estimate), have {:.1} GiB. Free up space or set Staging Directory in Settings to a larger volume.",
        required as f64 / BYTES_PER_GIB,
        staging,
        avail as f64 / BYTES_PER_GIB,
    )
}

// Truthy-only opt-out for AUTORIP_SKIP_DISKCHECK: `0`/`false`/empty keep the check on.
fn skip_diskcheck_value(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        let v = v.trim();
        v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes")
    })
}

// Unswept bytes of a resumable image, or None (fresh estimate) when the mapfile is
// missing/unreadable, sized for another disc, or the ISO on disk is truncated.
fn resume_remaining_iso_bytes(
    mapfile_path: &std::path::Path,
    iso_path: &std::path::Path,
    bytes_total_disc: u64,
) -> Option<u64> {
    freemkv_engine::Mapfile::load(mapfile_path)
        .ok()
        .filter(|map| {
            map.total_size() == bytes_total_disc
                && iso_path
                    .metadata()
                    .is_ok_and(|metadata| metadata.len() >= bytes_total_disc)
        })
        .map(|map| map.stats().bytes_nontried)
}

fn disk_space_required_bytes(
    capacity_bytes: u64,
    title_bytes: u64,
    remaining_iso_bytes: Option<u64>,
) -> u64 {
    remaining_iso_bytes
        .unwrap_or(capacity_bytes)
        .min(capacity_bytes)
        .saturating_add(title_bytes)
}

// Short English label for a non-SCSI libfreemkv error variant, used
// in `format_pass_error`'s no-sense arm. `None` defers to the shared catalog.
fn non_scsi_error_label(e: &libfreemkv::Error) -> Option<&'static str> {
    use libfreemkv::Error;
    Some(match e {
        Error::Halted => "rip stopped by user",
        Error::MapfileInvalid { .. } => "recovery mapfile invalid",
        Error::DiscRead { .. } => "disc read error",
        Error::DecryptFailed => "decryption failed",
        Error::NoStreams => "no playable streams on disc",
        Error::DiscCapacityOverflow | Error::DiscCapacityMalformed => {
            "drive reported unusable disc capacity"
        }
        _ => return None,
    })
}

// What the operator can do about a MEDIUM ERROR: this message reports an operation that
// already failed, so nothing is skipped or retried on its own.
const MEDIA_DAMAGE_ACTION: &str = "clean the disc and retry the rip";

// The tile's `last_error` when Pass 1 fails: the translated cause, never a strategy id.
fn pass1_last_error(e: &libfreemkv::Error) -> String {
    format_pass_error("Pass 1", e)
}

// Translate a libfreemkv read-error into a user-facing /api/state last_error message (sector
// location + plain-English cause).
fn format_pass_error(pass_label: &str, e: &libfreemkv::Error) -> String {
    // Pull sector + sense out of the structured error variants.
    let sector = match e {
        libfreemkv::Error::DiscRead { sector, .. } => Some(*sector),
        _ => None,
    };
    let sense = e.scsi_sense();

    let location = match sector {
        Some(s) => format!(
            " at {:.1} GB (sector {})",
            (s as f64 * 2048.0) / 1_000_000_000.0,
            s
        ),
        None => String::new(),
    };

    let Some(sense) = sense else {
        // Non-SCSI error: libfreemkv's Display is code-only (e.g. "E6010"
        // for Halted). For IoError use the inner io::Error message; for
        // other variants, a short English label or the catalog line names what failed.
        let detail = match e {
            libfreemkv::Error::IoError { source } => source.to_string(),
            other => match non_scsi_error_label(other) {
                Some(label) => format!("{other} ({label})"),
                None => catalog_message(other),
            },
        };
        return format!("{}{} failed: {}", pass_label, location, detail);
    };

    // SCSI sense-key reference (SPC-4 §4.5):
    //   2 NOT_READY, 3 MEDIUM_ERROR, 4 HARDWARE_ERROR,
    //   5 ILLEGAL_REQUEST, 6 UNIT_ATTENTION, 7 DATA_PROTECT, ...
    let (cause, action) = match (sense.sense_key, sense.asc) {
        // MEDIUM_ERROR — physical media damage.
        (3, 0x11) => ("bad sector (media damage)", MEDIA_DAMAGE_ACTION),
        (3, 0x02) | (3, 0x03) => (
            "head positioning failure (media damage)",
            MEDIA_DAMAGE_ACTION,
        ),
        (3, _) => ("media error (physical damage)", MEDIA_DAMAGE_ACTION),
        // HARDWARE_ERROR — drive firmware-level fault.
        (4, 0x3E) => (
            "drive firmware unresponsive (LOGICAL UNIT NOT CONFIGURED)",
            "power-cycle the drive and retry the rip",
        ),
        (4, _) => (
            "drive hardware error",
            "power-cycle the drive and retry the rip",
        ),
        // ILLEGAL_REQUEST — drive refuses the command. Almost
        // always wedge-state on this drive class.
        (5, 0x24) => (
            "drive rejected command (Invalid Field in CDB — wedge state)",
            "power-cycle the drive and retry the rip",
        ),
        (5, _) => (
            "drive rejected command",
            "power-cycle the drive and retry the rip",
        ),
        // NOT_READY — usually transient, but if we got here it's
        // persistent enough that retries already failed.
        (2, _) => (
            "drive reports not ready",
            "wait a few seconds and retry; if it persists, power-cycle the drive",
        ),
        _ => (
            "drive read error",
            "see autorip logs for the full SCSI sense breakdown",
        ),
    };

    format!("{}{} failed: {} — {}", pass_label, location, cause, action)
}

// Render a libfreemkv setup/scan/mux error as a plain-English, operator-facing line for
// `last_error`/the device log, without leaking a raw `E####` code.
fn format_lib_error(phase: &str, e: &libfreemkv::Error) -> String {
    use libfreemkv::Error;

    // The operator line drops the code and sense, so the log keeps the raw error.
    tracing::warn!(phase, code = e.code(), error = ?e, "library error behind the operator message");

    // Drive read failures carry SCSI sense — reuse the sense decoder so the
    // operator gets the same "media damage / power-cycle the drive" guidance
    // the pass-error path produces, rather than a bare sector dump.
    if e.scsi_sense().is_some() {
        return format_pass_error(phase, e);
    }

    let detail = match e {
        // ── Drive / device layer (1xxx) ───────────────────────────────
        Error::DeviceNotFound { .. } => {
            "the drive could not be found. It may have been unplugged or moved to a \
             different device path — check the connection and rescan."
        }
        Error::DevicePermission { .. } => {
            "autorip is not allowed to access the drive. The container needs \
             `privileged: true` and `/dev:/dev` mounted — verify the compose file."
        }
        Error::DeviceNotReady { .. } => {
            "the drive is not ready. Make sure a disc is loaded and seated, wait a few \
             seconds, then retry."
        }
        Error::DeviceResetFailed { .. } | Error::DeviceLocked { .. } => {
            "the drive is wedged and could not be reset. Eject the disc and \
             power-cycle the drive, then retry."
        }
        Error::ScsiInterfaceUnavailable { .. } | Error::IoKitPluginFailed { .. } => {
            "autorip could not open a command channel to the drive. The container \
             needs `privileged: true` and `/dev:/dev` — verify the compose file, then \
             restart the container."
        }
        Error::UnsupportedDrive { .. } | Error::ProfileParse => {
            "this drive model is not supported for ripping."
        }
        Error::UnsupportedPlatform { .. } | Error::PlatformNotImplemented { .. } => {
            "this operation is not supported on this platform."
        }

        // ── Unlock / signature (3xxx) ─────────────────────────────────
        Error::UnlockFailed | Error::SignatureMismatch { .. } => {
            "the drive could not be unlocked for raw reads. It may need a firmware \
             flash or a supported drive to rip this disc."
        }

        // ── SCSI / IO without sense data ──────────────────────────────
        Error::ScsiError { .. } | Error::InvalidCdbLength { .. } => {
            "the drive returned a command error. Eject the disc and power-cycle the \
             drive, then retry."
        }
        Error::IoError { source } => return format!("{phase} failed: {source}"),

        // ── Disc structure / scan (6xxx) ──────────────────────────────
        Error::DiscRead { .. } => {
            "the disc could not be read. It may be dirty, scratched, or unreadable in \
             this drive — clean the disc and retry, or try another drive."
        }
        Error::UdfNotFound { .. } => {
            "no filesystem was found on the disc. It may be blank, unfinalized, or not \
             a video disc."
        }
        Error::MplsParse | Error::ClpiParse | Error::IfoParse | Error::DiscTitleRange { .. } => {
            "the disc's title structure could not be read. The disc may be damaged or \
             use an unsupported layout."
        }
        Error::NoStreams => {
            "no playable video was found on the disc. It may be damaged or not a \
             standard video disc."
        }
        Error::MkvInvalid => "the muxed output is not a valid MKV file.",
        Error::Mp4Invalid => "the source MP4 file is malformed or truncated.",
        Error::ImageScoped { .. } => {
            "the saved disc image does not hold every sector of the titles being muxed \
             (its rip read only part of them). Re-insert the disc to finish the rip, or \
             start a fresh rip."
        }
        Error::ImageTruncated { .. }
        | Error::ImageEndsBeforeRead { .. }
        | Error::ShortImageRead { .. } => {
            "the saved disc image is shorter than the disc (truncated, or the staging \
             volume ran out of space). Check staging free space, then start a fresh rip."
        }
        Error::Halted => "the rip was stopped.",
        Error::MapfileInvalid { .. } => {
            "the recovery map for a previous attempt is corrupt. Start a fresh rip to \
             rebuild it."
        }

        // ── Decryption (7xxx) — defer to the AACS/CSS humanizer ────────
        Error::DecryptFailed
        | Error::AacsKeyFileUnreadable
        | Error::AacsNoUsableHostCert
        | Error::CssKeyMissing
        | Error::CssAuthFailed
        | Error::NoDiscKey { .. }
        | Error::WholeDiscKeyMissing
        | Error::AacsVidNeedsDisc
        | Error::KeyServiceUnavailable
        | Error::KeyServiceUnauthorized
        | Error::KeyServiceRateLimited
        | Error::KeyServiceUrlInvalid
        | Error::KeyServiceTokenInvalid
        | Error::KeyServiceHostNotFound
        | Error::KeyServiceTls
        | Error::KeyServiceTimeout
        | Error::KeyServiceServerError
        | Error::KeyServiceBadReply => {
            return format!(
                "{phase} failed: {}",
                strip_error_prefix(&aacs_failure_message(Some(e)))
            );
        }

        // ── Mux / output (9xxx) ───────────────────────────────────────
        Error::IsoTooLarge { .. } | Error::DiscCapacityOverflow | Error::DiscCapacityMalformed => {
            "the drive reported an unusable disc capacity. Clean the disc and retry, or \
             try another drive."
        }
        Error::NoMetadata => "the disc carries no usable metadata.",
        Error::MuxEmpty => {
            "the disc produced no output. It may be damaged or contain no playable \
             video."
        }
        Error::HevcParamParse
        | Error::PesInvalidMagic
        | Error::PesFrameTooLarge { .. }
        | Error::PesTrackTooLarge { .. }
        | Error::MuxTrackRange { .. }
        | Error::M2tsPacketMalformed => {
            "the disc's video stream could not be parsed for muxing. The source may be \
             damaged or use an unsupported encoding."
        }
        Error::DemuxThreadPanicked
        | Error::PipelineJoinTimeout
        | Error::PipelineConsumerPanicked
        | Error::PipelineConsumerGone
        | Error::SweepConsumerGone => {
            "the mux pipeline failed unexpectedly. Retry the rip; if it persists, \
             enable debug logging via /api/debug and report it."
        }

        // Any other variant: the shared catalog's line for its code, never a generic one.
        _ => return format!("{phase} failed: {}", catalog_message(e)),
    };

    format!("{phase} failed: {detail}")
}

// The shared catalog's line for `e`, code first (`E6022 This image …`), with the error's own
// data as `{detail}`. Every published code has an entry, so no failure reads as "unexpected".
pub(crate) fn catalog_message(e: &libfreemkv::Error) -> String {
    let code = e.code();
    let shown = e.to_string();
    let detail = shown
        .strip_prefix(&format!("E{code}"))
        .map(|rest| rest.trim_start_matches(':').trim())
        .unwrap_or("");
    let msg = freemkv_i18n::error_message_with(u32::from(code), detail);
    format!("E{code} {}", msg.strip_prefix("Error: ").unwrap_or(&msg))
}

// Open a drive during transport-failure recovery with exponential backoff; `None` once
// exhausted or stopped. TODO(step1-followup): not yet folded into DiscSession::recover.
fn open_drive_with_backoff(
    device: &str,
    attempt: u32,
    path: &str,
    transport_recovery_delay_secs: u64,
) -> Option<libfreemkv::Drive> {
    let halt = device_halt(device).unwrap_or_default();
    for retry in 0..3 {
        match open_rip_drive(path, &halt) {
            Ok(d) => return Some(d),
            Err(e) if retry < 2 => {
                let backoff_secs = transport_recovery_delay_secs * (1u64 << retry);
                crate::server::log::device_log(
                    device,
                    &format!(
                        "Pass 1 attempt {attempt}: Drive::open({}) failed, retrying in {}s: error={} sense_key={:?} ASC={:?}",
                        path,
                        backoff_secs,
                        e.code(),
                        e.scsi_sense().map(|s| s.sense_key),
                        e.scsi_sense().map(|s| s.asc)
                    ),
                );
                if !wait_unless_stopped(device, std::time::Duration::from_secs(backoff_secs)) {
                    crate::server::log::device_log(
                        device,
                        &format!("Pass 1 attempt {attempt}: Drive::open retry cancelled (halt)"),
                    );
                    return None;
                }
            }
            Err(e) => {
                crate::server::log::device_log(
                    device,
                    &format!(
                        "Pass 1 attempt {attempt}: Drive::open({}) failed strategy=transport_failure_recovery error={} sense_key={:?} ASC={:?} — recovery path exhausted",
                        path,
                        e.code(),
                        e.scsi_sense().map(|s| s.sense_key),
                        e.scsi_sense().map(|s| s.asc)
                    ),
                );

                let failure_category = if e.code() == 4000 {
                    "SCSI_ERROR"
                } else if e.code() >= 1000 && e.code() < 2000 {
                    "DEVICE_ERROR"
                } else {
                    &format!("ERROR_CODE_{}", e.code())
                };

                crate::server::log::device_log(
                    device,
                    &format!(
                        "STRATEGY_FAILURE: transport_failure_recovery FAILED at Drive::open category={} error_code={}",
                        failure_category,
                        e.code()
                    ),
                );

                return None;
            }
        }
    }

    // Unreachable: the loop either returns Some on success or None on the
    // final Err arm. Treat any fall-through as exhausted.
    None
}

// Emit the post-`Drive::init` failure diagnostic for a transport
// recovery re-open: ILLEGAL REQUEST (ASC=0x20) means wedged firmware
// (USER_ACTION_REQUIRED), else a plain STRATEGY_FAILURE.
fn log_init_recovery_failure(device: &str, e: &libfreemkv::Error) {
    let is_wedged_firmware =
        e.code() == 4000 && e.scsi_sense().map(|s| s.asc == 0x20).unwrap_or(false);

    if is_wedged_firmware {
        crate::server::log::device_log(
            device,
            "STRATEGY_FAILURE: transport_failure_recovery FAILED at Drive::init with ILLEGAL_REQUEST (ASC=0x20) — drive firmware wedged",
        );
        crate::server::log::device_log(
            device,
            "USER_ACTION_REQUIRED: Eject disc and physically power-cycle USB optical drive to clear firmware state before retrying",
        );
    } else {
        let failure_category = if e.code() == 4000 {
            "SCSI_ERROR".to_string()
        } else {
            format!("ERROR_CODE_{}", e.code())
        };

        crate::server::log::device_log(
            device,
            &format!(
                "STRATEGY_FAILURE: transport_failure_recovery FAILED at Drive::init category={} error_code={}",
                failure_category,
                e.code()
            ),
        );
    }
}

#[cfg(test)]
#[path = "mod_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "mod_held_eject_tests.rs"]
mod held_eject_tests;

#[cfg(test)]
#[path = "mod_key_retry_tests.rs"]
mod key_retry_tests;

#[cfg(test)]
#[path = "mod_staging_hold_tests.rs"]
mod staging_hold_tests;
#[cfg(test)]
#[path = "mod_staging_scope_tests.rs"]
mod staging_scope_tests;

#[cfg(test)]
#[path = "mod_insert_tick_tests.rs"]
mod insert_tick_tests;

#[cfg(test)]
#[path = "mod_poll_presence_tests.rs"]
mod poll_presence_tests;

#[cfg(test)]
#[path = "mod_reinsert_tests.rs"]
mod reinsert_tests;

#[cfg(test)]
#[path = "mod_teardown_poison_tests.rs"]
mod teardown_poison_tests;

#[cfg(test)]
#[path = "mod_tv_plan_tests.rs"]
mod tv_plan_tests;

#[cfg(test)]
#[path = "mod_selection_guard_tests.rs"]
mod selection_guard_tests;

#[cfg(test)]
#[path = "mod_metadata_transaction_tests.rs"]
mod metadata_transaction_tests;

#[cfg(test)]
#[path = "mod_probe_failure_tests.rs"]
mod probe_failure_tests;

#[cfg(test)]
#[path = "mod_quarantine_persist_tests.rs"]
mod quarantine_persist_tests;

#[cfg(test)]
#[path = "mod_capture_review_hold_tests.rs"]
mod capture_review_hold_tests;

#[cfg(test)]
#[path = "mod_stop_and_claim_tests.rs"]
mod stop_and_claim_tests;

#[cfg(test)]
#[path = "mod_synthetic_capture_tests.rs"]
mod synthetic_capture_tests;

#[cfg(test)]
#[path = "mod_synthetic_scan_tests.rs"]
mod synthetic_scan_tests;

#[cfg(test)]
#[path = "mod_error_text_tests.rs"]
mod error_text_tests;

#[cfg(test)]
#[path = "mod_poll_loop_tests.rs"]
mod poll_loop_tests;

#[cfg(test)]
#[path = "mod_test_trace.rs"]
pub(crate) mod test_trace;
