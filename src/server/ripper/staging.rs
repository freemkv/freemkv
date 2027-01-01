//! Staging-directory bookkeeping: free-space probe + the unified per-disc
//! lifecycle state (`state.json`: a [`StagingState`] enum + data + an
//! `outputs[]` plan, written atomically via crash-safe `tmp → fsync →
//! rename → dir-fsync`). Old marker files (`.done`/`.completed`/`.failed`/
//! `.ripped`/…) survive only as `StagingState` values and legacy-upgrade
//! read-fallback constants.
//!
//! Lifecycle: `Sweeping` → `Ripped` → `Done`/`Review` → `Completed`; terminal `Failed`;
//! resumable `AbortedLoss`.

use crate::server::planner::{MediaKind, MediaMetadata};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

type JobMutex = std::sync::Arc<std::sync::Mutex<()>>;
type LockPool =
    std::sync::Mutex<std::collections::HashMap<PathBuf, std::sync::Weak<std::sync::Mutex<()>>>>;

// Two per-job pools: state locks serialize state.json commits (operator metadata vs
// worker writes) and are held briefly; job leases span a whole rip, mux or delivery.
// Kept separate so a long lease never blocks a state write. Order: lease, then state.
static STATE_LOCKS: std::sync::LazyLock<LockPool> = std::sync::LazyLock::new(Default::default);
static JOB_LEASES: std::sync::LazyLock<LockPool> = std::sync::LazyLock::new(Default::default);

fn pooled_lock(pool: &LockPool, dir: &Path) -> JobMutex {
    let mut locks = pool.lock().unwrap_or_else(|e| e.into_inner());
    locks.retain(|_, v| v.strong_count() > 0);
    if let Some(lock) = locks.get(dir).and_then(std::sync::Weak::upgrade) {
        return lock;
    }
    let lock = std::sync::Arc::new(std::sync::Mutex::new(()));
    locks.insert(dir.to_path_buf(), std::sync::Arc::downgrade(&lock));
    lock
}

fn state_lock(dir: &Path) -> JobMutex {
    pooled_lock(&STATE_LOCKS, dir)
}

/// Excludes cleanup while a rip, mux or delivery owns this job's files.
pub(crate) fn job_lease(dir: &Path) -> JobMutex {
    pooled_lock(&JOB_LEASES, dir)
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct UserMetadata {
    pub title: String,
    pub year: u16,
    #[serde(default, deserialize_with = "crate::server::planner::lenient")]
    pub media_type: MediaKind,
    #[serde(default)]
    pub episode_start: Option<u16>,
    /// The operator's TV season and disc number; older saves read as unset (no schema bump).
    #[serde(default)]
    pub season: Option<u16>,
    #[serde(default)]
    pub disc: Option<u16>,
    pub tmdb_id: u64,
    pub poster_url: String,
    pub overview: String,
}

impl UserMetadata {
    /// The metadata a job currently shows (scan or corrected), as a selection.
    pub(super) fn shown_by(st: &DiscState) -> Self {
        UserMetadata {
            title: st.title.clone(),
            year: st.year,
            media_type: st.media_type,
            episode_start: st.episode_start,
            season: st.season,
            disc: st.disc_number,
            tmdb_id: st.tmdb_id,
            poster_url: st.tmdb_poster.clone(),
            overview: st.tmdb_overview.clone(),
        }
    }

    /// The operator's choice as the top tier of [`MediaMetadata::resolve`].
    pub(crate) fn as_media(&self) -> MediaMetadata {
        MediaMetadata {
            title: self.title.clone(),
            year: self.year,
            tmdb_id: self.tmdb_id,
            season: self.season,
            disc: self.disc,
            episode_start: self.episode_start,
            kind: Some(self.media_type),
        }
    }

    fn apply(&self, st: &mut DiscState) {
        st.title = self.title.clone();
        st.year = self.year;
        st.episode_start = self.episode_start;
        st.tmdb_id = self.tmdb_id;
        st.tmdb_poster = self.poster_url.clone();
        st.tmdb_overview = self.overview.clone();
        st.title_confident = true;
        // The kind, season and disc the mover files under, with the labels' numbers.
        let resolved = MediaMetadata::resolve(&self.as_media(), None, &st.labels());
        st.stamp_resolved(&resolved);
    }
}

/// Restart-loop attempt cap. After this many consecutive container
/// restarts that find a partial staging dir for the same disc with no
/// completion / failed marker, write `.failed` and stop trying.
pub const RESTART_LIMIT: u64 = 3;

/// Marker filenames — kept as constants so the resume-on-startup logic
/// and the rip orchestrator agree on the on-disk vocabulary.
pub const DONE_MARKER: &str = ".done";
pub const REVIEW_MARKER: &str = ".review";
pub const COMPLETED_MARKER: &str = ".completed";
pub const FAILED_MARKER: &str = ".failed";
/// Resumable-failure marker for an abort-on-loss outcome (main-movie / demux loss exceeded
/// `abort_on_lost_secs` after retries). UNLIKE the terminal `.failed`, this dir is RECOVERABLE:
/// the resume scan re-enters it instead of quarantining it. Carries a JSON `{reason, attempt,
/// timestamp}` body; `attempt` is the count of abort-on-loss outcomes so far. Never
/// auto-promoted to `.failed` by attempt count — the operator resolves it (accept the loss, or
/// run another recovery pass).
pub const ABORTED_LOSS_MARKER: &str = ".aborted-loss";
/// Hand-off marker written by `rip_disc` and consumed by the mux worker.
/// Kept here (duplicated from `crate::server::muxer::RIPPED_MARKER_NAME`) so the
/// startup-scan vocabulary is self-contained; a `debug_assert` in the mux
/// worker tests pins the two equal.
pub const RIPPED_MARKER: &str = ".ripped";
/// In-progress marker written by `rip_disc` at staging-dir creation (before
/// Pass 1) and replaced by `.ripped` (or `.failed`) on exit. Its presence
/// means a sweep+patch is actively running (or crashed mid-sweep) and the
/// dir is OWNED by the ripper, not orphaned partial state. Without it the
/// multi-hour sweep window has no
/// governing marker: the resume scan restart-counts a healthy long rip toward
/// `.failed`, and the mover WARNs every 10s tick on the absent `.done`.
pub const SWEEPING_MARKER: &str = ".sweeping";
/// Exclusion lock written by the mux worker when it begins muxing a `.ripped`
/// dir and removed on completion. Its presence means the dir is OWNED by the
/// mux worker; the drive-resume paths (`disc_staging_hold` insert guard,
/// `find_resumable_for_disc`) must not select it (they would truncate the ISO
/// the mux worker is reading, or double-mux the same output).
pub const MUXING_MARKER: &str = ".muxing";
pub const RESTART_COUNT_FILE: &str = ".restart_count";

/// The raw volume label older versions stamped into title-named staging dirs. Only read
/// when upgrading a legacy marker dir; still ripper bookkeeping for cleanup.
pub const DISC_LABEL_FILE: &str = ".disc-label";

// Unified per-disc state (`state.json`) supersedes the old marker-file machine
// (`.sweeping`/`.ripped`/`.done`/etc), written atomically via `write_marker_durable`.
// `snapshot_staging_disc` derives legacy `has_*` booleans from it, upgrading old dirs.

/// The single state file in each per-disc staging dir.
pub const STATE_FILE: &str = "state.json";
/// `state.json` schema. 2 = first unified schema (RippedMarker was schema 1).
pub const DISC_STATE_SCHEMA: u32 = 2;

/// Lifecycle state of a staging dir. Replaces the lifecycle marker files.
/// `muxing` / `accept_loss` / `restart_count` are orthogonal fields on
/// [`DiscState`], not states (a dir can be `Ripped` AND `muxing`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StagingState {
    /// was `.sweeping` — owned by the ripper, sweep+patch running/crashed.
    Sweeping,
    /// Capture stopped cleanly; identity, metadata and recovery paths are retained.
    Stopped,
    /// was `.ripped` — handed off; the mux worker should pick it up.
    Ripped,
    /// was `.done` — muxed, title confident, ready for the mover.
    Done,
    /// Held for operator confirmation, before mux for an unproved title identity
    /// or after mux for an uncertain metadata match (formerly `.review`).
    Review,
    /// was `.completed` — mover finished / process-level clean completion.
    Completed,
    /// was `.failed` — terminal.
    Failed,
    /// was `.aborted-loss` — resumable failure (loss over threshold).
    AbortedLoss,
}

/// One deliverable in a staging dir. Movies have exactly one; a TV disc has one
/// per selected episode title. The mover files each in disc/`outputs` order.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Output {
    /// On-disk filename in the staging dir (the muxed `.mkv`/`.m2ts`, or the
    /// promoted `.iso`).
    pub filename: String,
    /// Index into the disc's full `titles[]` this output was muxed from.
    #[serde(default)]
    pub title_index: usize,
    /// Stable source identity; numeric indices are only scan-local hints.
    /// Older plans without this proof require review before remuxing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_identity: Option<crate::title_identity::TitleIdentity>,
    /// Episode number for a TV output (`None` for a movie / single feature).
    #[serde(default)]
    pub episode: Option<u16>,
    /// TMDB episode name, empty when unknown (degraded/sequential).
    #[serde(default)]
    pub episode_name: String,
    /// Set once the mover has filed this output to the library.
    #[serde(default)]
    pub moved: bool,
}

// A loss that could not be measured is NaN, which JSON has only as `null`.
fn nan_if_null<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    let loss: Option<f64> = serde::Deserialize::deserialize(d)?;
    Ok(loss.unwrap_or(f64::NAN))
}

/// Rip/sweep telemetry carried across the hand-off (was the `RippedMarker`
/// `rip_*` / `sweep_*` fields). Every field is `#[serde(default)]` so a marker
/// written by an older/leaner path still parses.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RipStats {
    #[serde(default)]
    pub elapsed_secs: f64,
    #[serde(default)]
    pub errors: u32,
    #[serde(default, deserialize_with = "nan_if_null")]
    pub lost_video_secs: f64,
    #[serde(default)]
    pub last_sector: u64,
    #[serde(default)]
    pub sweep_errors: u32,
    #[serde(default, deserialize_with = "nan_if_null")]
    pub sweep_total_lost_ms: f64,
    #[serde(default, deserialize_with = "nan_if_null")]
    pub sweep_main_lost_ms: f64,
    #[serde(default)]
    pub sweep_num_bad_ranges: u32,
    #[serde(default)]
    pub sweep_largest_gap_ms: f64,
}

/// The unified per-disc state — one JSON, carrying lifecycle `state` plus all
/// the data that used to live spread across the marker payloads (RippedMarker,
/// the `.done`/`.review` metadata body, the `.failed`/`.aborted-loss` reasons,
/// `.restart_count`, and the `.disc-label`).
///
/// Every non-`state`/`schema` field is `#[serde(default)]` so partially-written
/// or migrated files parse, and so adding a field never breaks an on-disk file.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DiscState {
    pub schema: u32,
    pub state: StagingState,
    /// Durable operator selection; worker snapshots cannot replace it.
    #[serde(default)]
    pub user_metadata: Option<UserMetadata>,
    #[serde(default)]
    pub disc_identity: String,
    #[serde(default)]
    pub metadata_revision: u64,
    #[serde(default)]
    pub replan_required: bool,
    /// Requires a new operator confirmation, not replay of saved metadata.
    #[serde(default)]
    pub title_identity_review: bool,
    /// An interrupted Start over must finish deleting old artifacts before reuse.
    #[serde(default)]
    pub reset_in_progress: bool,

    // --- orthogonal lifecycle annotations ---------------------------------
    #[serde(default)]
    pub restart_count: u64,
    /// `.muxing` exclusion lock: the mux worker owns this dir right now.
    #[serde(default)]
    pub muxing: bool,
    /// `.accept-loss` one-shot: operator chose to deliver despite the loss.
    #[serde(default)]
    pub accept_loss: bool,
    /// Terminal `.failed` reason (None for a non-JSON/operator-cancel failure).
    #[serde(default)]
    pub failure_reason: Option<String>,
    /// Count of abort-on-loss outcomes (informational; the dir stays resumable).
    #[serde(default)]
    pub aborted_loss_attempt: u64,
    /// Why the capture was held for loss before another pass began on it.
    #[serde(default)]
    pub held_loss: Option<String>,
    /// E7034 hold on a `Ripped` dir: its keys need the disc's Volume ID (never saved,
    /// J6), so the mux worker stops re-dispatching it until the disc is inserted.
    #[serde(default)]
    pub needs_disc: bool,

    // --- identity / routing (was the `.disc-label` file + done body) -------
    /// Raw volume label of the captured disc (the value legacy `.disc-label` held).
    #[serde(default)]
    pub disc_label: String,
    /// The disc's own label as displayed (distinct from the resolved `title`).
    #[serde(default)]
    pub disc_name: String,
    #[serde(default)]
    pub disc_format: String,
    /// Resolved display title (TMDB or disc-derived).
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub year: u16,
    /// Unknown or missing reads back as Movie.
    #[serde(default, deserialize_with = "crate::server::planner::lenient")]
    pub media_type: MediaKind,
    #[serde(default)]
    pub tmdb_id: u64,
    #[serde(default)]
    pub tmdb_poster: String,
    #[serde(default)]
    pub tmdb_overview: String,
    #[serde(default)]
    pub season: Option<u16>,
    #[serde(default)]
    pub disc_number: Option<u16>,
    #[serde(default)]
    pub episode_start: Option<u16>,
    #[serde(default)]
    pub title_confident: bool,
    /// The saved title came from a confident TMDB match, so a later scan may reuse
    /// it without a lookup (a raw-label fallback or a guess is looked up again).
    #[serde(default)]
    pub tmdb_confident: bool,

    // --- capture handles + mux-reconstruction knobs (was RippedMarker) -----
    #[serde(default)]
    pub iso_path: String,
    #[serde(default)]
    pub mapfile_path: String,
    #[serde(default)]
    pub max_retries: u8,
    #[serde(default)]
    pub abort_on_lost_secs: u32,
    #[serde(default)]
    pub origin_device: String,
    #[serde(default)]
    pub rip: RipStats,

    // --- deliverables ------------------------------------------------------
    /// Execution mode chosen when capture started (the Config output_format vocabulary).
    /// None is an older job whose local plan may supply the container on resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_format: Option<String>,
    /// One entry per output. Movies = 1; TV = N episodes. The mover files each.
    #[serde(default)]
    pub outputs: Vec<Output>,

    #[serde(default)]
    pub date: String,
    #[serde(default)]
    pub resumed: bool,

    // --- operator title choice (design §4.2, §4.3) ---------------------------
    /// The operator's titles, in order: a Movie's feature or a TV episode set. Remapped by
    /// identity on replan and resume; a binary that predates it ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_pick: Option<Vec<crate::title_identity::TitleIdentity>>,
    /// The episode suggestion a held plan is waiting on the operator to confirm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode_confirm: Option<crate::server::planner::EpisodeConfirm>,
}

impl DiscState {
    /// The disc labels a plan reads season and disc numbers from: the raw volume label,
    /// then the displayed disc name.
    pub(crate) fn labels(&self) -> [&str; 2] {
        [self.disc_label.as_str(), self.disc_name.as_str()]
    }

    /// The metadata this job plans and files under: the operator's correction over the saved
    /// match, over its labels (design §3.1).
    pub(crate) fn resolved_media(&self) -> MediaMetadata {
        let saved = MediaMetadata {
            title: self.title.clone(),
            year: self.year,
            tmdb_id: self.tmdb_id,
            kind: Some(self.media_type),
            ..MediaMetadata::default()
        };
        let operator =
            (self.user_metadata.as_ref()).map_or_else(MediaMetadata::default, |m| m.as_media());
        let mut media = MediaMetadata::resolve(&operator, Some(&saved), &self.labels());
        if media.kind == Some(MediaKind::Tv) {
            media.episode_start = media.episode_start.or(self.episode_start);
        }
        media
    }

    /// [`Self::resolved_media`] with the saved title pick remapped onto `titles`.
    pub(crate) fn title_request(
        &self,
        titles: &[libfreemkv::DiscTitle],
    ) -> crate::server::planner::TitleRequest {
        crate::server::planner::TitleRequest::new(
            self.resolved_media(),
            self.title_pick.as_deref(),
            titles,
        )
    }

    /// Record the resolved kind, season and disc number the mover files under (R5).
    pub(crate) fn stamp_resolved(&mut self, media: &MediaMetadata) {
        self.media_type = media.kind.unwrap_or_default();
        self.season = media.season;
        self.disc_number = media.disc;
    }

    /// A minimal `DiscState` in the given lifecycle state — every data field
    /// default. Used by transition helpers that seed a fresh file and by tests.
    pub fn new(state: StagingState) -> Self {
        DiscState {
            schema: DISC_STATE_SCHEMA,
            state,
            user_metadata: None,
            disc_identity: String::new(),
            metadata_revision: 0,
            replan_required: false,
            title_identity_review: false,
            reset_in_progress: false,
            restart_count: 0,
            muxing: false,
            accept_loss: false,
            failure_reason: None,
            aborted_loss_attempt: 0,
            held_loss: None,
            needs_disc: false,
            disc_label: String::new(),
            disc_name: String::new(),
            disc_format: String::new(),
            title: String::new(),
            year: 0,
            media_type: MediaKind::default(),
            tmdb_id: 0,
            tmdb_poster: String::new(),
            tmdb_overview: String::new(),
            season: None,
            disc_number: None,
            episode_start: None,
            title_confident: false,
            tmdb_confident: false,
            iso_path: String::new(),
            mapfile_path: String::new(),
            max_retries: 0,
            abort_on_lost_secs: 0,
            origin_device: String::new(),
            rip: RipStats::default(),
            output_format: None,
            outputs: Vec::new(),
            date: String::new(),
            resumed: false,
            title_pick: None,
            episode_confirm: None,
        }
    }
}

/// Path of the `state.json` in a staging dir.
fn state_path(staging_disc_dir: &Path) -> PathBuf {
    staging_disc_dir.join(STATE_FILE)
}

/// Read and parse `state.json`. `None` when absent or unparseable — callers
/// treat `None` as "no unified state yet" and fall back to the legacy scan.
pub fn read_state(staging_disc_dir: &Path) -> Option<DiscState> {
    let bytes = std::fs::read(state_path(staging_disc_dir)).ok()?;
    let st: DiscState = serde_json::from_slice(&bytes).ok()?;
    // A file from a different schema (e.g. the schema-1 RippedMarker) deserves
    // the same None as "absent": its `#[serde(default)]` fields would otherwise
    // resume on defaulted state. Only the current schema is a unified state.
    (st.schema == DISC_STATE_SCHEMA).then_some(st)
}

/// Prefix of the reason on every "held: state.json unreadable" operator card, so
/// the card can be cleared (and only it) once the file reads again.
pub const STATE_HELD_PREFIX: &str = "Auto-resume held: ";

/// Why an existing `state.json` can't be used. `transient` = an I/O error
/// (EIO/ESTALE: retry may succeed); otherwise the bytes are corrupt or foreign.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateUnreadable {
    pub reason: String,
    pub transient: bool,
    /// Raw error text for logs; kept out of `reason` (the card de-dupe key).
    pub detail: String,
    /// The read's own error kind (EIO, ESTALE, …), or `InvalidData` for bad contents.
    pub kind: io::ErrorKind,
}

impl StateUnreadable {
    pub fn io(e: &io::Error) -> Self {
        StateUnreadable {
            reason: "state.json could not be read (I/O error)".to_string(),
            transient: true,
            detail: e.to_string(),
            kind: e.kind(),
        }
    }

    pub fn invalid(reason: String) -> Self {
        StateUnreadable {
            reason,
            transient: false,
            detail: String::new(),
            kind: io::ErrorKind::InvalidData,
        }
    }

    /// As an error that keeps the storage failure's kind (never a plain conflict).
    pub fn to_io_error(&self) -> io::Error {
        io::Error::new(self.kind, self.log_text())
    }

    /// Reason plus the raw error detail, for logs.
    pub fn log_text(&self) -> String {
        if self.detail.is_empty() {
            self.reason.clone()
        } else {
            format!("{} ({})", self.reason, self.detail)
        }
    }

    /// Operator-card reason (starts with [`STATE_HELD_PREFIX`]).
    pub fn held_reason(&self) -> String {
        format!("{STATE_HELD_PREFIX}{}", self.reason)
    }

    /// Operator-card hint: retry for an I/O error, repair for bad contents.
    pub fn hint(&self) -> &'static str {
        if self.transient {
            "state.json in this staging dir exists but could not be read (I/O error, e.g. a staging/NFS mount problem), so the rip is held and the ISO kept; check the staging mount; this card clears once state.json reads again, then click Resume (or re-insert the disc) to retry"
        } else {
            "state.json in this staging dir is corrupt or from another autorip version, so the deliverable plan (movie vs. TV episodes) is unknown; the rip is held and the ISO kept. Restore or repair state.json to resume. Deleting it instead delivers the disc as ONE title — a TV disc's episodes would not be split"
        }
    }
}

/// `state.json` read that tells a missing file (normal) apart from one that
/// exists but can't be trusted (I/O error, unparseable, or a foreign schema).
pub(crate) enum StateRead {
    Absent,
    Valid(Box<DiscState>),
    Unreadable(StateUnreadable),
}

pub(crate) fn read_state_checked(staging_disc_dir: &Path) -> StateRead {
    let bytes = match std::fs::read(state_path(staging_disc_dir)) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return StateRead::Absent,
        Err(e) => return StateRead::Unreadable(StateUnreadable::io(&e)),
    };
    match serde_json::from_slice::<DiscState>(&bytes) {
        Ok(st) if st.schema == DISC_STATE_SCHEMA => StateRead::Valid(Box::new(st)),
        Ok(st) => StateRead::Unreadable(StateUnreadable::invalid(format!(
            "state.json is schema {} (expected {DISC_STATE_SCHEMA})",
            st.schema
        ))),
        Err(e) => StateRead::Unreadable(StateUnreadable::invalid(format!(
            "state.json is unparseable: {e}"
        ))),
    }
}

// Load state for a read-modify-write: the existing state, or a fresh `default`
// when absent. REFUSES (Err) when state.json exists but is unreadable, so a
// writer never replaces a held (e.g. TV) plan with an empty valid one.
pub(crate) fn state_for_write(
    staging_disc_dir: &Path,
    default: StagingState,
) -> io::Result<DiscState> {
    match read_state_checked(staging_disc_dir) {
        StateRead::Valid(st) if st.reset_in_progress => Err(io::Error::other(
            "capture reset was interrupted; choose Start over to finish cleanup",
        )),
        StateRead::Valid(st) => Ok(*st),
        StateRead::Absent => Ok(DiscState::new(default)),
        StateRead::Unreadable(u) => {
            tracing::error!(
                path = %state_path(staging_disc_dir).display(),
                "{} — refusing to overwrite it; the dir is held for the operator",
                u.log_text()
            );
            Err(io::Error::new(u.kind, u.held_reason()))
        }
    }
}

/// Durably (over)write `state.json` for a staging dir: one atomic
/// `tmp → fsync → rename → dir-fsync`. Best-effort — logs on failure like the
/// other marker writers, since callers are on paths with nothing useful to do
/// with a write error.
pub fn write_state(staging_disc_dir: &Path, st: &DiscState) {
    if let Err(e) = try_write_state(staging_disc_dir, st) {
        // ERROR, not WARN: a dropped write leaves a terminal transition stuck in
        // its prior state — e.g. a quarantined-but-still-`Ripped` dir re-dispatches
        // to the mux worker forever. Must be diagnosable, never buried in a warn.
        tracing::error!(path = %state_path(staging_disc_dir).display(), error = %e, "failed to write state.json");
    }
}

/// Fallible durable `state.json` write — same bytes as [`write_state`] but
/// propagates the I/O error so callers that must gate a follow-on action (e.g.
/// the fresh-rip hand-off gating auto-eject on a durable marker) can refuse to
/// proceed when the write did not land.
pub fn try_write_state(staging_disc_dir: &Path, st: &DiscState) -> io::Result<()> {
    try_write_state_inner(staging_disc_dir, st)
}

/// The operator's terminal Cancel of a held rip: `Failed`, dropping any title-identity
/// hold. Checked and written under the state lock; `Ok(false)` when it is no longer
/// held (a concurrent confirmation won), leaving it untouched.
pub fn cancel_held(dir: &Path) -> io::Result<bool> {
    let lock = state_lock(dir);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut st = match read_state_checked(dir) {
        StateRead::Valid(st) if st.state == StagingState::Review && !st.reset_in_progress => *st,
        StateRead::Valid(_) | StateRead::Absent => return Ok(false),
        StateRead::Unreadable(u) => return Err(u.to_io_error()),
    };
    st.state = StagingState::Failed;
    st.failure_reason = Some("cancelled by operator".to_string());
    st.muxing = false;
    st.title_identity_review = false;
    apply_user_metadata(&mut st);
    write_state_unlocked(dir, &st)?;
    Ok(true)
}

fn try_write_state_inner(staging_disc_dir: &Path, st: &DiscState) -> io::Result<()> {
    let lock = state_lock(staging_disc_dir);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut st = st.clone();
    match read_state_checked(staging_disc_dir) {
        StateRead::Valid(saved) if saved.reset_in_progress => {
            return Err(io::Error::other(
                "capture reset must finish before writing job state",
            ));
        }
        StateRead::Valid(saved) => {
            // A lifecycle snapshot cannot change capture identity. Fresh capture
            // stamps its mode through start_sweep's mutation; reset clears it.
            if saved.output_format.is_some() {
                st.output_format = saved.output_format;
            }
            st.user_metadata = saved.user_metadata;
            st.title_pick = saved.title_pick;
            st.episode_confirm = saved.episode_confirm;
            st.metadata_revision = saved.metadata_revision;
            st.replan_required = saved.replan_required;
            st.title_identity_review = saved.title_identity_review;
            if !saved.disc_identity.is_empty() {
                st.disc_identity = saved.disc_identity;
            }
        }
        StateRead::Unreadable(u) => return Err(u.to_io_error()),
        StateRead::Absent => (),
    }
    apply_user_metadata(&mut st);
    write_state_unlocked(staging_disc_dir, &st)
}

fn metadata_changes_plan(st: &DiscState, metadata: &UserMetadata) -> bool {
    // An unknown detected type already reads as Movie; a TV plan also names its season.
    let resolved = MediaMetadata::resolve(&metadata.as_media(), None, &st.labels());
    let tv = metadata.media_type.is_tv();
    // A stamped plan's kind is `media_type`; `resolved_media` already holds the correction.
    // An uncorrected job plans from its labels too, which can make TV of a saved Movie.
    let plan_kind = match &st.user_metadata {
        Some(_) => st.media_type,
        None => st.resolved_media().kind.unwrap_or(st.media_type),
    };
    plan_kind != metadata.media_type
        || (tv && st.tmdb_id != metadata.tmdb_id)
        || (tv && (st.season != resolved.season || st.disc_number != resolved.disc))
        || st.episode_start != metadata.episode_start
}

fn apply_user_metadata(st: &mut DiscState) {
    if st.title_identity_review {
        st.state = StagingState::Review;
        return;
    }
    if let Some(metadata) = st.user_metadata.clone() {
        // A single pass keeps no image to plan from: its finished file takes the correction's name.
        let has_image = st.max_retries != 0 || !st.iso_path.is_empty();
        if has_image && !st.outputs.is_empty() && metadata_changes_plan(st, &metadata) {
            st.replan_required = true;
        }
        metadata.apply(st);
        if st.state == StagingState::Review
            && (!st.outputs.is_empty() || st.iso_path.is_empty() || st.replan_required)
        {
            st.state = StagingState::Done;
        }
    }
    if st.replan_required
        && matches!(
            st.state,
            StagingState::Done | StagingState::Completed | StagingState::Review
        )
    {
        st.state = StagingState::Ripped;
    }
}

/// Acknowledge a correction only after its durable write. Existing capture
/// filenames and recovery data stay attached to the same staging entry.
pub fn save_user_metadata(dir: &Path, metadata: UserMetadata) -> io::Result<u64> {
    save_user_metadata_inner(dir, metadata, None, false)
}

/// Resolve a durable review without requiring its original drive to be present.
pub fn save_review_metadata(dir: &Path, metadata: UserMetadata) -> io::Result<u64> {
    save_user_metadata_inner(dir, metadata, None, true)
}

/// Hold a job for operator confirmation (an unproved legacy plan, or a plan only the
/// operator can settle) without discarding its captured image or outputs.
pub(super) fn hold_title_identity_review(
    dir: &Path,
    iso: &Path,
    mapfile: &Path,
    reason: &str,
) -> io::Result<()> {
    let lock = state_lock(dir);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut st = state_for_write(dir, StagingState::Review)?;
    st.state = StagingState::Review;
    st.title_identity_review = true;
    st.failure_reason = Some(reason.to_string());
    st.needs_disc = false;
    st.iso_path = iso.to_string_lossy().into_owned();
    st.mapfile_path = mapfile.to_string_lossy().into_owned();
    write_state_unlocked(dir, &st)
}

/// Initialize a newly identified job and commit its correction in the same
/// transaction. Refusals must not apply an older correction or change identity.
pub(super) fn save_user_metadata_for_device(
    dir: &Path,
    metadata: UserMetadata,
    identity: &str,
    label: &str,
    device: &str,
) -> io::Result<u64> {
    save_user_metadata_inner(dir, metadata, Some((identity, label, device)), false)
}

fn save_user_metadata_inner(
    dir: &Path,
    mut metadata: UserMetadata,
    origin: Option<(&str, &str, &str)>,
    require_review: bool,
) -> io::Result<u64> {
    if !metadata.media_type.is_tv() {
        metadata.episode_start = None;
        metadata.season = None;
        metadata.disc = None;
    } else if metadata.episode_start == Some(0) {
        return Err(io::Error::other(
            "First episode must be between 1 and 65535",
        ));
    } else if metadata.season == Some(0) || metadata.disc == Some(0) {
        return Err(io::Error::other(
            "Season and disc must be between 1 and 65535",
        ));
    }
    let lock = state_lock(dir);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut st = match read_state_checked(dir) {
        StateRead::Valid(st) => *st,
        StateRead::Absent if origin.is_some() => DiscState::new(StagingState::Stopped),
        StateRead::Unreadable(u) => return Err(u.to_io_error()),
        StateRead::Absent => {
            return Err(io::Error::other(
                "staging state unavailable; retry after scan",
            ));
        }
    };
    if st.reset_in_progress {
        return Err(io::Error::other(
            "capture reset is incomplete; finish Start over before editing metadata",
        ));
    }
    if require_review && st.state != StagingState::Review {
        return Err(io::Error::other("not a held rip"));
    }
    if matches!(st.state, StagingState::Done | StagingState::Completed) {
        return Err(io::Error::other(
            "delivery has started; the staged job can no longer be retitled",
        ));
    }
    let mut needs_replan = false;
    if st.title_identity_review {
        if st.iso_path.is_empty() {
            return Err(io::Error::other(
                "review needs the retained ISO to rebuild the title plan",
            ));
        }
        st.title_identity_review = false;
        st.replan_required = true;
        needs_replan = true;
    }
    // Use the persisted execution mode, not settings which may have changed
    // since capture began.
    let plan_changes = metadata_changes_plan(&st, &metadata);
    if plan_changes
        && st.max_retries == 0
        && st.iso_path.is_empty()
        && (st.state == StagingState::Sweeping || !st.outputs.is_empty())
    {
        return Err(io::Error::other(
            "changing the episode plan needs a saved ISO; stop this single-pass rip first",
        ));
    }
    if (plan_changes && !st.outputs.is_empty())
        || (st.state == StagingState::Review && st.outputs.is_empty() && !st.iso_path.is_empty())
    {
        st.replan_required = true;
        needs_replan = true;
    }
    // A replan rebuilds outputs from the saved image; once it was pruned after the
    // mux (checked under the lock the prune holds), refuse rather than flag one.
    if needs_replan && !saved_image_present(dir, &st) {
        return Err(io::Error::other(
            "this rip's saved disc image is no longer in staging (it is removed after muxing unless Keep ISO is on), so its title plan cannot be rebuilt. The correction was not saved; keep the current plan, or rip the disc again to change it",
        ));
    }
    st.metadata_revision = st
        .metadata_revision
        .checked_add(1)
        .ok_or_else(|| io::Error::other("metadata revision exhausted"))?;
    if let Some((identity, label, device)) = origin {
        st.disc_identity = identity.to_string();
        st.disc_label = label.to_string();
        st.origin_device = device.to_string();
    }
    // An episode set names no one feature: a Movie plans its main title, not the first episode.
    if !metadata.media_type.is_tv() && st.title_pick.as_ref().is_some_and(|p| p.len() > 1) {
        st.title_pick = None;
    }
    st.user_metadata = Some(metadata);
    // Apply the NEW correction and its Review -> Done/Ripped transition before
    // the sole durable write, never in a preliminary transaction using old data.
    apply_user_metadata(&mut st);
    if st.state == StagingState::Ripped && st.replan_required {
        st.failure_reason = None;
        st.needs_disc = false;
    }
    write_state_unlocked(dir, &st)?;
    // Return this commit's revision while still holding the state lock: a
    // subsequent read could instead observe another request's commit.
    Ok(st.metadata_revision)
}

// Whether the capture's ISO is still in staging. A stat error reads as absent
// (the save is refused and can be retried); legacy jobs find it by listing.
fn saved_image_present(dir: &Path, st: &DiscState) -> bool {
    if st.iso_path.is_empty() {
        return super::resume::find_iso_and_mapfile(dir).is_some();
    }
    std::fs::metadata(dir.join(&st.iso_path)).is_ok_and(|m| m.is_file())
}

/// Commit a rebuilt plan only if its metadata is still current.
pub fn save_replanned_outputs(dir: &Path, revision: u64, outputs: Vec<Output>) -> io::Result<()> {
    let lock = state_lock(dir);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut st = state_for_write(dir, StagingState::Ripped)?;
    if st.metadata_revision != revision {
        return Err(io::Error::other(
            "title changed while planning; retrying with the latest selection",
        ));
    }
    st.outputs = outputs;
    st.replan_required = false;
    st.episode_confirm = None;
    write_state_unlocked(dir, &st)
}

/// Persist the episode suggestion a held plan waits on (or clear it), so the operator's
/// confirmation dialog can show it after a restart.
pub(crate) fn record_episode_confirm(
    dir: &Path,
    confirm: Option<&crate::server::planner::EpisodeConfirm>,
) {
    if read_state(dir).is_some_and(|st| st.episode_confirm.as_ref() != confirm) {
        mutate_state_if_present(dir, |st| st.episode_confirm = confirm.cloned());
    }
}

/// Where an operator title pick is saved from: a drive's scanned job (which may have no
/// `state.json` yet), or a held capture in Review.
pub(crate) enum PickOrigin<'a> {
    Device {
        identity: &'a str,
        label: &'a str,
        device: &'a str,
    },
    Review,
}

/// Save the operator's titles (`None` = automatic) as a correction (design §4.2, §4.3): a new
/// revision that clears the waiting suggestion and replans a job that already has a plan.
/// `expected_revision` refuses a dialog opened before another correction; `check` validates
/// the pick against the job under the state lock. Returns the committed revision.
pub(crate) fn save_title_pick(
    dir: &Path,
    pick: Option<Vec<crate::title_identity::TitleIdentity>>,
    origin: PickOrigin,
    expected_revision: Option<u64>,
    check: impl FnOnce(&DiscState) -> io::Result<()>,
) -> io::Result<u64> {
    let review = matches!(origin, PickOrigin::Review);
    let lock = state_lock(dir);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut st = match read_state_checked(dir) {
        StateRead::Valid(st) => *st,
        StateRead::Absent if !review => DiscState::new(StagingState::Stopped),
        StateRead::Unreadable(u) => return Err(u.to_io_error()),
        StateRead::Absent => {
            return Err(io::Error::other(
                "staging state unavailable; retry after scan",
            ));
        }
    };
    if st.reset_in_progress {
        return Err(io::Error::other(
            "capture reset is incomplete; finish Start over before choosing titles",
        ));
    }
    if review && st.state != StagingState::Review {
        return Err(io::Error::other("not a held rip"));
    }
    if matches!(st.state, StagingState::Done | StagingState::Completed) {
        return Err(io::Error::other(
            "delivery has started; the staged job's titles can no longer be changed",
        ));
    }
    if expected_revision.is_some_and(|expected| expected != st.metadata_revision) {
        return Err(io::Error::other(
            "the disc's title or titles changed meanwhile; refresh and choose again",
        ));
    }
    check(&st)?;
    let changes = st.title_pick != pick;
    let mut needs_replan = false;
    if st.title_identity_review {
        if st.iso_path.is_empty() {
            return Err(io::Error::other(
                "review needs the retained ISO to rebuild the title plan",
            ));
        }
        st.title_identity_review = false;
        st.replan_required = true;
        needs_replan = true;
    }
    if changes
        && st.max_retries == 0
        && st.iso_path.is_empty()
        && (st.state == StagingState::Sweeping || !st.outputs.is_empty())
    {
        return Err(io::Error::other(
            "changing the titles needs a saved ISO; stop this single-pass rip first",
        ));
    }
    if (changes && !st.outputs.is_empty())
        || (st.state == StagingState::Review && !st.iso_path.is_empty())
    {
        st.replan_required = true;
        needs_replan = true;
    }
    if needs_replan && !saved_image_present(dir, &st) {
        return Err(io::Error::other(
            "this rip's saved disc image is no longer in staging, so its titles cannot be changed; rip the disc again to change them",
        ));
    }
    st.metadata_revision = st
        .metadata_revision
        .checked_add(1)
        .ok_or_else(|| io::Error::other("metadata revision exhausted"))?;
    if let PickOrigin::Device {
        identity,
        label,
        device,
    } = origin
    {
        st.disc_identity = identity.to_string();
        st.disc_label = label.to_string();
        st.origin_device = device.to_string();
    }
    st.title_pick = pick;
    st.episode_confirm = None;
    // Confirming a held capture's titles also confirms the name it shows, as Keep this name.
    if review && st.user_metadata.is_none() {
        st.user_metadata = Some(UserMetadata::shown_by(&st));
    }
    apply_user_metadata(&mut st);
    if st.state == StagingState::Ripped && st.replan_required {
        st.failure_reason = None;
        st.needs_disc = false;
    }
    write_state_unlocked(dir, &st)?;
    Ok(st.metadata_revision)
}

fn write_state_unlocked(staging_disc_dir: &Path, st: &DiscState) -> io::Result<()> {
    let p = state_path(staging_disc_dir);
    let serialized = serde_json::to_string_pretty(st).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("serialise state.json: {e}"),
        )
    })?;
    write_marker_durable(&p, serialized.as_bytes())
}

/// Read-modify-write `state.json`: apply `f` to the current state (or a
/// fresh `new(default_state)` when the file is absent) and durably
/// rewrite it. This is the single transition primitive; a transition
/// mutates fields, it never blows away accumulated data. Safe because
/// one writer owns a staging dir at a time (the sweeping/muxing
/// ownership rules, now fields).
///
/// Serialized per job. Errs on unreadable state or a failed durable write.
pub fn mutate_state(
    staging_disc_dir: &Path,
    default_state: StagingState,
    f: impl FnOnce(&mut DiscState),
) -> io::Result<()> {
    let lock = state_lock(staging_disc_dir);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut st = state_for_write(staging_disc_dir, default_state)?;
    f(&mut st);
    apply_user_metadata(&mut st);
    write_state_unlocked(staging_disc_dir, &st)
}

/// The operator accepts the loss a job was stopped for, and the job goes on: a staged image
/// back to the mux worker with the one-shot override armed, the finished file of a
/// single-pass rip (which has no image) to the mover. Errs, changing nothing, when there is
/// neither, or when the state cannot be saved.
pub fn accept_loss(dir: &Path) -> io::Result<()> {
    if super::resume::find_iso_and_mapfile(dir).is_none() {
        let finished = read_state(dir).filter(|st| {
            st.state == StagingState::AbortedLoss
                && !st.outputs.is_empty()
                && (st.outputs.iter()).all(|o| fsync_output_file(&dir.join(&o.filename)))
        });
        let Some(st) = finished else {
            return Err(io::Error::other(
                "neither a disc image nor a finished file is staged; rip the disc again",
            ));
        };
        return mark_handoff(dir, st.title_confident, |_| ());
    }
    if read_state(dir).is_some() {
        mutate_state_if_present(dir, apply_accept_loss_reopen);
    } else {
        write_accept_loss_marker(dir);
    }
    if !accept_loss_requested(dir) {
        return Err(io::Error::other(
            "could not save the accept-damage override (check staging permissions)",
        ));
    }
    let _ = std::fs::remove_file(dir.join(FAILED_MARKER));
    clear_aborted_loss_marker(dir);
    clear_restart_count(dir);
    crate::server::muxer::release_retry_hold(dir);
    Ok(())
}

/// A terminal/abort dir back to the re-muxable `Ripped` hand-off state, the one-shot
/// override armed and the failure bookkeeping cleared. A dir in any other state keeps it
/// (a `Done`/`Completed` dir is never wrongly reopened).
pub fn apply_accept_loss_reopen(s: &mut DiscState) {
    if matches!(s.state, StagingState::AbortedLoss | StagingState::Failed) {
        s.state = StagingState::Ripped;
        s.accept_loss = true;
    }
    s.failure_reason = None;
    s.restart_count = 0;
}

/// Read-modify-write `state.json` ONLY if it already exists — a no-op when
/// absent. Used by lock-clearing / one-shot-consuming helpers that must not
/// conjure a state file for a dir that has none (e.g. clearing `.muxing` on a
/// legacy dir, consuming `.accept-loss`).
pub fn mutate_state_if_present(staging_disc_dir: &Path, f: impl FnOnce(&mut DiscState)) {
    let lock = state_lock(staging_disc_dir);
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(mut st) = read_state(staging_disc_dir) {
        if st.reset_in_progress {
            return;
        }
        f(&mut st);
        apply_user_metadata(&mut st);
        if let Err(e) = write_state_unlocked(staging_disc_dir, &st) {
            tracing::error!(path = %staging_disc_dir.display(), error = %e, "failed to update staging state");
        }
    }
}

/// Set or lift the E7034 hold ([`DiscState::needs_disc`]) on a dir with a `state.json`.
/// A write only when it changes, so lifting an unset hold touches nothing.
pub fn set_needs_disc(staging_disc_dir: &Path, needs_disc: bool) {
    if read_state(staging_disc_dir).is_some_and(|st| st.needs_disc != needs_disc) {
        mutate_state_if_present(staging_disc_dir, |st| st.needs_disc = needs_disc);
    }
}

impl DiscState {
    /// Reconstruct the mux worker's [`crate::server::muxer::RippedMarker`] from this
    /// state so the mux/resume path can keep dealing in `RippedMarker` while the
    /// persistence layer is unified `state.json`. `mkv_filename` comes from the
    /// first output (movies have exactly one; TV outputs are muxed per entry).
    pub fn to_ripped_marker(&self) -> crate::server::muxer::RippedMarker {
        crate::server::muxer::RippedMarker {
            schema_version: crate::server::muxer::RIPPED_MARKER_SCHEMA,
            iso_path: self.iso_path.clone(),
            mapfile_path: self.mapfile_path.clone(),
            display_name: self.title.clone(),
            disc_format: self.disc_format.clone(),
            mkv_filename: self
                .outputs
                .first()
                .map(|o| o.filename.clone())
                .unwrap_or_default(),
            tmdb_title: self.title.clone(),
            tmdb_year: self.year,
            tmdb_poster: self.tmdb_poster.clone(),
            tmdb_overview: self.tmdb_overview.clone(),
            tmdb_media_type: self.media_type,
            max_retries: self.max_retries,
            abort_on_lost_secs: self.abort_on_lost_secs,
            rip_elapsed_secs: self.rip.elapsed_secs,
            rip_errors: self.rip.errors,
            rip_lost_video_secs: self.rip.lost_video_secs,
            rip_last_sector: self.rip.last_sector,
            origin_device: self.origin_device.clone(),
            sweep_errors: self.rip.sweep_errors,
            sweep_total_lost_ms: self.rip.sweep_total_lost_ms,
            sweep_main_lost_ms: self.rip.sweep_main_lost_ms,
            sweep_num_bad_ranges: self.rip.sweep_num_bad_ranges,
            sweep_largest_gap_ms: self.rip.sweep_largest_gap_ms,
            title_confident: self.title_confident,
        }
    }

    /// Fold a [`crate::server::muxer::RippedMarker`]'s fields into this state (used when
    /// the fresh-rip hand-off writes `state: Ripped`). Leaves lifecycle
    /// annotations (`restart_count`, `muxing`, …) untouched; the caller sets
    /// `state`.
    pub fn apply_ripped(&mut self, m: &crate::server::muxer::RippedMarker) {
        self.iso_path = m.iso_path.clone();
        self.mapfile_path = m.mapfile_path.clone();
        self.disc_format = m.disc_format.clone();
        self.title = m.tmdb_title.clone();
        self.year = m.tmdb_year;
        self.tmdb_poster = m.tmdb_poster.clone();
        self.tmdb_overview = m.tmdb_overview.clone();
        self.media_type = m.tmdb_media_type;
        self.max_retries = m.max_retries;
        self.abort_on_lost_secs = m.abort_on_lost_secs;
        self.origin_device = m.origin_device.clone();
        self.title_confident = m.title_confident;
        self.rip = RipStats {
            elapsed_secs: m.rip_elapsed_secs,
            errors: m.rip_errors,
            lost_video_secs: m.rip_lost_video_secs,
            last_sector: m.rip_last_sector,
            sweep_errors: m.sweep_errors,
            sweep_total_lost_ms: m.sweep_total_lost_ms,
            sweep_main_lost_ms: m.sweep_main_lost_ms,
            sweep_num_bad_ranges: m.sweep_num_bad_ranges,
            sweep_largest_gap_ms: m.sweep_largest_gap_ms,
        };
        // The display_name is the mover-facing title; keep it if tmdb_title was
        // empty (the two are the same at the fresh-rip call site).
        if self.title.is_empty() {
            self.title = m.display_name.clone();
        }
        // Seed the single movie output from the marker's mkv_filename when the
        // caller hasn't populated outputs (TV callers set outputs themselves).
        if self.outputs.is_empty() && !m.mkv_filename.is_empty() {
            self.outputs.push(Output {
                filename: m.mkv_filename.clone(),
                ..Default::default()
            });
        }
    }
}

// Available bytes at the given path's filesystem, via statvfs(3). None on
// any error. `unnecessary_cast` allowed: libc's f_bavail/f_frsize are
// c_ulong (u64 on x86_64 Linux, u32 on some 32-bit/BSD targets needing the cast).
#[cfg(unix)]
#[allow(clippy::unnecessary_cast)]
pub(super) fn staging_free_bytes(path: &str) -> Option<u64> {
    use std::ffi::CString;
    let cpath = CString::new(path).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let r = unsafe { libc::statvfs(cpath.as_ptr(), &mut stat) };
    if r != 0 {
        return None;
    }
    // f_bavail = blocks available to non-superuser. Multiply by frsize
    // (fundamental block size). Saturate to avoid overflow on 32-bit
    // platforms with absurdly large filesystems.
    Some((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}

// Available bytes at the given path's volume on Windows, via
// GetDiskFreeSpaceExW; matches the unix statvfs contract (None on error)
// so the pre-flight space check behaves identically cross-platform.
#[cfg(windows)]
pub(super) fn staging_free_bytes(path: &str) -> Option<u64> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    // Wide, NUL-terminated path for the …W API.
    let wide: Vec<u16> = OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // `lpFreeBytesAvailableToCaller` is the quota-aware free space for the
    // calling user — the closest analogue to statvfs `f_bavail`.
    #[allow(non_snake_case)]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            lpDirectoryName: *const u16,
            lpFreeBytesAvailableToCaller: *mut u64,
            lpTotalNumberOfBytes: *mut u64,
            lpTotalNumberOfFreeBytes: *mut u64,
        ) -> i32;
    }

    let mut free_to_caller: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_to_caller,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    // Win32 BOOL: nonzero = success.
    if ok == 0 {
        return None;
    }
    Some(free_to_caller)
}

#[cfg(not(any(unix, windows)))]
pub(super) fn staging_free_bytes(_path: &str) -> Option<u64> {
    None
}

/// Read the restart counter at `<staging_disc_dir>/.restart_count`.
/// Returns 0 if missing, unreadable, or unparseable — a missing/corrupt
/// counter must NOT cause the loop detector to trip, because that would
/// flip the dir to `.failed` on a single stray byte in the file.
pub fn restart_count(staging_disc_dir: &Path) -> u64 {
    // Unified store wins. Fall back to the legacy `.restart_count` file for
    // dirs written before the state.json migration.
    if let Some(st) = read_state(staging_disc_dir) {
        return st.restart_count;
    }
    let p = staging_disc_dir.join(RESTART_COUNT_FILE);
    match std::fs::read_to_string(&p) {
        Ok(s) => s.trim().parse::<u64>().unwrap_or(0),
        Err(_) => 0,
    }
}

/// Increment the restart counter by 1, atomically as far as best-effort
/// goes (read → +1 → write). Creates the file on first call with value
/// `1`. Returns the new value on success.
pub fn increment_restart_count(staging_disc_dir: &Path) -> io::Result<u64> {
    // Unified store: bump the field in place, preserving state + all data.
    if let Some(mut st) = read_state(staging_disc_dir) {
        st.restart_count = st.restart_count.saturating_add(1);
        try_write_state(staging_disc_dir, &st)?;
        return Ok(st.restart_count);
    }
    // Legacy fallback: bump the bare `.restart_count` file (a dir not yet
    // migrated to state.json).
    let next = restart_count(staging_disc_dir).saturating_add(1);
    let p = staging_disc_dir.join(RESTART_COUNT_FILE);
    // Atomic write via temp file + fsync + rename(2): a crash mid-write would
    // otherwise leave an empty/torn file that reads back as 0, silently
    // defeating the restart-loop guard.
    let tmp = staging_disc_dir.join(format!("{}.tmp", RESTART_COUNT_FILE));
    (|| -> io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        writeln!(f, "{}", next)?;
        f.sync_all()
    })()
    .inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    if let Err(e) = std::fs::rename(&tmp, &p) {
        // A permanent rename failure (cross-device move, ESTALE, full
        // directory) would otherwise leave the `.tmp` sibling on disk
        // forever. Best-effort cleanup, then propagate the real error.
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(next)
}

// Durably write a marker: tmp write + sync_all + rename + dir fsync, so a
// crash mid-write never leaves a torn marker. Mirrors `increment_restart_count`.
pub(crate) fn write_marker_durable(path: &Path, contents: &[u8]) -> io::Result<()> {
    write_marker_with_directory_sync(path, contents, libfreemkv::io::fsync::dir_checked)
}

fn write_marker_with_directory_sync(
    path: &Path,
    contents: &[u8],
    sync_directory: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    write_marker_phased(path, contents, sync_directory).map_err(|failure| match failure {
        MarkerWriteError::BeforePublish(error) | MarkerWriteError::AfterPublish(error) => error,
    })
}

/// Whether a failed marker write has already replaced the destination.
#[derive(Debug)]
pub(crate) enum MarkerWriteError {
    BeforePublish(io::Error),
    AfterPublish(io::Error),
}

/// Same fixed temporary path and durability contract, with publication status
/// retained for callers that must reconcile live memory after a sync failure.
pub(crate) fn write_marker_phased(
    path: &Path,
    contents: &[u8],
    sync_directory: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<(), MarkerWriteError> {
    let tmp = match path.file_name() {
        Some(name) => {
            let mut t = name.to_os_string();
            t.push(".tmp");
            path.with_file_name(t)
        }
        None => {
            return Err(MarkerWriteError::BeforePublish(io::Error::new(
                io::ErrorKind::InvalidInput,
                "marker has no file name",
            )));
        }
    };
    (|| -> io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(contents)?;
        f.sync_all()
    })()
    .inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
    .map_err(MarkerWriteError::BeforePublish)?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        // Clean up the `.tmp` sibling on a permanent rename failure
        // (cross-device move, ESTALE, full directory) so it is not
        // leaked. Best-effort, then propagate the real error.
        let _ = std::fs::remove_file(&tmp);
        return Err(MarkerWriteError::BeforePublish(e));
    }
    if let Some(parent) = path.parent() {
        sync_directory(parent).map_err(MarkerWriteError::AfterPublish)?;
    }
    Ok(())
}

/// Best-effort delete of `.restart_count`. Not finding the file is not
/// an error — the goal is "after this call, the file is absent".
pub fn clear_restart_count(staging_disc_dir: &Path) {
    // Zero the unified field (if any) and remove the legacy file. Both, so a
    // half-migrated dir can't keep a stale count on either side.
    mutate_state_if_present(staging_disc_dir, |s| s.restart_count = 0);
    let p = staging_disc_dir.join(RESTART_COUNT_FILE);
    let _ = std::fs::remove_file(&p);
}

/// Write the `.failed` marker with a structured reason. Returns whether the terminal `state:
/// Failed` actually LANDED on disk (`true`) or the state.json write failed (`false`); callers
/// that loop on the mux worker's per-tick re-dispatch should check this to raise an operator
/// card on a stuck quarantine.
pub fn write_failed_marker(staging_disc_dir: &Path, reason: &str) -> bool {
    // Terminal transition → `state: Failed`. This atomic rewrite supersedes
    // any in-progress `.sweeping`/`.muxing` ownership so `disc_owned_by_worker`
    // can't stay true on a now-terminal dir.
    let Ok(mut st) = state_for_write(staging_disc_dir, StagingState::Failed) else {
        return false;
    };
    st.state = StagingState::Failed;
    st.failure_reason = Some(reason.to_string());
    st.muxing = false;
    let landed = match try_write_state(staging_disc_dir, &st) {
        Ok(()) => true,
        Err(e) => {
            tracing::error!(
                path = %state_path(staging_disc_dir).display(),
                error = %e,
                "failed to persist terminal .failed quarantine — dir stays in its prior state and will keep re-dispatching to the mux worker until the staging mount recovers"
            );
            false
        }
    };
    // Best-effort cleanup of leftover legacy marker files (a dir migrated
    // mid-life) so the reader's legacy fallback doesn't disagree with state.json.
    remove_legacy_marker(staging_disc_dir, SWEEPING_MARKER);
    remove_legacy_marker(staging_disc_dir, MUXING_MARKER);
    landed
}

/// Best-effort removal of a named legacy marker file. Used by the unified
/// writers to clean up any pre-migration marker so the reader's legacy fallback
/// never contradicts `state.json`.
fn remove_legacy_marker(staging_disc_dir: &Path, name: &str) {
    let _ = std::fs::remove_file(staging_disc_dir.join(name));
}

/// Read the `.failed` marker's reason string. Returns None if missing
/// or unparseable.
pub fn read_failed_reason(staging_disc_dir: &Path) -> Option<String> {
    if let Some(st) = read_state(staging_disc_dir) {
        return st.failure_reason;
    }
    // Legacy fallback.
    let p = staging_disc_dir.join(FAILED_MARKER);
    let body = std::fs::read_to_string(&p).ok()?;
    let v: serde_json::Value = serde_json::from_str(&body).ok()?;
    v.get("reason")?.as_str().map(|s| s.to_string())
}

/// Write (or rewrite) the `.aborted-loss` resumable-failure marker with a
/// reason and the current attempt count. Like `write_failed_marker` this is
/// the end-of-run state for this attempt, so it supersedes the in-progress
/// `.sweeping`/`.muxing` markers (clear them). Best-effort. Returns whether the
/// `state.json` write landed (see `write_failed_marker`).
pub fn write_aborted_loss_marker(staging_disc_dir: &Path, reason: &str, attempt: u64) -> bool {
    // Resumable-failure transition → `state: AbortedLoss`, carrying the reason
    // and attempt count. Releases in-progress ownership like `.failed` does.
    let Ok(mut st) = state_for_write(staging_disc_dir, StagingState::AbortedLoss) else {
        return false;
    };
    st.state = StagingState::AbortedLoss;
    st.failure_reason = Some(reason.to_string());
    st.aborted_loss_attempt = attempt;
    st.muxing = false;
    let landed = match try_write_state(staging_disc_dir, &st) {
        Ok(()) => true,
        Err(e) => {
            tracing::error!(
                path = %state_path(staging_disc_dir).display(),
                error = %e,
                "failed to persist .aborted-loss — dir stays in its prior state and may keep re-dispatching until the staging mount recovers"
            );
            false
        }
    };
    remove_legacy_marker(staging_disc_dir, SWEEPING_MARKER);
    remove_legacy_marker(staging_disc_dir, MUXING_MARKER);
    landed
}

/// Best-effort clear of the aborted-loss state. Used when the dir is promoted to
/// a terminal `.failed` (the subsequent `write_failed_marker` sets the terminal
/// state; this only strips any leftover legacy `.aborted-loss` file so the
/// reader's fallback can't contradict it).
pub fn clear_aborted_loss_marker(staging_disc_dir: &Path) {
    remove_legacy_marker(staging_disc_dir, ABORTED_LOSS_MARKER);
}

/// `.accept-loss` — the operator has chosen to **accept** the recorded
/// main-movie loss and deliver the rip anyway, overriding `abort_on_lost_secs`.
/// Written by the `Accept damage` action; the next re-mux raises its effective
/// threshold to unlimited when this marker is present (so the abort gate
/// proceeds), then clears it — a one-shot override, not a permanent setting.
pub const ACCEPT_LOSS_MARKER: &str = ".accept-loss";

/// Set the one-shot accept-loss override. Best-effort. Records in `state.json`
/// when the dir has one (the common case — the operator acts on an existing
/// aborted dir), else writes the legacy file as a safety net.
pub fn write_accept_loss_marker(staging_disc_dir: &Path) {
    if read_state(staging_disc_dir).is_some() {
        mutate_state_if_present(staging_disc_dir, |s| s.accept_loss = true);
        return;
    }
    let p = staging_disc_dir.join(ACCEPT_LOSS_MARKER);
    if let Err(e) = write_marker_durable(&p, b"{}") {
        tracing::warn!(path = %p.display(), error = %e, "failed to write .accept-loss marker");
    }
}

/// Best-effort clear of the accept-loss override (one-shot: cleared once the
/// accepted re-mux has consumed it). Clears both stores.
pub fn clear_accept_loss_marker(staging_disc_dir: &Path) {
    mutate_state_if_present(staging_disc_dir, |s| s.accept_loss = false);
    let _ = std::fs::remove_file(staging_disc_dir.join(ACCEPT_LOSS_MARKER));
}

/// Whether the operator has requested accepting the loss for this staging dir.
pub fn accept_loss_requested(staging_disc_dir: &Path) -> bool {
    if let Some(st) = read_state(staging_disc_dir) {
        return st.accept_loss;
    }
    staging_disc_dir.join(ACCEPT_LOSS_MARKER).exists()
}

/// Read the `.aborted-loss` marker's `(reason, attempt)`. Returns None if the
/// marker is missing or unparseable; a present-but-attemptless body reads back
/// as attempt 0 (the conservative "no prior attempts recorded" value).
pub fn read_aborted_loss(staging_disc_dir: &Path) -> Option<(String, u64)> {
    if let Some(st) = read_state(staging_disc_dir) {
        if st.state != StagingState::AbortedLoss {
            return None;
        }
        let reason = st
            .failure_reason
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| "aborted on loss".to_string());
        return Some((reason, st.aborted_loss_attempt));
    }
    // Legacy fallback.
    let p = staging_disc_dir.join(ABORTED_LOSS_MARKER);
    let body = std::fs::read_to_string(&p).ok()?;
    let v: serde_json::Value = serde_json::from_str(&body).ok()?;
    let reason = v
        .get("reason")
        .and_then(|r| r.as_str())
        .unwrap_or("aborted on loss")
        .to_string();
    let attempt = v.get("attempt").and_then(|a| a.as_u64()).unwrap_or(0);
    Some((reason, attempt))
}

/// Abort-on-loss outcomes recorded so far. Read from `state.json` whatever the
/// current state: a later pass moves the dir on to `Sweeping`/`Ripped` but
/// keeps the count.
fn prior_aborted_loss_attempt(staging_disc_dir: &Path) -> u64 {
    if let Some(st) = read_state(staging_disc_dir) {
        return st.aborted_loss_attempt;
    }
    read_aborted_loss(staging_disc_dir)
        .map(|(_, a)| a)
        .unwrap_or(0)
}

/// Record an abort-on-loss outcome for `staging_disc_dir`. Reads the prior
/// attempt count from the dir's state, increments it,
/// and (re)writes a fresh `.aborted-loss` — the dir ALWAYS stays resumable
/// (never promoted to terminal `.failed`). Clears `.restart_count` (a
/// deterministically-lossy rip must not ALSO accrue crash-restart counts).
/// Always returns `false`; the `bool` return is retained so existing
/// callers compile unchanged (their terminal branch is now inert).
pub fn mark_aborted_on_loss(staging_disc_dir: &Path, reason: &str) -> bool {
    let _ = mark_aborted_on_loss_reporting_landed(staging_disc_dir, reason);
    false
}

/// Like [`mark_aborted_on_loss`], but reports whether the `.aborted-loss`
/// write actually landed, so a caller can raise an operator card on a
/// dropped write instead of silently re-dispatching forever.
pub fn mark_aborted_on_loss_reporting_landed(staging_disc_dir: &Path, reason: &str) -> bool {
    let attempt = prior_aborted_loss_attempt(staging_disc_dir).saturating_add(1);
    clear_restart_count(staging_disc_dir);
    // Loss is deterministic (a re-rip won't fix media damage), so this is never
    // promoted to terminal `.failed` by attempt count — the dir stays resumable
    // indefinitely; the operator resolves via Accept or Run-another-pass.
    write_aborted_loss_marker(staging_disc_dir, reason, attempt)
}

/// Record the raw volume label a capture plans from (its replan reads it back).
pub(super) fn stamp_capture_label(st: &mut DiscState, label: &str) {
    st.disc_label = label.to_string();
    st.disc_name = label.to_string();
}

/// Record a capture's planned outputs at its start (`None`: none planned yet, as for a
/// single-pass rip). Returns the previous plan's unmoved files, which it supersedes.
pub(super) fn stamp_capture_plan(
    st: &mut DiscState,
    plan: Option<&Result<Vec<Output>, crate::server::planner::PlanError>>,
) -> Vec<String> {
    let previous = st
        .outputs
        .iter()
        .filter(|o| !o.moved)
        .map(|o| o.filename.clone())
        .collect();
    match plan {
        Some(Ok(outputs)) => {
            st.outputs = outputs.clone();
            st.episode_confirm = None;
        }
        Some(Err(error)) => {
            st.outputs.clear();
            st.episode_confirm = error.confirm().cloned();
        }
        None => {}
    }
    previous
}

/// Muxed files a re-capture supersedes in its job dir: `previous` plan files and any other
/// muxed leftover (a stopped rip's partial under an older title). Never `keep` or the
/// capture image and map in `sources`; nothing at all while a delivery journal exists.
pub(super) fn superseded_partials(
    dir: &Path,
    previous: &[String],
    keep: &[String],
    sources: &[&str],
) -> Vec<PathBuf> {
    if !delivery_journal_absent(dir) {
        return Vec::new();
    }
    let muxed = |leaf: &str| {
        Path::new(leaf)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| ["mkv", "mk3d", "m2ts"].contains(&e.to_ascii_lowercase().as_str()))
    };
    let mut leaves: Vec<String> = previous.to_vec();
    if let Ok(entries) = std::fs::read_dir(dir) {
        leaves.extend(
            entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                .filter_map(|e| e.file_name().to_str().map(str::to_owned))
                .filter(|leaf| muxed(leaf)),
        );
    }
    leaves.sort();
    leaves.dedup();
    leaves
        .into_iter()
        .filter(|leaf| {
            Path::new(leaf)
                .file_name()
                .is_some_and(|n| n == leaf.as_str())
        })
        .filter(|leaf| !keep.contains(leaf) && !sources.contains(&leaf.as_str()))
        .map(|leaf| dir.join(leaf))
        .filter(|path| path.is_file())
        .collect()
}

/// The capture-start Sweeping write, plus the caller's fields in the same write.
/// A new sweep re-reads the disc, so the prior attempt's one-shot accept-loss,
/// E7034 needs-disc hold and hold reason no longer apply.
pub(super) fn start_sweep(dir: &Path, f: impl FnOnce(&mut DiscState)) -> io::Result<()> {
    mutate_state(dir, StagingState::Sweeping, |s| {
        s.state = StagingState::Sweeping;
        s.accept_loss = false;
        s.needs_disc = false;
        s.failure_reason = None;
        f(s);
    })
}

/// Test fixture: [`start_sweep`] with no extra fields, logging a failure.
#[cfg(test)]
pub fn write_sweeping_marker(staging_disc_dir: &Path) {
    if let Err(e) = start_sweep(staging_disc_dir, |_| {}) {
        tracing::error!(path = %staging_disc_dir.display(), error = %e, "failed to record .sweeping in state.json");
    }
}

/// Where 1.8.x set an unreadable state.json aside; now only listed as bookkeeping.
pub const UNREADABLE_STATE_ASIDE: &str = "state.json.unreadable";

/// Set the `muxing` exclusion lock in `state.json`. Called by the mux worker
/// when it begins muxing a `Ripped` dir; cleared on completion (RAII guard).
/// Best-effort — a missing lock only loses the exclusion, it never corrupts
/// state.
pub fn write_muxing_marker(staging_disc_dir: &Path) {
    // The mux-worker ownership lock is a field, set on the existing (Ripped)
    // state. Best-effort: if the dir has no state.json the lock is simply not
    // taken — same as a legacy best-effort write failing.
    mutate_state_if_present(staging_disc_dir, |s| s.muxing = true);
}

/// Whether the dir is currently held by the mux worker's `.muxing` exclusion
/// lock. Reads the marker DIRECTLY (state.json `muxing` field, or a legacy
/// `.muxing` file) without going through `snapshot_staging_disc`, so it does not
/// migrate a legacy dir as a side effect — safe on a read-only request path
/// (`handle_accept_loss`'s ownership guard). No state.json and no legacy marker
/// reads `Ok(false)`; a stat/read error other than NotFound (EACCES, ESTALE), or
/// a state.json that is unparseable or of another schema, is `Err`, so callers
/// fail closed instead of reading "not muxing".
pub(crate) fn muxing_status(staging_disc_dir: &Path) -> std::io::Result<bool> {
    let not_found = |e: &std::io::Error| e.kind() == std::io::ErrorKind::NotFound;
    match std::fs::read(state_path(staging_disc_dir)) {
        Ok(bytes) => {
            return match serde_json::from_slice::<DiscState>(&bytes) {
                Ok(st) if st.schema == DISC_STATE_SCHEMA => Ok(st.muxing),
                _ => Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "state.json is unparseable or of another schema",
                )),
            };
        }
        Err(e) if not_found(&e) => {}
        Err(e) => return Err(e),
    }
    match std::fs::symlink_metadata(staging_disc_dir.join(MUXING_MARKER)) {
        Ok(_) => Ok(true),
        Err(e) if not_found(&e) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Release the `.muxing` exclusion lock (a field). Called when the mux worker
/// finishes (or aborts) a dir. Leaves the lifecycle `state` (typically `Ripped`)
/// intact so the dir is re-dispatchable next tick, mirroring the legacy
/// "remove `.muxing`, keep `.ripped`" behaviour.
pub fn clear_muxing_marker(staging_disc_dir: &Path) {
    mutate_state_if_present(staging_disc_dir, |s| s.muxing = false);
    remove_legacy_marker(staging_disc_dir, MUXING_MARKER);
}

/// Release the `.sweeping` ownership. Called on a graceful stop / rip-thread cancel (the
/// `SweepingGuard` drop and `clear_inprogress_markers`) and, vestigially, by paths that
/// supersede a sweep. Safe to call unconditionally: a no-op once the sweep has already
/// advanced.
pub fn clear_sweeping_marker(staging_disc_dir: &Path) {
    mutate_state_if_present(staging_disc_dir, |s| {
        if s.state == StagingState::Sweeping {
            s.state = StagingState::Stopped;
            // Another pass that ended early leaves the loss as it was, still to be accepted.
            if let Some(reason) = s.held_loss.take() {
                s.state = StagingState::AbortedLoss;
                s.failure_reason = Some(reason);
            }
        }
    });
    remove_legacy_marker(staging_disc_dir, SWEEPING_MARKER);
}

/// Clear every `.sweeping` / `.muxing` in-progress marker under `staging_root`. Called on
/// GRACEFUL shutdown (SIGTERM: operator redeploy, reboot, Watchtower update, `docker stop`) so
/// every interrupted dir is left clean-resumable instead of accruing a false `.restart_count`.
pub fn clear_inprogress_markers(staging_root: &Path) {
    let entries = match std::fs::read_dir(staging_root) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if dir.is_dir() {
            clear_sweeping_marker(&dir);
            clear_muxing_marker(&dir);
        }
    }
}

/// Record clean completion (`state: Completed`) in `state.json`. Best-effort;
/// logs on failure.
pub fn write_completed_marker(staging_disc_dir: &Path) {
    // Clean-completion → `state: Completed`, releasing `.muxing`. Must NOT
    // downgrade an existing `Done`/`Review` hand-off state, so this only
    // advances an as-yet-uncompleted dir (a no-op after a hand-off write).
    if let Err(e) = mutate_state(staging_disc_dir, StagingState::Completed, |s| {
        if !matches!(s.state, StagingState::Done | StagingState::Review) {
            s.state = StagingState::Completed;
        }
        s.muxing = false;
    }) {
        tracing::error!(path = %staging_disc_dir.display(), error = %e, "failed to record completion in state.json");
        return;
    }
    remove_legacy_marker(staging_disc_dir, SWEEPING_MARKER);
    remove_legacy_marker(staging_disc_dir, MUXING_MARKER);
}

/// Durably write a hand-off/review marker (`.done` / `.review`) containing
/// JSON the mover parses. Returns the same `io::Result` shape as a plain
/// write so the caller's error handling is unchanged, but the bytes hit disk
/// atomically (tmp + fsync + rename + dir-fsync) — a crash mid-write never
/// leaves an empty/torn marker the mover would mis-handle.
pub fn write_handoff_marker(marker_path: &Path, contents: &[u8]) -> io::Result<()> {
    write_marker_durable(marker_path, contents)
}

/// Hand-off transition: a completed mux moves the dir to `state: Done` (title confident → the
/// mover auto-files it) or `state: Review` (held for operator confirmation). `apply` populates
/// the mover-facing metadata + `outputs` (title, year, media_type, tmdb_id, season, poster,
/// overview, …). Errs when state.json is unreadable (nothing written) or the write fails.
pub fn mark_handoff(
    staging_disc_dir: &Path,
    title_confident: bool,
    apply: impl FnOnce(&mut DiscState),
) -> io::Result<()> {
    let state = if title_confident {
        StagingState::Done
    } else {
        StagingState::Review
    };
    let mut st = state_for_write(staging_disc_dir, state)?;
    st.state = state;
    st.title_confident = title_confident;
    // A finished mux supersedes an earlier attempt's failure or hold reason.
    st.failure_reason = None;
    if st.date.is_empty() {
        st.date = crate::server::util::format_date();
    }
    apply(&mut st);
    // Propagate the write error so a completion path can refuse to declare the
    // rip handed-off (and preserve staging for retry) when the durable write did
    // not land — the old `write_handoff_marker` `io::Result` gate.
    try_write_state(staging_disc_dir, &st)?;
    // A hand-off supersedes any in-progress ownership markers from a migrated
    // legacy dir.
    remove_legacy_marker(staging_disc_dir, SWEEPING_MARKER);
    remove_legacy_marker(staging_disc_dir, MUXING_MARKER);
    Ok(())
}

/// The marker name a hand-off would use, for logging (`.done`/`.review`).
/// The on-disk representation is `state.json`; this is purely for human-facing
/// messages that referred to the old file name.
pub fn handoff_label(title_confident: bool) -> &'static str {
    if title_confident {
        DONE_MARKER
    } else {
        REVIEW_MARKER
    }
}

/// Whether the deliverable is a `network://` sink rather than a local file.
///
/// A network target has no local path, so the durability gate has nothing to
/// fsync and must be skipped. Both halves matter: the format must be
/// `"network"` AND a target must actually be configured, because a
/// `"network"` format with an empty target falls back to local output and
/// still needs the flush. Four hand-rolled copies of this expression existed;
/// a mutation run flipped `==` to `!=`, `&&` to `||`, and dropped the `!` in
/// each, and nothing failed.
pub fn is_network_output(output_format: &str, network_target: &str) -> bool {
    output_format == crate::server::config::OUTPUT_FORMAT_NETWORK && !network_target.is_empty()
}

/// The durability gate: may a success marker be written yet? `false` means the output is not
/// provably on stable storage, so `.done` and `.completed` must be withheld and the staging dir
/// preserved for a retry. `fsync` is injected so the decision is testable without a filesystem,
/// and is NOT evaluated for a network sink.
pub fn durability_gate_passes(is_network: bool, fsync: impl FnOnce() -> bool) -> bool {
    if is_network {
        return true;
    }
    fsync()
}

/// Force the just-muxed output file to durable storage before any success marker (`.done` /
/// `.completed`) is written. Returns `true` only when the output was provably synced; a `false`
/// return means the caller MUST NOT write the success marker this cycle, leaving the staging
/// dir resumable so a later attempt re-runs the durable flush. Call this ONLY on the success
/// path, immediately before the marker write, and only for a real local output file (skip
/// `network://` sinks).
pub fn fsync_output_file(output_path: &Path) -> bool {
    // Delegate to the shared, platform-aware durability primitive. It opens the
    // file read+write before `sync_all`: Windows' `FlushFileBuffers` rejects a
    // read-only handle, which made this gate fail every cycle there.
    match libfreemkv::io::fsync::file_durable(output_path) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(
                path = %output_path.display(),
                error = %e,
                "failed to fsync mux output before completion marker"
            );
            false
        }
    }
}

/// Snapshot of what's in a per-disc staging directory at startup. Used
/// by the resume-on-startup decision tree.
#[derive(Debug)]
pub struct StagingSnapshot {
    pub dir: PathBuf,
    pub completed: bool,
    /// `.failed` terminal marker present. This is the authoritative terminal
    /// signal — keyed on PRESENCE, not parse-success, so a `.failed` written
    /// with a non-JSON body (e.g. review.rs's "cancelled by operator") is
    /// still recognised as terminal. `failed_reason` carries the parsed
    /// reason when the body is JSON (None otherwise).
    pub has_failed: bool,
    pub failed_reason: Option<String>,
    /// `.aborted-loss` resumable-failure marker present (main-movie loss exceeded
    /// `abort_on_lost_secs`, but the ISO + mapfile are intact). Distinct from terminal
    /// `.failed`: the resume scan re-enters such a dir indefinitely. `attempt` carries the
    /// abort count for the UI.
    pub has_aborted_loss: bool,
    pub aborted_loss_reason: Option<String>,
    pub aborted_loss_attempt: u64,
    /// `.done` hand-off marker present. A completed mux writes `.done`
    /// (for the mover) before `.completed` (the process-level marker)
    /// and before the ISO prune. A crash in that window leaves `.done`
    /// present but `.completed` absent and the ISO still on disk — the
    /// resume scan must recognise this as a finished rip, not partial
    /// state to be retried. Hoisting `.done` into the snapshot lets the
    /// resume gate short-circuit before the partial-state branch.
    pub has_done: bool,
    /// `.review` hand-off marker present. When the rip's title match is
    /// not confident the mux writes `.review` (instead of `.done`) before
    /// `.completed` — the rip is finished and staged but held for operator
    /// title confirmation rather than auto-filed. Like `.done`, a crash
    /// between the `.review` and `.completed` writes leaves `.review`
    /// present, `.completed` absent, and the ISO/mapfile still on disk, so
    /// the resume scan must recognise this as a finished rip, not partial
    /// state to be restart-counted (and eventually promoted to `.failed`).
    pub has_review: bool,
    /// `.ripped` hand-off marker present (written by `rip_disc` after
    /// sweep+patch, consumed by the mux worker). Read from the same primed,
    /// 3x-retried `read_dir` view as the terminal markers so a cold-cache NFS
    /// miss can't race it to "absent" while the snapshot surfaces `.completed`/
    /// `.failed` — the mux-worker dispatch decider (`mux_dispatch_verdict`)
    /// relies on this consistency.
    pub has_ripped: bool,
    /// `.sweeping` in-progress marker present (written by `rip_disc` at
    /// staging-dir creation, before Pass 1; replaced by `.ripped`/`.failed`
    /// on exit). Its presence means a sweep+patch is actively running (or
    /// crashed mid-sweep) — the dir is OWNED by the ripper, not orphaned
    /// partial state. The resume scan treats it as "owned, in progress":
    /// state is left intact, but `.restart_count` IS bumped on each restart so
    /// a deterministically-crashing owned sweep still converges to `.failed`
    /// within `RESTART_LIMIT`.
    pub has_sweeping: bool,
    /// `.muxing` exclusion lock present (written by the mux worker while it
    /// muxes a `.ripped` dir, removed on completion). Its presence means the
    /// dir is OWNED by the mux worker; the drive-resume paths must not select
    /// it for a fresh sweep or a double-mux.
    pub has_muxing: bool,
    /// A `Ripped` dir held for its disc (E7034, [`DiscState::needs_disc`]): the mux
    /// worker does not own it, and inserting the disc finishes it.
    pub needs_disc: bool,
    pub has_iso: bool,
    pub has_mapfile: bool,
    pub has_mkv: bool,
    /// Set when a per-entry `read_dir` error occurred during the scan
    /// (partial NFS degradation). When true the snapshot must NOT be
    /// classified as empty, because the artifact counts may be undercounts.
    pub had_entry_error: bool,
    /// Every `read_dir` pass returned zero entries: genuinely empty, or the
    /// cold-cache NFS miss that once wiped an 85 GB ISO. Never wipe on it.
    pub saw_no_entries: bool,
    /// `state.json` exists but can't be used (lifecycle fields above then come
    /// from the legacy markers). The mux worker holds such a dir for the operator.
    pub state_unreadable: Option<StateUnreadable>,
}

impl StagingSnapshot {
    /// True iff there's any sign of an interrupted rip — at least one
    /// of ISO / mapfile / partial MKV is present. Used by the resume
    /// gate to distinguish "completely empty dir, nothing to do" from
    /// "rip was running when the process died". Also returns true when a
    /// per-entry scan error occurred, so partial NFS degradation can't
    /// undercount artifacts and trigger the remove_dir_all wipe on a
    /// populated dir.
    pub fn has_partial_state(&self) -> bool {
        self.has_iso || self.has_mapfile || self.has_mkv || self.had_entry_error
    }
}

// Raw, untrusted observations from scanning a staging dir's entries.
// Separated from `classify_observations` so it's unit-testable without
// provoking real per-entry NFS I/O errors from the filesystem.
#[derive(Debug, Default, Clone, Copy)]
struct ScanObservations {
    /// A `state.json` (unified store) was seen in the primed listing. When set,
    /// the lifecycle observations below are IGNORED and re-derived from the
    /// parsed state — the legacy marker names are only a migration fallback.
    has_state_file: bool,
    has_done: bool,
    has_review: bool,
    has_ripped: bool,
    has_sweeping: bool,
    has_muxing: bool,
    has_completed: bool,
    has_failed: bool,
    has_aborted_loss: bool,
    has_iso: bool,
    has_mapfile: bool,
    has_mkv: bool,
    /// At least one `read_dir` attempt returned `Ok(entries)`.
    saw_read_ok: bool,
    /// At least one `Ok(DirEntry)` was yielded across all attempts.
    saw_any_entries: bool,
    /// At least one DirEntry yielded `Err(_)` (partial NFS degradation).
    had_entry_error: bool,
}

impl ScanObservations {
    /// True iff no marker and no artifact was observed — nothing we can
    /// act on.
    fn observed_nothing(&self) -> bool {
        !self.has_state_file
            && !self.has_done
            && !self.has_review
            && !self.has_ripped
            && !self.has_sweeping
            && !self.has_muxing
            && !self.has_completed
            && !self.has_failed
            && !self.has_aborted_loss
            && !self.has_iso
            && !self.has_mapfile
            && !self.has_mkv
    }

    // True iff contents are UNKNOWN: every read_dir errored, or every entry
    // errored with nothing trustworthy observed. NFS-startup degradation must
    // not look like partial state and bump `.restart_count`.
    fn contents_unknown(&self) -> bool {
        !self.saw_read_ok || (self.had_entry_error && self.observed_nothing())
    }

    /// True iff any LEGACY lifecycle marker file was observed (used to decide
    /// whether to upgrade a pre-migration dir to `state.json`). Excludes the
    /// artifact files and the `state.json` itself.
    fn has_any_lifecycle_marker(&self) -> bool {
        self.has_done
            || self.has_review
            || self.has_ripped
            || self.has_sweeping
            || self.has_muxing
            || self.has_completed
            || self.has_failed
            || self.has_aborted_loss
    }
}

// The lifecycle projection that fills a StagingSnapshot's marker bits.
// Sourced from state.json when present, else derived from legacy marker
// files; artifact bits are NOT here (always from the directory scan).
#[derive(Default)]
struct Lifecycle {
    completed: bool,
    has_failed: bool,
    failed_reason: Option<String>,
    has_aborted_loss: bool,
    aborted_loss_reason: Option<String>,
    aborted_loss_attempt: u64,
    has_done: bool,
    has_review: bool,
    has_ripped: bool,
    has_sweeping: bool,
    has_muxing: bool,
    needs_disc: bool,
}

impl Lifecycle {
    /// Derive the projection from a parsed unified [`DiscState`].
    fn from_state(st: &DiscState) -> Lifecycle {
        use StagingState::*;
        let is_failed = st.state == Failed;
        let is_aborted = st.state == AbortedLoss;
        Lifecycle {
            // A finished rip (`Done`/`Review`) is "completed" for the resume /
            // already-completed checks, exactly as the legacy `.completed`
            // coexisted with `.done`/`.review`.
            completed: matches!(st.state, Done | Review | Completed),
            has_failed: is_failed,
            failed_reason: if is_failed {
                st.failure_reason.clone()
            } else {
                None
            },
            has_aborted_loss: is_aborted,
            aborted_loss_reason: if is_aborted {
                st.failure_reason.clone()
            } else {
                None
            },
            aborted_loss_attempt: if is_aborted {
                st.aborted_loss_attempt
            } else {
                0
            },
            has_done: st.state == Done,
            has_review: st.state == Review,
            has_ripped: st.state == Ripped,
            has_sweeping: st.state == Sweeping,
            has_muxing: st.muxing,
            needs_disc: st.state == Ripped && st.needs_disc,
        }
    }

    /// Derive the projection from the observed legacy marker files, reading the
    /// `.failed`/`.aborted-loss` bodies only when their marker was seen (the
    /// same consistency rule the reader always used).
    fn from_legacy(dir: &Path, obs: &ScanObservations) -> Lifecycle {
        let failed_reason = if obs.has_failed {
            read_legacy_failed_reason(dir)
        } else {
            None
        };
        let (aborted_loss_reason, aborted_loss_attempt) = if obs.has_aborted_loss {
            match read_legacy_aborted_loss(dir) {
                Some((reason, attempt)) => (Some(reason), attempt),
                None => (None, 0),
            }
        } else {
            (None, 0)
        };
        Lifecycle {
            completed: obs.has_completed,
            has_failed: obs.has_failed,
            failed_reason,
            has_aborted_loss: obs.has_aborted_loss,
            aborted_loss_reason,
            aborted_loss_attempt,
            has_done: obs.has_done,
            has_review: obs.has_review,
            has_ripped: obs.has_ripped,
            has_sweeping: obs.has_sweeping,
            has_muxing: obs.has_muxing,
            needs_disc: false,
        }
    }

    /// The single lifecycle [`StagingState`] a legacy dir maps to, by strongest
    /// signal. `None` when no lifecycle marker is present (pure partial state —
    /// represented by the ABSENCE of `state.json`, so it is NOT upgraded).
    fn legacy_state(obs: &ScanObservations) -> Option<StagingState> {
        use StagingState::*;
        if obs.has_failed {
            Some(Failed)
        } else if obs.has_done {
            Some(Done)
        } else if obs.has_review {
            Some(Review)
        } else if obs.has_aborted_loss {
            Some(AbortedLoss)
        } else if obs.has_ripped {
            Some(Ripped)
        } else if obs.has_sweeping {
            Some(Sweeping)
        } else if obs.has_completed {
            Some(Completed)
        } else {
            None
        }
    }
}

/// Read a LEGACY `.failed` marker's reason (the state.json-preferring
/// `read_failed_reason` would loop back through the reader). Direct file read.
fn read_legacy_failed_reason(dir: &Path) -> Option<String> {
    let body = std::fs::read_to_string(dir.join(FAILED_MARKER)).ok()?;
    let v: serde_json::Value = serde_json::from_str(&body).ok()?;
    v.get("reason")?.as_str().map(|s| s.to_string())
}

/// Read a LEGACY `.aborted-loss` marker's `(reason, attempt)`. Direct file read.
fn read_legacy_aborted_loss(dir: &Path) -> Option<(String, u64)> {
    let body = std::fs::read_to_string(dir.join(ABORTED_LOSS_MARKER)).ok()?;
    let v: serde_json::Value = serde_json::from_str(&body).ok()?;
    let reason = v
        .get("reason")
        .and_then(|r| r.as_str())
        .unwrap_or("aborted on loss")
        .to_string();
    let attempt = v.get("attempt").and_then(|a| a.as_u64()).unwrap_or(0);
    Some((reason, attempt))
}

// Upgrade a pre-migration dir to state.json in place from its legacy markers,
// then remove them; skipped with no lifecycle marker. A failed write keeps the
// legacy files, so the next scan retries.
fn upgrade_legacy_to_state(dir: &Path, obs: &ScanObservations) {
    let Some(state) = Lifecycle::legacy_state(obs) else {
        return;
    };
    let mut st = DiscState::new(state);
    st.muxing = obs.has_muxing;
    st.accept_loss = dir.join(ACCEPT_LOSS_MARKER).exists();
    // Restart count from the legacy file (state.json doesn't exist yet).
    st.restart_count = match std::fs::read_to_string(dir.join(RESTART_COUNT_FILE)) {
        Ok(s) => s.trim().parse::<u64>().unwrap_or(0),
        Err(_) => 0,
    };
    if state == StagingState::Failed {
        st.failure_reason = read_legacy_failed_reason(dir);
    }
    if state == StagingState::AbortedLoss
        && let Some((reason, attempt)) = read_legacy_aborted_loss(dir)
    {
        st.failure_reason = Some(reason);
        st.aborted_loss_attempt = attempt;
    }
    // Rich metadata: the `.ripped` RippedMarker (mux inputs) then the
    // `.done`/`.review` body (mover metadata) — the latter wins where both
    // carry a field, matching the legacy read precedence.
    if let Ok(m) = crate::server::muxer::read_marker(dir) {
        st.apply_ripped(&m);
    }
    apply_legacy_handoff_body(dir, &mut st);
    if let Some(label) = read_disc_label(dir) {
        st.disc_label = label;
    }

    if let Err(e) = try_write_state(dir, &st) {
        tracing::error!(path = %state_path(dir).display(), error = %e, "failed to upgrade legacy markers to state.json; keeping the legacy markers");
        return;
    }

    // Strip the now-superseded legacy marker files (`.disc-label` is left as
    // harmless bookkeeping).
    for name in [
        DONE_MARKER,
        REVIEW_MARKER,
        COMPLETED_MARKER,
        FAILED_MARKER,
        ABORTED_LOSS_MARKER,
        RIPPED_MARKER,
        SWEEPING_MARKER,
        MUXING_MARKER,
        ACCEPT_LOSS_MARKER,
        RESTART_COUNT_FILE,
    ] {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

/// Fold a legacy `.done`/`.review` JSON body's mover metadata into `st`.
fn apply_legacy_handoff_body(dir: &Path, st: &mut DiscState) {
    let body = std::fs::read_to_string(dir.join(DONE_MARKER))
        .or_else(|_| std::fs::read_to_string(dir.join(REVIEW_MARKER)));
    let Ok(body) = body else { return };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&body) else {
        return;
    };
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(|x| x.to_string());
    if let Some(t) = s("title").filter(|x| !x.is_empty()) {
        st.title = t;
    }
    if let Some(d) = s("disc_name") {
        st.disc_name = d;
    }
    if let Some(f) = s("format").filter(|x| !x.is_empty()) {
        st.disc_format = f;
    }
    if let Some(m) = s("media_type").filter(|x| !x.is_empty()) {
        st.media_type = MediaKind::parse(&m);
    }
    if let Some(p) = s("poster_url") {
        st.tmdb_poster = p;
    }
    if let Some(o) = s("overview") {
        st.tmdb_overview = o;
    }
    if let Some(d) = s("date") {
        st.date = d;
    }
    if let Some(y) = v.get("year").and_then(|x| x.as_u64()) {
        st.year = y.min(9999) as u16;
    }
    if let Some(id) = v.get("tmdb_id").and_then(|x| x.as_u64()) {
        st.tmdb_id = id;
    }
    st.season = v
        .get("season")
        .and_then(|x| x.as_u64())
        .and_then(|n| u16::try_from(n).ok());
    st.disc_number = v
        .get("disc")
        .and_then(|x| x.as_u64())
        .and_then(|n| u16::try_from(n).ok());
}

/// The raw volume label a pre-state.json dir recorded, if any (legacy upgrade only).
fn read_disc_label(dir: &Path) -> Option<String> {
    std::fs::read_to_string(dir.join(DISC_LABEL_FILE))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Probe a single per-disc staging dir from one listing of it. Returns None if
/// the path isn't a directory or its contents are unknown. Not free: an empty
/// listing is retried (up to ~1 s of sleeps, the NFS cold-cache defense), and a
/// legacy marker-file dir is upgraded to `state.json` in place (writes state.json,
/// removes the legacy markers).
pub fn snapshot_staging_disc(dir: &Path) -> Option<StagingSnapshot> {
    if !dir.is_dir() {
        return None;
    }
    // NFS cache-coherency defense: a cold `read_dir` can return 0 entries even
    // when files exist (2026-05-15: a Watchtower restart wiped an 85 GB ISO).
    // Retry up to 3x/500ms; markers are read from this same primed listing.
    let mut obs = ScanObservations::default();
    for attempt in 0..3 {
        if let Ok(entries) = std::fs::read_dir(dir) {
            obs.saw_read_ok = true;
            let mut empty_this_pass = true;
            for entry in entries {
                // Don't `.flatten()` away per-entry errors: a partial NFS
                // degradation can error on individual DirEntry I/O while the
                // dir is genuinely populated, which could trip the wipe path.
                let entry = match entry {
                    Ok(e) => e,
                    Err(_) => {
                        obs.had_entry_error = true;
                        continue;
                    }
                };
                empty_this_pass = false;
                obs.saw_any_entries = true;
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name == STATE_FILE {
                    obs.has_state_file = true;
                } else if name == DONE_MARKER {
                    obs.has_done = true;
                } else if name == REVIEW_MARKER {
                    obs.has_review = true;
                } else if name == RIPPED_MARKER {
                    obs.has_ripped = true;
                } else if name == SWEEPING_MARKER {
                    obs.has_sweeping = true;
                } else if name == MUXING_MARKER {
                    obs.has_muxing = true;
                } else if name == COMPLETED_MARKER {
                    obs.has_completed = true;
                } else if name == FAILED_MARKER {
                    obs.has_failed = true;
                } else if name == ABORTED_LOSS_MARKER {
                    obs.has_aborted_loss = true;
                } else if name.ends_with(".iso") {
                    obs.has_iso = true;
                } else if name.ends_with(".mapfile") {
                    // ".iso.mapfile" is subsumed by ".mapfile" — one arm covers both.
                    obs.has_mapfile = true;
                } else if name.ends_with(".mkv") || name.ends_with(".m2ts") {
                    obs.has_mkv = true;
                }
            }
            if !empty_this_pass {
                break;
            }
        }
        if attempt < 2 {
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }

    // UNKNOWN contents (every read_dir/DirEntry attempt errored, see
    // `ScanObservations::contents_unknown`): skip the dir entirely rather
    // than treat it as empty (→ wipe) or partial (→ bump `.restart_count`).
    if obs.contents_unknown() {
        tracing::warn!(
            path = %dir.display(),
            saw_read_ok = obs.saw_read_ok,
            had_entry_error = obs.had_entry_error,
            "staging dir contents UNKNOWN (read_dir/DirEntry errors, nothing observed) — skipping, not wiping or restart-counting"
        );
        return None;
    }
    if !obs.saw_any_entries {
        tracing::warn!(
            path = %dir.display(),
            "staging dir read_dir returned 0 entries on all 3 retries — treating as empty"
        );
    }

    // Lifecycle projection: unified `state.json` wins; legacy markers are a
    // one-time migration fallback. It was read from the same primed listing,
    // so a cold-cache miss can't race it to "absent".
    let mut state_unreadable = None;
    let life = if obs.has_state_file {
        // A corrupt/torn `state.json` falls back to the legacy view rather than
        // crashing, and is flagged so the mux worker holds instead of guessing.
        match read_state_checked(dir) {
            StateRead::Valid(st) if st.reset_in_progress => {
                tracing::warn!(path = %dir.display(), "capture reset incomplete; Start over must finish cleanup before reuse");
                return None;
            }
            StateRead::Valid(st) => Lifecycle::from_state(&st),
            StateRead::Absent => Lifecycle::from_legacy(dir, &obs),
            StateRead::Unreadable(u) => {
                state_unreadable = Some(u);
                Lifecycle::from_legacy(dir, &obs)
            }
        }
    } else if obs.has_any_lifecycle_marker() {
        // Legacy dir: derive the view now, then upgrade it in place so every
        // subsequent writer/reader uses `state.json`.
        let life = Lifecycle::from_legacy(dir, &obs);
        upgrade_legacy_to_state(dir, &obs);
        life
    } else {
        // No unified store and no lifecycle marker — pure partial/empty state.
        Lifecycle::default()
    };

    Some(StagingSnapshot {
        dir: dir.to_path_buf(),
        completed: life.completed,
        has_failed: life.has_failed,
        failed_reason: life.failed_reason,
        has_aborted_loss: life.has_aborted_loss,
        aborted_loss_reason: life.aborted_loss_reason,
        aborted_loss_attempt: life.aborted_loss_attempt,
        has_done: life.has_done,
        has_review: life.has_review,
        has_ripped: life.has_ripped,
        has_sweeping: life.has_sweeping,
        has_muxing: life.has_muxing,
        needs_disc: life.needs_disc,
        has_iso: obs.has_iso,
        has_mapfile: obs.has_mapfile,
        has_mkv: obs.has_mkv,
        had_entry_error: obs.had_entry_error,
        saw_no_entries: !obs.saw_any_entries,
        state_unreadable,
    })
}

/// Startup safety net: walk `<staging_dir>/*` and classify each per-disc subdirectory
/// (clean/failed → leave alone; partial state → restart-count or preserve for resume; junk →
/// wipe). Returns a list of per-disc resume hints so the caller can log a summary at startup.
/// **Never deletes user data that looks like an in-flight or recovered rip** — that's the whole
/// point of this function; only a dir of the ripper's own bookkeeping is removed.
pub fn resume_or_quarantine_staging(staging_dir: &str) -> Vec<StagingResumeHint> {
    let mut hints = Vec::new();
    let entries = match std::fs::read_dir(staging_dir) {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!(staging_dir, error = %e, "could not list staging root at startup; nothing resumed this cycle");
            return hints;
        }
    };
    for entry in entries {
        // Mirror the inner scan's defense: don't `.flatten()` away a
        // per-entry error (NFS ESTALE on a specific dentry), which would
        // silently skip a whole disc subdir for a container cycle.
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                tracing::warn!(staging_dir, error = %e, "per-entry error listing staging root - skipping this entry, share may be degraded");
                continue;
            }
        };
        let path = entry.path();
        surface_interrupted_reset(&path, finish_interrupted_reset(&path));
        if path.is_dir() {
            remove_prune_leftovers(&path);
            stop_orphaned_unverified(&path);
        }
        let Some(snap) = snapshot_staging_disc(&path) else {
            continue;
        };

        // No mux runs at startup. Only the worker takes a `Ripped` dir up again; any other
        // dir left `muxing` would stay locked (this start is still counted below).
        if snap.has_muxing && !snap.has_ripped {
            clear_muxing_marker(&path);
        }

        if !snap.has_iso && read_state(&path).is_some_and(|s| s.state == StagingState::Stopped) {
            continue;
        }

        if snap.completed {
            tracing::info!(path = %path.display(), "staging entry has .completed — leaving for mover/ack");
            hints.push(StagingResumeHint {
                dir: snap.dir,
                action: ResumeAction::AlreadyCompleted,
            });
            continue;
        }
        // Terminal `.failed` — keyed on marker PRESENCE, not a parseable
        // reason (a non-JSON body like an operator-cancel string is still
        // terminal). Fall back to a generic reason string when unparsed.
        if snap.has_failed {
            let reason = snap
                .failed_reason
                .clone()
                .unwrap_or_else(|| "failed (no machine-readable reason recorded)".to_string());
            tracing::warn!(path = %path.display(), reason = %reason, "staging entry has .failed — leaving for operator");
            hints.push(StagingResumeHint {
                dir: snap.dir,
                action: ResumeAction::AlreadyFailed { reason },
            });
            continue;
        }
        // `.aborted-loss` — a RESUMABLE failure (loss exceeded threshold) with
        // ISO+mapfile intact. Checked after terminal `.failed`, before the
        // partial-state branch; always re-enters via `ResumeAbortedLoss`.
        if snap.has_aborted_loss {
            let reason = snap
                .aborted_loss_reason
                .clone()
                .unwrap_or_else(|| "aborted: loss exceeded threshold".to_string());
            // Deterministic media damage: stays resumable indefinitely, never
            // promoted to `.failed` by attempt count. Operator resolves it
            // (Accept or run another pass); loss is re-checked on each resume.
            tracing::info!(
                path = %path.display(),
                attempt = snap.aborted_loss_attempt,
                reason = %reason,
                "staging entry has .aborted-loss — resumable (operator-resolved: Accept or run another pass)"
            );
            hints.push(StagingResumeHint {
                dir: snap.dir,
                action: ResumeAction::ResumeAbortedLoss {
                    attempt: snap.aborted_loss_attempt,
                    reason,
                    has_iso: snap.has_iso,
                    has_mapfile: snap.has_mapfile,
                    has_mkv: snap.has_mkv,
                },
            });
            continue;
        }
        // `.done` carve-out, checked before the partial-state branch: a crash
        // between `.done` and `.completed` leaves the ISO/mapfile on disk, so
        // this finished-but-unpruned dir must not fall into restart-counting.
        if snap.has_done {
            tracing::info!(path = %path.display(), "staging entry has .done — completed rip awaiting mover, leaving alone");
            hints.push(StagingResumeHint {
                dir: snap.dir,
                action: ResumeAction::AlreadyCompleted,
            });
            continue;
        }
        // `.review` carve-out — same crash-window reasoning as `.done` above,
        // for the low-confidence-title path: finished, held for operator
        // confirmation, not partial state to be restart-counted.
        if snap.has_review {
            tracing::info!(path = %path.display(), "staging entry has .review — completed rip held for operator review, leaving alone");
            hints.push(StagingResumeHint {
                dir: snap.dir,
                action: ResumeAction::AlreadyCompleted,
            });
            continue;
        }
        // Unreadable state.json: hold for the operator — never wipe (G5) or
        // restart-loop-quarantine over it (G6). The mux worker keeps the card.
        if let Some(u) = &snap.state_unreadable {
            tracing::error!(path = %path.display(), reason = %u.log_text(), "staging entry has an unreadable state.json — held for operator");
            crate::server::muxer::record_error(&path.to_string_lossy(), &u.held_reason(), u.hint());
            hints.push(StagingResumeHint {
                dir: snap.dir,
                action: ResumeAction::HeldUnreadableState {
                    reason: u.held_reason(),
                },
            });
            continue;
        }
        // `.sweeping`/`.muxing` means the dir is actively owned, not orphaned;
        // still bump `.restart_count` on the skip and promote to `.failed`
        // at RESTART_LIMIT so a wedging sweep/mux doesn't spin forever.
        if snap.has_sweeping || snap.has_muxing {
            let rc = restart_count(&path);
            if rc >= RESTART_LIMIT {
                let reason = format!(
                    "restart loop detected ({} attempts) on owned/in-progress dir ({}); state preserved at {}",
                    rc,
                    if snap.has_muxing {
                        ".muxing"
                    } else {
                        ".sweeping"
                    },
                    path.display()
                );
                tracing::error!(
                    path = %path.display(),
                    restart_count = rc,
                    has_sweeping = snap.has_sweeping,
                    has_muxing = snap.has_muxing,
                    "owned/in-progress staging entry exceeded restart limit — marking .failed"
                );
                // write_failed_marker already clears BOTH the .sweeping and
                // .muxing markers unconditionally, so no explicit clear is
                // needed here for the owned/in-progress dir.
                quarantine_restart_loop(&path, &reason);
                hints.push(StagingResumeHint {
                    dir: snap.dir,
                    action: ResumeAction::RestartLoopFailed { reason },
                });
            } else {
                // Bump on every InProgress skip so a wedging owned sweep/mux
                // still walks toward `.failed`. Best-effort: a bump failure
                // just leaves the count where it was.
                let attempt = increment_restart_count(&path).unwrap_or(rc);
                tracing::info!(
                    path = %path.display(),
                    has_sweeping = snap.has_sweeping,
                    has_muxing = snap.has_muxing,
                    restart_count = attempt,
                    limit = RESTART_LIMIT,
                    "staging entry is owned/in-progress (.sweeping/.muxing) — leaving alone, restart-counted"
                );
                hints.push(StagingResumeHint {
                    dir: snap.dir,
                    action: ResumeAction::InProgress,
                });
            }
            continue;
        }
        if !snap.has_partial_state() {
            // No artifacts and no live state. Wipe only when nothing but the
            // ripper's own bookkeeping is in it: anything else isn't ours.
            if !holds_only_ripper_bookkeeping(&path) {
                tracing::warn!(path = %path.display(), "staging entry holds files the ripper did not write — leaving it alone");
                continue;
            }
            match remove_bookkeeping_dir(&path) {
                Ok(_) => tracing::info!(path = %path.display(), "wiped empty staging entry"),
                Err(e) => {
                    tracing::warn!(path = %path.display(), error = %e, "empty staging wipe skipped")
                }
            }
            continue;
        }

        // Partial state, no terminal marker.
        let rc = restart_count(&path);
        if rc >= RESTART_LIMIT {
            let reason = format!(
                "restart loop detected ({} attempts); partial state preserved at {}",
                rc,
                path.display()
            );
            tracing::error!(path = %path.display(), restart_count = rc, "marking staging entry .failed");
            quarantine_restart_loop(&path, &reason);
            hints.push(StagingResumeHint {
                dir: snap.dir,
                action: ResumeAction::RestartLoopFailed { reason },
            });
        } else {
            // A cleanly-stopped resumable dir (ISO+mapfile, no marker) is NOT a
            // crash loop, so do not bump `.restart_count` — that previously
            // walked a healthy resumable rip to `.failed` on every restart.
            tracing::info!(
                path = %path.display(),
                restart_count = rc,
                has_iso = snap.has_iso,
                has_mapfile = snap.has_mapfile,
                has_mkv = snap.has_mkv,
                "partial staging state preserved (cleanly-stopped, resumable — not restart-counted)"
            );
            hints.push(StagingResumeHint {
                dir: snap.dir,
                action: ResumeAction::ResumePreserved {
                    attempt: rc,
                    has_iso: snap.has_iso,
                    has_mapfile: snap.has_mapfile,
                    has_mkv: snap.has_mkv,
                },
            });
        }
    }
    hints
}

// Quarantine a restart-looping dir as `.failed` and reset its count. When the
// write does not land the count is kept (so the next start retries) and an
// operator card is raised.
fn quarantine_restart_loop(path: &Path, reason: &str) {
    if write_failed_marker(path, reason) {
        clear_restart_count(path);
        return;
    }
    crate::server::muxer::record_error(
        &path.to_string_lossy(),
        reason,
        "the restart-loop quarantine (.failed) could not be written to state.json; check the staging mount. The restart count is kept, so it is retried on the next start",
    );
}

// Files the ripper itself writes that carry no capture or delivery (lifecycle
// state, markers, label, counters); their `.tmp` siblings count too.
const RIPPER_BOOKKEEPING: &[&str] = &[
    STATE_FILE,
    UNREADABLE_STATE_ASIDE,
    DONE_MARKER,
    REVIEW_MARKER,
    COMPLETED_MARKER,
    FAILED_MARKER,
    ABORTED_LOSS_MARKER,
    RIPPED_MARKER,
    SWEEPING_MARKER,
    MUXING_MARKER,
    ACCEPT_LOSS_MARKER,
    RESTART_COUNT_FILE,
    DISC_LABEL_FILE,
];

pub(crate) fn is_ripper_bookkeeping(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy();
    RIPPER_BOOKKEEPING.contains(&name.strip_suffix(".tmp").unwrap_or(&name))
}

// Whether every entry in `dir` is a file the ripper itself writes with no
// artifact. A listing error reads as `false`, so the caller keeps the dir.
pub(super) fn holds_only_ripper_bookkeeping(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries
        .into_iter()
        .all(|e| e.is_ok_and(|e| is_ripper_bookkeeping(&e.file_name())))
}

/// The mover's delivery journal. It exists from the moment a delivery is frozen
/// until verified cleanup removes the whole job, so its presence means a delivery
/// is in flight, held, or partly published.
pub const DELIVERY_JOURNAL: &str = ".delivery.json";

// Absent is the only answer that permits deleting the job; a probe error keeps it.
fn delivery_journal_absent(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir.join(DELIVERY_JOURNAL))
        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

/// Clear staging: delete only per-disc jobs that hold nothing undelivered. That is a
/// terminal `Failed` capture (clearing is the operator abandoning it) or a leftover of
/// ripper bookkeeping only. Owned, unreadable, journaled, corrected, resumable and
/// finished-but-undelivered jobs are kept. Returns `(removed, failed)`.
pub(crate) fn clear_abandoned_staging(root: &Path) -> (usize, usize) {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) => {
            tracing::warn!(path = %root.display(), error = %e, "staging root could not be listed");
            return (0, 1);
        }
    };
    let (mut removed, mut failed) = (0, 0);
    for entry in entries {
        let Ok(entry) = entry else {
            failed += 1;
            continue;
        };
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let dir = entry.path();
        let lease = job_lease(&dir);
        let Ok(_idle) = lease.try_lock() else {
            continue;
        };
        surface_interrupted_reset(&dir, finish_interrupted_reset_owned(&dir));
        if !dir.exists() {
            removed += 1;
            continue;
        }
        surface_prune_leftovers(&dir, remove_prune_leftovers_owned(&dir));
        match clear_if_abandoned(&dir) {
            Ok(true) => {
                removed += 1;
                crate::server::keysource::forget_rip_keys_under(&dir);
            }
            Ok(false) => {}
            Err(e) => {
                failed += 1;
                tracing::warn!(path = %dir.display(), error = %e, "abandoned staging entry could not be cleared");
            }
        }
    }
    (removed, failed)
}

/// 1.8.3 title-named staging folders no disc can match again (no saved identity and no
/// identity-bearing map) and nothing else will finish: kept, but listed so the operator can
/// remove them by hand. A hand-off, a delivery, a Review capture or a leased one is not.
pub(crate) fn unmatchable_legacy_jobs(root: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| Some((e.file_name().to_str()?.to_owned(), e.path())))
        .filter(|(name, _)| {
            !name.starts_with("disc-")
                && !name.starts_with(UNVERIFIED_JOB_PREFIX)
                && !is_system_folder(name)
        })
        .filter(|(_, dir)| inert_legacy(dir))
        .filter(|(_, dir)| {
            read_state(dir).is_none_or(|s| s.disc_identity.is_empty())
                && super::resume::find_iso_and_mapfile(dir)
                    .and_then(|(_, map)| freemkv_engine::Mapfile::load(&map).ok())
                    .is_none_or(|map| map.disc_hash().is_none())
                && std::fs::read_dir(dir).is_ok_and(|mut e| e.next().is_some())
                && !holds_only_ripper_bookkeeping(dir)
        })
        .map(|(name, _)| name)
        .collect();
    names.sort();
    names
}

// Nothing will finish this folder: no hand-off marker or delivery journal, not handed off,
// muxed, muxing or in Review, and no owner holds its lease.
fn inert_legacy(dir: &Path) -> bool {
    let lease = job_lease(dir);
    let Ok(_idle) = lease.try_lock() else {
        return false;
    };
    let live_state = read_state(dir).is_some_and(|s| {
        s.muxing
            || matches!(
                s.state,
                StagingState::Ripped | StagingState::Done | StagingState::Review
            )
    });
    !live_state
        && delivery_journal_absent(dir)
        && [DONE_MARKER, REVIEW_MARKER, RIPPED_MARKER]
            .iter()
            .all(|m| matches!(std::fs::symlink_metadata(dir.join(m)), Err(e) if e.kind() == io::ErrorKind::NotFound))
}

// At startup no rip runs: an unverified capture still Sweeping was cut off, and no disc can
// resume it. Stopped, it is reclaimed like any other unverified capture no drive shows.
fn stop_orphaned_unverified(dir: &Path) {
    let unverified = dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(UNVERIFIED_JOB_PREFIX));
    let lease = job_lease(dir);
    let Ok(_idle) = lease.try_lock() else {
        return;
    };
    if unverified && read_state(dir).is_some_and(|s| s.state == StagingState::Sweeping && !s.muxing)
    {
        tracing::info!(path = %dir.display(), "unverified capture cut off mid-sweep; stopped");
        clear_sweeping_marker(dir);
    }
}

// Hidden and NAS system folders (`.snapshot`, `@eaDir`, `#recycle`): never a rip.
fn is_system_folder(name: &str) -> bool {
    name.starts_with(['.', '@', '#'])
}

/// Prefix of a job allocated for a disc whose identity could not be verified.
pub(crate) const UNVERIFIED_JOB_PREFIX: &str = "unverified-";

// A Stopped unverified job no drive shows any more: no later scan can adopt it again.
fn unadoptable_unverified(dir: &Path) -> bool {
    let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.starts_with(UNVERIFIED_JOB_PREFIX)
        && !super::STATE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|row| row.job_id == name)
}

// Caller owns the job lease. The decision and the deletion share the state lock,
// so a concurrent correction or Accept damage either lands first (kept) or fails.
fn clear_if_abandoned(dir: &Path) -> io::Result<bool> {
    // Snapshot first: it may upgrade a legacy dir, which takes the state lock itself.
    let Some(snap) = snapshot_staging_disc(dir) else {
        return Ok(false);
    };
    if snap.had_entry_error || snap.state_unreadable.is_some() {
        return Ok(false);
    }
    let unadoptable = unadoptable_unverified(dir);
    let lock = state_lock(dir);
    let _state_owner = lock.lock().unwrap_or_else(|e| e.into_inner());
    if !delivery_journal_absent(dir) {
        return Ok(false);
    }
    let st = match read_state_checked(dir) {
        StateRead::Valid(st) if st.reset_in_progress || st.muxing => return Ok(false),
        StateRead::Valid(st) => Some(*st),
        StateRead::Absent => None,
        StateRead::Unreadable(_) => return Ok(false),
    };
    let stopped = st
        .as_ref()
        .is_some_and(|s| s.state == StagingState::Stopped);
    if st.as_ref().is_some_and(|s| s.state == StagingState::Failed) || (stopped && unadoptable) {
        std::fs::remove_dir_all(dir)?;
        return Ok(true);
    }
    let idle = st.as_ref().is_none_or(|s| {
        matches!(s.state, StagingState::Stopped | StagingState::Completed)
            && s.user_metadata.is_none()
    });
    if !idle || snap.has_partial_state() || !holds_only_ripper_bookkeeping(dir) {
        return Ok(false);
    }
    remove_bookkeeping_dir(dir)?;
    Ok(true)
}

// Name by name, state last, then a non-recursive rmdir: a listing that hid a
// capture file leaves the dir (and that file) in place.
fn remove_bookkeeping_dir(dir: &Path) -> io::Result<()> {
    let mut names: Vec<_> = std::fs::read_dir(dir)?
        .map(|e| e.map(|e| e.file_name()))
        .collect::<io::Result<_>>()?;
    names.sort_by_key(|name| name == STATE_FILE);
    for name in names {
        if !is_ripper_bookkeeping(&name) {
            return Err(io::Error::other("staging entry changed while clearing"));
        }
        std::fs::remove_file(dir.join(name))?;
    }
    std::fs::remove_dir(dir)
}

/// Outcome of inspecting a single per-disc staging directory at
/// startup. Used by the orchestrator for summary logging and by tests.
#[derive(Debug)]
pub struct StagingResumeHint {
    pub dir: PathBuf,
    pub action: ResumeAction,
}

/// Fields are read by the `Debug` impl (via `tracing::info!(... ?action)`)
/// but clippy's dead-code analysis intentionally ignores derived `Debug`
/// — see the lint note. They're also read by tests via pattern-matching.
/// `#[allow(dead_code)]` keeps the structure self-documenting for future
/// consumers (e.g. a future API endpoint that exposes resume hints).
#[derive(Debug)]
#[allow(dead_code)]
pub enum ResumeAction {
    AlreadyCompleted,
    /// Dir is actively owned/in progress (`.sweeping` sweep+patch running, or
    /// `.muxing` mux worker holds it). State is left intact, but `.restart_count`
    /// IS bumped on every such skip so a deterministically-crashing owned dir
    /// still converges to `.failed` within `RESTART_LIMIT` (a healthy long rip
    /// survives the few benign bumps below the limit).
    InProgress,
    AlreadyFailed {
        reason: String,
    },
    RestartLoopFailed {
        reason: String,
    },
    /// state.json exists but can't be read; left untouched for the operator.
    HeldUnreadableState {
        reason: String,
    },
    ResumePreserved {
        attempt: u64,
        has_iso: bool,
        has_mapfile: bool,
        has_mkv: bool,
    },
    /// Dir carries a `.aborted-loss` marker (the rip phase aborted because
    /// main-movie loss exceeded `abort_on_lost_secs`), so it's RESUMABLE:
    /// re-check it against the CURRENT threshold (which may have been raised)
    /// and/or re-attempt recovery. `attempt` is the abort count so far; the
    /// classifier routes this through the same eligibility check as
    /// `ResumePreserved`. A loss-abort is deterministic and stays RESUMABLE
    /// indefinitely — never promoted to terminal `.failed` by attempt count.
    ResumeAbortedLoss {
        attempt: u64,
        reason: String,
        has_iso: bool,
        has_mapfile: bool,
        has_mkv: bool,
    },
}

/// Reset capture artifacts while retaining disc identity and operator metadata.
/// The caller must own the job lease throughout reset and capture startup.
pub(super) fn reset_capture_preserving_metadata(
    dir: &Path,
    verified_identity: &str,
) -> io::Result<()> {
    reset_capture_with(dir, verified_identity, || Ok(()))
}

fn reset_capture_with(
    dir: &Path,
    verified_identity: &str,
    after_prepare: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let lock = state_lock(dir);
    let state_owner = lock.lock().unwrap_or_else(|e| e.into_inner());
    match std::fs::symlink_metadata(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
        Ok(meta) if !meta.is_dir() => {
            return Err(io::Error::other("staging reset requires a real directory"));
        }
        Ok(_) => {}
    }
    // Published files are owned through this journal; its sources must survive.
    if !delivery_journal_absent(dir) {
        return Err(io::Error::other(
            "a delivery of this job is in progress or held; finish or resolve it before starting over",
        ));
    }
    let old = match read_state_checked(dir) {
        StateRead::Valid(st) => Some(*st),
        StateRead::Absent => None,
        StateRead::Unreadable(u) => {
            return Err(io::Error::new(
                u.kind,
                format!("cannot reset unreadable staging metadata: {}", u.log_text()),
            ));
        }
    };
    let keep = !verified_identity.is_empty()
        || old.as_ref().is_some_and(|s| {
            !s.disc_identity.is_empty()
                || s.user_metadata.is_some()
                || s.title_pick.is_some()
                || !s.title.is_empty()
        });
    let old = old.unwrap_or_else(|| DiscState::new(StagingState::Stopped));
    if !verified_identity.is_empty()
        && !old.disc_identity.is_empty()
        && old.disc_identity != verified_identity
    {
        return Err(io::Error::other(
            "staging identity changed; nothing was reset",
        ));
    }
    let mut fresh = DiscState::new(StagingState::Stopped);
    UserMetadata::shown_by(&old).apply(&mut fresh);
    fresh.title_confident = old.title_confident;
    fresh.tmdb_confident = old.tmdb_confident;
    fresh.user_metadata = old.user_metadata;
    // The operator's titles share the correction's revision: kept with it.
    fresh.title_pick = old.title_pick;
    fresh.metadata_revision = old.metadata_revision;
    // Legacy adoption may know identity only through the soon-to-be-deleted map.
    // Preserve the scan's verified identity before removing that recovery link.
    fresh.disc_identity = if verified_identity.is_empty() {
        old.disc_identity
    } else {
        verified_identity.to_owned()
    };
    fresh.disc_label = old.disc_label;
    fresh.disc_name = old.disc_name;
    fresh.disc_format = old.disc_format;
    fresh.origin_device = old.origin_device;
    fresh.season = old.season;
    fresh.disc_number = old.disc_number;
    fresh.reset_in_progress = true;
    // Persist the reset state first: interruption cannot expose half-deleted
    // outputs as completed, and never loses an acknowledged title correction.
    write_state_unlocked(dir, &fresh)?;
    // `reset_in_progress` now makes every other writer refuse, so deletion runs
    // without the state lock and never blocks a request on a multi-GB unlink.
    drop(state_owner);
    after_prepare()?;
    complete_reset(dir, fresh, keep)
}

// The deletion half of a Start over whose state is already marked `reset_in_progress`.
// The caller owns the job lease; the state lock is taken only for the final write.
fn complete_reset(dir: &Path, mut fresh: DiscState, keep: bool) -> io::Result<()> {
    // The keys held for the old capture go with it: no mux of it will come to release them.
    crate::server::keysource::forget_rip_keys_under(dir);
    // So does the Stop of its mux: its card would offer to start an image that is gone.
    crate::server::muxer::release_stop_hold(dir);
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name() == STATE_FILE {
            continue;
        }
        if entry.file_type()?.is_dir() {
            std::fs::remove_dir_all(entry.path())?;
        } else {
            std::fs::remove_file(entry.path())?;
        }
    }
    fresh.reset_in_progress = false;
    let lock = state_lock(dir);
    let _state_owner = lock.lock().unwrap_or_else(|e| e.into_inner());
    if keep {
        write_state_unlocked(dir, &fresh)
    } else {
        std::fs::remove_file(state_path(dir))?;
        std::fs::remove_dir(dir)
    }
}

/// Finish a Start over interrupted after it marked the job (restart, crash, an unlink
/// error): delete the old capture artifacts and clear the mark. A live reset holds the
/// job lease and is left alone. Returns whether one was finished.
pub(crate) fn finish_interrupted_reset(dir: &Path) -> io::Result<bool> {
    let lease = job_lease(dir);
    let Ok(_owner) = lease.try_lock() else {
        return Ok(false);
    };
    finish_interrupted_reset_owned(dir)
}

// [`finish_interrupted_reset`] for a caller that already owns the job lease.
fn finish_interrupted_reset_owned(dir: &Path) -> io::Result<bool> {
    let st = match read_state_checked(dir) {
        StateRead::Valid(st) if st.reset_in_progress => *st,
        _ => return Ok(false),
    };
    let keep = !st.disc_identity.is_empty()
        || st.user_metadata.is_some()
        || st.title_pick.is_some()
        || !st.title.is_empty();
    complete_reset(dir, st, keep)?;
    Ok(true)
}

// Finish an interrupted Start over found while walking staging, and say so: a failure
// raises a card (the job stays hidden until it is finished), a success a syslog line.
fn surface_interrupted_reset(dir: &Path, finished: io::Result<bool>) {
    match finished {
        Ok(true) => crate::server::log::syslog(&format!(
            "Finished an interrupted Start over: {}",
            dir.display()
        )),
        Ok(false) => {}
        Err(e) => crate::server::muxer::record_error(
            &dir.to_string_lossy(),
            &format!("an interrupted Start over could not finish deleting the old capture: {e}"),
            "fix the staging share (permissions, a busy or stale file), then restart the server or choose Start over on this disc",
        ),
    }
}

/// Delete a capture's ISO and map (`files`). Only the readable state of a job handed off
/// (every output made, or its loss accepted), with no replan asked for, authorizes it; `None` when
/// kept, else each file's outcome. Under the state lock
/// that commits corrections they are renamed aside, so a correction then finds no saved
/// image and is refused; the multi-GB unlinks run after the lock is released.
pub(super) fn prune_unless_replan_required(
    dir: &Path,
    files: &[&Path],
) -> Option<Vec<(PathBuf, io::Result<()>)>> {
    prune_with(dir, files, |p| std::fs::remove_file(p))
}

fn prune_with(
    dir: &Path,
    files: &[&Path],
    unlink: impl Fn(&Path) -> io::Result<()>,
) -> Option<Vec<(PathBuf, io::Result<()>)>> {
    let lock = state_lock(dir);
    let state_owner = lock.lock().unwrap_or_else(|e| e.into_inner());
    use StagingState::{Completed, Done, Review};
    let held_reason = match read_state_checked(dir) {
        StateRead::Valid(st)
            if !st.replan_required && matches!(st.state, Done | Review | Completed) =>
        {
            None
        }
        StateRead::Valid(_) => return None,
        StateRead::Absent => Some("state.json is absent".to_string()),
        StateRead::Unreadable(u) => Some(u.log_text()),
    };
    if let Some(reason) = held_reason {
        // The mover may already have removed the capture or its whole directory.
        // Warn only if files remain (or their presence cannot be checked).
        if files.iter().any(|file| file.try_exists().unwrap_or(true)) {
            tracing::warn!(path = %dir.display(), %reason, "intermediate capture retained: prune requires valid state.json");
        }
        return None;
    }
    let marked: Vec<(PathBuf, io::Result<PathBuf>)> = files
        .iter()
        .map(|file| {
            let mut aside = file.as_os_str().to_owned();
            aside.push(".pruning");
            let aside = PathBuf::from(aside);
            (
                file.to_path_buf(),
                std::fs::rename(file, &aside).map(|()| aside),
            )
        })
        .collect();
    drop(state_owner);
    Some(
        marked
            .into_iter()
            .map(|(file, aside)| (file, aside.and_then(|aside| unlink(&aside))))
            .collect(),
    )
}

// The suffix `prune_with` renames a capture's ISO and map to before unlinking them.
const PRUNING_SUFFIXES: [&str; 2] = [".iso.pruning", ".mapfile.pruning"];

// Unlink the ISO and map a prune renamed aside but never deleted (a crash between the
// rename and the unlink). The caller owns the job lease. Returns how many were removed.
fn remove_prune_leftovers_owned(dir: &Path) -> io::Result<usize> {
    let mut removed = 0;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if PRUNING_SUFFIXES.iter().any(|s| name.ends_with(s)) && entry.file_type()?.is_file() {
            std::fs::remove_file(entry.path())?;
            removed += 1;
        }
    }
    Ok(removed)
}

// [`remove_prune_leftovers_owned`] for a job no rip, mux or delivery holds; a failure
// is logged and the files are retried at the next walk.
fn remove_prune_leftovers(dir: &Path) {
    let lease = job_lease(dir);
    let Ok(_owner) = lease.try_lock() else {
        return;
    };
    surface_prune_leftovers(dir, remove_prune_leftovers_owned(dir));
}

fn surface_prune_leftovers(dir: &Path, removed: io::Result<usize>) {
    match removed {
        Ok(0) => {}
        Ok(n) => {
            tracing::info!(path = %dir.display(), files = n, "removed an interrupted ISO prune's leftovers")
        }
        Err(e) => {
            tracing::warn!(path = %dir.display(), error = %e, "an interrupted ISO prune's leftovers could not be removed")
        }
    }
}

/// Freeze execution mode, stamp the scan's verified identity and read planning
/// metadata in one state transaction. The caller owns the job lease and clears
/// Sweeping when capture exits.
pub(super) fn begin_capture(
    dir: &Path,
    max_retries: u8,
    verified_identity: &str,
) -> io::Result<DiscState> {
    let lock = state_lock(dir);
    let _state_owner = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut st = state_for_write(dir, StagingState::Sweeping)?;
    if !verified_identity.is_empty() {
        if st.disc_identity.is_empty() {
            st.disc_identity = verified_identity.to_owned();
        } else if st.disc_identity != verified_identity {
            return Err(io::Error::other(
                "staging identity changed; nothing was captured",
            ));
        }
    }
    // Only an image outlives the next attempt; a file of a single pass is written anew.
    st.held_loss = match st.state {
        StagingState::AbortedLoss if super::resume::find_iso_and_mapfile(dir).is_some() => {
            st.failure_reason.clone()
        }
        StagingState::Sweeping => st.held_loss,
        _ => None,
    };
    st.state = StagingState::Sweeping;
    st.max_retries = max_retries;
    apply_user_metadata(&mut st);
    write_state_unlocked(dir, &st)?;
    Ok(st)
}

#[cfg(test)]
#[path = "staging_tests.rs"]
mod tests;

// The job's state lock, so a test can hold it across another thread's unlocked read.
#[cfg(test)]
pub(crate) fn state_lock_of(dir: &Path) -> JobMutex {
    state_lock(dir)
}
