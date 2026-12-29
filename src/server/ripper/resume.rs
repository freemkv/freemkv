//! Resume incomplete muxing from a staged ISO.
//!
//! Companion to `staging::resume_or_quarantine_staging`: that pass
//! classifies staging-dir state after a restart; this module decides
//! what to do with it, remuxing straight from the ISO when Pass 1
//! finished but mux never wrote the final MKV.
//!
//! `classify_resume` is a pure classifier; `resume_remux` is the actor that performs the side
//! effects.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, AtomicU32, AtomicU64};
use std::sync::{Arc, RwLock};

use crate::server::config::Config;
use crate::server::planner::MediaKind;

use super::staging::{self, ResumeAction, StagingResumeHint};

// No live drive at resume time (we mux from a staged ISO), so this probes a non-optical,
// non-existent node on purpose.
const DEFAULT_BATCH_PROBE_PATH: &str = "/dev/null";

/// Classification of a `ResumePreserved` staging hint. Anything that
/// isn't `ResumePreserved` is mapped here too so the orchestrator can
/// fan out a single `match`.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum ResumeClass {
    /// Auto-resume candidate: ISO + mapfile both on disk, mapfile is
    /// `bytes_pending == 0` and the ISO is at least the mapfile's size. No
    /// loss check: `resume_remux` gates loss on the engine's verdict. Carries
    /// the resolved paths so the actor doesn't have to re-walk the directory.
    Remux {
        iso_path: PathBuf,
        mapfile_path: PathBuf,
        /// Sanitized display name — a FILE basename (the staged ISO's
        /// `file_stem()`), NOT the staging subdirectory's name, which
        /// carries the `_2`-style boxset disc suffix that files inside it
        /// never take. Used for the MKV filename, dest URL, and the
        /// `display_name` in `MuxInputs`. The original TMDB-resolved
        /// title isn't available at resume time (no fresh scan_disc
        /// has run yet); the sanitized form is what every other
        /// downstream path keys on anyway.
        display_name: String,
        /// Operator-confidence carried from the fresh-rip hand-off, when
        /// known. `Some(true)` means the rip side already decided the title
        /// is auto-file-worthy (exact match OR an explicit operator
        /// override); `resume_remux` ORs it into its own match check so an
        /// override whose chosen title differs from the disc's own label
        /// isn't second-guessed into `.review`. `None` on the cold
        /// auto-resume path (no hand-off marker, no override concept) —
        /// `resume_remux` then relies on the match check alone.
        title_confident: Option<bool>,
    },
    /// Hint is `ResumePreserved` but doesn't satisfy the auto-resume
    /// criteria. The orchestrator should fall through to the regular
    /// disc-insertion flow (which may itself reuse the partial state
    /// via libfreemkv's sweep_opts.resume on the next Pass 1).
    NotEligible,
    /// Hint was `AlreadyCompleted` — nothing to do. The mover (if
    /// configured) will pick the staged output up when its state.json is in
    /// `StagingState::Done` (a legacy `.done` file is the fallback).
    AlreadyCompleted,
    /// Hint was `AlreadyFailed` / `RestartLoopFailed` — leave it for
    /// the operator. `reason` is forwarded for surfacing in the UI.
    AlreadyFailed { reason: String },
}

/// Pure classifier. No I/O beyond reading the mapfile (which the
/// orchestrator was going to do at mux time anyway). Returns a
/// verdict that fully describes what should happen next.
///
/// `Remux` requires: hint is `ResumePreserved`/`ResumeAbortedLoss` with `has_iso &&
/// has_mapfile`, mapfile loads with `bytes_pending == 0`, and the ISO is at least the
/// mapfile's `bytes_total`. Loss is not checked here (`_abort_on_lost_secs` is unused):
/// `resume_remux` gates it on the engine's title-scoped verdict.
pub fn classify_resume(hint: &StagingResumeHint, _abort_on_lost_secs: u64) -> ResumeClass {
    match &hint.action {
        ResumeAction::AlreadyCompleted => return ResumeClass::AlreadyCompleted,
        ResumeAction::AlreadyFailed { reason } => {
            return ResumeClass::AlreadyFailed {
                reason: reason.clone(),
            };
        }
        ResumeAction::RestartLoopFailed { reason }
        | ResumeAction::HeldUnreadableState { reason } => {
            return ResumeClass::AlreadyFailed {
                reason: reason.clone(),
            };
        }
        // Dir is actively owned/in progress (`.sweeping` sweep running, or
        // `.muxing` mux worker holds it) — the live worker owns the
        // transition; treat as NotEligible and leave it alone.
        ResumeAction::InProgress => return ResumeClass::NotEligible,
        // Both ResumePreserved and ResumeAbortedLoss carry an intact ISO + mapfile
        // and must be re-checked for `Remux` eligibility against the current loss
        // threshold (a repeated over-threshold result eventually goes `.failed`).
        ResumeAction::ResumePreserved { .. } | ResumeAction::ResumeAbortedLoss { .. } => {}
    }
    let (has_iso, has_mapfile) = match &hint.action {
        ResumeAction::ResumePreserved {
            has_iso,
            has_mapfile,
            ..
        }
        | ResumeAction::ResumeAbortedLoss {
            has_iso,
            has_mapfile,
            ..
        } => (*has_iso, *has_mapfile),
        _ => return ResumeClass::NotEligible,
    };
    if !has_iso || !has_mapfile {
        return ResumeClass::NotEligible;
    }

    // Resolve the ISO + mapfile filenames by walking the dir. The
    // staging-snapshot booleans tell us they exist but not their names.
    let (iso_path, mapfile_path) = match find_iso_and_mapfile(&hint.dir) {
        Some(p) => p,
        None => return ResumeClass::NotEligible,
    };

    // Mapfile load. A corrupt mapfile means the post-Pass-1 state is
    // ambiguous — fall back to a full re-rip.
    let map = match freemkv_engine::Mapfile::load(&mapfile_path) {
        Ok(m) => m,
        Err(e) => {
            // Don't swallow this: a corrupt/unreadable mapfile silently
            // demotes resume to a full re-rip, which looks like the
            // resume logic "just didn't fire". Make it observable.
            tracing::warn!(
                mapfile = %mapfile_path.display(),
                error = %e,
                "resume: mapfile load failed; classifying as not-eligible (full re-rip)"
            );
            return ResumeClass::NotEligible;
        }
    };
    // No Volume ID is read from the mapfile: it holds only its fingerprint (J6), and the
    // resume's keys resolve in memory (see `resume_staged_keys`).
    let stats = map.stats();

    // ISO-size validation. The `bytes_pending==0` and coverage gates below both
    // trust the mapfile's `bytes_total`. If that total is short of the real
    // on-disk ISO size, the image is truncated/incomplete — reject and re-sweep fresh.
    match std::fs::metadata(&iso_path) {
        Ok(meta) if meta.len() < stats.bytes_total => {
            tracing::warn!(
                iso = %iso_path.display(),
                iso_len = meta.len(),
                bytes_total = stats.bytes_total,
                "resume: ISO is shorter than mapfile total_size; classifying as not-eligible (fresh sweep)"
            );
            return ResumeClass::NotEligible;
        }
        Ok(_) => {}
        Err(e) => {
            tracing::warn!(
                iso = %iso_path.display(),
                error = %e,
                "resume: cannot stat ISO; classifying as not-eligible (fresh sweep)"
            );
            return ResumeClass::NotEligible;
        }
    }

    if stats.bytes_pending != 0 {
        // Pass 1 didn't fully settle the disc (some sectors still
        // NonTried / NonTrimmed / NonScraped) — let the regular rip
        // path resume sweep + retry instead of jumping to mux.
        return ResumeClass::NotEligible;
    }

    // The ISO's OWN stem, not the staging dir's name. `rip_disc` builds every
    // file inside a staging dir from `sanitize_path_compact(display_name)`.
    // A stem-less ISO would point delete_partial_output at a dotfile; bail loudly instead.
    let display_name = match iso_path.file_stem() {
        Some(n) => n.to_string_lossy().into_owned(),
        None => {
            tracing::warn!(iso = %iso_path.display(), "resume: staged ISO has no file_stem component; not eligible");
            return ResumeClass::NotEligible;
        }
    };

    ResumeClass::Remux {
        iso_path,
        mapfile_path,
        display_name,
        // Cold auto-resume from preserved staging: no `.ripped` hand-off
        // and no operator-override concept here, so confidence is unknown.
        // resume_remux falls back to its own match check.
        title_confident: None,
    }
}

// Walk a staging dir and find the unique .iso plus its matching mapfile
// (<iso>.mapfile). None if there's no ISO, >1 ISO (ambiguous), or no
// mapfile keyed to that exact ISO name (avoids read_dir-order bugs).
pub(super) fn find_iso_and_mapfile(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut isos: Vec<PathBuf> = Vec::new();
    let mut mapfiles: Vec<PathBuf> = Vec::new();
    let read_dir_iter = match std::fs::read_dir(dir) {
        Ok(iter) => iter,
        Err(e) => {
            tracing::warn!(
                dir = %dir.display(),
                error = %e,
                "resume: read_dir failed (NFS ESTALE or missing dir?) — \
                 staging contents unknown, not resuming from this dir"
            );
            return None;
        }
    };
    for entry in read_dir_iter {
        // Don't `.flatten()` away per-entry errors: a partial NFS
        // degradation can error on individual DirEntry I/O while the dir
        // per-entry defense in `snapshot_staging_disc` (staging.rs).
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                tracing::warn!(
                    dir = %dir.display(),
                    error = %e,
                    "resume: read_dir entry errored (partial NFS degradation?) — \
                     staging contents unknown, not resuming from this dir"
                );
                return None;
            }
        };
        let p = entry.path();
        let name = match p.file_name() {
            Some(n) => n.to_string_lossy().into_owned(),
            None => continue,
        };
        if name.ends_with(".mapfile") {
            mapfiles.push(p);
        } else if name.ends_with(".iso") {
            isos.push(p);
        }
    }
    // Exactly one ISO, or we can't say which staging artefact is the
    // real one — refuse to guess.
    if isos.len() != 1 {
        if isos.len() > 1 {
            tracing::warn!(
                dir = %dir.display(),
                count = isos.len(),
                "resume: multiple .iso files in staging dir — ambiguous, not resuming"
            );
        }
        return None;
    }
    let iso = isos.into_iter().next()?;
    let iso_name = iso.file_name()?.to_string_lossy().into_owned();
    // Canonical mapfile is `<iso-name>.mapfile` (the orchestrator names
    // it `<sanitized>.iso.mapfile`). Match exactly on that.
    let want = format!("{}.mapfile", iso_name);
    let mapfile = mapfiles.into_iter().find(|m| {
        m.file_name()
            .map(|n| n.to_string_lossy() == want.as_str())
            .unwrap_or(false)
    })?;
    Some((iso, mapfile))
}

/// Delete the partial MKV (or `.m2ts`) at `<dir>/<sanitized>.<ext>`.
/// Best-effort: missing file is success, any other error is logged
/// and ignored — the mux step will overwrite whatever's there.
///
/// Extracted as a free function so the unit test can exercise it
/// without touching `scan_image` or `mux_iso`.
pub fn delete_partial_output(staging_disc_dir: &Path, sanitized_name: &str) {
    for ext in ["mkv", "mk3d", "m2ts"] {
        let p = staging_disc_dir.join(format!("{}.{}", sanitized_name, ext));
        match std::fs::remove_file(&p) {
            Ok(_) => tracing::info!(path = %p.display(), "removed partial mux output for resume"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                tracing::warn!(path = %p.display(), error = %e, "could not delete partial mux output (continuing)")
            }
        }
    }
}

// Reset device to a terminal idle/error UI state at any early-return site in resume_remux,
// before or after "ripping" was set (un-sticks the "already ripping" API gate either way).
fn reset_status_after_ripping(
    device: &str,
    terminal_status: &str,
    display_name: &str,
    disc_format: &str,
    duration: &str,
    last_error: Option<String>,
) {
    let err = last_error.unwrap_or_default();
    super::update_state(
        device,
        super::RipState {
            device: device.to_string(),
            status: terminal_status.to_string(),
            disc_present: true,
            disc_name: display_name.to_string(),
            disc_format: disc_format.to_string(),
            duration: duration.to_string(),
            last_error: err,
            ..Default::default()
        },
    );
}

// Fill the success half of a MuxHandoffOutcome from the `_mux` done state: its display
// fields, the bad-ranges drilldown (recomputed from the mapfile) and the COMBINED sweep +
// mux-time loss, so the origin device's done card matches the `_mux` and fresh-rip cards.
fn apply_success_fields(outcome: &mut MuxHandoffOutcome, rs: &super::RipState) {
    outcome.codecs = rs.codecs.clone();
    outcome.duration = rs.duration.clone();
    outcome.output_file = rs.output_file.clone();
    outcome.bad_ranges = rs.bad_ranges.clone();
    outcome.bad_ranges_truncated = rs.bad_ranges_truncated;
    outcome.lost_video_secs = rs.lost_video_secs;
    outcome.errors = rs.errors;
    outcome.total_lost_ms = rs.total_lost_ms;
    outcome.main_lost_ms = rs.main_lost_ms;
}

// Fill the NON-success half of a MuxHandoffOutcome from the terminal `_mux` state. Retryability
// comes from the recorded `failure_deferred` bit, never inferred from status text.
fn apply_failure_fields(outcome: &mut MuxHandoffOutcome, rs: &super::RipState) {
    if rs.last_error.is_empty() {
        return;
    }
    outcome.failure_reason = Some(rs.last_error.clone());
    outcome.failure_retryable = rs.failure_deferred;
    // Carry the structural-finalize distinction the worker's quarantine gates
    // on: a deferral is never a finalize failure, and a resumable read error
    // sets neither, leaving it re-muxable.
    outcome.failure_finalize = rs.failure_finalize;
    outcome.failure_space = rs.failure_space;
}

// Quarantine an incomplete-mux staging dir iff the mux died on a structural finalize failure
// (terminal; re-mux would reproduce it). Returns whether the `.failed` write landed.
fn quarantine_incomplete_mux(staging_dir: &Path, finalize_error: Option<&str>) -> bool {
    match finalize_error {
        Some(finalize) => staging::write_failed_marker(staging_dir, finalize),
        None => false,
    }
}

// reset_status_after_ripping for DEFERRAL exits (keys not available yet; staging intact).
// Deferral is recorded on RipState::failure_deferred rather than inferred from status text.
fn defer_status_after_ripping(
    device: &str,
    display_name: &str,
    disc_format: &str,
    duration: &str,
    reason: String,
) {
    reset_status_after_ripping(
        device,
        "idle",
        display_name,
        disc_format,
        duration,
        Some(reason),
    );
    super::update_state_with(device, |s| s.failure_deferred = true);
}

// Every identity-proved title this resume muxes, in image-scan coordinates.
// Missing proof never authorizes title zero, even for legacy single outputs.
pub(super) fn resume_titles(
    disc: &libfreemkv::Disc,
    plan: &[staging::Output],
) -> Result<Vec<usize>, String> {
    let mut titles: Vec<usize> = rebind_resume_outputs(&disc.titles, plan)?
        .iter()
        .map(|o| o.title_index)
        .collect();
    titles.sort_unstable();
    titles.dedup();
    Ok(titles)
}

pub(super) fn resume_primary_output(
    plan: &[staging::Output],
    legacy_filename: String,
) -> staging::Output {
    if let Some(output) = plan.first() {
        return output.clone();
    }
    staging::Output {
        filename: legacy_filename,
        ..Default::default()
    }
}

pub(super) fn validate_resume_outputs(
    titles: &[libfreemkv::DiscTitle],
    plan: &[staging::Output],
) -> Result<(), String> {
    if let Some(output) = plan.iter().find(|output| !is_plain_leaf(&output.filename)) {
        return Err(format!(
            "Saved output {:?} is outside the staging folder; refusing to remux",
            output.filename
        ));
    }
    if let Some(output) = plan
        .iter()
        .find(|output| output.title_index >= titles.len())
    {
        return Err(format!(
            "Saved output {:?} selects unavailable title {}; refusing to substitute another title",
            output.filename, output.title_index
        ));
    }
    Ok(())
}

fn rebind_resume_outputs(
    titles: &[libfreemkv::DiscTitle],
    plan: &[staging::Output],
) -> Result<Vec<staging::Output>, String> {
    if plan.is_empty() {
        return Err("Saved capture has no title identity proof; review its match to replan from the saved ISO".into());
    }
    let identities: Vec<_> = titles
        .iter()
        .map(crate::title_identity::TitleIdentity::of)
        .collect();
    plan.iter().map(|output| {
        let identity = output.title_identity.as_ref().ok_or_else(|| format!(
            "Saved output {:?} predates title identity proof; review its match to replan from the saved ISO",
            output.filename,
        ))?;
        let mut matches = identities.iter().enumerate().filter(|(_, found)| *found == identity);
        let index = match (matches.next(), matches.next()) {
            (Some((index, _)), None) => index,
            _ => return Err(format!("Saved output {:?} has a missing or ambiguous title identity; refusing to substitute another title", output.filename)),
        };
        Ok(staging::Output { title_index: index, ..output.clone() })
    }).collect()
}

// Why a replanned capture cannot be muxed yet. Only sectors the capture never read
// are fixed by inserting the disc; anything else is a staging fault to report.
#[derive(Debug)]
enum ReplanRefusal {
    NeedsDisc(String),
    Unusable(String),
}

fn validate_replanned_capture(
    disc: &libfreemkv::Disc,
    outputs: &[staging::Output],
    iso: &Path,
    mapfile: &Path,
) -> Result<(), ReplanRefusal> {
    use ReplanRefusal::{NeedsDisc, Unusable};
    let titles = resume_titles(disc, outputs).map_err(Unusable)?;
    if !titles_captured(disc, &titles, iso, mapfile).map_err(Unusable)? {
        return Err(NeedsDisc("the corrected episode plan needs sectors not captured yet; insert the same disc and resume to read them".into()));
    }
    Ok(())
}

// Whether the capture read every sector `titles` mux from: an MKV capture that discards its
// ISO sweeps only its plan's titles (`mkv_staging_scope`).
fn titles_captured(
    disc: &libfreemkv::Disc,
    titles: &[usize],
    iso: &Path,
    mapfile: &Path,
) -> Result<bool, String> {
    let map = freemkv_engine::Mapfile::load(mapfile)
        .map_err(|e| format!("the saved recovery map could not be read: {e}"))?;
    let mut reader = libfreemkv::FileSectorSource::open(iso)
        .map_err(|e| format!("the saved disc image could not be opened: {e}"))?;
    let ranges = disc
        .mkv_staging_ranges(&mut reader, titles)
        .map_err(|e| format!("the saved disc image could not be read: {e}"))?;
    let missing = map.ranges_with(&[freemkv_engine::SectorStatus::NonTried]);
    Ok(!ranges.iter().any(|&(start, count)| {
        let start = u64::from(start) * 2048;
        let end = start + u64::from(count) * 2048;
        end > map.total_size()
            || missing
                .iter()
                .any(|&(p, n)| p < end && p.saturating_add(n) > start)
    }))
}

/// A held capture's saved image: its scanned titles and, per title, whether the sweep read it
/// (only those can be chosen without the disc). Errs when the image is gone or unreadable.
pub(crate) fn held_titles(
    dir: &Path,
    st: &staging::DiscState,
) -> Result<(Vec<libfreemkv::DiscTitle>, Vec<bool>), String> {
    let (iso, mapfile) = if st.iso_path.is_empty() || st.mapfile_path.is_empty() {
        find_iso_and_mapfile(dir).ok_or_else(|| {
            crate::strings::get_or(
                "error.titles.no_image",
                "This rip's saved disc image is no longer in staging, so its titles cannot be listed.",
            )
        })?
    } else {
        (dir.join(&st.iso_path), dir.join(&st.mapfile_path))
    };
    let (disc, _reader) =
        freemkv_engine::scan_image(&freemkv_engine::ImageSource::Iso(iso.clone()))
            .map_err(|e| super::format_lib_error("reading the saved disc image", &e))?;
    let swept = (0..disc.titles.len())
        .map(|title| titles_captured(&disc, &[title], &iso, &mapfile).unwrap_or(false))
        .collect();
    Ok((disc.titles, swept))
}

// A held capture's episode suggestion, limited to titles its sweep captured: anything else
// needs the disc. A suggestion that cannot be checked against the image is kept whole.
pub(super) fn swept_confirm(
    disc: &libfreemkv::Disc,
    confirm: crate::server::planner::EpisodeConfirm,
    iso: &Path,
    mapfile: &Path,
) -> crate::server::planner::EpisodeConfirm {
    let candidates = confirm.titles();
    let swept: Vec<usize> = candidates
        .iter()
        .copied()
        .filter(|&title| titles_captured(disc, &[title], iso, mapfile).unwrap_or(true))
        .collect();
    confirm.within(|title| swept.contains(&title))
}

// A resume's keys, memory only: the inserted disc's up-front set, else the set the process
// that ripped this image resolved at its scan, else the key chain, asked once (with the
// inserted disc's VID, if any). The flag: a drive in hand lent its scan.
fn resume_staged_keys(device: &str, iso: &Path) -> (crate::server::keysource::StagedKeys, bool) {
    use crate::server::keysource::StagedKeys;
    let (drive_keys, drive_vid) = super::session::session_rip_keys(device);
    let from_drive = drive_keys.is_some() || drive_vid.is_some();
    let keys = match drive_keys.or_else(|| crate::server::keysource::rip_keys_for(iso)) {
        Some(set) => StagedKeys::Rip(set),
        None => StagedKeys::Resolve { vid: drive_vid },
    };
    (keys, from_drive)
}

const MUX_STOPPED: &str = "Auto-resume mux stopped by user; staging preserved.";

// A resume a Stop ended before its mux: `line` in the device log, idle, no error.
fn end_stopped(device: &str, display_name: &str, line: &str) {
    crate::server::log::device_log(device, line);
    reset_status_after_ripping(device, "idle", display_name, "", "", None);
}

// Whether the image in `staging_dir` is the mux worker's, which takes it up again by itself.
fn is_queued(staging_dir: &Path) -> bool {
    staging::read_state(staging_dir).is_some_and(|st| st.state == staging::StagingState::Ripped)
}

// E7034: the keys need the disc's Volume ID and no drive supplied it.
fn is_vid_needs_disc(e: &libfreemkv::Error) -> bool {
    matches!(e, libfreemkv::Error::AacsVidNeedsDisc)
}

/// Surface a refused resume open once. E7034 is a hold the mux worker does not retry (the
/// disc finishes it); a key miss or key-source failure defers like a keyless capture; a
/// sidecar that is corrupt or another disc's is terminal (a retry reads the same map); a
/// Stop preserves staging; anything else aborts as before.
fn refuse_resume_open(
    cfg: &Config,
    device: &str,
    display_name: &str,
    (iso_path, staging_dir): (&Path, &Path),
    from_drive: bool,
    e: &libfreemkv::Error,
) {
    let log = |line: &str| crate::server::log::device_log(device, line);
    match e {
        libfreemkv::Error::Halted => {
            let line = "Auto-resume stopped by user while resolving keys; staging preserved.";
            end_stopped(device, display_name, line);
        }
        libfreemkv::Error::AacsVidNeedsDisc => {
            let msg = super::vid_needs_disc_text();
            log(&format!("Auto-resume waiting for the disc: {msg}"));
            reset_status_after_ripping(device, "error", display_name, "", "", Some(msg));
        }
        libfreemkv::Error::MapfileInvalid { kind } if *kind == "disc-mismatch" && from_drive => {
            // The inserted disc, not the image, is wrong: leave the staging alone.
            let msg = "The disc in the drive is not the disc this staged image was ripped \
                       from. Insert the original disc to finish it."
                .to_string();
            log(&format!("Auto-resume aborted: {msg}"));
            reset_status_after_ripping(device, "error", display_name, "", "", Some(msg));
        }
        libfreemkv::Error::MapfileInvalid { .. } => {
            let msg = super::format_lib_error("checking the saved recovery map", e);
            log(&format!("Auto-resume aborted: {msg}"));
            if !staging::write_failed_marker(staging_dir, &msg) {
                log("The terminal quarantine could not be written; staging is unwritable.");
            }
            reset_status_after_ripping(device, "error", display_name, "", "", Some(msg));
        }
        libfreemkv::Error::FmtsKeyMissing => {
            log(
                "Auto-resume: FMTS forensic keys unavailable — mux deferred. Staging \
                 preserved; will mux automatically once keys are available.",
            );
            let reason = "Ripped to ISO — forensic keys unavailable, mux deferred.".to_string();
            defer_status_after_ripping(device, display_name, "", "", reason);
        }
        // A key source that failed says so itself: no scan of the image, no probe.
        e if super::is_key_source_failure_code(e.code()) => {
            let decode_reach = crate::server::keysource::take_online_decode_reachability();
            let (log_line, reason) =
                super::deferred_source_failure_texts(e, decode_reach, is_queued(staging_dir));
            log(&log_line);
            defer_status_after_ripping(device, display_name, "", "", reason);
        }
        e if super::is_key_refusal(e) => {
            let decode_reach = crate::server::keysource::take_online_decode_reachability();
            let halt = super::device_halt(device).unwrap_or_default();
            let scanned = crate::server::keysource::scan_staged(iso_path, &halt);
            let (log_line, reason) = match scanned {
                Ok(disc) => {
                    super::deferred_keyless_texts(cfg, &disc, decode_reach, is_queued(staging_dir))
                }
                Err(libfreemkv::Error::Halted) => {
                    end_stopped(device, display_name, MUX_STOPPED);
                    return;
                }
                Err(_) => {
                    let msg = super::format_lib_error("resolving the disc image's keys", e);
                    (msg.clone(), msg)
                }
            };
            log(&log_line);
            defer_status_after_ripping(device, display_name, "", "", reason);
        }
        e => {
            let msg = super::format_lib_error("reading the saved disc image", e);
            log(&format!("Auto-resume aborted: {msg}"));
            reset_status_after_ripping(device, "error", display_name, "", "", Some(msg));
        }
    }
}

// The done card's codecs: the post-mux STATE value when set, else the pre-mux snapshot.
fn resolve_done_codecs(post_mux_state: Option<String>, pre_mux_snapshot: String) -> String {
    post_mux_state
        .filter(|c| !c.is_empty())
        .unwrap_or(pre_mux_snapshot)
}

// Handle a durability-gate (fsync) failure on the resume mux output. Caps the _mux worker's
// re-dispatch loop via.restart_count/RESTART_LIMIT the same way resume_or_quarantine_staging
// does.
fn handle_resume_fsync_failure(device: &str, staging_dir: &Path, output_desc: &str) -> bool {
    let count = staging::increment_restart_count(staging_dir).unwrap_or_else(|e| {
        // A failed counter bump must not green-light an infinite loop, but it
        // also can't know the true count — log and treat as below-limit so the
        // next tick re-reads/re-bumps from disk rather than quarantining blindly.
        tracing::warn!(
            staging = %staging_dir.display(),
            error = %e,
            "resume: failed to bump .restart_count after fsync failure"
        );
        0
    });
    if count >= staging::RESTART_LIMIT {
        let reason =
            format!("{output_desc} fsync failed repeatedly ({count} attempts); giving up",);
        crate::server::log::device_log(
            device,
            &format!("Auto-resume: {reason} — quarantining staging (.failed)."),
        );
        // Consult the terminal-write return. If it did NOT land (unwritable
        // staging), do NOT tear down the restart cap and do NOT drop `.ripped`:
        // preserved-for-retry, which is what it actually is.
        if !staging::write_failed_marker(staging_dir, &reason) {
            crate::server::log::syslog(&format!(
                "Auto-resume fsync-failure quarantine FAILED to persist (state.json write error) — {} will keep retrying until the staging mount recovers",
                staging_dir.display()
            ));
            crate::server::log::device_log(
                device,
                &format!(
                    "Auto-resume: {reason}, but the terminal quarantine could NOT be written (staging unwritable) — restart cap preserved; will retry until the mount recovers."
                ),
            );
            // Raise the same operator card the muxer site raises for its own
            // dropped terminal-write (`persist_terminal_mux_quarantine` in
            // `check_and_mux`, so it has no downstream card without this call.
            if device != "_mux" {
                crate::server::muxer::record_error(
                    &staging_dir.to_string_lossy(),
                    &reason,
                    "the terminal quarantine could not be written to state.json (staging mount full / unwritable); auto-resume will keep retrying until the mount recovers — free space or fix permissions on the staging share",
                );
            }
            return false;
        }
        staging::clear_restart_count(staging_dir);
        // Drop the `.ripped` hand-off so the mux worker can't re-queue this
        // now-terminal dir (belt-and-suspenders with the `.failed` guard).
        if let Err(e) = crate::server::muxer::delete_marker(staging_dir) {
            tracing::warn!(
                staging = %staging_dir.display(),
                error = %e,
                "resume: failed to delete .ripped after fsync-failure quarantine; .failed guard prevents re-mux"
            );
        }
        true
    } else {
        false
    }
}

// Raise the operator card `handle_resume_fsync_failure` raises for its own
// dropped terminal-write, on a dropped `.aborted-loss` write — so a
// persistent write failure can't cause silent infinite re-dispatch.
fn record_loss_abort_write_failure(device: &str, staging_dir: &Path, reason: &str) {
    crate::server::log::syslog(&format!(
        "Auto-resume loss-abort quarantine FAILED to persist (state.json write error) — {} will keep retrying until the staging mount recovers",
        staging_dir.display()
    ));
    if device != "_mux" {
        crate::server::muxer::record_error(
            &staging_dir.to_string_lossy(),
            reason,
            "the loss-abort quarantine could not be written to state.json (staging mount full / unwritable); auto-resume will keep retrying until the mount recovers — free space or fix permissions on the staging share",
        );
    }
}

// Hold a dir whose state.json exists but can't be read: leave staging (ISO, partial
// output, the bad state.json) untouched and surface it, since the recorded deliverable
// plan (movie vs. TV episodes) is unknown and a guess would prune the ISO.
fn hold_unreadable_plan(
    device: &str,
    staging_dir: &Path,
    display_name: &str,
    why: &staging::StateUnreadable,
) {
    let reason = why.held_reason();
    crate::server::log::device_log(
        device,
        &format!(
            "{}{} — not re-muxing, since the deliverable plan (movie vs. TV episodes) is unknown. Staging and the ISO are kept ({}).",
            staging::STATE_HELD_PREFIX,
            why.log_text(),
            staging_dir.display()
        ),
    );
    if device != "_mux" {
        crate::server::muxer::record_error(&staging_dir.to_string_lossy(), &reason, why.hint());
    }
    reset_status_after_ripping(device, "error", display_name, "", "", Some(reason));
}

// How long a resume waits for another rip, mux or delivery to release its job.
const LEASE_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

// The outcome of waiting for a job's lease.
pub(super) enum LeaseWait<'a> {
    /// Owned; `waited` when another owner held it first (its classification may be stale).
    Acquired {
        guard: std::sync::MutexGuard<'a, ()>,
        waited: bool,
    },
    /// Stop or shutdown landed while waiting.
    Stopped,
    /// Still held after `max`.
    Busy,
}

// Wait up to `max` for `lease`, giving up at once on the device's Stop or shutdown.
pub(super) fn wait_for_job_lease<'a>(
    device: &str,
    lease: &'a std::sync::Mutex<()>,
    max: std::time::Duration,
) -> LeaseWait<'a> {
    let deadline = std::time::Instant::now() + max;
    let mut waited = false;
    loop {
        match lease.try_lock() {
            Ok(guard) => return LeaseWait::Acquired { guard, waited },
            Err(std::sync::TryLockError::Poisoned(e)) => {
                return LeaseWait::Acquired {
                    guard: e.into_inner(),
                    waited,
                };
            }
            Err(std::sync::TryLockError::WouldBlock) => note_lease_waiter(device),
        }
        let stopped = super::device_halt(device).is_some_and(|h| h.is_cancelled())
            || crate::server::SHUTDOWN.load(std::sync::atomic::Ordering::Relaxed);
        if stopped {
            return LeaseWait::Stopped;
        }
        if std::time::Instant::now() >= deadline {
            return LeaseWait::Busy;
        }
        waited = true;
        std::thread::sleep(libfreemkv::halt::WAIT_SLICE);
    }
}

// Why a resume gave up waiting for its job: the mux worker's own wording on `_mux`.
fn lease_busy_message(device: &str) -> String {
    if device == "_mux" {
        crate::strings::get_or(
            "error.staging.mux_job_busy",
            "A drive is using this rip's staging job right now; it was not muxed and stays staged.",
        )
    } else {
        super::JOB_BUSY_REFUSED.to_string()
    }
}

/// What a resume classified a job by: its lifecycle, its state file as written, and the
/// capture files' sizes. A Start over that fails back to the same lifecycle still moves
/// the state file and drops the capture.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct JobFingerprint {
    state: Option<staging::StagingState>,
    state_file: Option<(u64, Option<std::time::SystemTime>)>,
    iso: Option<u64>,
    mapfile: Option<u64>,
}

pub(super) fn job_fingerprint(staging_dir: &Path, iso: &Path, mapfile: &Path) -> JobFingerprint {
    let size = |p: &Path| std::fs::metadata(p).ok().map(|m| m.len());
    JobFingerprint {
        state: staging::read_state(staging_dir).map(|s| s.state),
        state_file: std::fs::metadata(staging_dir.join(staging::STATE_FILE))
            .ok()
            .map(|m| (m.len(), m.modified().ok())),
        iso: size(iso),
        mapfile: size(mapfile),
    }
}

// Whether a job a resume waited for changed meanwhile (the other drive's mux finished it,
// or a Start over wiped it), so the resume's classification no longer holds.
pub(super) fn changed_while_waiting(before: &JobFingerprint, after: &JobFingerprint) -> bool {
    before != after
}

/// Hold a job in Review for `reason`, its capture and plan kept, and surface it the same way
/// from every path: the device log and a System-tab card with `hint`. A hold that could not
/// be saved says so on the card and in the device log, and is logged. `Ok` once it is saved.
pub(super) fn hold_in_review(
    device: &str,
    (staging_dir, iso, mapfile): (&Path, &Path, &Path),
    reason: &str,
    hint: &str,
) -> std::io::Result<()> {
    crate::server::log::device_log(device, reason);
    let held = staging::hold_title_identity_review(staging_dir, iso, mapfile, reason);
    let hint = match &held {
        Ok(()) => hint.to_string(),
        Err(error) => {
            crate::server::log::device_log(device, &review_unsaved(error));
            crate::server::log::syslog(&format!(
                "Review hold for {} did not persist: {error}",
                staging_dir.display()
            ));
            crate::strings::fmt_or(
                "error.plan.review_unsaved",
                "The review hold could not be saved ({error}); the capture is kept. Fix the staging share, then Resume the disc.",
                &[("error", &error.to_string())],
            )
        }
    };
    crate::server::muxer::record_error(&staging_dir.to_string_lossy(), reason, &hint);
    held
}

fn review_unsaved(error: &std::io::Error) -> String {
    crate::strings::fmt_or(
        "error.plan.review_hold_failed",
        "Could not save the review hold: {error}",
        &[("error", &error.to_string())],
    )
}

// The drive's text for a Review hold: `reason`, and whether the hold could not be saved.
pub(super) fn review_status(reason: &str, held: &std::io::Result<()>) -> String {
    match held {
        Ok(()) => reason.to_string(),
        Err(error) => format!("{reason} {}", review_unsaved(error)),
    }
}

// Hold a resume whose selection only the operator can settle in Review: an episode set to
// confirm (limited to what the capture swept) is kept with the job; a saved pick that no
// longer matches is cleared, so the next resume selects again.
fn hold_resume_selection(
    device: &str,
    paths: (&Path, &Path, &Path),
    display_name: &str,
    (disc, error): (&libfreemkv::Disc, &crate::server::planner::PlanError),
) {
    let (staging_dir, iso, mapfile) = paths;
    hold_plan_for_review(
        device,
        paths,
        display_name,
        super::selection_review_message(error),
    );
    if *error == crate::server::planner::PlanError::PickMismatch {
        staging::mutate_state_if_present(staging_dir, |s| s.title_pick = None);
    }
    let confirm = (error.confirm().cloned()).map(|c| swept_confirm(disc, c, iso, mapfile));
    staging::record_episode_confirm(staging_dir, confirm.as_ref());
    if let Some(confirm) = confirm {
        super::update_state_with(device, |s| s.plan.confirm = Some(confirm));
    }
}

fn hold_plan_for_review(
    device: &str,
    paths: (&Path, &Path, &Path),
    display_name: &str,
    reason: String,
) {
    let hint = crate::strings::get_or(
        "error.plan.review_retained",
        "The saved ISO and plan are retained.",
    );
    let held = hold_in_review(device, paths, &reason, &hint);
    let status = review_status(&reason, &held);
    reset_status_after_ripping(device, "error", display_name, "", "", Some(status));
}

// The superseded plan is never delivered; drop its outputs (plain leaves in this job
// only) so they do not hold staging space. `sources` (the capture image and its map,
// an ISO output's only file) are never deleted.
pub(super) fn remove_superseded_outputs(
    device: &str,
    staging_dir: &Path,
    old: &[staging::Output],
    new: &[staging::Output],
    sources: &[&Path],
) {
    let is_source = |leaf: &str| {
        sources.iter().any(|p| {
            p.file_name()
                .is_some_and(|n| n == std::ffi::OsStr::new(leaf))
        })
    };
    for old in old {
        if is_plain_leaf(&old.filename)
            && !is_source(&old.filename)
            && !new.iter().any(|o| o.filename == old.filename)
        {
            match std::fs::remove_file(staging_dir.join(&old.filename)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    crate::server::log::device_log(
                        device,
                        &format!("superseded output {} was not removed: {e}", old.filename),
                    );
                }
                _ => {}
            }
        }
    }
}

// Whether `name` is a bare file name: no directory part, not `.`/`..`, not empty.
fn is_plain_leaf(name: &str) -> bool {
    Path::new(name).file_name().is_some_and(|n| n == name)
}

// RAII exclusion lock for the cold operator-resume mux path: writes.muxing so a concurrent
// ResumeMode::Wipe can't delete the ISO out from under an in-flight mux.
struct ResumeMuxingGuard<'a> {
    dir: &'a Path,
    /// True when the synthetic `_mux` worker device already owns the lock — we
    /// then neither write nor clear it, leaving the worker's `MuxingGuard` in
    /// sole charge.
    worker_owned: bool,
}

impl<'a> ResumeMuxingGuard<'a> {
    /// Write `.muxing` (unless the `_mux` worker already holds it) and return a
    /// guard that clears it on drop.
    fn acquire(device: &str, dir: &'a Path) -> Self {
        let worker_owned = device == "_mux";
        if !worker_owned {
            staging::write_muxing_marker(dir);
        }
        Self { dir, worker_owned }
    }
}

impl Drop for ResumeMuxingGuard<'_> {
    fn drop(&mut self) {
        if !self.worker_owned {
            staging::clear_muxing_marker(self.dir);
        }
    }
}

// Resume's call-site wiring into the shared title_is_confident policy, pulled out so the
// argument plumbing is unit-testable without a real Disc::scan_image.
fn resume_title_confident(
    tmdb_api_key: &str,
    carried_confident: Option<bool>,
    disc_label: &str,
    title_for_match: &str,
    tmdb_year: u16,
) -> bool {
    super::title_is_confident(
        tmdb_api_key,
        carried_confident.unwrap_or(false),
        disc_label,
        title_for_match,
        tmdb_year,
    )
}

// The loss threshold a resumed rip is judged against, shared by EVERY loss gate in resume_remux
// so the two gates can't independently recompute and diverge.
fn resume_effective_abort(accept_loss: bool, output_format: &str, configured: u64) -> u64 {
    if accept_loss {
        u64::MAX
    } else {
        super::effective_abort_secs(output_format, configured)
    }
}

// Refusal message when staging can't hold the re-mux outputs. Outputs left by an earlier
// attempt are overwritten, so their bytes count as free; unknown free space is not a refusal.
fn remux_space_shortfall(
    required: u64,
    existing_output_bytes: u64,
    avail: Option<u64>,
    staging: &str,
) -> Option<String> {
    let avail = avail?;
    if avail.saturating_add(existing_output_bytes) >= required {
        return None;
    }
    let gib = |b: u64| b as f64 / crate::server::util::BYTES_PER_GIB;
    Some(format!(
        "Not enough staging disk space to mux the saved disc image — need ≥ {:.1} GiB free at {} for the planned outputs, have {:.1} GiB. Free up space or set Staging Directory in Settings to a larger volume; the disc image is kept for a retry.",
        gib(required.saturating_sub(existing_output_bytes)),
        staging,
        gib(avail),
    ))
}

// The re-mux space check: planned outputs (ISO already staged) vs free space at the dir.
// Returns (required bytes, operator message) when staging is too full.
fn remux_space_refusal(
    cfg: &Config,
    staging_dir: &Path,
    titles: &[libfreemkv::DiscTitle],
    plan_outputs: &[staging::Output],
) -> Option<(u64, String)> {
    let fanout: Vec<usize> = if !plan_outputs.is_empty() {
        plan_outputs.iter().map(|o| o.title_index).collect()
    } else {
        Vec::new()
    };
    let primary_index = plan_outputs.first().map_or(0, |o| o.title_index);
    let primary = titles.get(primary_index).map(|t| t.size_bytes).unwrap_or(0);
    let required = super::mux_reserve_for(cfg, titles, &fanout, primary);
    let existing: u64 = plan_outputs
        .iter()
        .filter_map(|o| staging_dir.join(&o.filename).metadata().ok())
        .fold(0u64, |acc, m| acc.saturating_add(m.len()));
    let label = staging_dir.to_string_lossy();
    let avail = staging::staging_free_bytes(&label);
    remux_space_shortfall(required, existing, avail, &label).map(|msg| (required, msg))
}

// Last refused `required` per staging dir, so a persistently full disk logs once.
static SPACE_REFUSED: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<PathBuf, u64>>,
> = std::sync::LazyLock::new(Default::default);

// True when this refusal is new for the dir (first, or a different requirement).
fn note_space_refusal(staging_dir: &Path, required: u64) -> bool {
    SPACE_REFUSED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(staging_dir.to_path_buf(), required)
        != Some(required)
}

fn forget_space_refusal(staging_dir: &Path) {
    SPACE_REFUSED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(staging_dir);
}

pub(super) fn check_resume_state(saved: &staging::DiscState) -> Result<(), String> {
    if saved.reset_in_progress {
        return Err("Capture reset is incomplete; finish Start over before resuming. Staging is held unchanged.".into());
    }
    Ok(())
}

// Adopt the capture's format before selection, replanning or muxing.
fn resume_config(mut cfg: Config, saved: Option<&staging::DiscState>) -> Result<Config, String> {
    let Some(saved) = saved else { return Ok(cfg) };
    if let Some(format) = &saved.output_format {
        cfg.output_format.clone_from(format);
        return Ok(cfg);
    }
    // Untagged network captures also have MKV-shaped names, so keep the current
    // explicit network setting; empty legacy plans carry no format evidence.
    // Both cases must remain compatible with the caller's format selection.
    if cfg.output_format == "network" || saved.outputs.is_empty() {
        return Ok(cfg);
    }
    let mut inferred = None;
    for output in &saved.outputs {
        let format = match Path::new(&output.filename)
            .extension().and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase).as_deref()
        {
            Some("mkv" | "mk3d") => "mkv",
            Some("m2ts") => "m2ts",
            Some("iso") => "iso",
            _ => return Err("Saved output format is unknown; review this capture before resuming. The saved image and outputs are unchanged.".into()),
        };
        if inferred.is_some_and(|previous| previous != format) {
            return Err("Saved outputs disagree on output format; review this capture before resuming. The saved image and outputs are unchanged.".into());
        }
        inferred = Some(format);
    }
    if let Some(format) = inferred {
        cfg.output_format = format.to_string();
    }
    Ok(cfg)
}

fn resume_destination(cfg: &Config, output_path: &str) -> String {
    super::destination_url(&cfg.output_format, &cfg.network_target, output_path)
}

pub(super) fn check_resume_selection(
    titles: &[libfreemkv::DiscTitle],
    cfg: &Config,
    request: &crate::server::planner::TitleRequest,
    has_plan: bool,
    replan_required: bool,
) -> Result<(), crate::server::planner::PlanError> {
    use crate::server::planner::PlanError;
    // A saved deliverable plan is already explicit. Do not replace it using
    // newly scanned evidence; only a missing or invalidated plan is selected.
    if has_plan && !replan_required {
        return Ok(());
    }
    // Planned from the captured image: the capture's ISO/single-pass gates do not apply.
    match request.run(cfg, titles, crate::server::planner::ScopeMode::Mux) {
        Err(error @ (PlanError::Selection(_) | PlanError::PickMismatch)) => Err(error),
        _ => Ok(()),
    }
}

// The request a resume plans with: the job's resolved metadata and title pick, reading the
// drive's `label` too; a legacy dir without `state.json` has only the scan's TMDB `kind`.
pub(super) fn resume_request(
    saved: Option<&staging::DiscState>,
    titles: &[libfreemkv::DiscTitle],
    kind: MediaKind,
    label: &str,
) -> crate::server::planner::TitleRequest {
    use crate::server::planner::{MediaMetadata, TitleRequest};
    match saved {
        Some(saved) => {
            let mut saved = saved.clone();
            if saved.labels().iter().all(|l| l.is_empty()) {
                saved.disc_label = label.to_string();
            }
            saved.title_request(titles)
        }
        None => {
            let matched = MediaMetadata {
                kind: Some(kind),
                ..MediaMetadata::default()
            };
            let media = MediaMetadata::resolve(&MediaMetadata::default(), Some(&matched), &[label]);
            TitleRequest::new(media, None, titles)
        }
    }
}

pub fn resume_remux(cfg: &Arc<RwLock<Config>>, device: &str, classification: ResumeClass) {
    resume_remux_within(
        cfg,
        device,
        classification,
        LEASE_WAIT,
        crate::server::library::arbiter::claim_for_rip,
    );
}

// `resume_remux` waiting at most `lease_wait` for the job; the mux slot (`claim_slot`,
// which stops a Library remux) is taken only once the job is this resume's to mux.
fn resume_remux_within<S>(
    cfg: &Arc<RwLock<Config>>,
    device: &str,
    classification: ResumeClass,
    lease_wait: std::time::Duration,
    claim_slot: impl FnOnce() -> S,
) {
    let ResumeClass::Remux {
        iso_path,
        mapfile_path,
        display_name,
        title_confident: carried_confident,
    } = classification
    else {
        // Caller bug — should never happen. Log loudly so a future
        // refactor catches it.
        tracing::error!(
            device = %device,
            "resume_remux called with non-Remux classification"
        );
        return;
    };

    let _keys_release = ReleaseKeysWhenSettled(&iso_path);
    // The one Stop token of this resume, for its job wait, image scan, key resolve and every
    // mux (those look it up by device). A Stop that already landed on it counts.
    let halt = super::session::adopt_halt(device);
    let _halt_registration = HaltRegistration(device);

    // Archive the prior session's per-device log so the live log shows only this
    // resumed-mux operation (as scan_disc / fresh-rip do); otherwise it interleaves
    // with the prior scan's log, making errors hard to correlate.
    crate::server::log::archive_device_log(device);

    let cfg_read = match cfg.read() {
        Ok(c) => c.clone(),
        Err(_) => {
            // status="ripping" is not set yet here so there is no stuck
            // gate, but leave a trace so the silently-vanished resume is
            // diagnosable instead of disappearing with zero explanation.
            crate::server::log::device_log(device, "Auto-resume aborted: config lock poisoned");
            let msg =
                "internal error: the settings lock is poisoned — restart the server".to_string();
            reset_status_after_ripping(device, "idle", &display_name, "", "", Some(msg));
            return;
        }
    };

    let staging_dir = iso_path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from(&cfg_read.staging_dir));
    let job_lease = staging::job_lease(&staging_dir);
    let fingerprint = || job_fingerprint(&staging_dir, &iso_path, &mapfile_path);
    let before = fingerprint();
    let _job_owner = match wait_for_job_lease(device, &job_lease, lease_wait) {
        LeaseWait::Acquired { guard, waited } => {
            if waited && changed_while_waiting(&before, &fingerprint()) {
                let msg = "this rip changed while another drive or the mux worker finished with it; nothing was re-muxed".to_string();
                crate::server::log::device_log(device, &format!("Auto-resume aborted: {msg}"));
                reset_status_after_ripping(device, "idle", &display_name, "", "", Some(msg));
                return;
            }
            guard
        }
        LeaseWait::Stopped => {
            crate::server::log::device_log(
                device,
                "Auto-resume stopped while waiting for this disc's staging job; staging preserved.",
            );
            reset_status_after_ripping(device, "idle", &display_name, "", "", None);
            return;
        }
        LeaseWait::Busy => {
            let msg = lease_busy_message(device);
            crate::server::log::device_log(device, &msg);
            reset_status_after_ripping(device, "error", &display_name, "", "", Some(msg));
            return;
        }
    };
    let _mux_slot = claim_slot();

    // The deliverable plan the rip recorded in `state.json` (movie = 1 output;
    // TV = one per episode). Absent = legacy/movie; present-but-unreadable is
    // held, else a TV fanout would deliver as one movie and prune the ISO.
    let mut plan_outputs: Vec<staging::Output> = match staging::read_state_checked(&staging_dir) {
        staging::StateRead::Valid(s) => {
            if let Err(reason) = check_resume_state(&s) {
                reset_status_after_ripping(device, "error", &display_name, "", "", Some(reason));
                return;
            }
            s.outputs
        }
        staging::StateRead::Absent => Vec::new(),
        staging::StateRead::Unreadable(u) => {
            hold_unreadable_plan(device, &staging_dir, &display_name, &u);
            return;
        }
    };
    crate::server::muxer::clear_error_with_prefix(
        &staging_dir.to_string_lossy(),
        staging::STATE_HELD_PREFIX,
    );
    // Every planned output is written and deleted at `<staging>/<filename>`: one that is
    // not a plain file name (a `..`, a separator) would land outside staging.
    if let Some(bad) = plan_outputs.iter().find(|o| !is_plain_leaf(&o.filename)) {
        let msg = format!(
            "this disc's saved plan names an output outside its staging folder ({:?}) — not re-muxing; start a fresh rip",
            bad.filename
        );
        crate::server::log::device_log(device, &format!("Auto-resume aborted: {msg}"));
        reset_status_after_ripping(device, "error", &display_name, "", "", Some(msg));
        return;
    }

    // One-shot operator override: `.accept-loss` makes the abort gates below
    // treat the threshold as unlimited and re-mux the EXISTING ISO. Consumed
    // only at the hand-off (not at entry) so a transient failure doesn't lose it.
    let accept_loss = staging::accept_loss_requested(&staging_dir);
    if accept_loss {
        crate::server::log::device_log(
            device,
            "Operator accepted the recorded loss — delivering the existing rip despite over-threshold damage.",
        );
    }

    crate::server::log::device_log(
        device,
        &format!(
            "Auto-resume: re-muxing ISO from staging ({})",
            staging_dir.display()
        ),
    );

    // Acquire the `.muxing` exclusion lock for this mux. On the cold
    // operator-resume path the dir carries only the ISO and no live worker, so
    // this guard serializes the mux; its Drop clears the marker when done.
    let _muxing_guard = ResumeMuxingGuard::acquire(device, &staging_dir);

    // 2. Keyless structure scan, ended by a Stop, for the cheap gates below
    //    (usable title, staging space) before any key-service round-trip.
    let disc = match crate::server::keysource::scan_staged(&iso_path, &halt) {
        Ok(d) => d,
        Err(libfreemkv::Error::Halted) => {
            end_stopped(device, &display_name, MUX_STOPPED);
            return;
        }
        Err(e) => {
            let msg = super::format_lib_error("reading the saved disc image", &e);
            crate::server::log::device_log(device, &format!("Auto-resume aborted: {msg}"));
            // scan_disc already moved this device to status="scanning"; bailing
            // without the reset below would strand that row. The reason is the
            // worker hand-off's failure card.
            reset_status_after_ripping(device, "idle", &display_name, "", "", Some(msg));
            return;
        }
    };

    if !disc.titles.iter().any(|title| title.duration_secs > 0.0) {
        let reason = "the saved disc image has no usable title (it may be truncated) — start a fresh rip to rebuild it".to_string();
        crate::server::log::device_log(device, &format!("Auto-resume aborted: {reason}"));
        reset_status_after_ripping(device, "idle", &display_name, "", "", Some(reason));
        return;
    }

    // Re-read after the structure scan: metadata can be corrected while it runs.
    // Refuse before deleting partial output, opening keys or committing a plan.
    let saved_state = match staging::read_state_checked(&staging_dir) {
        staging::StateRead::Valid(saved) => {
            if let Err(reason) = check_resume_state(&saved) {
                reset_status_after_ripping(device, "error", &display_name, "", "", Some(reason));
                return;
            }
            Some(*saved)
        }
        staging::StateRead::Absent => None,
        staging::StateRead::Unreadable(why) => {
            hold_unreadable_plan(device, &staging_dir, &display_name, &why);
            return;
        }
    };
    let cfg_read = match resume_config(cfg_read, saved_state.as_ref()) {
        Ok(cfg) => cfg,
        Err(reason) => {
            hold_plan_for_review(
                device,
                (&staging_dir, &iso_path, &mapfile_path),
                &display_name,
                reason,
            );
            return;
        }
    };
    let media_type = saved_state
        .as_ref()
        .map(|s| s.media_type)
        .unwrap_or_else(|| {
            super::STATE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(device)
                .and_then(|s| s.tmdb_media_type)
                .or_else(|| {
                    crate::server::muxer::read_marker(&staging_dir)
                        .ok()
                        .map(|m| m.tmdb_media_type)
                })
                .unwrap_or_default()
        });
    // Only durable capture authority proves that no title/episode selection is
    // needed. A current ISO setting (or a legacy inferred mode) is insufficient.
    let saved_whole_iso = saved_state.as_ref().is_some_and(|s| {
        s.output_format.as_deref() == Some(crate::server::config::OUTPUT_FORMAT_ISO)
    });
    let replan_required = saved_state.as_ref().is_some_and(|s| s.replan_required);
    if let Some(saved) = &saved_state {
        plan_outputs = saved.outputs.clone();
    }
    // The scan's raw label, for a job that saved none.
    let state_label = super::STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(device)
        .map(|s| s.disc_label.clone())
        .unwrap_or_default();
    // What the job is (operator > saved match > labels) and the operator's titles, remapped
    // onto this scan of the image; the replan and every hand-off below file under it.
    let request = resume_request(saved_state.as_ref(), &disc.titles, media_type, &state_label);
    if !saved_whole_iso
        && let Err(error) = check_resume_selection(
            &disc.titles,
            &cfg_read,
            &request,
            !plan_outputs.is_empty(),
            replan_required,
        )
    {
        hold_resume_selection(
            device,
            (&staging_dir, &iso_path, &mapfile_path),
            &display_name,
            (&disc, &error),
        );
        return;
    }

    // Whole-image jobs retain exactly the captured image, regardless of any
    // saved episode fields. The existing index-zero plumbing remains in use.
    if saved_whole_iso {
        plan_outputs = vec![staging::Output {
            filename: iso_path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            ..Default::default()
        }];
    }
    let whole_iso_plan = saved_whole_iso || super::output_is_iso_image(&cfg_read.output_format);
    if let Some(saved) = saved_state.filter(|s| s.replan_required) {
        let outputs = if whole_iso_plan {
            if plan_outputs.is_empty() {
                vec![staging::Output {
                    filename: iso_path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    ..Default::default()
                }]
            } else {
                plan_outputs.clone()
            }
        } else {
            let title = if saved.title.is_empty() {
                &display_name
            } else {
                &saved.title
            };
            let filename = super::staged_output_name(
                title,
                super::output_extension_for(&cfg_read.output_format, &disc),
            );
            let outputs =
                match super::plan_mux_outputs(&disc.titles, &cfg_read, &request, &filename) {
                    Ok(outputs) => outputs,
                    Err(error) => {
                        hold_resume_selection(
                            device,
                            (&staging_dir, &iso_path, &mapfile_path),
                            &display_name,
                            (&disc, &error),
                        );
                        return;
                    }
                };
            match validate_replanned_capture(&disc, &outputs, &iso_path, &mapfile_path) {
                Ok(()) => {}
                Err(ReplanRefusal::NeedsDisc(e)) => {
                    staging::mutate_state_if_present(&staging_dir, |s| s.needs_disc = true);
                    reset_status_after_ripping(device, "idle", &display_name, "", "", Some(e));
                    return;
                }
                Err(ReplanRefusal::Unusable(e)) => {
                    crate::server::log::device_log(device, &format!("Auto-resume aborted: {e}"));
                    crate::server::muxer::record_error(
                        &staging_dir.to_string_lossy(),
                        &e,
                        "The saved ISO, recovery map and outputs are retained; repair staging storage, then retry.",
                    );
                    reset_status_after_ripping(device, "error", &display_name, "", "", Some(e));
                    return;
                }
            }
            outputs
        };
        if let Err(e) =
            staging::save_replanned_outputs(&staging_dir, saved.metadata_revision, outputs.clone())
        {
            reset_status_after_ripping(device, "idle", &display_name, "", "", Some(e.to_string()));
            return;
        }
        if !whole_iso_plan {
            remove_superseded_outputs(
                device,
                &staging_dir,
                &plan_outputs,
                &outputs,
                &[&iso_path, &mapfile_path],
            );
        }
        plan_outputs = outputs;
    }
    // Numeric indices belong to the original drive scan. Rebind the entire plan
    // before keys, partial cleanup or muxing. Whole-disc ISO delivery is exempt.
    if !super::output_is_iso_image(&cfg_read.output_format) {
        plan_outputs = match rebind_resume_outputs(&disc.titles, &plan_outputs) {
            Ok(outputs) => outputs,
            Err(reason) => {
                let reason = format!(
                    "{reason}. Use the Review queue to confirm or change the match and rebuild the plan from the saved ISO. No disc reread is needed."
                );
                let held = hold_in_review(
                    device,
                    (&staging_dir, &iso_path, &mapfile_path),
                    &reason,
                    "The saved ISO and outputs are unchanged. Confirm the match in the Review queue to replan without rereading the disc.",
                );
                let status = review_status(&reason, &held);
                reset_status_after_ripping(device, "error", &display_name, "", "", Some(status));
                return;
            }
        };
    }
    let is_fanout = plan_outputs.len() > 1;
    if let Err(reason) = validate_resume_outputs(&disc.titles, &plan_outputs) {
        reset_status_after_ripping(device, "error", &display_name, "", "", Some(reason));
        return;
    }

    let title_ok = disc
        .titles
        .get(plan_outputs.first().map_or(0, |o| o.title_index))
        .is_some_and(|title| title.duration_secs > 0.0);
    if !title_ok {
        let reason =
            "the saved disc image has no usable selected title; start a fresh rip to rebuild it"
                .to_string();
        reset_status_after_ripping(device, "error", &display_name, "", "", Some(reason));
        return;
    }

    // Tests can inspect the real prepared plan before media/key I/O or cleanup.
    #[cfg(test)]
    if observe_prepared_resume(&cfg_read, &disc, &plan_outputs) {
        return;
    }

    // Selection and replan validation succeeded; only now discard partial mux
    // output. A review refusal above leaves all capture artifacts intact.
    let file_stem = crate::server::util::sanitize_path_compact(&display_name);
    let partial_stem = plan_outputs
        .first()
        .and_then(|o| Path::new(&o.filename).file_stem())
        .and_then(|s| s.to_str())
        .unwrap_or(&file_stem);
    if !saved_whole_iso {
        delete_partial_output(&staging_dir, partial_stem);
    }

    // Space preflight before the key round-trip: a full staging volume must not cost a
    // key-service call per worker tick. Logged once per (dir, required) until it clears.
    if let Some((required, msg)) =
        remux_space_refusal(&cfg_read, &staging_dir, &disc.titles, &plan_outputs)
    {
        if note_space_refusal(&staging_dir, required) {
            crate::server::log::device_log(device, &format!("Auto-resume aborted: {msg}"));
        }
        reset_status_after_ripping(device, "error", &display_name, "", "", Some(msg));
        super::update_state_with(device, |s| s.failure_space = true);
        return;
    }
    forget_space_refusal(&staging_dir);

    // Open the image through the engine. Its keys resolve here, once, for every title
    // this resume muxes (the primary and a TV plan's other episodes), so no later mux of
    // it asks a key source. The Volume ID is never on disk (J6): only a drive has it.
    let titles = if super::output_is_iso_image(&cfg_read.output_format) {
        vec![0] // Whole-disc delivery, not a remux selection.
    } else {
        match resume_titles(&disc, &plan_outputs) {
            Ok(titles) => titles,
            Err(reason) => {
                reset_status_after_ripping(device, "error", &display_name, "", "", Some(reason));
                return;
            }
        }
    };
    let (staged_keys, from_drive) = resume_staged_keys(device, &iso_path);
    let image = match crate::server::keysource::open_staged_image(
        &cfg_read,
        &iso_path,
        disc,
        &titles,
        staged_keys,
        Some(halt.clone()),
    ) {
        Ok(image) => {
            staging::set_needs_disc(&staging_dir, false);
            image
        }
        Err(e) => {
            staging::set_needs_disc(&staging_dir, is_vid_needs_disc(&e));
            let paths = (iso_path.as_path(), staging_dir.as_path());
            refuse_resume_open(&cfg_read, device, &display_name, paths, from_drive, &e);
            return;
        }
    };
    let disc = &image.disc;

    // Loss re-validation against the primary title (the classifier checks no loss).
    // `.get` guards a stale/out-of-range plan index.
    let primary_index = plan_outputs.first().map_or(0, |o| o.title_index);
    let title = match disc.titles.get(primary_index) {
        Some(t) => t.clone(),
        None => {
            crate::server::log::device_log(
                device,
                "Auto-resume aborted: no title after key resolution",
            );
            reset_status_after_ripping(
                device,
                "idle",
                &display_name,
                "",
                "",
                Some("no title after key resolution".to_string()),
            );
            return;
        }
    };
    let title_bytes_per_sec: f64 = freemkv_engine::title_bytes_per_sec(&title);
    // Compute disc_format + duration up front so the abort/early-return
    // paths below can surface them in the UI state (they were previously
    // only available after the mux-build block).
    let disc_format = disc.format.id().to_string();
    let duration = crate::server::util::format_duration_hm(title.duration_secs);
    let map = match freemkv_engine::Mapfile::load(&mapfile_path) {
        Ok(m) => m,
        Err(e) => {
            // The classifier already loaded this mapfile cleanly; a failure here is a
            // TOCTOU (file removed/corrupted/IO error). Abort and let the next pass
            // re-classify against fresh state.
            let msg = format!(
                "Could not read this disc's saved recovery map, so remaining data loss cannot be re-checked — start a fresh rip to rebuild it ({e})."
            );
            crate::server::log::device_log(device, &format!("Auto-resume aborted: {msg}"));
            reset_status_after_ripping(
                device,
                "idle",
                &display_name,
                &disc_format,
                &duration,
                Some(msg),
            );
            return;
        }
    };
    {
        use freemkv_engine::SectorStatus;
        let bad_ranges = map.ranges_with(&[SectorStatus::Unreadable]);
        // Scope the loss exactly as the fresh rip does (whole-disc for ISO output,
        // in-title otherwise) so the two paths reach the same verdict.
        let output_is_iso = super::output_is_iso_image(&cfg_read.output_format);
        // ISO output is whole-disc and must be byte-complete: the per-title
        // tolerance is ignored (forced to 0), matching the fresh-rip gate.
        // `.accept-loss` raises the threshold to unlimited for the override.
        let effective_abort = resume_effective_abort(
            accept_loss,
            &cfg_read.output_format,
            cfg_read.abort_on_lost_secs,
        );
        // The engine's one loss verdict, the same the fresh rip gets.
        let verdict =
            freemkv_engine::loss_verdict(output_is_iso, &[&title], &bad_ranges, effective_abort);
        let lost_secs = if verdict.lost_ms.is_finite() {
            verdict.lost_ms / crate::server::util::MILLIS_PER_SEC
        } else {
            0.0
        };
        if verdict.aborts {
            // "disc loss" for raw ISO (whole-disc scope), "title loss" for a
            // muxed MKV/M2TS (in-title scope) — matching how `lost_secs` was
            // computed just above.
            let scope = if super::output_is_iso_image(&cfg_read.output_format) {
                "disc"
            } else {
                "title"
            };
            crate::server::log::device_log(
                device,
                &format!(
                    "Auto-resume aborted: {scope} loss {:.2}s exceeds threshold {}s",
                    lost_secs, effective_abort
                ),
            );
            // Quarantine to a RESUMABLE `.aborted-loss` exactly as the mux-time loss
            // gate below does: the operator can accept the loss or re-insert the disc
            // for another recovery pass.
            let loss_reason = format!(
                "aborted: {scope} loss {:.2}s exceeds threshold {}s (sweep)",
                lost_secs, effective_abort
            );
            if !staging::mark_aborted_on_loss_reporting_landed(&staging_dir, &loss_reason) {
                record_loss_abort_write_failure(device, &staging_dir, &loss_reason);
            }
            reset_status_after_ripping(
                device,
                "error",
                &display_name,
                &disc_format,
                &duration,
                Some(format!(
                    "{scope} loss {:.2}s exceeds threshold {}s",
                    lost_secs, effective_abort
                )),
            );
            return;
        }
    }

    // 4. Build MuxInputs + run mux exactly as rip_disc does.
    // (`disc_format` + `duration` were computed up front, above.)
    let batch = libfreemkv::disc::detect_max_batch_sectors(DEFAULT_BATCH_PROBE_PATH);

    // Keyless-capture deferral: the ISO was swept raw (no keys), but the MUX needs
    // them. An AACS miss already refused at the open; this catches an uncracked CSS
    // disc, from the rip's key set (the image's disc carries no banked key).
    let undecryptable = matches!(
        freemkv_engine::keys::key_status(disc, &image.keys),
        libfreemkv::keys::DecryptStatus::AacsKeysMissing(_)
            | libfreemkv::keys::DecryptStatus::CssNotCracked(_)
    );
    if undecryptable && !super::output_is_iso_image(&cfg_read.output_format) {
        let decode_reach = crate::server::keysource::take_online_decode_reachability();
        let (log_line, reason) =
            super::deferred_keyless_texts(&cfg_read, disc, decode_reach, is_queued(&staging_dir));
        crate::server::log::device_log(device, &log_line);
        // status="ripping" is not set yet (the update_state further below); record
        // the deferral reason without flagging a hard failure.
        defer_status_after_ripping(device, &display_name, &disc_format, &duration, reason);
        return;
    }

    let output_format = cfg_read.output_format.clone();
    let ext = super::output_extension_for(&output_format, disc);
    // TV fan-out: the primary episode's staging leaf comes from the plan; movies
    // keep the `{sanitized display_name}.{ext}` name.
    let primary_output = resume_primary_output(&plan_outputs, format!("{}.{}", file_stem, ext));
    let filename = primary_output.filename.clone();
    let staging_str = staging_dir.to_string_lossy().into_owned();
    let output_path = format!("{}/{}", staging_str, filename);
    let dest_url = resume_destination(&cfg_read, &output_path);

    let total_bytes = if disc.capacity_bytes > 0 {
        disc.capacity_bytes
    } else {
        title.size_bytes
    };

    super::update_state(
        device,
        super::RipState {
            device: device.to_string(),
            status: "ripping".to_string(),
            disc_present: true,
            disc_name: display_name.clone(),
            disc_format: disc_format.clone(),
            output_file: filename.clone(),
            duration: duration.clone(),
            ..Default::default()
        },
    );

    // Build the DiscStream from the ISO reader (re-open — we consumed
    // `iso_reader` for scan_image; constructing a new one is cheap and
    // gives the mux a clean position-zero handle).
    let iso_reader_for_mux = match libfreemkv::FileSectorSource::open(&iso_path) {
        Ok(r) => r,
        Err(e) => {
            let msg = format!(
                "Could not re-open the saved disc image to finish muxing — the staging file may have been moved or the staging volume is unavailable ({e})."
            );
            crate::server::log::device_log(device, &format!("Auto-resume aborted: {msg}"));
            // Reset from "ripping" (set above) → "error" so the next
            // /api/rip isn't blocked by the "already ripping" gate.
            reset_status_after_ripping(
                device,
                "error",
                &display_name,
                &disc_format,
                &duration,
                Some(msg),
            );
            return;
        }
    };
    // Sweep damage snapshot, re-derived from the mapfile and scoped to the
    // title being muxed.
    let sweep_damage_for_resume = {
        use freemkv_engine::SectorStatus;
        let (bad_ranges, num_bad_ranges, bad_ranges_truncated, total_lost_ms, largest_gap_ms) =
            super::state::build_bad_ranges(&map, &title, title_bytes_per_sec);
        let main_title_bad = map.ranges_with(&[SectorStatus::Unreadable]);
        let main_title_bad_bytes = libfreemkv::disc::bytes_bad_in_title(&title, &main_title_bad);
        let main_lost_ms = if title_bytes_per_sec > 0.0 {
            main_title_bad_bytes as f64 * crate::server::util::MILLIS_PER_SEC / title_bytes_per_sec
        } else {
            0.0
        };
        let errors = (map.stats().bytes_unreadable / crate::server::util::SECTOR_BYTES) as u32;
        super::mux::SweepDamageSnapshot {
            errors,
            total_lost_ms,
            main_lost_ms,
            bad_ranges,
            num_bad_ranges,
            bad_ranges_truncated,
            largest_gap_ms,
        }
    };

    // Clone before move into MuxInputs so the done-state update below
    // can carry sweep damage into the terminal RipState.
    let done_sweep_damage = sweep_damage_for_resume.clone();

    // The pre-opened `iso_reader_for_mux` above is a reachability/permission
    // probe only; the engine mux (inside `mux_iso`) opens its own reader.
    drop(iso_reader_for_mux);

    // Progress + watchdog atomics shared between this function's terminal-state
    // updates, the engine mux sink, and `mux_iso`'s `MuxAtomics`.
    let latest_bytes_read = Arc::new(AtomicU64::new(0));
    let rip_last_lba = Arc::new(AtomicU64::new(0));
    let rip_current_batch = Arc::new(AtomicU16::new(batch));
    let wd_last_frame = Arc::new(AtomicU64::new(crate::server::util::epoch_secs()));
    let mux_input_errors = Arc::new(AtomicU32::new(0));

    // The resume mux runs through the engine (via `mux::mux_iso`) exactly like
    // the fresh multipass path; the Err arm keeps the deferral semantics.
    let iso_src = super::mux::IsoMuxSource {
        image: &image,
        title_index: primary_index,
    };

    // TMDB metadata source of truth: the DURABLE on-disk `.ripped` marker, NOT
    // in-memory STATE — STATE is populated by the fresh-rip scan and is EMPTY on
    // a cold operator-resume, so the durable marker is what we read from.
    let state_tmdb = super::STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(device)
        .cloned();
    let marker_tmdb = crate::server::muxer::read_marker(&staging_dir).ok();
    let state_codecs = state_tmdb
        .as_ref()
        .map(|rs| rs.codecs.clone())
        .unwrap_or_default();
    // The kind, season and disc the hand-off files under are the plan's (`request`).
    let (tmdb_title, tmdb_year, tmdb_poster, tmdb_overview) = match &marker_tmdb {
        Some(m) => (
            m.tmdb_title.clone(),
            m.tmdb_year,
            m.tmdb_poster.clone(),
            m.tmdb_overview.clone(),
        ),
        None => state_tmdb
            .as_ref()
            .map(|rs| {
                (
                    rs.tmdb_title.clone(),
                    rs.tmdb_year,
                    rs.tmdb_poster.clone(),
                    rs.tmdb_overview.clone(),
                )
            })
            .unwrap_or_default(),
    };

    // Title-confidence gate — routes through the SAME `title_is_confident`
    // (mod.rs) the fresh-rip completion path uses (the Done/Review hand-off is
    // the same concept), so confidence is purely the match check.
    let disc_label = disc
        .meta_title
        .as_deref()
        .unwrap_or(&disc.volume_id)
        .to_string();
    let title_for_match = if tmdb_title.is_empty() {
        display_name.clone()
    } else {
        tmdb_title.clone()
    };
    // When TMDB is NOT configured (no API key), there is no metadata source
    // that could ever yield a confident match, so EVERY rip would otherwise
    // degrades to `false`, exactly matching "no override concept" below.
    let title_confident = resume_title_confident(
        &cfg_read.tmdb_api_key,
        carried_confident,
        &disc_label,
        &title_for_match,
        tmdb_year,
    );

    // ISO output: deliver the whole-disc image, don't re-mux a title. Mirrors
    // the fresh-rip ISO terminal: the mover validates + moves `.iso`, and the
    // prune below retains it for ISO output.
    if super::output_is_iso_image(&output_format) {
        if !staging::durability_gate_passes(false, || staging::fsync_output_file(&iso_path)) {
            let quarantined = handle_resume_fsync_failure(device, &staging_dir, "ISO image output");
            let detail = if quarantined {
                "ISO image not durable (fsync failed repeatedly); quarantined (.failed)"
            } else {
                "ISO image not durable (fsync failed); preserved for retry"
            };
            crate::server::log::device_log(
                device,
                &format!(
                    "Auto-resume: durability gate failed (could not fsync ISO image); {detail}."
                ),
            );
            reset_status_after_ripping(
                device,
                "error",
                &display_name,
                &disc_format,
                &duration,
                Some(detail.to_string()),
            );
            return;
        }
        let marker_name = staging::handoff_label(title_confident);
        // One `state.json` hand-off transition. The metadata mirrors the
        // fresh-rip ISO path field-for-field; `season`/`tmdb_id`/`disc` are NOT
        // not drop the TV routing the fresh rip recorded.
        let iso_leaf = iso_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Err(e) = staging::mark_handoff(&staging_dir, title_confident, |s| {
            s.title = display_name.clone();
            s.disc_name = disc_label.clone();
            s.disc_format = disc_format.clone();
            s.year = tmdb_year;
            s.stamp_resolved(&request.media);
            s.tmdb_poster = tmdb_poster.clone();
            s.tmdb_overview = tmdb_overview.clone();
            s.resumed = true;
            s.outputs = vec![staging::Output {
                filename: iso_leaf,
                ..Default::default()
            }];
        }) {
            crate::server::log::device_log(
                device,
                &format!(
                    "Auto-resume: {} state write failed ({}). Preserving staging for retry.",
                    marker_name, e
                ),
            );
            reset_status_after_ripping(
                device,
                "error",
                &display_name,
                &disc_format,
                &duration,
                Some(format!("{} marker write failed: {}", marker_name, e)),
            );
            return;
        }
        staging::write_completed_marker(&staging_dir);
        staging::clear_restart_count(&staging_dir);
        if accept_loss {
            // Consume the one-shot override on this success path too (like the MKV
            // hand-off below): the ISO reached the operator, so don't let a stale
            // `.accept-loss` raise the threshold on a future re-run.
            staging::clear_accept_loss_marker(&staging_dir);
        }
        let iso_name = iso_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        crate::server::log::device_log(
            device,
            &format!("Auto-resume: ISO output complete — disc image staged as {iso_name}"),
        );
        super::update_state_with(device, |s| {
            s.status = "done".to_string();
            s.output_file = iso_name;
        });
        // Honor auto_eject on the resume ISO path the same way the
        // resume MKV terminal (below) and the fresh-rip ISO terminal
        // already ejected, and the drive may hold a different disc.
        if super::should_auto_eject(cfg_read.auto_eject, device) {
            let device_path = format!("/dev/{}", device);
            let _ = super::eject_drive(&device_path);
        }
        return;
    }

    // What a stopped mux wrote is no output: the next mux starts the file over.
    let drop_stopped_output = || {
        if halt.is_cancelled() {
            let _ = std::fs::remove_file(&output_path);
        }
    };

    let mux_outcome = match super::mux::mux_iso(
        super::mux::MuxInputs {
            device,
            display_name: display_name.clone(),
            disc_format: disc_format.clone(),
            tmdb_title: tmdb_title.clone(),
            tmdb_year,
            tmdb_poster: tmdb_poster.clone(),
            tmdb_overview: tmdb_overview.clone(),
            duration: duration.clone(),
            codecs: state_codecs.clone(),
            filename: filename.clone(),
            total_bytes,
            title_bytes_per_sec,
            // Auto-resume bypasses sweep/retry — surface the *same*
            // `total_passes` (`max_retries + 2`) a fresh sweep+retries+mux
            // would use, so the UI renders `pass N/N · muxing` identically.
            total_passes: cfg_read.max_retries.saturating_add(2),
            bytes_total_disc: disc.capacity_bytes,
            // Pass the real max_retries and bytes_unreadable so that
            // total_pct_byte_weight accounts for the already-completed sweep.
            max_retries: cfg_read.max_retries,
            bytes_unreadable_at_mux: map.stats().bytes_unreadable,
            dest_url,
            batch,
            staging_disc_dir: staging_dir.clone(),
            sweep_damage: sweep_damage_for_resume,
            default_audio_language: cfg_read.resolved_default_audio_language(),
        },
        iso_src,
        super::mux::MuxAtomics {
            latest_bytes_read: latest_bytes_read.clone(),
            rip_last_lba: rip_last_lba.clone(),
            rip_current_batch: rip_current_batch.clone(),
            wd_last_frame: wd_last_frame.clone(),
            wd_bytes: Arc::new(AtomicU64::new(0)),
            input_errors: mux_input_errors,
        },
    ) {
        Ok(o) => o,
        Err(e) => {
            // A Stop during the resume-mux CSS crack surfaces as `Error::Halted`:
            // leave staging intact (the .ripped marker + ISO + mapfile stay) so
            // the next resume retries, without flagging a spurious error.
            if super::is_halt_error(&e) {
                drop_stopped_output();
                crate::server::log::device_log(device, MUX_STOPPED);
                return;
            }
            // E7034 from the mux's top-up: hold for the disc, like a refused open.
            if super::io_key_refusal(&e) == Some(libfreemkv::error::E_AACS_VID_NEEDS_DISC) {
                staging::set_needs_disc(&staging_dir, true);
                let msg = super::vid_needs_disc_text();
                crate::server::log::device_log(
                    device,
                    &format!("Auto-resume waiting for the disc: {msg}"),
                );
                reset_status_after_ripping(
                    device,
                    "error",
                    &display_name,
                    &disc_format,
                    &duration,
                    Some(msg),
                );
                return;
            }
            // FMTS forensic-key deferral: base keys resolved but the online-only
            // forensic index keys did not (`Error::FmtsKeyMissing`). Defer; the mux
            // worker re-attempts once a keydb/online update supplies keys.
            if super::is_fmts_key_missing_error(&e) {
                crate::server::log::device_log(
                    device,
                    "Auto-resume: FMTS forensic keys unavailable — mux deferred. Staging \
                     preserved; will mux automatically once keys are available.",
                );
                defer_status_after_ripping(
                    device,
                    &display_name,
                    &disc_format,
                    &duration,
                    "Ripped to ISO — forensic keys unavailable, mux deferred.".to_string(),
                );
                return;
            }
            // Any other key refusal: a keyless deferral, as a refused open is.
            if super::io_key_refusal(&e).is_some() {
                let reach = crate::server::keysource::take_online_decode_reachability();
                let (log_line, reason) =
                    super::deferred_keyless_texts(&cfg_read, disc, reach, is_queued(&staging_dir));
                crate::server::log::device_log(device, &log_line);
                defer_status_after_ripping(device, &display_name, &disc_format, &duration, reason);
                return;
            }
            // Any other setup failure is structural — surface as "error" (staging
            // preserved, no `.failed`), mirroring the pre-migration build arm.
            tracing::error!(target: "mux", device=%device, "image mux failed: {e}");
            let msg = format!(
                "Mux setup failed — the disc's title or stream layout could not be prepared for muxing. The source may be damaged or use an unsupported format ({e})."
            );
            crate::server::log::device_log(device, &format!("Auto-resume aborted: {msg}"));
            reset_status_after_ripping(
                device,
                "error",
                &display_name,
                &disc_format,
                &duration,
                Some(msg),
            );
            return;
        }
    };

    if !mux_outcome.output_opened || !mux_outcome.completed {
        // Mirror rip_disc's incomplete-mux handling (mod.rs): a mid-mux finalize
        // failure or hard producer read error must surface with its reason, so the
        // operator sees why it stopped and that staging is still resumable.
        let (log_prefix, ui_status, ui_failure_reason) = super::incomplete_mux_status(
            mux_outcome.finalize_error.as_deref(),
            mux_outcome.read_error.as_deref(),
        );
        crate::server::log::device_log(
            device,
            &format!(
                "Auto-resume mux did not complete ({log_prefix}) — preserving partial state for next restart",
            ),
        );
        // A finalize error is TERMINAL (structural — e.g. E6008, no muxable
        // frames / unseekable output), unlike a read_error (resumable, MKV just
        // quarantined.
        let is_finalize = mux_outcome.finalize_error.is_some();
        let landed = quarantine_incomplete_mux(&staging_dir, mux_outcome.finalize_error.as_deref());
        if let Some(finalize) = mux_outcome.finalize_error.as_deref() {
            if landed {
                crate::server::log::device_log(
                    device,
                    &format!(
                        "Auto-resume mux finalize failed ({finalize}) — quarantined (state → Failed); staging preserved for inspection",
                    ),
                );
            } else {
                // Terminal write dropped (staging full / unwritable). Surface it the
                // same LOUD way the worker site does; the dir keeps its prior state
                // and retries until the mount recovers.
                crate::server::log::syslog(&format!(
                    "Auto-resume mux quarantine FAILED to persist (state.json write error) — {} will keep re-dispatching until the staging mount recovers",
                    staging_dir.display()
                ));
                crate::server::log::device_log(
                    device,
                    &format!(
                        "Auto-resume mux finalize failed ({finalize}) but the terminal quarantine could NOT be written (staging unwritable) — the mux will retry until the mount recovers",
                    ),
                );
            }
        }
        if mux_outcome.finalize_error.is_none() && mux_outcome.read_error.is_none() {
            drop_stopped_output();
        }
        // Reset from "ripping" → the verdict status so the next /api/rip isn't
        // blocked by the "already ripping" gate. On a read_error / halt staging
        // stays resumable; a finalize error was just quarantined above.
        reset_status_after_ripping(
            device,
            &ui_status,
            &display_name,
            &disc_format,
            &duration,
            ui_failure_reason,
        );
        // Record the structural-finalize distinction on the (just-reset) `_mux`
        // state AFTER the reset wipes it (mirroring `defer_status_after_ripping`):
        // a later tick may re-surface the row, so set the bit here to survive it.
        if is_finalize {
            super::update_state_with(device, |s| s.failure_finalize = true);
        }
        return;
    }

    // A loss is a loss. Mux-time (decrypt/codec) loss is missing in-title data
    // the sweep never saw: the sweep §3 gate can only see mapfile-Unreadable
    // loss, not decrypt/codec loss.
    let demux_lost_secs = mux_outcome.lost_video_secs;

    // Operator-facing loss for a resume = sweep loss (mapfile Unreadable) + demux
    // loss (decrypt/codec skips at mux); they are disjoint, so they add.
    let done_errors = done_sweep_damage.errors.saturating_add(mux_outcome.errors);
    let done_lost_video_secs =
        done_sweep_damage.main_lost_ms / crate::server::util::MILLIS_PER_SEC + demux_lost_secs;

    // Mux-time loss gate (a loss is a loss). Gate the total in-title loss
    // (sweep + mux-time decrypt/codec) against abort_on_lost_secs before filing.
    // ISO output is exempt (whole-disc, gated by 100% elsewhere).
    {
        // Honour `.accept-loss` here too: the same effective threshold as the sweep
        // gate above, so an accepted loss passes both gates.
        let effective_abort =
            resume_effective_abort(accept_loss, &output_format, cfg_read.abort_on_lost_secs);
        // The SAME `mux_loss_aborts` the fresh-rip path (`rip_disc` in mod.rs) uses.
        // `completed` is true: the incomplete-mux case returned above.
        if super::mux_loss_aborts(
            true,
            super::output_is_iso_image(&output_format),
            done_lost_video_secs,
            demux_lost_secs,
            effective_abort,
        ) {
            crate::server::log::device_log(
                device,
                &format!(
                    "Auto-resume ABORT: mux-time loss — {:.2}s missing in main movie (decrypt/codec) exceeds threshold ({}s). A loss is a loss.",
                    done_lost_video_secs, effective_abort
                ),
            );
            let loss_reason = format!(
                "aborted: {:.2}s lost at mux, decrypt/codec (threshold {}s)",
                done_lost_video_secs, effective_abort
            );
            if !staging::mark_aborted_on_loss_reporting_landed(&staging_dir, &loss_reason) {
                record_loss_abort_write_failure(device, &staging_dir, &loss_reason);
            }
            reset_status_after_ripping(
                device,
                "error",
                &display_name,
                &disc_format,
                &duration,
                Some(format!(
                    "aborted — {:.2}s lost at mux, decrypt/codec (threshold {}s)",
                    done_lost_video_secs, effective_abort
                )),
            );
            return;
        }
    }

    // 5. Success — write .completed, drop the hand-off marker, clear
    // .restart_count. Honors the SAME title-confidence gate as fresh-rip
    // (.done vs .review); fsyncs first, preserving staging on failure.
    let is_network = staging::is_network_output(&output_format, &cfg_read.network_target);
    if !staging::durability_gate_passes(is_network, || {
        staging::fsync_output_file(std::path::Path::new(&output_path))
    }) {
        let quarantined = handle_resume_fsync_failure(device, &staging_dir, "mux output");
        let detail = if quarantined {
            "mux output not durable (fsync failed repeatedly); quarantined (.failed)"
        } else {
            "mux output not durable (fsync failed); preserved for retry"
        };
        crate::server::log::device_log(
            device,
            &format!("Auto-resume: durability gate failed (could not fsync mux output); {detail}."),
        );
        reset_status_after_ripping(
            device,
            "error",
            &display_name,
            &disc_format,
            &duration,
            Some(detail.to_string()),
        );
        return;
    }
    // TV fan-out: the primary episode is muxed + durable above and seeds the
    // hand-off `outputs[]`. Now mux the REMAINING episodes from the same ISO, one
    // file each, reusing the disc's already-loaded structure. No-op for movies.
    let mut delivered: Vec<staging::Output> = plan_outputs.first().cloned().into_iter().collect();
    // Network output streams to a SINGLE sink — it can't take N distinct episode
    // files and there's no mover step to relocate local ones, so don't fan out
    // for a network target: deliver the primary episode only.
    if is_fanout && is_network {
        crate::server::log::device_log(
            device,
            "TV disc with network output — delivering the first episode only (a network sink takes a single stream).",
        );
    }
    if is_fanout && !is_network {
        // The engine's episode loop: a failed episode is dropped (its partial file deleted)
        // and the rest still deliver; a Stop ends it.
        struct DeviceHaltSink<'a>(&'a str);
        impl freemkv_engine::Sink for DeviceHaltSink<'_> {
            fn should_cancel(&self) -> bool {
                super::device_halt(self.0).is_some_and(|h| h.is_cancelled())
            }
        }
        let ep_sink = DeviceHaltSink(device);
        let episodes: Vec<usize> = (1..plan_outputs.len()).collect();
        let episodes_outcome = freemkv_engine::run_episodes(&episodes, &ep_sink, |i| {
            let extra = &plan_outputs[i];
            let ep_output_path = format!("{staging_str}/{}", extra.filename);
            // Best-effort delete of any partial/undurable output for this episode,
            // so a failed episode is never left on disk for the mover to file.
            let drop_partial = |reason: &str| {
                let _ = std::fs::remove_file(&ep_output_path);
                crate::server::log::device_log(
                    device,
                    &format!(
                        "TV episode E{:02} {reason} — dropped (best-guess auto)",
                        extra.episode.unwrap_or(0)
                    ),
                );
            };
            let Some(ep_title) = disc.titles.get(extra.title_index).cloned() else {
                drop_partial(&format!(
                    "title index {} not present on the disc",
                    extra.title_index
                ));
                return Err(std::io::Error::other("title not on the disc").into());
            };
            let ep_bps: f64 = freemkv_engine::title_bytes_per_sec(&ep_title);
            let ep_dest_url = resume_destination(&cfg_read, &ep_output_path);
            let ep_inputs = super::mux::MuxInputs {
                device,
                display_name: display_name.clone(),
                disc_format: disc_format.clone(),
                tmdb_title: tmdb_title.clone(),
                tmdb_year,
                tmdb_poster: tmdb_poster.clone(),
                tmdb_overview: tmdb_overview.clone(),
                duration: crate::server::util::format_duration_hm(ep_title.duration_secs),
                codecs: state_codecs.clone(),
                filename: extra.filename.clone(),
                total_bytes,
                title_bytes_per_sec: ep_bps,
                total_passes: cfg_read.max_retries.saturating_add(2),
                bytes_total_disc: disc.capacity_bytes,
                max_retries: cfg_read.max_retries,
                bytes_unreadable_at_mux: map.stats().bytes_unreadable,
                dest_url: ep_dest_url,
                batch,
                staging_disc_dir: staging_dir.clone(),
                // Extra episodes share the disc's captured ISO; per-title sweep
                // damage isn't separately tracked (auto/best-guess).
                sweep_damage: super::mux::SweepDamageSnapshot::default(),
                default_audio_language: cfg_read.resolved_default_audio_language(),
            };
            let ep_src = super::mux::IsoMuxSource {
                image: &image,
                title_index: extra.title_index,
            };
            let ep_atomics = super::mux::MuxAtomics {
                latest_bytes_read: Arc::new(AtomicU64::new(0)),
                rip_last_lba: Arc::new(AtomicU64::new(0)),
                rip_current_batch: Arc::new(AtomicU16::new(batch)),
                wd_last_frame: Arc::new(AtomicU64::new(crate::server::util::epoch_secs())),
                wd_bytes: Arc::new(AtomicU64::new(0)),
                input_errors: Arc::new(AtomicU32::new(0)),
            };
            match super::mux::mux_iso(ep_inputs, ep_src, ep_atomics) {
                Ok(o) if o.output_opened && o.completed => {
                    // Durability gate, same standard as the primary output: only
                    // an episode that fsync'd to stable storage is delivered. A
                    // possibly-truncated episode to the mover.
                    if staging::fsync_output_file(std::path::Path::new(&ep_output_path)) {
                        delivered.push(extra.clone());
                        crate::server::log::device_log(
                            device,
                            &format!(
                                "TV episode E{:02} muxed → {}",
                                extra.episode.unwrap_or(0),
                                extra.filename
                            ),
                        );
                        Ok(())
                    } else {
                        drop_partial("output not durable (fsync failed)");
                        Err(std::io::Error::other("output not durable").into())
                    }
                }
                Ok(_) => {
                    if super::device_halt(device).is_some_and(|h| h.is_cancelled()) {
                        let _ = std::fs::remove_file(&ep_output_path);
                        return Err(std::io::Error::from(libfreemkv::Error::Halted).into());
                    }
                    drop_partial("did not complete muxing");
                    Err(std::io::Error::other("did not complete muxing").into())
                }
                Err(e) => {
                    drop_partial(&format!("mux failed ({e})"));
                    Err(e.into())
                }
            }
        });
        // A Stop is not a dropped episode: nothing is handed off and staging stays
        // intact for the next resume, as for a Stop during the primary mux.
        if matches!(episodes_outcome, freemkv_engine::RipOutcome::Halted)
            || super::device_halt(device).is_some_and(|h| h.is_cancelled())
        {
            crate::server::log::device_log(device, MUX_STOPPED);
            return;
        }
        if delivered.len() < plan_outputs.len() {
            crate::server::log::syslog(&format!(
                "TV resume delivered {} of {} episodes: {} — the rest were dropped (see the device log)",
                delivered.len(),
                plan_outputs.len(),
                crate::server::log::sanitize_log_msg(&display_name),
            ));
        }
    }

    let marker_name = staging::handoff_label(title_confident);
    // One `state.json` hand-off transition — the dir-fsync inside it is the crash
    // barrier: the durable hand-off is observed before the later transition
    // overwrites the sweep's `Ripped` state, so a resume must not drop TV routing.
    let mkv_leaf = filename.clone();
    if let Err(e) = staging::mark_handoff(&staging_dir, title_confident, |s| {
        s.title = display_name.clone();
        s.disc_name = disc_label.clone();
        s.disc_format = disc_format.clone();
        s.year = tmdb_year;
        s.stamp_resolved(&request.media);
        s.tmdb_poster = tmdb_poster.clone();
        s.tmdb_overview = tmdb_overview.clone();
        s.resumed = true;
        if !plan_outputs.is_empty() {
            // Hand off ONLY the episodes that actually muxed durably. A failed /
            // undurable episode was dropped above (its partial file deleted); the
            // list always contains at least the primary episode.
            s.outputs = delivered;
        } else if s.outputs.len() <= 1 {
            // Movie / cold legacy resume: seed the single output when no plan is
            // present.
            s.outputs = vec![staging::Output {
                filename: mkv_leaf,
                ..primary_output.clone()
            }];
        }
    }) {
        // The hand-off marker is what the mover / review UI keys on. If it
        // fails to write (NFS / perms), do NOT write .completed or clear
        // staging: that would strand an output the mover never sees.
        crate::server::log::device_log(
            device,
            &format!(
                "Auto-resume: {} state write failed ({}). \
                 Preserving staging for next-restart retry.",
                marker_name, e
            ),
        );
        reset_status_after_ripping(
            device,
            "error",
            &display_name,
            &disc_format,
            &duration,
            Some(format!("{} marker write failed: {}", marker_name, e)),
        );
        return;
    }
    staging::write_completed_marker(&staging_dir);
    staging::clear_restart_count(&staging_dir);
    if accept_loss {
        // The override is one-shot and it has now been SPENT: this run reached
        // the hand-off, so the accepted-loss output is on its way to the mover.
        staging::clear_accept_loss_marker(&staging_dir);
    }
    if !title_confident {
        crate::server::log::device_log(
            device,
            "Auto-resume: title match not confident — held for operator review (.review)",
        );
    }

    // Prune the disc-sized intermediate ISO + its mapfile unless keep_iso is
    // set, mirroring rip_disc's inline terminal path. The inline resume terminal
    // and the fresh-rip completion routes both now share `prune_intermediate_iso`.
    super::prune_intermediate_iso(
        device,
        &iso_path,
        &mapfile_path,
        // The RIP-TIME max_retries the ISO was produced with, NOT the current
        // config: this dir is resumed FROM a staged ISO, an intermediate by
        // definition. `keep_iso` still protects an ISO the operator kept.
        marker_tmdb.as_ref().map(|m| m.max_retries).unwrap_or(1),
        super::retain_intermediate_iso(cfg_read.keep_iso, &output_format),
    );

    // Prefer the codecs the mux frame loop wrote into STATE (the `_mux`
    // worker path seeds an empty codecs and only the mux fills it), so the
    // done card and the webhook below report the same codec string.
    let done_codecs = resolve_done_codecs(
        super::STATE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(device)
            .map(|rs| rs.codecs.clone()),
        state_codecs,
    );

    super::update_state(
        device,
        super::RipState {
            device: device.to_string(),
            status: "done".to_string(),
            disc_present: true,
            disc_name: display_name.clone(),
            disc_format: disc_format.clone(),
            progress_pct: 100,
            output_file: staging_str.clone(),
            duration: duration.clone(),
            // Carry the TMDB metadata + codecs into the done card, mirroring
            // rip_disc's terminal state — without these the done-card for a
            // resumed rip loses the poster, title, year, and codec badge.
            tmdb_title,
            tmdb_year,
            tmdb_poster: tmdb_poster.clone(),
            tmdb_overview,
            codecs: done_codecs.clone(),
            // Carry sweep + mux-time damage so the done card reflects real
            // damage and the severity classifier rates the disc on the loss
            // actually in the MKV.
            errors: done_errors,
            lost_video_secs: done_lost_video_secs,
            total_lost_ms: done_sweep_damage.total_lost_ms
                + demux_lost_secs * crate::server::util::MILLIS_PER_SEC,
            main_lost_ms: done_sweep_damage.main_lost_ms
                + demux_lost_secs * crate::server::util::MILLIS_PER_SEC,
            bad_ranges: done_sweep_damage.bad_ranges.clone(),
            num_bad_ranges: done_sweep_damage.num_bad_ranges,
            bad_ranges_truncated: done_sweep_damage.bad_ranges_truncated,
            largest_gap_ms: done_sweep_damage.largest_gap_ms,
            ..Default::default()
        },
    );
    crate::server::log::device_log(device, "Auto-resume complete");

    // Fire the mux-stage webhook, mirroring rip_disc's terminal branch, for
    // both the cold auto-resume (`?resume=yes`) path and the `.ripped`
    // hand-off: this is the distinct mux_complete stage.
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
            codecs: &done_codecs,
            size_gb: mux_outcome.bytes_done as f64 / crate::server::util::BYTES_PER_GIB,
            speed_mbs: mux_outcome.speed_mbs,
            elapsed_secs: mux_outcome.elapsed_secs,
            output_path: &staging_str,
            // Sweep loss + demux loss (same combined figures as the done
            // card) so the completion notification reports the real loss in
            // the delivered MKV, not the sweep-mapfile-only subset.
            errors: done_errors,
            lost_video_secs: done_lost_video_secs,
        },
    );

    // Honor auto_eject after a successful resume the same way rip_disc does
    // (`should_auto_eject` skips the synthetic `_mux` device).
    if super::should_auto_eject(cfg_read.auto_eject, device) {
        let device_path = format!("/dev/{}", device);
        let _ = super::eject_drive(&device_path);
    }
}

// On drop, forgets the rip's held key set once this resume left the dir settled (delivered,
// quarantined `.failed`, or held `.aborted-loss`): no later drive-less mux of it will come.
// A Stop or a retryable failure keeps them for the worker's next attempt.
struct ReleaseKeysWhenSettled<'a>(&'a Path);

impl Drop for ReleaseKeysWhenSettled<'_> {
    fn drop(&mut self) {
        let settled = self
            .0
            .parent()
            .and_then(staging::snapshot_staging_disc)
            .is_some_and(|s| s.completed || s.has_failed || s.has_aborted_loss);
        if settled {
            crate::server::keysource::forget_rip_keys(self.0);
        }
    }
}

// Unregisters the device's Halt on drop, so every exit of `resume_remux` after the
// registration releases it.
struct HaltRegistration<'a>(&'a str);

impl Drop for HaltRegistration<'_> {
    fn drop(&mut self) {
        super::unregister_halt(self.0);
    }
}

// Runs a mux-from-staging pass as if it were an auto-resume against a synthetic "_mux" device
// key. Result carries mux-derived display fields the origin device's done-state needs.
#[derive(Default)]
pub(crate) struct MuxHandoffOutcome {
    pub success: bool,
    pub codecs: String,
    pub duration: String,
    pub output_file: String,
    // Full bad-ranges drilldown (+ truncation count).
    pub bad_ranges: Vec<super::state::BadRange>,
    pub bad_ranges_truncated: u32,
    // Combined sweep + mux-time loss figures.
    pub lost_video_secs: f64,
    pub errors: u32,
    pub total_lost_ms: f64,
    pub main_lost_ms: f64,
    // Real non-success reason, read off _mux device state; empty on success.
    pub failure_reason: Option<String>,
    // True for a keyless DEFERRAL (retryable) vs a hard failure.
    pub failure_retryable: bool,
    // True only for a structural FINALIZE failure — the sole class the mux worker may
    // quarantine.
    pub failure_finalize: bool,
    // True when the re-mux was refused up front for lack of staging space (retryable).
    pub failure_space: bool,
    // True for the E7034 hold: only the disc can finish the keys (not retried).
    pub failure_needs_disc: bool,
    // True when a Stop ended it: nothing failed, and the image is still queued.
    pub stopped: bool,
}

// Whether resume_remux finished this staging dir cleanly (.completed written). Probes via
// snapshot_staging_disc, not a bare Path::exists(), to avoid an NFS cold-cache false-negative.
pub(crate) fn mux_handoff_success(staging_dir: &std::path::Path) -> bool {
    // Review usually follows a completed mux, but an identity hold precedes it.
    if staging::read_state(staging_dir).is_some_and(|s| s.title_identity_review) {
        return false;
    }
    crate::server::ripper::staging::snapshot_staging_disc(staging_dir)
        .map(|s| s.completed)
        .unwrap_or(false)
}

// Build the initial MuxHandoffOutcome from the success signal, pulled out so the `success`
// field assignment is directly unit-testable.
fn build_mux_handoff_outcome(success: bool) -> MuxHandoffOutcome {
    MuxHandoffOutcome {
        success,
        ..Default::default()
    }
}

pub(crate) fn remux_from_ripped_marker(
    cfg: &Arc<RwLock<Config>>,
    staging_dir: &std::path::Path,
    marker: &crate::server::muxer::RippedMarker,
) -> MuxHandoffOutcome {
    let iso_path = std::path::PathBuf::from(&marker.iso_path);
    let mapfile_path = std::path::PathBuf::from(&marker.mapfile_path);
    let mux_device = "_mux";
    // Before the `_mux` row below: a Stop is accepted on that row, so it must find the token.
    let halt = super::session::adopt_halt(mux_device);
    let _halt_registration = HaltRegistration(mux_device);

    // Pre-seed STATE so `resume_remux`'s TMDB-from-STATE lookup finds the
    // metadata we want on the history record. Codecs gets filled by the
    // worker's scan_image below; the initial seed writes an empty string.
    super::update_state(
        mux_device,
        super::RipState {
            device: mux_device.to_string(),
            // Names the mux in the page while its image and keys are still being read.
            disc_name: marker.display_name.clone(),
            tmdb_title: marker.tmdb_title.clone(),
            tmdb_year: marker.tmdb_year,
            tmdb_poster: marker.tmdb_poster.clone(),
            tmdb_overview: marker.tmdb_overview.clone(),
            tmdb_media_type: Some(marker.tmdb_media_type),
            ..Default::default()
        },
    );

    let classification = ResumeClass::Remux {
        iso_path: iso_path.clone(),
        mapfile_path: mapfile_path.clone(),
        display_name: marker.display_name.clone(),
        // Carry the fresh-rip confidence verdict (incl. operator override)
        // from the hand-off marker so resume_remux doesn't recompute it
        // from the match check alone.
        title_confident: Some(marker.title_confident),
    };
    resume_remux(cfg, mux_device, classification);

    // Success signal: `resume_remux` wrote `.completed` to staging.
    // Anything else (halt, scan_image failure, mux loop break)
    // leaves `.completed` absent.
    let success = mux_handoff_success(staging_dir);
    let mut outcome = build_mux_handoff_outcome(success);
    outcome.failure_needs_disc =
        !success && staging::snapshot_staging_disc(staging_dir).is_some_and(|snap| snap.needs_disc);
    if success {
        crate::server::keysource::forget_rip_keys(&iso_path);
        // Hand-off consumed. Drop any legacy marker so this dir doesn't get
        // re-queued; `.completed` already guards a failed delete, but a lingering
        // marker is still worth a warning so the operator can clear it.
        if let Err(e) = crate::server::muxer::delete_marker(staging_dir) {
            tracing::warn!(
                staging = %staging_dir.display(),
                error = %e,
                "failed to delete .ripped marker after successful mux; .completed guard prevents re-mux"
            );
        }
    }
    // Read the synthetic `_mux` state BEFORE removing the entry (success carries
    // the mux-derived display fields; failure applies the failure fields). Recover
    // on poison — a guarded `.ok()` would leak the ghost `_mux` entry and skip cleanup.
    let mut s = super::STATE.lock().unwrap_or_else(|e| e.into_inner());
    {
        if let Some(rs) = s.get(mux_device) {
            if success {
                apply_success_fields(&mut outcome, rs);
            } else {
                // Never inferred from the terminal status: three hard-failure
                // exits in `resume_remux` write "idle" too, so that inference
                // owns the grading (and is where the tests reach it).
                apply_failure_fields(&mut outcome, rs);
            }
        }
        // Clean up the synthetic STATE entry so the device tile grid
        // (which already filters underscore keys, but still — be tidy)
        // doesn't accumulate per-mux ghosts.
        s.remove(mux_device);
    }
    outcome.stopped = !success && halt.is_cancelled() && outcome.failure_reason.is_none();
    outcome
}

// Tests live in `tests/resume_remux.rs` (integration tests) — they
// pattern-match on `ResumeClass` and exercise `classify_resume`. But
// `find_iso_and_mapfile` is `pub(super)`, so it's unit-tested in-module here.

#[cfg(test)]
#[path = "resume_remux_space_tests.rs"]
mod remux_space_tests;

#[cfg(test)]
#[path = "resume_find_iso_tests.rs"]
mod find_iso_tests;

// A hard failure must not be advertised to the operator as a deferral that will fix itself.
#[cfg(test)]
#[path = "resume_failure_retryability_tests.rs"]
mod failure_retryability_tests;

// Resume's wiring into the shared `.done`/`.review` policy (mod.rs
// `title_is_confident` / `handoff_marker_name`). resume_remux previously
// that `mux_loss_aborts` had. These pin the call-site plumbing.
#[cfg(test)]
#[path = "resume_title_confidence_routing_tests.rs"]
mod title_confidence_routing_tests;

// Convergence M (finding 5): `remux_from_ripped_marker` detects whether
// `resume_remux` succeeded by checking for `.completed`. It must use the
// that matter.
#[cfg(test)]
#[path = "resume_completion_detection_tests.rs"]
mod completion_detection_tests;

// Regression guard for the resume abort-gate scoping. The fresh-rip
// post-retry abort check scopes loss by `output_format` via
// in lockstep.
#[cfg(test)]
#[path = "resume_resume_abort_scope_tests.rs"]
mod resume_abort_scope_tests;

#[cfg(test)]
#[path = "resume_resume_remux_log_archive_tests.rs"]
mod resume_remux_log_archive_tests;

#[cfg(test)]
#[path = "resume_resume_remux_unreadable_plan_tests.rs"]
mod resume_remux_unreadable_plan_tests;

#[cfg(test)]
#[path = "resume_resume_remux_scan_gate_tests.rs"]
mod resume_remux_scan_gate_tests;

#[cfg(test)]
#[path = "resume_resume_remux_webhook_tests.rs"]
mod resume_remux_webhook_tests;

#[cfg(test)]
#[path = "resume_resume_iso_auto_eject_tests.rs"]
mod resume_iso_auto_eject_tests;

#[cfg(test)]
#[path = "resume_resume_handoff_contract_tests.rs"]
mod resume_handoff_contract_tests;

#[cfg(test)]
// These tests pin the post-mux loss REPORTING contract at source level: a
// resume folds mux-time (demux/decrypt) loss into the operator-facing figures,
// the PRE-mux threshold.)
#[path = "resume_post_mux_loss_reporting_tests.rs"]
mod post_mux_loss_reporting_tests;

#[cfg(test)]
#[path = "resume_sweep_damage_marker_tests.rs"]
mod sweep_damage_marker_tests;

// Convergence round 4 (H1 + M4): the cold operator-resume mux path acquires the
// `.muxing` exclusion lock so a concurrent Wipe / second cold resume can't
// re-muxing the same possibly-corrupt output forever on the `_mux` worker loop.
#[cfg(test)]
#[path = "resume_resume_lock_and_fsync_tests.rs"]
mod resume_lock_and_fsync_tests;

#[cfg(test)]
#[path = "resume_accept_loss_override_tests.rs"]
mod accept_loss_override_tests;

#[cfg(test)]
#[path = "resume_resume_titles_tests.rs"]
mod resume_titles_tests;

#[cfg(test)]
#[path = "resume_refuse_open_tests.rs"]
mod refuse_open_tests;

#[cfg(test)]
#[path = "resume_vid_needs_disc_tests.rs"]
mod vid_needs_disc_tests;

#[cfg(test)]
#[path = "resume_upgrade_tests.rs"]
mod upgrade_tests;

#[cfg(test)]
#[path = "resume_superseded_outputs_tests.rs"]
mod superseded_outputs_tests;

#[cfg(test)]
#[path = "resume_plan_review_hold_tests.rs"]
mod plan_review_hold_tests;

#[cfg(test)]
#[path = "resume_planning_label_tests.rs"]
mod planning_label_tests;

#[cfg(test)]
#[path = "resume_capture_plan_tests.rs"]
mod capture_plan_tests;

#[cfg(test)]
#[path = "resume_lease_wait_tests.rs"]
mod lease_wait_tests;

#[cfg(not(test))]
fn note_lease_waiter(_device: &str) {}

// Devices seen waiting for a held job lease: a test's owner acts only once one waits.
#[cfg(test)]
pub(crate) static LEASE_WAITERS: std::sync::Mutex<std::collections::BTreeSet<String>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

#[cfg(test)]
fn note_lease_waiter(device: &str) {
    LEASE_WAITERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(device.to_string());
}

#[cfg(test)]
#[path = "resume_output_format_tests.rs"]
mod output_format_tests;

#[cfg(test)]
type PreparedResumeObserver = Box<dyn FnOnce(&Config, &libfreemkv::Disc, &[staging::Output])>;

#[cfg(test)]
thread_local! {
    static PREPARED_RESUME_OBSERVER: std::cell::RefCell<Option<PreparedResumeObserver>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn observe_prepared_resume(
    cfg: &Config,
    disc: &libfreemkv::Disc,
    outputs: &[staging::Output],
) -> bool {
    let observer = PREPARED_RESUME_OBSERVER.with(|slot| slot.borrow_mut().take());
    if let Some(observer) = observer {
        observer(cfg, disc, outputs);
        true
    } else {
        false
    }
}

#[cfg(test)]
#[path = "resume_iso_selection_tests.rs"]
mod iso_selection_tests;

#[cfg(test)]
#[path = "resume_episode_mux_tests.rs"]
mod episode_mux_tests;

#[cfg(test)]
#[path = "resume_classify_tests.rs"]
mod classify_tests;

#[cfg(test)]
fn resume_production_source() -> String {
    let src = crate::server::util::source_lf(include_str!("resume.rs"));
    let boundary =
        "\n#[cfg(test)]\n#[path = \"resume_remux_space_tests.rs\"]\nmod remux_space_tests;";
    let end = src
        .find(boundary)
        .expect("resume.rs test-module declaration marks the production-source boundary");
    src[..end].to_owned()
}
