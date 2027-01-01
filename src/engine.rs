//! Bridge to `freemkv-engine`. Everything the UI knows about discs, keys and
//! rips comes through here — no engine types leak into the AppKit shell.

use crate::strings::plural;
use freemkv_engine as fe;
use freemkv_engine::metadata::tmdb::{Episode as TmdbEpisode, Problem as TmdbProblem, TmdbResult};
use libfreemkv::whole_disc::DecryptedNames;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// One row of the title tree, already formatted for display.
#[derive(Debug, Clone)]
pub struct Row {
    /// The row's kind ("Title", "Video", "Audio", "Subtitles", …): matched on, never shown.
    pub type_s: String,
    /// The Item cell in the active locale ("Title 3", "Audio").
    pub item: String,
    /// The Format cell: what the track is ("HEVC 2160p 23.976fps HDR10", "Dolby Digital 5.1").
    pub format: String,
    /// The Notes cell: what sets the row apart (chapters, purpose, forced, playlist).
    pub notes: String,
    /// Format and notes as one line, for a shell without the separate columns.
    pub desc: String,
    pub depth: u8,
    pub checkable: bool,
    /// Index of the owning title, for selection bookkeeping.
    pub title: usize,
    pub info: String,
    /// Transport PID for audio/subtitle rows — what `StreamSelection` filters
    /// on. `None` for video (always kept) and for non-stream rows.
    pub pid: Option<u16>,
    /// Title duration in seconds — populated for Title rows (depth 1) so the UI
    /// can honor "Longest title" default selection and the minimum-length
    /// filter. `0.0` for non-title rows (File/disc header, stream rows).
    pub duration_secs: f64,
    /// The stream's language tag exactly as the disc carries it (`"deu"`,
    /// `"eng"`, `""` when untagged). Empty for every non-stream row.
    ///
    /// Carried as DATA rather than left to be scraped back out of `desc`: the
    /// preferred-language defaults hand these to the engine's own language
    /// matcher, and a display string is a formatting decision that must stay
    /// free to change.
    pub lang: String,
    /// Whether a subtitle row is flagged FORCED. Read straight from the flag
    /// libfreemkv put on the stream (including its PGS forced probe) — never
    /// re-derived here. Always `false` for audio and non-stream rows.
    pub forced: bool,
    /// The PID of the row whose tick this row shows, for a row that is no choice
    /// of its own: the DVD MPEG-2 multichannel extension (PID 0xD0|n) follows its
    /// base 0xC0|n, "disabled and mirrors the base" (mpg-output-design v5 §3).
    /// `None` for every other row.
    pub mirrors: Option<u16>,
    /// The title's size in bytes, for the tree's Size column. `Some` only on a
    /// disc's Title rows; a stream source reports no size, and no other row has one.
    pub size_bytes: Option<u64>,
}

/// What the shell needs after a scan. Owned data, with no live disc handles.
#[derive(Debug, Clone)]
pub struct Scanned {
    pub label: String,
    /// The volume id the output files are named after (`disc_label`).
    ///
    /// `label` above is the "(no label)"-defaulted form the log pane and the
    /// disc row show. The output filename is built from this one instead
    /// (`title_basename` → `sanitize_label`), so the two must be carried
    /// separately or the GUI cannot name the file the rip will write.
    /// Empty for a container source, and for a disc with no volume id.
    pub volume_id: String,
    pub rows: Vec<Row>,
    /// Engine selection evidence in canonical scan order, independent of display rows.
    pub selection_model: fe::SelectionModel<'static>,
    pub key_summary: String,
    pub title_count: usize,
    /// Video codec name per title, indexed by canonical title index. Lets the
    /// UI say "MP4 cannot hold MPEG-2" BEFORE a rip instead of surfacing a
    /// bare E9048 after one.
    pub video_codecs: Vec<String>,
    /// Each title's size in bytes as the disc's own tables give it, indexed by
    /// canonical title index (the shape `video_codecs` uses); `0` where the
    /// scan does not know it. Empty for a container source, whose size is its
    /// file's.
    pub title_sizes: Vec<u64>,
    /// The disc's capacity in bytes; `0` for a container source or when the
    /// scan does not know it.
    pub capacity_bytes: u64,
    /// The `freemkv info -v` detail block (format, capacity, region, MKB
    /// version, disc hash, VID, key state, title list) — shown in the log on
    /// open so the desktop app surfaces the same disc facts the CLI does.
    pub details: Vec<String>,
    /// What each title NUMBER refers to on THIS scan, indexed by canonical
    /// title index (the same shape `video_codecs` uses).
    ///
    /// The user ticks titles against this scan and the rip re-scans before it
    /// muxes them, so the numbers alone do not prove the rip is about to read
    /// the titles that were picked. Carried from here into `RipRequest` so the
    /// engine can check the scan it takes against the scan the operator saw —
    /// the one window `verify_title_identity` could not cover, because it
    /// begins before the engine is called at all.
    pub title_ids: Vec<TitleIdentity>,
    /// The key set Open resolved for the main title (KU §2.5 "GUI open | `Titles([main])`
    /// for status. The result seeds the rip's `resolve`"): memory only, never written.
    pub keys: Option<libfreemkv::keys::KeyRing>,
    /// Open refused E7034: only the disc's Volume ID can finish the key (KU §4.2).
    pub needs_disc: bool,
    /// Open's key refusal, E7034 too: what Start may repeat, and the key settings either was
    /// given for.
    pub refusal: Option<KeyRefusal>,
    /// The image's scan these rows show, for the rip. `None` for a drive (Open holds that with
    /// its scan) and a container.
    pub scan: Option<KeptScan>,
}

/// Open's scan of an image, kept for one rip: the clones of a [`Scanned`] share it, and the
/// rip that takes it uses it only while the file is unchanged (`fe::ImageScan`).
#[derive(Clone)]
pub struct KeptScan(Arc<Mutex<Option<fe::ImageScan>>>);

impl KeptScan {
    fn new(scan: fe::ImageScan) -> Self {
        KeptScan(Arc::new(Mutex::new(Some(scan))))
    }

    fn take(&self) -> Option<fe::ImageScan> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

impl std::fmt::Debug for KeptScan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KeptScan")
    }
}

/// A key refusal Open or a rip got, kept so Start does not ask the sources twice (KU §2.1
/// invariant 4). It answers only for these titles or the whole disc, of this source file, under
/// these key settings and this keydb, and only when it is a verdict (`may_pass` false);
/// anything else is asked again.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyRefusal {
    pub code: u16,
    /// What the log said then, said again at Start.
    pub text: String,
    /// The titles looked up.
    pub titles: Vec<usize>,
    /// The lookup was for a whole-disc output, whatever the titles.
    pub whole: bool,
    /// The source when the lookup began ([`source_state`]).
    pub source: SourceState,
    /// Not a verdict of the sources that no key exists: a service failure or rate limit, an
    /// unreadable keydb or disc, a service not asked. Asking again may succeed.
    pub may_pass: bool,
    /// The key settings and keydb the lookup ran with, taken when it began: they can change
    /// while a scan runs, and Start must then ask again.
    pub asked: KeySnapshot,
}

/// The key settings and the keydb file's state at one moment: a refusal given under one
/// snapshot is not re-asked under the same one.
#[derive(Debug, Clone, PartialEq)]
pub struct KeySnapshot(KeyConfig, FileState);

impl KeySnapshot {
    pub fn of(keys: &KeyConfig) -> Self {
        Self::within(keys, LOOK_WAIT, None)
    }

    /// [`KeySnapshot::of`], waiting for the keydb's mount at most `limit` and not past a Stop.
    pub(crate) fn within(
        keys: &KeyConfig,
        limit: std::time::Duration,
        halt: Option<&libfreemkv::Halt>,
    ) -> Self {
        let keydb = key_params(keys).keydb_path;
        let state = keydb.map_or(FileState::Found(None), |path| {
            file_state(std::path::Path::new(&path), limit, halt)
        });
        KeySnapshot(keys.clone(), state)
    }

    /// Whether the keydb's mount answered the look.
    pub(crate) fn answered(&self) -> bool {
        !matches!(self.1, FileState::Unanswered)
    }

    /// Whether `now` shows no change since: the same settings, and the same keydb as far as its
    /// mount answered. Equality is stricter: it holds only between two answered looks.
    pub(crate) fn no_change_seen(&self, now: &KeySnapshot) -> bool {
        self.0 == now.0 && (self.1 == now.1 || !self.answered() || !now.answered())
    }
}

/// How long a look at the keydb or a source file may hold up work: a mount that has not
/// answered by then may not answer at all.
pub(crate) const LOOK_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// A file as one look found it: its modification time and size, or none. A look with no answer
/// in time equals nothing, so what rests on the file is asked again.
#[derive(Debug, Clone, Copy)]
pub enum FileState {
    Found(Option<(std::time::SystemTime, u64)>),
    Unanswered,
}

impl PartialEq for FileState {
    fn eq(&self, other: &Self) -> bool {
        matches!((self, other), (FileState::Found(a), FileState::Found(b)) if a == b)
    }
}

/// The looks begun at each path. One at a mount that does not answer can be left behind but
/// not ended, so there are never more than [`MAX_LOOKS`] of them at a path.
static LOOKS: Mutex<std::collections::BTreeMap<std::path::PathBuf, usize>> =
    Mutex::new(std::collections::BTreeMap::new());
const MAX_LOOKS: usize = 4;

struct FileLook(std::path::PathBuf);

impl FileLook {
    fn begin(path: &std::path::Path) -> Option<Self> {
        let mut looks = LOOKS.lock().unwrap_or_else(|e| e.into_inner());
        let begun = looks.entry(path.to_path_buf()).or_insert(0);
        (*begun < MAX_LOOKS).then(|| {
            *begun += 1;
            FileLook(path.to_path_buf())
        })
    }

    fn at_the_file(&self) -> Option<(std::time::SystemTime, u64)> {
        #[cfg(test)]
        stalled_mount::hold(&self.0);
        let m = std::fs::metadata(&self.0).ok()?;
        Some((m.modified().ok()?, m.len()))
    }
}

impl Drop for FileLook {
    fn drop(&mut self) {
        let mut looks = LOOKS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(begun) = looks.get_mut(&self.0) {
            *begun -= 1;
            if *begun == 0 {
                looks.remove(&self.0);
            }
        }
    }
}

/// The state of the file at `path`, read on a thread of its own: a stat of a mount that does
/// not answer blocks for good. The wait for it ends after `limit`, or at a Stop.
pub(crate) fn file_state(
    path: &std::path::Path,
    limit: std::time::Duration,
    halt: Option<&libfreemkv::Halt>,
) -> FileState {
    let never = libfreemkv::Halt::new();
    let halt = halt.unwrap_or(&never);
    let end = std::time::Instant::now() + limit;
    let look = loop {
        if let Some(look) = FileLook::begin(path) {
            break look;
        }
        if halt.is_cancelled() || std::time::Instant::now() >= end {
            return FileState::Unanswered;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let begun = std::thread::Builder::new()
        .name("file-state".into())
        .spawn(move || {
            let found = look.at_the_file();
            drop(look);
            let _ = tx.send(found);
        });
    if begun.is_err() {
        return FileState::Unanswered;
    }
    let left = end.saturating_duration_since(std::time::Instant::now());
    match halt.recv_timeout(&rx, left) {
        Ok(libfreemkv::halt::Recv::Item(found)) => FileState::Found(found),
        _ => FileState::Unanswered,
    }
}

/// A source's path and its file's state: none for a drive, whose disc leaving closes it.
pub type SourceState = (String, FileState);

// The tests' own form: a lookup and Start each bound the wait themselves.
#[allow(dead_code)]
pub fn source_state(source: &str) -> SourceState {
    source_state_within(source, LOOK_WAIT, None)
}

/// [`source_state`], waiting at most `limit` and not past a Stop.
pub(crate) fn source_state_within(
    source: &str,
    limit: std::time::Duration,
    halt: Option<&libfreemkv::Halt>,
) -> SourceState {
    let state = match is_disc_source(source) {
        true => FileState::Found(None),
        false => file_state(std::path::Path::new(source), limit, halt),
    };
    (source.to_string(), state)
}

// What a key lookup for `source` begins with: a change during it makes the next Start ask again.
fn lookup_begins(
    keys: &KeyConfig,
    source: &str,
    halt: &libfreemkv::Halt,
) -> (KeySnapshot, SourceState) {
    (
        KeySnapshot::within(keys, LOOK_WAIT, Some(halt)),
        source_state_within(source, LOOK_WAIT, Some(halt)),
    )
}

fn fmt_dur(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}

/// Whether the disc requires bus encryption, by its own certificate: "Unknown" when none could
/// be read. Shared by the CLI, every GUI and the server.
pub fn bus_encryption_word(aacs: &libfreemkv::AacsState) -> &'static str {
    match aacs.bus_encryption_flag {
        Some(true) => "Yes",
        Some(false) => "No",
        None => "Unknown",
    }
}

/// The disc's format as people name it ("DVD", "Blu-ray", …), shared by the CLI and every GUI.
pub fn format_name(f: &libfreemkv::DiscFormat) -> String {
    use libfreemkv::DiscFormat as F;
    match f {
        F::Uhd => "4K UHD".into(),
        F::Fmts => "4K UHD (AACS 2.1 FMTS)".into(),
        F::BluRay => "Blu-ray".into(),
        F::HdDvd => "HD-DVD".into(),
        F::Dvd => "DVD".into(),
        F::Unknown => crate::strings::get("disc.format_unknown"),
    }
}

/// Where `disc.layers` came from: READ DISC STRUCTURE, or the capacity estimate.
pub fn layer_source(disc: &libfreemkv::Disc) -> &'static str {
    if disc.layer_map.is_some() {
        "drive-reported"
    } else {
        "estimated"
    }
}

/// The `Layers:` line, plus `Layer break:` when the drive reported one (DVD family).
pub fn layer_lines(disc: &libfreemkv::Disc) -> Vec<String> {
    let mut v = vec![format!("Layers: {} ({})", disc.layers, layer_source(disc))];
    if let Some(b) = disc.layer_map.as_ref().and_then(|m| m.layer_break) {
        v.push(format!("Layer break: {}", group_thousands(u64::from(b))));
    }
    v
}

/// `2084960` as `2,084,960`.
pub fn group_thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn fmt_gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1_000_000_000.0)
}

/// The Item cell of a title row: "Title 3", numbered as `-t` numbers it.
pub fn title_item(index: usize) -> String {
    crate::strings::get_or("gui.item.title", "Title {num}")
        .replace("{num}", &(index + 1).to_string())
}

fn chapters_note(n: usize) -> String {
    match n {
        1 => crate::strings::get_or("gui.item.chapter", "1 chapter"),
        n => crate::strings::get_or("gui.item.chapters", "{n} chapters")
            .replace("{n}", &n.to_string()),
    }
}

fn clips_note(n: usize) -> String {
    let word = if n == 1 { "disc.clip" } else { "disc.clips" };
    format!("{n} {}", crate::strings::get(word))
}

/// The Notes cell of a title row: "Episode" when an authored roster names it, its real
/// playlist name, clip count and chapters.
fn title_notes(t: &libfreemkv::DiscTitle, show_playlist: bool, episode: bool) -> String {
    let mut parts = Vec::new();
    if episode {
        parts.push(crate::strings::get_or("gui.item.episode", "Episode"));
    }
    if show_playlist && !t.playlist.is_empty() {
        parts.push(sanitize_display(&t.playlist));
    }
    if !t.clips.is_empty() {
        parts.push(clips_note(t.clips.len()));
    }
    parts.push(chapters_note(t.chapters.len()));
    parts.join(" · ")
}

/// An audio track's purpose in the active locale.
fn purpose_label(p: libfreemkv::LabelPurpose) -> Option<String> {
    use libfreemkv::LabelPurpose as P;
    let key = match p {
        P::Commentary => "stream.purpose.commentary",
        P::Descriptive => "stream.purpose.descriptive",
        P::Score => "stream.purpose.score",
        P::Ime => "stream.purpose.ime",
        P::Normal => return None,
    };
    Some(crate::strings::get(key))
}

// Join the parts that say something; a cell with nothing to say stays empty.
fn cell(parts: Vec<String>, sep: &str) -> String {
    parts
        .into_iter()
        .filter(|p| !p.trim().is_empty() && !p.eq_ignore_ascii_case("unknown"))
        .collect::<Vec<_>>()
        .join(sep)
}

/// The Format and Notes cells of a stream row: what the track is, said once, and what sets
/// it apart from its neighbours. The language is the row's own column.
fn stream_cells(st: &libfreemkv::Stream) -> (String, String) {
    use libfreemkv::Stream;
    let secondary_word = crate::strings::get("stream.secondary");
    let secondary = || secondary_word.clone();
    match st {
        Stream::Video(v) => {
            let aspect = v.display_aspect.map(|(w, h)| format!("{w}:{h}"));
            let hdr = (v.hdr != libfreemkv::HdrFormat::Sdr).then(|| v.hdr.to_string());
            let format = cell(
                [
                    Some(v.codec.to_string()),
                    Some(v.resolution.to_string()),
                    // The library names a rate by its number ("25", "23.976"); the unit is ours.
                    Some(v.frame_rate.to_string())
                        .filter(|r| r.parse::<f64>().is_ok())
                        .map(|r| format!("{r}fps")),
                    hdr,
                    aspect,
                ]
                .into_iter()
                .flatten()
                .collect(),
                " ",
            );
            // A video label is the library's own restatement of this format: never shown.
            let notes = cell(v.secondary.then(secondary).into_iter().collect(), " · ");
            (format, notes)
        }
        Stream::Audio(a) => {
            // The label is "(variant) friendly codec name", either part optional: the name is the
            // Format, the variant (a disc's own tag such as "csp") sets the track apart.
            let label = sanitize_display(a.label.trim());
            let (variant, name) = match label.strip_prefix('(').and_then(|r| r.split_once(')')) {
                Some((v, rest)) => (Some(v.trim().to_string()), rest.trim().to_string()),
                None => (None, label),
            };
            let format = if name.is_empty() {
                libfreemkv::labels::audio_codec_label(&a.codec, &a.channels)
            } else {
                name
            };
            let notes = cell(
                [
                    purpose_label(a.purpose),
                    a.secondary.then(secondary),
                    variant,
                ]
                .into_iter()
                .flatten()
                .collect(),
                " · ",
            );
            (format, notes)
        }
        Stream::Subtitle(s) => {
            use libfreemkv::LabelQualifier as Q;
            let qualifier = match s.qualifier {
                Q::Sdh => Some(crate::strings::get("stream.qualifier.sdh")),
                Q::DescriptiveService => {
                    Some(crate::strings::get("stream.qualifier.descriptive_service"))
                }
                Q::Forced | Q::None => None,
            };
            let forced_word = crate::strings::get_or("gui.item.forced", "Forced");
            let forced = s.forced.then_some(forced_word);
            let notes = cell([forced, qualifier].into_iter().flatten().collect(), " · ");
            (s.codec.to_string(), notes)
        }
    }
}

// Rows for one title's streams, shared by the disc and stream-source paths
// so an MKV shows the same track detail a disc title does.
fn stream_rows(t: &libfreemkv::DiscTitle, ti: usize) -> Vec<Row> {
    t.streams
        .iter()
        .map(|st| {
            let (ty, item_key, pid) = match st {
                libfreemkv::Stream::Video(_) => ("Video", "disc.video", None),
                libfreemkv::Stream::Audio(a) => ("Audio", "disc.audio", Some(a.pid)),
                libfreemkv::Stream::Subtitle(s) => ("Subtitles", "disc.subtitle", Some(s.pid)),
            };
            let (format, notes) = stream_cells(st);
            let info = stream_info(st);
            // Language / forcedness as DATA: the matcher needs the disc's own tags.
            let (lang, forced) = match st {
                libfreemkv::Stream::Video(_) => (String::new(), false),
                libfreemkv::Stream::Audio(a) => (a.language.to_string(), false),
                libfreemkv::Stream::Subtitle(s) => (s.language.to_string(), s.forced),
            };
            // libfreemkv's `StreamSelection::apply` keeps the extension iff its base is kept,
            // so its row is never a choice: it mirrors base PID 0xC0|n.
            let mirrors = match st {
                libfreemkv::Stream::Audio(a) if a.is_mp2_extension() => {
                    Some(0x00C0 | (a.pid & 0x07))
                }
                _ => None,
            };
            Row {
                type_s: ty.into(),
                item: crate::strings::get(item_key),
                desc: cell(vec![format.clone(), notes.clone()], "  —  "),
                format,
                notes,
                depth: 2,
                checkable: ty != "Video" && mirrors.is_none(),
                title: ti,
                info,
                pid,
                duration_secs: 0.0,
                lang,
                forced,
                mirrors,
                size_bytes: None,
            }
        })
        .collect()
}

// A title's chapters under one collapsed "Chapters" row, view only: each one's length, and its
// name only where the disc carries one. A bare ordinal ("1", "2", what a Blu-ray gives) is no name.
fn chapter_rows(t: &libfreemkv::DiscTitle, ti: usize) -> Vec<Row> {
    if t.chapters.len() < 2 {
        return Vec::new();
    }
    let row = |type_s: &str, item: String, notes: String, depth, duration_secs| Row {
        type_s: type_s.into(),
        item,
        desc: notes.clone(),
        format: String::new(),
        notes,
        depth,
        checkable: false,
        title: ti,
        info: String::new(),
        pid: None,
        duration_secs,
        lang: String::new(),
        forced: false,
        mirrors: None,
        size_bytes: None,
    };
    let group = crate::strings::get_or("gui.item.chapter_list", "Chapters");
    let mut rows = vec![row("Chapters", group, String::new(), 2, 0.0)];
    for (i, c) in t.chapters.iter().enumerate() {
        let end = t
            .chapters
            .get(i + 1)
            .map_or(t.duration_secs, |n| n.time_secs);
        let name = sanitize_display(c.name.trim());
        let notes = if name != (i + 1).to_string() {
            name
        } else {
            String::new()
        };
        let item = crate::strings::get_or("gui.item.chapter_n", "Chapter {n}")
            .replace("{n}", &(i + 1).to_string());
        let length = end.round() - c.time_secs.round();
        rows.push(row("Chapter", item, notes, 3, length.max(0.0)));
    }
    rows
}

// The detail text of a stream row.
fn stream_info(st: &libfreemkv::Stream) -> String {
    match st {
        libfreemkv::Stream::Video(v) => format!(
            "Video track\n\nCodec: {}\nResolution: {}\nFrame rate: {}\nHDR: {}\nColour: {}",
            v.codec, v.resolution, v.frame_rate, v.hdr, v.color_space
        ),
        libfreemkv::Stream::Audio(a) => format!(
            "Audio track\n\nCodec: {}\nChannels: {}\nLanguage: {}\nSample rate: {}",
            a.codec,
            a.channels,
            sanitize_display(&a.language),
            a.sample_rate
        ),
        libfreemkv::Stream::Subtitle(s) => format!(
            "Subtitle track\n\nCodec: {}\nLanguage: {}\nForced: {}",
            s.codec,
            sanitize_display(&s.language),
            s.forced
        ),
    }
}

/// Scan a stream source (`.mkv`, `.mp4`, `.m2ts`) — a single title, but its
/// tracks are real and worth showing. `Stream::info()` carries the parsed
/// `DiscTitle`.
// The library's integration tests and the dev harness call this; the binary's GUI does not.
#[allow(dead_code)]
pub fn scan_stream(path: &str) -> Result<Scanned, String> {
    scan_stream_under(path, &KeyConfig::default(), &OpenToken::default())
}

/// [`scan_stream`] with the open's key settings and token: a loose `.m2ts` clip's keys are
/// looked up from its disc folder.
pub fn scan_stream_under(path: &str, keys: &KeyConfig, tok: &OpenToken) -> Result<Scanned, String> {
    // Another source replaces the disc Open held for Start.
    HOLD.release();
    let scheme = crate::ui::container_scheme(path)
        .ok_or_else(|| format!("not a container source: {path}"))?;
    let url = format!("{scheme}://{path}");
    let (found, trace) = loose_clip_keys(path, false, keys, &tok.halt);
    let found = stopped_open(found, tok)?.map_err(|e| {
        // The refusal is all this open leaves in the log, so the walk behind it goes with it.
        let mut said = vec![format!("E{} {}", e.code(), explain(e.code()))];
        said.extend(crate::rip_keys::render_trace(&trace));
        said.extend(walk_notes(keys, Some(&e), &trace));
        said.join("\n")
    })?;
    let info = fe::stream_info(&url, found.clone(), &tok.halt).map_err(|e| coded_error(&e))?;
    let t = &info;

    let name = std::path::Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("stream")
        .to_string();

    let mut rows = vec![Row {
        type_s: "File".into(),
        item: name.clone(),
        format: scheme.to_uppercase(),
        notes: crate::strings::get_or("gui.item.tracks", "{n} tracks")
            .replace("{n}", &t.streams.len().to_string()),
        desc: name.clone(),
        depth: 0,
        checkable: false,
        title: usize::MAX,
        info: format!(
            "File\n\nName: {}\nTracks: {}\nDuration: {}",
            name,
            t.streams.len(),
            fmt_dur(t.duration_secs)
        ),
        pid: None,
        duration_secs: 0.0,
        lang: String::new(),
        forced: false,
        mirrors: None,
        size_bytes: None,
    }];
    rows.push(Row {
        type_s: "Title".into(),
        item: title_item(0),
        format: String::new(),
        notes: chapters_note(t.chapters.len()),
        // The running time is the row's Length cell, not part of this text.
        desc: format!(
            "{} {}",
            t.streams.len(),
            plural(t.streams.len(), "track", "tracks")
        ),
        depth: 1,
        checkable: true,
        title: 0,
        info: format!(
            "Title information\n\nTracks: {}\nDuration: {}\nChapters: {}",
            t.streams.len(),
            fmt_dur(t.duration_secs),
            t.chapters.len()
        ),
        pid: None,
        duration_secs: t.duration_secs,
        lang: String::new(),
        forced: false,
        mirrors: None,
        size_bytes: None,
    });
    rows.extend(stream_rows(t, 0));

    let mut details = vec![
        format!("File: {name}"),
        format!("Duration: {}", fmt_dur(t.duration_secs)),
        format!("Streams: {}", t.streams.len()),
    ];
    details.extend(crate::rip_keys::render_trace(&trace));
    let key_summary = match found.as_ref().map(|s| s.status().origin) {
        Some(Some(w)) => format!("unlocked via {w}"),
        Some(None) => "unlocked".into(),
        None => "unencrypted".into(),
    };
    Ok(Scanned {
        selection_model: fe::SelectionModel::from_titles(std::slice::from_ref(t)).into_owned(),
        label: name,
        // A container source has no volume id; `run_stream` names its output
        // from the file's own stem instead.
        volume_id: String::new(),
        title_count: 1,
        key_summary,
        video_codecs: vec![
            t.video_streams()
                .next()
                .map(|v| v.codec.to_string())
                .unwrap_or_default(),
        ],
        title_sizes: Vec::new(),
        capacity_bytes: 0,
        // A container is ONE title and it is the file itself; there is no
        // number to carry across a re-scan, but the shape stays the same as
        // the disc scan's so the request never has to special-case it.
        title_ids: vec![TitleIdentity::of(t)],
        rows,
        details,
        keys: None,
        needs_disc: false,
        refusal: None,
        scan: None,
    })
}

/// A loose `.m2ts` clip's keys, looked up only from its disc folder (1.8.0, as the CLI's
/// `loose_clip_keys`): never user-supplied. Other sources and raw reads look nothing up.
fn loose_clip_keys(
    path: &str,
    raw: bool,
    keys: &KeyConfig,
    halt: &libfreemkv::Halt,
) -> (
    libfreemkv::Result<Option<libfreemkv::keys::KeyRing>>,
    crate::rip_keys::Trace,
) {
    if raw || crate::ui::container_scheme(path) != Some("m2ts") {
        return (Ok(None), crate::rip_keys::Trace::new());
    }
    fe::resolve_loose_clip(std::path::Path::new(path), &key_factory(keys), Some(halt))
}

/// Scan a source (ISO path today) and flatten it into display rows.
// Consumed by the library's integration tests (`tests/engine_bridge.rs`) and
// the platform unit tests, not by the binary — which compiles this module too
// (`main.rs` has its own `mod engine`), so the bin build sees it as dead.
#[allow(dead_code)]
pub fn scan(path: &str) -> Result<Scanned, String> {
    scan_with_keys(path, &KeyConfig::default())
}

/// One open's own Stop token and progress (stop design v5 §4.3, "The open token"): a user
/// Open or the launch probe. The source changing, the window closing or Quit cancels it.
#[derive(Clone, Default)]
pub struct OpenToken {
    pub halt: libfreemkv::Halt,
    pub progress: libfreemkv::halt::Liveness,
}

/// Scan an image and resolve its main title's keys once (KU §2.5 "GUI open"), so the key
/// strip reflects a real resolution; the set seeds the rip. Key bytes are never logged.
pub fn scan_with_keys(path: &str, keys: &KeyConfig) -> Result<Scanned, String> {
    scan_with_keys_under(path, keys, &OpenToken::default(), &|_| Vec::new())
}

/// The titles an open keys, chosen from its scan: the ones the GUI tree will tick, so
/// the preflight and Start find them keyed. None chosen keys the main title.
pub type OpenTicks<'a> = &'a dyn Fn(&Scanned) -> Vec<usize>;

/// [`scan_with_keys`] under an open's token (its Stop ends the key lookup mid-flight),
/// keying the titles `ticks` picks.
pub fn scan_with_keys_under(
    path: &str,
    keys: &KeyConfig,
    tok: &OpenToken,
    ticks: OpenTicks,
) -> Result<Scanned, String> {
    // Another source replaces the disc Open held for Start.
    HOLD.release();
    // A FOLDER is an image-level source too: "Open Folder" / drag-and-drop.
    let src = fe::ImageSource::from_path(path);
    let (asked, source) = lookup_begins(keys, path, &tok.halt);
    let scan = fe::ImageScan::scan(&src, None).map_err(|e| coded_error(&e))?;
    let main = open_scope(scan.disc(), ticks);
    let o = crate::rip_keys::ImageOpen {
        scope: libfreemkv::keys::KeyScope::Titles(main.clone()),
        seed: None,
        drive_disc: None,
        halt: Some(tok.halt.clone()),
    };
    let (opened, trace) =
        crate::rip_keys::open_image(&src, crate::rip_keys::sources(&key_params(keys)), o);
    let set = stopped_open(opened.map(|o| o.keys), tok)?;
    let mut sc = scanned_with_keys(scan.disc(), set, &trace, main, asked, source);
    sc.scan = Some(KeptScan::new(scan));
    Ok(sc)
}

// Stop design v5 §4.3: a cancelled open ends `Halted` with no scan, so no key strip update.
fn stopped_open<T>(
    r: libfreemkv::Result<T>,
    tok: &OpenToken,
) -> Result<libfreemkv::Result<T>, String> {
    match r {
        Err(e) if tok.halt.is_cancelled() && matches!(e, libfreemkv::Error::Halted) => {
            Err(format!("E{} {}", e.code(), explain(e.code())))
        }
        r => Ok(r),
    }
}

// The titles an open resolves keys for: what `ticks` picks from the scan, else the main title.
fn open_scope(disc: &libfreemkv::Disc, ticks: OpenTicks) -> Vec<usize> {
    let picked = ticks(&scanned_from_disc(disc, String::new()));
    if picked.is_empty() {
        open_titles(disc)
    } else {
        picked
    }
}

// The main title (MainMovie never needs review).
pub(crate) fn open_titles(disc: &libfreemkv::Disc) -> Vec<usize> {
    fe::SelectionModel::from_titles(&disc.titles)
        .main_title(&fe::StreamFilter::All, None)
        .into_iter()
        .collect()
}

// The titles a rip runs. Automatic selection that needs review (only Episodes) refuses as
// E9086 with the reason.
pub(crate) fn rip_titles(
    disc: &libfreemkv::Disc,
    sel: &fe::Selection,
) -> Result<Vec<usize>, String> {
    match fe::resolve_selection(disc, sel, &fe::StreamFilter::All, None) {
        Ok(indices) => Ok(indices),
        Err(review) => Err(crate::strings::selection_review_text(&review)),
    }
}

/// A scan's display rows, plus its key set or refusal and the walk behind it.
fn scanned_with_keys(
    disc: &libfreemkv::Disc,
    keys: libfreemkv::Result<libfreemkv::keys::KeyRing>,
    trace: &crate::rip_keys::Trace,
    titles: Vec<usize>,
    asked: KeySnapshot,
    source: SourceState,
) -> Scanned {
    let set = keys.as_ref().ok();
    let mut sc = scanned_from_disc(disc, key_summary(disc, set));
    sc.details.extend(crate::rip_keys::render_trace(trace));
    sc.details
        .extend(walk_notes(&asked.0, keys.as_ref().err(), trace));
    if let Some(note) = set.and_then(|s| crate::rip_keys::best_effort_note(&s.status())) {
        sc.details.push(note);
    }
    match keys {
        Ok(set) => sc.keys = Some(set),
        Err(e) => {
            let code = e.code();
            let text = format!("E{code} {}", explain(code));
            sc.details.push(text.clone());
            sc.needs_disc = crate::rip_keys::needs_disc(&e);
            sc.refusal = Some(KeyRefusal {
                code,
                text,
                titles,
                whole: false,
                source,
                may_pass: may_pass(code, &asked.0, trace),
                asked,
            });
        }
    }
    sc
}

/// The `freemkv info -v` detail block for a scanned disc/ISO — the same facts
/// the CLI prints (format, capacity, region, MKB version, disc hash, VID, key
/// state, title list), as log lines the desktop app shows on open.
fn disc_details(disc: &libfreemkv::Disc, key_summary: &str) -> Vec<String> {
    let mut d = Vec::new();
    d.push(format!("Type: {}", format_name(&disc.format)));
    if disc.capacity_bytes > 0 {
        let gb = disc.capacity_bytes as f64 / 1_000_000_000.0;
        d.push(format!(
            "Capacity: {gb:.1} GB, {} {} ({})",
            disc.layers,
            plural(usize::from(disc.layers), "layer", "layers"),
            layer_source(disc)
        ));
    }
    d.extend(layer_lines(disc).into_iter().skip(1));
    match &disc.region {
        libfreemkv::disc::DiscRegion::Free => d.push("Region: free".to_string()),
        libfreemkv::disc::DiscRegion::Unknown => d.push("Region: unknown".to_string()),
        libfreemkv::disc::DiscRegion::BluRay(rs) if !rs.is_empty() => {
            let names: Vec<String> = rs.iter().map(|r| format!("{r:?}")).collect();
            d.push(format!("Region: Blu-ray {}", names.join("/")));
        }
        libfreemkv::disc::DiscRegion::Dvd(ns) if !ns.is_empty() => {
            let names: Vec<String> = ns.iter().map(|n| n.to_string()).collect();
            d.push(format!("Region: DVD {}", names.join(",")));
        }
        _ => {}
    }
    if let Some(aacs) = &disc.aacs {
        d.push(format!(
            "Bus Encryption Required: {}",
            bus_encryption_word(aacs)
        ));
        d.push(format!("MKB v{}", aacs.mkb_version.unwrap_or(0)));
        d.push(format!("Disc hash: {}", aacs.disc_hash));
        if aacs.volume_id.iter().any(|&b| b != 0) {
            let vid: String = aacs.volume_id.iter().map(|b| format!("{b:02x}")).collect();
            d.push(format!("VID: 0x{vid}"));
        }
    }
    d.push(format!("Protection: {key_summary}"));
    // Just the count — the per-title list lives in the UI tree, no need to
    // duplicate it in the log.
    d.push(format!("Titles: {}", disc.titles.len()));
    d
}

/// Build the title tree + info rows from a scanned `Disc`. Shared by the ISO
/// (`scan_with_keys`) and live-drive (`scan_disc_with_keys`) paths so a disc
/// looks identical whether it came from a file or a physical drive.
fn scanned_from_disc(disc: &libfreemkv::Disc, summary: String) -> Scanned {
    let bus = disc.aacs.as_ref().map_or_else(String::new, |a| {
        format!("\nBus Encryption Required: {}", bus_encryption_word(a))
    });
    let mut rows = Vec::new();
    // The volume id is untrusted disc bytes that become `Scanned.label`, fed
    // to the log pane and disc row text. Sanitise ONCE here, at the
    // boundary, rather than at each of `say()`'s call sites.
    let label = {
        let cleaned = sanitize_display(&disc.volume_id);
        if cleaned.trim().is_empty() {
            "(no label)".to_string()
        } else {
            cleaned
        }
    };

    rows.push(Row {
        type_s: "Disc".into(),
        item: label.clone(),
        format: format_name(&disc.format),
        notes: summary.clone(),
        desc: label.clone(),
        depth: 0,
        checkable: false,
        title: usize::MAX,
        info: format!(
            "Disc information\n\nType: {}\nLabel: {}\nProtection: {}{}\nTitles: {}",
            format_name(&disc.format),
            label,
            summary,
            bus,
            disc.titles.len()
        ),
        pid: None,
        duration_secs: 0.0,
        lang: String::new(),
        forced: false,
        mirrors: None,
        size_bytes: None,
    });

    // "Episode" marks a member of the authored roster the Episodes pick uses, only when it holds.
    let selection_model = fe::SelectionModel::from_titles(&disc.titles).into_owned();
    let roster = selection_model
        .select(&fe::Selection::Episodes, &fe::StreamFilter::All, None)
        .is_ok();
    for (ti, t) in disc.titles.iter().enumerate() {
        let episode = roster
            && matches!(
                t.selection_evidence.episodes,
                libfreemkv::disc::EpisodeEvidence::Authored {
                    ordinal: Some(_),
                    ..
                }
            );
        // A DVD title's "playlist" is a name the scan makes up (VTS_xx_y.VOB), naming no file
        // on the disc, so only a real playlist name (untrusted disc bytes, sanitized) is shown.
        let notes = title_notes(t, disc.format != libfreemkv::DiscFormat::Dvd, episode);
        rows.push(Row {
            type_s: "Title".into(),
            item: title_item(ti),
            format: String::new(),
            desc: format!("{}  —  {notes}", title_item(ti)),
            notes,
            depth: 1,
            checkable: true,
            title: ti,
            info: format!(
                "Title information\n\nIndex: {}\nDuration: {}\nChapters: {}\nSize: {}\nStreams: {}",
                ti + 1,
                fmt_dur(t.duration_secs),
                t.chapters.len(),
                fmt_gb(t.size_bytes),
                t.streams.len()
            ),
            pid: None,
            duration_secs: t.duration_secs,
            lang: String::new(),
            forced: false,
            mirrors: None,
            size_bytes: Some(t.size_bytes),
        });
        rows.extend(stream_rows(t, ti));
        rows.extend(chapter_rows(t, ti));
    }

    let details = disc_details(disc, &summary);
    Scanned {
        selection_model,
        label,
        volume_id: disc_label(disc),
        title_count: disc.titles.len(),
        key_summary: summary,
        video_codecs: disc
            .titles
            .iter()
            .map(|t| {
                t.video_streams()
                    .next()
                    .map(|v| v.codec.to_string())
                    .unwrap_or_default()
            })
            .collect(),
        title_sizes: disc.titles.iter().map(|t| t.size_bytes).collect(),
        capacity_bytes: disc.capacity_bytes,
        title_ids: disc.titles.iter().map(TitleIdentity::of).collect(),
        rows,
        details,
        keys: None,
        needs_disc: false,
        refusal: None,
        scan: None,
    }
}

// ── live optical drive (disc://) ────────────────────────────────────────────

/// An optical drive the GUI can rip from.
#[derive(Debug, Clone)]
pub struct OpticalDrive {
    /// Platform device path (`/dev/diskN` on macOS) — becomes `disc://<path>`.
    pub device: String,
    /// The standard drive name, `E:  HL-DT-ST BD-RE BU40N (rev 1.04)`; tells identical
    /// drives apart. Sanitized for display.
    pub display: String,
    /// [`display`](Self::display) plus the device path when it differs from the OS name.
    pub list_line: String,
    /// The pre-1.8.7 `vendor model` label, which older settings saved as the preferred drive.
    #[cfg_attr(test, allow(dead_code))]
    pub legacy_label: String,
}

/// Enumerate the optical drives attached to the machine. Empty if none. This is
/// registry/enumeration only — no exclusive access or disc I/O.
pub fn list_optical_drives() -> Vec<OpticalDrive> {
    libfreemkv::list_drives()
        .iter()
        .map(optical_drive)
        .collect()
}

/// What the system lists as optical drives, one entry each, without a command to any of
/// them: while it stays the same, no drive came or went. `None` where there is no such list,
/// or where [`list_optical_drives`] costs no more (macOS reads the IOKit registry).
#[cfg_attr(test, allow(dead_code))] // unit tests list no real drive
pub(crate) fn optical_nodes() -> Option<Vec<String>> {
    #[cfg(target_os = "linux")]
    {
        sysfs_optical_nodes(std::path::Path::new("/sys/class"))
    }
    #[cfg(windows)]
    {
        dos_optical_nodes()
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        None
    }
}

// The optical (SCSI type 5) `sg*` nodes under `sys_class`, and the `sr*` without one: what
// libfreemkv lists. Each resolved, as the same name on another bus address is a new drive.
#[cfg(any(target_os = "linux", test))]
fn sysfs_optical_nodes(sys_class: &std::path::Path) -> Option<Vec<String>> {
    let (sg, block) = (
        std::fs::read_dir(sys_class.join("scsi_generic")),
        std::fs::read_dir(sys_class.join("block")),
    );
    if sg.is_err() && block.is_err() {
        return None;
    }
    let sr = (block.into_iter().flatten().flatten()).filter(|e| {
        let sg = e.path().join("device/scsi_generic");
        e.file_name().to_string_lossy().starts_with("sr")
            && !std::fs::read_dir(sg).is_ok_and(|mut nodes| nodes.next().is_some())
    });
    let mut nodes: Vec<String> = (sg.into_iter().flatten().flatten())
        .chain(sr)
        .map(|e| e.path())
        .filter(|node| {
            let kind = std::fs::read_to_string(node.join("device/type"));
            kind.is_ok_and(|kind| kind.trim() == "5")
        })
        .map(|node| std::fs::canonicalize(&node).unwrap_or(node))
        .map(|node| node.to_string_lossy().into_owned())
        .collect();
    nodes.sort();
    Some(nodes)
}

// The `CdRomN` devices Windows knows.
#[cfg(windows)]
#[cfg_attr(test, allow(dead_code))]
fn dos_optical_nodes() -> Option<Vec<String>> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryDosDeviceW(name: *const u16, target: *mut u16, max: u32) -> u32;
    }
    let mut names = vec![0u16; 64 * 1024];
    // SAFETY: a null name lists every device into `names`, whose length is passed with it;
    // the call keeps neither pointer.
    let len = unsafe { QueryDosDeviceW(std::ptr::null(), names.as_mut_ptr(), names.len() as u32) };
    names.truncate(len as usize);
    let mut nodes: Vec<String> = (names.split(|&unit| unit == 0))
        .map(String::from_utf16_lossy)
        .filter(|name| {
            let number = name.strip_prefix("CdRom");
            number.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
        .collect();
    nodes.sort();
    (len > 0).then_some(nodes)
}

fn optical_drive(d: &libfreemkv::DriveInfo) -> OpticalDrive {
    let legacy = format!("{} {}", d.vendor.trim(), d.model.trim())
        .trim()
        .to_string();
    OpticalDrive {
        device: d.path.clone(),
        display: crate::strings::sanitize_display(&crate::strings::drive_display(d)),
        list_line: crate::strings::sanitize_display(&crate::strings::drive_list_line(d)),
        legacy_label: if legacy.is_empty() {
            "Optical drive".to_string()
        } else {
            legacy
        },
    }
}

/// True for a `disc://` live-drive source.
pub fn is_disc_source(source: &str) -> bool {
    source.starts_with("disc://")
}

/// The device path from a `disc://<device>` source, or `None` for bare
/// `disc://` (autodetect the first drive with media).
fn disc_device(source: &str) -> Option<String> {
    let dev = source.strip_prefix("disc://").unwrap_or("");
    (!dev.is_empty()).then(|| dev.to_string())
}

/// Whether the disc behind a `disc://` source is still in a drive, `None` when a drive
/// gives no clear answer. Bare `disc://` asks every drive, as its autodetect would.
/// Media presence only (IOKit registry on macOS, TEST UNIT READY elsewhere): no
/// exclusive open, so it never takes the drive from a later open.
/// A disc Open holds for Start is asked through that handle: macOS hides held media from
/// the registry, so the registry would read it as ejected.
#[cfg_attr(test, allow(dead_code))] // unit tests swap in a fake that touches no drive
pub fn disc_present(source: &str) -> Option<bool> {
    disc_present_with(&HOLD, source, registry_disc_present)
}

// `disc_present` over a hold and a registry probe (seams for the tests).
fn disc_present_with(
    hold: &DriveHold,
    source: &str,
    registry: impl FnOnce(&str) -> Option<bool>,
) -> Option<bool> {
    match hold.presence(source, std::time::Instant::now()) {
        Some(verdict) => verdict,
        None => registry(source),
    }
}

/// [`disc_present`] for the ready screen's drives. Its check can still be running when a
/// drive is opened, so it leaves a hold on another drive alone: that one is Start's.
#[cfg_attr(test, allow(dead_code))] // unit tests list no real drive
pub(crate) fn disc_present_beside_hold(source: &str) -> Option<bool> {
    disc_present_beside_hold_with(&HOLD, source, registry_disc_present)
}

// `disc_present_beside_hold` over a hold and a registry probe (seams for the tests).
#[cfg_attr(test, allow(dead_code))]
fn disc_present_beside_hold_with(
    hold: &DriveHold,
    source: &str,
    registry: impl FnOnce(&str) -> Option<bool>,
) -> Option<bool> {
    let held = hold.lock().presence(source, std::time::Instant::now());
    held.unwrap_or_else(|| registry(source))
}

#[cfg_attr(test, allow(dead_code))]
fn registry_disc_present(source: &str) -> Option<bool> {
    let paths = match disc_device(source) {
        Some(p) => vec![p],
        None => libfreemkv::list_drives()
            .into_iter()
            .map(|d| d.path)
            .collect(),
    };
    let mut unknown = false;
    for p in paths {
        match libfreemkv::drive_has_disc(std::path::Path::new(&p)) {
            Ok(true) => return Some(true),
            Ok(false) => {}
            Err(_) => unknown = true,
        }
    }
    (!unknown).then_some(false)
}

/// `DeviceTarget` for a `disc://` source: an explicit path, or autodetect.
fn disc_target(source: &str) -> libfreemkv::DeviceTarget {
    match disc_device(source) {
        Some(p) => libfreemkv::DeviceTarget::Path(p.into()),
        None => libfreemkv::DeviceTarget::Autodetect,
    }
}

// Eject through the session's own handle (stop design §2.5), never a second open: a
// Stopped rip's token refuses a fresh `Drive::eject`, and macOS allows only one open.
// Failure goes to the log (the "auto_eject is on but disc stayed put" symptom).
fn eject_disc(session: libfreemkv::DiscSession, sink: &UiSink) {
    use freemkv_engine::Sink as _;
    let device = session.device_path().to_string();
    match session.finish(libfreemkv::Finish::Eject) {
        Ok(()) => sink.log(fe::Level::Info, &format!("ejected {device}")),
        Err(e) => sink.log(fe::Level::Warn, &format!("eject failed: {e}")),
    }
}

// Done with the drive: eject through the handle the session holds, else release it.
fn end_drive(session: libfreemkv::DiscSession, eject: bool, sink: &UiSink) {
    if eject {
        eject_disc(session, sink);
    }
}

// The session's drive as a borrowed reader, leaving the handle in the session.
fn held_source(
    session: &mut libfreemkv::DiscSession,
) -> Result<&mut dyn libfreemkv::SectorSource, String> {
    session
        .source_mut()
        .ok_or_else(|| "could not stage the drive".to_string())
}

// The per-title rip hands each title's handle to its mux, so its eject opens the drive
// once more; the eject itself still ends through `finish`.
fn eject_device(device: &str, sink: &UiSink) {
    use freemkv_engine::Sink as _;
    match fe::drive::open(std::path::Path::new(device)) {
        Ok(drive) => eject_disc(libfreemkv::DiscSession::from_drive(drive), sink),
        Err(e) => sink.log(
            fe::Level::Warn,
            &format!("eject skipped — drive open failed: {e}"),
        ),
    }
}

/// Eject the disc behind a `disc://` source on demand (the Eject command).
/// Bare `disc://` resolves like a rip's `DeviceTarget::Autodetect`: the drive
/// holding media. `Ok` carries the device that was ejected.
pub fn eject_source(source: &str) -> Result<String, String> {
    eject_held_or(&HOLD, source, |dev| match dev {
        Some(p) => fe::drive::open(std::path::Path::new(p)).map_err(|e| coded_error(&e)),
        None => libfreemkv::find_drive()
            .ok_or_else(|| "No drive with a disc found — nothing to eject.".to_string()),
    })
}

// The disc Open holds for `source` ejects through that handle, never a second open (macOS
// allows one); a hold on another source is released first so `open` can have its drive.
fn eject_held_or(
    hold: &DriveHold,
    source: &str,
    open: impl FnOnce(Option<&str>) -> Result<libfreemkv::Drive, String>,
) -> Result<String, String> {
    match hold.take().filter(|h| h.source == source) {
        Some(h) => eject_source_with(source, |_| Ok(h.drive)),
        None => eject_source_with(source, open),
    }
}

/// What Open leaves open for Start, so Start does not open, scan and resolve again (the
/// server's "Reusing drive session"): the drive, Open's scan and Open's key set.
struct HeldDrive {
    serial: u64,
    source: String,
    drive: libfreemkv::Drive,
    disc: libfreemkv::Disc,
    /// Open's set; `None` when Open's resolve refused.
    keys: Option<KeySet>,
    /// The key settings Open scanned under (the drive's host certs come from them).
    config: KeyConfig,
    /// The open's own token: the shell cancels it on Close, another Open or Quit.
    open: libfreemkv::Halt,
    /// The last time the idle disc watch found the disc in the drive.
    renewed: std::time::Instant,
}

/// The idle disc watch renews the hold every `PRESENCE_EVERY`; a hold it stopped renewing
/// (the source was closed) is released after this.
const HOLD_LEASE: std::time::Duration = std::time::Duration::from_secs(30);
const HOLD_REAP_EVERY: std::time::Duration = std::time::Duration::from_millis(500);
/// After a release macOS takes a moment to publish the media again, so the registry reads
/// a disc as gone; a presence check this soon after one says "unknown" instead.
const HOLD_SETTLE: std::time::Duration = std::time::Duration::from_secs(5);

/// The one drive Open holds (one open of a drive at a time on macOS). Released by another
/// Open, Eject, the disc leaving, a Start that cannot reuse it, the open's token, or the lease.
struct DriveHold {
    slot: Mutex<HoldSlot>,
    next: std::sync::atomic::AtomicU64,
}

#[derive(Default)]
struct HoldSlot {
    held: Option<HeldDrive>,
    /// The source last released and when, for `HOLD_SETTLE`.
    released: Option<(String, std::time::Instant)>,
}

static HOLD: DriveHold = DriveHold::new();

/// Close: release the drive Open held, off the caller's thread (closing the handle can
/// block on the drive). Nothing held, nothing done.
pub fn release_held_drive() {
    let _ = std::thread::Builder::new()
        .name("release-held-drive".into())
        .spawn(|| HOLD.release());
}

impl DriveHold {
    const fn new() -> Self {
        DriveHold {
            slot: Mutex::new(HoldSlot {
                held: None,
                released: None,
            }),
            next: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HoldSlot> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }

    // Hold `h`, releasing any earlier hold; its generation, for the reaper.
    fn hold(&self, mut h: HeldDrive) -> u64 {
        h.serial = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let serial = h.serial;
        let mut slot = self.lock();
        slot.release();
        slot.held = Some(h);
        serial
    }

    fn take(&self) -> Option<HeldDrive> {
        self.lock().held.take()
    }

    fn release(&self) {
        self.lock().release();
    }

    /// The held drive's answer for `source`: `None` when nothing is held for it (a hold on
    /// another source is released), so the registry answers. The disc leaving releases it.
    fn presence(&self, source: &str, now: std::time::Instant) -> Option<Option<bool>> {
        let mut slot = self.lock();
        if slot.held.as_ref().is_some_and(|h| h.source != source) {
            slot.release();
        }
        slot.presence(source, now)
    }

    /// The reaper's step for hold `serial`: release it once its open was cancelled or its lease
    /// lapsed. Whether that hold is still there to watch.
    fn expire(&self, serial: u64, now: std::time::Instant) -> bool {
        let mut slot = self.lock();
        let Some(h) = slot.held.as_ref().filter(|h| h.serial == serial) else {
            return false;
        };
        if h.open.is_cancelled() || now.saturating_duration_since(h.renewed) >= HOLD_LEASE {
            slot.release();
            return false;
        }
        true
    }
}

impl HoldSlot {
    // The held drive's answer for `source`, `None` when it is not the one held. The disc
    // leaving releases it.
    fn presence(&mut self, source: &str, now: std::time::Instant) -> Option<Option<bool>> {
        use libfreemkv::DriveStatus as S;
        let Some(h) = self.held.as_mut().filter(|h| h.source == source) else {
            let settling = self.released.as_ref().is_some_and(|(s, at)| {
                s == source && now.saturating_duration_since(*at) < HOLD_SETTLE
            });
            return settling.then_some(None);
        };
        match h.drive.drive_status() {
            S::DiscPresent => {
                h.renewed = now;
                Some(Some(true))
            }
            S::NoDisc | S::TrayOpen => {
                self.release();
                Some(Some(false))
            }
            S::NotReady | S::Unknown => Some(None),
        }
    }

    // Dropping the drive closes its handle.
    fn release(&mut self) {
        if let Some(h) = self.held.take() {
            self.released = Some((h.source, std::time::Instant::now()));
        }
    }
}

// Open's scanned session as a hold: the drive gets a token of its own (the open's is cancelled
// when the shell drops that open, and would refuse Start's reads) and its tray unlocked, as it
// was before the hold, so the drive's button still ejects.
fn held_drive(
    source: &str,
    session: libfreemkv::DiscSession,
    disc: libfreemkv::Disc,
    keys: Option<KeySet>,
    config: &KeyConfig,
    open: &libfreemkv::Halt,
) -> Option<HeldDrive> {
    let mut drive = session.into_drive().ok()?;
    drive.attach(&libfreemkv::Halt::new());
    drive.attach_progress(&libfreemkv::halt::Liveness::new());
    drive.unlock_tray();
    Some(HeldDrive {
        serial: 0,
        source: source.to_string(),
        drive,
        disc,
        keys,
        config: config.clone(),
        open: open.clone(),
        renewed: std::time::Instant::now(),
    })
}

// Hold Open's drive for Start, with a reaper for the lease. A cancelled open holds nothing.
fn hold_for_start(hold: &'static DriveHold, h: Option<HeldDrive>) {
    let Some(h) = h.filter(|h| !h.open.is_cancelled()) else {
        return;
    };
    let serial = hold.hold(h);
    let reaper = std::thread::Builder::new()
        .name("held-drive".into())
        .spawn(move || {
            while hold.expire(serial, std::time::Instant::now()) {
                std::thread::sleep(HOLD_REAP_EVERY);
            }
        });
    if reaper.is_err() {
        hold.release();
    }
}

/// Open's drive for this rip, when it still holds the disc Open scanned under the same
/// source and key settings, for a scan of the same kind (a raw copy scans differently).
/// Anything else is dropped here, closing the handle before the fresh open.
fn reuse_held(
    held: Option<HeldDrive>,
    req: &RipRequest,
    raw_copy: bool,
    sink: &UiSink,
) -> Option<(libfreemkv::DiscSession, libfreemkv::Disc, Option<KeySet>)> {
    use freemkv_engine::Sink as _;
    let mut h = held.filter(|h| h.source == req.source && h.config == req.keys && !raw_copy)?;
    if !same_disc(&mut h.drive, &h.disc) {
        sink.log(
            fe::Level::Info,
            "the disc changed since it was opened; scanning it again",
        );
        return None;
    }
    sink.log(fe::Level::Info, "reusing the drive and scan from Open");
    let mut session = libfreemkv::DiscSession::from_drive(h.drive);
    // As `fe::open_scan` does after its scan: the disc cannot leave mid-rip.
    session.lock_tray();
    Some((session, h.disc, h.keys))
}

// Whether the drive still holds the disc Open scanned: present, with the same volume id and
// capacity (`Disc::identify`, a few sectors, not a scan).
fn same_disc(drive: &mut libfreemkv::Drive, disc: &libfreemkv::Disc) -> bool {
    if drive.drive_status() != libfreemkv::DriveStatus::DiscPresent {
        return false;
    }
    matches!(libfreemkv::Disc::identify(drive),
        Ok(id) if id.volume_id == disc.volume_id && id.capacity_sectors == disc.capacity_sectors)
}

// `eject_source` over an injected open (`None` = autodetect): one open, then the eject
// through that handle's `finish`.
fn eject_source_with(
    source: &str,
    open: impl FnOnce(Option<&str>) -> Result<libfreemkv::Drive, String>,
) -> Result<String, String> {
    let session = libfreemkv::DiscSession::from_drive(open(disc_device(source).as_deref())?);
    let device = session.device_path().to_string();
    session
        .finish(libfreemkv::Finish::Eject)
        .map_err(|e| coded_error(&e))?;
    Ok(device)
}

/// The sources a drive's scan asks for host certificates: those of the rip's keys
/// ([`key_factory`]), in the same order. The scan reads them, under its own Stop.
fn cert_sources(keys: &KeyConfig) -> crate::rip_keys::Sources {
    crate::rip_keys::cert_sources(&key_params(keys))
}

// Normalize the GUI's KeyConfig into the engine's KeyParams. Preserves the
// GUI's shellexpand of keydb_path and explicit online_only toggle; empty
// keydb_path/keyserver_url maps to None (no default-location fallback).
fn key_params(keys: &KeyConfig) -> freemkv_engine::KeyParams {
    crate::plan_core::key_params(&key_settings(keys)).params()
}

/// The app's key settings as the front-end-neutral ones: the settings' keydb path (`~`
/// expanded), its key service and token, and the key-source dropdown.
pub fn key_settings(keys: &KeyConfig) -> crate::plan_core::KeySettings {
    let keydb_path = (!keys.keydb_path.trim().is_empty())
        .then(|| crate::settings::shellexpand(&keys.keydb_path));
    // Gated on the dropdown, not just on "is a URL configured": "Local keydb only" must
    // drop the online source even when a URL is saved.
    let mode = if keys.local_only {
        crate::plan_core::KeyMode::LocalOnly
    } else if keys.online_only {
        crate::plan_core::KeyMode::OnlineOnly
    } else {
        crate::plan_core::KeyMode::Both
    };
    crate::plan_core::KeySettings {
        keydb_path,
        key_url: Some(keys.keyserver_url.clone()),
        key_auth: Some(keys.keyserver_token.clone()),
        mode,
    }
}

/// The engine plan for `req` writing `dest` (an output URL), its keys by the one rule every
/// front end shares.
pub fn gui_plan(req: &RipRequest, dest: &str) -> freemkv_engine::Plan {
    let titles = if req.titles.is_empty() {
        fe::Selection::MainMovie
    } else {
        fe::Selection::Titles(req.titles.clone())
    };
    freemkv_engine::Plan {
        source: source_url(&req.source),
        dest: dest.to_string(),
        titles,
        streams: fe::StreamChoice::default(),
        raw: req.raw,
        multipass: req.multipass,
        keys: crate::plan_core::key_params(&key_settings(&req.keys)),
        force: req.force,
    }
}

// The output a request writes, as a URL: its folder for a tree or per-title files, the
// folder an image lands in for an ISO.
fn plan_dest(req: &RipRequest) -> String {
    let scheme = match out_kind(&req.format) {
        OutKind::DecryptedFolder => "dir",
        OutKind::IsoImage => "iso",
        OutKind::Demux(s) | OutKind::File(s) => s,
    };
    format!("{scheme}://{}", req.dest_dir)
}

// The app's source as a URL: a drive is `disc://…`, an image `iso://`, a folder `dir://`.
fn source_url(source: &str) -> String {
    if source.starts_with("disc://") {
        source.to_string()
    } else {
        format!("{}://{}", image_or_dir_scheme(source), source)
    }
}

/// The app's line for the plan it runs, in the run log. Exhaustive on purpose (anti-drift
/// §2): a field added to the engine's `Plan` fails to compile here until the app handles it.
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

/// The key sources a rip asks, from the user's settings (the same ones the ISO path uses).
fn key_factory(keys: &KeyConfig) -> libfreemkv::KeySourceFactory {
    crate::rip_keys::sources(&key_params(keys))
}

/// Scan a live optical drive (`disc://<device>` or bare `disc://` autodetect) with no key
/// call, then resolve the keys of the titles `ticks` picks once (KU §2.5 "GUI open"): the
/// SAME `Scanned` shape the ISO path returns, seed set included. The drive, the scan and the
/// set stay held for Start ([`HeldDrive`]). NEEDS HARDWARE to exercise.
pub fn scan_disc_with_keys(
    source: &str,
    keys: &KeyConfig,
    tok: &OpenToken,
    ticks: OpenTicks,
) -> Result<Scanned, String> {
    // An earlier Open's drive first: this open may be of the same drive.
    HOLD.release();
    let (asked, from) = lookup_begins(keys, source, &tok.halt);
    let (disc, mut session) = drive_scan(source, keys, tok)?;
    let main = open_scope(&disc, ticks);
    let scope = libfreemkv::keys::KeyScope::Titles(main.clone());
    let (set, trace) = crate::rip_keys::resolve_observed(
        &disc,
        held_source(&mut session)?,
        scope,
        &key_factory(keys),
        &tok.halt,
        &tok.progress,
    );
    let set = stopped_open(set, tok)?;
    let kept = set.as_ref().ok().cloned();
    let sc = scanned_with_keys(&disc, set, &trace, main, asked, from);
    let held = held_drive(source, session, disc, kept, keys, &tok.halt);
    hold_for_start(&HOLD, held);
    Ok(sc)
}

/// Open and scan the drive behind `source` with NO key call (`fe::open_scan_from`) under
/// the open's token (stop design v5 §4.3): the disc, and the session holding the drive.
fn drive_scan(
    source: &str,
    keys: &KeyConfig,
    tok: &OpenToken,
) -> Result<(libfreemkv::Disc, libfreemkv::DiscSession), String> {
    // The library holds `progress` busy while a source is read for a certificate (T29).
    let mut session = fe::open_scan_from(
        disc_target(source),
        cert_sources(keys),
        false,
        &tok.halt,
        &tok.progress,
    )
    .map_err(|e| drive_error(&e))?;
    let disc = session.take_disc().ok_or("scan produced no disc")?;
    Ok((disc, session))
}

// "No optical drive found" for autodetect with nothing attached; else the error itself.
fn drive_error(e: &libfreemkv::Error) -> String {
    match e {
        libfreemkv::Error::DeviceNotFound { path } if path.is_empty() => crate::strings::get_or(
            "gui.log.no_drive",
            "No optical drive found. Connect a Blu-ray/DVD drive with a disc.",
        ),
        _ => explain(e.code()),
    }
}

// `what` and the catalog explanation of a library failure: `Display` alone is the bare E-code.
fn failed_with(what: &str, e: &libfreemkv::Error) -> String {
    format!("{what}: {}", explain(e.code()))
}

// `failed_with` for a folder extraction, and the figures its two likely failures carry.
fn extraction_failed(e: &libfreemkv::Error) -> String {
    let figures = match e {
        libfreemkv::Error::DirInsufficientSpace {
            required,
            available,
        } => format!(
            " ({} needed, {} free)",
            fmt_gb(*required),
            fmt_gb(*available)
        ),
        libfreemkv::Error::DirWriteFailed { errno: Some(errno) } => {
            format!(" ({})", std::io::Error::from_raw_os_error(*errno))
        }
        _ => String::new(),
    };
    format!("{}{figures}", failed_with("Extraction failed", e))
}

/// Ask the engine whether a job can run, without executing it.
// See `scan` above: used by the integration/platform tests, dead in the bin.
#[allow(dead_code)]
pub fn preflight(path: &str, dest: &str, titles: &[usize]) -> Result<Vec<String>, String> {
    preflight_with_keys(path, dest, titles, None)
}

/// Preflight with the key set Open resolved (`seed`), making NO key request: KU §2.5, the
/// Open result "seeds the rip's `resolve`", so Open, preflight and Run resolve once. With
/// no set the engine reports the missing key; the decrypt judgment stays in the engine.
pub fn preflight_with_keys(
    path: &str,
    dest: &str,
    titles: &[usize],
    seed: Option<&libfreemkv::keys::KeyRing>,
) -> Result<Vec<String>, String> {
    // Folder OR image: a preflight that cannot open a folder reports a spurious failure
    // for a source the rip itself handles.
    let (disc, _reader) =
        fe::scan_image(&fe::ImageSource::from_path(path)).map_err(|e| coded_error(&e))?;
    Ok(preflight_disc(&disc, path, dest, titles, seed))
}

/// The open preflight of `titles`: on the scan Open kept, else on a new one of `path`.
pub fn preflight_opened(sc: &Scanned, path: &str, titles: &[usize]) -> Result<Vec<String>, String> {
    let kept = (sc.scan.as_ref()).map(|k| k.0.lock().unwrap_or_else(|e| e.into_inner()));
    match kept.as_deref() {
        Some(Some(scan)) => {
            let disc = scan.disc();
            Ok(preflight_disc(disc, path, "/tmp", titles, sc.keys.as_ref()))
        }
        _ => preflight_with_keys(path, "/tmp", titles, sc.keys.as_ref()),
    }
}

// `preflight_with_keys` over a disc already scanned from `path`.
fn preflight_disc(
    disc: &libfreemkv::Disc,
    path: &str,
    dest: &str,
    titles: &[usize],
    seed: Option<&libfreemkv::keys::KeyRing>,
) -> Vec<String> {
    let sel = if titles.is_empty() {
        fe::Selection::MainMovie
    } else {
        fe::Selection::Titles(titles.to_vec())
    };
    // Folder OR image — the scan already dispatched on it, and a preflight run
    // against `iso://<folder>` answers about a source that does not exist in
    // that form.
    let mut job =
        fe::Job::new(format!("{}://{path}", image_or_dir_scheme(path)), dest).with_selection(sel);
    job.keys = seed.cloned();
    match fe::preflight(disc, &job) {
        fe::Preflight::Ready => vec![],
        fe::Preflight::Blocked(rs) => rs.iter().map(reason_text).collect(),
    }
}

/// The key sources a request asks, from the user's settings (for a worker to carry).
pub fn key_sources(keys: &KeyConfig) -> libfreemkv::KeySourceFactory {
    key_factory(keys)
}

/// The open preflight of `titles` once the ticks changed: Open's set (`seed`) topped up for
/// them from `sources`, asking only for what it lacks, then judged. Returns the set used; a
/// failed lookup is the verdict (`Err`, with `seed` returned).
pub fn preflight_ticked(
    path: &str,
    titles: &[usize],
    seed: Option<&libfreemkv::keys::KeyRing>,
    sources: libfreemkv::KeySourceFactory,
    halt: &libfreemkv::Halt,
) -> (
    Option<libfreemkv::keys::KeyRing>,
    Result<Vec<String>, String>,
) {
    let scope = libfreemkv::keys::KeyScope::Titles(titles.to_vec());
    if titles.is_empty() || seed.is_some_and(|s| s.covers(&scope)) {
        let verdict = preflight_with_keys(path, "/tmp", titles, seed);
        return (seed.cloned(), verdict);
    }
    let o = crate::rip_keys::ImageOpen {
        scope,
        seed: seed.cloned(),
        drive_disc: None,
        halt: Some(halt.clone()),
    };
    let src = fe::ImageSource::from_path(path);
    match crate::rip_keys::open_image(&src, sources, o).0 {
        // Judged on the disc the key lookup scanned: no second scan of the image.
        Ok(opened) => {
            let verdict = preflight_disc(&opened.disc, path, "/tmp", titles, Some(&opened.keys));
            (Some(opened.keys), Ok(verdict))
        }
        // Judging with keys known not to cover the titles would blame a missing key.
        Err(e) => {
            tracing::warn!(path, code = e.code(), "open recheck: key lookup failed");
            let verdict = Err(gui_error(&e, std::path::Path::new(path)));
            (seed.cloned(), verdict)
        }
    }
}

// A preflight reason as the GUI lists it: its stable key, `=detail` when it carries one (the
// review reason of `selection-review-required`, an out-of-range index).
fn reason_text(r: &fe::Reason) -> String {
    match &r.detail {
        Some(detail) => format!("{}={detail}", r.key),
        None => r.key.clone(),
    }
}

/// Whether a title run first reads the selected content into a staging image.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum TitlePreparation {
    #[default]
    NotNeeded,
    Reading,
    Complete,
}

/// Progress snapshot handed to the UI thread. Engine-derived; never recomputed.
#[derive(Default, Clone, Copy)]
pub struct Prog {
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub speed_bps: u64,
    /// None until the engine's estimate converges.
    pub eta_secs: Option<u64>,
    pub sectors_bad: u64,
    /// The top bar: the title being processed, 0 → 100% and back to 0 for the next title
    /// (MakeMKV's "current" bar). During a multi-pass run's staging read that is the
    /// title's share of the read; outside any title (a patch pass, a whole-disc copy) it
    /// is the current pass.
    pub title_pct: f64,
    /// When the top bar's title, or the run's read, began.
    pub title_started: Option<std::time::Instant>,
    /// The bottom bar: the whole job over every selected title, weighted by bytes, never
    /// decreasing (MakeMKV's "total" bar). `None` when the run planned no titles;
    /// `Some(0.0)` while a planned size is unknown.
    pub batch_pct: Option<f64>,
    /// Remaining seconds for the whole batch on the bottom bar (#111). `None` until an
    /// estimate exists or when a planned title size is unknown.
    pub batch_eta_secs: Option<u64>,
    pub preparation: TitlePreparation,
    /// The top bar's title as `(position, count)` among the planned titles, 1-based: the
    /// title being read during a staging read, the title being written during a mux.
    /// `None` outside a title, or while a staging read cannot be split by title.
    pub position: Option<(usize, usize)>,
}

/// The two bars' bookkeeping, updated in the worker's event order so the UI never
/// samples a title boundary half-way.
///
/// Top bar: the title being processed, 0 → 100%, reset at each title. Bottom bar: the
/// whole job, every title weighted by its bytes. A single-pass run processes each title
/// once, so 1 of 3 equal titles is 33%. A multi-pass run processes each title's bytes
/// twice, first reading them all off the disc into the staging image and then muxing each
/// title from it; the read is [`READ_SHARE_PCT`] of the job and the mux the rest.
#[derive(Default)]
struct Bars {
    /// `(title index, size_bytes)` of each title the run muxes; empty when unplanned.
    sizes: Vec<(usize, u64)>,
    /// The read that precedes the titles, when the run has one.
    read: Option<ReadPass>,
    /// Sizes of the titles the run has moved past, whatever their outcome.
    passed: u64,
    /// The title being muxed: index, size, and its fraction done (never decreasing).
    current: Option<(usize, u64, f64)>,
    /// Observed mux throughput (bytes/s), kept across title boundaries for batch ETA.
    mux_bps: Option<f64>,
    /// How long the whole staging read takes, estimated while the engine's own estimate is
    /// still fine-grained: the conversion's time follows from it.
    read_secs: Option<f64>,
}

/// A multi-pass run's staging read, as a percentage of the bottom bar (#103, #111); the
/// muxes share the rest. Reading off the disc is almost all of the wait, while local
/// muxing finishes quickly: at 94%, a 3-episode rip gives 2% per episode to conversion.
const READ_SHARE_PCT: f64 = 94.0;

/// The pre-title read, measured by its first pass; later passes leave it complete.
#[derive(Default)]
struct ReadPass {
    pass: Option<String>,
    done: u64,
    total: u64,
    over: bool,
    /// A later pass (a patch pass) has begun: the first pass's read is all done.
    later: bool,
}

/// Where a staging read is, seen as the title being read (#103).
struct ReadSlice {
    /// The planned title's position in the plan.
    slot: usize,
    /// How much of that title's share of the read is done, 0..=1.
    frac: f64,
    /// That title's remaining share over the whole read's remaining bytes, 0..=1.
    share_left: f64,
}

impl Bars {
    fn size_of(&self, idx: usize) -> u64 {
        self.sizes
            .iter()
            .find(|&&(i, _)| i == idx)
            .map_or(0, |&(_, s)| s)
    }

    fn planned(&self) -> u64 {
        self.sizes.iter().map(|&(_, s)| s).sum()
    }

    // #103: the staging read covers every title before any mux; its bytes map onto the
    // planned titles in order, by size, so the top bar follows one title at a time. `None`
    // outside that first pass, or while a size or the read's total is unknown.
    fn read_slice(&self) -> Option<ReadSlice> {
        let r = self
            .read
            .as_ref()
            .filter(|r| !r.over && !r.later && r.total > 0)?;
        if self.current.is_some() || self.sizes.iter().any(|&(_, s)| s == 0) {
            return None;
        }
        let planned = self.planned() as f64;
        let at = r.done.min(r.total) as f64 * planned / r.total as f64;
        let mut start = 0.0;
        for (slot, &(_, size)) in self.sizes.iter().enumerate() {
            let size = size as f64;
            let end = start + size;
            if at < end || slot + 1 == self.sizes.len() {
                let read_left = planned - at;
                return Some(ReadSlice {
                    slot,
                    frac: ((at - start) / size).clamp(0.0, 1.0),
                    share_left: if read_left > 0.0 {
                        ((end - at) / read_left).clamp(0.0, 1.0)
                    } else {
                        0.0
                    },
                });
            }
            start = end;
        }
        None
    }

    // How much of the staging read is done, 0..=1, whatever navigation data rides along
    // with the titles; `None` for a run without one.
    fn read_frac(&self) -> Option<f64> {
        let r = self.read.as_ref()?;
        Some(if r.over || r.later {
            1.0
        } else if r.total == 0 {
            0.0
        } else {
            r.done.min(r.total) as f64 / r.total as f64
        })
    }

    // The top bar's title among the planned ones, 1-based: see [`Prog::position`].
    fn position(&self) -> Option<(usize, usize)> {
        let slot = match self.current {
            Some((idx, _, _)) => self.sizes.iter().position(|&(i, _)| i == idx)?,
            None => self.read_slice()?.slot,
        };
        Some((slot + 1, self.sizes.len()))
    }

    fn tick(&mut self, p: &fe::Progress) {
        if let Some((_, _, frac)) = &mut self.current {
            if p.bytes_total > 0 {
                let f = (p.bytes_done as f64 / p.bytes_total as f64).min(1.0);
                *frac = frac.max(f);
            }
            return;
        }
        let Some(r) = self.read.as_mut().filter(|r| !r.over) else {
            return;
        };
        match &r.pass {
            None => {
                r.pass = Some(p.pass.to_string());
                r.total = p.bytes_total;
                r.done = p.bytes_done.min(r.total);
            }
            Some(k) if **k == *p.pass => {
                if r.total == 0 {
                    r.total = p.bytes_total;
                }
                r.done = r.done.max(p.bytes_done.min(r.total));
            }
            Some(_) => {
                r.done = r.total;
                r.later = true;
            }
        }
    }

    fn end_read(&mut self) {
        if let Some(r) = &mut self.read {
            r.done = r.total;
            r.over = true;
        }
    }

    // The bottom bar's percent: `None` unplanned, `Some(0.0)` while a size is unknown.
    fn batch_pct(&self) -> Option<f64> {
        if self.sizes.is_empty() {
            return None;
        }
        if self.sizes.iter().any(|&(_, s)| s == 0) {
            return Some(0.0);
        }
        let current = self.current.map_or(0.0, |(_, size, f)| size as f64 * f);
        let muxed = (self.passed as f64 + current) / self.planned() as f64;
        let pct = match self.read_frac() {
            Some(read) => read * READ_SHARE_PCT + muxed * (100.0 - READ_SHARE_PCT),
            None => muxed * 100.0,
        };
        Some(pct.min(100.0))
    }

    // Whole-batch ETA while no engine tick is active (title boundaries, end of run).
    fn idle_batch_eta(&self) -> Option<u64> {
        if self.sizes.is_empty() || self.sizes.iter().any(|&(_, s)| s == 0) {
            return None;
        }
        let rem = self.planned().saturating_sub(self.passed) as f64;
        if rem <= 0.0 {
            return None;
        }
        let rate = self.mux_bps.filter(|r| r.is_finite() && *r > 0.0)?;
        let secs = rem / rate;
        (secs.is_finite() && secs >= 0.0).then_some(secs.round() as u64)
    }

    // What a staging read leaves of the batch: the engine's ETA for the read, plus the
    // conversion, which takes the read's time in the proportion the bar gives them.
    fn read_batch_eta(&mut self, eta: u64) -> u64 {
        let left = 1.0 - self.read_frac().unwrap_or(1.0);
        // Near the end a whole-second estimate says little about the whole read.
        if eta >= 5 && left >= 0.05 {
            self.read_secs = Some(eta as f64 / left);
        }
        let read = self.read_secs.unwrap_or(0.0);
        (eta as f64 + read * (100.0 - READ_SHARE_PCT) / READ_SHARE_PCT).round() as u64
    }

    // Whole-batch remaining seconds for the bottom bar (#111): the staging read's and the
    // conversion's, or the current title's ETA plus later titles at mux speed.
    fn batch_eta_secs(&mut self, p: &fe::Progress) -> Option<u64> {
        if self.sizes.is_empty() || self.sizes.iter().any(|&(_, s)| s == 0) {
            return None;
        }
        if self.read_slice().is_some() {
            return p.eta_secs.map(|eta| self.read_batch_eta(eta));
        }
        if self.read.as_ref().is_some_and(|r| !r.over) {
            return None;
        }
        let Some((_, size, frac)) = self.current else {
            return self.idle_batch_eta();
        };
        let after = self
            .planned()
            .saturating_sub(self.passed)
            .saturating_sub(size) as f64;
        if after == 0.0 {
            return p.eta_secs;
        }
        let cur_rem = size as f64 * (1.0 - frac);
        // Avoid integer-rounding spikes as cur_rem -> 0 by caching stable mux rate.
        let rate = match p.eta_secs {
            Some(eta) if eta >= 5 && (1.0 - frac) >= 0.05 && cur_rem > 0.0 => {
                let r = cur_rem / eta as f64;
                self.mux_bps = Some(r);
                Some(r)
            }
            Some(eta) => self
                .mux_bps
                .or_else(|| (p.speed_bps > 0).then_some(p.speed_bps as f64))
                .or_else(|| {
                    (eta > 0 && (1.0 - frac) >= 0.05 && cur_rem > 0.0)
                        .then_some(cur_rem / eta as f64)
                }),
            None => self
                .mux_bps
                .or_else(|| (p.speed_bps > 0).then_some(p.speed_bps as f64)),
        }?;
        if !rate.is_finite() || rate <= 0.0 {
            return None;
        }
        let cur_secs = p.eta_secs.map_or(cur_rem / rate, |e| e as f64);
        let total = cur_secs + after / rate;
        (total.is_finite() && total >= 0.0).then_some(total.round() as u64)
    }

    fn publish(&self, prog: &mut Prog) {
        prog.preparation = match &self.read {
            None => TitlePreparation::NotNeeded,
            Some(r) if r.over => TitlePreparation::Complete,
            Some(_) => TitlePreparation::Reading,
        };
        prog.position = self.position();
        let planned = self.planned();
        let slice = self.read_slice();
        prog.title_pct = match self.current {
            Some((_, _, f)) => f * 100.0,
            // The staging read's first pass, as the title it is reading (#103).
            None if slice.is_some() => slice.map_or(0.0, |s| s.frac * 100.0),
            // A patch pass, or a read with no known sizes: its own visible pass.
            None if self.read.as_ref().is_some_and(|r| !r.over) && prog.bytes_total > 0 => {
                (prog.bytes_done as f64 / prog.bytes_total as f64 * 100.0).min(100.0)
            }
            // Between titles the last engine sample is a stale 100%; keep it out of the
            // per-title bar. All-unknown sizes (0) say nothing about completion.
            None if planned > 0 && self.passed < planned => 0.0,
            None if planned > 0 => 100.0,
            None if prog.bytes_total > 0 => {
                (prog.bytes_done as f64 / prog.bytes_total as f64 * 100.0).min(100.0)
            }
            None => 0.0,
        };
        prog.batch_pct = match (self.batch_pct(), prog.batch_pct) {
            (Some(now), Some(was)) => Some(now.max(was)),
            (now, _) => now,
        };
    }
}

/// What a finished run actually was.
///
/// The GUI used to decide this by substring-matching the engine's English
/// summary (`starts_with("Cancelled")`, `contains("failed")`). Three separate
/// messages already defeated it — an undecryptable disc and both
/// abort-for-loss paths all rendered as SUCCESS — and any reworded message
/// would have defeated it again. The verdict is now carried, not parsed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RunOutcome {
    /// The run produced what it set out to produce.
    #[default]
    Completed,
    /// The user stopped it. Resumable, not a failure.
    Cancelled,
    /// It did not produce the deliverable — no key, a hard title failure, or
    /// recovery aborted because the loss exceeded tolerance.
    Failed,
}

/// Shared state a running rip publishes to the UI.
#[derive(Default)]
pub struct RunState {
    pub prog: Mutex<Prog>,
    pub lines: Mutex<Vec<String>>,
    pub output_target: Mutex<Option<String>>,
    pub cancel: AtomicBool,
    pub finished: AtomicBool,
    /// Titles fully written so far — drives the overall bar.
    pub titles_done: std::sync::atomic::AtomicUsize,
    pub summary: Mutex<String>,
    /// The typed verdict for [`Self::summary`]. Written in the same place the
    /// summary is, so the two can never disagree.
    pub outcome: Mutex<RunOutcome>,
    /// The run refused E7034: only the disc's Volume ID can finish the key (KU §4.2), so
    /// the shell's next Start is the insert-the-disc Retry.
    pub needs_disc: AtomicBool,
    /// The run's own key lookup ended in a final "no key": an unchanged Start repeats it.
    pub refusal: Mutex<Option<KeyRefusal>>,
    /// The outputs that were there when the run was named and that it may replace: names of
    /// the disc's own, with "Overwrite existing files" on.
    replaces: Mutex<std::collections::HashSet<String>>,
    /// Lock order: `bars`, then `prog`.
    bars: Mutex<Bars>,
}

impl RunState {
    // Applies `f` to the bars and republishes them into `prog`, in one critical section.
    fn with_bars(&self, f: impl FnOnce(&mut Bars, &mut Prog)) {
        let mut bars = self.bars.lock().unwrap_or_else(|e| e.into_inner());
        let mut prog = self.prog.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut bars, &mut prog);
        bars.publish(&mut prog);
    }

    /// Plans the bottom bar over the titles the run muxes, as `(index, size_bytes)` from
    /// the engine's scan. The first plan of a run stands.
    pub fn plan_titles(&self, sizes: Vec<(usize, u64)>) {
        self.with_bars(|b, _| {
            if b.sizes.is_empty() {
                b.sizes = sizes;
            }
        });
    }

    /// The run reads the planned titles in one pass set before muxing them: the
    /// bottom bar counts that read's bytes too.
    pub fn begin_read(&self) {
        self.with_bars(|b, p| {
            b.read = Some(ReadPass::default());
            p.title_started = Some(std::time::Instant::now());
        });
    }

    /// Title `idx` starts: the top bar restarts at 0 for it.
    pub fn title_start(&self, idx: usize) {
        self.with_bars(|b, p| {
            if b.current.is_some_and(|(i, _, _)| i == idx) {
                return;
            }
            b.end_read();
            b.current = Some((idx, b.size_of(idx), 0.0));
            p.bytes_done = 0;
            p.bytes_total = 0;
            p.eta_secs = None;
            p.batch_eta_secs = b.idle_batch_eta();
            p.title_started = Some(std::time::Instant::now());
        });
    }

    /// Title `idx` is over, whatever its outcome: the bottom bar counts all of it.
    pub fn title_end(&self, idx: usize) {
        self.with_bars(|b, p| {
            if let Some((i, size, _)) = b.current
                && i == idx
            {
                b.passed += size;
                b.current = None;
                p.batch_eta_secs = b.idle_batch_eta();
            }
        });
    }

    /// One engine progress tick, as the run's sink receives it.
    pub fn progress(&self, p: &fe::Progress) {
        self.with_bars(|b, prog| {
            prog.bytes_done = p.bytes_done;
            prog.bytes_total = p.bytes_total;
            prog.speed_bps = p.speed_bps;
            prog.eta_secs = p.eta_secs;
            prog.sectors_bad = p.sectors_bad;
            let was = b.read_slice().map(|s| s.slot);
            b.tick(p);
            prog.batch_eta_secs = b.batch_eta_secs(p);
            // A staging read shown per title (#103): the top bar's clock restarts with each
            // title, and its ETA is that title's part of the engine's whole-read estimate.
            if let Some(s) = b.read_slice() {
                if was.is_some_and(|w| w != s.slot) {
                    prog.title_started = Some(std::time::Instant::now());
                }
                prog.eta_secs = p
                    .eta_secs
                    .map(|eta| (eta as f64 * s.share_left).round() as u64);
            }
        });
    }

    /// The run's verdict, recovering from a poisoned lock rather than
    /// defaulting.
    ///
    /// A poisoned mutex still holds the last value written to it; recovering
    /// and reading it preserves that value instead of silently reporting
    /// `RunOutcome::Completed` after a worker panic. The same poison-recovery
    /// is applied to every `lines` lock in the crate.
    pub fn outcome_now(&self) -> RunOutcome {
        *self.outcome.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The run's summary line, recovering from a poisoned lock for the same
    /// reason as [`Self::outcome_now`]: `unwrap_or_default()` here renders an
    /// EMPTY result line, discarding what the worker had already written.
    pub fn summary_now(&self) -> String {
        self.summary
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// How long a quit waits for a cancelled rip to put its output down.
///
/// A cancel is observed at the worker's next frame/sector boundary, which on a
/// healthy rip is milliseconds; the cap is what keeps a wedged drive (a read
/// inside an uninterruptible SCSI timeout) from turning "quit" into "hang".
/// Expiring is no worse than the behaviour this replaces — the process leaves
/// anyway — so the only thing the bound can cost is the wait it was going to
/// lose regardless.
pub const QUIT_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// Wait (up to `grace`) for a cancelled worker to finish. `true` if it did.
///
/// Polls `finished` rather than joining the thread — the worker publishes
/// state through `RunState` and nothing hands the UI a `JoinHandle`.
/// `finished` is set only after the worker's drop guard has closed and
/// finalized the output file, so this is exactly the "output is on disk and
/// closed" edge callers need. Safe to call from the main thread: the worker
/// touches only atomics/mutexes on `RunState` and never calls back into the UI.
pub fn await_worker_exit(run: &RunState, grace: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + grace;
    loop {
        if run.finished.load(Ordering::SeqCst) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        // Short enough that a normal cancel is imperceptible, long enough not
        // to spin a core while a drive finishes a read.
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

struct UiSink(Arc<RunState>);

/// `(index, size_bytes)` of each of `indices` on `disc`, for [`RunState::plan_titles`].
fn title_sizes(disc: &libfreemkv::Disc, indices: &[usize]) -> Vec<(usize, u64)> {
    indices
        .iter()
        .map(|&i| (i, disc.titles.get(i).map_or(0, |t| t.size_bytes)))
        .collect()
}

/// One title of a front-end title loop, for the bars: started on creation, over on drop.
struct TitleBars<'a>(&'a RunState, usize);

impl<'a> TitleBars<'a> {
    fn start(state: &'a RunState, idx: usize) -> Self {
        state.title_start(idx);
        Self(state, idx)
    }
}

impl Drop for TitleBars<'_> {
    fn drop(&mut self) {
        self.0.title_end(self.1);
    }
}

// The GUI core's ONLY `Sink`; both methods recover a poisoned lock rather than skip the write —
// a poisoned `lines` mutex means a worker panicked, exactly when the log matters most.
impl fe::Sink for UiSink {
    fn log(&self, _level: fe::Level, msg: &str) {
        self.0
            .lines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(msg.to_string());
    }
    fn progress(&self, p: &fe::Progress) {
        self.0.progress(p);
    }
    fn should_cancel(&self) -> bool {
        self.0.cancel.load(Ordering::Relaxed)
    }
    // G4/D4: the pre-mux note at the output opening, the hook the CLI prints it from.
    fn event(&self, e: &fe::Event<'_>) {
        match e {
            fe::Event::OutputOpened { dest, title, .. } => {
                let note = crate::lossy::excluded_lines(dest, title);
                self.0
                    .lines
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .extend(note);
            }
            fe::Event::TitleStart { idx, .. } => self.0.title_start(*idx),
            fe::Event::TitleDone { idx, .. } => self.0.title_end(*idx),
            _ => {}
        }
    }
}

// Describe the disc's key state from the resolved set (KU §11.6: "The key count in `info`
// and the GUI comes from the resolved set"), never from keys banked on the disc.
pub(crate) fn key_summary(
    disc: &libfreemkv::Disc,
    set: Option<&libfreemkv::keys::KeyRing>,
) -> String {
    if !disc.encrypted {
        return "unencrypted".into();
    }
    if disc.css.is_some() {
        return "CSS (DVD)".into();
    }
    match set.filter(|s| s.is_aacs() && s.is_for(&disc.media_id())) {
        Some(s) => match s.status().origin {
            Some(w) => format!("unlocked via {w}"),
            None => "unlocked".into(),
        },
        None => "locked — no key yet".into(),
    }
}

// Map a recovery sweep's terminal flags to the run's result before the ISO
// is muxed, or None to proceed. Twin of the CLI's pipe::copy_verdict:
// aborted_for_loss returns Err — Ok here once hid a loss as a completed rip.
fn recovery_terminal_result(
    halted: bool,
    aborted_for_loss: bool,
    want_iso: bool,
    iso_path: &str,
) -> Option<Result<String, String>> {
    if halted {
        Some(Ok(if want_iso {
            format!("Cancelled — partial ISO kept: {iso_path}")
        } else {
            format!("Cancelled — nothing muxed; partial ISO kept: {iso_path}")
        }))
    } else if aborted_for_loss {
        Some(Err(if want_iso {
            format!("Recovery aborted — too much unreadable data; partial ISO kept: {iso_path}")
        } else {
            format!(
                "Recovery aborted — too much unreadable data to mux a complete title \
                 (raise the lost-seconds tolerance to accept it, or re-run recovery). \
                 Partial ISO kept: {iso_path}"
            )
        }))
    } else {
        None
    }
}

/// Turn a library error code into something a person can act on.
///
/// Routes through the catalog (`error.E<code>`) so failures are localized in
/// all 29 locales instead of hard-coded English. Codes whose catalog string
/// needs runtime data unavailable here show without it (`error_message` drops the
/// placeholder); E7022, which names the disc by hash, uses `error.E7018` instead.
/// A code with no catalog string keeps its number for a bug report, via a
/// localizable wrapper.
pub fn explain(code: u16) -> String {
    // E8005 keeps its own text: a keydb that cannot be read is not a disc
    // without a key.
    let key_code = match code {
        7022 => 7018,
        c => c,
    };
    let msg = crate::strings::error_message(u32::from(key_code));
    if msg != format!("error.E{key_code}") && !msg.contains('{') {
        return msg;
    }
    // No catalog string (or one that still needs an argument): keep the ORIGINAL
    // code visible for a bug report, inside a localizable wrapper rather than
    // reintroducing hard-coded English.
    crate::strings::fmt_or(
        "error.mux_failed_generic",
        "Mux failed (E{code}).",
        &[("code", &code.to_string())],
    )
}

// Why the destination refused a write; `snap`: this is the Snap package, whose sandbox may be
// the cause.
fn permission_text(snap: bool) -> String {
    let text = "No permission to write to the destination folder.";
    match snap {
        true => format!("{text} {}", crate::platform::snap::REMOVABLE_HINT),
        false => text.to_string(),
    }
}

// Explain why a title died, from RipOutcome::Failed's two-part cause. A
// typed library failure has a code and `explain` handles it; a genuine OS
// error has no E<code> (code: None) and keeps its meaning in `kind`.
fn describe_failure(code: Option<u16>, kind: std::io::ErrorKind) -> String {
    if let Some(c) = code {
        return explain(c);
    }
    match kind {
        std::io::ErrorKind::StorageFull => {
            "The destination drive is full. Free some space and run it again.".to_string()
        }
        std::io::ErrorKind::PermissionDenied => permission_text(crate::platform::snap::inside()),
        std::io::ErrorKind::NotFound => "The destination folder is no longer there.".to_string(),
        k => format!("Write failed ({k:?})."),
    }
}

/// Render a finished title loop as the run summary.
///
/// `Err` is not decoration: only [`fe::RipOutcome::Ok`] and a cancel are
/// successes, so `NoKey` and `Failed` must return `Err` even after some
/// titles already wrote — otherwise a rip the engine stopped mid-way reports
/// as if it worked. Pure so the mapping is testable without a disc; both
/// title-loop call sites (staged-ISO and single-pass) share it so they
/// cannot drift apart.
pub fn summarize_outcome(
    outcome: &fe::RipOutcome,
    written: usize,
    partial: usize,
    total: usize,
    dest_dir: &str,
) -> Result<String, String> {
    // Never report "Nothing was written" while a partial file is on disk.
    let with_partial = |lead: String| {
        if partial > 0 {
            format!(
                "{lead} — {partial} partial {} kept in {dest_dir}",
                plural(partial, "file", "files")
            )
        } else {
            lead
        }
    };
    // A failure after N good titles has to keep the N; the user needs to know
    // what survived as well as what stopped it.
    let so_far = || {
        if written > 0 {
            format!(
                "{written} of {total} {} written to {dest_dir}, then ",
                plural(total, "title", "titles")
            )
        } else {
            String::new()
        }
    };
    match outcome {
        fe::RipOutcome::Halted => Ok(with_partial(format!(
            "Cancelled — {written} of {total} {} completed",
            plural(total, "title", "titles")
        ))),
        fe::RipOutcome::NoKey => Err(with_partial(format!(
            "{}the disc has no decryption key — every remaining title would \
             fail the same way. Check the keydb or online key service in Settings.",
            so_far()
        ))),
        fe::RipOutcome::Failed {
            title_index,
            code,
            kind,
            ..
        } => Err(with_partial(format!(
            "{}title {} failed: {}",
            so_far(),
            title_index + 1,
            describe_failure(*code, *kind)
        ))),
        fe::RipOutcome::Ok { .. } if written == 0 && partial > 0 => {
            Ok(with_partial("Cancelled".to_string()))
        }
        fe::RipOutcome::Ok { .. } if written == 0 => Ok("Nothing was written".to_string()),
        fe::RipOutcome::Ok { .. } => Ok(with_partial(format!(
            "{written} {} written to {dest_dir}",
            plural(written, "title", "titles")
        ))),
    }
}

/// Render a finished single-file/container mux (`run_stream`'s `mkv://` /
/// `m2ts://` / `mp4://` source path) as the run summary.
///
/// Grades on `outcome.completed` (Cancel mid-conversion must not read as
/// success) and on [`crate::lossy::is_lossy`] for a lossy-but-complete mux.
/// The excluded/lossy header is appended, not substituted: the file IS
/// written, it is simply not everything the user asked for. Pure so the
/// mapping is unit-testable without driving a real mux.
pub fn summarize_stream(outcome: &libfreemkv::MuxOutcome, target: &str, dest_dir: &str) -> String {
    if !outcome.completed {
        return format!("Cancelled — partial output kept: {target}");
    }
    if !crate::lossy::is_lossy(outcome) {
        return format!("Written to {dest_dir}");
    }
    let n = outcome.undelivered_streams.len();
    if n > 0 {
        format!(
            "Written to {dest_dir} — {}",
            // Container-agnostic wording (like the CLI's `lossy_lines`): an
            // undelivered stream isn't mp4-specific, so `mp4.excluded_header`'s
            // "in an MP4" phrasing is wrong for mkv/m2ts. English until catalog.
            crate::lossy::undelivered_header(n)
        )
    } else {
        // Bytes lost inside the tracks: no stream is missing, so the
        // excluded-tracks wording would be wrong. Name the loss itself.
        let lines = crate::lossy::lossy_lines(outcome, target);
        if lines.is_empty() {
            // `is_lossy` was true but produced no describable line — append
            // nothing rather than leaving a dangling " —" on the message.
            format!("Written to {dest_dir}")
        } else {
            format!("Written to {dest_dir} — {}", lines.join(" "))
        }
    }
}

/// The lines a GUI run must add when a completed mux did not deliver
/// everything — the front-end twin of the CLI's `pipe::print_lossy_outcome`,
/// sharing the same renderer ([`crate::lossy::lossy_lines`]).
///
/// A warning on a still-successful rip, not a failure: the file is
/// finalised, structurally valid and playable. Returns a `Vec` rather than
/// pushing, so the formatting is testable without a `RipState`.
pub fn lossy_lines(outcome: &libfreemkv::MuxOutcome, target: &str) -> Vec<String> {
    crate::lossy::lossy_lines(outcome, target)
}

/// Render a finished image decrypt (`iso://` -> `iso://`, drive-free) as the
/// run summary — sibling of [`summarize_stream`] and [`summarize_extract`].
///
/// Branches on `halted` first, then on `complete` — never a re-derivation of
/// either (see [`fe::CopyResult`]'s doc). `complete` means "nothing pending
/// AND nothing lost AND not interrupted"; both shortfalls are named in the
/// message when it is false. The partial image is kept in every case.
pub fn summarize_image_decrypt(
    result: &fe::CopyResult,
    dest: &std::path::Path,
    names: Option<&DecryptedNames>,
) -> String {
    with_names_note(image_decrypt_line(result, dest), names, true)
}

fn image_decrypt_line(result: &fe::CopyResult, dest: &std::path::Path) -> String {
    let gib = result.bytes_good as f64 / 1_073_741_824.0;
    let mib = |b: u64| b as f64 / 1_048_576.0;
    if result.halted {
        return format!(
            "Cancelled — partial image kept: {} ({:.2} GiB recovered)",
            dest.display(),
            gib
        );
    }
    if result.complete {
        return format!(
            "Decrypted image written: {} ({:.2} GiB)",
            dest.display(),
            gib
        );
    }
    let mut shortfall: Vec<String> = Vec::new();
    if result.bytes_unreadable > 0 {
        shortfall.push(format!(
            "{:.1} MiB unreadable",
            mib(result.bytes_unreadable)
        ));
    }
    if result.bytes_pending > 0 {
        shortfall.push(format!("{:.1} MiB not read", mib(result.bytes_pending)));
    }
    // `complete` was false with neither byte count set — the flag is the
    // authority, so say the image is incomplete rather than print a clean
    // success line we cannot justify.
    if shortfall.is_empty() {
        shortfall.push("incomplete".to_string());
    }
    format!(
        "Decrypted image written: {} ({:.2} GiB, {})",
        dest.display(),
        gib,
        shortfall.join(", ")
    )
}

/// Render a finished decrypted-folder extraction (`run_extract_folder`) as
/// the run summary — the `dir://` analogue of `summarize_outcome`.
///
/// Grades on `res.halted`, the same signal `pipe.rs`'s `extract_succeeded`
/// gates the CLI's exit code on for this `libfreemkv::ExtractResult`, so a
/// Cancel mid-extraction cannot read as a complete write. Pure so the
/// mapping is unit-testable without a real disc/extraction.
pub fn summarize_extract(res: &libfreemkv::ExtractResult, dest: &std::path::Path) -> String {
    with_names_note(extract_line(res, dest), res.names.as_ref(), false)
}

// A kept `AACS` folder goes on its own line under the summary (shared renderer).
fn with_names_note(mut summary: String, names: Option<&DecryptedNames>, iso: bool) -> String {
    if let Some(note) = crate::disc_copy_verdict::names_note(names, iso) {
        summary.push('\n');
        summary.push_str(&note);
    }
    summary
}

fn extract_line(res: &libfreemkv::ExtractResult, dest: &std::path::Path) -> String {
    let n = res.files.len();
    if res.halted {
        format!(
            "Cancelled — {n} {} extracted to {} before stopping",
            plural(n, "file", "files"),
            dest.display()
        )
    } else if res.bytes_unreadable > 0 {
        format!(
            "Decrypted file tree written to {} — {} {}, {:.1} MiB unreadable",
            dest.display(),
            n,
            plural(n, "file", "files"),
            res.bytes_unreadable as f64 / 1_048_576.0
        )
    } else {
        format!(
            "Decrypted file tree written to {} — {} {}",
            dest.display(),
            n,
            plural(n, "file", "files")
        )
    }
}

/// A rip's up-front AACS key set (KU §2.1), held in memory only.
pub type KeySet = libfreemkv::keys::KeyRing;

/// Key configuration taken from the user's settings.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct KeyConfig {
    pub keydb_path: String,
    pub keyserver_url: String,
    pub keyserver_token: String,
    pub online_only: bool,
    /// The user chose "Local keydb only": the online key service must NOT be
    /// consulted even when a URL is configured.
    ///
    /// Without this, `key_params` derived the online source purely from "is the
    /// URL non-empty", so "Local keydb only" and "keydb, then online" produced
    /// identical key sources — a user who configured a key service and then
    /// switched to local-only for privacy still had disc ciphertext POSTed to
    /// that service on every keydb miss, and the key strip could even report
    /// the disc as unlocked via "online".
    pub local_only: bool,
}

// As `Settings` prints them: without the key service's URL and token.
impl std::fmt::Debug for KeyConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let token = crate::plan_core::redacted(Some(&self.keyserver_token));
        f.debug_struct("KeyConfig")
            .field("keydb_path", &self.keydb_path)
            .field(
                "keyserver_url",
                &crate::plan_core::redacted(Some(&self.keyserver_url)),
            )
            .field("keyserver_token", &token)
            .field("online_only", &self.online_only)
            .field("local_only", &self.local_only)
            .finish()
    }
}

impl KeyConfig {
    pub fn from_settings(s: &crate::settings::Settings) -> Self {
        // `key_source` is one of "Local keydb only" / "Online key service only"
        // / "keydb, then online". All three must be represented: matching only
        // the Online arm silently collapses the other two.
        KeyConfig {
            keydb_path: s.keydb_path.clone(),
            keyserver_url: s.keyserver_url.clone(),
            keyserver_token: s.keyserver_token.clone(),
            online_only: s.key_source.starts_with("Online"),
            local_only: s.key_source.starts_with("Local"),
        }
    }
}

/// Whether a request carries a per-title stream breakdown at all.
///
/// One representation used to carry two meanings: a title's absence in a
/// bare `Vec<(usize, Vec<u16>, Vec<u16>)>` meant either "no per-title data,
/// use the `audio_pids`/`sub_pids` union" or "the user emptied this title" —
/// and the union won both, handing an emptied title its sibling's tracks.
/// Splitting the two into variants makes the ambiguity unrepresentable: a
/// caller with no breakdown says so, one with a breakdown is believed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum TitleStreams {
    /// No per-title breakdown exists — the CLI's shape, and a container source.
    /// Every title gets the union in `audio_pids`/`sub_pids`, which is what
    /// every caller did before the breakdown existed.
    #[default]
    Unspecified,
    /// The user's ticks, per CANONICAL title index. Authoritative: an entry
    /// with empty PID lists means the user kept NOTHING of that class under
    /// that title, and is honoured as such.
    ///
    /// The GUI emits an entry for every title that has selectable stream rows,
    /// ticked or not (see `ui::Tree::ticked_streams_by_title`), so a title
    /// missing from this list has no selectable streams to describe — a
    /// video-only title — and falls back to the union, which cannot narrow
    /// anything it does not have.
    PerTitle(Vec<(usize, Vec<u16>, Vec<u16>)>),
}

impl TitleStreams {
    /// This title's own ticked `(audio, subtitle)` PIDs, or `None` when the
    /// request says nothing about it and the union must be used.
    pub fn for_title(&self, title: Option<usize>) -> Option<(&[u16], &[u16])> {
        let (Self::PerTitle(per), Some(t)) = (self, title) else {
            return None;
        };
        per.iter()
            .find(|(ti, _, _)| *ti == t)
            .map(|(_, a, s)| (a.as_slice(), s.as_slice()))
    }
}

/// Which titles the user ticked, as canonical indices.
#[derive(Clone)]
pub struct RipRequest {
    pub source: String,
    pub dest_dir: String,
    pub titles: Vec<usize>,
    /// What the numbers in `titles` referred to on the scan they were picked
    /// against, indexed by CANONICAL title index (not by selection position —
    /// that is the shape `picked_ids` already uses, and it needs no length
    /// invariant to be right).
    ///
    /// Empty means "nothing was captured", which leaves every check that reads
    /// it inert and the behaviour exactly as it was: a caller that never saw a
    /// scan (the headless harness in `main.rs`) has nothing to promise.
    pub title_ids: Vec<TitleIdentity>,
    pub format: String,
    /// PIDs of the ticked audio tracks. Empty = keep every audio track.
    pub audio_pids: Vec<u16>,
    /// PIDs of the ticked subtitle tracks. Empty = keep every subtitle track.
    pub sub_pids: Vec<u16>,
    /// The ticked PIDs of each title, keyed by CANONICAL title index.
    ///
    /// `audio_pids`/`sub_pids` are the UNION across every title, and applying
    /// that union to each title in turn wrote a track the user had unticked
    /// whenever a sibling title shared its PID — which Blu-ray playlists of one
    /// feature routinely do. [`TitleStreams::Unspecified`] is the caller saying
    /// it has no breakdown, and only then is the union used; see that type for
    /// why "no data" and "an empty selection" cannot share a representation.
    pub title_pids: TitleStreams,
    /// True when the user actually made a per-track choice; distinguishes
    /// "keep everything" from "keep nothing".
    pub explicit_streams: bool,
    /// Ciphertext passthrough — the CLI's `--raw`. ISO output only.
    pub raw: bool,
    /// Settings' "Overwrite existing files": what the disc itself names (its label, a
    /// container's stem) replaces what is there instead of taking a number.
    /// A file named after a title or an episode, or by the library after a playlist (a track),
    /// may be another disc's: never replaced, but for tracks in a folder named after this disc.
    pub force: bool,
    /// Output filename template (the `filename_template` setting). `{title}` is
    /// the disc/volume label, `{n}` the title number. Empty or placeholder-free
    /// falls back to `<label>_t<n>`.
    pub filename_template: String,
    /// What names (and, opted in, places) each title's file, a film's as much as a series':
    /// the disc details, the TMDB match and the episode roster. `None`: every title takes
    /// the filename template with the disc label. The scan's title identities are verified
    /// again before the roster's ordinal numbers are used.
    pub tv_naming: Option<TvNamingRequest>,
    /// AACS decrypt thread count (the `decrypt_threads` setting). `0` = auto
    /// (the library sizes its pool itself); `>0` pins the pool to that many.
    pub decrypt_threads: usize,
    /// True when true-multipass recovery is requested for a disc source
    /// (`rip_mode == "Multi-pass"` and `max_passes > 0`). A disc rip then
    /// recovers to a staged ISO via `fe::multipass_rip` before muxing; a
    /// "Whole disc → ISO image" output always recovers to an ISO regardless.
    pub multipass: bool,
    /// Max patch passes for multipass recovery (the `max_passes` setting).
    pub max_passes: u32,
    /// Abort the rip if more than this many seconds of the main title are lost
    /// after recovery (the `abort_lost_secs` setting). `0` = abort on any loss.
    pub abort_lost_secs: u64,
    /// Keep the intermediate ISO after a multipass title rip muxes from it (the
    /// `keep_iso` setting). Ignored for a "Whole disc → ISO image" output (the
    /// ISO is the deliverable).
    pub keep_iso: bool,
    /// Eject the disc once the drive is done being read (the `auto_eject`
    /// setting, mirrors autorip). For a multipass/ISO rip that's after recovery
    /// (before muxing from the staged ISO); for a single-pass rip it's after the
    /// last title is muxed off the drive.
    pub auto_eject: bool,
    pub keys: KeyConfig,
    /// The key set Open resolved: the rip asks only for what it lacks (KU §2.5).
    pub seed: Option<libfreemkv::keys::KeyRing>,
    /// Open's scan of the image, instead of a new one while the file is unchanged.
    pub scan: Option<KeptScan>,
    /// The insert-the-disc Retry after E7034 (KU §4.2 Q4): the `disc://` drive holding
    /// the image's disc, scanned with no key call for its Volume ID.
    pub vid_from: Option<String>,
    /// Optional language tag to mark as the default output audio track (`FlagDefault=1`).
    pub default_audio_language: Option<String>,
}

/// What names a rip's files, whatever its kind: a film's typed or matched title as much as a
/// series' episodes. (The name is from when it covered episodes only.)
#[derive(Clone, Default)]
pub struct TvNamingRequest {
    /// TMDB key for what the app had no answer to at Start; empty asks TMDB nothing. TMDB
    /// only adds episode names, the title and year when none was typed, and the kind when
    /// the operator left it unknown.
    pub api_key: String,
    /// The TMDB entry the disc page shows as matched: used as is, never looked up again.
    pub found: Option<freemkv_engine::metadata::tmdb::TmdbResult>,
    /// `found`'s episodes for the season they were fetched for.
    pub episodes: Option<(u16, Vec<freemkv_engine::metadata::tmdb::Episode>)>,
    /// The episode titles in episode order; empty: this rip is not episodes.
    pub roster: Vec<usize>,
    /// The disc details row: a typed name (empty when left at the label), year, kind,
    /// season, disc and first episode. Outranks TMDB and the label.
    pub operator: freemkv_engine::metadata::MediaMetadata,
    /// "Organize into Movies/TV folders": each title's file goes under
    /// `Title (Year)/` or `Show (Year)/Season NN/` in the destination.
    pub organize: bool,
}

/// Run the real rip on a worker thread: engine title loop + per-title mux.
/// Returns immediately.
pub fn start_rip(req: RipRequest, state: Arc<RunState>) {
    let _detached = start_rip_with(req, state, run_blocking);
}

// `start_rip` over an injected run: the worker's verdict and summary path (FT4).
fn start_rip_with(
    req: RipRequest,
    state: Arc<RunState>,
    run: impl FnOnce(&RipRequest, &UiSink, &Arc<RunState>) -> Result<String, String> + Send + 'static,
) -> std::thread::JoinHandle<()> {
    // Sets `finished` on EVERY exit — normal return, an early `?`, or a panic unwinding
    // through. Used to be the closure's last statement, so a panic left `finished` unset and
    // `ui::tick` polled forever.
    struct SignalDone(Arc<RunState>);
    impl Drop for SignalDone {
        fn drop(&mut self) {
            // A panic may have poisoned any of these. Recover the guard instead
            // of unwrapping: a second panic here would leave `finished` unset
            // and reproduce the exact hang this guard exists to prevent.
            let mut summary = self
                .0
                .summary
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if summary.is_empty() {
                *summary = crate::strings::get("gui.result.nothing");
                *self
                    .0
                    .outcome
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = RunOutcome::Failed;
            }
            drop(summary);
            // `Release`, not `Relaxed`: `finished` is the flag `ui::tick` polls
            // before reading `summary`/`outcome`. `Release` guarantees the
            // mutex writes above are visible to any `Acquire`-load of `finished`.
            self.0.finished.store(true, Ordering::Release);
        }
    }

    std::thread::spawn(move || {
        let _done = SignalDone(state.clone());
        let sink = UiSink(state.clone());
        // The plan this run carries out, in the run log.
        let plan = gui_plan(&req, &plan_dest(&req));
        state
            .lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(plan_line(&plan));
        let res = run(&req, &sink, &state);
        let cancelled = state.cancel.load(Ordering::Relaxed);
        if let (Err(e), false) = (&res, cancelled) {
            state
                .lines
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(e.clone());
        }
        let (text, verdict) = run_verdict(res, cancelled);
        *state
            .summary
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = text;
        *state
            .outcome
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = verdict;
    })
}

/// A finished run's summary and verdict. A user stop is resumable, not a failure, even
/// when it ended the run with an error (a Stop during the up-front resolve): `cancelled`
/// is the typed signal the sink polls, so it beats reading the prose.
fn run_verdict(res: Result<String, String>, cancelled: bool) -> (String, RunOutcome) {
    match res {
        Ok(s) if cancelled => (s, RunOutcome::Cancelled),
        Ok(s) => (s, RunOutcome::Completed),
        Err(_) if cancelled => (
            crate::strings::get("rip.interrupted"),
            RunOutcome::Cancelled,
        ),
        Err(e) => (e, RunOutcome::Failed),
    }
}

/// The decrypted-folder target for a rip: a per-disc subdirectory of the
/// destination, named by the disc's volume label. Exposed so that it is
/// testable without a real disc.
pub fn extract_target(dest_dir: &str, label: &str) -> std::path::PathBuf {
    // Sanitised HERE, not at the call site: the label is disc bytes, and
    // `join` on a label of `..\..\Startup` walks straight out of the chosen
    // destination. Doing it in the seam means a future caller cannot forget.
    std::path::Path::new(dest_dir).join(sanitize_label(label))
}

// Extract the disc's decrypted UDF file tree to a per-disc SUBDIRECTORY of
// the destination (the CLI's `dir://` -> `Disc::extract_tree`). Targeting a
// subdir (never the raw dest_dir) stops it dumping into ~/Movies.
fn run_extract_folder(
    req: &RipRequest,
    disc: &libfreemkv::Disc,
    reader: &mut dyn libfreemkv::SectorSource,
    label: &str,
    set: &libfreemkv::keys::KeyRing,
    sink: &UiSink,
    state: &Arc<RunState>,
) -> Result<String, String> {
    // A folder that holds something is a previous extract's, or another disc's: this one gets
    // a number, or is unpacked into it with "Overwrite existing files" on.
    let own = sanitize_label(label);
    let out = OutDir::of_run(req, sink);
    let named = vec![(0, own.clone())];
    let naming = number_names(req, &out, named, (None, label), Taken::default(), sink);
    let own = naming.get(&0).unwrap_or(&own);
    let target = format!("{}/", extract_target(&req.dest_dir, own).display());
    let mut claim = Claim::new(
        OutKind::DecryptedFolder,
        &req.dest_dir,
        (String::new(), target),
        req.force,
    )
    .map_err(io_failure)?;
    let dest = std::path::PathBuf::from(claim.target.trim_end_matches('/'));
    show_output(state, &dest.to_string_lossy());
    state
        .lines
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(format!(
            "extracting decrypted file tree → {}",
            dest.display()
        ));
    let plan = fe::Plan {
        raw: false,
        multipass: false,
        ..gui_plan(req, &format!("dir://{}", dest.display()))
    };
    let with = fe::RunWith {
        keys: Some(set.clone()),
        held: Some(fe::Held::Disc { disc, reader }),
        ..fe::RunWith::default()
    };
    let extracted = match fe::run_with(&plan, with, sink) {
        Ok(fe::Report::Tree { extract }) => Ok(extract),
        Ok(_) => Err(libfreemkv::Error::StreamUrlInvalid {
            url: plan.dest.clone(),
        }),
        Err(e) => Err(e),
    };
    match extracted {
        Ok(res) => {
            claim.keep();
            for f in &res.files {
                if f.bytes_unreadable > 0 {
                    state
                        .lines
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(format!(
                            "  {} — {:.1} MiB unreadable",
                            f.path.display(),
                            f.bytes_unreadable as f64 / 1_048_576.0
                        ));
                }
            }
            Ok(summarize_extract(&res, &dest))
        }
        Err(e) => Err(extraction_failed(&e)),
    }
}

fn is_stream_source(path: &str) -> bool {
    crate::ui::container_scheme(path)
        .and_then(libfreemkv::SchemeInfo::by_name)
        .is_some_and(|i| i.source == Some(libfreemkv::SourceKind::Container))
}

// The URL scheme for a source already established as neither a drive nor a stream container: a
// FOLDER is dir://, anything else is an image (iso://). Deliberately NOT source_scheme.
fn image_or_dir_scheme(source: &str) -> &'static str {
    if std::path::Path::new(source).is_dir() {
        "dir"
    } else {
        "iso"
    }
}

fn source_scheme(path: &str) -> &'static str {
    // A container by the one table (G5), else an image: never a guessed m2ts.
    crate::ui::container_scheme(path).unwrap_or("iso")
}

// What real operation an output format maps to. The picker offers twelve
// format strings; six of them used to fall through to a per-title MKV mux.
// Each now resolves to its true sink so the file matches what was chosen.
#[derive(Clone, Copy)]
enum OutKind {
    /// A per-title file produced through the mux pipeline. The `&str` is BOTH
    /// the dest-URL scheme AND the file extension — `mkv`/`mp4`/`m2ts` for
    /// containers, or `chapters`/`json`/`fvi` for the metadata / index sinks the
    /// resolve layer dispatches on (same as the CLI's `dir_jobs`).
    File(&'static str),
    /// Each title's tracks fanned out to elementary-stream files in a directory.
    /// The `&str` is the dest-URL scheme and NOT a file extension: `demux` for
    /// every track, or `video` / `audio` / `sub` for the CLI's narrowed forms,
    /// which are the same `DemuxSink` with a `TrackKind` filter (libfreemkv
    /// `mux::resolve`). All four name their own output files, so the dest URL
    /// is a directory — that is why this cannot be an `OutKind::File`, whose
    /// scheme doubles as the extension of a single per-title file.
    Demux(&'static str),
    /// The whole disc's decrypted UDF file tree, extracted to a per-disc
    /// subdirectory (the CLI's `dir://` → `Disc::extract_tree`).
    DecryptedFolder,
    /// A whole-disc sector image. Needs a physical disc (`disc://`); there is no
    /// iso-file → iso-file decrypt copy, so this is not offered for an ISO source
    /// yet — see the disc:// live-drive work.
    IsoImage,
}

// Whether an output is of the whole disc, whatever titles are ticked.
fn whole_disc(kind: OutKind) -> bool {
    matches!(kind, OutKind::DecryptedFolder | OutKind::IsoImage)
}

// Map a picker format string to its real output kind. Order matters only in
// that each branch's marker is unique across the twelve format strings —
// `"video tracks"` (lower-case) cannot be confused with `"Video index → .fvi"`.
fn out_kind(format: &str) -> OutKind {
    if format.contains("decrypted folder") {
        OutKind::DecryptedFolder
    } else if format.contains("ISO image") {
        OutKind::IsoImage
    } else if format.contains("separate track") {
        OutKind::Demux("demux")
    } else if format.contains("video tracks") {
        OutKind::Demux("video")
    } else if format.contains("audio tracks") {
        OutKind::Demux("audio")
    } else if format.contains("subtitle tracks") {
        OutKind::Demux("sub")
    } else if format.contains("MP4") {
        OutKind::File("mp4")
    } else if format.contains("MPG") {
        OutKind::File("mpg")
    } else if format.contains("M2TS") {
        OutKind::File("m2ts")
    } else if format.contains("Chapters") {
        OutKind::File("chapters")
    } else if format.contains("JSON") {
        OutKind::File("json")
    } else if format.contains(".fvi") {
        OutKind::File("fvi")
    } else {
        OutKind::File("mkv")
    }
}

/// The path this request will actually write, decided the way the RIP
/// decides it rather than guessed alongside it.
///
/// The GUI shows this in the Information panel for the run's duration, so
/// any difference from the real thing is a lie on screen for hours. Mirrors
/// `run_blocking`'s dispatch and `out_kind`'s arms, so a new sink cannot be
/// added without this seeing it.
pub fn planned_output_name(
    source: &str,
    dest_dir: &str,
    format: &str,
    first_title: Option<usize>,
    template: &str,
    volume_id: &str,
) -> String {
    // A container source is one title, named from the file's own stem; a disc
    // or image is named from its volume label, with the same "disc" fallback
    // `run_disc` uses for a label-less disc.
    let (label, n) = if is_stream_source(source) {
        let stem = std::path::Path::new(source)
            .file_stem()
            .and_then(|n| n.to_str())
            .unwrap_or("output")
            .to_string();
        (stem, 1)
    } else if volume_id.is_empty() {
        ("disc".to_string(), first_title.unwrap_or(0) + 1)
    } else {
        (volume_id.to_string(), first_title.unwrap_or(0) + 1)
    };
    match out_kind(format) {
        OutKind::File(scheme) => {
            format!(
                "{dest_dir}/{}.{scheme}",
                title_basename(template, &label, n)
            )
        }
        // Every track file is named by the demux sink itself, so the target the
        // engine reports is the directory.
        OutKind::Demux(_) => tracks_in(&format!("{dest_dir}/")),
        OutKind::IsoImage => format!("{dest_dir}/{}.iso", sanitize_label(&label)),
        // The SHOWN path, with the same forward slash the File/IsoImage arms
        // use — `extract_target`'s PathBuf renders a Windows backslash. The
        // real extraction path stays `extract_target` (native separators).
        OutKind::DecryptedFolder => format!("{dest_dir}/{}", sanitize_label(&label)),
    }
}

/// The word the progress caption uses for what a format actually writes
/// ("Saving to {container} file").
///
/// Derived from `out_kind`, deliberately: the caption and the sink then
/// cannot disagree, because they are the same decision read twice. The UI's
/// own version tested for MP4, then M2TS, then said MKV — so nine of the
/// twelve offered formats, ISO and JSON and .fvi among them, were captioned
/// with a container they never produce.
pub fn container_word(format: &str) -> &'static str {
    match out_kind(format) {
        OutKind::File("mp4") => "MP4",
        OutKind::File("mpg") => "MPG",
        OutKind::File("m2ts") => "M2TS",
        OutKind::File("chapters") => "chapter",
        OutKind::File("json") => "JSON",
        OutKind::File("fvi") => "FVI",
        OutKind::File(_) => "MKV",
        OutKind::Demux("video") => "video track",
        OutKind::Demux("audio") => "audio track",
        OutKind::Demux("sub") => "subtitle track",
        OutKind::Demux(_) => "track",
        OutKind::IsoImage => "ISO",
        // The decrypted file tree as the disc carries it — UDF is the
        // filesystem being copied out, and the one word that is true of every
        // file in it.
        OutKind::DecryptedFolder => "UDF",
    }
}

/// Re-export of the shared display sanitiser (see
/// [`crate::strings::sanitize_display`]). Named here because this is where the
/// disc-bytes-to-UI boundary lives.
pub use crate::strings::sanitize_display;

/// The disc's label as the app shows it and names files after it: without the characters that
/// reorder or hide the text around them. Empty for a disc without one.
fn disc_label(disc: &libfreemkv::Disc) -> String {
    sanitize_display(&disc.volume_id)
}

// What a disc's files are named after: its label, or "disc".
fn file_label(disc: &libfreemkv::Disc) -> String {
    let label = disc_label(disc);
    match label.is_empty() {
        true => "disc".to_string(),
        false => label,
    }
}

/// Make a disc-supplied label safe to use as ONE filename component.
///
/// The volume label is disc bytes — untrusted; a label containing `..\..\`
/// could escape the destination directory on Windows via `title_basename`.
///
/// Deliberately NARROWER than the CLI's `sanitize_name`: that ASCII
/// allow-list also drops apostrophes/colons/periods and collapses any
/// non-Latin label to `"disc"`. This rejects only the path-y and the
/// unrepresentable, keeping the letters (including non-Latin ones).
pub fn sanitize_label(label: &str) -> String {
    // Whole-name `.` / `..` are path navigation, not names.
    if label == "." || label == ".." {
        return "disc".to_string();
    }
    let cleaned: String = label
        .chars()
        .map(|c| match c {
            // Separators, the Windows drive-letter colon, the reserved
            // wildcard/redirect set, and any control character.
            '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    // Windows rejects a trailing dot or space on a path component.
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        return "disc".to_string();
    }
    // A reserved DOS device name is not usable as a file stem on Windows.
    let stem = trimmed.split('.').next().unwrap_or(trimmed);
    if is_windows_reserved(stem) {
        return format!("_{trimmed}");
    }
    trimmed.to_string()
}

/// `CON`, `PRN`, `AUX`, `NUL`, `COM1-9`, `LPT1-9` — case-insensitive, still
/// reserved on modern Windows.
fn is_windows_reserved(stem: &str) -> bool {
    let s = stem.to_ascii_uppercase();
    matches!(s.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((s.starts_with("COM") || s.starts_with("LPT"))
            && s.len() == 4
            && s.as_bytes()[3].is_ascii_digit()
            && s.as_bytes()[3] != b'0')
}

/// Build a per-title output basename from the filename template. `{title}` →
/// the disc/volume label (or container name), `{n}` → the 1-based title number.
/// An empty template falls back to the historical `<label>_t<n>`; a template
/// with no `{n}` gets `_t<n>` appended so multi-title output can never collide.
/// Path separators a user might type are neutralized to keep output in-folder.
/// `{year}` is unknown here and drops out ([`titled_basename`]).
pub fn title_basename(template: &str, label: &str, n: usize) -> String {
    titled_basename(template, label, 0, n)
}

/// [`title_basename`] with `{year}` → the release year. An unknown year (0) takes the
/// brackets and space around it along: `{title} ({year})` is then just the title.
fn titled_basename(template: &str, label: &str, year: u16, n: usize) -> String {
    let mut template = template.to_string();
    if year == 0 {
        for gone in [" ({year})", " [{year}]", "({year})", "[{year}]", " {year}"] {
            template = template.replace(gone, "");
        }
        template = template.replace("{year}", "");
    } else {
        template = template.replace("{year}", &year.to_string());
    }
    // Sanitise ONCE, up front, for every branch. The `{title}` substitution
    // below used to be the only sanitised path, leaving the DEFAULT
    // (empty-template) case joining the raw disc label into the output path.
    let label = sanitize_label(label);
    let t = template.trim();
    if t.is_empty() {
        return format!("{label}_t{n}");
    }
    let mut name = t.replace("{title}", &label);
    if name.contains("{n}") {
        name = name.replace("{n}", &n.to_string());
    } else {
        name = format!("{name}_t{n}");
    }
    // `{title}` was sanitised, but the template TEXT itself can carry separators
    // (`../`, `foo/bar`) from the setting, which would escape the folder. Sanitise
    // the assembled name so the "kept in-folder" promise holds on every branch.
    sanitize_label(&name)
}

// The stream filter for one title (or the whole request with no title), handed to the title's
// run (`title_options`).
fn stream_selection_for(req: &RipRequest, title: Option<usize>) -> libfreemkv::StreamSelection {
    if !req.explicit_streams {
        return libfreemkv::StreamSelection::default();
    }
    let (audio, subtitle) = match req.title_pids.for_title(title) {
        Some((a, s)) => (a.to_vec(), s.to_vec()),
        None => (req.audio_pids.clone(), req.sub_pids.clone()),
    };
    libfreemkv::StreamSelection {
        audio: libfreemkv::PidFilter::Only(audio),
        subtitle: libfreemkv::PidFilter::Only(subtitle),
    }
}

fn mux_opts(req: &RipRequest) -> libfreemkv::MuxOptions {
    libfreemkv::MuxOptions {
        skip_errors: false,
        batch_sectors: 64,
        raw: req.raw,
        // Each title's selection reaches its run through `title_options`.
        selection: libfreemkv::StreamSelection::default(),
        title_index: 0,
        default_audio_language: req.default_audio_language.clone(),
    }
}

// A container source is a single title — no scan, straight to the mux.
// NOTE: per-track ticks are NOT honoured here yet (verified empirically);
// the caller warns the user rather than silently writing deselected tracks.
fn run_stream(req: &RipRequest, sink: &UiSink, state: &Arc<RunState>) -> Result<String, String> {
    std::fs::create_dir_all(&req.dest_dir).map_err(io_failure)?;
    let name = std::path::Path::new(&req.source)
        .file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or("output")
        .to_string();
    let src_url = format!("{}://{}", source_scheme(&req.source), req.source);

    // A container is a single title. Route to the chosen sink; the whole-disc
    // operations have no meaning for one media file.
    let kind = out_kind(&req.format);
    let own = match kind {
        OutKind::File(scheme) => {
            // A container is one title (n = 1); honor the template with the
            // file's own name as {title}.
            let base = title_basename(&req.filename_template, &name, 1);
            let out = format!("{}/{}.{}", req.dest_dir, base, scheme);
            // Every sink truncates its output before the source is read.
            if crate::file_identity::same_file(
                Some(std::path::Path::new(&req.source)),
                std::path::Path::new(&out),
            ) {
                return Err("The output would overwrite the source. \
                     Choose a different output folder."
                    .into());
            }
            base
        }
        OutKind::Demux(_) => track_folder(0),
        OutKind::DecryptedFolder | OutKind::IsoImage => {
            return Err("That output is for a disc source — open an ISO or disc to use it.".into());
        }
    };
    let out = OutDir::of_run(req, sink);
    let named = vec![(0, own)];
    let naming = number_names(req, &out, named, (None, &name), Taken::default(), sink);

    if req.explicit_streams {
        state.lines.lock().unwrap_or_else(|e| e.into_inner()).push(
            "Note: track selection is not applied to container sources yet — every track is kept."
                .to_string(),
        );
    }
    // Keys before any output: a clip none are found for refuses E7022 in the mux's open.
    let watch = CancelWatch::new(state);
    let (found, trace) = loose_clip_keys(&req.source, req.raw, &req.keys, &watch.halt);
    drop(watch);
    log_walk(&trace, found.as_ref().err(), &req.keys, sink);
    let found = found.map_err(|e| key_refusal(&e, std::path::Path::new(&req.source), state))?;
    let mut claim = claim_title(req, kind, &name, 0, false, &naming, state)
        .map_err(|e| format!("convert failed: {}", io_failure(e)))?;
    let target = match kind {
        OutKind::Demux(_) => tracks_in(&claim.target),
        _ => claim.target.clone(),
    };
    let plan = title_plan(req, &src_url, &claim.url, 0, req.raw);
    let with = fe::RunWith {
        keys: found,
        // Track selection is not applied to container sources yet (the note above).
        title: fe::TitleOptions {
            selection: Some(libfreemkv::StreamSelection::default()),
            ..title_options(req, None)
        },
        ..fe::RunWith::default()
    };
    let o = stopped_before_output(run_title(&plan, with, sink))
        .map_err(|e| format!("convert failed: {}", io_failure(e)))?;
    claim.keep();
    if !o.completed {
        // Recovering, like every other `lines` lock in this file. A worker
        // that panicked earlier poisons `lines`, so `unwrap()` here would turn
        // one dead thread into a second panic while reporting the partial file.
        state
            .lines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(format!("cancelled — partial output kept: {target}"));
    } else {
        let mut lines = state.lines.lock().unwrap_or_else(|e| e.into_inner());
        lines.push(format!("wrote {target}"));
        // A completed export can still be LOSSY — a missing track OR bytes
        // dropped inside the tracks. Say so on the same run that reports the
        // write, never after a silent "Finished".
        lines.extend(lossy_lines(&o, &target));
    }
    Ok(summarize_stream(&o, &target, &req.dest_dir))
}

// Whether a demux rip must give each title its own subdirectory. A demux
// sink names files by TRACK not title, so two titles in one dir overwrite
// each other's tracks. Extracted so the `> 1` boundary is testable alone.
fn demux_needs_subdirs(title_count: usize) -> bool {
    title_count > 1
}

// What the image path hands title `idx`'s run. Named (not a struct literal in a closure)
// because two fields fail silently if missing: keys (E7022) and selection (wrong tracks).
fn image_title_run(
    set: &libfreemkv::keys::KeyRing,
    req: &RipRequest,
    idx: usize,
) -> fe::RunWith<'static> {
    fe::RunWith {
        keys: Some(set.clone()),
        title: title_options(req, Some(idx)),
        ..fe::RunWith::default()
    }
}

// Mux the selected titles from `source_url` (original ISO or a staging ISO
// multipass just produced) into the sinks the format maps to. Shared by
// run_blocking's ISO path and run_disc's staging-ISO path — same loop.
fn mux_selected_titles(
    disc: &libfreemkv::Disc,
    source_url: &str,
    req: &RipRequest,
    indices: &[usize],
    set: &libfreemkv::keys::KeyRing,
    sink: &UiSink,
    state: &Arc<RunState>,
) -> Result<String, String> {
    let kind = out_kind(&req.format);
    let label = file_label(disc);
    // Demux fans a single title straight into the dest dir but gives each title
    // of a multi-title rip its own subdir so their track files never collide.
    let multi = demux_needs_subdirs(indices.len());
    let naming = naming_plan(req, disc, &label, sink);

    std::fs::create_dir_all(&req.dest_dir).map_err(io_failure)?;

    // The engine owns the per-title loop (skip/abort policy); we only supply
    // "mux one title".
    state.plan_titles(title_sizes(disc, indices));
    let written = std::cell::Cell::new(0usize);
    let partial = std::cell::Cell::new(0usize);
    let outcome = fe::run_titles(indices, !req.titles.is_empty(), sink, |idx| {
        let _bars = TitleBars::start(state, idx);
        // Destination per output kind: a per-title file for the container /
        // metadata / index sinks, or a demux directory (its own per-track
        // naming) for separate track files.
        let mut claim = claim_title(req, kind, &label, idx, multi, &naming, state)
            .inspect_err(|e| title_failed(state, idx, e))?;
        let target = claim.target.clone();
        // Every title reads through the rip's one set (no lookup); an image title is never
        // raw here.
        let plan = title_plan(req, source_url, &claim.url, idx, false);
        let with = image_title_run(set, req, idx);
        let muxed = stopped_before_output(run_title(&plan, with, sink));
        match muxed {
            Ok(o) => {
                claim.keep();
                if !o.completed {
                    // Cancelled or truncated: a partial file is on disk. Keep it,
                    // don't count it as a full write, and SAY it's partial —
                    // never "nothing written" when a file is in the folder.
                    partial.set(partial.get() + 1);
                    state
                        .lines
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(format!(
                            "title {} cancelled — partial output kept: {}",
                            idx + 1,
                            target
                        ));
                    return Ok(());
                }
                {
                    let mut lines = state.lines.lock().unwrap_or_else(|e| e.into_inner());
                    lines.push(format!("title {} -> {}", idx + 1, target));
                    // Completed, but not everything: a lossy export is never
                    // silent. See `lossy_lines`.
                    lines.extend(lossy_lines(&o, &target));
                }
                written.set(written.get() + 1);
                state
                    .titles_done
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Ok(())
            }
            Err(e) => {
                // The claim takes a failed file back as it drops, so the folder never shows
                // a broken result.
                title_failed(state, idx, &e);
                Err(e)
            }
        }
    });

    summarize_outcome(
        &outcome,
        written.get(),
        partial.get(),
        indices.len(),
        &req.dest_dir,
    )
}

// Human time for a lost-playback duration, e.g. "4m" or "12.4s". A tiny
// local copy of the CLI's pipe::fmt_damage_time — pipe.rs is CLI-only and
// not part of this crate's lib target, so it can't be reused directly.
fn fmt_damage_time(secs: f64) -> String {
    if secs >= 3600.0 {
        format!("{:.1}h", secs / 3600.0)
    } else if secs >= 60.0 {
        format!("{:.0}m", secs / 60.0)
    } else if secs >= 1.0 {
        format!("{:.0}s", secs)
    } else if secs >= 0.01 {
        format!("{:.2}s", secs)
    } else {
        format!("{:.0}ms", secs * 1000.0)
    }
}

fn damage_note(result: &fe::MultipassResult) -> String {
    if result.unreadable_bytes == 0 && result.pending_bytes == 0 {
        return String::new();
    }
    let mut note = format!(
        "\n{}",
        crate::strings::fmt(
            "rip.mapfile_summary",
            &[
                (
                    "good",
                    &format!("{:.2}", result.good_bytes as f64 / 1_073_741_824.0)
                ),
                (
                    "unreadable",
                    &format!("{:.1}", result.unreadable_bytes as f64 / 1_048_576.0)
                ),
                (
                    "pending",
                    &format!("{:.1}", result.pending_bytes as f64 / 1_048_576.0)
                ),
            ],
        )
    );
    if result.main_lost_ms.is_finite() && result.main_lost_ms > 0.0 {
        note.push('\n');
        note.push_str(&crate::strings::fmt(
            "rip.damage_lost_movie",
            &[("time", &fmt_damage_time(result.main_lost_ms / 1000.0))],
        ));
    }
    note
}

fn run_blocking(req: &RipRequest, sink: &UiSink, state: &Arc<RunState>) -> Result<String, String> {
    if is_disc_source(&req.source) {
        return run_disc(req, sink, state);
    }
    if is_stream_source(&req.source) {
        return run_stream(req, sink, state);
    }
    // Pin the AACS decrypt pool if the user set a thread count; 0 leaves the
    // library to size it automatically.
    if req.decrypt_threads > 0 {
        libfreemkv::set_decrypt_threads(req.decrypt_threads);
    }
    // Folder OR image — `Ui::open` already scans a folder through `scan_dir`,
    // so without this the GUI listed a folder's titles and then failed the
    // moment the user pressed Rip.
    let src_path = std::path::Path::new(&req.source);
    whole_image_gate(&req.format, src_path)?;
    let src = fe::ImageSource::from_path(src_path);
    let scan = rip_scan(req, &src)?;
    let disc = scan.disc();
    let kind = out_kind(&req.format);
    let whole = whole_disc(kind);
    let indices = if whole {
        Vec::new()
    } else {
        // The ticked numbers were resolved against `Ui::open`'s scan; this may be a new
        // one, and a re-authored image would renumber titles under a stale selection.
        let scanned: Vec<TitleIdentity> = disc.titles.iter().map(TitleIdentity::of).collect();
        verify_selection_identity(&req.titles, &req.title_ids, &scanned)?;
        let sel = if req.titles.is_empty() {
            fe::Selection::MainMovie
        } else {
            fe::Selection::Titles(req.titles.clone())
        };
        let indices = rip_titles(disc, &sel)?;
        // A staged image holds only the titles it was staged for (checked by extents, so the
        // staging mux's re-mapped selection passes); anything else would mux zero-fill.
        fe::ensure_titles_staged(src_path, disc, &indices).map_err(|e| gui_error(&e, src_path))?;
        state
            .lines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(format!("selection resolved to titles {indices:?}"));
        require_selection(whole, &indices)?;
        indices
    };
    // KU §2.1 invariant 1: ONE resolve over what this rip decrypts, before any output,
    // seeded with Open's set; the Retry after E7034 brings the drive's scan (its VID).
    let scope = if whole {
        libfreemkv::keys::KeyScope::WholeDisc
    } else {
        libfreemkv::keys::KeyScope::Titles(indices.clone())
    };
    let opened = open_rip_image(req, scan, scope, sink, state)?;
    let set = opened.keys.clone();
    let disc = opened.disc;
    let mut reader = opened.reader;
    let label = file_label(&disc);

    // Whole-disc sinks bypass the per-title mux loop entirely — they operate on
    // the disc as a whole, not on a selected title.
    match kind {
        OutKind::DecryptedFolder => {
            std::fs::create_dir_all(&req.dest_dir).map_err(io_failure)?;
            return run_extract_folder(req, &disc, reader.as_mut(), &label, &set, sink, state);
        }
        OutKind::IsoImage => {
            // Decrypt an image without the disc: `iso://In.iso iso://Out.iso`.
            // Single-pass, always: multipass is a DRIVE strategy for re-reading
            // bad sectors, and `recover_to_iso` refuses it without `raw` set.
            let dest =
                std::path::Path::new(&req.dest_dir).join(format!("{}.iso", sanitize_label(&label)));
            // Never write over the source. Uses the SHARED guard, not a local
            // canonical-path comparison, which cannot see a hardlink (two
            // names for one inode).
            if crate::file_identity::same_file(
                Some(std::path::Path::new(&req.source)),
                dest.as_path(),
            ) {
                return Err("The output image would overwrite the source. \
                     Choose a different output folder."
                    .into());
            }
            std::fs::create_dir_all(&req.dest_dir).map_err(io_failure)?;
            let ours = |map: &fe::Mapfile| unfinished_copy(map, &disc, req.raw);
            let source = std::path::Path::new(&req.source);
            let former = former_image(req, &disc);
            let (dest, replace) = free_image((&dest, &former), source, &ours, req.force, sink);
            show_output(state, &dest.to_string_lossy());
            state
                .lines
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(format!("decrypting image → {}", dest.display()));
            // One plain pass over the opened image, read through the rip's set; the app
            // holds the image's lock.
            let plan = fe::Plan {
                source: format!("{}://{}", image_or_dir_scheme(&req.source), req.source),
                raw: req.raw,
                multipass: false,
                ..gui_plan(req, &format!("iso://{}", dest.display()))
            };
            let lock = hold_iso_lock(&dest, state)?;
            let size = disc.capacity_bytes;
            let mut image = match RunImage::claim(&dest, &ours, replace, size, sink) {
                Ok(image) => image,
                // What is there is not this run's: nothing to guard.
                Err(e) => {
                    crate::artifact_lock::release(lock, true);
                    return Err(e);
                }
            };
            let with = fe::RunWith {
                keys: Some(set),
                held: Some(fe::Held::Disc {
                    disc: &disc,
                    reader: reader.as_mut(),
                }),
                locked: true,
                ..fe::RunWith::default()
            };
            let copied = match fe::run_with(&plan, with, sink) {
                Ok(fe::Report::Image { copy, names, .. }) => Ok((copy, names)),
                Ok(_) => Err(libfreemkv::Error::StreamUrlInvalid {
                    url: plan.dest.clone(),
                }),
                Err(e) => Err(e),
            };
            // With nothing read no image is kept, though an earlier one may be back.
            let halted = copied
                .as_ref()
                .is_ok_and(|(r, _)| r.halted && !recovery_produced_no_data(r.bytes_good));
            let res = copied
                .map_err(|e| failed_with("image decrypt failed", &e))
                .and_then(|(result, names)| {
                    if recovery_produced_no_data(result.bytes_good) {
                        if image.made {
                            let _ = remove_image(&dest);
                        }
                        return Err("No readable data — no image was written.".into());
                    }
                    Ok(summarize_image_decrypt(&result, &dest, names.as_ref()))
                });
            match image.settle() {
                true => release_iso_lock(lock, &res, halted, &dest, state),
                false => crate::artifact_lock::release(lock, true),
            }
            return res;
        }
        _ => {}
    }
    drop(reader);
    // A folder is `dir://`, an image `iso://`. Hardcoding `iso://` here meant
    // the mux re-opened a folder as an image file and failed after a successful
    // scan and key resolution.
    let src_url = format!("{}://{}", image_or_dir_scheme(&req.source), req.source);
    mux_selected_titles(&disc, &src_url, req, &indices, &set, sink, state)
}

// Take `<iso>.lock` for the whole write under the run's Stop (stop design v5 §2.5); a
// frozen holder reads as `stop.artifact_lock_failed` (E9073), a Stop as a cancel.
fn hold_iso_lock(
    iso: &std::path::Path,
    state: &Arc<RunState>,
) -> Result<libfreemkv::io::ArtifactLock, String> {
    let watch = CancelWatch::new(state);
    crate::artifact_lock::hold_iso(iso, &watch.halt).map_err(|e| {
        crate::artifact_lock::lock_failed(&e, iso)
            .unwrap_or_else(|| format!("E{} {}", e.code(), explain(e.code())))
    })
}

// §2.5: "Deleted on success … Kept after Stop, a failure or a crash"; an image this run
// removed guards nothing, so its sidecar goes too.
fn release_iso_lock(
    lock: libfreemkv::io::ArtifactLock,
    res: &Result<String, String>,
    halted: bool,
    iso: &std::path::Path,
    state: &Arc<RunState>,
) {
    let done = (res.is_ok() && !halted) || !iso.exists();
    if halted && !done {
        let kept = crate::strings::get_or("stop.progress_kept", "Progress kept");
        state
            .lines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(kept);
    }
    crate::artifact_lock::release(lock, done);
}

/// The scan this rip of `src` picks its titles from: the one Open showed while the file is the
/// same, else a new one.
fn rip_scan(req: &RipRequest, src: &fe::ImageSource) -> Result<fe::ImageScan, String> {
    let kept = req.scan.as_ref().and_then(KeptScan::take);
    match kept.filter(|s| s.source() == src) {
        Some(scan) => scan.refreshed(None),
        None => fe::ImageScan::scan(src, None),
    }
    .map_err(|e| coded_error(&e))
}

/// Open the rip's image and resolve its keys once (`rip_keys::open_scanned`), seeded with
/// Open's set; the Retry's drive scan supplies the VID. A refusal is logged with its
/// walk; E7034 also says to insert the disc and flags the Retry.
fn open_rip_image(
    req: &RipRequest,
    scan: fe::ImageScan,
    scope: libfreemkv::keys::KeyScope,
    sink: &UiSink,
    state: &Arc<RunState>,
) -> Result<fe::OpenedImage, String> {
    // A Retry stays the Retry until the key sources answered it (no drive, the wrong disc
    // or a Stop leaves it armed): KU §4.2 "Retry does the same `open_scan` and re-open".
    if req.vid_from.is_some() {
        state.needs_disc.store(true, Ordering::SeqCst);
    }
    // The Retry opens a drive; a disc an earlier Open still holds would refuse that open.
    if req.vid_from.is_some() {
        HOLD.release();
    }
    let watch = CancelWatch::new(state);
    let drive_disc = match &req.vid_from {
        Some(drive) => Some(
            crate::rip_keys::drive_scan(drive, cert_sources(&req.keys), &watch.halt)
                .map_err(|e| drive_error(&e))?,
        ),
        None => None,
    };
    let o = crate::rip_keys::ImageOpen {
        scope,
        seed: req.seed.clone(),
        drive_disc,
        halt: Some(watch.halt.clone()),
    };
    let began = Lookup::begin(req, &watch.halt);
    let (opened, trace) = crate::rip_keys::open_scanned(scan, key_factory(&req.keys), o);
    drop(watch);
    log_walk(&trace, opened.as_ref().err(), &req.keys, sink);
    if req.vid_from.is_some() && opened.as_ref().map_or_else(answered, |_| true) {
        state.needs_disc.store(false, Ordering::SeqCst);
    }
    let opened = opened.map_err(|e| began.refused(&e, &trace, req, state))?;
    note_best_effort(&opened.keys, state);
    Ok(opened)
}

// Whether the key sources answered a resolve with a verdict (a missing key, a source or
// keydb failure), as opposed to it never running: a drive, disc-identity or Stop error.
fn answered(e: &libfreemkv::Error) -> bool {
    use libfreemkv::error as c;
    let code = e.code();
    is_missing_key(code)
        || code == c::E_DECRYPT_FAILED
        || c::is_key_service_failure(code)
        || (8000..9000).contains(&code)
}

// A verdict of the sources that they hold no key for what was asked.
fn is_missing_key(code: u16) -> bool {
    use libfreemkv::error as c;
    [
        c::E_NO_DISC_KEY,
        c::E_WHOLE_DISC_KEY_MISSING,
        c::E_FMTS_KEY_MISSING,
    ]
    .contains(&code)
}

// Whether a refusal may pass, so that asking again can succeed: anything but the sources'
// verdict, or one given without the key service these settings have.
fn may_pass(code: u16, keys: &KeyConfig, trace: &crate::rip_keys::Trace) -> bool {
    let unasked = key_service_usable(keys) && !service_consulted(trace);
    unasked || !is_missing_key(code)
}

// Whether these settings have a key service a lookup may ask.
fn key_service_usable(keys: &KeyConfig) -> bool {
    let params = key_params(keys);
    params.key_url.is_some() && fe::keys::key_url_rejection(&params).is_none()
}

// Whether the lookup behind `trace` asked the key service.
fn service_consulted(trace: &crate::rip_keys::Trace) -> bool {
    trace.keys.iter().any(|s| s.who == "online")
}

/// Why a lookup that found no key (`refused`) never asked the key service, when it did not:
/// without this line a skipped fallback looks like a service that had no key. English, like
/// the walk it follows; it names neither the URL nor the token.
pub(crate) fn online_not_asked(
    keys: &KeyConfig,
    refused: Option<&libfreemkv::Error>,
    trace: &crate::rip_keys::Trace,
) -> Option<String> {
    let blocked = libfreemkv::aacs::trace::BUS_BLOCKED;
    if !is_missing_key(refused?.code())
        || service_consulted(trace)
        || trace.keys.iter().any(|s| s.who == blocked)
    {
        return None;
    }
    let no_url = keys.keyserver_url.trim().is_empty();
    let why = if keys.local_only {
        // With no service set up there is nothing to have asked.
        if no_url {
            return None;
        }
        "the key source is set to the local keydb only"
    } else if no_url {
        "no key service URL is set"
    } else if fe::keys::key_url_rejection(&key_params(keys)).is_some() {
        "the key service URL is not usable"
    } else {
        "too little encrypted content could be read to ask with"
    };
    Some(format!("key: online > not asked: {why}"))
}

/// The keydb a lookup asked for but that is not there, with where it was looked for: the walk
/// says "no entry" for it too, which reads as a keydb without this disc.
pub(crate) fn keydb_not_there(keys: &KeyConfig, trace: &crate::rip_keys::Trace) -> Option<String> {
    use libfreemkv::aacs::trace::KeyNode;
    // A keydb that was read reports how many entries it has.
    let unread = (trace.keys.iter())
        .find(|s| s.who == "keydb")
        .is_some_and(|s| s.path == [KeyNode::NoEntry] && s.store_entries.is_none());
    let path = key_settings(keys).keydb_path?;
    (unread && !std::path::Path::new(&path).exists())
        .then(|| format!("key: keydb > there is no file {path}"))
}

// What the walk leaves unsaid: a keydb that is not there, a key service that was not asked.
fn walk_notes(
    keys: &KeyConfig,
    refused: Option<&libfreemkv::Error>,
    trace: &crate::rip_keys::Trace,
) -> impl Iterator<Item = String> {
    let missing = keydb_not_there(keys, trace);
    (missing.into_iter()).chain(online_not_asked(keys, refused, trace))
}

/// The resolution's per-source walk, in the run log: why a key is missing (labels only), and
/// why the key service was not asked when the lookup was `refused` without it.
fn log_walk(
    trace: &crate::rip_keys::Trace,
    refused: Option<&libfreemkv::Error>,
    keys: &KeyConfig,
    sink: &UiSink,
) {
    use fe::Sink as _;
    for line in crate::rip_keys::render_trace(trace)
        .into_iter()
        .chain(walk_notes(keys, refused, trace))
    {
        sink.log(fe::Level::Info, &line);
    }
}

/// KU §2.6: an HD DVD set applied without proof says so in the run log.
fn note_best_effort(set: &libfreemkv::keys::KeyRing, state: &Arc<RunState>) {
    if let Some(note) = crate::rip_keys::best_effort_note(&set.status()) {
        state
            .lines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(note);
    }
}

/// A key refusal as the run's error text; E7034 adds the insert-the-disc step (KU §4.2)
/// and flags the shell's Retry.
fn key_refusal(e: &libfreemkv::Error, src: &std::path::Path, state: &Arc<RunState>) -> String {
    let msg = gui_error(e, src);
    if !crate::rip_keys::needs_disc(e) {
        return msg;
    }
    state.needs_disc.store(true, Ordering::SeqCst);
    format!("{msg}\n{}", insert_disc_retry())
}

/// What a rip's up-front key lookup began with, for the refusal it may end in. A staged image's
/// and a loose clip's lookups are not kept: another recovery pass, or a file beside the clip,
/// may change their answer unseen.
struct Lookup {
    asked: KeySnapshot,
    source: SourceState,
}

impl Lookup {
    fn begin(req: &RipRequest, halt: &libfreemkv::Halt) -> Self {
        let (asked, source) = lookup_begins(&req.keys, &req.source, halt);
        Lookup { asked, source }
    }

    // `key_refusal`, with a final "no key" kept for the next Start as Open's is.
    fn refused(
        self,
        e: &libfreemkv::Error,
        trace: &crate::rip_keys::Trace,
        req: &RipRequest,
        state: &Arc<RunState>,
    ) -> String {
        let text = key_refusal(e, std::path::Path::new(&req.source), state);
        if !may_pass(e.code(), &req.keys, trace) {
            let refusal = KeyRefusal {
                code: e.code(),
                text: text.clone(),
                titles: req.titles.clone(),
                whole: whole_disc(out_kind(&req.format)),
                source: self.source,
                may_pass: false,
                asked: self.asked,
            };
            *state.refusal.lock().unwrap_or_else(|e| e.into_inner()) = Some(refusal);
        }
        text
    }
}

/// E7034's next step in the app (KU §4.2 GUI row: “An "Insert the disc" prompt … and Retry”;
/// JUDGEMENT against Q4: no drive picker, the drive with media is autodetected).
pub fn insert_disc_retry() -> String {
    crate::strings::get_or(
        "gui.log.insert_disc_retry",
        "Insert the disc into a drive, then choose “Start rip” again. Only its Volume ID is \
         read; it is not ripped again.",
    )
}

/// A `Halt` that follows the run's Stop button (`RunState::cancel`) until dropped, so a
/// resolve or a mux the GUI starts outside the engine stops like one inside it.
struct CancelWatch {
    halt: libfreemkv::Halt,
    done: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl CancelWatch {
    fn new(state: &Arc<RunState>) -> Self {
        let halt = libfreemkv::Halt::new();
        let done = Arc::new(AtomicBool::new(false));
        let (h, d, st) = (halt.clone(), done.clone(), state.clone());
        let thread = std::thread::spawn(move || {
            while !d.load(Ordering::SeqCst) {
                if st.cancel.load(Ordering::SeqCst) {
                    h.cancel();
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        });
        if state.cancel.load(Ordering::SeqCst) {
            halt.cancel();
        }
        CancelWatch {
            halt,
            done,
            thread: Some(thread),
        }
    }
}

impl Drop for CancelWatch {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// What a `disc://` rip does with the drive, once the whole-disc extract case
/// is out of the way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiscPlan {
    /// Sweep + patch to a recovered ISO first. `deliver_iso` means the ISO is
    /// what the user asked for; otherwise it is staging for a title mux.
    Recover { deliver_iso: bool },
    /// Mux each selected title straight off the drive, one session per title.
    PerTitle,
}

// Which of those two a request wants: want_iso || multipass (not &&). As &&
// a --multipass title rip silently loses recovery passes; an ISO request
// without multipass would reach `title_dest`'s unreachable!().
fn recovery_plan(kind: OutKind, multipass: bool) -> DiscPlan {
    let deliver_iso = matches!(kind, OutKind::IsoImage);
    if deliver_iso || multipass {
        DiscPlan::Recover { deliver_iso }
    } else {
        DiscPlan::PerTitle
    }
}

// The `raw` flag a recovery job carries: the user's, except that an image staged for a title
// mux stays RAW on disk (decrypted on the ordinary iso:// re-open into the container). A
// multipass recovery to an ISO decrypts unless the user kept it raw (EO6).
fn recovery_raw(multipass: bool, want_iso: bool, user_raw: bool) -> bool {
    (multipass && !want_iso) || user_raw
}

/// What a title NUMBER actually referred to, so a selection survives a
/// rescan. Lives in [`crate::title_identity`] because the CLI's
/// `pipe::resolve_scanned_title` asks the identical question one scan later.
///
/// Keys on playlist name, numeric id, and EXTENTS/sectors — the fields that
/// stay unique even when duplicate playlists share identical duration and
/// size. Re-exported here (not aliased) so callers and tests keep naming one
/// type.
pub use crate::title_identity::TitleIdentity;

// Confirm the title at `idx` in a FRESH scan is still the one the selection meant, before it is
// muxed under that number. Verifies rather than remaps: a moved title list between two scans is
// a disc/drive problem.
fn verify_title_identity(
    expected: Option<&TitleIdentity>,
    scanned: &[TitleIdentity],
    idx: usize,
) -> Result<(), String> {
    let Some(expected) = expected else {
        return Ok(());
    };
    match scanned.get(idx) {
        Some(found) if found == expected => Ok(()),
        Some(found) => Err(format!(
            "Title {} changed between scans: it was {}, the drive now reports {} at that \
             position. Nothing was written for it.",
            idx + 1,
            expected.describe(),
            found.describe()
        )),
        None => Err(format!(
            "Title {} ({}) is no longer on the disc — the rescan lists only {} {}.",
            idx + 1,
            expected.describe(),
            scanned.len(),
            plural(scanned.len(), "title", "titles")
        )),
    }
}

// Confirm a whole SELECTION still means what it meant when it was made — the window between
// ticking titles and pressing Start, which run_disc's fresh pre-mux scan can't see on its own.
fn verify_selection_identity(
    titles: &[usize],
    picked: &[TitleIdentity],
    scanned: &[TitleIdentity],
) -> Result<(), String> {
    for &t in titles {
        verify_title_identity(picked.get(t), scanned, t)?;
    }
    Ok(())
}

// A title output with no title selected has nothing to rip; refuse before touching the drive.
// A whole-disc output ignores the selection.
fn require_selection(whole: bool, indices: &[usize]) -> Result<(), String> {
    if !whole && indices.is_empty() {
        return Err("Nothing selected to rip.".into());
    }
    Ok(())
}

/// A recovery that read nothing has nothing to mux. Separate from the caller so
/// the boundary is assertable: as `!=` a perfectly good recovery deletes its own
/// ISO and reports "no readable data".
fn recovery_produced_no_data(good_bytes: u64) -> bool {
    good_bytes == 0
}

// An image staged for an MKV rip holds only its titles: never a whole-disc (ISO or
// folder) source. Same engine check as the CLI's `iso://`/`dir://` destinations.
fn whole_image_gate(format: &str, src: &std::path::Path) -> Result<(), String> {
    if !matches!(
        out_kind(format),
        OutKind::DecryptedFolder | OutKind::IsoImage
    ) {
        return Ok(());
    }
    fe::ensure_whole_image(src).map_err(|e| gui_error(&e, src))
}

// A library failure as its code and catalog text, with its own data (a path, the sector of a
// read error, the system's words) as `{detail}`: `Display` alone is the bare E-code.
pub(crate) fn coded_error(e: &libfreemkv::Error) -> String {
    let text = match e {
        libfreemkv::Error::IoError { source } => source.to_string(),
        e => e.to_string(),
    };
    let (code, detail) = fe::parse_error_code(&text).unwrap_or((e.code(), text.as_str()));
    // A read error's data goes on with the drive's status and sense bytes.
    let detail = match code {
        libfreemkv::error::E_DISC_READ => detail.split_whitespace().next().unwrap_or(detail),
        _ => detail,
    };
    let msg = crate::strings::error_message_with(u32::from(code), detail);
    format!("E{code} {msg}")
}

// `coded_error` for a failure that came as an `io::Error`; an OS error says itself what it is.
fn io_failure(e: std::io::Error) -> String {
    match fe::error_code(&e) {
        Some(_) => coded_error(&e.into()),
        None if e.kind() == std::io::ErrorKind::PermissionDenied => {
            format!("{} ({e})", permission_text(crate::platform::snap::inside()))
        }
        None => e.to_string(),
    }
}

// An engine refusal about the image at `src`, localized with its path as `{detail}`.
fn gui_error(e: &libfreemkv::Error, src: &std::path::Path) -> String {
    let msg = crate::strings::error_message_with(u32::from(e.code()), &src.display().to_string());
    format!("E{} {msg}", e.code())
}

// Why "keep the image" was not honoured: the staging held only the chosen titles.
fn staging_not_kept_note(keep_iso: bool, scoped: bool) -> String {
    if !(keep_iso && scoped) {
        return String::new();
    }
    let note = crate::strings::get_or(
        "rip.staging_not_kept",
        "The staged image was not kept: the location of a stream file on this disc could not \
         be read, so only the chosen titles were read and it is not a whole-disc image.",
    );
    format!("\n{note}")
}

// The recovery job, carrying the picked titles so loss is judged over them, not title 0.
fn recovery_job(source: &str, iso_path: &str, indices: &[usize]) -> fe::Job {
    fe::Job::new(format!("disc://{source}"), iso_path.to_string())
        .with_selection(fe::Selection::Titles(indices.to_vec()))
}

// ── Images ── The engine truncates an image it does not resume, and a title rip deletes its
// staging: only an image a run makes, or one that by its mapfile is of `disc`, is written. That
// means the same size and, where there are any (not on a DVD), disc hash and Volume ID.
fn maps_disc(map: &fe::Mapfile, disc: &libfreemkv::Disc) -> bool {
    let hash = disc.intrinsic_id().map(|hash| {
        let hash = hash.trim().to_ascii_lowercase();
        hash.strip_prefix("0x").unwrap_or(&hash).to_string()
    });
    let vid = disc.aacs_volume_id().map(|vid| fe::vid_fingerprint(&vid));
    map.total_size() == disc.capacity_bytes
        && map.disc_hash() == hash.as_deref()
        && (vid.is_none() || map.vid_fingerprint().is_none_or(|of| Some(of) == vid))
}

/// Whether `map` is a copy of `disc`, `raw` or decrypted, that was stopped or has sectors it
/// could not read: running it again goes on in place. A recovery's last pass marks what it gave
/// up on `Unreadable`, and the next run tries those again.
fn unfinished_copy(map: &fe::Mapfile, disc: &libfreemkv::Disc, raw: bool) -> bool {
    let stats = map.stats();
    maps_disc(map, disc)
        && map.is_raw() == Some(raw)
        && (map.scope().is_some() || stats.bytes_pending > 0 || stats.bytes_unreadable > 0)
}

/// Whether `map` is an image a title rip staged: scoped, which no whole-disc copy is. A run
/// that will `keep` its image may also use a whole encrypted one, the user's own finished copy
/// too: the engine reads it or fills in what is missing, and `RunImage::made` is not set, so
/// nothing empties or deletes it.
fn staging_image(map: &fe::Mapfile, disc: &libfreemkv::Disc, keep: bool) -> bool {
    maps_disc(map, disc) && map.is_raw() == Some(true) && (map.scope().is_some() || keep)
}

/// The disc's image as versions before 1.8.13 called it: they left characters in the label that
/// `disc_label` takes out.
fn former_image(req: &RipRequest, disc: &libfreemkv::Disc) -> std::path::PathBuf {
    let name = format!("{}.iso", sanitize_label(&disc.volume_id));
    std::path::Path::new(&req.dest_dir).join(name)
}

/// `plain`, or it with the first number under which nothing is there, neither an image nor a
/// mapfile, or an image that is `ours` by its mapfile, or with `force` an image of just that
/// name; and whether what has that name gives way. Never the `source`, whatever it is called
/// here. Says so when it is numbered. A copy of `ours` under its `former` name is gone on with.
fn free_image(
    (plain, former): (&std::path::Path, &std::path::Path),
    source: &std::path::Path,
    ours: &dyn Fn(&fe::Mapfile) -> bool,
    force: bool,
    sink: &UiSink,
) -> (std::path::PathBuf, bool) {
    let dir = plain.parent().unwrap_or(std::path::Path::new(""));
    let stem = plain.file_stem().unwrap_or_default().to_string_lossy();
    let path = |n: u32| dir.join(format!("{}.iso", numbered(&stem, n)));
    let is_source = |image: &std::path::Path| crate::file_identity::same_file(Some(source), image);
    let resumed = |image: &std::path::Path| goes_on(image, ours) && !is_source(image);
    if former != plain && resumed(former) && !resumed(plain) {
        return (former.to_path_buf(), false);
    }
    // Not under the run's Stop: an image wrongly taken for free would be replaced.
    let out = OutDir::new(dir, None);
    let both = |n: u32| ["iso", "iso.mapfile"].map(|ext| format!("{}.{ext}", numbered(&stem, n)));
    let there = |name: &String| matches!(out.look(name), Look::Taken);
    // An image or a mapfile that is there under another spelling is somebody else's.
    let replaces = |n: u32| force && (both(n).iter()).all(|name| !there(name) || out.spells(name));
    let usable = |n: &u32| {
        let free = !both(*n).iter().any(there);
        (free || goes_on(&path(*n), ours) || replaces(*n)) && !is_source(&path(*n))
    };
    let n = (1..=u32::MAX).find(usable).unwrap_or(u32::MAX);
    if n > 1 {
        let name = numbered(&stem, n);
        fe::Sink::log(
            sink,
            fe::Level::Warn,
            &format!(
                "Name already taken: {stem}.iso or its mapfile already exists. \
                 Using a number instead: {name}.iso"
            ),
        );
    }
    let left = waiting_name(plain, 1);
    if is_there(&left) {
        let left = left.display();
        let line = format!("{left} is the earlier image from a run that did not end.");
        fe::Sink::log(sink, fe::Level::Warn, &line);
    }
    (path(n), replaces(n))
}

// Whether the image at `path` is there with a mapfile that makes it `ours`. A mapfile that
// does not load proves nothing, nor does one beside a file of another length: an image has its
// full length from the start, and the engine empties a shorter one.
fn goes_on(path: &std::path::Path, ours: &dyn Fn(&fe::Mapfile) -> bool) -> bool {
    let Ok(image) = std::fs::metadata(path) else {
        return false;
    };
    let map = || fe::Mapfile::load(&fe::mapfile_path_for(path));
    image.is_file() && map().is_ok_and(|map| map.total_size() == image.len() && ours(&map))
}

// What the engine keeps beside an image: its mapfile, and the undo of its name change.
const SIDECARS: [&str; 2] = [".mapfile", ".names-undo"];

fn beside(image: &std::path::Path, ext: &str) -> std::path::PathBuf {
    let mut path = image.as_os_str().to_os_string();
    path.push(ext);
    path.into()
}

fn is_there(path: &std::path::Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn remove_if_there(path: &std::path::Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

// Removes an image and then its sidecars, never the other way round: a mapfile without an image
// describes nothing, but an image without its mapfile passes for a whole one.
fn remove_image(image: &std::path::Path) -> std::io::Result<()> {
    remove_if_there(image)?;
    SIDECARS
        .iter()
        .try_for_each(|ext| remove_if_there(&beside(image, ext)))
}

// Copies the sidecars of the image `from` to where `to` will have them, onto disk.
fn copy_sidecars(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    use std::io::Write;
    for ext in SIDECARS {
        let bytes = match std::fs::read(beside(from, ext)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            bytes => bytes?,
        };
        let to = beside(to, ext);
        if std::fs::read(&to).is_ok_and(|there| there == bytes) {
            continue;
        }
        let mut file = std::fs::File::create_new(&to)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    Ok(())
}

/// The steps that move an image, in the order that never leaves one without the sidecars that
/// describe it, wherever a crash falls: copies of them are at its next name before it is, and
/// the ones it leaves go after it. A mapfile may move alone, its image gone.
const MOVE_IMAGE: [fn(&std::path::Path, &std::path::Path) -> std::io::Result<()>; 3] = [
    copy_sidecars,
    |from, to| match is_there(from) {
        true => std::fs::rename(from, to),
        false => Ok(()),
    },
    |from, _| remove_image(from),
];

fn move_image(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    if is_there(to) {
        return Err(std::io::ErrorKind::AlreadyExists.into());
    }
    MOVE_IMAGE.iter().try_for_each(|step| step(from, to))
}

// Where the image at `image` waits while it is replaced: the `n`th such name.
fn waiting_name(image: &std::path::Path, n: u32) -> std::path::PathBuf {
    let stem = image.file_stem().unwrap_or_default().to_string_lossy();
    image.with_file_name(format!("{}.iso", numbered(&format!("{stem}.replaced"), n)))
}

// Moves the image at `place` to the first free such name. On an error it is still in place.
fn set_aside(place: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    if place.exists() {
        // One that is read-only, or on Windows open elsewhere, is refused here.
        std::fs::OpenOptions::new().write(true).open(place)?;
    }
    let free = |image: &std::path::PathBuf| {
        !is_there(image) && !SIDECARS.iter().any(|ext| is_there(&beside(image, ext)))
    };
    let mut names = (1..=u32::MAX).map(|n| waiting_name(place, n));
    let kept = names.find(free).ok_or(std::io::ErrorKind::AlreadyExists)?;
    if let Err(e) = move_image(place, &kept) {
        if is_there(&kept) {
            move_image(&kept, place)?;
        } else {
            let _ = remove_image(&kept);
        }
        return Err(e);
    }
    Ok(kept)
}

/// The image a run writes, claimed under its lock: a new, empty one the engine may truncate, or
/// one to go on with. An earlier image it replaces waits aside until the run ends: then it goes
/// if the new one holds data, and is back in its place if not. Dropped while still empty, a new
/// one is taken back.
struct RunImage {
    path: std::path::PathBuf,
    /// This run made it, so this run may delete it.
    made: bool,
    /// Where the earlier image waits.
    earlier: Option<std::path::PathBuf>,
    ui: UiSink,
}

impl RunImage {
    // `size`: what the new image will take.
    fn claim(
        path: &std::path::Path,
        ours: &dyn Fn(&fe::Mapfile) -> bool,
        replace: bool,
        size: u64,
        ui: &UiSink,
    ) -> Result<Self, String> {
        let failed = |e: std::io::Error| format!("{}: {e}", path.display());
        let mut image = RunImage {
            path: path.to_path_buf(),
            made: false,
            earlier: None,
            ui: UiSink(ui.0.clone()),
        };
        if goes_on(path, ours) {
            return Ok(image);
        }
        if replace && (is_there(path) || is_there(&fe::mapfile_path_for(path))) {
            let kept = set_aside(path).map_err(failed)?;
            let dir = path.parent().unwrap_or(std::path::Path::new(""));
            let free = crate::platform::free_space_bytes(&dir.to_string_lossy());
            // Without room for both it goes now: replacing it is what the user asked for.
            let room = free.is_some_and(|free| free >= size);
            image.earlier = (room || remove_image(&kept).is_err()).then_some(kept);
        }
        match std::fs::File::create_new(path) {
            Ok(_) => image.made = true,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(format!(
                    "{} appeared after the rip began, and is not replaced. Start again.",
                    path.display()
                ));
            }
            Err(e) => return Err(failed(e)),
        }
        Ok(image)
    }

    // Whether an earlier image comes back if this one ends without data.
    fn replacing(&self) -> bool {
        self.earlier.is_some()
    }

    // The run has ended: takes a new image back that is still empty, and lets the earlier one go
    // or brings it back. Whether an image of this run's is there now.
    fn settle(&mut self) -> bool {
        let map = fe::Mapfile::load(&fe::mapfile_path_for(&self.path));
        let good = map.as_ref().is_ok_and(|map| map.stats().bytes_good > 0);
        // A mapfile that is there but does not load cannot say that the image holds nothing.
        let unknown = map.is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound);
        let empty = std::fs::metadata(&self.path).is_ok_and(|image| image.len() == 0);
        if self.made && !good && (empty || (self.replacing() && !unknown)) {
            let _ = remove_image(&self.path);
        }
        // Once settled, what is there is nobody's to take back.
        self.made = false;
        let Some(kept) = self.earlier.take() else {
            return is_there(&self.path);
        };
        let done = match good {
            true => remove_image(&kept),
            false => move_image(&kept, &self.path),
        };
        let back = !good && done.is_ok();
        // Say where it is now, if it is not gone.
        let waits = is_there(&kept);
        if waits || (!good && is_there(&self.path)) {
            let at = if waits { &kept } else { &self.path };
            let why = done.err().map_or_else(String::new, |e| format!(" ({e})"));
            let line = format!("The earlier image is {}{why}", at.display());
            fe::Sink::log(&self.ui, fe::Level::Warn, &line);
        }
        !back && is_there(&self.path)
    }
}

impl Drop for RunImage {
    fn drop(&mut self) {
        self.settle();
    }
}

// Remove the staging ISO with its sidecars; one that cannot be removed stays as it is.
fn remove_staging_iso(iso_path: &str) {
    let _ = remove_image(iso_path.as_ref());
}

// Whether the staging ISO is removed after the title mux. Three conditions, not one: keep_iso
// alone would delete the image on a cancel or failed mux, destroying the one artefact that lets
// the user retry.
fn should_delete_staging_iso(keep_iso: bool, mux_succeeded: bool, cancelled: bool) -> bool {
    !keep_iso && mux_succeeded && !cancelled
}

// Twin of the CLI's `disc_copy_scan_opts`: only a raw whole-disc ISO copy scans on past an
// unreadable AACS key file.
fn disc_raw_copy(kind: OutKind, raw: bool) -> bool {
    matches!(kind, OutKind::IsoImage) && raw
}

// Matches the CLI's `copy_verdict`: NOTHING readable is the only failure, and that (unusable)
// ISO is kept, not deleted. Any copy short of some sectors still succeeds and always names the
// loss and points at another run (shared `disc_copy_verdict` renderer, can't drift from the CLI).
fn iso_recovery_result(
    result: &fe::MultipassResult,
    iso_path: &str,
    names: Option<&DecryptedNames>,
) -> Result<String, String> {
    if recovery_produced_no_data(result.good_bytes) {
        // Names where it was kept, like every other terminal message here does.
        return Err(format!(
            "{} ISO kept: {iso_path}",
            crate::disc_copy_verdict::iso_no_data_error(result.unreadable_bytes)
        ));
    }
    let mut note = damage_note(result);
    if result.unreadable_bytes > 0 || result.pending_bytes > 0 {
        note.push('\n');
        note.push_str(&crate::disc_copy_verdict::retry_with_multipass_hint());
    }
    Ok(with_names_note(
        format!("ISO image written to {iso_path}{note}"),
        names,
        true,
    ))
}

// Rip from a live optical drive (disc://). Scans once (no key call), resolves the rip's keys
// once, then runs the chosen sink via fe::run_titles (same loop the ISO path uses). NEEDS
// HARDWARE VALIDATION end-to-end.
fn run_disc(req: &RipRequest, sink: &UiSink, state: &Arc<RunState>) -> Result<String, String> {
    run_disc_scanning(req, sink, state, HOLD.take(), |target, certs, raw| {
        open_scan(state, target, certs, raw)
    })
}

/// The engine's drive scan under the run's Stop, which ends the bring-up, the scan and a wait
/// for a certificate source `Halted`.
/// Only for that long: the drive's later commands are stopped by the run that sends them.
fn open_scan(
    state: &Arc<RunState>,
    target: libfreemkv::DeviceTarget,
    certs: crate::rip_keys::Sources,
    raw_copy: bool,
) -> Result<libfreemkv::DiscSession, libfreemkv::Error> {
    let (watch, progress) = (CancelWatch::new(state), libfreemkv::halt::Liveness::new());
    #[cfg(test)]
    crate::rip_keys::record_scan(&certs);
    fe::open_scan_from(target, certs, raw_copy, &watch.halt, &progress)
}

/// A title's failed drive reopen, passed on as is; tests stand a fake drive in for it.
#[cfg(not(test))]
fn reopen_stand_in(e: libfreemkv::Error) -> Result<libfreemkv::DiscSession, libfreemkv::Error> {
    Err(e)
}

#[cfg(test)]
type TestReopen = dyn FnMut() -> Result<libfreemkv::DiscSession, libfreemkv::Error>;

#[cfg(test)]
thread_local! {
    /// The drive a title's reopen gets on this thread when the real one fails (CI has none).
    static TEST_REOPEN: std::cell::RefCell<Option<Box<TestReopen>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn reopen_stand_in(e: libfreemkv::Error) -> Result<libfreemkv::DiscSession, libfreemkv::Error> {
    TEST_REOPEN
        .with(|t| t.borrow_mut().as_mut().map(|open| open()))
        .unwrap_or(Err(e))
}

/// What a whole-disc output of a drive decrypts (KU §2.5): nothing for a raw ISO copy
/// (“GUI "Keep encrypted", GUI `raw_copy`) | `None`: no key call”), else the whole disc.
fn disc_copy_scope(kind: OutKind, raw: bool) -> libfreemkv::keys::KeyScope {
    crate::rip_keys::copy_scope(disc_raw_copy(kind, raw))
}

/// The rip's one resolve over the drive (KU §2.1 invariant 1), seeded with Open's set and
/// stopped by the Stop button; its walk and any HD DVD note go to the run log.
fn disc_rip_keys(
    disc: &libfreemkv::Disc,
    reader: &mut dyn libfreemkv::SectorSource,
    scope: libfreemkv::keys::KeyScope,
    req: &RipRequest,
    sink: &UiSink,
    state: &Arc<RunState>,
) -> Result<libfreemkv::keys::KeyRing, String> {
    let watch = CancelWatch::new(state);
    let sources = key_factory(&req.keys);
    let seed = req.seed.as_ref();
    let began = Lookup::begin(req, &watch.halt);
    let (set, trace) =
        crate::rip_keys::resolve(disc, reader, scope, &sources, seed, Some(&watch.halt));
    drop(watch);
    log_walk(&trace, set.as_ref().err(), &req.keys, sink);
    let set = set.map_err(|e| began.refused(&e, &trace, req, state))?;
    note_best_effort(&set, state);
    Ok(set)
}

/// [`run_disc`] with the drive scan as an injectable seam. Production always scans via
/// [`open_scan`] (needs a live drive, so THAT path is untestable here); a test can stub
/// it and observe the exact `raw_copy` `run_disc` handed it — proving the wiring is real,
/// not just that `disc_raw_copy`'s own logic is right. `held` is what Open left open
/// ([`reuse_held`]): when it still fits, there is no open, no scan and, when Open's set
/// covers the rip, no resolve.
fn run_disc_scanning(
    req: &RipRequest,
    sink: &UiSink,
    state: &Arc<RunState>,
    held: Option<HeldDrive>,
    scan: impl FnOnce(
        libfreemkv::DeviceTarget,
        crate::rip_keys::Sources,
        bool,
    ) -> Result<libfreemkv::DiscSession, libfreemkv::Error>,
) -> Result<String, String> {
    if req.decrypt_threads > 0 {
        libfreemkv::set_decrypt_threads(req.decrypt_threads);
    }
    let kind = out_kind(&req.format);

    // Scan once (shared drive core, no key call): titles, label, per-disc name. Open's scan
    // when the drive Open held still has that disc.
    std::fs::create_dir_all(&req.dest_dir).map_err(io_failure)?;
    let raw_copy = disc_raw_copy(kind, req.raw);
    let (mut session, disc, open_keys) = match reuse_held(held, req, raw_copy, sink) {
        Some(reused) => reused,
        None => {
            let mut session = scan(disc_target(&req.source), cert_sources(&req.keys), raw_copy)
                .map_err(|e| drive_error(&e))?;
            let disc = session.take_disc().ok_or("scan produced no disc")?;
            (session, disc, None)
        }
    };
    // The resolved device path (autodetect included), for the per-title arm's eject.
    // The drive stays in `session`, read through `held_source`, so it ejects on this handle.
    let device = session.device_path().to_string();
    let label = file_label(&disc);
    // What THIS scan's numbers refer to. Banked once, before any branch: the
    // recovery arm remaps the selection against the staged image with it, and
    // the per-title arm verifies each re-scan against it.
    let scanned_ids: Vec<TitleIdentity> = disc.titles.iter().map(TitleIdentity::of).collect();
    // ...and the first thing it is used for is verifying it against the scan
    // the SELECTION was made against — everything between ticking titles and
    // pressing Start (a swapped disc, say) happened without a check until now.
    verify_selection_identity(&req.titles, &req.title_ids, &scanned_ids)?;
    // Which titles to rip — same Selection/resolve_selection the ISO path
    // uses, so a live-drive rip gets the same main-title default and
    // out-of-range filtering.
    let sel = if req.titles.is_empty() {
        fe::Selection::MainMovie
    } else {
        fe::Selection::Titles(req.titles.clone())
    };
    let whole = whole_disc(kind);
    let indices = rip_titles(&disc, &sel)?;
    require_selection(whole, &indices)?;
    let scope = if whole {
        disc_copy_scope(kind, req.raw)
    } else {
        libfreemkv::keys::KeyScope::Titles(indices.clone())
    };
    // KU §2.1 invariant 1: every key this rip reads with, from ONE resolve, up front: Open's,
    // over this same held disc, when it covers the rip; else one seeded with Open's set.
    let set = match open_keys.filter(|k| freemkv_engine::keys::covers_scope(k, &disc, &scope)) {
        Some(set) => {
            use freemkv_engine::Sink as _;
            sink.log(
                fe::Level::Info,
                "keys: the set Open resolved covers this rip; no second resolve",
            );
            note_best_effort(&set, state);
            set
        }
        None => disc_rip_keys(
            &disc,
            held_source(&mut session)?,
            scope.clone(),
            req,
            sink,
            state,
        )?,
    };

    // Decrypted folder: extract the UDF tree off the staged drive into a
    // per-disc subdir (same helper the ISO path uses).
    if matches!(kind, OutKind::DecryptedFolder) {
        crate::rip_keys::gate(&disc, false, Some(&set), &scope)
            .map_err(|e| gui_error(&e, std::path::Path::new(&req.source)))?;
        let reader = held_source(&mut session)?;
        let result = run_extract_folder(req, &disc, reader, &label, &set, sink, state);
        end_drive(session, req.auto_eject, sink);
        return result;
    }

    // True-multipass recovery, or a whole-disc ISO image: recover to a staged
    // ISO via fe::multipass_rip. It's ENCRYPTED (can't attribute sectors to a
    // title), so the mux runs the ordinary iso:// path with the same keys.
    let want_iso = matches!(kind, OutKind::IsoImage);
    if recovery_plan(kind, req.multipass) != DiscPlan::PerTitle {
        // Another label-into-a-path seam (ordinary drive -> ISO rip). Built
        // through `Path::join` rather than string interpolation so the type
        // system carries the boundary.
        let iso_path = std::path::Path::new(&req.dest_dir)
            .join(format!("{}.iso", sanitize_label(&label)))
            .to_string_lossy()
            .into_owned();
        // The user picked title NUMBERS against a scan; the re-scanned staged
        // image may list titles differently if damage dropped a playlist, so
        // `scanned_ids` lets the selection re-resolve by identity.
        let mut job = recovery_job(&req.source, &iso_path, &indices);
        job.raw = recovery_raw(req.multipass, want_iso, req.raw);
        // A decrypting copy reads through the set and refuses up front on anything it
        // lacks (E7026 for Pending forensic keys, KU §5.4); a raw one has no keys at all.
        if !job.raw {
            crate::rip_keys::gate(&disc, false, Some(&set), &scope)
                .map_err(|e| gui_error(&e, std::path::Path::new(&req.source)))?;
            job.keys = Some(set.clone());
        }
        let opts = fe::MultipassOpts {
            max_passes: req.max_passes,
            abort_on_lost_secs: req.abort_lost_secs,
            is_iso_output: want_iso,
            ..Default::default()
        };
        // An MKV deliverable stages only nav/UDF + the chosen titles (never bus-encrypted,
        // AACS BD Pre-recorded 0.953 §3.7) unless a kept, whole image can be made.
        let staging = if want_iso {
            None
        } else {
            fe::mkv_staging_scope(&disc, held_source(&mut session)?, &indices, req.keep_iso)
                .map_err(|e| failed_with("recovery failed", &e))?
        };
        // The job above takes only what to read; this is where the image goes.
        let ours = |map: &fe::Mapfile| match want_iso {
            true => unfinished_copy(map, &disc, job.raw),
            false => staging_image(map, &disc, req.keep_iso && staging.is_none()),
        };
        // Never over an image that is there for a title rip, whatever the switch says: it would
        // be emptied, and deleted after the mux.
        let force = want_iso && req.force;
        let source = std::path::Path::new(&req.source);
        let (plain, former) = (
            std::path::PathBuf::from(&iso_path),
            former_image(req, &disc),
        );
        let (image, replace) = free_image((&plain, &former), source, &ours, force, sink);
        let iso_path = image.to_string_lossy().into_owned();
        if want_iso {
            show_output(state, &iso_path);
        }
        let lock = hold_iso_lock(&image, state)?;
        let size = disc.capacity_bytes;
        let mut image = match RunImage::claim(&image, &ours, replace, size, sink) {
            Ok(image) => image,
            // What is there is not this run's: nothing to guard.
            Err(e) => {
                crate::artifact_lock::release(lock, true);
                return Err(e);
            }
        };
        if !want_iso {
            state.plan_titles(title_sizes(&disc, &indices));
            state.begin_read();
        }
        let mut halted = false;
        let res = (|| -> Result<String, String> {
            // The engine's recovery over the held drive, into the image the app holds the
            // lock on: the sweep, the patch passes, the promotion and the loss gate.
            let plan = fe::Plan {
                source: source_url(&req.source),
                titles: job.selection.clone(),
                raw: job.raw,
                multipass: true,
                ..gui_plan(req, &format!("iso://{iso_path}"))
            };
            let with = fe::RunWith {
                keys: job.keys.clone(),
                held: Some(fe::Held::Disc {
                    disc: &disc,
                    reader: held_source(&mut session)?,
                }),
                passes: Some(opts),
                scope: staging.as_deref(),
                locked: true,
                ..fe::RunWith::default()
            };
            let (result, names) = match fe::run_with(&plan, with, sink) {
                Ok(fe::Report::Image {
                    recovery: Some(r),
                    names,
                    ..
                }) => Ok((r, names)),
                Ok(_) => Err(libfreemkv::Error::StreamUrlInvalid {
                    url: plan.dest.clone(),
                }),
                Err(e) => Err(e),
            }
            .map_err(|e| failed_with("recovery failed", &e))?;
            halted = result.halted;
            // Read phase done: the deliverable (ISO) or the mux source is on disk,
            // so the drive is no longer needed — eject now, exactly like autorip
            // (which ejects at read-complete and muxes from the staged ISO).
            end_drive(session, req.auto_eject, sink);

            // The earlier image comes back, so this run keeps neither an ISO nor progress.
            if image.replacing() && recovery_produced_no_data(result.good_bytes) {
                halted = false;
                let unread = result.unreadable_bytes;
                return Err(crate::disc_copy_verdict::iso_no_data_error(unread));
            }

            // Recovery verdicts are checked for BOTH output kinds, before the
            // want_iso split — the recovered image is kept in every case, so an
            // abort never throws away the read. See `recovery_terminal_result`.
            if let Some(terminal) = recovery_terminal_result(
                result.halted,
                result.aborted_for_loss,
                want_iso,
                &iso_path,
            ) {
                return terminal;
            }

            if want_iso {
                return iso_recovery_result(&result, &iso_path, names.as_ref());
            }

            // Title output: mux the selected titles from the recovered (encrypted, see
            // `recovery_raw`) ISO with this rip's set and the drive's scan.
            if recovery_produced_no_data(result.good_bytes) {
                // A whole image that was there before is not this run's to delete.
                if image.made || staging.is_some() {
                    remove_staging_iso(&iso_path);
                }
                return Err("Recovery produced no readable data — nothing to mux.".into());
            }
            let mux = mux_staged_titles(req, &iso_path, disc, set, &indices, &label, sink, state);
            // The staged image is only disposable once the titles it was staged
            // for actually landed. `state.cancel` is the flag the Stop button
            // sets, read directly rather than inferred from the mux's summary.
            let cancelled = state.cancel.load(std::sync::atomic::Ordering::SeqCst);
            // A scoped staging image is not a disc image, so it is never kept (JUDGEMENT).
            let keep = req.keep_iso && staging.is_none();
            if should_delete_staging_iso(keep, mux.is_ok(), cancelled) {
                remove_staging_iso(&iso_path);
            }
            if let Err(e) = &mux {
                return Err(format!("{e} — the recovered image is kept: {iso_path}"));
            }
            if cancelled {
                return Ok(format!(
                    "Cancelled — the recovered image is kept: {iso_path}"
                ));
            }
            // The mux above reports its own success text (titles written); it has no way
            // to know THIS stage's recovery left residual damage under tolerance, so the
            // note is appended out here instead.
            mux.map(|s| {
                format!(
                    "{s}{}{}",
                    damage_note(&result),
                    staging_not_kept_note(req.keep_iso, staging.is_some())
                )
            })
        })();
        match image.settle() {
            true => release_iso_lock(lock, &res, halted, iso_path.as_ref(), state),
            false => crate::artifact_lock::release(lock, true),
        }
        return res;
    }

    let multi = demux_needs_subdirs(indices.len());
    let naming = naming_plan(req, &disc, &label, sink);
    // What each selected NUMBER refers to on THIS scan, banked before the
    // drive is released. Each title below re-scans, so the index alone doesn't
    // prove the mux is about to read the title picked. See `verify_title_identity`.
    let picked_ids = scanned_ids;
    state.plan_titles(title_sizes(&disc, &indices));
    drop(session);

    // The engine owns the per-title loop (skip/abort policy); we only supply
    // "mux one title" — exactly the ISO path's shape, but each title reopens
    // its own DiscSession off the live drive.
    let written = std::cell::Cell::new(0usize);
    let partial = std::cell::Cell::new(0usize);
    let outcome = fe::run_titles(&indices, !req.titles.is_empty(), sink, |idx| {
        let _bars = TitleBars::start(state, idx);

        // KU §3.3: each title reopens the drive with `open_scan` (no key call) and reads
        // through the rip's one set, after `is_for`. A fresh session per title matches the
        // CLI (the staged reader is consumed by one mux).
        let mut session = match open_scan(
            state,
            disc_target(&req.source),
            cert_sources(&req.keys),
            false,
        )
        .or_else(reopen_stand_in)
        {
            Ok(v) => v,
            // Same bypass as the identity check below: an `Err` returned
            // straight out never reaches the arm that logs a per-title reason,
            // so "no disc in the drive" reaches the user as "Write failed (Other)."
            Err(e) => {
                state
                    .lines
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(format!("Title {}: {}", idx + 1, explain(e.code())));
                return Err(e.into());
            }
        };
        // This is a DIFFERENT scan from the one the selection was made against.
        // Confirm the title still at this index is the one that was picked
        // before muxing it under that number.
        let rescanned: Vec<TitleIdentity> = session
            .disc()
            .map(|d| d.titles.iter().map(TitleIdentity::of).collect())
            .unwrap_or_default();
        // Say it, then stop it. Returning the verdict through `?` alone skips
        // the `Err(e)` arm below — the ONLY place a per-title failure becomes a
        // log line — and the user is told "Write failed (Other)" instead.
        if let Err(msg) = verify_title_identity(picked_ids.get(idx), &rescanned, idx) {
            state
                .lines
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(msg.clone());
            return Err(std::io::Error::other(msg));
        }
        // The rescan must be the disc the set is for, and the set must open this title
        // (KU §3.5, the one gate; CSS from the disc).
        if let Some(d) = session.disc() {
            let title = libfreemkv::keys::KeyScope::Titles(vec![idx]);
            let checked = crate::rip_keys::check_reopened(&set, d)
                .and_then(|()| crate::rip_keys::gate(d, false, Some(&set), &title));
            if let Err(e) = checked {
                let msg = format!("Title {}: {}", idx + 1, explain(e.code()));
                state
                    .lines
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(msg);
                return Err(e.into());
            }
        }
        // Only now: everything above can still refuse the title.
        let mut claim = claim_title(req, kind, &label, idx, multi, &naming, state)
            .inspect_err(|e| title_failed(state, idx, e))?;
        let (dest_url, target) = (claim.url.clone(), claim.target.clone());
        match mux_session_title(req, &mut session, idx, &set, &dest_url, sink) {
            Ok(o) => {
                claim.keep();
                if !o.completed {
                    // Cancelled or truncated: a partial file is on disk — keep
                    // it, don't count it as a full write, and say it's partial.
                    partial.set(partial.get() + 1);
                    state
                        .lines
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(format!(
                            "title {} cancelled — partial output kept: {}",
                            idx + 1,
                            target
                        ));
                    return Ok(());
                }
                {
                    let mut lines = state.lines.lock().unwrap_or_else(|e| e.into_inner());
                    lines.push(format!("title {} -> {}", idx + 1, target));
                    // Completed, but not everything: a lossy export is never
                    // silent. See `lossy_lines`.
                    lines.extend(lossy_lines(&o, &target));
                }
                written.set(written.get() + 1);
                state.titles_done.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            Err(e) => {
                // As on the image path, the claim takes a failed file back.
                title_failed(state, idx, &e);
                Err(e)
            }
        }
    });

    // Single-pass reads each title straight off the drive, so the drive is only
    // free once the whole loop is done — eject here (autorip's auto_eject).
    if req.auto_eject {
        eject_device(&device, sink);
    }

    summarize_outcome(
        &outcome,
        written.get(),
        partial.get(),
        indices.len(),
        &req.dest_dir,
    )
}

/// Mux `indices` out of a staged (raw) image with the rip's set, from the drive's scan:
/// KU §4.3 "GUI multipass: staged raw ISO → mux | Yes | The set from Start is reused for the mux
/// (`open_image_with(Known)` or `Seeded`)". `Seeded` only for Pending forensic keys (§5.4).
#[allow(clippy::too_many_arguments)]
fn mux_staged_titles(
    req: &RipRequest,
    iso_path: &str,
    drive: libfreemkv::Disc,
    set: KeySet,
    indices: &[usize],
    label: &str,
    sink: &UiSink,
    state: &Arc<RunState>,
) -> Result<String, String> {
    use std::sync::atomic::AtomicUsize;
    // J14: "an image mux never rescans when the caller has a scanned disc", so the drive's
    // title numbers (the user's picks) index the set and the image alike.
    let keys = if set.forensic_pending() {
        fe::KeyInput::Seeded(key_factory(&req.keys), set)
    } else {
        fe::KeyInput::Known(set)
    };
    let watch = CancelWatch::new(state);
    let opts = fe::OpenImageOptions {
        keys,
        disc: Some(drive),
        scope: Some(libfreemkv::keys::KeyScope::Titles(indices.to_vec())),
        vid: None,
        halt: Some(watch.halt.clone()),
    };
    let src = fe::ImageSource::Iso(iso_path.into());
    let (opened, trace) = fe::open_image_with_traced(&src, opts);
    drop(watch);
    // A staged image is muxed with the set Start resolved: no source is due a request here.
    log_walk(&trace, None, &req.keys, sink);
    let opened = opened.map_err(|e| key_refusal(&e, src.path(), state))?;
    std::fs::create_dir_all(&req.dest_dir).map_err(io_failure)?;
    let kind = out_kind(&req.format);
    let multi = demux_needs_subdirs(indices.len());
    let naming = naming_plan(req, &opened.disc, label, sink);
    let plan = fe::MuxPlan {
        titles: indices.to_vec(),
        explicit_selection: !req.titles.is_empty(),
        streams: indices
            .iter()
            .map(|&i| (i, stream_selection_for(req, Some(i))))
            .collect(),
        mux: mux_opts(req),
    };
    let claims = Mutex::new(std::collections::HashMap::<usize, std::io::Result<Claim>>::new());
    let dest = |idx: usize| {
        let claim = claim_title(req, kind, label, idx, multi, &naming, state);
        // Without a claim the title must fail: no address at all is one no sink opens.
        let url = (claim.as_ref()).map_or(String::new(), |claim| claim.url.clone());
        let mut claims = claims.lock().unwrap_or_else(|e| e.into_inner());
        claims.insert(idx, claim);
        url
    };
    // The per-title report `mux_selected_titles` makes, from the engine's title events.
    struct Staged<'a> {
        ui: &'a UiSink,
        claims: &'a Mutex<std::collections::HashMap<usize, std::io::Result<Claim>>>,
        /// The last title that got no file, and why.
        unclaimed: Mutex<Option<(usize, std::io::Error)>>,
        written: AtomicUsize,
        partial: AtomicUsize,
    }
    impl fe::Sink for Staged<'_> {
        fn log(&self, level: fe::Level, msg: &str) {
            self.ui.log(level, msg);
        }
        fn progress(&self, p: &fe::Progress) {
            self.ui.progress(p);
        }
        fn should_cancel(&self) -> bool {
            self.ui.should_cancel()
        }
        fn event(&self, e: &fe::Event<'_>) {
            self.ui.event(e);
            let fe::Event::TitleDone { idx, result, .. } = e else {
                return;
            };
            // Dropped at the end of this event: a title that wrote nothing frees its name.
            let claim = (self.claims.lock().unwrap_or_else(|e| e.into_inner())).remove(idx);
            let mut claim = match claim {
                Some(Ok(claim)) => Some(claim),
                // Why there was none, not what the mux made of that.
                Some(Err(e)) => {
                    title_failed(&self.ui.0, *idx, &e);
                    let mut unclaimed = self.unclaimed.lock().unwrap_or_else(|e| e.into_inner());
                    *unclaimed = Some((*idx, e));
                    return;
                }
                None => None,
            };
            let o = match result {
                Ok(o) => o,
                Err(e) => return title_failed(&self.ui.0, *idx, e),
            };
            if o.halted && !o.output_opened {
                return title_failed(&self.ui.0, *idx, &libfreemkv::Error::Halted.into());
            }
            if let Some(claim) = &mut claim
                && (o.completed || o.output_opened)
            {
                claim.keep();
            }
            let target = (claim.as_ref()).map_or("", |claim| claim.target.as_str());
            let mut lines = self.ui.0.lines.lock().unwrap_or_else(|e| e.into_inner());
            if !o.completed {
                self.partial.fetch_add(1, Ordering::Relaxed);
                lines.push(format!(
                    "title {} cancelled — partial output kept: {target}",
                    idx + 1
                ));
                return;
            }
            lines.push(format!("title {} -> {target}", idx + 1));
            lines.extend(lossy_lines(o, target));
            self.written.fetch_add(1, Ordering::Relaxed);
            self.ui.0.titles_done.fetch_add(1, Ordering::Relaxed);
        }
    }
    let staged = Staged {
        ui: sink,
        claims: &claims,
        unclaimed: Mutex::new(None),
        written: AtomicUsize::new(0),
        partial: AtomicUsize::new(0),
    };
    let mut outcome = fe::mux_image_titles(&opened, &plan, &dest, &staged);
    // The mux of a title without a file failed for its empty address: say why it had none.
    let unclaimed = (staged.unclaimed.lock().unwrap_or_else(|e| e.into_inner())).take();
    if let Some((idx, e)) = unclaimed
        && let fe::RipOutcome::Failed {
            title_index,
            code,
            kind,
            ..
        } = &mut outcome
        && *title_index == idx
        && *code == Some(libfreemkv::error::E_STREAM_URL_INVALID)
    {
        (*code, *kind) = (fe::error_code(&e), e.kind());
    }
    summarize_outcome(
        &outcome,
        staged.written.load(Ordering::Relaxed),
        staged.partial.load(Ordering::Relaxed),
        indices.len(),
        &req.dest_dir,
    )
}

/// What a disc is looked up on TMDB as: the typed name, else its own label, with a typed
/// year the match must then agree with. Empty: nothing to look up.
pub(crate) fn tmdb_query(
    operator: &freemkv_engine::metadata::MediaMetadata,
    volume_id: &str,
) -> String {
    let name = match operator.title.trim() {
        "" => volume_id.trim(),
        typed => typed,
    };
    match operator.year {
        year @ 1000..=9999 if !name.is_empty() => format!("{name} ({year})"),
        _ => name.to_string(),
    }
}

/// The entry TMDB is sure `query` ([`tmdb_query`]) names: the disc page's lookup and the
/// rip's own.
pub(crate) fn tmdb_match(
    client: &freemkv_engine::metadata::tmdb::Client,
    query: &str,
) -> Result<Option<TmdbResult>, TmdbProblem> {
    use freemkv_engine::metadata::tmdb;
    match client.lookup(query) {
        Ok(found) => Ok(found
            .filter(|found| tmdb::is_confident_match(query, &found.title, found.year))
            .map(clean_entry)),
        Err(_) => Err(client.problem().unwrap_or(TmdbProblem::Unreadable)),
    }
}

/// Whether `found` may name a disc of the `chosen` Kind: a chosen one rules out the other.
pub(crate) fn tmdb_kind_fits(
    chosen: Option<freemkv_engine::metadata::MediaKind>,
    found: &TmdbResult,
) -> bool {
    chosen.is_none_or(|kind| kind == found.media_type)
}

/// A TMDB entry with its texts made safe to show and to name files with. Anyone can edit
/// them there: no control characters, and none that reorder or hide the text around them.
pub(crate) fn clean_entry(mut found: TmdbResult) -> TmdbResult {
    found.title = sanitize_display(&found.title);
    found.overview = sanitize_display(&found.overview);
    found
}

/// [`clean_entry`] for a season's episode names.
pub(crate) fn clean_episodes(mut episodes: Vec<TmdbEpisode>) -> Vec<TmdbEpisode> {
    for episode in &mut episodes {
        episode.name = sanitize_display(&episode.name);
    }
    episodes
}

/// What a rip asks TMDB for itself: the sure match for a query, and a season's episodes by
/// series id and season. A seam, so tests never reach the network.
struct AskTmdb<'a> {
    lookup: &'a dyn Fn(&str) -> Result<Option<TmdbResult>, TmdbProblem>,
    season: &'a dyn Fn(u64, u16) -> Vec<TmdbEpisode>,
}

/// Each title's output name below `dest_dir`, without extension: a film's or disc's from
/// its typed or matched title, a TV roster's episode names, and with "Organize into
/// Movies/TV folders" every title under its library folders (`/`-separated). A title
/// missing from the map takes the filename template with the disc label. No name is one that
/// is already there: see [`number_names`].
fn naming_plan(
    req: &RipRequest,
    disc: &libfreemkv::Disc,
    label: &str,
    sink: &UiSink,
) -> std::collections::HashMap<usize, String> {
    let key = req.tv_naming.as_ref().map_or("", |n| n.api_key.as_str());
    let client = freemkv_engine::metadata::tmdb::Client::new(key, sink);
    let ask = AskTmdb {
        lookup: &|query| tmdb_match(&client, query),
        season: &|id, season| clean_episodes(client.season_episodes(id, season)),
    };
    naming_plan_with(req, disc, label, sink, &ask)
}

// `naming_plan` over what answers for TMDB.
fn naming_plan_with(
    req: &RipRequest,
    disc: &libfreemkv::Disc,
    label: &str,
    sink: &UiSink,
    tmdb: &AskTmdb,
) -> std::collections::HashMap<usize, String> {
    // The titles the run resolves to: the ticked ones, or the main film.
    let titles = match req.titles.is_empty() {
        true => rip_titles(disc, &fe::Selection::MainMovie).unwrap_or_default(),
        false => req.titles.clone(),
    };
    let out = OutDir::of_run(req, sink);
    let plan = plan_names(req, disc, label, (&titles, &out), sink, tmdb);
    let own = |idx: usize| match out_kind(&req.format) {
        OutKind::File(_) => (plan.names.get(&idx).cloned())
            .unwrap_or_else(|| title_basename(&req.filename_template, label, idx + 1)),
        _ => track_folder(idx),
    };
    let own: Vec<(usize, String)> = titles.iter().map(|&idx| (idx, own(idx))).collect();
    let mut names = plan.names;
    let of = (Some(disc), label);
    names.extend(number_names(req, &out, own, of, plan.taken, sink));
    names
}

/// Why a run's files are not called what they would be, for the log.
#[derive(Default)]
struct Taken {
    why: Vec<String>,
    /// The system would not say whether a name is taken.
    refused: bool,
    /// What names them instead.
    using: &'static str,
}

impl Taken {
    fn by(&mut self, why: &str, using: &'static str) {
        self.why.push(why.to_string());
        self.using = using;
    }

    // [`by`](Self::by) for a name that was looked for: `why` holds if it is there.
    fn looked(&mut self, look: &Look, why: &str, using: &'static str) {
        match look {
            Look::Refused(e) => {
                self.refused = true;
                self.by(&format!("the system would not look for it ({e})"), using);
            }
            Look::Taken | Look::Free => self.by(why, using),
        }
    }
}

// `name` with a run's number, ` (2)` and up; the first try has none.
fn numbered(name: &str, n: u32) -> String {
    match n {
        0 | 1 => name.to_string(),
        n => format!("{name} ({n})"),
    }
}

// The folder a title's tracks go to when there is more than one title.
fn track_folder(idx: usize) -> String {
    format!("t{:02}", idx + 1)
}

/// The last step of naming a run: when any of its `own` names is taken, all of them with the
/// first ` (2)`, ` (3)`… that is free for every one. Empty when they are free as they are.
/// Track files take the number on their folder. With `req.force` a file of just that name is
/// the disc's own, to be replaced: by now no name still stands that a title's file has.
/// Says once which names the run uses and why, `taken` included. `label` is the disc's, or a
/// container's stem.
fn number_names(
    req: &RipRequest,
    out: &OutDir,
    own: Vec<(usize, String)>,
    (disc, label): (Option<&libfreemkv::Disc>, &str),
    mut taken: Taken,
    sink: &UiSink,
) -> std::collections::HashMap<usize, String> {
    let dir = out.dir;
    let free = |from: u32, held: &dyn Fn(&str) -> bool| {
        let fits = |n: &u32| own.iter().all(|(_, name)| !held(&numbered(name, *n)));
        (from..=u32::MAX).find(fits).unwrap_or(u32::MAX)
    };
    let (n, end) = match out_kind(&req.format) {
        OutKind::File(ext) => {
            let file = |name: &str| format!("{name}.{ext}");
            let own_file = |name: &str| req.force && out.spells(&file(name));
            let held = |name: &str| matches!(out.look(&file(name)), Look::Taken) && !own_file(name);
            let n = free(1, &held);
            let mut replaces = sink.0.replaces.lock().unwrap_or_else(|e| e.into_inner());
            for (_, name) in &own {
                let name = numbered(name, n);
                if own_file(&name) {
                    replaces.insert(format!("{}/{name}.{ext}", req.dest_dir));
                }
            }
            (n, format!(".{ext}"))
        }
        OutKind::Demux(_) if tracks_replace(req, label) => (1, String::new()),
        OutKind::Demux(_) => {
            // One title's tracks go straight into the output folder, if none are there.
            let alone = !demux_needs_subdirs(own.len());
            let held = |name: &str| !out.stopped() && folder_in_use(&dir.join(name));
            let n = match alone && !holds_tracks(dir, disc, own.first().map(|own| own.0)) {
                true => 1,
                false => free(1 + u32::from(alone), &held),
            };
            (n, String::new())
        }
        OutKind::DecryptedFolder => {
            // A disc folder is never unpacked into itself, by any spelling of its path.
            let source = std::fs::canonicalize(&req.source)
                .ok()
                .filter(|p| p.is_dir());
            let is_source = |to: &std::path::Path| {
                (source.as_ref()).is_some_and(|source| {
                    std::fs::canonicalize(to).is_ok_and(|to| source.starts_with(to))
                })
            };
            let held = |name: &str| {
                let exact = dir.join(name);
                let own = || req.force && out.spells(name) && !is_source(&exact);
                match std::fs::symlink_metadata(&exact) {
                    Ok(_) => folder_in_use(&exact) && !own(),
                    Err(_) => out.holds_in_any_case(name),
                }
            };
            (free(1, &held), String::new())
        }
        // An image is named with its mapfile: `free_image`.
        OutKind::IsoImage => return Default::default(),
    };
    if n > 1 {
        let why = match taken.why.is_empty() {
            true => "a file with that name already exists",
            false => "a file named after the disc label already exists",
        };
        taken.by(why, "a number");
    }
    let name = own.first().map_or("", |(_, name)| name.as_str());
    if !taken.why.is_empty() {
        let more = match own.len() {
            0 | 1 => String::new(),
            len => format!(" and {} more", len - 1),
        };
        fe::Sink::log(
            sink,
            fe::Level::Warn,
            &format!(
                "Name {}: {}. Using {} instead: {}{end}{more}",
                match taken.refused {
                    true => "not usable",
                    false => "already taken",
                },
                taken.why.join(", "),
                taken.using,
                numbered(name, n)
            ),
        );
    }
    match n > 1 {
        true => (own.into_iter())
            .map(|(idx, name)| (idx, numbered(&name, n)))
            .collect(),
        false => Default::default(),
    }
}

/// Whether a run's track files replace what has their names. From an image the library can name
/// them after the playlist, and many discs have a `00800.mpls`: so only with "Overwrite existing
/// files" on, in an output folder that itself is named after this disc, or this container.
fn tracks_replace(req: &RipRequest, label: &str) -> bool {
    let folder = std::path::Path::new(&req.dest_dir).file_name();
    req.force && folder.is_some_and(|folder| folder == sanitize_label(label).as_str())
}

// Whether a title's track folder has something in it. One that cannot be looked at is left to
// `Claim`, which never replaces anything.
fn folder_in_use(path: &std::path::Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|found| {
        let empty = |mut inside: std::fs::ReadDir| inside.next().is_none();
        !found.is_dir() || !std::fs::read_dir(path).is_ok_and(empty)
    })
}

// Whether `dir` itself holds track or chapter files named as the library (its private
// `demux_sink`) names those of `disc`'s title `idx`: `{base} t00 …`, `{base} chapters.xml`.
// Without a disc the base is not known before the source is opened, so anybody's count.
fn holds_tracks(
    dir: &std::path::Path,
    disc: Option<&libfreemkv::Disc>,
    idx: Option<usize>,
) -> bool {
    let base = |name: &str| {
        let safe = |c: char| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        };
        name.chars().map(safe).collect::<String>().to_lowercase() + " "
    };
    // Its meta title, its volume id or the title's playlist, by the source; "title" without any.
    let bases: Option<Vec<String>> = disc.map(|disc| {
        let title = idx.and_then(|idx| disc.titles.get(idx));
        (disc.meta_title.iter())
            .chain([&disc.volume_id])
            .chain(title.map(|title| &title.playlist))
            .filter(|name| !name.is_empty())
            .map(|name| base(name))
            .chain([base("title")])
            .collect()
    });
    let numbered_track = |name: &str| {
        name.match_indices(" t").any(|(at, _)| {
            let rest = name[at + 2..].trim_start_matches(|c: char| c.is_ascii_digit());
            name.len() - at - 2 - rest.len() >= 2 && rest.starts_with([' ', '.'])
        })
    };
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| {
            let name = e.file_name().to_string_lossy().to_lowercase();
            let ours =
                (bases.as_ref()).is_none_or(|all| all.iter().any(|base| name.starts_with(base)));
            ours && (name.ends_with(" chapters.xml") || numbered_track(&name))
        })
}

/// A title's output, made just before its mux and never over one it may not replace: libfreemkv
/// truncates the file it opens, so it is given an empty one that this run created, or one the
/// user asked to replace. Unless [`keep`](Self::keep) is called, dropping it takes back what
/// it made: a title that wrote nothing, however it ended, leaves its name free for the next.
struct Claim {
    url: String,
    target: String,
    made: Made,
    kept: bool,
}

enum Made {
    File,
    Folder,
    /// The earlier file that is to be replaced, as it was: the mux empties it as it opens it.
    Replaced(OutputStamp),
    /// A folder that was there, or the output folder itself.
    Nothing,
}

impl Claim {
    // Claims `target` (`title_dest`'s, with its sink URL) or, if something took the name since
    // the run was planned, that name with a number of its own. With `replace`, what has the
    // name was there then and gives way.
    fn new(
        kind: OutKind,
        dest_dir: &str,
        (url, target): (String, String),
        replace: bool,
    ) -> std::io::Result<Self> {
        use std::io::ErrorKind::AlreadyExists;
        let scheme = match kind {
            OutKind::File(scheme) | OutKind::Demux(scheme) => scheme,
            OutKind::DecryptedFolder => "dir",
            OutKind::IsoImage => "iso",
        };
        let file = matches!(kind, OutKind::File(_));
        if !file && std::path::Path::new(&target) == std::path::Path::new(dest_dir) {
            let made = Made::Nothing;
            return Ok(Claim {
                url,
                target,
                made,
                kept: false,
            });
        }
        make_parent(target.trim_end_matches('/'));
        let end = match file {
            true => format!(".{scheme}"),
            false => "/".to_string(),
        };
        let stem = target.strip_suffix(&end).unwrap_or(&target);
        for n in 1..=u32::MAX {
            let target = format!("{}{end}", numbered(stem, n));
            let made = match file {
                true => std::fs::File::create_new(&target).map(|_| Made::File),
                false => std::fs::create_dir(&target).map(|()| Made::Folder),
            };
            let made = match made {
                Err(e) if e.kind() == AlreadyExists => {
                    let there = std::path::Path::new(&target);
                    let replace = replace && n == 1;
                    match file {
                        true if replace && there.is_file() => Made::Replaced(output_stamp(&target)),
                        false if replace && there.is_dir() => Made::Nothing,
                        false if !folder_in_use(there) => Made::Nothing,
                        _ => continue,
                    }
                }
                made => made?,
            };
            let url = format!("{scheme}://{target}");
            return Ok(Claim {
                url,
                target,
                made,
                kept: false,
            });
        }
        Err(AlreadyExists.into())
    }

    // The mux wrote something worth keeping here, whole or partial.
    fn keep(&mut self) {
        self.kept = true;
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        match self.made {
            _ if self.kept => {}
            Made::File => remove_failed_output(&self.target, None),
            // Untouched it is still the earlier rip; emptied it is this run's failure.
            Made::Replaced(before) => remove_failed_output(&self.target, before),
            // Only when empty: tracks a failed title did write stay, as they always have.
            Made::Folder => {
                let _ = std::fs::remove_dir(&self.target);
            }
            Made::Nothing => {}
        }
    }
}

// Title `idx`'s output claimed for its mux, and shown on the progress page.
fn claim_title(
    req: &RipRequest,
    kind: OutKind,
    label: &str,
    idx: usize,
    multi: bool,
    naming: &std::collections::HashMap<usize, String>,
    state: &RunState,
) -> std::io::Result<Claim> {
    let dest = title_dest(req, kind, label, idx, multi, naming);
    // A file must have been found by `number_names`, and is never the source.
    let replace = req.force
        && match kind {
            OutKind::Demux(_) => tracks_replace(req, label),
            OutKind::File(_) => {
                let (from, to) = (
                    std::path::Path::new(&req.source),
                    std::path::Path::new(&dest.1),
                );
                let replaces = state.replaces.lock().unwrap_or_else(|e| e.into_inner());
                replaces.contains(&dest.1) && !crate::file_identity::same_file(Some(from), to)
            }
            _ => true,
        };
    let claim = Claim::new(kind, &req.dest_dir, dest, replace)?;
    match kind {
        OutKind::Demux(_) => show_output(state, &tracks_in(&claim.target)),
        _ => show_output(state, &claim.target),
    }
    Ok(claim)
}

// The output row for track files, which the library names: the folder they go to.
fn tracks_in(folder: &str) -> String {
    format!("{folder} (per-track files)")
}

// The progress page's output row: what the run really writes, number included.
fn show_output(state: &RunState, output: &str) {
    *state
        .output_target
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(output.to_string());
}

// Why title `idx` was not written, in the run's log.
fn title_failed(state: &RunState, idx: usize, e: &std::io::Error) {
    let why = describe_failure(fe::error_code(e), e.kind());
    state
        .lines
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(format!("Title {}: {why}", idx + 1));
}

// What names the files of a run of `titles`, before any number: see `naming_plan`.
fn plan_names(
    req: &RipRequest,
    disc: &libfreemkv::Disc,
    label: &str,
    (titles, out): (&[usize], &OutDir),
    sink: &UiSink,
    tmdb: &AskTmdb,
) -> NamePlan {
    use freemkv_engine::metadata::MediaKind;
    let Some(naming) = req.tv_naming.as_ref() else {
        return NamePlan::default();
    };
    let OutKind::File(ext) = out_kind(&req.format) else {
        return NamePlan::default();
    };
    // The roster's numbers must still mean the titles the tree showed.
    let roster_holds = !naming.roster.is_empty()
        && req.titles.iter().any(|idx| naming.roster.contains(idx))
        && naming.roster.iter().all(|&idx| {
            req.title_ids.get(idx) == disc.titles.get(idx).map(TitleIdentity::of).as_ref()
        });
    let ask = !naming.api_key.trim().is_empty();
    if !roster_holds && !naming.organize && !ask && !naming.names_the_disc() {
        return NamePlan::default();
    }
    let mut naming = naming.clone();
    if !roster_holds {
        naming.roster.clear();
    }
    // TMDB is optional: a confident match adds names, a title, a year and an unknown kind.
    if ask && naming.found.is_none() {
        // As the disc page decides it, so Start never names a disc the page would not.
        let query = tmdb_query(&naming.operator, &disc_label(disc));
        let answer = match query.is_empty() {
            true => Ok(None),
            false => (tmdb.lookup)(&query),
        };
        let nameless = match answer {
            Ok(found) => {
                let kind = naming.operator.kind;
                naming.found = found.filter(|found| tmdb_kind_fits(kind, found));
                "No confident TMDB match; naming from the disc details".to_string()
            }
            // Nothing was looked through, so there may well be one.
            Err(problem) => {
                let problem = crate::ui::problem_text(problem);
                format!("{problem} Naming from the disc details")
            }
        };
        if naming.found.is_none() {
            fe::Sink::log(sink, fe::Level::Info, &nameless);
        }
    }
    if let Some(found) = &naming.found {
        fe::Sink::log(
            sink,
            fe::Level::Info,
            &format!("Naming from TMDB: {}", tmdb_heading(found)),
        );
        let season = naming.meta(label).season.unwrap_or(1);
        let have = (naming.episodes.as_ref()).is_some_and(|(s, e)| *s == season && !e.is_empty());
        if ask && !have && found.media_type == MediaKind::Tv && !naming.roster.is_empty() {
            naming.episodes = Some((season, (tmdb.season)(found.tmdb_id, season)));
        }
    }
    let template = &req.filename_template;
    let plan = name_titles(&naming, template, label, titles, Some((out, ext)));
    if plan.overflow {
        fe::Sink::log(
            sink,
            fe::Level::Warn,
            "TV episode number exceeds the supported range; using the filename template",
        );
    }
    plan
}

impl TvNamingRequest {
    /// Whether the disc has a better name than its label: typed, matched, or a typed year.
    pub fn names_the_disc(&self) -> bool {
        self.found.is_some() || !self.operator.title.trim().is_empty() || self.operator.year > 0
    }

    /// What the disc is: the operator's details over the match over the label.
    pub fn meta(&self, label: &str) -> freemkv_engine::metadata::MediaMetadata {
        use freemkv_engine::metadata::MediaMetadata;
        let matched = self.found.as_ref().map(MediaMetadata::from);
        let mut meta = MediaMetadata::resolve(&self.operator, matched.as_ref(), &[label]);
        if meta.title.trim().is_empty() {
            meta.title = label.to_string();
        }
        meta
    }
}

/// A TMDB entry in one line: `Title (Year)`, or the title alone with no year.
pub fn tmdb_heading(found: &freemkv_engine::metadata::tmdb::TmdbResult) -> String {
    let title = crate::strings::sanitize_display(found.title.trim());
    match found.year {
        0 => title,
        year => format!("{title} ({year})"),
    }
}

/// What a rip's files are called ([`name_titles`]).
#[derive(Default)]
struct NamePlan {
    /// Each named title's output name below the destination, without extension.
    names: std::collections::HashMap<usize, String>,
    /// The roster's `(season, episode, episode name)` per title.
    episodes: std::collections::HashMap<usize, (u16, u16, String)>,
    /// The episode numbers run past what is supported, so none was used.
    overflow: bool,
    /// The better names that would have replaced a file.
    taken: Taken,
}

/// The folder a rip writes to, to see which names in it, `/`-separated below it, are taken.
/// Each folder is listed once, for all the names of a run: on a network share that is slow.
struct OutDir<'a> {
    dir: &'a std::path::Path,
    /// The run's Stop. A stopped run writes nothing, so it looks for no name any more: all are
    /// free. `None` where that answer would be acted on.
    stop: Option<&'a AtomicBool>,
    lists: std::cell::RefCell<std::collections::HashMap<std::path::PathBuf, Listing>>,
}

/// A folder's names, each as it is spelled and as [`folded`].
type Listing = std::rc::Rc<Vec<(String, String)>>;

// `name` as two files' names are compared: names apart only in case are one name everywhere, as
// they are on macOS and Windows, and so are those apart only in characters nobody sees.
fn folded(name: &str) -> String {
    sanitize_display(name).to_lowercase()
}

enum Look {
    Free,
    Taken,
    /// The system would not say, for the reason it gave: another name is better, if there is one.
    Refused(String),
}

impl<'a> OutDir<'a> {
    fn new(dir: &'a std::path::Path, stop: Option<&'a AtomicBool>) -> Self {
        OutDir {
            dir,
            stop,
            lists: Default::default(),
        }
    }

    // The folder of `req`, whose run `sink` is.
    fn of_run(req: &'a RipRequest, sink: &'a UiSink) -> Self {
        OutDir::new(std::path::Path::new(&req.dest_dir), Some(&sink.0.cancel))
    }

    fn stopped(&self) -> bool {
        self.stop.is_some_and(|stop| stop.load(Ordering::Relaxed))
    }

    // What `dir`, this folder or one below it, holds. One that is not there holds nothing.
    fn list(&self, dir: &std::path::Path) -> Listing {
        if let Some(list) = self.lists.borrow().get(dir) {
            return list.clone();
        }
        let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
        let names = entries.take_while(|_| !self.stopped()).map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let key = folded(&name);
            (name, key)
        });
        let list = Listing::new(names.collect());
        self.lists
            .borrow_mut()
            .insert(dir.to_path_buf(), list.clone());
        list
    }

    // Whether `dir` holds `name`, each part of it compared with what `of` takes of an entry.
    fn holds(&self, dir: &std::path::Path, name: &str, of: fn(&(String, String)) -> &str) -> bool {
        let (part, rest) = match name.split_once('/') {
            Some((part, rest)) => (part, Some(rest)),
            None => (name, None),
        };
        (self.list(dir).iter()).any(|entry| {
            of(entry) == part && rest.is_none_or(|rest| self.holds(&dir.join(&entry.0), rest, of))
        })
    }

    // Whether `name` is there, spelled exactly so. On macOS and Windows a path also opens a
    // file whose name is in another case, which is another name's file.
    fn spells(&self, name: &str) -> bool {
        self.holds(self.dir, name, |entry| &entry.0)
    }

    // Whether `name` is there with any part of it in another case.
    fn holds_in_any_case(&self, name: &str) -> bool {
        self.holds(self.dir, &folded(name), |entry| &entry.1)
    }

    // The file system answers for its own rules, and the listing for [`folded`].
    fn look(&self, name: &str) -> Look {
        if self.stopped() {
            return Look::Free;
        }
        match std::fs::symlink_metadata(self.dir.join(name)) {
            Ok(_) => Look::Taken,
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Look::Refused(e.to_string()),
            Err(_) if self.holds_in_any_case(name) => Look::Taken,
            Err(_) => Look::Free,
        }
    }

    // The first of the files `{stem}.{ext}` that is not free, as it looked.
    fn first_held<'n>(
        &self,
        stems: impl IntoIterator<Item = &'n String>,
        ext: &str,
    ) -> Option<Look> {
        let mut looks = (stems.into_iter()).map(|stem| self.look(&format!("{stem}.{ext}")));
        looks.find(|look| !matches!(look, Look::Free))
    }
}

// The names `naming` gives `titles`, from what it holds: no network. With `out`, a run about
// to write there and its files' extension, no name from a title takes an existing file's; a
// preview has none.
fn name_titles(
    naming: &TvNamingRequest,
    template: &str,
    label: &str,
    titles: &[usize],
    out: Option<(&OutDir, &str)>,
) -> NamePlan {
    use freemkv_engine::metadata::{MediaKind, MediaMetadata, episode_numbers, tmdb};
    use std::collections::HashMap;
    let meta = naming.meta(label);
    let roster = &naming.roster;
    let mut plan = NamePlan::default();
    if !roster.is_empty() && meta.kind == Some(MediaKind::Tv) {
        let season = meta.season.unwrap_or(1);
        match episode_numbers(roster.len(), meta.disc, meta.episode_start) {
            Ok(first) => {
                let show = (naming.found.as_ref()).is_some_and(|f| f.media_type == MediaKind::Tv);
                let episodes = match &naming.episodes {
                    Some((of, episodes)) if show && *of == season => episodes.as_slice(),
                    _ => &[],
                };
                let place = |leaf: String| match naming.organize {
                    true => library_path(&meta, &leaf, false),
                    false => leaf,
                };
                // This rip's episodes under any name: numbered only, or the old desktop's.
                let ticked = |idx: &usize| titles.contains(idx);
                let mut also: Vec<String> =
                    tv_names_from_roster(roster, &meta.title, season, first, &[])
                        .into_iter()
                        .filter(|(idx, _)| ticked(idx))
                        .map(|(_, leaf)| place(leaf))
                        .collect();
                let legacy = legacy_episode_stems(roster.len(), &meta.title, season, first);
                also.extend(
                    (roster.iter().zip(legacy))
                        .filter(|(idx, _)| ticked(idx))
                        .map(|(_, stem)| stem),
                );
                let names = tv_names_from_roster(roster, &meta.title, season, first, episodes)
                    .into_iter()
                    .map(|(idx, leaf)| (idx, place(leaf)))
                    .collect();
                let held = out.and_then(|out| episodes_held(out, &names, titles, &also));
                match held {
                    None => plan.names = names,
                    Some(look) => {
                        let why = "an episode file with that name already exists";
                        plan.taken.looked(&look, why, "the filename template");
                    }
                }
                plan.episodes = (roster.iter().copied())
                    .zip(tmdb::numbered_episode_names(roster.len(), episodes, first))
                    .map(|(idx, e)| (idx, (season, e.episode, e.name)))
                    .collect();
            }
            Err(_) => plan.overflow = true,
        }
    }
    // Every other title takes the template, under the disc's better name when it has one,
    // and inside the library folders with those on. A movie ripped alone is then the
    // folder's `Title (Year)` file.
    let named_in = |folder: &MediaMetadata, of: &[usize], title: &str, year: u16, single: bool| {
        let name = |&idx: &usize| {
            let leaf = titled_basename(template, title, year, idx + 1);
            match naming.organize {
                true => (idx, library_path(folder, &leaf, single)),
                false => (idx, leaf),
            }
        };
        of.iter().map(name).collect::<HashMap<usize, String>>()
    };
    let from_template = |of: &[usize], title: &str, year: u16, single: bool| {
        named_in(&meta, of, title, year, single)
    };
    let episodes: Vec<String> = (titles.iter())
        .filter_map(|idx| plan.names.get(idx))
        .map(|name| name.to_lowercase())
        .collect();
    // A template can spell an episode's name; case apart is one file on macOS and Windows.
    let meets_an_episode = |names: &HashMap<usize, String>| {
        (names.values()).any(|name| episodes.contains(&name.to_lowercase()))
    };
    let rest: Vec<usize> = (titles.iter().copied())
        .filter(|idx| !plan.names.contains_key(idx))
        .collect();
    let single = titles.len() == 1;
    let mut names = from_template(&rest, &meta.title, meta.year, single);
    // Discs of one set share a title, not a label: the whole run goes back to the label rather
    // than write over the last disc's files. The names tell, not the title: a label spelled
    // like it still gives neither the film's year nor its library name.
    let by_label = from_template(&rest, label, 0, false);
    let own = MediaMetadata {
        title: label.to_string(),
        year: 0,
        ..naming.operator.clone()
    };
    let own = MediaMetadata::resolve(&own, None, &[label]);
    let titled = names != by_label && names != named_in(&own, &rest, label, 0, single);
    let clash = "a title's name is also an episode's";
    let meets = titled && meets_an_episode(&names);
    let look = (out.filter(|_| titled && !meets))
        .and_then(|(out, ext)| out.first_held(names.values(), ext));
    if meets {
        plan.taken.by(clash, "the disc label");
    } else if let Some(look) = &look {
        let why = "a file named after the title already exists";
        plan.taken.looked(look, why, "the disc label");
    }
    if meets || look.is_some() {
        names = by_label;
    }
    if meets_an_episode(&names) {
        plan.taken.by(clash, "the disc label for every title");
        // The label spells it too: only the template's own numbers tell every title apart.
        plan.names = from_template(titles, label, 0, false);
        plan.episodes.clear();
    } else if naming.organize || naming.names_the_disc() {
        plan.names.extend(names);
    }
    plan
}

/// The files a rip of `titles` will write, as far as is known before it runs.
#[derive(Default)]
pub struct PlannedFiles {
    /// Each title's file below the destination, in run order; empty for any output that is
    /// not one file per title.
    pub files: Vec<String>,
    /// Each episode's `S01E05 · Name` (or just `S01E05`) by title index.
    pub episodes: std::collections::HashMap<usize, String>,
}

/// Preview the names the rip will use. It is drawn on the UI thread, so the disk is not read:
/// a name that is already taken, which the rip then changes, is not seen here.
pub fn planned_files(
    naming: Option<&TvNamingRequest>,
    format: &str,
    template: &str,
    volume_id: &str,
    titles: &[usize],
) -> PlannedFiles {
    let OutKind::File(ext) = out_kind(format) else {
        return PlannedFiles::default();
    };
    let label = if volume_id.is_empty() {
        "disc"
    } else {
        volume_id
    };
    let plan = naming.map_or_else(NamePlan::default, |naming| {
        name_titles(naming, template, label, titles, None)
    });
    let file = |idx: &usize| {
        let base = plan.names.get(idx).cloned();
        let base = base.unwrap_or_else(|| title_basename(template, label, idx + 1));
        format!("{base}.{ext}")
    };
    let episode = |(idx, (season, number, name)): (usize, (u16, u16, String))| {
        let name = crate::strings::sanitize_display(name.trim());
        let code = format!("S{season:02}E{number:02}");
        match name.is_empty() {
            true => (idx, code),
            false => (idx, format!("{code} · {name}")),
        }
    };
    PlannedFiles {
        files: titles.iter().map(file).collect(),
        episodes: plan.episodes.into_iter().map(episode).collect(),
    }
}

/// The delivered episode name: the engine's `Show S01E01 - Name` / `Show S01E01` format
/// (`metadata::episode_leaf`), made safe by [`sanitize_label`] instead of the engine's
/// ASCII-only sanitizer, so a non-Latin show or episode name survives.
fn episode_file_leaf(show: &str, season: u16, episode: u16, name: &str) -> String {
    let (show, name) = (show.trim(), name.trim());
    sanitize_label(&match name.is_empty() {
        true => format!("{show} S{season:02}E{episode:02}"),
        false => format!("{show} S{season:02}E{episode:02} - {name}"),
    })
}

/// `layout::relative_path`'s library layout under the destination, each component made
/// safe by [`sanitize_label`] (non-Latin letters kept), without extension and
/// `/`-separated: TV is `Show (Year)/Season NN/leaf`; a movie or unknown kind is
/// `Title (Year)/Title (Year)` when `single`, else `Title (Year)/leaf`.
fn library_path(
    meta: &freemkv_engine::metadata::MediaMetadata,
    leaf: &str,
    single: bool,
) -> String {
    let title = meta.title.trim();
    let folder = sanitize_label(&match meta.year {
        0 => title.to_string(),
        year => format!("{title} ({year})"),
    });
    match meta.kind {
        Some(freemkv_engine::metadata::MediaKind::Tv) => format!(
            "{folder}/Season {:02}/{}",
            meta.season.unwrap_or(1),
            sanitize_label(leaf)
        ),
        _ if single => format!("{folder}/{folder}"),
        _ => format!("{folder}/{}", sanitize_label(leaf)),
    }
}

// The old desktop's episode names, `Show_S01E01[ - Name]`: a re-rip must not duplicate them.
fn legacy_episode_stems(count: usize, show: &str, season: u16, first: u16) -> Vec<String> {
    (0..count)
        .map(|i| {
            let episode = first.saturating_add(u16::try_from(i).unwrap_or(u16::MAX));
            sanitize_label(&format!("{}_S{season:02}E{episode:02}", show.trim()))
        })
        .collect()
}

// Disc-order numbering is a guess: if any target (a `wanted` title's name, or an `also`
// name such as `Show_S01E01`, as `{stem}.{ext}` or `{stem} - *.{ext}`) is not free, all of it
// is dropped for the filename template rather than truncate or duplicate a file.
fn episodes_held(
    (out, ext): (&OutDir, &str),
    names: &std::collections::HashMap<usize, String>,
    wanted: &[usize],
    also: &[String],
) -> Option<Look> {
    // Whether `stem`'s folder holds `{leaf} - *.{ext}`.
    let named = |stem: &String| {
        let (dir, leaf) = match stem.rsplit_once('/') {
            Some((dir, leaf)) => (out.dir.join(dir), leaf),
            None => (out.dir.to_path_buf(), stem.as_str()),
        };
        let (prefix, suffix) = (folded(&format!("{leaf} - ")), format!(".{ext}"));
        let names = out.list(&dir);
        (names.iter()).any(|(_, name)| name.starts_with(&prefix) && name.ends_with(&suffix))
    };
    let wanted = names.iter().filter(|(idx, _)| wanted.contains(idx));
    let targets = wanted.map(|(_, stem)| stem).chain(also);
    out.first_held(targets, ext)
        .or_else(|| also.iter().any(named).then_some(Look::Taken))
}

fn tv_names_from_roster(
    roster: &[usize],
    show: &str,
    season: u16,
    first: u16,
    episodes: &[freemkv_engine::metadata::tmdb::Episode],
) -> std::collections::HashMap<usize, String> {
    let assignments =
        freemkv_engine::metadata::tmdb::numbered_episode_names(roster.len(), episodes, first);
    roster
        .iter()
        .copied()
        .zip(assignments)
        .map(|(idx, assignment)| {
            (
                idx,
                episode_file_leaf(show, season, assignment.episode, &assignment.name),
            )
        })
        .collect()
}

// An organized title's library folders, made before its file is opened. A failure
// surfaces as that title's own output error.
fn make_parent(target: &str) {
    if let Some(dir) = std::path::Path::new(target).parent() {
        let _ = std::fs::create_dir_all(dir);
    }
}

/// Title `idx`'s sink URL and the path the log names, for a file or demux output.
fn title_dest(
    req: &RipRequest,
    kind: OutKind,
    label: &str,
    idx: usize,
    multi: bool,
    naming: &std::collections::HashMap<usize, String>,
) -> (String, String) {
    match kind {
        OutKind::File(scheme) => {
            let base = naming
                .get(&idx)
                .cloned()
                .unwrap_or_else(|| title_basename(&req.filename_template, label, idx + 1));
            let out = format!("{}/{}.{}", req.dest_dir, base, scheme);
            (format!("{scheme}://{out}"), out)
        }
        OutKind::Demux(scheme) => {
            let dir = match naming.get(&idx) {
                Some(folder) => format!("{}/{folder}/", req.dest_dir),
                None if multi => format!("{}/{}/", req.dest_dir, track_folder(idx)),
                None => format!("{}/", req.dest_dir),
            };
            (format!("{scheme}://{dir}"), dir)
        }
        // Whole-disc kinds are handled by their own callers.
        OutKind::DecryptedFolder | OutKind::IsoImage => unreachable!(),
    }
}

/// Mux title `idx` live off a reopened drive through the rip's set: an engine title run over
/// the held session, its progress, output opening and Stop through the Sink.
fn mux_session_title(
    req: &RipRequest,
    session: &mut libfreemkv::DiscSession,
    idx: usize,
    set: &libfreemkv::keys::KeyRing,
    dest: &str,
    sink: &UiSink,
) -> std::io::Result<libfreemkv::MuxOutcome> {
    let plan = title_plan(req, &source_url(&req.source), dest, idx, req.raw);
    let with = fe::RunWith {
        keys: Some(set.clone()),
        held: Some(fe::Held::Session(session)),
        // The live arm keeps this title's own ticks: one union built before the loop wrote
        // tracks unticked under this title whenever a sibling title shared the PID.
        title: title_options(req, Some(idx)),
        ..fe::RunWith::default()
    };
    stopped_before_output(run_title(&plan, with, sink))
}

// The app's plan for title `idx` of `source` (a URL) into `dest`.
fn title_plan(req: &RipRequest, source: &str, dest: &str, idx: usize, raw: bool) -> fe::Plan {
    fe::Plan {
        source: source.to_string(),
        titles: fe::Selection::Titles(vec![idx]),
        raw,
        multipass: false,
        ..gui_plan(req, dest)
    }
}

// A title run's options for title `idx`: its ticked streams, read errors fatal, 64-sector reads.
fn title_options(req: &RipRequest, idx: Option<usize>) -> fe::TitleOptions {
    fe::TitleOptions {
        selection: Some(stream_selection_for(req, idx)),
        skip_errors: false,
        batch_sectors: 64,
        default_audio_language: req.default_audio_language.clone(),
    }
}

#[cfg(test)]
type TestMux = dyn FnMut(&fe::Plan) -> std::io::Result<libfreemkv::MuxOutcome>;

#[cfg(test)]
thread_local! {
    /// What muxes the titles on this thread, for an ending no real mux can be timed to have.
    static TEST_MUX: std::cell::RefCell<Option<Box<TestMux>>> =
        const { std::cell::RefCell::new(None) };
}

// Run a title plan; the mux's outcome, or the error it failed with as the library reports it.
fn run_title(
    plan: &fe::Plan,
    with: fe::RunWith<'_>,
    sink: &UiSink,
) -> std::io::Result<libfreemkv::MuxOutcome> {
    #[cfg(test)]
    if let Some(muxed) = TEST_MUX.with(|t| t.borrow_mut().as_mut().map(|mux| mux(plan))) {
        return muxed;
    }
    match fe::run_with(plan, with, sink) {
        Ok(fe::Report::Title { outcome }) => Ok(outcome),
        Ok(_) => Err(libfreemkv::Error::StreamUrlInvalid {
            url: plan.dest.clone(),
        }
        .into()),
        Err(e) => Err(e.into()),
    }
}

// What was at a path before a title's mux: length and mtime, `None` when absent.
type OutputStamp = Option<(u64, Option<std::time::SystemTime>)>;

fn output_stamp(path: &str) -> OutputStamp {
    let m = std::fs::metadata(path).ok()?;
    Some((m.len(), m.modified().ok()))
}

// Remove the file a failed mux left at `path`, unless it is the one `before` saw untouched:
// an error before the output opened must not delete an earlier rip.
fn remove_failed_output(path: &str, before: OutputStamp) {
    if output_stamp(path) != before {
        let _ = std::fs::remove_file(path);
    }
}

// A Stop that ended a mux before its output opened is a stop, not a kept partial file.
fn stopped_before_output(
    r: std::io::Result<libfreemkv::MuxOutcome>,
) -> std::io::Result<libfreemkv::MuxOutcome> {
    match r {
        Ok(o) if o.halted && !o.output_opened => Err(libfreemkv::Error::Halted.into()),
        r => r,
    }
}

#[cfg(test)]
#[path = "engine_stalled_mount_tests.rs"]
pub(crate) mod stalled_mount;

#[cfg(test)]
#[path = "engine_run_state_poison_tests.rs"]
mod run_state_poison_tests;

// The engine→front-end outcome contract: run_titles emits NoKey/Failed in
// freemkv-engine, and this crate reports each as an Err, never as an Ok success.
#[cfg(test)]
#[path = "engine_outcome_summary_tests.rs"]
mod outcome_summary_tests;

#[cfg(test)]
#[path = "engine_verdict_and_explain_tests.rs"]
mod verdict_and_explain_tests;

#[cfg(test)]
#[path = "engine_key_summary_tests.rs"]
mod key_summary_tests;

// disc_details builds the multi-line disc summary the log pane/CLI show.
// Every branch is reachable only behind a scanned disc, so a mutant that
// dropped the VID line passed; tested against a synthetic disc instead.
#[cfg(test)]
#[path = "engine_disc_details_tests.rs"]
mod disc_details_tests;

#[cfg(test)]
#[path = "engine_selection_tests.rs"]
mod selection_tests;

// The routing and per-title wiring decisions a rip makes before it touches
// a drive: is_disc_source, stream_selection_for, title_index and friends —
// pure over &str/&RipRequest, but wrong in ways that are not cosmetic.
#[cfg(test)]
#[path = "engine_routing_tests.rs"]
mod routing_tests;

// ── Every disc-derived string that reaches a GUI row is display-sanitised. ──
// Round 2 found two missed fields (`playlist`, `language`); test is driven from an
// ENUMERATION of the untrusted fields, forcing a new one to be added here.
#[cfg(test)]
#[path = "engine_display_sanitisation_tests.rs"]
mod display_sanitisation_tests;

#[cfg(test)]
#[path = "engine_held_eject_tests.rs"]
mod held_eject_tests;

#[cfg(test)]
#[path = "engine_pure_helper_tests.rs"]
mod pure_helper_tests;

#[cfg(test)]
#[path = "engine_ku_gui_tests.rs"]
mod ku_gui_tests;

#[cfg(test)]
#[path = "engine_held_drive_tests.rs"]
mod held_drive_tests;

#[cfg(test)]
#[path = "engine_cov_tests.rs"]
mod cov_tests;

#[cfg(test)]
#[path = "engine_cov2_tests.rs"]
mod cov2_tests;
