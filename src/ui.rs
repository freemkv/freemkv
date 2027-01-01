//! Platform-neutral UI model.
//!
//! Everything a shell needs to *decide* lives here; a shell only *draws*.
//! No widget type, no AppKit/Win32 — this file compiles and is tested on any
//! platform (its only `cfg`s are test seams), which is what stops a bug fixed
//! on one shell from surviving on the other.
//!
//! The rule: if a change to this file would need mirroring in `mac.rs` or
//! `windows.rs`, the split is wrong.

use crate::engine::{Scanned, TitleStreams};
use std::cell::RefCell;

#[path = "ui_tmdb.rs"]
mod tmdb_match;
pub(crate) use tmdb_match::problem_text;
pub use tmdb_match::{Poster, SEARCH_RESULTS, SearchView, tmdb_labels};

// ── the title tree ────────────────────────────────────────────────────────

/// A row in the title tree. Owned here so both shells render identical text.
pub struct Node {
    pub type_s: String,
    pub desc: String,
    /// Whether this row carries a checkbox — decided by the scan, not by
    /// re-matching the display string here.
    checkable: bool,
    pub checked: RefCell<bool>,
    /// Whether ticking the row's title ticks it too: the language preferences keep it.
    kept: bool,
    pub children: Vec<usize>,
    pub info: String,
    /// Transport PID for audio/subtitle rows; `None` elsewhere.
    pub pid: Option<u16>,
    /// Canonical disc title index — NOT the tree position.
    pub title_idx: usize,
    /// Arena index of the row whose tick this row shows (see [`Node::mirrors`]).
    mirror: Option<usize>,
    /// The Length and Size cells, empty where the row has none ([`title_cells`]).
    pub length: String,
    pub size: String,
    /// The Language cell, empty but on audio and subtitle rows.
    pub lang: String,
    /// The Item, Format and Notes cells ([`crate::engine::Row`]).
    pub item: String,
    pub format: String,
    pub notes: String,
}

impl Node {
    /// The arena index of the row this one mirrors, if it is no choice of its own.
    ///
    /// The DVD MPEG-2 multichannel extension row: "Its checkbox is **disabled and mirrors
    /// the base**" (mpg-output-design v5 §3). It shows its base's tick, is never
    /// [`checkable`](Node::checkable), and its PID is never sent as a selection.
    pub fn mirrors(&self) -> Option<usize> {
        self.mirror
    }

    /// Whether this row carries a checkbox.
    ///
    /// Taken from the scan, NOT re-derived from the display string: matching
    /// on `type_s` meant the engine and the tree each decided separately what
    /// is selectable, and a renamed row type would silently grow or lose a
    /// checkbox.
    pub fn checkable(&self) -> bool {
        self.checkable
    }
}

// ── preferred languages ───────────────────────────────────────────────────

/// The user's default language sets, from Settings ▸ Selection.
///
/// THREE independent sets, not one list with modifiers. "German & Spanish
/// audio, only German subtitles, and forced only if in English" is one request,
/// and it needs all three to be separate: forced subtitles translate signs and
/// foreign dialogue for someone listening in the dub, so the language you want
/// them in is not the language you want full subtitles in.
///
/// Each set is a SET, not a priority chain — every track matching ANY listed
/// language is kept, so "German & Spanish audio" keeps both.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LangPrefs {
    pub presentation_language: Option<String>,
    pub audio: Vec<String>,
    pub subtitles: Vec<String>,
    /// Independent of `subtitles`, never a narrowing of it.
    pub forced: Vec<String>,
    /// Keep no regular subtitles at all (the selection bar's "None" and "Forced only").
    pub no_subtitles: bool,
    /// Keep no forced subtitles either (the selection bar's "None").
    pub no_forced: bool,
}

impl LangPrefs {
    /// Parse the three persisted strings.
    ///
    /// Separators are `,` and `;` only — NOT whitespace: a language may be
    /// given by name and plenty of names have a space in them ("Modern Greek",
    /// "Simplified Chinese"). Blank entries are dropped, so "de,,es" and
    /// trailing commas are harmless. Tags are kept verbatim — resolving a name
    /// or a 639-1/2T/2B/3 code is the engine's job, not ours.
    pub fn parse(audio: &str, subtitles: &str, forced: &str) -> Self {
        LangPrefs {
            presentation_language: None,
            audio: split_langs(audio),
            subtitles: split_langs(subtitles),
            forced: split_langs(forced),
            no_subtitles: false,
            no_forced: false,
        }
    }

    /// The preferences as persisted in Settings.
    pub fn from_settings(s: &crate::settings::Settings) -> Self {
        let mut p = Self::parse(&s.audio_langs, &s.sub_langs, &s.forced_sub_langs);
        p.presentation_language =
            (!s.presentation_language.trim().is_empty()).then(|| s.presentation_language.clone());
        match s.subtitle_mode.as_str() {
            "none" => {
                p.no_subtitles = true;
                p.no_forced = true;
            }
            "forced" => {
                p.no_subtitles = true;
                p.no_forced = false;
            }
            _ => {}
        }
        p
    }

    /// The persisted `subtitle_mode` for these flags: the inverse of the
    /// mapping in [`LangPrefs::from_settings`]. (No regular subtitles but
    /// forced dropped is not a state the bar produces; it reads as "all".)
    pub fn subtitle_mode(&self) -> &'static str {
        match (self.no_subtitles, self.no_forced) {
            (true, true) => "none",
            (true, false) => "forced",
            _ => "all",
        }
    }

    /// No preference expressed at all — the tree is built exactly as before.
    pub fn is_empty(&self) -> bool {
        self.audio.is_empty()
            && self.subtitles.is_empty()
            && self.forced.is_empty()
            && !self.no_subtitles
            && !self.no_forced
    }
}

/// The selection bar's subtitle choices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubPick {
    All,
    None,
    /// Forced subtitles only, whatever their language.
    Forced,
    /// Toggle one language (regular and forced subtitles in it).
    Lang(String),
}

/// The title mode that follows the disc's Kind: the main feature for a Movie, the episodes
/// for TV, and the engine's main-film-or-episodes guess while the Kind is unknown.
pub const AUTOMATIC: &str = "Automatic";

/// Stored title modes, in menu order. The Kind (Auto / Movie / TV) decides between a main
/// feature and episodes; these only say how much of the disc to take.
pub const PICK_TITLES: &[&str] = &[AUTOMATIC, "Longest title", "All titles", "No titles"];

/// A saved or requested title mode in today's terms (#99). The modes 1.8.10 and earlier
/// stored, "Main film / episodes", "Main film only" and "Episodes", are all Automatic now:
/// the Kind says whether that means the main feature or the episodes. Anything else
/// unknown is Automatic too.
pub fn migrate_title_mode(mode: &str) -> &'static str {
    PICK_TITLES
        .iter()
        .copied()
        .find(|m| *m == mode)
        .unwrap_or(AUTOMATIC)
}

// A title choice's label in the active locale.
fn pick_title_label(mode: &str) -> String {
    match mode {
        "Longest title" => crate::strings::get("gui.set.sel_longest"),
        "All titles" => crate::strings::get("gui.set.sel_all"),
        "No titles" => crate::strings::get_or("gui.pick.none", "None"),
        _ => crate::strings::get_or("gui.pick.automatic", "Automatic"),
    }
}

// Add `code` to `list`, or take it out if it is there (matched as a language, not as text).
fn toggle_code(list: &mut Vec<String>, code: &str) {
    match list.iter().position(|c| same_language(c, code)) {
        Some(i) => {
            list.remove(i);
        }
        None => list.push(code.to_string()),
    }
}

fn split_langs(s: &str) -> Vec<String> {
    s.split([',', ';'])
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

/// The titles `selection` ticks by itself under `prefs`' audio and presentation languages: the
/// engine's executable pick. A selection that needs review ticks nothing.
pub fn automatic_titles(
    model: &freemkv_engine::SelectionModel<'_>,
    selection: &freemkv_engine::Selection,
    prefs: &LangPrefs,
) -> Vec<usize> {
    model
        .select(
            selection,
            &lang_filter(&prefs.audio),
            prefs.presentation_language.as_deref(),
        )
        .unwrap_or_default()
}

// The Settings default a main-window title mode is remembered as (#99), or `None` to keep
// the saved one. A mode Settings offers is remembered as itself; "No titles" is not, as it
// is a one-off clearing of the ticks, not a default for every disc.
fn saved_selection(mode: &str) -> Option<&'static str> {
    enum_options("selection")
        .into_iter()
        .map(|(canon, _)| canon)
        .find(|canon| *canon == mode)
}

// The title mode, language preferences and minimum title length an opened disc starts with.
// A mode an earlier version saved reads as Automatic (`migrate_title_mode`).
fn open_picks(settings: &crate::settings::Settings) -> (String, LangPrefs, f64) {
    let mode = match migrate_title_mode(&settings.selection) {
        "No titles" => AUTOMATIC,
        mode => mode,
    }
    .to_string();
    let min_secs = settings.min_title_secs.trim().parse::<f64>().unwrap_or(0.0);
    (mode, LangPrefs::from_settings(settings), min_secs)
}

// The titles an opened source's tree ticks under the settings' picks: what the preflight
// checks (none ticked: the main title).
fn open_preflight_titles(sc: &Scanned, settings: &crate::settings::Settings) -> Vec<usize> {
    let (mode, prefs, min_secs) = open_picks(settings);
    let kind = DiscDetails::default().resolved_kind(&sc.volume_id);
    Tree::from_scan_as(sc, &mode, min_secs, &prefs, kind).ticked_titles()
}

// What an open keys under `settings`: the titles its tree will tick.
fn open_ticks(settings: &crate::settings::Settings) -> impl Fn(&Scanned) -> Vec<usize> + use<> {
    let settings = settings.clone();
    move |sc| open_preflight_titles(sc, &settings)
}

/// An empty list means "no preference", which the engine spells `All`.
fn lang_filter(tags: &[String]) -> freemkv_engine::StreamFilter {
    if tags.is_empty() {
        freemkv_engine::StreamFilter::All
    } else {
        freemkv_engine::StreamFilter::Langs(tags.to_vec())
    }
}

// Resolve one class's PIDs, falling back to "keep everything in this class" when the preference
// matched nothing that IS there.
fn class_or_fallback(f: freemkv_engine::PidFilter, all: &[u16]) -> Vec<u16> {
    match f {
        freemkv_engine::PidFilter::All => all.to_vec(),
        freemkv_engine::PidFilter::Only(p) if p.is_empty() => all.to_vec(),
        freemkv_engine::PidFilter::Only(p) => p,
    }
}

// Which of ONE title's stream PIDs the preferences keep. Reuses freemkv-engine's language
// matcher via resolve_stream_selection_forced.
fn preferred_pids(
    rows: &[&crate::engine::Row],
    prefs: &LangPrefs,
) -> std::collections::HashSet<u16> {
    use freemkv_engine::{StreamFilter, SubtitleFilter, resolve_stream_selection_forced};

    let mut title = libfreemkv::DiscTitle::empty();
    let (mut all_audio, mut all_normal, mut all_forced) = (Vec::new(), Vec::new(), Vec::new());
    for r in rows {
        let Some(pid) = r.pid else { continue };
        match r.type_s.as_str() {
            "Audio" => {
                all_audio.push(pid);
                title
                    .streams
                    .push(libfreemkv::Stream::Audio(libfreemkv::AudioStream {
                        pid,
                        codec: libfreemkv::Codec::Unknown(0),
                        channels: libfreemkv::AudioChannels::Unknown,
                        language: r.lang.as_str().into(),
                        sample_rate: libfreemkv::SampleRate::Unknown,
                        secondary: false,
                        purpose: libfreemkv::LabelPurpose::Normal,
                        label: Default::default(),
                    }));
            }
            // Everything else that carries a PID is a subtitle: the scan gives
            // audio and subtitle rows PIDs and nothing else, and video (always
            // kept) has none.
            _ => {
                if r.forced {
                    all_forced.push(pid);
                } else {
                    all_normal.push(pid);
                }
                title
                    .streams
                    .push(libfreemkv::Stream::Subtitle(libfreemkv::SubtitleStream {
                        pid,
                        codec: libfreemkv::Codec::Unknown(0),
                        language: r.lang.as_str().into(),
                        forced: r.forced,
                        qualifier: libfreemkv::LabelQualifier::None,
                        codec_data: None,
                    }));
            }
        }
    }

    let none = || SubtitleFilter::split(StreamFilter::None, StreamFilter::None);
    let mut out: std::collections::HashSet<u16> = std::collections::HashSet::new();

    // Audio. An unresolvable tag (a typo) is not a reason to strip the audio:
    // fall back to keeping the class, like a language that simply isn't there.
    let audio = match resolve_stream_selection_forced(&title, &lang_filter(&prefs.audio), &none()) {
        Ok(sel) => class_or_fallback(sel.audio, &all_audio),
        Err(_) => all_audio.clone(),
    };
    out.extend(audio);

    // Non-forced subtitles, matched only against the `subtitles` set.
    let normal = resolve_stream_selection_forced(
        &title,
        &StreamFilter::None,
        &SubtitleFilter::split(lang_filter(&prefs.subtitles), StreamFilter::None),
    );
    if !prefs.no_subtitles {
        out.extend(match normal {
            Ok(sel) => class_or_fallback(sel.subtitle, &all_normal),
            Err(_) => all_normal.clone(),
        });
    }

    // Forced subtitles have no fallback, unlike audio/normal subs: missing them
    // is normal, but wrong-language ones auto-display during playback, worse
    // than none. Unmatched pref keeps nothing; empty pref (All) keeps everything.
    let forced = resolve_stream_selection_forced(
        &title,
        &StreamFilter::None,
        &SubtitleFilter::split(StreamFilter::None, lang_filter(&prefs.forced)),
    );
    if prefs.no_forced {
        return out;
    }
    out.extend(match forced {
        Ok(sel) => match sel.subtitle {
            // No preference expressed — keep the class, as before.
            freemkv_engine::PidFilter::All => all_forced.clone(),
            // A preference that matched nothing keeps nothing. See above.
            freemkv_engine::PidFilter::Only(p) => p,
        },
        // An unresolvable tag lands here. Keeping none is the safe direction
        // for the same reason: no forced subtitles is a normal file, whereas
        // five unwanted ones auto-display over the picture.
        Err(_) => Vec::new(),
    });

    out
}

/// Tri-state for a title row: some streams on, none, or all.
#[derive(PartialEq, Debug, Clone, Copy)]
pub enum Check {
    Off,
    On,
    Mixed,
}

/// The tree plus the selection state, with no widgets attached.
#[derive(Default)]
pub struct Tree {
    pub arena: Vec<Node>,
    pub roots: Vec<usize>,
    // Preserve the model's authored episode order without reordering display rows.
    episode_order: Vec<usize>,
    /// Why the title choice could not tick a proven selection by itself, if it could not.
    pub review: Option<TreeReview>,
    /// The rows as last drawn ([`Tree::rows`]).
    drawn: RefCell<Arc<Vec<Row>>>,
}

/// A title choice the disc does not prove: the reason, and (for a TV disc's episodes) the
/// engine's suggestion. The operator's ticks are the confirmation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeReview {
    pub reason: freemkv_engine::SelectionReviewReason,
    /// A suggested episode set, in suggested episode order. `suggested` is ticked; with
    /// none and several `clusters`, nothing is.
    pub suggestion: Option<(Vec<usize>, Vec<Vec<usize>>)>,
}

impl TreeReview {
    /// The banner over the tree, naming the reason.
    pub fn banner(&self) -> String {
        use freemkv_engine::SelectionReviewReason as R;
        let reason = match self.reason {
            R::MissingEpisodeRoster => crate::strings::get_or(
                "gui.review.missing_roster",
                "This disc does not list its episodes.",
            ),
            R::IncompleteEpisodeRoster => crate::strings::get_or(
                "gui.review.incomplete_roster",
                "This disc's episode list is incomplete.",
            ),
            R::ConflictingEpisodeRoster => crate::strings::get_or(
                "gui.review.conflicting_roster",
                "This disc's episode list contradicts itself.",
            ),
            R::InvalidEpisodeRoster => crate::strings::get_or(
                "gui.review.invalid_roster",
                "This disc's episode list is invalid.",
            ),
        };
        let advice = match &self.suggestion {
            Some((suggested, _)) if !suggested.is_empty() => crate::strings::get_or(
                "gui.review.suggested",
                "Suggested episodes — check the ticks and order before ripping",
            ),
            Some((_, clusters)) if !clusters.is_empty() => crate::strings::get_or(
                "gui.review.clusters",
                "Possible episode sets are marked in Notes — tick the episodes to rip",
            ),
            _ => crate::strings::get_or("gui.review.tick", "Tick the titles to rip"),
        };
        format!("{reason} {advice}")
    }
}

// The Notes marks of a suggestion: each suggested title's episode position, else each
// cluster's set number, and each alternate's original.
fn suggestion_marks(
    suggested: &[usize],
    clusters: &[Vec<usize>],
    alternates: &[freemkv_engine::Alternate],
) -> std::collections::HashMap<usize, String> {
    let mut marks = std::collections::HashMap::new();
    if suggested.is_empty() {
        for (set, members) in clusters.iter().enumerate() {
            for &title in members {
                let mark = crate::strings::get_or("gui.review.set", "Set {set}")
                    .replace("{set}", &(set + 1).to_string());
                marks.insert(title, mark);
            }
        }
    } else {
        for (k, &title) in suggested.iter().enumerate() {
            let mark = crate::strings::get_or("gui.review.episode", "Suggested episode {n}")
                .replace("{n}", &(k + 1).to_string());
            marks.insert(title, mark);
        }
    }
    for alt in alternates {
        let mark = crate::strings::get_or("gui.review.alternate", "Alternate of {title}")
            .replace("{title}", &crate::engine::title_item(alt.of));
        marks.entry(alt.index).or_insert(mark);
    }
    marks
}

/// The least a suggested episode runs: a desktop minimum title length, floored here.
pub const EPISODE_MIN_SECS: f64 = 600.0;

// Does the minimum-title-length filter keep this title? ONE predicate shared by row display and
// "Default selection" ticking, so they can't disagree.
fn title_visible(duration_secs: f64, min_eff: f64) -> bool {
    !(duration_secs > 0.0 && duration_secs < min_eff)
}

impl Tree {
    /// Build from an engine scan. An empty scan yields an empty tree.
    ///
    /// `sel_mode` is the "Default selection" setting; it decides which titles start checked.
    /// `min_secs` hides titles shorter than it (known, non-zero duration), but never so
    /// aggressively the list is empty. `prefs` ranks equivalent language presentations and
    /// narrows checked stream rows; a category matching nothing retains available streams
    /// rather than producing silent output — see `preferred_pids`.
    // The shells always know a kind; the binary's copy of this module leaves this unused.
    #[allow(dead_code)]
    pub fn from_scan(sc: &Scanned, sel_mode: &str, min_secs: f64, prefs: &LangPrefs) -> Self {
        Self::from_scan_as(sc, sel_mode, min_secs, prefs, None)
    }

    /// [`Tree::from_scan`] for a disc of `kind`. The kind is authoritative for
    /// [`AUTOMATIC`]: Movie ticks the main feature; TV takes the engine's episode
    /// resolution (a proven roster is ticked as before; without one, the suggested set is
    /// ticked in its order, or, with several, nothing, the sets marked in Notes, and
    /// [`Tree::review`] says to check it); an unknown kind takes the engine's
    /// main-film-or-episodes guess. Longest title, All titles and No titles ignore the kind.
    pub fn from_scan_as(
        sc: &Scanned,
        sel_mode: &str,
        min_secs: f64,
        prefs: &LangPrefs,
        kind: Option<freemkv_engine::metadata::MediaKind>,
    ) -> Self {
        use freemkv_engine::metadata::MediaKind;
        let explicit = match migrate_title_mode(sel_mode) {
            "All titles" => Some(freemkv_engine::Selection::All),
            "No titles" => Some(freemkv_engine::Selection::Titles(Vec::new())),
            "Longest title" => Some(freemkv_engine::Selection::Longest),
            _ => None,
        };
        // Select against the full evidence snapshot before applying visibility. Hiding the
        // main feature must not promote an unrelated title. Review candidates remain
        // available for manual ticking, but never become automatic executable choices.
        let audio = lang_filter(&prefs.audio);
        let presentation = prefs.presentation_language.as_deref();
        // Episodes run in their play order; a main film and the explicit modes need none.
        let episodes_mode = explicit.is_none() && kind != Some(MediaKind::Movie);
        let mut review = None;
        let automatic = if explicit.is_none() && kind == Some(MediaKind::Tv) {
            match sc.selection_model.resolve_episodes(
                &audio,
                presentation,
                min_secs.max(EPISODE_MIN_SECS),
            ) {
                freemkv_engine::Resolved::Run { titles, .. } => titles,
                freemkv_engine::Resolved::Confirm {
                    suggested,
                    clusters,
                    alternates,
                    reason,
                } => {
                    let marks = suggestion_marks(&suggested, &clusters, &alternates);
                    // Several sets tick nothing; their titles still run in play order.
                    let order = if suggested.is_empty() {
                        clusters.concat()
                    } else {
                        suggested.clone()
                    };
                    let review = Some(TreeReview {
                        reason,
                        suggestion: Some((suggested.clone(), clusters)),
                    });
                    return Self::build(sc, min_secs, prefs, suggested, order, review, marks);
                }
            }
        } else {
            let picked = match explicit {
                Some(selection) => sc.selection_model.select(&selection, &audio, presentation),
                None if kind == Some(MediaKind::Movie) => sc.selection_model.select(
                    &freemkv_engine::Selection::MainMovie,
                    &audio,
                    presentation,
                ),
                None => sc.selection_model.main_or_episodes(&audio, presentation),
            };
            picked.unwrap_or_else(|r| {
                review = Some(TreeReview {
                    reason: r.reason,
                    suggestion: None,
                });
                Vec::new()
            })
        };
        let order = if episodes_mode {
            automatic.clone()
        } else {
            Vec::new()
        };
        Self::build(
            sc,
            min_secs,
            prefs,
            automatic,
            order,
            review,
            Default::default(),
        )
    }

    // The tree of `sc`'s rows with `automatic` ticked (where shown) and every title row's
    // Notes led by its `marks`.
    fn build(
        sc: &Scanned,
        min_secs: f64,
        prefs: &LangPrefs,
        automatic: Vec<usize>,
        episode_order: Vec<usize>,
        review: Option<TreeReview>,
        marks: std::collections::HashMap<usize, String>,
    ) -> Self {
        let titles: Vec<(usize, f64)> = sc
            .rows
            .iter()
            .filter(|r| r.depth == 1 && r.type_s == "Title")
            .map(|r| (r.title, r.duration_secs))
            .collect();
        let min_eff = if titles.iter().any(|(_, d)| *d >= min_secs) {
            min_secs
        } else {
            0.0
        };
        let visible: std::collections::HashSet<usize> = titles
            .iter()
            .filter(|(_, d)| title_visible(*d, min_eff))
            .map(|(i, _)| *i)
            .collect();
        let selected: std::collections::HashSet<usize> = automatic
            .into_iter()
            .filter(|i| visible.contains(i))
            .collect();

        // Which stream PIDs the language preferences keep, per canonical title index; empty
        // without a preference. For unticked titles too: a hand tick keeps the same tracks.
        let mut streams: std::collections::HashMap<usize, Vec<&crate::engine::Row>> =
            Default::default();
        let narrowed = |r: &&crate::engine::Row| r.depth >= 2 && visible.contains(&r.title);
        for r in sc.rows.iter().filter(|r| !prefs.is_empty() && narrowed(r)) {
            streams.entry(r.title).or_default().push(r);
        }
        let keep: std::collections::HashMap<usize, std::collections::HashSet<u16>> = streams
            .iter()
            .map(|(ti, rows)| (*ti, preferred_pids(rows, prefs)))
            .collect();

        let mut arena: Vec<Node> = Vec::new();
        let mut roots = Vec::new();
        let mut last_title: Option<usize> = None;
        let mut last_group: Option<usize> = None;
        let mut skip_title = false;
        for r in &sc.rows {
            match r.depth {
                0 => skip_title = false,
                1 => {
                    // Hide a too-short title (and everything under it).
                    skip_title = r.type_s == "Title" && !title_visible(r.duration_secs, min_eff);
                    if skip_title {
                        continue;
                    }
                }
                _ => {
                    if skip_title {
                        continue;
                    }
                }
            }
            let idx = arena.len();
            let (length, size) = title_cells(r);
            // Every painted cell passes one sanitizer: disc bytes never reorder, hide or forge text.
            let cell = crate::strings::sanitize_display;
            let notes = match marks.get(&r.title) {
                Some(mark) if r.depth == 1 && r.notes.is_empty() => mark.clone(),
                Some(mark) if r.depth == 1 => format!("{mark} · {}", r.notes),
                _ => r.notes.clone(),
            };
            arena.push(Node {
                type_s: r.type_s.clone(),
                desc: cell(&r.desc),
                checkable: r.checkable,
                checked: RefCell::new(r.depth == 1 && selected.contains(&r.title)),
                kept: true,
                children: vec![],
                info: r.info.clone(),
                pid: r.pid,
                title_idx: r.title,
                mirror: None,
                length,
                size,
                lang: stream_language(&r.lang),
                item: cell(&r.item),
                format: cell(&r.format),
                notes: cell(&notes),
            });
            match r.depth {
                0 => roots.push(idx),
                1 => {
                    if let Some(&root) = roots.first() {
                        arena[root].children.push(idx);
                    }
                    last_title = Some(idx);
                }
                3.. => {
                    if let Some(g) = last_group {
                        arena[g].children.push(idx);
                    }
                }
                _ => {
                    last_group = Some(idx);
                    if let Some(t) = last_title {
                        // A mirror row names its base by PID; the base is a sibling
                        // declared before it (libfreemkv places the extension after it).
                        arena[idx].mirror = r.mirrors.and_then(|base| {
                            arena[t]
                                .children
                                .iter()
                                .copied()
                                .find(|&c| arena[c].pid == Some(base) && arena[c].checkable)
                        });
                        arena[t].children.push(idx);
                        // A stream row starts checked when its TITLE does, narrowed by
                        // language preferences if the PID isn't one they keep. A row
                        // with no PID (video) is never narrowed: it's always retained.
                        arena[idx].kept = match (r.pid, keep.get(&r.title)) {
                            (Some(pid), Some(set)) => set.contains(&pid),
                            _ => true,
                        };
                        let on = *arena[t].checked.borrow() && arena[idx].kept;
                        *arena[idx].checked.borrow_mut() = on;
                    }
                }
            }
        }
        Tree {
            arena,
            roots,
            episode_order,
            review,
            drawn: Default::default(),
        }
    }

    // The rows as the shells draw them. Their text is fixed once the tree is built, so a
    // redraw only looks at the ticks again.
    fn rows(&self) -> Arc<Vec<Row>> {
        let mut drawn = self.drawn.borrow_mut();
        if drawn.len() != self.arena.len() {
            let row = |(index, n): (usize, &Node)| Row {
                index,
                depth: match n.type_s.as_str() {
                    _ if self.roots.contains(&index) => 0,
                    "Title" => 1,
                    "Chapter" => 3,
                    _ => 2,
                },
                type_s: n.type_s.clone(),
                desc: n.desc.clone(),
                length: n.length.clone(),
                size: n.size.clone(),
                lang: n.lang.clone(),
                item: n.item.clone(),
                format: n.format.clone(),
                notes: n.notes.clone(),
                check: None,
                check_enabled: n.checkable(),
            };
            *drawn = Arc::new(self.arena.iter().enumerate().map(row).collect());
        }
        for (i, n) in self.arena.iter().enumerate() {
            let shows = if n.checkable() { Some(i) } else { n.mirrors() };
            let check = shows.map(|i| self.check_state(i));
            if drawn[i].check != check {
                Arc::make_mut(&mut drawn)[i].check = check;
            }
        }
        Arc::clone(&drawn)
    }

    /// Tick state for a row: the row's OWN flag decides `Off`, its checkable
    /// children decide `On` vs `Mixed`.
    ///
    /// The two halves answer two different questions: for a title the own flag is "rip this
    /// title" (what [`Tree::ticked_titles`] collects), while the children are "which of its
    /// tracks". `Off` means, exactly, "this will not be ripped". A ticked title with no ticked
    /// tracks is `Mixed`: it IS being ripped, and not all of it.
    pub fn check_state(&self, i: usize) -> Check {
        let n = &self.arena[i];
        if !*n.checked.borrow() {
            return Check::Off;
        }
        // A leaf, and a title with NO checkable children (a video-only title,
        // since `stream_rows` marks video rows uncheckable) have nothing that
        // could narrow them, so a ticked one is fully ticked.
        let all_on = n
            .children
            .iter()
            .filter(|&&c| self.arena[c].checkable())
            .all(|&c| *self.arena[c].checked.borrow());
        if all_on { Check::On } else { Check::Mixed }
    }

    /// What a CLICK on row `i`'s tick box does.
    ///
    /// This is a decision, so it lives here and not in a shell — both shells previously
    /// computed their own answer and disagreed on what a mixed state means. An unticked title
    /// gets the preferred tracks, a partly-ticked one all of them; a fully ticked one is cleared.
    pub fn toggle(&self, i: usize) {
        // A mirror row's box is drawn disabled; a click that reaches the model anyway
        // (a shell whose widget cannot be disabled per row) changes nothing.
        if self.arena[i].mirror.is_some() {
            return;
        }
        let was = self.check_state(i);
        let on = was != Check::On;
        self.set_checked(i, on);
        if was == Check::Mixed {
            for &c in &self.arena[i].children {
                *self.arena[c].checked.borrow_mut() = true;
            }
        }
        // A track ticked under an unticked title would show as selected while its title,
        // which is what is ripped, stays out. Ticking the track picks the title up.
        if on
            && self.arena[i].children.is_empty()
            && let Some(parent) = self
                .arena
                .iter()
                .position(|n| n.children.contains(&i) && n.type_s == "Title")
        {
            *self.arena[parent].checked.borrow_mut() = true;
        }
    }

    /// Tick a row and, of its streams, those the language preferences keep; or untick them all.
    pub fn set_checked(&self, i: usize, on: bool) {
        *self.arena[i].checked.borrow_mut() = on;
        for &c in &self.arena[i].children {
            *self.arena[c].checked.borrow_mut() = on && self.arena[c].kept;
        }
    }

    pub fn set_all(&self, on: bool) {
        for n in &self.arena {
            if n.checkable() {
                *n.checked.borrow_mut() = on;
            }
        }
    }

    /// Swap the ticked and the unticked titles, each with its tracks; in a file, which has no
    /// titles, the tracks.
    pub fn invert(&self) {
        let titles = self.title_count() > 0;
        let is_choice = |n: &&Node| n.checkable() && (n.type_s == "Title" || !titles);
        for n in self.arena.iter().filter(is_choice) {
            let on = !*n.checked.borrow();
            *n.checked.borrow_mut() = on;
            for c in n.children.iter().map(|&c| &self.arena[c]) {
                if c.checkable() {
                    *c.checked.borrow_mut() = on && c.kept;
                }
            }
        }
    }

    /// Canonical indices of ticked titles — what the engine's `Selection`
    /// wants. Tree position is not the index once a disc is listed in full.
    ///
    /// A title is ripped when its BOX is not empty, i.e. `check_state` — the same fold that
    /// draws it — reports anything but [`Check::Off`]. `Mixed` is ripped — some tracks are
    /// still ticked, which is exactly what the partial glyph promises.
    pub fn ticked_titles(&self) -> Vec<usize> {
        let mut titles: Vec<_> = self
            .arena
            .iter()
            .enumerate()
            .filter(|(i, n)| {
                n.type_s == "Title"
                    && n.title_idx != usize::MAX
                    && self.check_state(*i) != Check::Off
            })
            .map(|(_, n)| n.title_idx)
            .collect();
        if !self.episode_order.is_empty() {
            titles.sort_by_key(|index| {
                self.episode_order
                    .iter()
                    .position(|i| i == index)
                    .unwrap_or(usize::MAX)
            });
        }
        titles
    }

    /// Number of title rows in the tree. Used by `start_run` to tell a
    /// disc/ISO scan (has titles) from a container (none), and by the
    /// cross-platform tests to assert the tree matches the scan.
    pub fn title_count(&self) -> usize {
        self.arena.iter().filter(|n| n.type_s == "Title").count()
    }

    /// Ticked audio/subtitle PIDs, and whether the user deviated from
    /// "everything" — an empty explicit list legitimately means "none".
    pub fn ticked_streams(&self) -> (Vec<u16>, Vec<u16>, bool) {
        let (mut a, mut s) = (Vec::new(), Vec::new());
        let (mut total, mut on) = (0usize, 0usize);
        for n in &self.arena {
            let Some(pid) = n.pid else { continue };
            // Only a choice is a selection: a mirror row's PID follows its base in
            // libfreemkv, and counting it would make an all-ticked title look narrowed.
            if !n.checkable() {
                continue;
            }
            total += 1;
            if *n.checked.borrow() {
                on += 1;
                if n.type_s == "Audio" {
                    a.push(pid);
                } else {
                    s.push(pid);
                }
            }
        }
        (a, s, total > 0 && on != total)
    }

    /// The ticked PIDs of each title, keyed by CANONICAL title index.
    ///
    /// Unlike [`Tree::ticked_streams`], which unions every title's PIDs into one list, this
    /// keeps each title's selection separate — needed because Blu-ray playlists of the same
    /// feature routinely share PIDs. The union still decides `explicit_streams`, and is the
    /// fallback for a source with no title rows at all.
    pub fn ticked_streams_by_title(&self) -> TitleStreams {
        let mut out: Vec<(usize, Vec<u16>, Vec<u16>)> = Vec::new();
        for n in &self.arena {
            let Some(pid) = n.pid else { continue };
            // As in `ticked_streams`: a mirror row is no choice, so it is never sent.
            if !n.checkable() {
                continue;
            }
            // The disc/file header row carries the `usize::MAX` sentinel, not a
            // real title index; never let it become a phantom per-title entry (the
            // engine would rip title usize::MAX), as `ticked_titles` guards it.
            if n.title_idx == usize::MAX {
                continue;
            }
            let slot = match out.iter().position(|(t, _, _)| *t == n.title_idx) {
                Some(i) => i,
                None => {
                    out.push((n.title_idx, Vec::new(), Vec::new()));
                    out.len() - 1
                }
            };
            if !*n.checked.borrow() {
                continue;
            }
            if n.type_s == "Audio" {
                out[slot].1.push(pid);
            } else {
                out[slot].2.push(pid);
            }
        }
        TitleStreams::PerTitle(out)
    }
}

// ── formatting ────────────────────────────────────────────────────────────

/// Human byte size, so a growing output rolls over instead of reading
/// "6103.5 MB" all the way to a 6 GB file.
pub fn fmt_bytes(b: u64) -> String {
    const K: f64 = 1024.0;
    let f = b as f64;
    if f >= K * K * K {
        format!("{:.2} GB", f / (K * K * K))
    } else if f >= K * K {
        format!("{:.1} MB", f / (K * K))
    } else if f >= K {
        format!("{:.0} KB", f / K)
    } else {
        format!("{b} B")
    }
}

/// `h:mm:ss`.
pub fn fmt_hms(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    // Drop the hours field entirely under an hour: "1:36", not "0:01:36".
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Free space on the volume holding `path`.
pub fn free_space(path: &str) -> String {
    crate::platform::free_space_bytes(path)
        .map(fmt_bytes)
        .unwrap_or_else(|| "—".into())
}

// ── which page is on screen ───────────────────────────────────────────────

#[derive(PartialEq, Clone, Copy, Debug)]
pub enum Page {
    Empty,
    Titles,
    Progress,
    Result,
}

// ── preferred-language pickers: used to be free text (e.g. `deu` vs `ger` vs
// `de`), where a typo was indistinguishable from "disc has no German". Shells
// now show a checklist of names and store ISO codes; this module owns both conversions.

/// The languages offered in the pickers, as (stored code, `gui.lang.<code>` English fallback).
///
/// ISO 639-2/T, which is what disc streams actually carry (`deu`, not `ger`;
/// `fra`, not `fre`) — so a stored value can be compared to a stream tag
/// without translating first.
///
/// Deliberately a CURATED list, not every code isolang knows. The full set is
/// several thousand entries, which is not a menu anyone can use; these are the
/// languages that appear on commercial discs. A code outside this list is
/// still honoured if it is already stored — see [`lang_selection`].
pub const PICKER_LANGUAGES: &[(&str, &str)] = &[
    ("eng", "English"),
    ("spa", "Spanish"),
    ("fra", "French"),
    ("deu", "German"),
    ("ita", "Italian"),
    ("por", "Portuguese"),
    ("nld", "Dutch"),
    ("swe", "Swedish"),
    ("nor", "Norwegian"),
    ("dan", "Danish"),
    ("fin", "Finnish"),
    ("isl", "Icelandic"),
    ("pol", "Polish"),
    ("ces", "Czech"),
    ("slk", "Slovak"),
    ("hun", "Hungarian"),
    ("ron", "Romanian"),
    ("bul", "Bulgarian"),
    ("ell", "Greek"),
    ("rus", "Russian"),
    ("ukr", "Ukrainian"),
    ("tur", "Turkish"),
    ("heb", "Hebrew"),
    ("ara", "Arabic"),
    ("hin", "Hindi"),
    ("tha", "Thai"),
    ("vie", "Vietnamese"),
    ("ind", "Indonesian"),
    ("zho", "Chinese"),
    ("jpn", "Japanese"),
    ("kor", "Korean"),
    ("cat", "Catalan"),
    ("hrv", "Croatian"),
    ("srp", "Serbian"),
    ("slv", "Slovenian"),
    ("est", "Estonian"),
    ("lav", "Latvian"),
    ("lit", "Lithuanian"),
];

/// Normalize one user-supplied tag to the code this module stores.
///
/// Accepts what the free-text boxes accepted — a 639-1 code (`en`), either
/// 639-2 form (`ger`/`deu`), 639-3, or an English name (`German`) — because
/// settings written before the pickers existed contain exactly those, and a
/// stored preference that silently stopped matching would look like the
/// feature had been dropped.
pub fn canonical_lang_code(tag: &str) -> Option<String> {
    let t = tag.trim();
    if t.is_empty() {
        return None;
    }
    let lower = t.to_ascii_lowercase();
    // A name we already offer, matched case-insensitively.
    if let Some((code, _)) = PICKER_LANGUAGES
        .iter()
        .find(|(_, name)| name.to_ascii_lowercase() == lower)
    {
        return Some((*code).to_string());
    }
    let base = lower.split(['-', '_']).next().unwrap_or(&lower);
    if let Some(code) = match base {
        "iw" => Some("heb"),
        "in" => Some("ind"),
        "ji" => Some("yid"),
        "jw" => Some("jav"),
        "mo" => Some("ron"),
        _ => None,
    } {
        return Some(code.to_string());
    }
    isolang::Language::from_639_1(base)
        .or_else(|| isolang::Language::from_639_3(base))
        // 639-2/B bibliographic (`ger`, `fre`, `dut`, …) → its /T form, then resolve.
        // `isolang` only knows /T; without this, e.g. `ger` fell through to the
        // verbatim fallback, adding an unofferable duplicate row instead of ticking German.
        .or_else(|| bib_to_terminologic(base).and_then(isolang::Language::from_639_3))
        // English name, matched case-insensitively: `from_name` is exact-case
        // (`from_name("german")` misses), so a lowercased settings value or a
        // name outside PICKER_LANGUAGES would otherwise fall through.
        .or_else(|| {
            let needle = lower.clone();
            isolang::Language::match_names(move |name| name.eq_ignore_ascii_case(&needle)).next()
        })
        .map(|l| l.to_639_3().to_string())
}

// The ISO 639-2/B codes that differ from 639-2/T (= 639-3), mapped to /T. Deliberately a second
// copy of freemkv_engine::streams' private table.
fn bib_to_terminologic(code: &str) -> Option<&'static str> {
    Some(match code {
        "alb" => "sqi",
        "arm" => "hye",
        "baq" => "eus",
        "bur" => "mya",
        "chi" => "zho",
        "cze" => "ces",
        "dut" => "nld",
        "fre" => "fra",
        "geo" => "kat",
        "ger" => "deu",
        "gre" => "ell",
        "ice" => "isl",
        "mac" => "mkd",
        "mao" => "mri",
        "may" => "msa",
        "per" => "fas",
        "rum" => "ron",
        "slo" => "slk",
        "tib" => "bod",
        "wel" => "cym",
        _ => return None,
    })
}

/// The stored preference string parsed into canonical codes, order preserved
/// and duplicates dropped. Anything unrecognisable is kept VERBATIM rather
/// than discarded: it may be a valid tag this build does not know, and
/// silently deleting a user's setting is worse than carrying it along.
pub fn lang_selection(stored: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for tag in stored
        .split([',', ';'])
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        let code = canonical_lang_code(tag).unwrap_or_else(|| tag.to_string());
        if !out.iter().any(|c| c.eq_ignore_ascii_case(&code)) {
            out.push(code);
        }
    }
    out
}

/// Whether a typed presentation language is usable: blank (no preference) or a tag title
/// selection understands. Selection never reports a tag it cannot match, so check it here.
pub fn valid_presentation_language(tag: &str) -> bool {
    crate::strings::is_presentation_language(tag)
}

/// Settings row label for the presentation-language field, shared by all shells.
pub fn presentation_language_label() -> String {
    crate::strings::get_or("gui.set.presentation_language", "Presentation language:")
}

/// Settings row label for the default output audio language dropdown, shared by all shells.
pub fn default_audio_language_label() -> String {
    crate::strings::get("gui.set.default_audio_language")
}

/// The hint under that field: what a blank box does.
pub fn presentation_language_hint() -> String {
    crate::strings::get_or(
        "gui.set.presentation_language_hint",
        "Leave blank to follow your audio languages.",
    )
}

/// Codes back to the stored form. One spelling, so a round trip through the
/// picker cannot rewrite a setting into a different-looking equivalent.
pub fn lang_selection_to_string(codes: &[String]) -> String {
    codes.join(",")
}

/// The picker button's title: the chosen languages in the active locale, or a word
/// meaning "no preference" — never an empty button, which reads as broken.
pub fn lang_summary(stored: &str) -> String {
    let codes = lang_selection(stored);
    if codes.is_empty() {
        return crate::strings::get_or("gui.set.lang_any", "Any");
    }
    codes
        .iter()
        .map(|c| lang_display_name(c))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The name for a stored code: a picker language in the active locale (English when the
/// catalog lacks `gui.lang.<code>`), any other known code in English, and an unknown tag as
/// itself so it is still visible rather than blank.
pub fn lang_display_name(code: &str) -> String {
    if let Some((c, english)) = PICKER_LANGUAGES
        .iter()
        .find(|(c, _)| c.eq_ignore_ascii_case(code))
    {
        return crate::strings::get_or(&format!("gui.lang.{c}"), english);
    }
    isolang::Language::from_639_3(&code.to_ascii_lowercase())
        .map(|l| l.to_name().to_string())
        .unwrap_or_else(|| code.to_string())
}

/// The Language cell for a stream's on-disc tag: its ISO 639 code, one spelling per language
/// (`ger` shows as `deu`), blank when the disc names no language ("und", or nothing).
pub fn stream_language(tag: &str) -> String {
    match canonical_lang_code(tag) {
        Some(c) if c != "und" => c,
        Some(_) => String::new(),
        None => crate::strings::sanitize_display(tag),
    }
}

// Whether two language tags (a code in any ISO 639 form, or a name) name the same language.
fn same_language(a: &str, b: &str) -> bool {
    match (canonical_lang_code(a), canonical_lang_code(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a.eq_ignore_ascii_case(b),
    }
}

/// Toggle one code in a stored preference and return the new stored string.
/// The single mutation both shells call, so a click means the same thing on
/// each and neither reimplements the set logic.
pub fn lang_toggle(stored: &str, code: &str) -> String {
    let mut codes = lang_selection(stored);
    match codes.iter().position(|c| c.eq_ignore_ascii_case(code)) {
        Some(i) => {
            codes.remove(i);
        }
        None => codes.push(code.to_string()),
    }
    lang_selection_to_string(&codes)
}

/// True when `code` is currently chosen — what draws each checkmark.
pub fn lang_is_selected(stored: &str, code: &str) -> bool {
    lang_selection(stored)
        .iter()
        .any(|c| c.eq_ignore_ascii_case(code))
}

/// The output sinks offered for a given source kind. Whole-disc sinks make no
/// sense for a container, so they are omitted rather than offered and failed.
/// `mp4_ok` is false when the source's video cannot go in an MP4 at all (a
/// DVD's MPEG-2, an HD DVD's VC-1); the option is then REMOVED rather than
/// offered-and-refused. Pass true when the codecs are unknown.
///
/// `disc_source` is "not a container": true for a physical disc AND an ISO file, since both
/// carry a whole disc to unpack.
pub fn output_formats(disc_source: bool, fit: impl Into<Fit>) -> Vec<Vec<&'static str>> {
    let fit = fit.into();
    let mut titles = vec!["Selected titles → MKV"];
    if fit.mp4 {
        titles.push("Selected titles → MP4");
    }
    if fit.mpg {
        titles.push("Selected titles → MPG");
    }
    titles.push("Selected titles → M2TS");
    titles.push("Selected titles → separate track files");
    // `video://`, `audio://`, `sub://` are `demux://` with a track-kind filter
    // (libfreemkv `mux::resolve`); they apply to any source the plain demux
    // sink does, container included, so they're always in the titles group.
    titles.push("Selected titles → video tracks only");
    titles.push("Selected titles → audio tracks only");
    titles.push("Selected titles → subtitle tracks only");
    let whole = vec!["Whole disc → ISO image", "Whole disc → decrypted folder"];
    let meta = vec!["Chapters → file", "Title info → JSON", "Video index → .fvi"];
    if disc_source {
        vec![titles, whole, meta]
    } else {
        vec![titles, meta]
    }
}

// Video codecs MP4 can actually carry; anything else has no MP4 mapping, so warn up front
// rather than fail at mux time. MUST match the mux gate in `libfreemkv::mux::mp4`.
const MP4_VIDEO: &[&str] = &["H.264", "HEVC"];

// Video codecs `mpg://` can carry: the 2000 edition of H.222.0 covers MPEG-1/2 only (J24);
// H.264, HEVC and VC-1 follow with F8. MUST match `libfreemkv::mux::mpg`'s plan.
const MPG_VIDEO: &[&str] = &["MPEG-2", "MPEG-1"];

/// Which of the codec-gated containers could hold at least one title of the source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fit {
    pub mp4: bool,
    pub mpg: bool,
}

impl From<bool> for Fit {
    /// `true` offers every container (codecs unknown); `false` none of the gated ones.
    fn from(ok: bool) -> Self {
        Fit { mp4: ok, mpg: ok }
    }
}

/// Resolve a popup's visible text back to the canonical format string.
///
/// Shells hold display text; the core holds the authoritative list. Matching
/// here means a shell never invents a format, and both shells resolve the same
/// way instead of each parsing the string.
pub fn format_by_title(
    title: &str,
    disc_source: bool,
    fit: impl Into<Fit>,
) -> Option<&'static str> {
    output_formats(disc_source, fit)
        .into_iter()
        .flatten()
        .find(|f| *f == title)
}

pub use crate::sources::container_scheme;

/// Source formats accepted by the file picker: ISO images and every [`crate::sources::CONTAINER_SOURCES`]
/// extension (plus the upper-case forms discs and pickers show).
pub const SOURCE_EXTS: &[&str] = &[
    "iso", "ISO", "mkv", "m2ts", "mts", "mp4", "mpg", "MPG", "mpeg", "MPEG", "vob", "VOB",
];

/// True for a container source (single title, no disc scan).
pub fn is_container(path: &str) -> bool {
    container_scheme(path).is_some()
}

/// A file a shell may open: an ISO image or a container source.
pub fn is_openable_file(path: &str) -> bool {
    is_container(path)
        || std::path::Path::new(path)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("iso"))
}

/// The top-level folders that make a folder a disc tree.
const DISC_TREE_DIRS: [&str; 2] = ["BDMV", "VIDEO_TS"];

fn is_disc_tree_dir(name: &std::ffi::OsStr) -> bool {
    name.to_str()
        .is_some_and(|n| DISC_TREE_DIRS.iter().any(|d| n.eq_ignore_ascii_case(d)))
}

/// The root of the disc tree a picked or dropped folder names, or `None` when
/// it is not one. A folder holding `BDMV` or `VIDEO_TS` (any case) is its own
/// root, the same rule the engine's `dir://` scan applies before it builds the
/// image (libfreemkv's `dirimage` plan, which is not public); a `BDMV` or
/// `VIDEO_TS` folder itself resolves to its parent, the root a user meant.
/// The system's error when the folder could not be listed: it may well be a disc folder then.
fn read_disc_folder_root(dir: &std::path::Path) -> std::io::Result<Option<std::path::PathBuf>> {
    let mut unread = None;
    match std::fs::read_dir(dir) {
        Ok(entries) => {
            for entry in entries {
                match entry {
                    Ok(e) if is_disc_tree_dir(&e.file_name()) && e.path().is_dir() => {
                        return Ok(Some(dir.to_path_buf()));
                    }
                    Ok(_) => {}
                    Err(e) => {
                        unread = Some(e);
                        break;
                    }
                }
            }
        }
        Err(e) => unread = Some(e),
    }
    if dir.file_name().is_some_and(is_disc_tree_dir) {
        return Ok(dir
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(std::path::Path::to_path_buf));
    }
    unread.map_or(Ok(None), Err)
}

// The source a picked or dropped path opens as, or the Notice that refuses it. A local
// folder must be a disc tree (it opens as `dir://`, BDMV / VIDEO_TS itself as its parent).
// Drives, files and URLs pass through untouched.
fn resolve_source(path: &str) -> Result<String, String> {
    let dir = std::path::Path::new(path);
    if crate::engine::is_disc_source(path) || !dir.is_dir() {
        return Ok(path.to_owned());
    }
    match read_disc_folder_root(dir) {
        Ok(Some(root)) => Ok(root.to_string_lossy().into_owned()),
        Ok(None) => Err(not_disc_folder_notice()),
        Err(e) => Err(crate::strings::fmt_or(
            "gui.log.folder_unreadable",
            "That folder could not be read: {error}",
            &[("error", &e.to_string())],
        )),
    }
}

// The source a dropped path opens as: a file with a source extension or a disc folder, and
// anything else is refused.
fn resolve_dropped(path: &str) -> Result<String, String> {
    if is_openable_file(path) || std::path::Path::new(path).is_dir() {
        return resolve_source(path);
    }
    Err(crate::strings::fmt("gui.log.not_supported", &[("p", path)]))
}

/// The Notice for a folder that is no disc tree (`read_disc_folder_root`).
pub fn not_disc_folder_notice() -> String {
    crate::strings::get_or(
        "gui.log.not_disc_folder",
        "That folder isn't a disc folder: choose the one containing BDMV or VIDEO_TS.",
    )
}

/// The View ▸ log menu item's label, which follows STATE rather than naming
/// one fixed action: "Show Log" only while the log is hidden, "Hide Log" while
/// it is on screen. It is one toggle, so a label that always said "Show Log"
/// was wrong half the time.
///
/// Lives here, not in a shell, because both menus are built from it — that is
/// the only way macOS and Windows can be guaranteed to say the same thing.
#[must_use]
pub fn log_menu_label(log_hidden: bool) -> String {
    if log_hidden {
        crate::strings::get_or("gui.menu.show_log", "Show Log")
    } else {
        crate::strings::get_or("gui.menu.hide_log", "Hide Log")
    }
}

// ── Menu layout, shared by every shell ────────────────────────────────────

/// A menu-driven action. Almost every entry maps to a plain [`Cmd`] the
/// shell just dispatches; the exceptions carry no user-facing text (they
/// live on the focused control's responder chain / edit-control message
/// map) so they never round-trip through the model.
#[derive(Clone, PartialEq, Debug)]
pub enum MenuAction {
    /// Fire this [`Cmd`] on the shared [`App`].
    Cmd(Cmd),
    /// The disc source picker: enumerate optical drives and open one. Lives
    /// per-shell because drive enumeration is OS-specific; `menu_layout`
    /// only names the item so it appears in the File menu at the same
    /// position on every OS.
    OpenDisc,
    /// Standard text commands. Mac wires them to `nil` (responder chain,
    /// so Copy in the log Just Works); Windows wires them to `IDM_COPY`
    /// / `IDM_SELECT_ALL_TEXT` on the focused edit control. Not every
    /// platform surfaces every one — see [`menu_layout`].
    StandardCopy,
    StandardCut,
    StandardPaste,
    StandardSelectAllText,
}

/// The command whose `App::blocked` greys this action. Open disc is an Open for this purpose.
pub fn gating_cmd(a: &MenuAction) -> Option<Cmd> {
    match a {
        MenuAction::Cmd(c) => Some(c.clone()),
        MenuAction::OpenDisc => Some(Cmd::Open),
        _ => None,
    }
}

/// Cross-platform accelerator. `primary` is Ctrl on Windows/Linux and ⌘ on
/// macOS — each shell picks the right modifier when it renders. `key` is
/// the base character or virtual-key name; F-keys use `"F1"`, `"F4"`, etc.
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct Accel {
    pub key: &'static str,
    pub primary: bool,
    pub shift: bool,
    pub alt: bool,
}

impl Accel {
    /// The common case: primary modifier + a single character.
    pub const fn primary(key: &'static str) -> Self {
        Accel {
            key,
            primary: true,
            shift: false,
            alt: false,
        }
    }
    /// Primary + Shift + character (e.g. ⇧⌘A for Select-All-Titles).
    pub const fn primary_shift(key: &'static str) -> Self {
        Accel {
            key,
            primary: true,
            shift: true,
            alt: false,
        }
    }
    /// No modifier (F1 for Help/Docs).
    pub const fn bare(key: &'static str) -> Self {
        Accel {
            key,
            primary: false,
            shift: false,
            alt: false,
        }
    }
}

/// One entry in a menu — a command with an optional accelerator, or a
/// visual separator.
#[derive(Clone, Debug)]
pub enum MenuEntry {
    Item(MenuItem),
    Separator,
}

/// One command in a menu.
#[derive(Clone, Debug)]
pub struct MenuItem {
    pub action: MenuAction,
    /// Localized label. Precomputed from `strings::` so all shells present
    /// identical text (the log toggle picks its label from `log_hidden`).
    pub label: String,
    pub accel: Option<Accel>,
}

/// The logical group a menu belongs to. Windows and Linux merge
/// [`MenuGroupId::App`] into `File` (Settings, Exit/Quit) and `Help`
/// (About) per their conventions; macOS renders it as the app menu.
#[derive(Copy, Clone, PartialEq, Debug)]
pub enum MenuGroupId {
    App,
    File,
    Edit,
    View,
    Help,
}

/// One top-level menu.
#[derive(Clone, Debug)]
pub struct MenuGroup {
    pub id: MenuGroupId,
    /// Localized group title (e.g. "File", "Edit").
    pub title: String,
    pub entries: Vec<MenuEntry>,
}

/// The canonical menu structure for every shell.
///
/// Adding an item = one edit. Removing one = one edit. Reordering items
/// applies to every OS at once. The three shells then walk this list, map
/// each `MenuAction` to their native handler, and place [`MenuGroupId::App`]
/// wherever their platform's convention says.
///
/// `log_hidden` selects the live label for the log toggle — "Show Log" or
/// "Hide Log" — so a shell can rebuild its menu after the log is toggled
/// without recomputing the layout itself.
pub fn menu_layout(log_hidden: bool) -> Vec<MenuGroup> {
    let g = |k: &str, fallback: &str| crate::strings::get_or(k, fallback);
    let item = |action: MenuAction, label: String, accel: Option<Accel>| {
        MenuEntry::Item(MenuItem {
            action,
            label,
            accel,
        })
    };
    let sep = || MenuEntry::Separator;

    vec![
        MenuGroup {
            id: MenuGroupId::App,
            title: "freemkv".to_string(),
            entries: vec![
                item(
                    MenuAction::Cmd(Cmd::About),
                    g("gui.menu.app_about", "About freemkv"),
                    None,
                ),
                sep(),
                item(
                    MenuAction::Cmd(Cmd::Settings),
                    g("gui.menu.settings", "Settings…"),
                    Some(Accel::primary(",")),
                ),
                sep(),
                item(
                    MenuAction::Cmd(Cmd::Quit),
                    g("gui.menu.quit", "Quit freemkv"),
                    Some(Accel::primary("q")),
                ),
            ],
        },
        MenuGroup {
            id: MenuGroupId::File,
            title: g("gui.menu.file", "File"),
            entries: vec![
                item(
                    MenuAction::Cmd(Cmd::Open),
                    g("gui.menu.open", "Open…"),
                    Some(Accel::primary("o")),
                ),
                item(
                    MenuAction::Cmd(Cmd::OpenFolder),
                    g("gui.menu.open_folder", "Open Folder…"),
                    Some(Accel::primary_shift("O")),
                ),
                item(
                    MenuAction::OpenDisc,
                    g("gui.menu.open_disc", "Open Disc…"),
                    Some(Accel::primary("d")),
                ),
                item(
                    MenuAction::Cmd(Cmd::Close),
                    g("gui.menu.close", "Close"),
                    Some(Accel::primary("w")),
                ),
                sep(),
                item(
                    MenuAction::Cmd(Cmd::SetOutput),
                    g("gui.menu.set_output", "Set Output Folder…"),
                    None,
                ),
                item(
                    MenuAction::Cmd(Cmd::Run),
                    g("gui.menu.start_rip", "Start Rip"),
                    Some(Accel::primary("r")),
                ),
                sep(),
                item(
                    MenuAction::Cmd(Cmd::Eject),
                    g("gui.menu.eject", "Eject Disc"),
                    Some(Accel::primary("e")),
                ),
            ],
        },
        MenuGroup {
            id: MenuGroupId::Edit,
            title: g("gui.menu.edit", "Edit"),
            entries: vec![
                // Cut/Paste ship only where the platform wires them — Mac
                // via the responder chain, Windows only surfaces Copy today.
                // Each shell filters what its menu renders.
                item(
                    MenuAction::StandardCut,
                    g("gui.menu.cut", "Cut"),
                    Some(Accel::primary("x")),
                ),
                item(
                    MenuAction::StandardCopy,
                    g("gui.menu.copy", "Copy"),
                    Some(Accel::primary("c")),
                ),
                item(
                    MenuAction::StandardPaste,
                    g("gui.menu.paste", "Paste"),
                    Some(Accel::primary("v")),
                ),
                item(
                    MenuAction::StandardSelectAllText,
                    g("gui.menu.select_all_text", "Select All"),
                    Some(Accel::primary("a")),
                ),
                sep(),
                item(
                    MenuAction::Cmd(Cmd::SelectAll),
                    g("gui.menu.select_all_titles", "Select All Titles"),
                    Some(Accel::primary_shift("A")),
                ),
                item(
                    MenuAction::Cmd(Cmd::SelectNone),
                    g("gui.menu.select_no_titles", "Select No Titles"),
                    None,
                ),
                item(
                    MenuAction::Cmd(Cmd::Invert),
                    g("gui.menu.invert_titles", "Invert Title Selection"),
                    None,
                ),
            ],
        },
        MenuGroup {
            id: MenuGroupId::View,
            title: g("gui.menu.view", "View"),
            entries: vec![
                item(
                    MenuAction::Cmd(Cmd::ToggleLog),
                    log_menu_label(log_hidden),
                    Some(Accel::primary("l")),
                ),
                item(
                    MenuAction::Cmd(Cmd::ClearLog),
                    g("gui.menu.clear_log", "Clear Log"),
                    Some(Accel::primary("k")),
                ),
            ],
        },
        MenuGroup {
            id: MenuGroupId::Help,
            title: g("gui.menu.help", "Help"),
            entries: vec![
                item(
                    MenuAction::Cmd(Cmd::Docs),
                    g("gui.menu.docs", "freemkv Documentation"),
                    // macOS uses ⌘? (⇧⌘/ on the responder chain); Windows uses
                    // F1. Both shells map their own accelerator when rendering.
                    Some(Accel::bare("F1")),
                ),
                item(
                    MenuAction::Cmd(Cmd::ShowLogFile),
                    show_log_file_label(),
                    None,
                ),
                item(
                    MenuAction::Cmd(Cmd::CheckUpdates),
                    g("gui.menu.check_updates", "Check for Updates…"),
                    None,
                ),
            ],
        },
    ]
}

/// Help ▸ Show Log File, and the button in Settings ▸ Advanced.
pub fn show_log_file_label() -> String {
    crate::strings::get_or("gui.menu.show_log_file", "Show Log File")
}

/// What [`Effect::OfferDebugLog`] asks: the title, the text and the "yes" button.
pub fn log_off_question() -> (String, String, String) {
    use crate::strings::get_or;
    (
        get_or("gui.alert.log_off_title", "There is no log file yet."),
        get_or(
            "gui.alert.log_off_body",
            "freemkv writes one only when Log detail is Verbose or Debug. Turn on Debug now? Then repeat what went wrong and choose Show Log File again.",
        ),
        get_or("gui.alert.log_turn_on", "Turn On Debug"),
    )
}

// The canonical Log detail [`App::enable_debug_log`] sets.
const DEBUG_LOG_LEVEL: &str = "Debug";

// A stored Log detail as Settings shows it.
fn log_level_label(level: &str) -> String {
    let known = enum_options("log_level")
        .into_iter()
        .find(|(c, _)| *c == level);
    known.map_or_else(|| level.to_string(), |(_, label)| label)
}

/// Commands that must be unavailable while a rip is in flight. Cancel is
/// deliberately absent — it must always be reachable.
pub fn blocked_while_running(cmd: &Cmd) -> bool {
    !matches!(
        cmd,
        Cmd::Cancel
            | Cmd::About
            | Cmd::Docs
            | Cmd::Quit
            | Cmd::QuitRequested
            // A Settings window already open when a rip starts keeps working: its
            // commits, keydb update and key-service check touch nothing the rip holds.
            | Cmd::CommitSettings(_)
            | Cmd::UpdateKeydb { .. }
            | Cmd::TestKeyserver { .. }
            | Cmd::TestTmdb(_)
            // Showing/clearing the log is VIEW state that touches nothing the rip
            // reads, so blocking it bought no safety — it just disabled the log
            // during the one time (mid-rip) someone actually wants to watch it.
            | Cmd::ToggleLog
            | Cmd::ClearLog
            // Nor does the log file: a rip that hangs is when it is wanted.
            | Cmd::ShowLogFile
    )
}

#[derive(PartialEq, Clone)]
pub enum Cmd {
    /// The user picked an output format. Carries a `&'static str` borrowed
    /// from [`output_formats`], so an unrecognized title cannot enter the model.
    SetFormat(&'static str),
    Open,
    /// File ▸ Open Folder: pick an extracted disc folder, the CLI's `dir://` source.
    OpenFolder,
    Close,
    SetOutput,
    Run,
    Cancel,
    Eject,
    SelectAll,
    SelectNone,
    Invert,
    ClearLog,
    ToggleLog,
    /// Help ▸ Show Log File and Settings ▸ Advanced: the diagnostic log in the file manager.
    ShowLogFile,
    Settings,
    About,
    Docs,
    CheckUpdates,
    Quit,
    /// The platform asks whether the app may close (window close, ⌘Q, logout):
    /// [`Effect::ConfirmQuit`] mid-rip until answered, else [`Effect::Quit`].
    QuitRequested,
    /// The Settings form read back onto [`App::settings_form`]; saved if it changed.
    CommitSettings(Box<Settings>),
    /// Settings ▸ Keys "Update keydb", with the form's live values (empty = stored).
    UpdateKeydb {
        url: String,
        path: String,
    },
    /// Settings ▸ Keys "Test", with the form's live key-service URL and token.
    TestKeyserver {
        url: String,
        token: String,
    },
    /// Settings ▸ Output "Test TMDB key", with the form's live key.
    TestTmdb(String),
    /// The disc page's "Search TMDB…".
    SearchTmdb,
}

// By hand, so the key in `TestTmdb`, the URL and token in `TestKeyserver` and the URL in
// `UpdateKeydb` never reach a log; `Settings` hides its own.
impl std::fmt::Debug for Cmd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            Cmd::SetFormat(format) => return f.debug_tuple("SetFormat").field(format).finish(),
            Cmd::CommitSettings(form) => {
                return f.debug_tuple("CommitSettings").field(form).finish();
            }
            Cmd::UpdateKeydb { url, path } => {
                let mut shown = f.debug_struct("UpdateKeydb");
                let url = crate::plan_core::redacted(Some(url));
                return shown.field("url", &url).field("path", path).finish();
            }
            Cmd::TestKeyserver { url, token } => {
                let url = crate::plan_core::redacted(Some(url));
                let token = crate::plan_core::redacted(Some(token));
                let mut shown = f.debug_struct("TestKeyserver");
                return shown.field("url", &url).field("token", &token).finish();
            }
            Cmd::TestTmdb(_) => "TestTmdb(<redacted>)",
            Cmd::Open => "Open",
            Cmd::OpenFolder => "OpenFolder",
            Cmd::Close => "Close",
            Cmd::SetOutput => "SetOutput",
            Cmd::Run => "Run",
            Cmd::Cancel => "Cancel",
            Cmd::Eject => "Eject",
            Cmd::SelectAll => "SelectAll",
            Cmd::SelectNone => "SelectNone",
            Cmd::Invert => "Invert",
            Cmd::ClearLog => "ClearLog",
            Cmd::ToggleLog => "ToggleLog",
            Cmd::ShowLogFile => "ShowLogFile",
            Cmd::Settings => "Settings",
            Cmd::About => "About",
            Cmd::Docs => "Docs",
            Cmd::CheckUpdates => "CheckUpdates",
            Cmd::Quit => "Quit",
            Cmd::QuitRequested => "QuitRequested",
            Cmd::SearchTmdb => "SearchTmdb",
        };
        f.write_str(name)
    }
}

/// Whether closing must first ask about the rip in flight. The latch keeps it
/// to ONE question per departure: window-close and quit share the path.
pub fn needs_rip_confirmation(running: bool, already_confirmed: bool) -> bool {
    running && !already_confirmed
}

// A key-service URL refused by its form alone, before anything is sent.
fn keyserver_rejected_line(e: &str) -> (LogKind, String) {
    let text = crate::strings::fmt_or(
        "gui.log.keyserver_rejected",
        "Key service URL rejected: {e}",
        &[("e", e)],
    );
    (LogKind::Notice, text)
}

// A key-service test's outcome as a log line: only an accepted token is a success.
fn keyserver_check_line(
    r: Result<freemkv_keysources::KeyserverAnswer, String>,
) -> (LogKind, String) {
    use crate::strings::{fmt_or, get_or};
    use freemkv_keysources::KeyserverAnswer as A;
    match r {
        Ok(A::TokenAccepted) => (
            LogKind::Result,
            get_or(
                "gui.log.keyserver_accepted",
                "The key service answered and accepted the token.",
            ),
        ),
        Ok(answer) => {
            let status = match answer {
                A::TokenNotConfirmed(status) => status.to_string(),
                _ => "?".to_string(),
            };
            (
                LogKind::Notice,
                fmt_or(
                    "gui.log.keyserver_unconfirmed",
                    "The key service answered (HTTP {status}) but did not confirm the token. The token may be wrong, or the service may not support this test.",
                    &[("status", &status)],
                ),
            )
        }
        Err(e) => (
            LogKind::Notice,
            fmt_or(
                "gui.log.keyserver_failed",
                "Key service test failed: {e}",
                &[("e", &e)],
            ),
        ),
    }
}

// One real request to the key service with the token, as a rip sends it but with no disc
// data. A failure reads as the rip's own: its code and what to do.
fn ask_keyserver(url: &str, token: &str) -> Result<freemkv_keysources::KeyserverAnswer, String> {
    freemkv_keysources::OnlineSource::new(url, token)
        .test_connection()
        .map_err(|e| format!("E{} {}", e.code(), crate::engine::explain(e.code())))
}

/// A keydb worker's outcome as a log line: a failure is a Notice, never the
/// success style, and a panic's payload (it can quote keydb bytes) is dropped.
pub fn keydb_update_line(r: std::thread::Result<Result<String, String>>) -> (LogKind, String) {
    match r {
        Ok(Ok(m)) => (LogKind::Result, m),
        Ok(Err(m)) => (LogKind::Notice, m),
        Err(_) => (
            LogKind::Notice,
            crate::strings::get_or(
                "gui.log.keydb_worker_failed",
                "keydb update failed — internal error",
            ),
        ),
    }
}

// ── the Information block on the progress page ────────────────────────────

/// Fully-formatted rows, so a shell only assigns strings to labels.
pub struct InfoRows {
    pub source: String,
    pub source_file: String,
    pub source_size: String,
    pub read_rate: String,
    pub output_file: String,
    pub output_size: String,
    pub free_space: String,
}

impl InfoRows {
    /// `dest` is the output FILE, not the folder — the label says "Output
    /// file" and showing a directory there is simply wrong.
    ///
    /// `scanned` is what the scan says the rip will read
    /// ([`scanned_source_bytes`]). A source that is a regular file (an ISO
    /// image, a container) shows the file's length; anything else (a drive, a
    /// disc folder) shows `scanned`, or an em dash without it.
    pub fn starting(source: &str, dest: &str, scanned: Option<u64>) -> Self {
        let file_len = std::fs::metadata(source)
            .ok()
            .filter(|m| m.is_file())
            .map(|m| m.len());
        InfoRows {
            source: source.to_string(),
            // A drive source (`disc://…`) has no file name: a dash, not the URL's tail.
            source_file: if source.contains("://") {
                "—".to_string()
            } else {
                std::path::Path::new(source)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("—")
                    .to_string()
            },
            // Never leave the row blank — a blank Information field reads as
            // a broken panel (reported). An unknown value is an em dash.
            source_size: file_len
                .or(scanned)
                .map(fmt_bytes)
                .unwrap_or_else(|| "—".into()),
            read_rate: "—".into(),
            output_file: dest.to_string(),
            output_size: "0 B".into(),
            // Never measured here, on the UI thread: the caller fills in its cached answer.
            free_space: "—".into(),
        }
    }

    /// Row labels for the Information panel, localized. A function (not a
    /// const) so it reflects the active locale.
    pub fn labels() -> [String; 7] {
        [
            crate::strings::get("gui.info.source"),
            crate::strings::get("gui.info.source_file"),
            crate::strings::get("gui.info.source_size"),
            crate::strings::get("gui.info.read_rate"),
            crate::strings::get("gui.info.output_file"),
            crate::strings::get("gui.info.output_size"),
            crate::strings::get("gui.info.free_space"),
        ]
    }

    pub fn as_array(&self) -> [&str; 7] {
        [
            &self.source,
            &self.source_file,
            &self.source_size,
            &self.read_rate,
            &self.output_file,
            &self.output_size,
            &self.free_space,
        ]
    }
}

/// What a rip from a drive or disc folder reads, from the scan: the disc's
/// capacity for a whole-disc output, else the sum of the ticked titles' sizes.
/// `None` when any part of that is unknown (a `0` size or capacity, a title the
/// scan does not list, nothing ticked), so the row never shows a guess.
pub fn scanned_source_bytes(
    format: &str,
    titles: &[usize],
    title_sizes: &[u64],
    capacity: u64,
) -> Option<u64> {
    if format.starts_with("Whole disc") {
        return (capacity > 0).then_some(capacity);
    }
    if titles.is_empty() {
        return None;
    }
    titles.iter().try_fold(0u64, |sum, t| {
        let size = *title_sizes.get(*t)?;
        (size > 0).then(|| sum.saturating_add(size))
    })
}

/// Read rate for display. `speed_bps` is engine-derived; never recompute it.
pub fn rate_text(speed_bps: u64, running: bool) -> String {
    if speed_bps > 0 {
        format!("{}/s", fmt_bytes(speed_bps))
    } else if running {
        crate::strings::get("gui.info.not_reported")
    } else {
        "—".to_string()
    }
}

/// Bar caption: percent, elapsed, and the engine's ETA when it has one.
pub fn bar_caption(pct: f64, elapsed_secs: u64, eta_secs: Option<u64>) -> String {
    let el = crate::strings::fmt("gui.progress.elapsed", &[("hms", &fmt_hms(elapsed_secs))]);
    let pct = format!("{pct:.0}");
    match eta_secs {
        Some(e) => crate::strings::fmt(
            "gui.progress.caption_eta",
            &[("pct", &pct), ("elapsed", &el), ("hms", &fmt_hms(e))],
        ),
        None => crate::strings::fmt(
            "gui.progress.caption_no_eta",
            &[("pct", &pct), ("elapsed", &el)],
        ),
    }
}

/// The saving captions once Stop is pressed (stop design v5 §3.2 (A), ST-I2's strings):
/// "Finishing…" when every title is already written; else "Stopping…".
/// `None` while no Stop is pending.
pub fn stop_caption(stopping: bool, titles_done: usize, run_titles: usize) -> Option<String> {
    match (stopping, titles_done >= run_titles.max(1)) {
        (false, _) => None,
        (true, true) => Some(crate::strings::get_or("stop.finishing", "Finishing…")),
        (true, false) => Some(crate::strings::get_or("stop.stopping", "Stopping…")),
    }
}

/// The container word for a chosen output format ("MKV" / "MP4" / "ISO" /
/// "chapter" / …), for the progress caption "Saving to {container} file".
///
/// Answered by the ENGINE, from the same `out_kind` dispatch that decides
/// which sink actually runs, so the caption cannot name a container the run
/// does not produce. It used to be a local MP4/M2TS/else-MKV test here, which
/// told every ISO, folder, demux, chapter, JSON and .fvi run that it was
/// writing an MKV.
/// The engine's word, localized where it is a word rather than a format name.
pub fn container_label(format: &str) -> String {
    let word = crate::engine::container_word(format);
    match word {
        "chapter" => crate::strings::get_or("gui.progress.word_chapter", "chapter"),
        "track" => crate::strings::get_or("gui.progress.word_track", "track"),
        "video track" => crate::strings::get_or("gui.progress.word_video_track", "video track"),
        "audio track" => crate::strings::get_or("gui.progress.word_audio_track", "audio track"),
        "subtitle track" => {
            crate::strings::get_or("gui.progress.word_subtitle_track", "subtitle track")
        }
        _ => word.to_string(),
    }
}

/// The `gui.format.*` translation key for a canonical output-format string, or
/// `None` for a string that is not one of the picker's formats.
///
/// Split out of [`format_label`] so the invariant "every string
/// [`output_formats`] offers has a translation key" is directly testable. It
/// was not, and three picker rows shipped with no key: `format_label` fell
/// through to its catch-all and returned raw English in all 29 locales, which
/// looks identical to a working translation under `en`.
pub fn format_key(canonical: &str) -> Option<&'static str> {
    Some(match canonical {
        "Selected titles → MKV" => "gui.format.mkv",
        "Selected titles → MP4" => "gui.format.mp4",
        "Selected titles → MPG" => "gui.format.mpg",
        "Selected titles → M2TS" => "gui.format.m2ts",
        "Selected titles → separate track files" => "gui.format.tracks",
        "Selected titles → video tracks only" => "gui.format.video_only",
        "Selected titles → audio tracks only" => "gui.format.audio_only",
        "Selected titles → subtitle tracks only" => "gui.format.sub_only",
        "Whole disc → ISO image" => "gui.format.iso",
        "Whole disc → decrypted folder" => "gui.format.folder",
        "Chapters → file" => "gui.format.chapters",
        "Title info → JSON" => "gui.format.json",
        "Video index → .fvi" => "gui.format.fvi",
        _ => return None,
    })
}

/// Localized display text for a canonical output-format string. The canonical
/// string (returned by `output_formats`, stored in `App.format`, matched by
/// `.contains(...)` in the engine) stays English so ripping keeps working; only
/// what the picker SHOWS is translated. An unknown format returns as-is.
pub fn format_label(canonical: &str) -> String {
    match format_key(canonical) {
        // `strings::get` echoes the dotted path when a key is missing from both
        // the active locale and English (e.g. a new row not yet in the pinned
        // `freemkv-i18n` tag). That's worse than English, so fall back instead.
        Some(key) => crate::strings::get_or(key, canonical),
        None => canonical.to_string(),
    }
}

#[cfg(test)]
#[path = "ui_missing_key_fallback_tests.rs"]
mod missing_key_fallback_tests;

/// Inverse of [`format_label`]: resolve a LOCALIZED popup label back to the canonical format
/// string, since `format_by_title` only matches English.
pub fn format_from_label(
    label: &str,
    disc_source: bool,
    fit: impl Into<Fit>,
) -> Option<&'static str> {
    // Canonical (English) fast path first — also covers callers that pass a
    // canonical string directly — then fall back to the localized display.
    let fit = fit.into();
    format_by_title(label, disc_source, fit).or_else(|| {
        output_formats(disc_source, fit)
            .into_iter()
            .flatten()
            .find(|canon| format_label(canon) == label)
    })
}

/// The interface languages the GUI offers, matched 1:1 to the locale files
/// shipped by `freemkv-i18n`. Each entry is `(endonym, code)`; the endonym is
/// shown in the picker (language names are conventionally written in their own
/// language, so they are not translated), the code is the locale-file stem that
/// `freemkv_i18n::set_language` expects. `"auto"` follows the system locale.
/// Regional variants (`pt-br`, `es-419`, `zh-hans`, `zh-hant`) resolve via the
/// crate's full-tag → base-language → English fallback. Adding a locale file
/// means adding one row here.
pub const LOCALES: &[(&str, &str)] = &[
    ("Auto", "auto"),
    ("English", "en"),
    ("Deutsch", "de"),
    ("Español", "es"),
    ("Español (Latinoamérica)", "es-419"),
    ("Français", "fr"),
    ("Italiano", "it"),
    ("Nederlands", "nl"),
    ("Português", "pt"),
    ("Português (Brasil)", "pt-br"),
    ("Polski", "pl"),
    ("Русский", "ru"),
    ("Українська", "uk"),
    ("Čeština", "cs"),
    ("Slovenčina", "sk"),
    ("Svenska", "sv"),
    ("Dansk", "da"),
    ("Norsk", "no"),
    ("Suomi", "fi"),
    ("Română", "ro"),
    ("Magyar", "hu"),
    ("Ελληνικά", "el"),
    ("Türkçe", "tr"),
    ("Català", "ca"),
    ("日本語", "ja"),
    ("한국어", "ko"),
    ("简体中文", "zh-hans"),
    ("繁體中文", "zh-hant"),
    ("Bahasa Indonesia", "id"),
    ("Tiếng Việt", "vi"),
];

/// Map a stored setting (endonym OR code, any case) to a locale code.
/// Anything unrecognized — including "Auto"/"" — resolves to `"auto"`. The
/// picker itself is driven from `LOCALES` directly (see `enum_options`); this
/// is the normalizer used at GUI startup and on settings load.
pub fn locale_code(sel: &str) -> &'static str {
    let s = sel.trim();
    for (name, code) in LOCALES {
        if s.eq_ignore_ascii_case(name) || s.eq_ignore_ascii_case(code) {
            return code;
        }
    }
    "auto"
}

// ── settings dropdowns ────────────────────────────────────────────────────

/// The option table for a settings dropdown: `(canonical, localized_label)`
/// pairs in menu order. The canonical value is what persists and what the
/// engine matches on; the label is the localized dropdown text. An empty
/// result means "not an enum dropdown".
///
/// The returned order is the menu order, and callers may map a selected INDEX back to
/// `opts[i].0`; `"container"` is deliberately absent since the macOS format popup carries
/// separator rows and maps by title.
pub fn enum_options(key: &str) -> Vec<(&'static str, String)> {
    let g = crate::strings::get;
    match key {
        // The Kind (Movie / TV) decides between a main feature and episodes. Modes earlier
        // versions saved are read through `migrate_title_mode`.
        "selection" => vec![
            (
                AUTOMATIC,
                crate::strings::get_or("gui.pick.automatic", "Automatic"),
            ),
            ("Longest title", g("gui.set.sel_longest")),
            ("All titles", g("gui.set.sel_all")),
        ],
        "startup_mode" => vec![
            ("Show drives", g("gui.set.startup_show")),
            ("Open any loaded disc", g("gui.set.startup_any")),
            ("Open preferred drive", g("gui.set.startup_preferred")),
        ],
        "rip_mode" => vec![
            ("Multi-pass", g("gui.set.mode_multi")),
            ("Single pass", g("gui.set.mode_single")),
        ],
        "key_source" => vec![
            ("Local keydb only", g("gui.set.key_src_local")),
            ("Online key service only", g("gui.set.key_src_online")),
            ("keydb, then online", g("gui.set.key_src_both")),
        ],
        "log_level" => vec![
            ("Quiet", g("gui.set.log_quiet")),
            ("Normal", g("gui.set.log_normal")),
            ("Verbose", g("gui.set.log_verbose")),
            ("Debug", g("gui.set.log_debug")),
        ],
        // Language: canonical is the locale code, label the endonym (shown
        // as-is in every locale) or, for "auto", the localized word. Driven straight from
        // the shipped list, so the picker can never drift from what freemkv-i18n can load.
        "language" => LOCALES
            .iter()
            .map(|(endonym, code)| match *code {
                "auto" => (
                    *code,
                    crate::strings::get_or("gui.set.language_auto", "Auto"),
                ),
                _ => (*code, (*endonym).to_string()),
            })
            .collect(),
        "default_audio_language" => std::iter::once(("", g("gui.set.default_audio_disc_default")))
            .chain(
                PICKER_LANGUAGES
                    .iter()
                    .map(|&(code, _)| (code, lang_display_name(code))),
            )
            .collect(),
        _ => vec![],
    }
}

// ── title-row cells: the tree's Length and Size columns ───────────────────

/// A row's Length and Size cells, as `(length, size)`.
///
/// Length is the running time of a Title row (depth 1), [`fmt_hms`]-formatted,
/// and empty on every other row. Size is [`fmt_title_size`] of the row's
/// `size_bytes`, empty where the scan reports none.
pub fn title_cells(r: &crate::engine::Row) -> (String, String) {
    let length = if r.depth == 1 || r.type_s == "Chapter" {
        fmt_hms(r.duration_secs.max(0.0) as u64)
    } else {
        String::new()
    };
    (length, r.size_bytes.map(fmt_title_size).unwrap_or_default())
}

/// A title's size in decimal units, as `freemkv info` reports it: `"6.8 GB"`,
/// or whole megabytes below what would round to 1.0 GB (`"734 MB"`).
pub fn fmt_title_size(bytes: u64) -> String {
    if bytes >= 999_500_000 {
        format!("{:.1} GB", bytes as f64 / 1e9)
    } else {
        format!("{:.0} MB", bytes as f64 / 1e6)
    }
}

#[cfg(test)]
#[path = "ui_title_cell_tests.rs"]
mod title_cell_tests;

// ── tree shape ────────────────────────────────────────────────────────────

/// The parent of every row, derived from the `depth` column alone: depth 0
/// starts a new root, depth 1 hangs off the most recent root, anything
/// deeper hangs off the most recent depth-1 row.
///
/// A row that arrives before its parent has no parent to hang from. It becomes a root rather
/// than being dropped — a row the core decided to show must always be reachable.
pub fn row_parents(rows: &[Row]) -> Vec<Option<usize>> {
    let (mut last_root, mut last_title, mut last_group) = (None, None, None);
    let mut out = Vec::with_capacity(rows.len());
    for (i, r) in rows.iter().enumerate() {
        match r.depth {
            0 => {
                last_root = Some(i);
                last_title = None;
                out.push(None);
            }
            1 => {
                last_title = Some(i);
                last_group = None;
                out.push(last_root);
            }
            2 => {
                last_group = Some(i);
                out.push(last_title);
            }
            _ => out.push(last_group.or(last_title)),
        }
    }
    out
}

/// Whether a row's group starts closed: a title's chapter list is there to look at on demand,
/// not to push the streams of the next title off the screen.
pub fn starts_collapsed(r: &Row) -> bool {
    r.type_s == "Chapters"
}

/// Which row a freshly-rebuilt tree should leave sitting at the top (#108).
///
/// Always row 0 when the tree has rows, so opening a movie or disc starts at the very top
/// instead of landing in the middle of the title list.
pub fn first_visible_row(rows: &[Row]) -> Option<usize> {
    (!rows.is_empty()).then_some(0)
}

// ── output naming ─────────────────────────────────────────────────────────

/// Whether `format` is one of the options `formats` currently offers.
///
/// `View` publishes the chosen format and the offered list as two independent fields, and
/// nothing kept them in agreement. Opening a source that withdraws an option — an MPEG-2 DVD
/// after an H.264 Blu-ray withdraws MP4 — left the model holding a format no longer on the
/// list.
pub fn format_is_offered(format: &str, formats: &[Vec<&'static str>]) -> bool {
    formats.iter().any(|g| g.contains(&format))
}

/// The format a source should end up on, given what it can actually offer.
///
/// Keeps the current choice when it is still available, and otherwise falls
/// back to the first option on the list. Returning the fallback rather than
/// applying it keeps this assertable on its own.
pub fn reconcile_format<'a>(format: &'a str, formats: &[Vec<&'static str>]) -> &'a str {
    if format_is_offered(format, formats) {
        return format;
    }
    formats.iter().flatten().next().copied().unwrap_or(format)
}

/// Whether the request asks for true-multipass recovery.
///
/// Both halves are load-bearing and neither was asserted. Forced true, every
/// single-pass rip runs a full sweep+patch recovery — hours of extra drive time
/// the user did not ask for. Forced false, `--multipass` at 5 passes silently
/// does nothing, and the abort-for-loss gate that depends on it never runs, so
/// a damaged disc muxes to a hole-ridden file reported as written.
///
/// `max_passes == 0` means "no passes", so it is not multipass whatever the
/// mode says.
pub fn wants_multipass(rip_mode: &str, max_passes: u32) -> bool {
    rip_mode == "Multi-pass" && max_passes > 0
}

/// The `max_passes` a rip request actually carries: zeroed for anything but
/// Multi-pass. `max_passes` alone drives multipass recovery downstream
/// (`fe::plan_passes`), so a stale non-zero setting (left over from a prior
/// Multi-pass run) must not smuggle multipass recovery into a Single-pass rip.
pub fn effective_max_passes(rip_mode: &str, typed_passes: u32) -> u32 {
    if wants_multipass(rip_mode, typed_passes) {
        typed_passes
    } else {
        0
    }
}

/// Whether `--raw` (keep-encrypted) actually applies to this output.
///
/// Ciphertext passthrough only means anything for a whole-disc ISO image; for
/// any mux it would write encrypted bytes into a container that claims to hold
/// video. Mirrors the CLI's iso-only rule rather than silently forwarding the
/// setting. It also mirrors the CLI's disc-only rule: `--raw` copies ciphertext
/// straight off the drive, so it is meaningless (and refused) for an image
/// source, which is already just bytes on disk.
pub fn raw_applies(raw_setting: bool, iso_output: bool, drive_source: bool) -> bool {
    raw_setting && iso_output && drive_source
}

/// Whether the user has narrowed the tracks down to video only.
///
/// Allowed — some people want a video-only extract — but never silently: a
/// file with no audio is usually an accident, and it is far cheaper to say so
/// before the rip than after. `explicit_streams` is what separates "unticked
/// everything" from "made no choice at all", which keeps every track.
pub fn is_video_only_selection(explicit_streams: bool, audio: &[u16], sub: &[u16]) -> bool {
    explicit_streams && audio.is_empty() && sub.is_empty()
}

/// The file (or directory) the run will actually produce, for the Information
/// panel.
///
/// Answered by the ENGINE — `planned_output_name` is built from the same
/// `out_kind` dispatch and the same `title_basename` the rip itself uses.
/// This used to be a parallel `<source stem>_t<n>.<ext>` guess that ignored
/// the filename template, ignored the disc label the engine actually names
/// disc titles after, and called every whole-disc sink an MKV.
pub fn output_file_name(
    source: &str,
    dir: &str,
    format: &str,
    first_title: Option<usize>,
    template: &str,
    disc_label: &str,
) -> String {
    crate::engine::planned_output_name(source, dir, format, first_title, template, disc_label)
}

// ══ the application core ══ Model/Update/View: `App` owns all state and
// decisions; a shell only renders `App::view()`, calls `App::dispatch(cmd)`
// on input, and performs the returned `Effect`s — no behavior of its own.

use crate::engine::{KeyConfig, RipRequest, RunState};
use crate::settings::Settings;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// What Eject does for the open source: only a live drive has a tray.
#[derive(Debug, PartialEq)]
enum EjectAction {
    NothingToEject,
    Eject,
}

fn eject_action(source: &str) -> EjectAction {
    if crate::engine::is_disc_source(source) {
        EjectAction::Eject
    } else {
        EjectAction::NothingToEject
    }
}

/// A platform action the core cannot perform itself. The shell executes it and
/// usually feeds the answer back in as a `Cmd`.
#[derive(Debug, PartialEq)]
pub enum Effect {
    /// Show a file picker limited to `SOURCE_EXTS`; on choose → [`App::open_async`].
    PickSource,
    /// Show a folder picker for a disc folder; on choose → [`App::open_async`], which
    /// accepts only a disc tree (`read_disc_folder_root`).
    PickSourceFolder,
    /// Show a folder picker; on choose → set the output directory.
    PickOutputDir,
    /// Reveal a path in the platform file manager.
    Reveal(String),
    /// Open a URL in the default browser.
    OpenUrl(String),
    /// Present the settings window, its form filled from these settings.
    ShowSettings(Box<Settings>),
    /// Ask "a rip is in progress — Stop & Quit?". "Stop & Quit" calls
    /// [`App::confirm_quit`] and closes again; anything else keeps ripping.
    ConfirmQuit,
    /// No log file yet, and Log detail writes none: ask with [`log_off_question`]. "Turn on"
    /// calls [`App::enable_debug_log`]; anything else changes nothing.
    OfferDebugLog,
    /// Present the TMDB search window ([`View::search`]).
    ShowTmdbSearch,
    /// Present the about window.
    ShowAbout,
    /// Redraw: state changed.
    Redraw,
    /// Start the periodic tick that polls a running job.
    StartTicking,
    /// Stop it.
    StopTicking,
    /// Fire a native desktop notification announcing a run's end. The
    /// core builds `title` / `body` from `strings::` so all three shells
    /// present the same wording; `output_dir` is the folder the run wrote to,
    /// `None` when it did not complete (nothing to reveal). Gated on
    /// `Settings.notify_when_rip_finished`.
    NotifyRipFinished {
        title: String,
        body: String,
        output_dir: Option<String>,
    },
    Quit,
}

/// One line in the log, with its severity so a shell can colour it.
#[derive(Clone, Debug)]
pub struct LogLine {
    pub text: String,
    pub kind: LogKind,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum LogKind {
    Notice,
    Detail,
    Result,
}

// Scan a source by its kind. The ONE dispatch from a URL to a scan, shared
// by the synchronous open and the launch probe's worker thread. Free-standing
// rather than a method because the worker holds no `App`.
fn scan_source(
    path: &str,
    keys: &KeyConfig,
    tok: &OpenToken,
    ticks: OpenTicks,
) -> Result<Scanned, String> {
    if is_container(path) {
        crate::engine::scan_stream_under(path, keys, tok)
    } else if crate::engine::is_disc_source(path) {
        crate::engine::scan_disc_with_keys(path, keys, tok, ticks)
    } else {
        crate::engine::scan_with_keys_under(path, keys, tok, ticks)
    }
}

// The launch probe's scan: no drive at all is the same quiet failure as an empty tray.
fn probe_source(
    path: &str,
    keys: &KeyConfig,
    tok: &OpenToken,
    ticks: OpenTicks,
) -> Result<Scanned, String> {
    if crate::engine::is_disc_source(path) && crate::engine::list_optical_drives().is_empty() {
        return Err(String::new());
    }
    scan_source(path, keys, tok, ticks)
}

use crate::engine::{OpenTicks, OpenToken};

/// A source scan under its open's token, keying the titles `ticks` picks, as a value so
/// unit tests can swap in one that never touches a drive.
type ScanFn = fn(&str, &KeyConfig, &OpenToken, OpenTicks) -> Result<Scanned, String>;

/// (open scan, probe scan). Unit tests get a pair that refuses `disc://` outright.
#[cfg(not(test))]
const SCANNERS: (ScanFn, ScanFn) = (scan_source, probe_source);
#[cfg(test)]
const SCANNERS: (ScanFn, ScanFn) = (tests::no_drive_scan, tests::no_drive_probe);

/// The disc watch's media check. Unit tests get one that answers "unknown" untouched.
#[cfg(not(test))]
const PRESENCE: fn(&str) -> Option<bool> = crate::engine::disc_present;
#[cfg(test)]
const PRESENCE: fn(&str) -> Option<bool> = tests::no_drive_presence;

/// A key-service test: (URL, token) to the service's answer, or the failure's text.
type KeyserverCheck = fn(&str, &str) -> Result<freemkv_keysources::KeyserverAnswer, String>;

/// The key-service test. Unit tests send nothing.
const KEYSERVER_CHECK: KeyserverCheck = if cfg!(test) {
    |_, _| Ok(freemkv_keysources::KeyserverAnswer::TokenAccepted)
} else {
    ask_keyserver
};

// A Settings write Quit waited for: one still out (or whose writer died) counts as not
// saved, so the "Could not save settings" path reports it.
fn awaited_write(
    r: Result<Result<(), String>, std::sync::mpsc::RecvTimeoutError>,
) -> Result<(), String> {
    r.unwrap_or_else(|e| {
        let kind = match e {
            std::sync::mpsc::RecvTimeoutError::Timeout => std::io::ErrorKind::TimedOut,
            std::sync::mpsc::RecvTimeoutError::Disconnected => std::io::ErrorKind::Interrupted,
        };
        tracing::warn!(?kind, "settings write unfinished at quit");
        Err(std::io::Error::from(kind).to_string())
    })
}

fn settings_save_error(e: &str) -> String {
    crate::strings::fmt_or(
        "gui.log.settings_save_error",
        "Could not save settings: {e}",
        &[("e", e)],
    )
}

/// Where Quit reports settings it could not save: the window and its log close at once.
#[cfg(not(test))]
const QUIT_NOTICE: fn(&str) = |line| eprintln!("{line}");
#[cfg(test)]
const QUIT_NOTICE: fn(&str) = tests::quit_notice;

// One Settings write at a time (`order` is the App's, holding the last write's `seq`): a
// write older than one already made is skipped, so the newest settings land last whichever
// worker takes the lock first.
fn ordered_write(
    order: &Mutex<u64>,
    seq: u64,
    save: fn(&Settings) -> Result<(), String>,
    settings: &Settings,
) -> Result<(), String> {
    let mut last = order.lock().unwrap_or_else(|e| e.into_inner());
    if *last > seq {
        return Ok(());
    }
    *last = seq;
    save(settings)
}

fn scan_worker_stopped() -> String {
    crate::strings::get_or(
        "gui.log.scan_worker_stopped",
        "Source scan worker stopped before returning a result.",
    )
}

// Run `job` on a named worker thread; its answer arrives on the returned channel.
fn spawn_worker<T: Send + 'static>(
    name: &str,
    job: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<std::sync::mpsc::Receiver<T>> {
    #[cfg(test)]
    if tests::SPAWN_FAILS.with(|f| f.get()) {
        return Err(std::io::Error::other("no threads in this test"));
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let _ = tx.send(job());
        })?;
    Ok(rx)
}

/// Writes Settings to disk. Unit tests write nothing: they share one settings file.
const SAVE_SETTINGS: fn(&Settings) -> Result<(), String> = if cfg!(test) {
    |_| Ok(())
} else {
    Settings::save
};

/// The drives Open Disc finds. Unit tests have none.
const OPEN_DRIVES: fn() -> Vec<crate::engine::OpticalDrive> = if cfg!(test) {
    Vec::new
} else {
    crate::engine::list_optical_drives
};

/// How often the idle disc watch asks whether the open disc is still in its drive.
const PRESENCE_EVERY: std::time::Duration = std::time::Duration::from_secs(2);

/// The longest Done or Start waits for a presence verdict before going on without it.
const PRESENCE_SETTLE: std::time::Duration = std::time::Duration::from_secs(2);

// The autodetect disc URL: try every drive, take the one holding media.
// Named because the launch probe passes it through three places and the
// insert-the-disc Retry through one: a typo in any would scan the wrong thing.
const PROBE_SOURCE: &str = "disc://";

/// Everything the app knows. No widgets, no platform types.
pub struct App {
    pub tree: Tree,
    pub settings: Settings,
    pub page: Page,
    /// Ready-screen drive choices. Discovery never opens or scans a disc.
    pub home_drives: Vec<HomeDrive>,
    pub log: Arc<Vec<LogLine>>,
    /// Sequence number of `log[0]`; bumps on every trim or clear, so a shell
    /// that appended incrementally knows its rendered lines went stale.
    pub log_first: u64,
    pub source: String,
    /// Last answered state of the optical tray. This is separate from
    /// `source`: a failed launch probe has no open source but still proves the
    /// tray is empty.
    pub disc_present: Option<bool>,
    pub output_dir: String,
    /// Free space at `output_dir`, and the status of the saved keydb.
    free: SlowText,
    keydb_status: SlowText,
    pub format: String,
    pub log_hidden: bool,
    pub run: Option<Arc<RunState>>,
    pub run_titles: usize,
    pub run_started: Option<std::time::Instant>,
    pub info: Option<InfoRows>,
    pub result_summary: String,
    /// Typed verdict for `result_summary` — never re-derive it from the text.
    pub result_outcome: crate::engine::RunOutcome,
    pub selected_row: Option<usize>,
    /// Video codec per title, from the scan — used to warn when the chosen
    /// container cannot carry them. Public alongside the rest of the model so
    /// the container gate can be exercised without a real disc: it is the one
    /// input to `fit`/`container_mismatch`, and gating those tests
    /// behind a fixture is why they did not run in CI.
    pub video_codecs: Vec<String>,
    /// Each title's size and the disc's capacity, from the scan
    /// (`Scanned::title_sizes`, `Scanned::capacity_bytes`): the Source size row
    /// of a source that is not a file.
    pub title_sizes: Vec<u64>,
    pub capacity_bytes: u64,
    /// What each title NUMBER referred to on the scan the tree was built from,
    /// indexed by canonical title index.
    ///
    /// The ticked numbers travel to the engine, which SCANS AGAIN before it
    /// muxes them — and everything the operator does between opening the disc
    /// and pressing Start (reviewing streams, choosing a format, swapping the
    /// disc) happens in between. Sent with the request so the engine can prove
    /// its own scan still means what the tree said, instead of trusting an
    /// integer across the longest window in the app.
    pub title_ids: Vec<crate::engine::TitleIdentity>,
    /// The disc's volume id from the scan (`Scanned::volume_id`), empty for a
    /// container source or when the disc carries none.
    ///
    /// Not the disc row's text (`Scanned::label` is, with its "(no label)"
    /// fallback) — it is the string the ENGINE will build the output filename
    /// from, so the panel can name the file that will actually appear. It goes
    /// nowhere near a path without `sanitize_label`, which `title_basename` applies.
    pub disc_label: String,
    /// The disc details row: this source's name, year, kind and numbering. Session state,
    /// reset by every new scan; never saved.
    pub details: DiscDetails,
    /// The selection bar: the title choice and the language lists that decide what starts
    /// ticked. From Settings at open; the bar changes them and re-ticks the tree.
    pub pick_mode: String,
    pub pick_prefs: LangPrefs,
    // The scan the tree was built from, and its minimum title length, so a change re-ticks.
    pick_scan: Option<Scanned>,
    pick_min_secs: f64,
    /// The key set Open resolved: the rip's seed (KU §2.5). Memory only.
    seed: Option<crate::engine::KeySet>,
    /// Open or the last run refused E7034: the next Start is the insert-the-disc Retry.
    vid_retry: bool,
    /// What that E7034 was given for. For anything else the sources are asked again first:
    /// they may hold a key that needs no Volume ID.
    vid_asked: Option<VidAsked>,
    /// Open's key refusal, under the key settings it was given for (B2).
    open_refusal: Option<crate::engine::KeyRefusal>,
    /// The last final "no key" a rip of this source got, under what it was asked for.
    run_refusal: Option<crate::engine::KeyRefusal>,
    /// The launch probe's in-flight scan, if one is running.
    ///
    /// Its OWN slot, deliberately not `run`. `run` means "a rip is in
    /// progress" and `view`/`tick` read it as exactly that — putting the probe
    /// there would show `Page::Progress` for a rip that is not happening, and
    /// a Cancel button wired to nothing.
    probe: Option<Arc<ProbeState>>,
    /// A background open still checking its source, or Open Disc listing the drives.
    resolving: Option<std::sync::mpsc::Receiver<Resolved>>,
    /// The drive list Open Disc's worker asks for — a seam so tests never touch a drive.
    drives_fn: fn() -> Vec<crate::engine::OpticalDrive>,
    opening: Option<std::sync::mpsc::Receiver<OpenedSource>>,
    /// The last background open's source, token and worker.
    hold: Option<Arc<ProbeState>>,
    /// A probe or open that was dropped, until its worker lets go of the drive.
    ending: Option<Arc<ProbeState>>,
    /// An explicit drive open waiting for the probe, or for `ending`, to let go of the drive.
    pending: Option<PendingOpen>,
    /// T29's idle window for the launch probe: [`PROBE_GRACE`], shorter in tests.
    probe_window: std::time::Duration,
    /// The folder the current run writes to, fixed at Start: the setting can change mid-rip.
    run_dest: String,
    scan: ScanFn,
    probe_scan: ScanFn,
    /// An Eject in flight: the source it ejects, and its worker's verdict
    /// (collected on the tick).
    ejecting: Option<(String, std::sync::mpsc::Receiver<Result<String, String>>)>,
    /// The SCSI eject the worker runs — a seam so tests never touch a drive.
    eject_fn: fn(&str) -> Result<String, String>,
    /// The disc watch's check in flight: the source it asks about, and its verdict.
    presence: Option<(String, std::sync::mpsc::Receiver<Option<bool>>)>,
    /// When the disc watch last asked; `None` asks on the next tick.
    presence_at: Option<std::time::Instant>,
    /// The disc watch's and the ready screen's watch's cadence: [`PRESENCE_EVERY`],
    /// zero in tests.
    presence_every: std::time::Duration,
    /// The media-presence check the worker runs — a seam so tests never touch a drive.
    presence_fn: fn(&str) -> Option<bool>,
    /// A Check for updates in flight: its worker's one-line verdict, collected on the tick.
    update_check: Option<std::sync::mpsc::Receiver<String>>,
    /// The network check the worker runs — a seam so tests never reach GitHub.
    update_fn: fn(&str) -> String,
    /// What the shell last filled the Settings form from: a commit merges against it.
    settings_form: Settings,
    /// An "Update keydb" in flight: its worker's log line, collected on the tick.
    keydb: Option<std::sync::mpsc::Receiver<(LogKind, String)>>,
    /// The keydb download the worker runs — a seam so tests never reach the network.
    keydb_fn: fn(&str, &str) -> Result<String, String>,
    /// Settings ▸ Keys note: the keydb update's progress or verdict.
    keydb_note: Option<String>,
    keyserver_verdict: Option<String>,
    /// A key-service test in flight: its verdict.
    keyserver_check: Option<std::sync::mpsc::Receiver<(LogKind, String)>>,
    /// The key-service test the worker runs — a seam so tests never reach the network.
    keyserver_fn: KeyserverCheck,
    /// Matching the open disc on TMDB.
    tmdb: tmdb_match::Matcher,
    home_discovery: Option<(u64, bool, std::sync::mpsc::Receiver<Vec<HomeDrive>>)>,
    home_generation: u64,
    home_fn: fn() -> Vec<HomeDrive>,
    home_nodes_fn: fn() -> Option<Vec<String>>,
    home_present_fn: fn(&str) -> Option<bool>,
    /// Shared with the listing's worker, which alone reads and writes it.
    home_seen: Arc<HomeSeen>,
    /// When the ready screen last looked at its drives; its watch looks again every
    /// `presence_every`. `None` until the launch's own listing starts.
    home_at: Option<std::time::Instant>,
    /// A Settings write in flight, and whether its success is reported.
    saving: Option<(std::sync::mpsc::Receiver<Result<(), String>>, bool)>,
    /// Another write of the latest settings after the one in flight (and whether reported).
    save_queued: Option<bool>,
    /// The last Settings write failed: committing the form again retries it.
    settings_unsaved: bool,
    /// Held by the Settings write running, with the `seq` of the last one made.
    write_order: Arc<Mutex<u64>>,
    /// The last Settings write's sequence number, so writes land in the order asked.
    write_seq: u64,
    /// An open preflight checked again for changed ticks: its source, Stop and verdict.
    recheck: Option<(String, libfreemkv::Halt, std::sync::mpsc::Receiver<Recheck>)>,
    /// The operator chose "Stop & Quit": the close that follows is not asked again.
    quit_confirmed: bool,
    /// The diagnostic log file [`Cmd::ShowLogFile`] shows — a seam like `save_fn`.
    log_file: std::path::PathBuf,
    /// The Settings write — a seam so tests never touch the shared settings file.
    save_fn: fn(&Settings) -> Result<(), String>,
    /// Highest unreadable-sector count already announced, so the notice is
    /// not repeated on every 100 ms tick.
    reported_bad: u64,
}

/// Whether "Use at startup" is on offer for a drive: not when it already is the startup drive.
/// `shown` is the drive's `display`, the identity `prefer_home_drive` saves.
pub fn can_prefer_home_drive(startup_mode: &str, preferred_drive: &str, shown: &str) -> bool {
    !(startup_mode == "Open preferred drive" && preferred_drive == shown)
}

/// One ready-screen optical drive; `None` means presence could not be determined.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HomeDrive {
    pub device: String,
    /// `strings::drive_display`, `E:  VENDOR MODEL (rev FW)`: shown and saved as the preferred drive.
    pub display: String,
    /// The pre-1.8.7 `vendor model` label, still honoured as a saved preferred drive.
    pub legacy_label: String,
    pub present: Option<bool>,
}

/// The launch's log line: `freemkv X.Y.Z — ready`.
pub fn ready_line() -> String {
    crate::strings::fmt("gui.log.ready", &[("version", env!("CARGO_PKG_VERSION"))])
}

/// A ready-screen drive row's text: the drive and whether it holds a disc.
pub fn home_drive_label(drive: &HomeDrive) -> String {
    format!("{} — {}", drive.display, home_drive_status(drive))
}

// Whether a ready-screen drive holds a disc, in words.
fn home_drive_status(drive: &HomeDrive) -> String {
    match drive.present {
        Some(true) => crate::strings::get_or("gui.home.loaded", "Disc inserted"),
        Some(false) => crate::strings::get_or("gui.home.empty", "Empty"),
        None => crate::strings::get_or("gui.home.unknown", "Disc status unknown"),
    }
}

/// A ready-screen drive as a list row: the drive model (`VENDOR MODEL (rev FW)`) as the
/// title, and `path · status` (`/dev/sr0 · Empty`) as the subtitle. A display without the
/// OS name in front titles the row with the whole display and leads with the device.
// Only the Linux ready screen lists drives as rows; the other shells leave this unused.
#[allow(dead_code)]
pub fn home_drive_lines(drive: &HomeDrive) -> (String, String) {
    let (path, model) = drive
        .display
        .split_once("  ")
        .map(|(name, model)| (name.trim(), model.trim()))
        .filter(|(name, model)| !name.is_empty() && !model.is_empty())
        .unwrap_or((drive.device.as_str(), drive.display.trim()));
    (
        model.to_string(),
        format!("{path} · {}", home_drive_status(drive)),
    )
}

#[cfg(not(test))]
fn discover_home_drives() -> Vec<HomeDrive> {
    crate::engine::list_optical_drives()
        .into_iter()
        .map(|drive| {
            let present = HOME_PRESENCE(&format!("disc://{}", drive.device));
            HomeDrive {
                device: drive.device,
                display: drive.display,
                legacy_label: drive.legacy_label,
                present,
            }
        })
        .collect()
}

/// What the ready screen's watch asks: the drives in full, the system's list of them, and
/// whether one holds a disc. Values, so unit tests can swap in ones that touch no drive.
#[derive(Clone, Copy)]
struct HomeWatch {
    list: fn() -> Vec<HomeDrive>,
    nodes: fn() -> Option<Vec<String>>,
    present: fn(&str) -> Option<bool>,
}

/// The ready screen's media check, which leaves alone a drive Open holds for Start.
#[cfg(not(test))]
const HOME_PRESENCE: fn(&str) -> Option<bool> = crate::engine::disc_present_beside_hold;
#[cfg(test)]
const HOME_PRESENCE: fn(&str) -> Option<bool> = tests::no_drive_presence;

#[cfg(not(test))]
const HOME_DISCOVERY: fn() -> Vec<HomeDrive> = discover_home_drives;
#[cfg(test)]
const HOME_DISCOVERY: fn() -> Vec<HomeDrive> = Vec::new;

/// The system's list of optical drives. Unit tests have none, so they list every time.
#[cfg(not(test))]
const HOME_NODES: fn() -> Option<Vec<String>> = crate::engine::optical_nodes;
#[cfg(test)]
const HOME_NODES: fn() -> Option<Vec<String>> = || None;

/// The system's drive list as the last full listing found it, and the `home_generation` of
/// the drives that listing gave.
type HomeSeen = Mutex<(u64, Option<Vec<String>>)>;

impl HomeWatch {
    // One pass over the ready screen's drives, `known` from the last one. Listing sends each
    // drive an INQUIRY, so it is only for a drive that came, went or changed its disc.
    fn pass(self, known: Vec<HomeDrive>, generation: u64, seen: &HomeSeen) -> Vec<HomeDrive> {
        // Before the listing: a drive that arrives meanwhile is a change to the next pass.
        let nodes = (self.nodes)();
        let last = (generation, nodes.clone());
        let same = nodes.is_some() && *seen.lock().unwrap_or_else(|e| e.into_inner()) == last;
        let as_known = |d: &HomeDrive| (self.present)(&format!("disc://{}", d.device)) == d.present;
        if same && known.iter().all(as_known) {
            return known;
        }
        let drives = (self.list)();
        // A drive the system has but the listing missed was not ready yet: list again.
        let whole = nodes.filter(|nodes| nodes.len() <= drives.len());
        *seen.lock().unwrap_or_else(|e| e.into_inner()) = (generation, whole);
        drives
    }
}

/// The launch probe's handoff: a worker thread writes the scan result once,
/// and `App::tick` picks it up on the UI thread.
///
/// The worker produces a `Result<Scanned, String>` and NOTHING else. Every
/// `App` mutation the result implies — the tree, the log, the page — happens
/// on the tick, because `App` is the UI thread's and is not `Sync`. A worker
/// that could touch it would make the probe a second writer to the model the
/// shell is drawing from.
pub struct ProbeState {
    /// The source the worker scanned. Carried rather than re-derived on the
    /// tick, so the result is classified (container / disc / image) against
    /// exactly the path it came from.
    path: String,
    result: Mutex<Option<Result<crate::engine::Scanned, String>>>,
    /// `Release` on the store, `Acquire` on the load, so seeing `true`
    /// guarantees the `result` write is visible — the same pairing
    /// `RunState::finished` uses.
    done: AtomicBool,
    /// The probe's open token: its Stop and its progress (stop design v5 §4.3, T29).
    token: OpenToken,
    /// T29: idle-only over `token.progress`, so a CDB or key call in flight never counts.
    stall: Mutex<libfreemkv::halt::StallTimer>,
    /// After the Stop: [`PROBE_RELEASE`] windows with no CDB completing, then abandoned.
    release: Mutex<Option<libfreemkv::halt::StallTimer>>,
    window: std::time::Duration,
}

impl ProbeState {
    fn new(path: &str, window: std::time::Duration) -> Self {
        let token = OpenToken::default();
        let stall = libfreemkv::halt::StallTimer::idle_only(window, &token.progress);
        ProbeState {
            path: path.to_string(),
            result: Mutex::new(None),
            done: AtomicBool::new(false),
            token,
            stall: Mutex::new(stall),
            release: Mutex::new(None),
            window,
        }
    }

    // Whether the worker is through: it said so, or it is gone with its share of this.
    fn ended(self: &Arc<Self>) -> bool {
        self.done.load(Ordering::Acquire) || Arc::strong_count(self) == 1
    }

    // A cancelled worker that still has not let go after its release bound (a hung driver):
    // the UI stops waiting for it. Plain stall timer: a CDB hung `busy()` must not pause it.
    fn abandoned(&self) -> bool {
        if !self.token.halt.is_cancelled() {
            return false;
        }
        let mut t = self.release.lock().unwrap_or_else(|e| e.into_inner());
        let p = &self.token.progress;
        let t = t.get_or_insert_with(|| {
            libfreemkv::halt::StallTimer::new(self.window * PROBE_RELEASE, p)
        });
        matches!(t.poll(p), libfreemkv::halt::Stall::Expired)
    }

    // T29 (stop design v5 §3.1): "30 s of **idle** no-progress"; true once it cancelled.
    fn stalled(&self) -> bool {
        let mut t = self.stall.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(
            t.poll(&self.token.progress),
            libfreemkv::halt::Stall::Expired
        ) {
            self.token.halt.cancel();
        }
        self.token.halt.is_cancelled()
    }
}

/// T29, the launch probe's idle window (stop design v5 §3.1): with no progress for this
/// long the probe's open token is cancelled, and the worker lets go of the drive. A CDB
/// or key call in flight pauses it, so a slow-but-working drive still lands its result.
pub const PROBE_GRACE: std::time::Duration = std::time::Duration::from_secs(30);

/// T29 windows a cancelled probe gets to let go of the drive before the UI abandons it.
/// §3.2: a recovery READ's Stop takes "60 s + K" (K ≤ 13 s), within 3 × 30 s.
const PROBE_RELEASE: u32 = 3;

/// How long Start waits for the keydb's or the source's mount before it asks the key sources
/// anew: it runs on the window's thread.
const START_LOOK: std::time::Duration = std::time::Duration::from_millis(500);

/// What an E7034 answers for: the lookup's key settings and keydb, and what it looked up. A
/// snapshot still being taken answers for nothing.
struct VidAsked {
    asked: Arc<std::sync::OnceLock<crate::engine::KeySnapshot>>,
    titles: Vec<usize>,
    whole: bool,
}

impl VidAsked {
    // Whether it answers for `titles` (or the whole disc) too: no change seen in the settings and
    // the keydb, and nothing that needed the Volume ID left out. A silent keydb share is no
    // change, or no Start would ever read the disc.
    fn stands(&self, now: &Now, titles: &[usize], whole: bool) -> bool {
        (whole || (!self.whole && self.titles.iter().all(|t| titles.contains(t))))
            && (self.asked.get()).is_some_and(|asked| asked.no_change_seen(now.get()))
    }
}

// The key settings and the keydb as they are at a Start. The keydb's mount may not answer, so it
// is looked at only when an earlier answer is compared with them.
struct Now {
    keys: KeyConfig,
    taken: std::cell::OnceCell<crate::engine::KeySnapshot>,
}

impl Now {
    fn get(&self) -> &crate::engine::KeySnapshot {
        let take = || crate::engine::KeySnapshot::within(&self.keys, START_LOOK, None);
        self.taken.get_or_init(take)
    }

    // The same, taken in the background for a later Start to compare with.
    fn in_background(self) -> Arc<std::sync::OnceLock<crate::engine::KeySnapshot>> {
        // One without an answer is taken anew, with more time.
        if let Some(taken) = self.taken.into_inner().filter(|t| t.answered()) {
            return Arc::new(taken.into());
        }
        let (cell, keys) = (Arc::new(std::sync::OnceLock::new()), self.keys);
        let filled = cell.clone();
        let _ = std::thread::Builder::new()
            .name("key-snapshot".into())
            .spawn(move || filled.set(crate::engine::KeySnapshot::of(&keys)));
        cell
    }
}

/// A drive is single-open, so a second scan while the probe holds it fails for a
/// readable disc. The open waits; if it names the probe's own source it adopts the result.
struct PendingOpen {
    path: String,
    background: bool,
}

/// The titles a background open's preflight checked, and its verdict.
type CheckedPreflight = (Vec<usize>, Result<Vec<String>, String>);

/// A recheck's answer: the key set it judged with (topped up), and its verdict.
type Recheck = (
    Option<libfreemkv::keys::KeyRing>,
    Result<Vec<String>, String>,
);

struct OpenedSource {
    path: String,
    scanned: Result<Scanned, String>,
    preflight: Option<CheckedPreflight>,
}

/// What an open's source check found: the path to open, with the line to log first if any, or
/// the Notice that refuses it.
type Resolved = Result<(String, Option<(LogKind, String)>), String>;

/// An explicit Open Disc, given the drives found: the log line and the URL to scan (`None` =
/// no drive, stop).
pub(crate) fn disc_open_plan(
    drives: &[crate::engine::OpticalDrive],
) -> (LogKind, String, Option<String>) {
    use crate::strings::{fmt_or, get_or};
    match drives {
        [] => (
            LogKind::Notice,
            get_or(
                "gui.log.no_drive",
                "No optical drive found. Connect a Blu-ray/DVD drive with a disc.",
            ),
            None,
        ),
        // One drive → that device; several → autodetect the one with media. The label is
        // the drive's own vendor/model string (hardware-supplied), so it is sanitized.
        [d] => (
            LogKind::Detail,
            fmt_or(
                "gui.log.opening_drive",
                "Opening {label} ({device})",
                &[("label", &d.display), ("device", &d.device)],
            ),
            Some(format!("disc://{}", d.device)),
        ),
        _ => {
            let list = drives
                .iter()
                .map(|d| d.list_line.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let n = drives.len().to_string();
            (
                LogKind::Detail,
                fmt_or(
                    "gui.log.drives_found",
                    "{n} drives found: {list} — using the one with a disc",
                    &[("n", &n), ("list", &list)],
                ),
                Some(PROBE_SOURCE.to_string()),
            )
        }
    }
}

// Open Disc's source: list the drives and pick one.
fn resolve_disc(list: fn() -> Vec<crate::engine::OpticalDrive>) -> Resolved {
    // A panicked listing is a failure to report, not an empty drive list.
    let drives = std::panic::catch_unwind(list).map_err(|_| {
        crate::strings::get_or(
            "gui.log.drive_scan_failed",
            "Could not list the optical drives (internal error).",
        )
    })?;
    match disc_open_plan(&drives) {
        (kind, line, Some(url)) => Ok((url, Some((kind, line)))),
        (_, line, None) => Err(line),
    }
}

impl App {
    /// List connected drives and tray presence off the UI thread.
    pub fn discover_home(&mut self) -> Vec<Effect> {
        self.discover_home_with_auto(true)
    }

    fn discover_home_with_auto(&mut self, auto_open: bool) -> Vec<Effect> {
        if self.home_discovery.is_some() || !self.source.is_empty() || self.opening() {
            return Vec::new();
        }
        let watch = HomeWatch {
            list: self.home_fn,
            nodes: self.home_nodes_fn,
            present: self.home_present_fn,
        };
        let (known, generation) = (self.home_drives.clone(), self.home_generation);
        let seen = Arc::clone(&self.home_seen);
        match spawn_worker("home-drives", move || watch.pass(known, generation, &seen)) {
            Ok(rx) => {
                // From here on the ready screen is watched, whatever this listing finds.
                self.home_at = Some(std::time::Instant::now());
                self.home_discovery = Some((generation, auto_open, rx));
                vec![Effect::StartTicking]
            }
            Err(_) => Vec::new(),
        }
    }

    /// The ready screen's Open action always names the chosen drive.
    pub fn home_drive_source(&self, index: usize) -> Option<String> {
        self.home_drives
            .get(index)
            .map(|d| format!("disc://{}", d.device))
    }

    /// Remember this drive (OS name plus model) for the next startup. Duplicates
    /// never qualify for an unattended open.
    pub fn prefer_home_drive(&mut self, index: usize) -> Vec<Effect> {
        let Some(drive) = self.home_drives.get(index) else {
            return Vec::new();
        };
        self.settings.preferred_drive = drive.display.clone();
        self.settings.startup_mode = "Open preferred drive".into();
        let mut fx = self.save_settings(false);
        fx.push(Effect::Redraw);
        fx
    }

    fn apply_home_drives(&mut self, drives: Vec<HomeDrive>, auto_open: bool) -> Vec<Effect> {
        let loaded: Vec<_> = drives.iter().filter(|d| d.present == Some(true)).collect();
        let target = match self.settings.startup_mode.as_str() {
            "Open any loaded disc" if loaded.len() == 1 => Some(loaded[0]),
            "Open preferred drive" => {
                // A saved value is the shown identity; older settings hold the bare label.
                let want = &self.settings.preferred_drive;
                let preferred: Vec<_> = drives
                    .iter()
                    .filter(|d| d.display == *want || d.legacy_label == *want)
                    .collect();
                (preferred.len() == 1)
                    .then(|| preferred[0])
                    .filter(|d| d.present == Some(true))
            }
            _ => None,
        }
        .filter(|_| auto_open)
        .map(|d| d.device.clone());
        self.disc_present = if drives.iter().any(|d| d.present == Some(true)) {
            Some(true)
        } else if drives.iter().all(|d| d.present == Some(false)) {
            Some(false)
        } else {
            None
        };
        self.home_drives = drives;
        if let Some(device) = target {
            let mut fx = self.open_probe(&format!("disc://{device}"));
            fx.push(Effect::Redraw);
            return fx;
        }
        vec![Effect::Redraw]
    }

    fn poll_home(&mut self) -> Vec<Effect> {
        let answer = match self.home_discovery.as_ref().map(|(_, _, rx)| rx.try_recv()) {
            Some(Ok(drives)) => drives,
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => Vec::new(),
            Some(Err(std::sync::mpsc::TryRecvError::Empty)) => return Vec::new(),
            None => {
                // #101: the ready screen lists its drives again on the watch's cadence,
                // so a disc inserted or removed after launch shows without a restart.
                let due = self
                    .home_at
                    .is_some_and(|t| t.elapsed() >= self.presence_every);
                if due && self.watching_home() {
                    self.home_at = Some(std::time::Instant::now());
                    // Already ticking: the tick is what got here.
                    let _ = self.discover_home_with_auto(false);
                }
                return Vec::new();
            }
        };
        self.home_at = Some(std::time::Instant::now());
        // Only the launch's own listing may auto-open (`discover_home`).
        let (generation, launch) = self
            .home_discovery
            .take()
            .map(|(generation, auto_open, _)| (generation, auto_open))
            .unwrap_or((u64::MAX, false));
        if generation != self.home_generation
            || !self.source.is_empty()
            || self.opening()
            || self.run.is_some()
        {
            return Vec::new();
        }
        if launch {
            self.restate_ready();
        }
        let before = (self.home_drives.clone(), self.disc_present);
        let fx = self.apply_home_drives(answer, launch);
        // A watch that found the drives as they were redraws nothing.
        if !launch
            && fx == [Effect::Redraw]
            && before == (self.home_drives.clone(), self.disc_present)
        {
            return Vec::new();
        }
        fx
    }

    // The ready screen's watch runs from its first listing on, while nothing else uses the
    // drives; an empty listing too, as the drive may only be off the bus for a moment.
    fn watching_home(&self) -> bool {
        self.page == Page::Empty
            && self.source.is_empty()
            && self.home_at.is_some()
            && self.run.is_none()
            && self.probe.is_none()
            && !self.opening()
            && self.ejecting.is_none()
    }

    pub fn new() -> Self {
        let settings = Settings::load();
        let output_dir = settings.dest_dir.clone();
        // `Settings::load` normalizes the container to one the picker offers.
        let format = settings.container.clone();
        let mut app = App {
            tree: Tree::default(),
            settings_form: settings.clone(),
            settings,
            page: Page::Empty,
            home_drives: Vec::new(),
            log: Arc::default(),
            log_first: 0,
            source: String::new(),
            disc_present: None,
            output_dir,
            free: SlowText::default(),
            keydb_status: SlowText::default(),
            format,
            log_hidden: false,
            run: None,
            run_titles: 0,
            run_started: None,
            info: None,
            result_summary: String::new(),
            result_outcome: crate::engine::RunOutcome::default(),
            selected_row: None,
            video_codecs: Vec::new(),
            title_sizes: Vec::new(),
            capacity_bytes: 0,
            title_ids: Vec::new(),
            disc_label: String::new(),
            details: DiscDetails::default(),
            pick_mode: String::new(),
            pick_prefs: LangPrefs::default(),
            pick_scan: None,
            pick_min_secs: 0.0,
            seed: None,
            vid_retry: false,
            vid_asked: None,
            open_refusal: None,
            run_refusal: None,
            probe: None,
            resolving: None,
            drives_fn: OPEN_DRIVES,
            opening: None,
            hold: None,
            ending: None,
            pending: None,
            probe_window: PROBE_GRACE,
            run_dest: String::new(),
            scan: SCANNERS.0,
            probe_scan: SCANNERS.1,
            ejecting: None,
            eject_fn: crate::engine::eject_source,
            presence: None,
            presence_at: None,
            presence_every: PRESENCE_EVERY,
            presence_fn: PRESENCE,
            update_check: None,
            update_fn: crate::settings::check_for_update,
            keydb: None,
            keydb_fn: crate::settings::update_keydb,
            keydb_note: None,
            keyserver_verdict: None,
            keyserver_check: None,
            keyserver_fn: KEYSERVER_CHECK,
            tmdb: Default::default(),
            home_discovery: None,
            home_generation: 0,
            home_fn: HOME_DISCOVERY,
            home_nodes_fn: HOME_NODES,
            home_present_fn: HOME_PRESENCE,
            home_seen: Arc::default(),
            home_at: None,
            saving: None,
            save_queued: None,
            settings_unsaved: false,
            write_order: Arc::default(),
            write_seq: 0,
            recheck: None,
            quit_confirmed: false,
            log_file: crate::app_entry::gui_log_path(),
            save_fn: SAVE_SETTINGS,
            reported_bad: 0,
        };
        app.say(LogKind::Result, &ready_line());
        app
    }

    // #100: the launch line is written before any window exists and has not shown on Linux
    // since 1.8.6 (cause not pinned down). Restate it when the launch drive listing answers,
    // so every shell repaints the log with its window up; only while nothing else was said.
    fn restate_ready(&mut self) {
        let ready = ready_line();
        if self.log_first == 0 && self.log.len() == 1 && self.log[0].text == ready {
            self.clear_log();
            self.say(LogKind::Result, &ready);
        }
    }

    // Newest lines kept on screen: unbounded growth during a multi-hour rip both eats memory
    // and slows every tick, since shells re-read the WHOLE buffer each time.
    const LOG_MAX: usize = 5_000;
    /// Dropped per trim, so a long rip pays the O(n) drain rarely instead of
    /// once per line.
    const LOG_TRIM: usize = 1_000;

    fn clear_log(&mut self) {
        self.log_first += self.log.len() as u64;
        self.log = Arc::default();
    }

    pub fn say(&mut self, kind: LogKind, text: &str) {
        let log = Arc::make_mut(&mut self.log);
        log.push(LogLine {
            text: text.into(),
            kind,
        });
        if log.len() > Self::LOG_MAX {
            // Oldest first: the tail is where a failure surfaces. No "elided" notice
            // line, since `gui.log.elided` doesn't exist and i18n is pinned to a
            // release tag — the alternative is one untranslated string. Debt recorded.
            log.drain(..Self::LOG_TRIM);
            self.log_first += Self::LOG_TRIM as u64;
        }
    }

    /// Which codec-gated containers could hold at least one title: with no codec information
    /// (an unscanned or container source) every one: the UI must not hide an option on a guess.
    pub fn fit(&self) -> Fit {
        let known: Vec<&String> = self.video_codecs.iter().filter(|c| !c.is_empty()).collect();
        let any = |allowed: &[&str]| {
            known.is_empty() || known.iter().any(|c| allowed.contains(&c.as_str()))
        };
        Fit {
            mp4: any(MP4_VIDEO),
            mpg: any(MPG_VIDEO),
        }
    }

    /// The output formats this source can actually produce.
    pub fn offered_formats(&self) -> Vec<Vec<&'static str>> {
        output_formats(!is_container(&self.source), self.fit())
    }

    /// The format this rip will ACTUALLY use.
    ///
    /// `self.format` is the user's standing preference and outlives the source it was chosen
    /// for — `open()` deliberately does not reset it. But a new source may not offer it, so
    /// every consumer (the view, the progress captions, the output filename, the `RipRequest`)
    /// reads the format through here rather than the raw preference, giving one answer instead
    /// of one per caller.
    pub fn effective_format(&self) -> String {
        let offered = self.offered_formats();
        reconcile_format(&self.format, &offered).to_string()
    }

    /// Why the current format cannot hold the ticked titles, if it cannot.
    ///
    /// Answered from the scan, before any rip: a container that will certainly
    /// fail should say so while the user can still change it.
    pub fn container_mismatch(&self) -> Option<String> {
        let format = self.effective_format();
        let (container, allowed) = if format.contains("MP4") {
            ("MP4", MP4_VIDEO)
        } else if format.contains("MPG") {
            ("MPG", MPG_VIDEO)
        } else {
            return None;
        };
        let ticked = self.tree.ticked_titles();
        let mut bad: Vec<&str> = ticked
            .iter()
            .filter_map(|i| self.video_codecs.get(*i))
            .map(|c| c.as_str())
            .filter(|c| !c.is_empty() && !allowed.contains(c))
            .collect();
        bad.sort_unstable();
        bad.dedup();
        if bad.is_empty() {
            return None;
        }
        Some(crate::strings::fmt(
            "gui.log.container_mismatch",
            &[("container", container), ("codecs", &bad.join(" or "))],
        ))
    }

    pub fn running(&self) -> bool {
        self.run.is_some()
    }

    /// Whether `cmd` must wait for a rip, an eject or an open; only Close may end an open.
    pub fn blocked(&self, cmd: &Cmd) -> bool {
        blocked_while_running(cmd)
            && (self.running() || self.ejecting.is_some() || (self.opening() && *cmd != Cmd::Close))
    }

    /// The single entry point for every user action, on every platform.
    pub fn dispatch(&mut self, cmd: Cmd) -> Vec<Effect> {
        if self.blocked(&cmd) {
            return vec![];
        }
        match cmd {
            Cmd::Open => vec![Effect::PickSource],
            Cmd::OpenFolder => vec![Effect::PickSourceFolder],
            Cmd::SetOutput => vec![Effect::PickOutputDir],
            Cmd::Close => {
                if self.source.is_empty() && self.probe.is_none() && !self.opening() {
                    // A Result whose disc already left closes like Done.
                    if self.page == Page::Result {
                        return self.dismiss_result();
                    }
                    return vec![Effect::Redraw];
                }
                self.close_source();
                self.say(
                    LogKind::Result,
                    &crate::strings::get("gui.log.source_closed"),
                );
                let mut fx = self.discover_home_with_auto(false);
                fx.push(Effect::Redraw);
                fx
            }
            Cmd::Run => {
                // No presence check may overlap the rip's drive open.
                self.settle_presence();
                self.start_run()
            }
            Cmd::Cancel => {
                if let Some(st) = &self.run {
                    st.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    self.say(LogKind::Result, &crate::strings::get("gui.log.cancelling"));
                }
                vec![Effect::Redraw]
            }
            Cmd::Eject => self.start_eject(),
            Cmd::SelectAll => {
                self.tree.set_all(true);
                vec![Effect::Redraw]
            }
            Cmd::SelectNone => {
                self.tree.set_all(false);
                vec![Effect::Redraw]
            }
            Cmd::Invert => {
                self.tree.invert();
                vec![Effect::Redraw]
            }
            Cmd::ClearLog => {
                self.clear_log();
                vec![Effect::Redraw]
            }
            Cmd::ToggleLog => {
                self.log_hidden = !self.log_hidden;
                vec![Effect::Redraw]
            }
            Cmd::ShowLogFile => self.show_log_file(),
            Cmd::Settings => {
                self.settings_form = self.settings.clone();
                self.fresh_keydb_line();
                vec![Effect::ShowSettings(Box::new(self.settings_form.clone()))]
            }
            Cmd::CommitSettings(edited) => self.commit_form(*edited),
            Cmd::UpdateKeydb { url, path } => self.update_keydb(url, path),
            Cmd::TestKeyserver { url, token } => self.test_keyserver(&url, &token),
            Cmd::TestTmdb(key) => self.test_tmdb_key(&key),
            Cmd::SearchTmdb => self.open_tmdb_search(),
            Cmd::About => {
                self.keydb_status.forget();
                vec![Effect::ShowAbout]
            }
            Cmd::Docs => vec![Effect::OpenUrl("https://freemkv.org/docs".into())],
            Cmd::CheckUpdates => {
                // Actually check. A menu item that only *says* it is checking
                // is worse than no menu item.
                self.say(
                    LogKind::Result,
                    &crate::strings::get("gui.log.checking_updates"),
                );
                if self.update_check.is_some() {
                    return vec![Effect::Redraw];
                }
                // The check blocks on the network, so it runs off the UI thread.
                let check = self.update_fn;
                match spawn_worker("update-check", move || check(env!("CARGO_PKG_VERSION"))) {
                    Ok(rx) => self.update_check = Some(rx),
                    Err(e) => return self.refused(&e.to_string()),
                }
                vec![Effect::Redraw, Effect::StartTicking]
            }
            Cmd::SetFormat(f) => {
                self.format = f.to_string();
                if let Some(m) = self.container_mismatch() {
                    self.say(LogKind::Notice, &m);
                }
                vec![Effect::Redraw]
            }
            Cmd::Quit => {
                self.stop_opens();
                self.flush_settings();
                vec![Effect::Quit]
            }
            Cmd::QuitRequested => {
                if needs_rip_confirmation(self.running(), self.quit_confirmed) {
                    return vec![Effect::ConfirmQuit];
                }
                self.stop_opens();
                self.flush_settings();
                vec![Effect::Quit]
            }
        }
    }

    // Show the log file, or say why there is none. An existing one is shown even when nothing
    // is being written to it, with a line saying so.
    fn show_log_file(&mut self) -> Vec<Effect> {
        let writes = crate::app_entry::logs_to_file(&self.settings.log_level);
        let path = self.log_file.display().to_string();
        // One deleted while the app runs is started anew.
        if writes && !self.log_file.is_file() {
            crate::app_entry::set_gui_log_level(&self.settings.log_level);
        }
        if self.log_file.is_file() {
            if !writes {
                let level = log_level_label(&self.settings.log_level);
                self.say(
                    LogKind::Notice,
                    &crate::strings::fmt_or(
                        "gui.log.log_file_stale",
                        "Nothing new is written to the log file while Log detail is {level}.",
                        &[("level", &level)],
                    ),
                );
            }
            return vec![Effect::Reveal(path), Effect::Redraw];
        }
        if !writes {
            return vec![Effect::OfferDebugLog];
        }
        self.say_log_file_failed();
        vec![Effect::Redraw]
    }

    fn say_log_file_failed(&mut self) {
        let path = self.log_file.display().to_string();
        self.say(
            LogKind::Notice,
            &crate::strings::fmt_or(
                "gui.log.log_file_failed",
                "The log file could not be created: {path}",
                &[("path", &path)],
            ),
        );
    }

    /// The user answered [`Effect::OfferDebugLog`] with "Turn on": Debug detail from now on,
    /// saved. An open Settings form must show it (see [`App::settings_form`]), or its next
    /// commit would put the old value back.
    pub fn enable_debug_log(&mut self) -> Vec<Effect> {
        self.settings.log_level = DEBUG_LOG_LEVEL.into();
        self.settings_form.log_level = DEBUG_LOG_LEVEL.into();
        if crate::app_entry::set_gui_log_level(DEBUG_LOG_LEVEL) {
            let path = self.log_file.display().to_string();
            self.say(
                LogKind::Result,
                &crate::strings::fmt_or(
                    "gui.log.log_file_on",
                    "Log detail is now Debug. The log file is {path}",
                    &[("path", &path)],
                ),
            );
        } else {
            self.say_log_file_failed();
        }
        let mut fx = self.save_settings(false);
        fx.push(Effect::Redraw);
        fx
    }

    /// The operator answered [`Effect::ConfirmQuit`] with "Stop & Quit": latch it,
    /// cancel the rip, and wait (bounded by `QUIT_GRACE`) for the worker to put
    /// its output down before the shell lets the process go.
    pub fn confirm_quit(&mut self) {
        self.quit_confirmed = true;
        let _ = self.dispatch(Cmd::Cancel);
        if let Some(run) = self.run.clone() {
            crate::engine::await_worker_exit(&run, crate::engine::QUIT_GRACE);
        }
        self.flush_settings();
    }

    /// The folder the Result page's "Show in Folder" opens: the one the last rip wrote,
    /// which a Settings commit during the rip does not move.
    pub fn result_dir(&self) -> &str {
        match self.run_dest.is_empty() {
            true => &self.output_dir,
            false => &self.run_dest,
        }
    }

    /// What the shell fills the Settings form from and reads it back onto.
    pub fn settings_form(&self) -> &Settings {
        &self.settings_form
    }

    // Apply a committed form: unchanged is silent (unless the last write failed, which a
    // commit retries); otherwise merge (see `commit_settings`), follow a new default folder,
    // save and report. A commit whose only edit was refused writes and reports nothing.
    fn commit_form(&mut self, edited: Settings) -> Vec<Effect> {
        let before = self.settings_form.clone();
        if edited == before && !self.settings_unsaved {
            return Vec::new();
        }
        let dest = edited.dest_dir.clone();
        let new_dest = dest != before.dest_dir && !dest.trim().is_empty();
        // The form base is what the controls hold after validation (a shell refills a
        // refused field from it); the merge, which keeps bar picks, lives in `self.settings`.
        let mut read = edited.clone();
        let prior = self.settings.clone();
        let merged = self.commit_settings(&before, edited);
        read.presentation_language = merged.presentation_language;
        self.settings_form = read;
        // A one-off folder pick survives an edit elsewhere in the form.
        if new_dest {
            self.output_dir = dest;
        }
        if self.settings == prior && !self.settings_unsaved {
            return vec![Effect::Redraw];
        }
        if self.settings.log_level != prior.log_level {
            crate::app_entry::set_gui_log_level(&self.settings.log_level);
        }
        let mut fx = self.save_settings(true);
        self.tmdb_settings_changed(&prior);
        if self.tmdb.waiting() {
            fx.push(Effect::StartTicking);
        }
        fx.push(Effect::Redraw);
        fx
    }

    // Write the settings off the UI thread, one write at a time: a request during a write
    // queues one more, of the settings as they are then. `announce` reports success.
    fn save_settings(&mut self, announce: bool) -> Vec<Effect> {
        if self.saving.is_some() {
            self.save_queued = Some(self.save_queued.unwrap_or(false) || announce);
            return vec![Effect::StartTicking];
        }
        let (save, settings) = (self.save_fn, self.settings.clone());
        let order = self.write_order.clone();
        self.write_seq += 1;
        let seq = self.write_seq;
        match spawn_worker("settings-save", move || {
            ordered_write(&order, seq, save, &settings)
        }) {
            Ok(rx) => {
                self.saving = Some((rx, announce));
                vec![Effect::StartTicking]
            }
            // No thread to spare: write here rather than lose the change.
            Err(_) => {
                let r = (self.save_fn)(&self.settings);
                self.settings_written(r, announce);
                Vec::new()
            }
        }
    }

    fn settings_written(&mut self, r: Result<(), String>, announce: bool) {
        self.settings_unsaved = r.is_err();
        match r {
            Ok(()) if announce => self.say(
                LogKind::Result,
                &crate::strings::get_or("gui.log.settings_saved", "Settings saved"),
            ),
            Ok(()) => {}
            Err(e) => self.say(LogKind::Notice, &settings_save_error(&e)),
        }
    }

    // Report a finished Settings write, then start the one queued behind it.
    fn poll_save(&mut self) -> Vec<Effect> {
        let r = match self.saving.as_ref().map(|(rx, _)| rx.try_recv()) {
            None | Some(Err(std::sync::mpsc::TryRecvError::Empty)) => return Vec::new(),
            Some(Ok(r)) => r,
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                Err(std::io::Error::from(std::io::ErrorKind::Interrupted).to_string())
            }
        };
        let announce = self.saving.take().is_some_and(|(_, a)| a);
        self.settings_written(r, announce);
        let mut fx = vec![Effect::Redraw];
        if let Some(again) = self.save_queued.take() {
            fx.extend(self.save_settings(again));
        }
        fx
    }

    // Quitting: wait (bounded) for the write in flight, then write the queued latest
    // settings after it (bounded), so a choice made just before Quit is not lost.
    fn flush_settings(&mut self) {
        const BOUND: std::time::Duration = std::time::Duration::from_secs(2);
        let queued = self.save_queued.take();
        if let Some((rx, announce)) = self.saving.take() {
            let r = awaited_write(rx.recv_timeout(BOUND));
            // A queued write of the latest settings follows: its outcome is the one to report.
            if r.is_ok() || queued.is_none() {
                self.written_at_quit(r, announce);
            }
        }
        if queued.is_none() {
            return;
        }
        let (save, settings) = (self.save_fn, self.settings.clone());
        let order = self.write_order.clone();
        self.write_seq += 1;
        let seq = self.write_seq;
        let r = match spawn_worker("settings-save", move || {
            ordered_write(&order, seq, save, &settings)
        }) {
            Ok(rx) => awaited_write(rx.recv_timeout(BOUND)),
            Err(_) => ordered_write(&self.write_order, seq, self.save_fn, &self.settings),
        };
        self.written_at_quit(r, false);
    }

    fn written_at_quit(&mut self, r: Result<(), String>, announce: bool) {
        if let Err(e) = &r {
            QUIT_NOTICE(&settings_save_error(e));
        }
        self.settings_written(r, announce);
    }

    // Test the key service with the form's URL and token by the key layer's own request, so
    // the form cannot accept settings a rip would fail with. It runs off the UI thread.
    fn test_keyserver(&mut self, url: &str, token: &str) -> Vec<Effect> {
        use crate::strings::get_or;
        let url = &crate::settings::clean_key_service_field("url", url);
        let token = &crate::settings::clean_key_service_field("token", token);
        // A later check replaces one still running, including an immediate verdict.
        self.keyserver_check = None;
        if url.is_empty() {
            let msg = get_or("gui.log.no_keyserver", "No key service URL set.");
            self.keyserver_verdict_is(LogKind::Result, msg);
            return vec![Effect::Redraw];
        }
        if let Err(r) = freemkv_keysources::check_keyserver_url_static(url) {
            tracing::warn!(
                target: "freemkv::keysource",
                url_chars = url.chars().count(),
                "key-service test: the URL was refused by its form; nothing was sent"
            );
            let verdict = keyserver_rejected_line(&r.message);
            self.keyserver_verdict_is(verdict.0, verdict.1);
            return vec![Effect::Redraw];
        }
        let (check, sent) = (self.keyserver_fn, (url.to_owned(), token.to_owned()));
        match spawn_worker("keyserver-check", move || {
            keyserver_check_line(check(&sent.0, &sent.1))
        }) {
            Ok(rx) => {
                self.keyserver_check = Some(rx);
                self.keyserver_verdict = None;
                vec![Effect::Redraw, Effect::StartTicking]
            }
            Err(_) => {
                let verdict = keyserver_check_line((self.keyserver_fn)(url, token));
                self.keyserver_verdict_is(verdict.0, verdict.1);
                vec![Effect::Redraw]
            }
        }
    }

    fn keyserver_verdict_is(&mut self, kind: LogKind, msg: String) {
        self.say(kind, &msg);
        self.keyserver_verdict = Some(msg);
    }

    // Log a finished key-service test.
    fn poll_keyserver(&mut self) -> Vec<Effect> {
        let (kind, msg) = match self.keyserver_check.as_ref().map(|rx| rx.try_recv()) {
            None | Some(Err(std::sync::mpsc::TryRecvError::Empty)) => return Vec::new(),
            Some(Ok(verdict)) => verdict,
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => keyserver_check_line(Err(
                std::io::Error::from(std::io::ErrorKind::Interrupted).to_string(),
            )),
        };
        self.keyserver_check = None;
        self.keyserver_verdict_is(kind, msg);
        vec![Effect::Redraw]
    }

    /// The last key-service check's verdict line, for a shell to show; `None` while a
    /// check runs.
    #[allow(dead_code)] // the server bin compiles `ui` without a Settings window
    pub fn keyserver_verdict(&self) -> Option<&str> {
        self.keyserver_verdict.as_deref()
    }

    // Download the keydb off the UI thread, one at a time; the tick reports it.
    fn update_keydb(&mut self, mut url: String, mut path: String) -> Vec<Effect> {
        use crate::strings::get_or;
        if self.keydb.is_some() {
            self.keydb_note = Some(get_or(
                "gui.set.keydb_busy",
                "A keydb update is already running — please wait.",
            ));
            return vec![Effect::Redraw];
        }
        if url.is_empty() {
            url = self.settings.keydb_url.clone();
        }
        if path.is_empty() {
            path = self.settings.keydb_path.clone();
        }
        if url.trim().is_empty() {
            self.keydb_note = Some(get_or(
                "gui.set.keydb_no_url",
                "No keydb update URL set — add one above, then click Update.",
            ));
            return vec![Effect::Redraw];
        }
        self.say(
            LogKind::Result,
            &get_or("gui.log.fetching_keydb", "Fetching keydb…"),
        );
        let fetch = self.keydb_fn;
        let spawned = spawn_worker("keydb-update", move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fetch(&url, &path)));
            keydb_update_line(r)
        });
        let Ok(rx) = spawned else {
            let msg = get_or(
                "gui.log.keydb_worker_failed",
                "keydb update failed — internal error",
            );
            self.say(LogKind::Notice, &msg);
            self.keydb_note = Some(msg);
            return vec![Effect::Redraw];
        };
        self.keydb_note = Some(get_or(
            "gui.set.keydb_updating",
            "Updating keydb… downloading, please wait.",
        ));
        self.keydb = Some(rx);
        vec![Effect::Redraw, Effect::StartTicking]
    }

    /// File ▸ Open Disc: list the drives on a worker, since each is sent a command; the tick
    /// says what was found, or that there is none, and opens it (`disc_open_plan`).
    pub fn open_disc(&mut self) -> Vec<Effect> {
        let list = self.drives_fn;
        self.resolve_in_background(None, move || resolve_disc(list))
    }

    /// Open a file or folder dropped on the window, or say that it is not a source.
    pub fn open_dropped(&mut self, path: &str) -> Vec<Effect> {
        let dropped = path.to_owned();
        self.resolve_in_background(Some(path), move || {
            resolve_dropped(&dropped).map(|path| (path, None))
        })
    }

    /// Open a source before returning: scan it, rebuild the tree, report honestly on failure.
    /// For scripted runs; a user's open must not hold the window ([`App::open_async`]).
    pub fn open(&mut self, path: &str) -> Vec<Effect> {
        // Called directly, past `dispatch`'s gate.
        if self.running() {
            return vec![];
        }
        if self.ejecting.is_some() {
            return vec![Effect::Redraw];
        }
        let path = match resolve_source(path) {
            Ok(path) => path,
            Err(notice) => {
                self.say(LogKind::Notice, &notice);
                let mut fx = self.first_home_listing();
                fx.push(Effect::Redraw);
                return fx;
            }
        };
        let path = path.as_str();
        self.drop_home_listing();
        self.resolving = None;
        self.opening = None;
        let hold = self.hold.take();
        self.drop_open(hold);
        if let Some(fx) = self.wait_for_probe(path, false) {
            return fx;
        }
        self.stop_opens();
        let mut fx = self.open_inner(path, false);
        fx.extend(self.first_home_listing());
        // A failed open may have returned to the ready screen and its drives.
        if self.watching_disc() || self.watching_home() {
            fx.push(Effect::StartTicking);
        }
        fx
    }

    /// Check the source, scan and preflight away from the UI thread; tick applies the result.
    pub fn open_async(&mut self, path: &str) -> Vec<Effect> {
        // A drive or another URL is no folder.
        if path.contains("://") {
            return match self.blocked(&Cmd::Open) {
                true => vec![],
                false => self.open_resolved(path),
            };
        }
        let picked = path.to_owned();
        self.resolve_in_background(Some(path), move || {
            resolve_source(&picked).map(|path| (path, None))
        })
    }

    // Find out what to open on a worker, as a path on a stalled mount or a slow drive can hold
    // even that for minutes; `poll_resolving` takes the answer. `path` is what the log names.
    fn resolve_in_background(
        &mut self,
        path: Option<&str>,
        resolve: impl FnOnce() -> Resolved + Send + 'static,
    ) -> Vec<Effect> {
        if self.blocked(&Cmd::Open) {
            return vec![];
        }
        match spawn_worker("resolve-source", resolve) {
            Ok(rx) => {
                if let Some(path) = path {
                    let name = std::path::Path::new(path).file_name();
                    self.say_opening(&name.map_or(path.into(), |n| n.to_string_lossy()));
                }
                // A drive listing still out is dropped, and a refusal starts another.
                self.drop_home_listing();
                self.resolving = Some(rx);
                vec![Effect::Redraw, Effect::StartTicking]
            }
            Err(e) => self.scan_not_started(&e),
        }
    }

    /// Open the start screen's drive `index` in the background.
    pub fn open_home_drive(&mut self, index: usize) -> Vec<Effect> {
        let Some(source) = self.home_drive_source(index) else {
            return vec![];
        };
        if !self.running() && !self.opening() && self.ejecting.is_none() {
            let name = self.home_drives[index].display.clone();
            self.say_opening(&name);
        }
        self.open_async(&source)
    }

    // The page shows nothing of a background open until it is done, so the log says it began.
    fn say_opening(&mut self, what: &str) {
        let what = crate::strings::sanitize_display(what);
        self.say(
            LogKind::Detail,
            &crate::strings::fmt_or("rip.opening", "Opening {device}...", &[("device", &what)]),
        );
    }

    // Collect a background open's source check: open it, or say why not and leave whatever is
    // open as it is.
    fn poll_resolving(&mut self) -> Vec<Effect> {
        let resolved = match self.resolving.as_ref().map(|rx| rx.try_recv()) {
            None | Some(Err(std::sync::mpsc::TryRecvError::Empty)) => return Vec::new(),
            Some(Ok(resolved)) => resolved,
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => Err(scan_worker_stopped()),
        };
        self.resolving = None;
        match resolved {
            Ok((path, found)) => {
                if let Some((kind, line)) = found {
                    self.say(kind, &line);
                }
                self.open_resolved(&path)
            }
            Err(notice) => {
                self.say(LogKind::Notice, &notice);
                let mut fx = self.first_home_listing();
                fx.push(Effect::Redraw);
                fx
            }
        }
    }

    // Started with a source, the app never listed its drives; when that source does not
    // open, the ready screen it lands on needs them.
    fn first_home_listing(&mut self) -> Vec<Effect> {
        match self.home_at.is_none() && self.page == Page::Empty {
            true => self.discover_home_with_auto(false),
            false => Vec::new(),
        }
    }

    // The background open of a source that passed its check.
    fn open_resolved(&mut self, path: &str) -> Vec<Effect> {
        self.drop_home_listing();
        if let Some(fx) = self.wait_for_probe(path, true) {
            return fx;
        }
        self.stop_opens();
        self.spawn_open(path)
    }

    // Park a drive open behind an outstanding probe; `poll_probe` resumes it.
    fn wait_for_probe(&mut self, path: &str, background: bool) -> Option<Vec<Effect>> {
        let probe = self.probe.clone()?;
        if !crate::engine::is_disc_source(path) {
            return None;
        }
        // §4.3: an Open of another source "cancels the probe's open token and keeps the
        // `PendingOpen` pending"; "The UI shows 'waiting for the drive' meanwhile".
        if path != probe.path {
            probe.token.halt.cancel();
            self.say(
                LogKind::Detail,
                &crate::strings::get_or("stop.waiting_for_drive", "Waiting for the drive…"),
            );
        }
        self.pending = Some(PendingOpen {
            path: path.to_owned(),
            background,
        });
        Some(vec![Effect::Redraw, Effect::StartTicking])
    }

    // Cancel every open in flight: the source changing, the window closing, or Quit (§4.3).
    fn stop_opens(&mut self) {
        (self.resolving, self.opening, self.pending) = (None, None, None);
        if let Some((_, halt, _)) = self.recheck.take() {
            halt.cancel();
        }
        let hold = self.hold.take();
        self.drop_open(hold);
        let probe = self.probe.take();
        self.drop_open(probe);
    }

    // Cancel an open or probe whose result no longer counts. One that reads a drive holds it
    // until its worker ends, and the next drive open waits for that.
    fn drop_open(&mut self, open: Option<Arc<ProbeState>>) {
        let Some(open) = open else { return };
        open.token.halt.cancel();
        if crate::engine::is_disc_source(&open.path) && !open.ended() {
            self.ending = Some(open);
        }
    }

    fn run_pending(&mut self, open: PendingOpen) -> Vec<Effect> {
        if open.background {
            self.spawn_open(&open.path)
        } else {
            self.open_inner(&open.path, false)
        }
    }

    fn spawn_open(&mut self, path: &str) -> Vec<Effect> {
        let old = self.hold.take();
        self.drop_open(old);
        if crate::engine::is_disc_source(path) && self.ending.is_some() {
            self.say(
                LogKind::Detail,
                &crate::strings::get_or("stop.waiting_for_drive", "Waiting for the drive…"),
            );
            self.pending = Some(PendingOpen {
                path: path.to_owned(),
                background: true,
            });
            return vec![Effect::Redraw, Effect::StartTicking];
        }
        let hold = Arc::new(ProbeState::new(path, self.probe_window));
        let worker = hold.clone();
        let path = path.to_owned();
        let keys = KeyConfig::from_settings(&self.settings);
        let scan = self.scan;
        let settings = self.settings.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("open-source".into())
            .spawn(move || {
                let scanned = scan(&path, &keys, &worker.token, &open_ticks(&settings));
                let image = !is_container(&path) && !crate::engine::is_disc_source(&path);
                // The preflight checks the titles the tree will tick.
                let preflight = scanned.as_ref().ok().filter(|_| image).map(|sc| {
                    let ticked = open_preflight_titles(sc, &settings);
                    let verdict = crate::engine::preflight_opened(sc, &path, &ticked);
                    (ticked, verdict)
                });
                let _ = tx.send(OpenedSource {
                    path,
                    scanned,
                    preflight,
                });
            });
        match spawned {
            Ok(_) => (self.opening, self.hold) = (Some(rx), Some(hold)),
            Err(e) => return self.scan_not_started(&e),
        }
        vec![Effect::Redraw, Effect::StartTicking]
    }

    // A dropped drive open whose worker ended let go of the drive: an open that waited for it
    // starts now. A worker that never ends is given up on, like the probe's.
    fn poll_ending(&mut self) -> Vec<Effect> {
        let ended = self.ending.take_if(|e| e.ended() || e.abandoned());
        if ended.is_none() {
            return Vec::new();
        }
        match self.pending.take_if(|_| self.probe.is_none()) {
            Some(open) => self.run_pending(open),
            None => Vec::new(),
        }
    }

    // Answer a request with why it was not carried out.
    fn refused(&mut self, why: &str) -> Vec<Effect> {
        self.say(LogKind::Notice, why);
        vec![Effect::Redraw]
    }

    // A drive listing still out answers for a state that has passed: `poll_home` drops it.
    fn drop_home_listing(&mut self) {
        self.home_generation = self.home_generation.wrapping_add(1);
        self.home_discovery = None;
    }

    fn scan_not_started(&mut self, e: &std::io::Error) -> Vec<Effect> {
        self.refused(&crate::strings::fmt_or(
            "gui.log.scan_not_started",
            "Could not start scanning the source: {detail}",
            &[("detail", &e.to_string())],
        ))
    }

    // Forget the open source (Close, or after its disc was ejected).
    fn close_source(&mut self) {
        self.drop_home_listing();
        self.home_drives.clear();
        self.stop_opens();
        // The drive Open held for Start is released now, not at its idle timeout.
        crate::engine::release_held_drive();
        self.clear_source();
    }

    // Forget the open source's model without touching an open or probe that may be in flight.
    fn clear_source(&mut self) {
        self.tree = Tree::default();
        self.details = DiscDetails::default();
        self.tmdb.forget_source();
        self.source.clear();
        self.pick_scan = None;
        self.title_ids.clear();
        self.title_sizes.clear();
        self.video_codecs.clear();
        self.capacity_bytes = 0;
        self.disc_present = None;
        self.disc_label.clear();
        // The key set lives in memory for this source only (KU §2.1 invariant 5).
        self.seed = None;
        self.vid_retry = false;
        self.vid_asked = None;
        self.open_refusal = None;
        self.run_refusal = None;
        self.page = Page::Empty;
    }

    // Eject the open disc off the UI thread (SCSI can block for seconds);
    // `tick` collects the verdict.
    fn start_eject(&mut self) -> Vec<Effect> {
        if eject_action(&self.source) == EjectAction::NothingToEject {
            self.say(
                LogKind::Result,
                &crate::strings::get("gui.log.nothing_eject"),
            );
            return vec![Effect::Redraw];
        }
        self.eject_source(self.source.clone())
    }

    /// The ready screen's per-drive Eject: open the tray of the drive at `index`. Only while
    /// nothing is open, ripping, opening or ejecting; `tick` collects the verdict and the
    /// ready screen lists its drives again.
    // Only the Linux ready screen offers a per-drive Eject; the other shells leave this unused.
    #[allow(dead_code)]
    pub fn eject_home_drive(&mut self, index: usize) -> Vec<Effect> {
        if !self.source.is_empty()
            || self.running()
            || self.opening()
            || self.probe.is_some()
            || self.ejecting.is_some()
        {
            return vec![Effect::Redraw];
        }
        match self.home_drive_source(index) {
            Some(source) => {
                self.drop_home_listing();
                self.eject_source(source)
            }
            None => Vec::new(),
        }
    }

    // Eject `source` (a `disc://` drive) on a worker.
    fn eject_source(&mut self, source: String) -> Vec<Effect> {
        self.say(
            LogKind::Detail,
            &crate::strings::get_or("gui.log.ejecting", "Ejecting the disc…"),
        );
        let (ejecting, eject) = (source.clone(), self.eject_fn);
        match spawn_worker("eject", move || eject(&source)) {
            Ok(rx) => self.ejecting = Some((ejecting, rx)),
            Err(e) => return self.refused(&e.to_string()),
        }
        vec![Effect::Redraw, Effect::StartTicking]
    }

    // Log a finished update check's verdict.
    fn poll_update(&mut self) -> Vec<Effect> {
        let msg = match self.update_check.as_ref().map(|rx| rx.try_recv()) {
            None | Some(Err(std::sync::mpsc::TryRecvError::Empty)) => return Vec::new(),
            Some(Ok(m)) => m,
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => crate::strings::get_or(
                "gui.log.update_worker_stopped",
                "Update check failed: worker stopped before returning a result",
            ),
        };
        self.update_check = None;
        self.say(LogKind::Result, &msg);
        vec![Effect::Redraw]
    }

    // Log a finished keydb update and show it in the Settings note.
    fn poll_keydb(&mut self) -> Vec<Effect> {
        let (kind, msg) = match self.keydb.as_ref().map(|rx| rx.try_recv()) {
            None | Some(Err(std::sync::mpsc::TryRecvError::Empty)) => return Vec::new(),
            Some(Ok(line)) => line,
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                keydb_update_line(Err(Box::new(())))
            }
        };
        self.keydb = None;
        self.keydb_status.forget();
        self.say(kind, &msg);
        self.keydb_note = Some(msg);
        vec![Effect::Redraw]
    }

    // Apply a finished eject: the tree now describes a disc that is gone.
    fn poll_eject(&mut self) -> Vec<Effect> {
        let verdict = match self.ejecting.as_ref().map(|(_, rx)| rx.try_recv()) {
            None | Some(Err(std::sync::mpsc::TryRecvError::Empty)) => return Vec::new(),
            Some(Ok(v)) => v,
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => Err(crate::strings::get_or(
                "gui.log.eject_worker_stopped",
                "eject worker stopped before returning a result",
            )),
        };
        let ejected = self.ejecting.take().map(|(src, _)| src);
        let mut refresh = false;
        match verdict {
            Ok(device) => {
                // Only the ejected disc is stale; never wipe a source opened since.
                if ejected.as_deref() == Some(self.source.as_str()) {
                    self.close_source();
                    refresh = true;
                } else if self.source.is_empty() && self.page == Page::Empty {
                    // A ready-screen drive's Eject: show its tray empty now, not on the
                    // watch's next listing.
                    refresh = true;
                }
                self.say(
                    LogKind::Result,
                    &crate::strings::fmt_or(
                        "gui.log.ejected",
                        "Ejected the disc ({device}).",
                        &[("device", &device)],
                    ),
                );
            }
            Err(e) => self.say(
                LogKind::Notice,
                &crate::strings::fmt_or(
                    "gui.log.eject_failed",
                    "Eject failed: {error}",
                    &[("error", &e)],
                ),
            ),
        }
        let mut fx = if refresh {
            self.discover_home_with_auto(false)
        } else {
            Vec::new()
        };
        fx.push(Effect::Redraw);
        fx
    }

    // The disc watch runs only for an idle open disc: never during a rip, open, probe or eject.
    fn watching_disc(&self) -> bool {
        crate::engine::is_disc_source(&self.source)
            && matches!(self.page, Page::Titles | Page::Result)
            && self.run.is_none()
            && self.probe.is_none()
            && !self.opening()
            && self.ejecting.is_none()
    }

    // Ask, off the UI thread, whether the open disc is still in its drive.
    fn spawn_presence(&mut self) {
        let (source, check) = (self.source.clone(), self.presence_fn);
        let spawned = spawn_worker("disc-presence", move || check(&source));
        self.presence_at = Some(std::time::Instant::now());
        if let Ok(rx) = spawned {
            self.presence = Some((self.source.clone(), rx));
        }
    }

    // Collect the watch's verdict, or start the next check once one is due.
    fn poll_presence(&mut self) -> Vec<Effect> {
        let verdict = match self.presence.as_ref().map(|(_, rx)| rx.try_recv()) {
            Some(Err(std::sync::mpsc::TryRecvError::Empty)) => return Vec::new(),
            Some(Ok(v)) => v,
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => None,
            None => {
                let due = self
                    .presence_at
                    .is_none_or(|t| t.elapsed() >= self.presence_every);
                if due && self.watching_disc() {
                    self.spawn_presence();
                }
                return Vec::new();
            }
        };
        let checked = self.presence.take().map(|(src, _)| src);
        self.apply_presence(checked, verdict)
    }

    // A verdict counts only for the disc it asked about, and only while that disc sits idle.
    fn apply_presence(&mut self, checked: Option<String>, verdict: Option<bool>) -> Vec<Effect> {
        if verdict != Some(false)
            || checked.as_deref() != Some(self.source.as_str())
            || !self.watching_disc()
        {
            return Vec::new();
        }
        // The disc left its drive. A rip's Result stays up until Done, which then has no
        // tree to return to: the end-of-rip eject must not hide the outcome.
        let page = self.page;
        self.close_source();
        self.disc_present = Some(false);
        if page == Page::Result {
            self.page = Page::Result;
        }
        let mut fx = if self.page == Page::Empty {
            self.discover_home_with_auto(false)
        } else {
            Vec::new()
        };
        fx.push(Effect::Redraw);
        fx
    }

    // Done and Start act on the disc's presence now, not on the watch's next verdict. A
    // verdict that is not in within PRESENCE_SETTLE is left to the tick.
    fn settle_presence(&mut self) {
        if !self.watching_disc() {
            return;
        }
        if self.presence.is_none() {
            self.spawn_presence();
        }
        let verdict = match self
            .presence
            .as_ref()
            .map(|(_, rx)| rx.recv_timeout(PRESENCE_SETTLE))
        {
            Some(Ok(v)) => v,
            Some(Err(std::sync::mpsc::RecvTimeoutError::Timeout)) | None => return,
            Some(Err(std::sync::mpsc::RecvTimeoutError::Disconnected)) => None,
        };
        let checked = self.presence.take().map(|(src, _)| src);
        self.apply_presence(checked, verdict);
    }

    pub fn opening(&self) -> bool {
        self.resolving.is_some() || self.opening.is_some() || self.pending.is_some()
    }

    /// The selection bar's title choice: one of [`PICK_TITLES`]' modes.
    pub fn pick_titles(&mut self, mode: &str) -> Vec<Effect> {
        self.pick_mode = mode.to_string();
        // #99: remembered like the language picks, as Settings' default selection.
        match saved_selection(mode) {
            Some(saved) => self.persist_picks(|s, _| s.selection = saved.to_string()),
            None => self.repick(),
        }
    }

    /// Toggle one audio language in the selection bar; `None` is "All" (no narrowing).
    pub fn pick_audio(&mut self, code: Option<&str>) -> Vec<Effect> {
        match code {
            None => self.pick_prefs.audio.clear(),
            Some(c) => toggle_code(&mut self.pick_prefs.audio, c),
        }
        self.persist_picks(|s, p| s.audio_langs = lang_selection_to_string(&p.audio))
    }

    /// The selection bar's subtitle choice.
    pub fn pick_subtitles(&mut self, choice: SubPick) -> Vec<Effect> {
        let p = &mut self.pick_prefs;
        match choice {
            SubPick::All => {
                (p.subtitles, p.forced) = (Vec::new(), Vec::new());
                (p.no_subtitles, p.no_forced) = (false, false);
            }
            SubPick::None => {
                (p.subtitles, p.forced) = (Vec::new(), Vec::new());
                (p.no_subtitles, p.no_forced) = (true, true);
            }
            SubPick::Forced => {
                (p.subtitles, p.forced) = (Vec::new(), Vec::new());
                (p.no_subtitles, p.no_forced) = (true, false);
            }
            SubPick::Lang(c) => {
                if p.no_subtitles {
                    (p.subtitles, p.forced) = (Vec::new(), Vec::new());
                }
                (p.no_subtitles, p.no_forced) = (false, false);
                toggle_code(&mut p.subtitles, &c);
                p.forced = p.subtitles.clone();
                if p.subtitles.is_empty() {
                    (p.no_subtitles, p.no_forced) = (true, true);
                }
            }
        }
        self.persist_picks(|s, p| {
            s.subtitle_mode = p.subtitle_mode().into();
            s.sub_langs = lang_selection_to_string(&p.subtitles);
            s.forced_sub_langs = lang_selection_to_string(&p.forced);
        })
    }

    /// A typed details box. Nothing re-ticks: only the kind and the disc label decide which
    /// titles are episodes.
    pub fn set_detail(&mut self, field: DetailField, value: &str) -> Vec<Effect> {
        let slot = self.details.slot(field);
        if slot == value {
            return Vec::new();
        }
        *slot = value.to_string();
        self.tmdb_edited(field)
    }

    /// The Kind chooser's Auto / Movie / TV: its index in [`DetailsView::kinds`]. Re-ticks
    /// the tree for the kind: under Automatic, Movie ticks the main feature and TV
    /// resolves the episodes.
    pub fn set_detail_kind(&mut self, index: usize) -> Vec<Effect> {
        let Some(&kind) = DETAIL_KINDS.get(index) else {
            return Vec::new();
        };
        if self.details.kind == kind || self.running() {
            return vec![Effect::Redraw];
        }
        self.details.kind = kind;
        let mut fx = self.repick();
        // The other kind may put a match in force, whose episode names are not here yet.
        self.tmdb_follow();
        if self.tmdb.waiting() {
            fx.push(Effect::StartTicking);
        }
        fx
    }

    // The open source is a disc or image with titles: one that has details to name it by.
    fn has_disc_titles(&self) -> bool {
        self.pick_scan.as_ref().is_some_and(|s| s.title_count > 0)
            && !self.source.is_empty()
            && !is_container(&self.source)
    }

    // The files Start would write for the ticked titles; empty off the disc page.
    fn planned_files(&self) -> crate::engine::PlannedFiles {
        let ticked = self.tree.ticked_titles();
        if self.page != Page::Titles || !self.has_disc_titles() || ticked.is_empty() {
            return Default::default();
        }
        self.files_for(self.naming_request(&ticked).as_ref(), &ticked)
    }

    // The files a rip of `titles` named by `naming` writes.
    fn files_for(
        &self,
        naming: Option<&crate::engine::TvNamingRequest>,
        titles: &[usize],
    ) -> crate::engine::PlannedFiles {
        crate::engine::planned_files(
            naming,
            &self.effective_format(),
            &self.settings.filename_template,
            &self.disc_label,
            titles,
        )
    }

    fn details_view(&self, files: &[String]) -> Option<DetailsView> {
        let sc = self.pick_scan.as_ref()?;
        if sc.title_count == 0 || is_container(&self.source) {
            return None;
        }
        let d = &self.details;
        let auto = match DiscDetails::default().resolved_kind(&self.disc_label) {
            Some(freemkv_engine::metadata::MediaKind::Tv) => {
                crate::strings::get_or("gui.details.auto_tv", "Auto (TV series)")
            }
            _ => crate::strings::get_or("gui.details.auto", "Auto"),
        };
        let (tmdb, poster) = self.tmdb_line();
        let saves_as = match files {
            [] => String::new(),
            [file] => {
                crate::strings::fmt_or("gui.details.saves_as", "Saves as {file}", &[("file", file)])
            }
            [file, more @ ..] => crate::strings::fmt_or(
                "gui.details.saves_as_more",
                "Saves as {file} and {n} more",
                &[("file", file), ("n", &more.len().to_string())],
            ),
        };
        Some(DetailsView {
            tmdb,
            poster,
            saves_as,
            files: files.join("\n"),
            name: d.name.clone(),
            year: d.year.clone(),
            season: d.season.clone(),
            disc: d.disc.clone(),
            first_episode: d.first_episode.clone(),
            kinds: vec![
                auto,
                crate::strings::get_or("gui.details.movie", "Movie"),
                crate::strings::get_or("gui.details.tv", "TV series"),
            ],
            kind_index: DETAIL_KINDS.iter().position(|k| *k == d.kind).unwrap_or(0),
            numbering: d.numbering(),
        })
    }

    // Re-tick for a bar pick; with "Remember title, audio and subtitle choices" on, also
    // record it in Settings and save (off, it stays in `pick_prefs`). The title mode is
    // recorded the same way, as Settings' default selection (see `saved_selection`).
    fn persist_picks(
        &mut self,
        record: impl FnOnce(&mut crate::settings::Settings, &LangPrefs),
    ) -> Vec<Effect> {
        let mut fx = self.repick();
        if !self.settings.persist_stream_preferences {
            return fx;
        }
        record(&mut self.settings, &self.pick_prefs);
        fx.extend(self.save_settings(false));
        fx
    }

    /// Apply a committed Settings form to `self.settings` (no save: `Cmd::CommitSettings`
    /// saves). The form may predate bar picks and a ready-screen startup drive, so each
    /// such field it did not change (`edited` equal to `before`) keeps the App's current
    /// value. Changed subtitle languages end a bar "None"/"Forced only" mode, which no
    /// form control shows. Returns the merged settings.
    pub fn commit_settings(
        &mut self,
        before: &crate::settings::Settings,
        mut edited: crate::settings::Settings,
    ) -> crate::settings::Settings {
        let cur = &self.settings;
        let subs_edited = edited.sub_langs != before.sub_langs
            || edited.forced_sub_langs != before.forced_sub_langs;
        if edited.audio_langs == before.audio_langs {
            edited.audio_langs = cur.audio_langs.clone();
        }
        // A main-window title mode remembered meanwhile (#99).
        if edited.selection == before.selection {
            edited.selection = cur.selection.clone();
        }
        // The ready screen's "Use at startup" may also have changed these meanwhile.
        if edited.startup_mode == before.startup_mode {
            edited.startup_mode = cur.startup_mode.clone();
        }
        if edited.preferred_drive == before.preferred_drive {
            edited.preferred_drive = cur.preferred_drive.clone();
        }
        if edited.sub_langs == before.sub_langs {
            edited.sub_langs = cur.sub_langs.clone();
        }
        if edited.forced_sub_langs == before.forced_sub_langs {
            edited.forced_sub_langs = cur.forced_sub_langs.clone();
        }
        if edited.subtitle_mode == before.subtitle_mode {
            edited.subtitle_mode = if subs_edited {
                LangPrefs::default().subtitle_mode().into()
            } else {
                cur.subtitle_mode.clone()
            };
        }
        if !valid_presentation_language(&edited.presentation_language) {
            let tag = std::mem::replace(
                &mut edited.presentation_language,
                cur.presentation_language.clone(),
            );
            self.say(
                LogKind::Notice,
                &crate::strings::presentation_language_unknown(&tag),
            );
        }
        if edited.default_audio_language.trim().is_empty() {
            edited.default_audio_language.clear();
        } else if let Some(code) = canonical_lang_code(&edited.default_audio_language) {
            edited.default_audio_language = code;
        }
        self.settings = edited.clone();
        edited
    }

    // Re-tick the tree from the scan it was built from, under the bar's current choices.
    fn repick(&mut self) -> Vec<Effect> {
        if self.running() {
            return vec![];
        }
        if let Some(sc) = &self.pick_scan {
            let before = self.tree.review.as_ref().map(TreeReview::banner);
            self.tree = Tree::from_scan_as(
                sc,
                &self.pick_mode,
                self.pick_min_secs,
                &self.pick_prefs,
                self.details.resolved_kind(&self.disc_label),
            );
            let after = self.tree.review.as_ref().map(TreeReview::banner);
            if let Some(banner) = after.filter(|after| before.as_ref() != Some(after)) {
                self.say(LogKind::Notice, &banner);
            }
        }
        vec![Effect::Redraw]
    }

    /// Open something NOBODY asked to open, leaving no trace if it is not
    /// there. Used by the launch probe: a disc already in the drive should
    /// just appear, an empty tray should look like before the probe existed.
    ///
    /// OFF THE UI THREAD, unlike [`App::open`].
    pub fn open_probe(&mut self, path: &str) -> Vec<Effect> {
        // A second probe cannot help and could clobber the first one's result.
        if self.probe.is_some() || self.opening() || self.running() || self.ejecting.is_some() {
            return vec![Effect::Redraw];
        }
        self.drop_home_listing();
        let state = Arc::new(ProbeState::new(path, self.probe_window));
        // Everything the scan needs is copied out HERE, on the UI thread. The
        // worker gets no reference to `App`.
        let keys = KeyConfig::from_settings(&self.settings);
        let ticks = open_ticks(&self.settings);
        let path = path.to_string();
        let scan = self.probe_scan;
        let worker = state.clone();
        let spawned = std::thread::Builder::new()
            .name("launch-probe".into())
            .spawn(move || {
                let scanned = scan(&path, &keys, &worker.token, &ticks);
                if let Ok(mut slot) = worker.result.lock() {
                    *slot = Some(scanned);
                }
                worker.done.store(true, Ordering::Release);
            });
        if spawned.is_err() {
            // Out of threads: the probe is optional, so drop it silently
            // rather than falling back to blocking the UI thread with it.
            return vec![Effect::Redraw];
        }
        self.probe = Some(state);
        vec![Effect::Redraw, Effect::StartTicking]
    }

    fn open_inner(&mut self, path: &str, quiet: bool) -> Vec<Effect> {
        let tok = OpenToken::default();
        let keys = KeyConfig::from_settings(&self.settings);
        let scanned = (self.scan)(path, &keys, &tok, &open_ticks(&self.settings));
        self.apply_scan(path, scanned, quiet)
    }

    // Turn a finished scan into model state. Split out of App::open_inner so
    // the launch probe's async result lands through the same code as a sync
    // open, rather than a second, drift-prone definition.
    fn apply_scan(
        &mut self,
        path: &str,
        scanned: Result<Scanned, String>,
        quiet: bool,
    ) -> Vec<Effect> {
        self.apply_opened(path, scanned, quiet, None)
    }

    fn apply_opened(
        &mut self,
        path: &str,
        scanned: Result<Scanned, String>,
        quiet: bool,
        preflight: Option<CheckedPreflight>,
    ) -> Vec<Effect> {
        let container = is_container(path);
        let disc = crate::engine::is_disc_source(path);
        match scanned {
            Ok(sc) => {
                if disc {
                    self.disc_present = Some(true);
                }
                self.clear_log();
                self.say(
                    LogKind::Result,
                    &crate::strings::fmt(
                        "gui.log.opened_version",
                        &[("version", env!("CARGO_PKG_VERSION"))],
                    ),
                );
                self.say(LogKind::Detail, &{
                    let n = sc.title_count.to_string();
                    if sc.title_count == 1 {
                        crate::strings::fmt_or(
                            "gui.log.opened_one",
                            "{label} opened — {n} title, keys: {keys}",
                            &[
                                ("label", sc.label.as_str()),
                                ("n", n.as_str()),
                                ("keys", sc.key_summary.as_str()),
                            ],
                        )
                    } else {
                        crate::strings::fmt_or(
                            "gui.log.opened",
                            "{label} opened — {n} titles, keys: {keys}",
                            &[
                                ("label", sc.label.as_str()),
                                ("n", n.as_str()),
                                ("keys", sc.key_summary.as_str()),
                            ],
                        )
                    }
                });
                // The `info -v` detail block (format, capacity, region, MKB
                // version, disc hash, VID, key state, titles) — so the desktop
                // app surfaces the same disc facts the CLI prints.
                for line in &sc.details {
                    self.say(LogKind::Detail, line);
                }
                self.video_codecs = sc.video_codecs.clone();
                self.title_sizes = sc.title_sizes.clone();
                self.capacity_bytes = sc.capacity_bytes;
                // What the tree's title numbers refer to, kept so the request
                // can carry it to the engine's own (later) scan.
                self.title_ids = sc.title_ids.clone();
                self.disc_label = sc.volume_id.clone();
                // A fresh scan adopts a new source even when its path is unchanged (for
                // example, another disc in the same drive): its details start over.
                self.details = DiscDetails::for_label(&sc.volume_id);
                // KU §2.5: Open's key set seeds the rip; E7034 arms the insert-the-disc Retry
                // (KU §4.2), so Start scans a drive instead of asking again without the VID.
                self.seed = sc.keys.clone();
                self.vid_retry = sc.needs_disc;
                self.vid_asked = sc.refusal.as_ref().map(|r| VidAsked {
                    asked: Arc::new(r.asked.clone().into()),
                    titles: r.titles.clone(),
                    whole: false,
                });
                self.open_refusal = sc.refusal.clone();
                self.run_refusal = None;
                if sc.needs_disc {
                    self.say(LogKind::Notice, &crate::engine::insert_disc_retry());
                }
                let (mode, prefs, min_secs) = open_picks(&self.settings);
                self.pick_mode = mode;
                self.pick_prefs = prefs;
                self.pick_min_secs = min_secs;
                self.tree = Tree::from_scan_as(
                    &sc,
                    &self.pick_mode,
                    min_secs,
                    &self.pick_prefs,
                    self.details.resolved_kind(&self.disc_label),
                );
                if let Some(review) = &self.tree.review {
                    self.say(LogKind::Notice, &review.banner());
                }
                self.pick_scan = Some(sc.clone());
                self.source = path.to_string();
                self.page = Page::Titles;
                self.selected_row = None;
                self.tmdb_opened();
                if container {
                    self.say(
                        LogKind::Result,
                        &crate::strings::get("gui.log.ready_convert"),
                    );
                } else if disc {
                    // A live drive isn't a file the ISO preflight can re-scan;
                    // the rip itself surfaces any missing-key error.
                    self.say(LogKind::Result, &crate::strings::get("gui.log.ready_rip"));
                } else {
                    // A Settings commit during a background scan can change the ticks:
                    // the worker's verdict stands only for the titles the tree ticks now.
                    let ticked = self.tree.ticked_titles();
                    match preflight {
                        Some((titles, v)) if titles == ticked => self.say_preflight(v),
                        Some(_) => return self.recheck_preflight(path, ticked, sc.keys),
                        None => {
                            self.say_preflight(crate::engine::preflight_opened(&sc, path, &ticked))
                        }
                    }
                }
            }
            Err(e) => {
                // An empty tray is the ordinary state at launch, not a rare error —
                // enumerating drives says nothing about loaded media. Announcing it
                // put an error on screen every startup, worse than the silence it replaced.
                if !quiet {
                    // A loose clip's refusal carries its key walk, a line per source.
                    for line in e.lines() {
                        self.say(LogKind::Notice, line);
                    }
                }
                // The page shows no source, so none may remain to Start or Eject.
                self.clear_source();
                // The launch probe's quiet failure on a drive is the empty tray
                // (see `disc_present`); clear_source just reset it to undecided.
                if quiet && disc {
                    self.disc_present = Some(false);
                }
            }
        }
        match self.tmdb.busy() {
            true => vec![Effect::Redraw, Effect::StartTicking],
            false => vec![Effect::Redraw],
        }
    }

    fn say_preflight(&mut self, verdict: Result<Vec<String>, String>) {
        match verdict {
            Ok(v) if v.is_empty() => {
                self.say(LogKind::Result, &crate::strings::get("gui.log.ready_rip"))
            }
            Ok(v) => self.say(
                LogKind::Notice,
                &crate::strings::fmt("gui.log.cannot_rip", &[("reasons", &v.join(", "))]),
            ),
            Err(e) => self.say(LogKind::Notice, &e),
        }
    }

    // Judge the ticked titles again on a worker, looking up keys Open did not resolve.
    fn recheck_preflight(
        &mut self,
        path: &str,
        titles: Vec<usize>,
        seed: Option<libfreemkv::keys::KeyRing>,
    ) -> Vec<Effect> {
        let sources = crate::engine::key_sources(&KeyConfig::from_settings(&self.settings));
        let halt = libfreemkv::Halt::new();
        let (owned, stop) = (path.to_owned(), halt.clone());
        let job =
            move || crate::engine::preflight_ticked(&owned, &titles, seed.as_ref(), sources, &stop);
        match spawn_worker("open-recheck", job) {
            Ok(rx) => {
                self.recheck = Some((path.to_owned(), halt, rx));
                vec![Effect::Redraw, Effect::StartTicking]
            }
            Err(e) => self.scan_not_started(&e),
        }
    }

    // Report a finished recheck for the source still open; Start reuses its key set.
    fn poll_recheck(&mut self) -> Vec<Effect> {
        let answer = match self.recheck.as_ref().map(|(_, _, rx)| rx.try_recv()) {
            None | Some(Err(std::sync::mpsc::TryRecvError::Empty)) => return Vec::new(),
            Some(Ok(answer)) => Some(answer),
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => None,
        };
        let Some((path, _, _)) = self.recheck.take() else {
            return Vec::new();
        };
        if path != self.source {
            return Vec::new();
        }
        match answer {
            Some((set, verdict)) => {
                if set.is_some() {
                    // The sources hold a key now: Open's refusal no longer stands. A failed
                    // lookup hands back the seed it was given and changes nothing.
                    if verdict.is_ok() {
                        self.vid_retry = false;
                        self.open_refusal = None;
                        self.run_refusal = None;
                    }
                    self.seed = set;
                }
                self.say_preflight(verdict);
            }
            None => self.say(LogKind::Notice, &scan_worker_stopped()),
        }
        vec![Effect::Redraw]
    }

    // Open's or a rip's refusal, when asking again could only repeat it (KU §2.1 invariant 4): a
    // verdict on exactly these titles, or on the whole disc, under the key settings and keydb of
    // `now`, with the source file unchanged. A raw copy needs no keys.
    fn refused_again(&self, titles: &[usize], now: &Now) -> Option<String> {
        let format = self.effective_format();
        let (whole, iso) = (
            format.starts_with("Whole disc"),
            format.contains("ISO image"),
        );
        let drive = crate::engine::is_disc_source(&self.source);
        if raw_applies(self.settings.raw, iso, drive) {
            return None;
        }
        let set = |t: &[usize]| t.iter().copied().collect::<std::collections::BTreeSet<_>>();
        [&self.open_refusal, &self.run_refusal]
            .into_iter()
            .flatten()
            .find(|r| {
                !r.may_pass
                    && r.whole == whole
                    && (whole || set(titles) == set(&r.titles))
                    && r.asked == *now.get()
                    && r.source
                        == crate::engine::source_state_within(&self.source, START_LOOK, None)
            })
            .map(|r| r.text.clone())
    }

    fn start_run(&mut self) -> Vec<Effect> {
        if self.source.is_empty() {
            return self.refused(&crate::strings::get("gui.log.open_source_first"));
        }
        if self.output_dir.trim().is_empty() {
            return self.refused(&crate::strings::get("gui.log.choose_folder_first"));
        }
        // A number the engine would read as 0 ("single pass", "abort on any loss") is not
        // what the user typed; say so instead of starting a rip under a different rule.
        // Named by the Settings row's own label, minus its trailing colon.
        let bad = [
            (
                crate::strings::get_or("gui.set.max_passes", "Max recovery passes:"),
                &self.settings.max_passes,
                self.settings.max_passes.trim().parse::<u32>().is_ok(),
            ),
            (
                crate::strings::get_or("gui.set.abort_lost", "Abort on lost seconds:"),
                &self.settings.abort_lost_secs,
                self.settings.abort_lost_secs.trim().parse::<u64>().is_ok(),
            ),
        ]
        .into_iter()
        .find(|(_, value, ok)| !value.trim().is_empty() && !ok)
        .map(|(label, value, _)| (label, value.escape_debug().to_string()));
        if let Some((label, value)) = bad {
            let name = label
                .trim_end()
                .trim_end_matches([':', '：'])
                .trim_end_matches(char::is_whitespace);
            return self.refused(&crate::strings::fmt_or(
                    "gui.log.bad_number_setting",
                    "“{name}” must be a whole number, not “{value}”. Fix it in Settings, then start again.",
                    &[("name", name), ("value", &value)],
                ));
        }
        if let Some((field, value)) = self.details.bad_number() {
            let label = detail_label(field);
            return self.refused(&crate::strings::fmt_or(
                "gui.log.bad_number_detail",
                "“{name}” must be a whole number, not “{value}”. Fix it in the disc details, then start again.",
                &[("name", &label), ("value", &value.escape_debug().to_string())],
            ));
        }
        let titles = self.tree.ticked_titles();
        let whole = self.effective_format().starts_with("Whole disc");
        // A disc/ISO scan has title rows; if all are unchecked, refuse rather than
        // silently ripping the main title (the engine maps empty to main movie). A
        // container has no title rows, and a whole-disc output takes every title anyway.
        if !whole && self.tree.title_count() > 0 && titles.is_empty() {
            return self.refused(&crate::strings::get("gui.log.select_title_first"));
        }
        let now = Now {
            keys: KeyConfig::from_settings(&self.settings),
            taken: Default::default(),
        };
        if let Some(text) = self.refused_again(&titles, &now) {
            return self.refused(&text);
        }
        let (audio_pids, sub_pids, explicit_streams) = self.tree.ticked_streams();
        let title_pids = self.tree.ticked_streams_by_title();
        // A title whose every audio AND subtitle track is unchecked: allowed — some
        // want a video-only extract — but never silently. Surface it so an accidental
        // result is caught before the rip.
        let bare = match &title_pids {
            TitleStreams::PerTitle(per) if !per.is_empty() => per
                .iter()
                .any(|(t, a, s)| titles.contains(t) && a.is_empty() && s.is_empty()),
            _ => is_video_only_selection(explicit_streams, &audio_pids, &sub_pids),
        };
        if bare && !whole {
            self.say(
                LogKind::Notice,
                &crate::strings::get("gui.log.video_only_warning"),
            );
        }
        // Re-check MP4/codec mismatch NOW, not just at format-pick time: the user
        // may have ticked an MPEG-2/VC-1 title afterward. Better an up-front
        // notice than a late per-title mux failure.
        if let Some(msg) = self.container_mismatch() {
            self.say(LogKind::Notice, &msg);
        }
        // `--raw` (keep-encrypted) only makes sense for "Whole disc → ISO image";
        // any mux would write ciphertext into the container. Mirror the CLI's
        // iso-only rule instead of silently forwarding it.
        let iso_output = self.effective_format().contains("ISO image");
        let drive_source = crate::engine::is_disc_source(&self.source);
        let raw = raw_applies(self.settings.raw, iso_output, drive_source);
        if self.settings.raw && !iso_output {
            self.say(
                LogKind::Notice,
                &crate::strings::get("gui.log.raw_iso_only"),
            );
        } else if self.settings.raw && !drive_source {
            self.say(
                LogKind::Notice,
                &crate::strings::get_or(
                    "gui.log.raw_disc_only",
                    "“Keep encrypted (raw)” applies only to a disc in a drive; ignoring it for this source.",
                ),
            );
        }
        // The Retry after E7034 reads the disc's Volume ID from a drive (KU §4.2 Q4): the rip's
        // worker finds the one with a disc, as listing them here sends each a command. Where that
        // E7034 no longer answers, the sources are asked first, without the disc.
        let vid_asked = self.vid_asked.as_ref();
        let vid_stands = self.vid_retry && vid_asked.is_none_or(|a| a.stands(&now, &titles, whole));
        let vid_from = (vid_stands && !drive_source).then(|| PROBE_SOURCE.to_string());
        if !vid_stands {
            // An E7034 of this run is given for these.
            self.vid_asked = Some(VidAsked {
                asked: now.in_background(),
                titles: titles.clone(),
                whole,
            });
        }
        // The rip resolves its own keys; the open recheck's lookup and verdict are moot now.
        if let Some((_, halt, _)) = self.recheck.take() {
            halt.cancel();
        }
        let state = Arc::new(RunState::default());
        self.run = Some(state.clone());
        self.reported_bad = 0;
        self.run_titles = titles.len().max(1);
        self.run_started = Some(std::time::Instant::now());
        self.run_dest = self.output_dir.clone();
        // Name the file the way the engine will, so the row matches reality.
        let tv_naming = self.naming_request(&titles);
        // A container is named after its own file, not by the disc details.
        let planned = match is_container(&self.source) {
            true => Default::default(),
            false => self.files_for(tv_naming.as_ref(), &titles),
        };
        let out_file = match planned.files.first() {
            Some(file) => format!("{}/{file}", self.output_dir),
            None => output_file_name(
                &self.source,
                &self.output_dir,
                &self.effective_format(),
                titles.first().copied(),
                &self.settings.filename_template,
                &self.disc_label,
            ),
        };
        let scanned = scanned_source_bytes(
            &self.effective_format(),
            &titles,
            &self.title_sizes,
            self.capacity_bytes,
        );
        let mut info = InfoRows::starting(&self.source, &out_file, scanned);
        info.free_space = self.free.get(&self.output_dir, free_space);
        self.info = Some(info);
        self.page = Page::Progress;
        self.say(
            LogKind::Result,
            &crate::strings::fmt("gui.log.starting_rip", &[("dir", &self.output_dir)]),
        );
        let typed_passes: u32 = self.settings.max_passes.trim().parse().unwrap_or(0);
        let multipass = wants_multipass(&self.settings.rip_mode, typed_passes);
        let max_passes = effective_max_passes(&self.settings.rip_mode, typed_passes);
        crate::engine::start_rip(
            RipRequest {
                source: self.source.clone(),
                dest_dir: self.output_dir.clone(),
                titles,
                // The numbers alone are not the selection: the engine re-scans
                // before it muxes, and these are what they meant on the scan
                // the user actually ticked.
                title_ids: self.title_ids.clone(),
                format: self.effective_format(),
                audio_pids,
                sub_pids,
                title_pids,
                explicit_streams,
                raw,
                force: self.settings.force,
                filename_template: self.settings.filename_template.clone(),
                tv_naming,
                decrypt_threads: self
                    .settings
                    .decrypt_threads
                    .trim()
                    .parse::<usize>()
                    .unwrap_or(0),
                multipass,
                max_passes,
                abort_lost_secs: self.settings.abort_lost_secs.trim().parse().unwrap_or(0),
                keep_iso: self.settings.keep_iso,
                auto_eject: self.settings.auto_eject,
                keys: KeyConfig::from_settings(&self.settings),
                seed: self.seed.clone(),
                scan: self.pick_scan.as_ref().and_then(|sc| sc.scan.clone()),
                vid_from,
                default_audio_language: (!self.settings.default_audio_language.trim().is_empty())
                    .then(|| self.settings.default_audio_language.clone()),
            },
            state,
        );
        vec![Effect::Redraw, Effect::StartTicking]
    }

    // What names this rip's files: the details row, TMDB (optional), the opt-in layout, and the
    // episodes (the proven roster, or a confirmed TV disc's ticked titles in run order). `None`
    // for whole-disc output or when nothing applies.
    fn naming_request(&self, ticked: &[usize]) -> Option<crate::engine::TvNamingRequest> {
        if self.effective_format().starts_with("Whole disc") {
            return None;
        }
        let tv = self.details.resolved_kind(&self.disc_label)
            == Some(freemkv_engine::metadata::MediaKind::Tv);
        let confirmed = tv
            && self
                .tree
                .review
                .as_ref()
                .is_some_and(|r| r.suggestion.is_some());
        // Only Automatic takes episodes, and never for a disc the Kind calls a Movie.
        let movie = self.details.resolved_kind(&self.disc_label)
            == Some(freemkv_engine::metadata::MediaKind::Movie);
        let roster = match self.pick_scan.as_ref() {
            Some(_) if migrate_title_mode(&self.pick_mode) != AUTOMATIC || movie => Vec::new(),
            Some(_) if confirmed => ticked.to_vec(),
            Some(sc) => automatic_titles(
                &sc.selection_model,
                &freemkv_engine::Selection::Episodes,
                &self.pick_prefs,
            ),
            None => Vec::new(),
        };
        let mut naming = crate::engine::TvNamingRequest {
            roster,
            operator: self.details.operator(&self.disc_label),
            organize: self.settings.organize_library,
            ..Default::default()
        };
        self.tmdb_naming(&mut naming);
        let applies = !naming.roster.is_empty()
            || naming.organize
            || naming.names_the_disc()
            || !naming.api_key.is_empty();
        applies.then_some(naming)
    }

    // Collect the launch probe's result if it has finished. Runs on the UI
    // thread, from App::tick, and is where every model mutation the probe
    // implies happens — see ProbeState.
    fn poll_probe(&mut self) -> Vec<Effect> {
        // An open whose source is still being checked decides first whether this result counts.
        if self.resolving.is_some() {
            return Vec::new();
        }
        let Some(p) = self.probe.clone() else {
            return Vec::new();
        };
        // `Acquire`, pairing with the worker's `Release` store: seeing `true`
        // guarantees the `result` write is visible.
        if !p.done.load(Ordering::Acquire) {
            // §4.3 T29: "disabled once a same-source `PendingOpen` has adopted the probe"; a
            // cancelled probe is waited on until its worker lets go of the drive, or abandoned.
            let adopted = self.pending.as_ref().is_some_and(|o| o.path == p.path);
            if !adopted {
                p.stalled();
            }
            if !p.abandoned() {
                return Vec::new();
            }
            self.probe = None;
            return match self.pending.take() {
                Some(open) => self.run_pending(open),
                None => Vec::new(),
            };
        }
        self.probe = None;
        let scanned = p.result.lock().ok().and_then(|mut r| r.take());
        let scanned = match (self.pending.take(), scanned) {
            // A probe its Stop ended has no result to adopt: the Open runs afresh.
            (Some(open), Some(Err(_))) if p.token.halt.is_cancelled() => {
                return self.run_pending(open);
            }
            // Adopted: the user asked for exactly this scan, so failures are reported.
            (Some(open), Some(scanned)) if open.path == p.path => {
                let scanned = scanned.map_err(|e| {
                    if e.is_empty() {
                        crate::strings::get_or(
                            "gui.log.no_drive",
                            "No optical drive found. Connect a Blu-ray/DVD drive with a disc.",
                        )
                    } else {
                        e
                    }
                });
                return self.apply_scan(&p.path, scanned, false);
            }
            (Some(open), _) => return self.run_pending(open),
            (None, Some(scanned)) => scanned,
            // The worker set `done` without a result (it panicked or the mutex was
            // poisoned). The probe is optional; drop it without announcing anything.
            (None, None) => return Vec::new(),
        };
        // The user did not wait for us. Anything they opened, or a rip they
        // started, outranks a probe nobody asked for — applying the result now
        // would replace the tree under them.
        if !self.source.is_empty() || self.run.is_some() {
            return Vec::new();
        }
        // An empty tray is no news, but a disc the drive list showed and that did not open is.
        let shown = (self.home_drives.iter())
            .any(|d| d.present == Some(true) && p.path == format!("disc://{}", d.device));
        let quiet = !shown || scanned.as_ref().is_err_and(String::is_empty);
        self.apply_scan(&p.path, scanned, quiet)
    }

    /// Poll a running job. Called on the shell's timer; returns the effects to
    /// apply. All progress arithmetic is the engine's — never recomputed here.
    pub fn tick(&mut self) -> Vec<Effect> {
        let mut probe_fx = self.poll_home();
        probe_fx.extend(self.poll_resolving());
        probe_fx.extend(self.poll_probe());
        probe_fx.extend(self.poll_ending());
        probe_fx.extend(self.poll_eject());
        probe_fx.extend(self.poll_update());
        probe_fx.extend(self.poll_keydb());
        probe_fx.extend(self.poll_keyserver());
        probe_fx.extend(self.poll_tmdb());
        probe_fx.extend(self.poll_recheck());
        probe_fx.extend(self.poll_save());
        probe_fx.extend(self.poll_presence());
        if let Some((dir, text)) = self.free.answered() {
            if let Some(info) = self.info.as_mut().filter(|_| dir == self.run_dest) {
                info.free_space = text;
            }
            probe_fx.push(Effect::Redraw);
        }
        if self.keydb_status.answered().is_some() {
            probe_fx.push(Effect::Redraw);
        }
        if let Some(rx) = &self.opening {
            match rx.try_recv() {
                Ok(opened) => {
                    self.opening = None;
                    probe_fx.extend(self.apply_opened(
                        &opened.path,
                        opened.scanned,
                        false,
                        opened.preflight,
                    ));
                    probe_fx.extend(self.first_home_listing());
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.opening = None;
                    self.say(LogKind::Notice, &scan_worker_stopped());
                    probe_fx.push(Effect::Redraw);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        let Some(st) = self.run.clone() else {
            // Keep the timer alive while the probe is still out; stopping it
            // here would strand the result with nothing left to collect it.
            let mut fx = probe_fx;
            if !self.workers_out() && !self.watching() {
                fx.push(Effect::StopTicking);
            }
            return fx;
        };
        // Asked before the log is drained: the last lines came in before it was set. `Acquire`
        // pairs with the worker's `Release` store in `SignalDone::drop`, so `true` guarantees
        // the `summary`/`outcome` writes are visible below too.
        let finished = st.finished.load(std::sync::atomic::Ordering::Acquire);
        // Poison-recovering, like the verdict/summary below: a panicked worker
        // poisons the log buffer, and `unwrap_or_default()` would throw away the
        // WHOLE diagnostic, including the lines explaining the panic.
        let lines: Vec<String> = st
            .lines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect();
        for l in lines {
            self.say(LogKind::Detail, &l);
        }
        let p = *st.prog.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(info) = &mut self.info {
            info.read_rate = rate_text(p.speed_bps, true);
            info.output_size = fmt_bytes(p.bytes_done);
            if let Some(target) = st
                .output_target
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
            {
                info.output_file = target.clone();
            }
        }
        // Unreadable sectors are the whole reason this tool exists — say so
        // once, when the count first rises, rather than burying it.
        if p.sectors_bad > self.reported_bad {
            self.reported_bad = p.sectors_bad;
            self.say(LogKind::Notice, &{
                let n = p.sectors_bad.to_string();
                if p.sectors_bad == 1 {
                    crate::strings::fmt_or(
                        "gui.log.unreadable_one",
                        "{n} unreadable sector so far",
                        &[("n", n.as_str())],
                    )
                } else {
                    crate::strings::fmt_or(
                        "gui.log.unreadable",
                        "{n} unreadable sectors so far",
                        &[("n", n.as_str())],
                    )
                }
            });
        }
        if finished {
            // Poison-recovering: a worker that PANICKED is exactly when the
            // verdict matters, and `unwrap_or_default()` turned that into
            // `RunOutcome::Completed` plus an empty summary.
            let sum = st.summary_now();
            self.vid_retry = st.needs_disc.load(std::sync::atomic::Ordering::SeqCst);
            self.result_outcome = st.outcome_now();
            let kind = match self.result_outcome {
                crate::engine::RunOutcome::Failed => LogKind::Notice,
                _ => LogKind::Result,
            };
            self.say(kind, &sum);
            self.result_summary = sum;
            // A Stop is no answer, whatever the lookup it ended said.
            let refusal = (st.refusal.lock().unwrap_or_else(|e| e.into_inner())).take();
            if refusal.is_some() && self.result_outcome == crate::engine::RunOutcome::Failed {
                self.run_refusal = refusal;
            }
            self.run = None;
            self.page = Page::Result;
            // The rip used that space up.
            self.free.forget();
            // The rip may have ejected its disc: the watch asks on the next tick.
            self.presence_at = None;
            let mut fx = vec![Effect::Redraw];
            if !self.workers_out() && !self.watching() {
                fx.push(Effect::StopTicking);
            }
            if self.settings.notify_when_rip_finished {
                let completed = self.result_outcome == crate::engine::RunOutcome::Completed;
                fx.push(Effect::NotifyRipFinished {
                    title: if completed {
                        crate::strings::get_or("gui.notify.rip_finished_title", "Rip finished")
                    } else {
                        result_heading(self.result_outcome)
                    },
                    body: self.result_summary.clone(),
                    output_dir: completed.then(|| self.run_dest.clone()),
                });
            }
            return fx;
        }
        vec![Effect::Redraw]
    }

    // Something the tick starts by itself: the watch over an idle disc or the ready screen's
    // drives, or another try at what TMDB failed to answer.
    fn watching(&self) -> bool {
        self.presence.is_some()
            || self.watching_disc()
            || self.watching_home()
            || self.tmdb.waiting()
    }

    // A worker whose answer only the tick collects is still out: the timer must keep running.
    fn workers_out(&self) -> bool {
        self.home_discovery.is_some()
            || self.probe.is_some()
            || self.opening()
            || self.ending.is_some()
            || self.ejecting.is_some()
            || self.update_check.is_some()
            || self.keydb.is_some()
            || self.keyserver_check.is_some()
            || self.tmdb.busy()
            || self.saving.is_some()
            || self.recheck.is_some()
            || self.free.out()
            || self.keydb_status.out()
    }

    pub fn dismiss_result(&mut self) -> Vec<Effect> {
        self.settle_presence();
        self.page = if self.tree.arena.is_empty() {
            Page::Empty
        } else {
            Page::Titles
        };
        let mut fx = if self.page == Page::Empty {
            self.discover_home_with_auto(false)
        } else {
            Vec::new()
        };
        fx.push(Effect::Redraw);
        fx
    }

    /// Speak the saved language from here on; "Auto" is the platform's own (`system_locale`),
    /// or what the environment names.
    pub fn switch_language(&mut self, system_locale: impl FnOnce() -> Option<String>) {
        let tag = crate::app_entry::resolved_locale(&self.settings.language, system_locale);
        crate::strings::set_locale(tag.as_deref().unwrap_or("auto"));
        self.fresh_keydb_line();
    }

    // A fresh form shows the keydb's own status unless an update is running.
    fn fresh_keydb_line(&mut self) {
        if self.keydb.is_none() {
            self.keydb_note = None;
        }
        self.keydb_status.forget();
    }

    /// Everything a shell needs to draw the current state.
    fn pick_view(&self) -> Option<PickView> {
        let sc = self.pick_scan.as_ref()?;
        let langs = |kind: &str| {
            let (mut tags, mut out) = (Vec::<&str>::new(), Vec::<String>::new());
            for r in sc.rows.iter().filter(|r| r.type_s == kind) {
                // A tag is looked up once, not once for each of a disc's many tracks.
                if tags.contains(&r.lang.as_str()) {
                    continue;
                }
                tags.push(&r.lang);
                let code = stream_language(&r.lang);
                if !code.is_empty() && !out.contains(&code) {
                    out.push(code);
                }
            }
            out
        };
        let p = &self.pick_prefs;
        let ticked = |list: &[String], code: &str| list.iter().any(|c| same_language(c, code));
        let audio: Vec<(String, bool)> = langs("Audio")
            .into_iter()
            .map(|c| {
                let on = ticked(&p.audio, &c);
                (c, on)
            })
            .collect();
        let subtitles: Vec<(String, bool)> = langs("Subtitles")
            .into_iter()
            .map(|c| {
                let on = !p.no_subtitles && ticked(&p.subtitles, &c);
                (c, on)
            })
            .collect();
        let titles = PICK_TITLES
            .iter()
            .map(|mode| (*mode, pick_title_label(mode)))
            .collect();
        let all = crate::strings::get_or("gui.pick.all", "All");
        let none = crate::strings::get_or("gui.pick.none", "None");
        let forced = crate::strings::get_or("gui.pick.forced", "Forced only");
        // A preferred language the disc does not have narrows nothing (`class_or_fallback`).
        let any = |v: &[(String, bool)]| v.iter().any(|(_, on)| *on);
        let audio_all = !any(&audio);
        let subs_none = p.no_subtitles && p.no_forced;
        let subs_forced = p.no_subtitles && !p.no_forced;
        // Forced subtitles have no such fallback: theirs can be missing beside all others.
        let all_normal = !p.no_subtitles && !any(&subtitles);
        let forced_out = !p.forced.is_empty()
            && (sc.rows.iter()).any(|r| r.forced && !ticked(&p.forced, &r.lang));
        let subs_all = all_normal && !forced_out;
        let picked = |v: &[(String, bool)]| {
            v.iter()
                .filter(|(_, on)| *on)
                .map(|(c, _)| c.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        Some(PickView {
            banner: self.tree.review.as_ref().map(TreeReview::banner),
            titles,
            title: self.pick_mode.clone(),
            audio_summary: if audio_all {
                all.clone()
            } else {
                picked(&audio)
            },
            subs_summary: if subs_none {
                none
            } else if subs_forced {
                forced
            } else if subs_all {
                all
            } else if all_normal {
                let forced = crate::strings::get_or("gui.item.forced", "Forced");
                format!("{all}, {forced}: {}", p.forced.join(", "))
            } else {
                picked(&subtitles)
            },
            audio,
            subtitles,
            audio_all,
            subs_all,
            subs_none,
            subs_forced,
        })
    }

    pub fn view(&self) -> View {
        let p = self
            .run
            .as_ref()
            .map(|st| *st.prog.lock().unwrap_or_else(|e| e.into_inner()))
            .unwrap_or_default();
        // The two bars (#103; arithmetic in `engine::Bars`): top is the current title, 100%
        // when it ends and 0% for the next; bottom is the whole job, weighted by bytes (for a
        // single title it mirrors the top bar and stays hidden).
        let pct = p.title_pct;
        let overall = p.batch_pct.unwrap_or(pct);
        let elapsed = self.run_started.map(|t| t.elapsed().as_secs()).unwrap_or(0);
        let title_elapsed = p.title_started.map_or(elapsed, |t| t.elapsed().as_secs());
        let titles_done = self
            .run
            .as_ref()
            .map(|st| st.titles_done.load(std::sync::atomic::Ordering::Relaxed))
            .unwrap_or(0);
        let stopping = self
            .run
            .as_ref()
            .is_some_and(|st| st.cancel.load(Ordering::Relaxed));
        let planned = self.planned_files();
        let free = self.free.get(&self.output_dir, free_space);
        let keydb_status = (self.keydb_status).get(&self.settings.keydb_path, |path| {
            let keydb_path = path.to_string();
            Settings {
                keydb_path,
                ..Settings::default()
            }
            .keydb_status()
        });
        View {
            page: self.page,
            title_notes: self.title_notes(&planned),
            search: self.search_view(),
            disc_present: self.disc_present.or_else(|| {
                self.home_drives
                    .iter()
                    .any(|d| d.present == Some(true))
                    .then_some(true)
            }),
            home_drives: if self.page == Page::Empty {
                self.home_drives.clone()
            } else {
                Vec::new()
            },
            preferred_drive: self.settings.preferred_drive.clone(),
            startup_mode: self.settings.startup_mode.clone(),
            title_rows: self.tree.rows(),
            pick: self.pick_view(),
            details: self.details_view(&planned.files),
            info: self
                .info
                .as_ref()
                .map(|i| i.as_array().map(|s| s.to_string())),
            bar_current: pct,
            bar_overall: overall,
            caption_current: bar_caption(pct, title_elapsed, p.eta_secs),
            caption_overall: bar_caption(overall, elapsed, p.batch_eta_secs),
            // Only title jobs plan a batch. An ISO/folder backup is one operation,
            // even when several titles were checked before choosing that output.
            show_overall_bar: self.run_titles > 1 && p.batch_pct.is_some(),
            // With several titles the caption names the phase and the title's place in the
            // run (#103): "Reading title 2 of 3", then "Writing MKV 1 of 3".
            saving_current: stop_caption(stopping, titles_done, self.run_titles).unwrap_or_else(
                || {
                    let reading = p.preparation == crate::engine::TitlePreparation::Reading;
                    let container = container_label(&self.effective_format());
                    match p.position.filter(|&(_, count)| count > 1) {
                        Some((n, count)) if reading => crate::strings::fmt_or(
                            "gui.progress.reading_title",
                            "Reading title {n} of {total}",
                            &[("n", &n.to_string()), ("total", &count.to_string())],
                        ),
                        Some((n, count)) => crate::strings::fmt_or(
                            "gui.progress.writing_title",
                            "Writing {container} {n} of {total}",
                            &[
                                ("container", &container),
                                ("n", &n.to_string()),
                                ("total", &count.to_string()),
                            ],
                        ),
                        None if reading => crate::strings::get("gui.progress.reading_titles"),
                        None => crate::strings::fmt(
                            "gui.progress.saving_current",
                            &[("container", &container)],
                        ),
                    }
                },
            ),
            saving_overall: stop_caption(stopping, titles_done, self.run_titles).unwrap_or_else(
                || {
                    if p.preparation != crate::engine::TitlePreparation::NotNeeded {
                        crate::strings::get("gui.progress.reading_saving_titles")
                    } else {
                        crate::strings::fmt(
                            "gui.progress.saving_overall",
                            &[("container", &container_label(&self.effective_format()))],
                        )
                    }
                },
            ),
            output_dir: self.output_dir.clone(),
            free_space_line: free_space_line(&free),
            format: self.effective_format(),
            formats: self.offered_formats(),
            can_run: !self.running() && !self.opening() && !self.source.is_empty(),
            log: Arc::clone(&self.log),
            log_first: self.log_first,
            log_hidden: self.log_hidden,
            log_menu_label: log_menu_label(self.log_hidden),
            detail: self
                .selected_row
                .and_then(|i| self.tree.arena.get(i))
                .map(|n| n.info.clone())
                .unwrap_or_else(|| crate::strings::get("gui.page.detail_default")),
            result_summary: self.result_summary.clone(),
            // Summary text is engine-emitted English; heading is localized, matched
            // on the TYPED verdict — substring-matching the summary text used to send
            // an undecryptable disc and abort-for-loss paths to the success heading.
            result_heading: result_heading(self.result_outcome),
            eject_visible: eject_action(&self.source) == EjectAction::Eject
                && !self.running()
                && self.ejecting.is_none(),
            keydb_note: self.keydb_note.clone(),
            keydb_status,
            keydb_busy: self.keydb.is_some(),
            needs_tick: self.workers_out(),
        }
    }

    // Each episode title's Notes: what it will be saved as, then what the scan says.
    fn title_notes(
        &self,
        planned: &crate::engine::PlannedFiles,
    ) -> std::collections::HashMap<usize, String> {
        (self.tree.arena.iter().enumerate())
            .filter(|(_, n)| n.type_s == "Title" && *n.checked.borrow())
            .filter_map(|(i, n)| {
                let episode = planned.episodes.get(&n.title_idx)?;
                Some(match n.notes.is_empty() {
                    true => (i, episode.clone()),
                    false => (i, format!("{episode} · {}", n.notes)),
                })
            })
            .collect()
    }
}

// The window closing cancels every open in flight (stop design v5 §4.3).
impl Drop for App {
    fn drop(&mut self) {
        self.stop_opens();
    }
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl View {
    /// The Settings ▸ Keys note: an update's progress or verdict, else the keydb's status.
    pub fn keydb_line(&self) -> &str {
        self.keydb_note.as_deref().unwrap_or(&self.keydb_status)
    }
}

/// The selection bar as the shells draw it.
#[derive(Clone, Debug, PartialEq)]
pub struct PickView {
    /// Why the ticks need checking, shown beside the choosers: a selection the disc does not
    /// prove, or suggested episodes. `None`: nothing to say.
    pub banner: Option<String>,
    /// The title choices this disc offers, (mode, label), and the chosen mode.
    pub titles: Vec<(&'static str, String)>,
    pub title: String,
    /// Every audio / subtitle language on the disc as (code, ticked), in disc order.
    pub audio: Vec<(String, bool)>,
    pub subtitles: Vec<(String, bool)>,
    /// Whether "All" is in force: no audio narrowing / every subtitle kept.
    pub audio_all: bool,
    pub subs_all: bool,
    pub subs_none: bool,
    pub subs_forced: bool,
    /// What each dropdown shows closed: "eng, deu", "All", "None".
    pub audio_summary: String,
    pub subs_summary: String,
}

/// One text box of the disc details row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetailField {
    Name,
    Year,
    Season,
    Disc,
    FirstEpisode,
}

/// The disc details row's values: what this source is, typed by the operator. They outrank
/// TMDB and the disc label in naming (`MediaMetadata::resolve`). Text as typed; numbers are
/// checked at Start.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiscDetails {
    /// Starts as the disc label; only a changed name counts as typed.
    pub name: String,
    pub year: String,
    /// The operator's Movie / TV choice; `None` ("Auto") lets the label, then a confident
    /// TMDB match, decide.
    pub kind: Option<freemkv_engine::metadata::MediaKind>,
    pub season: String,
    pub disc: String,
    pub first_episode: String,
}

/// The kind choices, in order: Auto, Movie, TV.
const DETAIL_KINDS: [Option<freemkv_engine::metadata::MediaKind>; 3] = [
    None,
    Some(freemkv_engine::metadata::MediaKind::Movie),
    Some(freemkv_engine::metadata::MediaKind::Tv),
];

impl DiscDetails {
    // `kind`'s place in the Kind chooser.
    fn kind_index_of(kind: freemkv_engine::metadata::MediaKind) -> usize {
        (DETAIL_KINDS.iter().position(|k| *k == Some(kind))).unwrap_or(0)
    }

    /// A newly opened source's details: its label as the name, nothing else.
    pub fn for_label(label: &str) -> Self {
        DiscDetails {
            name: label.to_string(),
            ..Self::default()
        }
    }

    pub fn get(&self, field: DetailField) -> &str {
        match field {
            DetailField::Name => &self.name,
            DetailField::Year => &self.year,
            DetailField::Season => &self.season,
            DetailField::Disc => &self.disc,
            DetailField::FirstEpisode => &self.first_episode,
        }
    }

    fn slot(&mut self, field: DetailField) -> &mut String {
        match field {
            DetailField::Name => &mut self.name,
            DetailField::Year => &mut self.year,
            DetailField::Season => &mut self.season,
            DetailField::Disc => &mut self.disc,
            DetailField::FirstEpisode => &mut self.first_episode,
        }
    }

    /// The kind the title tree acts on: the operator's, else TV when `label` names a season.
    pub fn resolved_kind(&self, label: &str) -> Option<freemkv_engine::metadata::MediaKind> {
        freemkv_engine::metadata::MediaMetadata::resolve(
            &freemkv_engine::metadata::MediaMetadata {
                kind: self.kind,
                ..Default::default()
            },
            None,
            &[label],
        )
        .kind
    }

    // Whether Season, Disc and First episode apply: for every Kind but Movie. The one rule for
    // showing them, checking them at Start and naming by them.
    fn numbering(&self) -> bool {
        self.kind != Some(freemkv_engine::metadata::MediaKind::Movie)
    }

    /// The operator's metadata for naming: the name only when changed from `label`, and
    /// each number that parses (Start refuses one that does not, see [`DiscDetails::bad_number`]).
    pub fn operator(&self, label: &str) -> freemkv_engine::metadata::MediaMetadata {
        let number = |s: &str| s.trim().parse::<u16>().ok();
        let name = self.name.trim();
        let numbering = self.numbering();
        freemkv_engine::metadata::MediaMetadata {
            title: if name == label.trim() {
                String::new()
            } else {
                name.to_string()
            },
            year: number(&self.year).unwrap_or(0),
            tmdb_id: 0,
            season: numbering.then(|| number(&self.season)).flatten(),
            disc: numbering
                .then(|| number(&self.disc).filter(|n| *n > 0))
                .flatten(),
            episode_start: numbering
                .then(|| number(&self.first_episode).filter(|n| *n > 0))
                .flatten(),
            kind: self.kind,
        }
    }

    /// The first number field holding something that is not a number it allows: Year and
    /// Season may be 0, Disc and First episode may not. `(field, text)`.
    pub fn bad_number(&self) -> Option<(DetailField, String)> {
        [
            (DetailField::Year, true),
            (DetailField::Season, true),
            (DetailField::Disc, false),
            (DetailField::FirstEpisode, false),
        ]
        .into_iter()
        .filter(|(field, _)| self.numbering() || *field == DetailField::Year)
        .map(|(field, zero)| (field, self.get(field).trim(), zero))
        .find(|(_, text, zero)| {
            !text.is_empty() && !text.parse::<u16>().is_ok_and(|n| *zero || n > 0)
        })
        .map(|(field, text, _)| (field, text.to_string()))
    }
}

/// The disc details row's labels: Name, Year, Kind, Season, Disc, First episode.
pub fn details_labels() -> [String; 6] {
    [
        crate::strings::get_or("gui.details.name", "Name"),
        crate::strings::get_or("gui.details.year", "Year"),
        crate::strings::get_or("gui.details.kind", "Kind"),
        crate::strings::get_or("gui.details.season", "Season"),
        crate::strings::get_or("gui.details.disc", "Disc"),
        crate::strings::get_or("gui.details.first_episode", "First episode"),
    ]
}

// One details field's label, for a refused number.
fn detail_label(field: DetailField) -> String {
    let [name, year, _, season, disc, first] = details_labels();
    match field {
        DetailField::Name => name,
        DetailField::Year => year,
        DetailField::Season => season,
        DetailField::Disc => disc,
        DetailField::FirstEpisode => first,
    }
}

/// What the disc details row shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetailsView {
    pub name: String,
    pub year: String,
    pub season: String,
    pub disc: String,
    pub first_episode: String,
    /// The Movie / TV choices (Auto first, naming what the label says) and the chosen one.
    pub kinds: Vec<String>,
    pub kind_index: usize,
    /// Season, Disc and First episode apply: the kind is not Movie. Every shell offers them
    /// exactly then.
    pub numbering: bool,
    /// Where the TMDB match stands: matched, searching, not sure, or why TMDB did not
    /// answer. Empty with no key and nothing picked.
    pub tmdb: String,
    /// The matched entry's poster, once it is here.
    pub poster: Option<Poster>,
    /// "Saves as Heat_t1.mkv", or with "and 3 more"; empty when no title is ticked or the
    /// output is not one file per title.
    pub saves_as: String,
    /// Every file of `saves_as`, one per line, for its tooltip.
    pub files: String,
}

impl DetailsView {
    /// One text box's value.
    pub fn get(&self, field: DetailField) -> &str {
        match field {
            DetailField::Name => &self.name,
            DetailField::Year => &self.year,
            DetailField::Season => &self.season,
            DetailField::Disc => &self.disc,
            DetailField::FirstEpisode => &self.first_episode,
        }
    }
}

/// One column of the title tree, after the shell's own tick column.
#[derive(Clone, Debug, PartialEq)]
pub struct Column {
    /// What [`Row::cell`] takes.
    pub id: &'static str,
    /// The header, in the active locale.
    pub title: String,
    /// Starting width in points.
    pub width: f64,
    /// Right-aligned (lengths and sizes).
    pub numeric: bool,
    /// Takes up any change in the tree's width; the others keep theirs.
    pub flex: bool,
    /// The narrowest it may be squeezed to when the tree is short of width.
    pub min: f64,
}

/// Whether column `id` is right-aligned: the lengths and sizes.
pub fn numeric_column(id: &str) -> bool {
    matches!(id, "length" | "size")
}

/// The title tree's columns, the same on every shell.
pub fn tree_columns() -> Vec<Column> {
    let col = |id, title: String, width, min, flex| Column {
        id,
        title,
        width,
        numeric: numeric_column(id),
        flex,
        min,
    };
    vec![
        col(
            "item",
            crate::strings::get_or("gui.col.item", "Item"),
            190.0,
            110.0,
            false,
        ),
        col(
            "lang",
            crate::strings::get_or("gui.col.lang", "Language"),
            76.0,
            76.0,
            false,
        ),
        col(
            "format",
            crate::strings::get("disc.format"),
            260.0,
            150.0,
            false,
        ),
        col(
            "notes",
            crate::strings::get_or("gui.col.notes", "Notes"),
            240.0,
            120.0,
            true,
        ),
        col(
            "length",
            crate::strings::get_or("gui.col.duration", "Length"),
            66.0,
            66.0,
            false,
        ),
        col(
            "size",
            crate::strings::get_or("gui.col.size", "Size"),
            66.0,
            66.0,
            false,
        ),
    ]
}

/// Fit the columns into `avail` points, each starting at its width in `widths`: the flexible
/// one takes what the others leave and, short of room, the text columns give way together, in
/// proportion, down to their minimums. Lengths and sizes have no give, so they always read.
pub fn fit_column_widths(cols: &[Column], widths: &[f64], avail: f64) -> Vec<f64> {
    let mut w: Vec<f64> = cols
        .iter()
        .zip(widths)
        .map(|(c, &v)| v.max(c.min))
        .collect();
    if let Some(f) = cols.iter().position(|c| c.flex) {
        let others: f64 = w
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != f)
            .map(|(_, v)| v)
            .sum();
        w[f] = (avail - others).max(cols[f].min);
    }
    let over = w.iter().sum::<f64>() - avail;
    let give: f64 = cols.iter().zip(&w).map(|(c, v)| v - c.min).sum();
    if over > 0.0 && give > 0.0 {
        let k = (over / give).min(1.0);
        for (c, v) in cols.iter().zip(w.iter_mut()) {
            *v -= (*v - c.min) * k;
        }
    }
    w
}

impl Row {
    /// The text of this row's cell in column `id` ([`tree_columns`]).
    pub fn cell(&self, id: &str) -> &str {
        match id {
            "item" => &self.item,
            "lang" => &self.lang,
            "format" => &self.format,
            "length" => &self.length,
            "size" => &self.size,
            _ => &self.notes,
        }
    }
}

/// One entry of a selection-bar menu: a fixed choice or a language, ticked or not.
#[derive(Clone, Debug, PartialEq)]
pub struct PickEntry {
    pub label: String,
    /// What [`PickView::audio_choice`] / [`PickView::subs_choice`] take back.
    pub tag: isize,
    pub on: bool,
    /// Draw a separator above it (the first language after the fixed choices).
    pub separator_before: bool,
}

// Menu tags: the fixed choices, then each language at LANG_TAG + its index.
const ALL_TAG: isize = 1;
const NONE_TAG: isize = 2;
const FORCED_TAG: isize = 3;
const LANG_TAG: isize = 100;

/// The selection bar's three labels: Titles, Audio, Subtitles.
pub fn pick_labels() -> [String; 3] {
    [
        crate::strings::get_or("gui.pick.titles", "Titles"),
        crate::strings::get_or("gui.pick.audio", "Audio"),
        crate::strings::get_or("gui.pick.subtitles", "Subtitles"),
    ]
}

impl PickView {
    fn menu(fixed: Vec<(String, isize, bool)>, langs: &[(String, bool)]) -> Vec<PickEntry> {
        let mut out: Vec<PickEntry> = fixed
            .into_iter()
            .map(|(label, tag, on)| PickEntry {
                label,
                tag,
                on,
                separator_before: false,
            })
            .collect();
        for (k, (code, on)) in langs.iter().enumerate() {
            out.push(PickEntry {
                label: code.clone(),
                tag: LANG_TAG + k as isize,
                on: *on,
                separator_before: k == 0,
            });
        }
        out
    }

    /// The Audio menu: All, then each language on the disc.
    pub fn audio_menu(&self) -> Vec<PickEntry> {
        let all = crate::strings::get_or("gui.pick.all", "All");
        Self::menu(vec![(all, ALL_TAG, self.audio_all)], &self.audio)
    }

    /// The Subtitles menu: All, None, Forced only, then each language on the disc.
    pub fn subs_menu(&self) -> Vec<PickEntry> {
        let all = crate::strings::get_or("gui.pick.all", "All");
        let none = crate::strings::get_or("gui.pick.none", "None");
        let forced = crate::strings::get_or("gui.pick.forced", "Forced only");
        Self::menu(
            vec![
                (all, ALL_TAG, self.subs_all),
                (none, NONE_TAG, self.subs_none),
                (forced, FORCED_TAG, self.subs_forced),
            ],
            &self.subtitles,
        )
    }

    /// What a picked Audio entry means for [`App::pick_audio`]: `Some(None)` is All.
    pub fn audio_choice(&self, tag: isize) -> Option<Option<String>> {
        match tag {
            ALL_TAG => Some(None),
            t => usize::try_from(t - LANG_TAG)
                .ok()
                .and_then(|k| self.audio.get(k))
                .map(|(c, _)| Some(c.clone())),
        }
    }

    /// What a picked Subtitles entry means for [`App::pick_subtitles`].
    pub fn subs_choice(&self, tag: isize) -> Option<SubPick> {
        match tag {
            ALL_TAG => Some(SubPick::All),
            NONE_TAG => Some(SubPick::None),
            FORCED_TAG => Some(SubPick::Forced),
            t => usize::try_from(t - LANG_TAG)
                .ok()
                .and_then(|k| self.subtitles.get(k))
                .map(|(c, _)| SubPick::Lang(c.clone())),
        }
    }

    /// The mode of the Titles entry at `index` (its position in [`PickView::titles`]).
    pub fn title_choice(&self, index: usize) -> Option<&'static str> {
        self.titles.get(index).map(|t| t.0)
    }

    /// The Titles entry to show as chosen.
    pub fn title_index(&self) -> usize {
        self.titles
            .iter()
            .position(|t| t.0 == self.title)
            .unwrap_or(0)
    }
}

/// What a path reads as (its free space, a keydb's status), read off the UI thread: a stale
/// network folder can hang for minutes. One read runs at a time; the latest path asked for
/// meanwhile is read next. Until a path's answer is in it reads as unknown ("—").
#[derive(Default)]
struct SlowText(Arc<Mutex<SlowState>>);

#[derive(Default)]
struct SlowState {
    /// The last path read, and its answer.
    known: Option<(String, String)>,
    busy: bool,
    /// `known` came in since [`SlowText::answered`] last looked.
    fresh: bool,
    next: Option<String>,
}

impl SlowText {
    /// `path`'s text by `read`, without blocking. Unit tests start no read of their own.
    fn get(&self, path: &str, read: fn(&str) -> String) -> String {
        if cfg!(test) {
            let s = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let known = s.known.as_ref().filter(|(p, _)| p == path);
            return known.map_or_else(|| "—".into(), |(_, text)| text.clone());
        }
        self.get_with(path, read)
    }

    fn get_with(&self, path: &str, read: fn(&str) -> String) -> String {
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((d, text)) = &s.known
            && d == path
        {
            return text.clone();
        }
        if s.busy {
            s.next = Some(path.to_string());
        } else {
            s.busy = true;
            let state = self.0.clone();
            let first = path.to_string();
            let spawned = std::thread::Builder::new()
                .name("slow-text".into())
                .spawn(move || read_until_current(&state, first, read));
            s.busy = spawned.is_ok();
        }
        "—".into()
    }

    /// Drop the answer, so the next ask reads afresh.
    fn forget(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).known = None;
    }

    /// The (path, text) that came in since the last call.
    fn answered(&self) -> Option<(String, String)> {
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut s.fresh).then(|| s.known.clone())?
    }

    /// A read is running, or its answer waits for [`Self::answered`].
    fn out(&self) -> bool {
        let s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        s.busy || s.fresh
    }
}

// Read `path`, then whatever was asked for meanwhile, until nothing is waiting.
fn read_until_current(state: &Mutex<SlowState>, mut path: String, read: fn(&str) -> String) {
    loop {
        let text = read(&path);
        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
        (s.known, s.fresh) = (Some((path.clone(), text)), true);
        match s.next.take() {
            Some(n) if n != path => path = n,
            _ => {
                s.busy = false;
                return;
            }
        }
    }
}

/// The line under the output row: `free` is the free space at the chosen folder.
pub fn free_space_line(free: &str) -> String {
    format!("{} {free}", crate::strings::get("gui.info.free_space"))
}

/// One rendered tree row — already decided, nothing left to compute.
#[derive(Clone, Debug)]
pub struct Row {
    pub index: usize,
    pub depth: u8,
    pub type_s: String,
    pub desc: String,
    /// The Length cell (`"2:23:20"`); empty on every row but a title.
    pub length: String,
    /// The Size cell (`"6.8 GB"`); empty where the scan reports no size.
    pub size: String,
    /// The Language cell (`"deu"`); empty but on audio and subtitle rows.
    pub lang: String,
    /// The Item, Format and Notes cells ("Title 2", "MPEG-2 576i 25fps 16:9", "19 chapters").
    pub item: String,
    pub format: String,
    pub notes: String,
    /// `None` means the row carries no checkbox at all.
    pub check: Option<Check>,
    /// Whether a click on the box does anything. `false` for a mirror row
    /// ([`Node::mirrors`]): the box shows its base's tick and is drawn disabled.
    pub check_enabled: bool,
}

/// A row list's identity, excluding tick state (applied without a rebuild): every painted
/// cell, the shape and the count. Equal signatures let a shell skip reloading its tree.
/// Hashed in place, so a tick-only redraw allocates nothing.
pub fn rows_sig(rows: &[Row]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    rows.len().hash(&mut h);
    for r in rows {
        (r.index, r.depth, &r.type_s, &r.desc, &r.length, &r.size).hash(&mut h);
        (&r.item, &r.lang, &r.format, &r.notes).hash(&mut h);
    }
    h.finish()
}

/// How the log pane must change to show `log`, given what it last showed.
#[derive(Debug, PartialEq, Eq)]
pub enum LogPlan {
    /// It shows `log` already.
    Keep,
    /// Append `log[n..]`; everything before it is already on screen.
    Append(usize),
    /// Delete the first `drop` shown lines, then append `log[from..]`.
    Trim { drop: usize, from: usize },
    /// Clear it and write all of `log`.
    Rebuild,
}

/// What the log pane last showed: the sequence number of its first line
/// (`View::log_first`, which moves on every clear or front trim) and how many
/// lines it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogShown {
    pub first: u64,
    pub len: usize,
}

/// What brings a pane last seen as `shown` up to a log of `len` lines from `first` on. `None`
/// means the pane's content is unknown (fresh view): rebuild.
pub fn log_plan(shown: Option<LogShown>, first: u64, len: usize) -> LogPlan {
    match shown {
        Some(s) if s.first == first && s.len == len => LogPlan::Keep,
        Some(s) if s.first == first && s.len < len => LogPlan::Append(s.len),
        // A front trim: some shown lines survive and nothing else changed.
        Some(s) if first > s.first => {
            let drop = usize::try_from(first - s.first).unwrap_or(usize::MAX);
            match s.len.checked_sub(drop) {
                Some(kept) if kept > 0 && kept <= len => LogPlan::Trim { drop, from: kept },
                _ => LogPlan::Rebuild,
            }
        }
        _ => LogPlan::Rebuild,
    }
}

/// Self-test: each Title row's Item names its 1-based `-t` number, the numbers ascend (a hidden
/// short title leaves a gap), and its description leads with that name.
// Only the Windows self-test asks; the macOS binary's copy of this module leaves it unused.
#[allow(dead_code)]
pub fn titles_numbered(rows: &[Row]) -> bool {
    let mut last = 0;
    rows.iter().filter(|r| r.type_s == "Title").all(|r| {
        let digits: String = r.item.chars().filter(char::is_ascii_digit).collect();
        let Ok(n) = digits.parse::<usize>() else {
            return false;
        };
        let ok =
            n > last && r.item == crate::engine::title_item(n - 1) && r.desc.starts_with(&r.item);
        last = n;
        ok
    })
}

/// The Result page heading for a verdict, matched on the TYPED outcome.
pub(crate) fn result_heading(outcome: crate::engine::RunOutcome) -> String {
    match outcome {
        crate::engine::RunOutcome::Cancelled => crate::strings::get("gui.result.cancelled"),
        // Reuses "nothing written" instead of a new key: `freemkv-i18n` is
        // pinned to a release tag, so a new key means cutting a tag there.
        crate::engine::RunOutcome::Failed => crate::strings::get("gui.result.nothing"),
        crate::engine::RunOutcome::Completed => crate::strings::get("gui.result.finished"),
    }
}

/// Home-page copy for the tray state. Keep the undecided state identical to
/// the normal empty page so a slow launch probe does not flash a false answer.
// This is called by the platform shells, which are separate target-specific
// modules and therefore absent from the portable library build.
#[allow(dead_code)]
pub(crate) fn empty_heading(disc_present: Option<bool>) -> String {
    match disc_present {
        Some(true) => crate::strings::get_or("gui.page.disc_ready_title", "Disc inserted"),
        Some(false) => crate::strings::get("gui.page.empty_title"),
        None => crate::strings::get_or("gui.page.open_source_title", "Open a source"),
    }
}

#[allow(dead_code)]
pub(crate) fn empty_description(disc_present: Option<bool>) -> String {
    let base = crate::strings::get("gui.page.empty_subtitle");
    match disc_present {
        Some(true) => crate::strings::get_or("gui.page.disc_ready", "Open it from the list below."),
        // The heading already says no disc is in the drive.
        Some(false) | None => base,
    }
}

/// A complete description of the screen. A shell assigns these to widgets and
/// makes no decisions of its own.
pub struct View {
    pub page: Page,
    pub home_drives: Vec<HomeDrive>,
    pub preferred_drive: String,
    pub startup_mode: String,
    /// Whether a live optical source is currently known to contain media.
    /// `None` means the launch probe has not answered yet.
    pub disc_present: Option<bool>,
    pub title_rows: Arc<Vec<Row>>,
    /// The Notes cells that differ from `title_rows`, by row index: a title that will be
    /// saved as an episode leads with it ("S01E05 · Name"). Apart from the rows because it
    /// follows typing and ticks, which must not rebuild the tree.
    pub title_notes: std::collections::HashMap<usize, String>,
    /// The TMDB search window's content while it is open.
    pub search: Option<SearchView>,
    /// The selection bar, while a source is open.
    pub pick: Option<PickView>,
    /// The disc details row, while a disc or image with titles is open.
    pub details: Option<DetailsView>,
    pub info: Option<[String; 7]>,
    pub bar_current: f64,
    pub bar_overall: f64,
    pub caption_current: String,
    pub caption_overall: String,
    /// "Saving to `<container>` file" — the per-title bar label, format-aware so
    /// it reads "MP4" when MP4 is chosen (never a hardcoded "MKV").
    pub saving_current: String,
    /// "Saving all titles to `<container>` files" — the overall-bar label.
    pub saving_overall: String,
    pub show_overall_bar: bool,
    pub output_dir: String,
    /// The line under the output row (free space there); "—" until measured.
    pub free_space_line: String,
    pub format: String,
    pub formats: Vec<Vec<&'static str>>,
    pub can_run: bool,
    pub log: Arc<Vec<LogLine>>,
    /// See [`App::log_first`].
    pub log_first: u64,
    pub log_hidden: bool,
    /// The View ▸ log menu item's label for the CURRENT state — see
    /// [`log_menu_label`]. Carried on the `View` so a shell only assigns it,
    /// exactly like every other piece of text on screen.
    pub log_menu_label: String,
    pub detail: String,
    pub result_summary: String,
    /// Heading for the result page — never "Finished" after a cancel.
    pub result_heading: String,
    // macOS has no Eject button, only the menu command.
    #[allow(dead_code)]
    pub eject_visible: bool,
    /// The Settings ▸ Keys note while it reports an update; `None` shows the
    /// keydb's status.
    pub keydb_note: Option<String>,
    /// The saved keydb's status; "—" until read.
    pub keydb_status: String,
    /// A keydb update is in flight: its button is disabled.
    pub keydb_busy: bool,
    /// An answer only the tick collects is out: the shell starts its timer if it is stopped.
    pub needs_tick: bool,
}

#[cfg(test)]
#[path = "ui_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "ui_cov_tests.rs"]
mod cov_tests;
