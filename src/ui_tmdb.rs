//! Matching the open disc on TMDB: the lookup when it opens (and after its name is edited),
//! the search window, the season's episode names, the posters and the Settings key test.
//!
//! A match only names files. It never changes which titles are ticked or how episodes are
//! numbered, unless the operator picks one from the search: that sets the Kind, as the Kind
//! chooser does. Every request runs on a worker; [`App::poll_tmdb`] collects the answers.

use super::{App, DetailField, DiscDetails, Effect, LogKind, spawn_worker};
use crate::engine::{clean_entry, clean_episodes, tmdb_heading};
use crate::strings::{fmt_or, get_or};
use freemkv_engine::metadata::tmdb::{self, Episode, Problem, TmdbResult};
use freemkv_engine::metadata::{MediaKind, MediaMetadata};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

/// How long typing in Name or Year must pause before the new name is looked up.
const TYPING_PAUSE: Duration = Duration::from_millis(800);

/// How long the first request TMDB failed to answer waits to be asked again by itself; each
/// failure in a row doubles it, [`RETRY_DOUBLINGS`] times at most (to about five minutes).
const RETRY_PAUSE: Duration = Duration::from_secs(10);
const RETRY_DOUBLINGS: u32 = 5;

/// How many results the search window lists.
pub const SEARCH_RESULTS: usize = 8;

/// A poster as the JPEG or PNG file TMDB serves.
pub type Poster = Arc<Vec<u8>>;

/// One question for TMDB.
#[derive(Clone, Debug)]
pub(super) enum Ask {
    /// The one entry a disc label or typed name surely is.
    Match(String),
    Search(String),
    Season(u64, u16),
    Poster(Box<TmdbResult>),
    Key,
}

/// TMDB's answer to an [`Ask`].
#[derive(Clone, Debug)]
pub(super) enum Answer {
    Match(Option<TmdbResult>),
    Search(Vec<TmdbResult>),
    Season(Vec<Episode>),
    Poster(Option<Vec<u8>>),
    KeyAccepted,
}

impl Answer {
    // Everything TMDB says passes here once, before the App holds it.
    fn cleaned(self) -> Self {
        match self {
            Answer::Match(found) => Answer::Match(found.map(clean_entry)),
            Answer::Search(found) => Answer::Search(found.into_iter().map(clean_entry).collect()),
            Answer::Season(episodes) => Answer::Season(clean_episodes(episodes)),
            Answer::Poster(poster) => Answer::Poster(poster.filter(|file| poster_fits(file))),
            Answer::KeyAccepted => Answer::KeyAccepted,
        }
    }
}

/// The largest poster a window is given to decode, in pixels: TMDB's originals are no larger.
const POSTER_LIMIT: (u32, u32) = (2000, 3000);

// Whether the picture in `file` is small enough to decode. A file of a megabyte can hold a
// gigabyte of pixels, and every shell decodes it on its UI thread.
fn poster_fits(file: &[u8]) -> bool {
    let (width, height) = png_size(file).or_else(|| jpeg_size(file)).unwrap_or((0, 0));
    (1..=POSTER_LIMIT.0).contains(&width) && (1..=POSTER_LIMIT.1).contains(&height)
}

// The size a PNG states in its first chunk (PNG 11.2.2, IHDR).
fn png_size(file: &[u8]) -> Option<(u32, u32)> {
    let header = file.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
    let size = header.get(4..)?.strip_prefix(b"IHDR")?;
    let number = |at: usize| Some(u32::from_be_bytes(*size.get(at..)?.first_chunk()?));
    Some((number(0)?, number(4)?))
}

// The size a JPEG states in its frame header (ITU-T T.81 B.2.2), which comes before any
// picture data; the segments in front of it are passed over by their lengths.
fn jpeg_size(file: &[u8]) -> Option<(u32, u32)> {
    let mut rest = file.strip_prefix(&[0xFF, 0xD8])?;
    loop {
        // A marker is 0xFF, repeated at will, and one more byte.
        let start = rest.strip_prefix(&[0xFF])?;
        let fill = start.iter().take_while(|&&byte| byte == 0xFF).count();
        let (&marker, segment) = start.get(fill..)?.split_first()?;
        let number = |at: usize| Some(u16::from_be_bytes(*segment.get(at..)?.first_chunk()?));
        match marker {
            // SOF0 to SOF15, but for DHT, JPG and DAC: length, precision, height, width.
            0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                return Some((u32::from(number(5)?), u32::from(number(3)?)));
            }
            // The picture, or its end, without a frame header; or a marker without a length.
            0x00 | 0x01 | 0xD0..=0xDA => return None,
            _ => {}
        }
        rest = segment.get(usize::from(number(0)?.max(2))..)?;
    }
}

type Asked = Result<Answer, Problem>;

/// Asks TMDB with an API key: a seam, so tests never reach the network.
pub(super) type AskFn = fn(&str, &Ask) -> Asked;

/// Unit tests get a TMDB that knows nothing.
const ASK: AskFn = if cfg!(test) {
    |_, _| Ok(Answer::Match(None))
} else {
    ask_tmdb
};

// A season request's answer. Not found is one too: a season TMDB does not list has no
// episode names, however often it is asked for.
fn season_answer(episodes: Vec<Episode>, problem: Option<Problem>) -> Asked {
    match problem {
        None | Some(Problem::Http(404)) => Ok(Answer::Season(episodes)),
        Some(problem) => Err(problem),
    }
}

fn ask_tmdb(key: &str, ask: &Ask) -> Asked {
    let client = tmdb::Client::new(key, &freemkv_engine::NoopSink);
    // An empty answer is only "nothing found" when no request failed.
    let answered = |answer: Answer| match client.problem() {
        Some(problem) => Err(problem),
        None => Ok(answer),
    };
    match ask {
        Ask::Match(query) => crate::engine::tmdb_match(&client, query).map(Answer::Match),
        Ask::Search(query) => answered(Answer::Search(client.search(query, SEARCH_RESULTS))),
        Ask::Season(id, season) => {
            season_answer(client.season_episodes(*id, *season), client.problem())
        }
        Ask::Poster(result) => Ok(Answer::Poster(tmdb::poster(result))),
        Ask::Key => client.check_key().map(|()| Answer::KeyAccepted),
    }
}

/// What a movie and a series are told apart by: TMDB numbers them separately.
type EntryId = (bool, u64);

fn entry_id(entry: &TmdbResult) -> EntryId {
    (entry.media_type.is_tv(), entry.tmdb_id)
}

/// How the lookup for one name ended.
#[derive(Debug)]
enum Outcome {
    Found(TmdbResult),
    Unsure,
    Failed(Problem),
}

/// The matching state of the open source, plus the Settings key test.
pub(super) struct Matcher {
    ask: AskFn,
    /// The last lookup's name and result; it stands only while the disc is still so named.
    looked_up: Option<(String, Outcome)>,
    /// The entry the operator chose from the search.
    picked: Option<TmdbResult>,
    /// A lookup waiting for typing to pause.
    due: Option<Instant>,
    lookup: Option<(String, Receiver<Asked>)>,
    /// The last season fetched, empty when TMDB had none.
    episodes: Option<(u64, u16, Vec<Episode>)>,
    season: Option<(u64, u16, Receiver<Asked>)>,
    /// The last season TMDB failed to answer for, and why.
    season_failed: Option<(u64, u16, Problem)>,
    /// When what TMDB failed to answer is asked again, and how often in a row it failed.
    retry_at: Option<Instant>,
    failures: u32,
    /// What it failed with, once the log has said so.
    failing: Option<Problem>,
    /// Fetched posters; `None` for an entry without one.
    posters: HashMap<EntryId, Option<Poster>>,
    poster_queue: VecDeque<TmdbResult>,
    poster: Option<(EntryId, Receiver<Asked>)>,
    search: Option<Search>,
    key_check: Option<Receiver<Asked>>,
    key_verdict: Option<String>,
}

/// The open search window.
#[derive(Default)]
struct Search {
    query: String,
    /// What the window says instead of results.
    note: String,
    results: Vec<TmdbResult>,
    asked: Option<Receiver<Asked>>,
}

impl Default for Matcher {
    fn default() -> Self {
        Matcher {
            ask: ASK,
            looked_up: None,
            picked: None,
            due: None,
            lookup: None,
            episodes: None,
            season: None,
            season_failed: None,
            retry_at: None,
            failures: 0,
            failing: None,
            posters: HashMap::new(),
            poster_queue: VecDeque::new(),
            poster: None,
            search: None,
            key_check: None,
            key_verdict: None,
        }
    }
}

impl Matcher {
    /// An answer (or a pause in typing) is still to come: the timer must keep running.
    pub(super) fn busy(&self) -> bool {
        self.due.is_some()
            || self.lookup.is_some()
            || self.season.is_some()
            || self.poster.is_some()
            || self.key_check.is_some()
            || self.search.as_ref().is_some_and(|s| s.asked.is_some())
    }

    /// [`busy`](Self::busy), or a request TMDB failed to answer waits to be asked again.
    pub(super) fn waiting(&self) -> bool {
        self.busy() || self.retry_at.is_some()
    }

    // TMDB answered: whatever fails next starts from the shortest pause again.
    fn answered(&mut self) {
        (self.retry_at, self.failures, self.failing) = (None, 0, None);
    }

    // TMDB failed to answer: ask again by itself later. A rejected key waits for a new one.
    // Whether this is news: a retry that fails like the last try is not.
    fn failed(&mut self, problem: Problem) -> bool {
        let pause = RETRY_PAUSE * 2u32.pow(self.failures.min(RETRY_DOUBLINGS));
        self.failures = self.failures.saturating_add(1);
        self.retry_at = (problem != Problem::BadKey).then(|| Instant::now() + pause);
        self.failing.replace(problem) != Some(problem)
    }

    /// Forget the source; the key test and its verdict are the Settings window's.
    pub(super) fn forget_source(&mut self) {
        *self = Matcher {
            ask: self.ask,
            key_check: self.key_check.take(),
            key_verdict: self.key_verdict.take(),
            ..Matcher::default()
        };
    }

    fn poster_of(&self, entry: &TmdbResult) -> Option<Poster> {
        self.posters.get(&entry_id(entry)).cloned().flatten()
    }

    fn want_poster(&mut self, entry: &TmdbResult) {
        let id = entry_id(entry);
        let known = self.posters.contains_key(&id)
            || self.poster.as_ref().is_some_and(|(of, _)| *of == id)
            || self.poster_queue.iter().any(|e| entry_id(e) == id);
        if !known && !entry.poster_url.is_empty() {
            self.poster_queue.push_back(entry.clone());
        }
    }
}

// A worker's answer once it is in; a worker that died counts as no answer from TMDB.
fn take_answer(rx: &Receiver<Asked>) -> Option<Asked> {
    match rx.try_recv() {
        Ok(asked) => Some(asked),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => Some(Err(Problem::Offline)),
    }
}

/// Why TMDB did not answer, and what to do about it.
pub(crate) fn problem_text(problem: Problem) -> String {
    match problem {
        Problem::BadKey => get_or(
            "gui.tmdb.bad_key",
            "TMDB rejected the API key. Settings needs the short “API Key” from themoviedb.org, not the long “API Read Access Token”.",
        ),
        Problem::Busy => get_or(
            "gui.tmdb.busy",
            "TMDB is getting too many requests. Try again in a moment.",
        ),
        Problem::Http(code) => fmt_or(
            "gui.tmdb.http",
            "TMDB answered with an error (HTTP {code}). Try again later.",
            &[("code", &code.to_string())],
        ),
        Problem::Offline => get_or(
            "gui.tmdb.offline",
            "Could not reach TMDB. Check the network connection.",
        ),
        Problem::Unreadable => get_or(
            "gui.tmdb.unreadable",
            "TMDB sent an answer that could not be read. Try again later.",
        ),
    }
}

fn no_key_text() -> String {
    get_or(
        "gui.tmdb.no_key",
        "Add a TMDB API key in Settings, on the Output tab, to search.",
    )
}

/// An entry as the shells name it: `Title (Year) · Movie`.
fn entry_line(entry: &TmdbResult) -> String {
    let kind = match entry.media_type {
        MediaKind::Tv => get_or("gui.details.tv", "TV series"),
        MediaKind::Movie => get_or("gui.details.movie", "Movie"),
    };
    format!("{} · {kind}", tmdb_heading(entry))
}

/// The disc page's button and the search window's fixed texts.
pub struct TmdbLabels {
    /// The disc page's button.
    pub open: String,
    /// The window's title.
    pub title: String,
    /// The window's Search button.
    pub search: String,
    /// The button on each result.
    pub choose: String,
    /// The notice TMDB asks every application to show.
    pub credit: String,
    /// Settings: match a disc when it opens.
    pub auto: String,
    /// Settings: test the API key.
    pub test: String,
}

pub fn tmdb_labels() -> TmdbLabels {
    TmdbLabels {
        open: get_or("gui.tmdb.open", "Search TMDB…"),
        title: get_or("gui.tmdb.title", "Search TMDB"),
        search: get_or("gui.tmdb.search", "Search"),
        choose: get_or("gui.tmdb.choose", "Use this"),
        credit: get_or(
            "gui.tmdb.credit",
            "This product uses the TMDB API but is not endorsed or certified by TMDB.",
        ),
        auto: get_or("gui.set.tmdb_auto", "Look discs up on TMDB when they open"),
        test: get_or("gui.set.tmdb_test", "Test TMDB key"),
    }
}

/// The search window as the shells draw it.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchView {
    /// What the last search asked for.
    pub query: String,
    /// Shown instead of results: searching, nothing found, or why TMDB did not answer.
    pub note: String,
    /// At most [`SEARCH_RESULTS`], best first.
    pub results: Vec<SearchRow>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchRow {
    pub heading: String,
    pub overview: String,
    pub poster: Option<Poster>,
}

impl App {
    fn tmdb_key(&self) -> &str {
        self.settings.tmdb_api_key.trim()
    }

    // Whether TMDB may be asked without the operator asking for it.
    fn tmdb_auto(&self) -> bool {
        self.settings.tmdb_auto && !self.tmdb_key().is_empty()
    }

    // What the disc is looked up as, by the rule the rip's own lookup follows.
    fn tmdb_query(&self) -> String {
        crate::engine::tmdb_query(&self.details.operator(&self.disc_label), &self.disc_label)
    }

    // The entry naming this disc: the operator's pick while Name and Year still say so, else
    // the sure match for the name as it stands. A chosen Kind rules out the other kind, and a
    // pick of that kind does not hide the match.
    fn tmdb_entry(&self) -> Option<&TmdbResult> {
        let d = &self.details;
        let fits = |e: &&TmdbResult| crate::engine::tmdb_kind_fits(d.kind, e);
        let picked = self.tmdb.picked.as_ref().filter(|p| {
            let year = d.year.trim();
            d.name.trim() == p.title.trim()
                && (year.is_empty() || p.year == 0 || year == p.year.to_string())
        });
        let found = || match &self.tmdb.looked_up {
            Some((query, Outcome::Found(found))) if *query == self.tmdb_query() => Some(found),
            _ => None,
        };
        picked.filter(fits).or_else(|| found().filter(fits))
    }

    // The season the match's episode names are wanted for; `None` for anything but a series.
    fn tmdb_season(&self) -> Option<(u64, u16)> {
        let entry = self.tmdb_entry().filter(|e| e.media_type.is_tv())?;
        let meta = MediaMetadata::resolve(
            &self.details.operator(&self.disc_label),
            Some(&MediaMetadata::from(entry)),
            &[self.disc_label.as_str()],
        );
        Some((entry.tmdb_id, meta.season.unwrap_or(1)))
    }

    // Why TMDB did not answer what the disc as it stands is still named by: its lookup, or
    // its match's episode names. `None` while that is being asked again.
    fn tmdb_failure(&self) -> Option<Problem> {
        if self.tmdb_entry().is_some() {
            let (id, season, problem) = self.tmdb.season_failed?;
            let wanted = self.tmdb_season() == Some((id, season));
            return (wanted && self.tmdb.season.is_none()).then_some(problem);
        }
        if self.tmdb.due.is_some() || self.tmdb.lookup.is_some() {
            return None;
        }
        match &self.tmdb.looked_up {
            Some((query, Outcome::Failed(problem))) if *query == self.tmdb_query() => {
                Some(*problem)
            }
            _ => None,
        }
    }

    // Run one question on a worker.
    fn ask_tmdb(&self, ask: Ask) -> Option<Receiver<Asked>> {
        let (run, key) = (self.tmdb.ask, self.tmdb_key().to_string());
        spawn_worker("tmdb", move || run(&key, &ask).map(Answer::cleaned)).ok()
    }

    // `Redraw`, plus the timer while an answer is still to come.
    fn tmdb_effects(&self) -> Vec<Effect> {
        let mut fx = vec![Effect::Redraw];
        if self.tmdb.waiting() {
            fx.push(Effect::StartTicking);
        }
        fx
    }

    /// A source was opened: look it up, if that is on.
    pub(super) fn tmdb_opened(&mut self) {
        self.tmdb.forget_source();
        self.tmdb_look_up();
    }

    // Look the disc up by its name as it stands now.
    fn tmdb_look_up(&mut self) {
        self.tmdb.due = None;
        self.tmdb.lookup = None;
        let query = self.tmdb_query();
        if self.tmdb_auto() && self.has_disc_titles() && !query.is_empty() {
            self.tmdb.lookup = self
                .ask_tmdb(Ask::Match(query.clone()))
                .map(|rx| (query, rx));
        }
    }

    /// The details changed: a new name is looked up once typing pauses, and a series'
    /// season may need its episode names. What TMDB failed to answer is asked again then too,
    /// unless it asked for fewer requests.
    pub(super) fn tmdb_edited(&mut self, field: DetailField) -> Vec<Effect> {
        if matches!(field, DetailField::Name | DetailField::Year) {
            let query = self.tmdb_query();
            let known = self.tmdb_entry().is_some()
                || (self.tmdb.looked_up.as_ref()).is_some_and(|(of, _)| *of == query);
            // An answer still out is for the old name.
            self.tmdb.lookup = None;
            let wanted = !known && self.tmdb_auto() && self.has_disc_titles() && !query.is_empty();
            self.tmdb.due = wanted.then(|| Instant::now() + TYPING_PAUSE);
        }
        match self.tmdb_failure() {
            None => {}
            Some(Problem::Busy) if self.tmdb.retry_at.is_some() => {}
            Some(Problem::Busy) => self.tmdb.retry_at = Some(Instant::now() + RETRY_PAUSE),
            Some(_) => self.tmdb.retry_at = Some(Instant::now() + TYPING_PAUSE),
        }
        self.tmdb_follow();
        self.tmdb_effects()
    }

    /// Settings were committed: a new key, or matching switched on or off, starts over.
    /// The operator's own pick stands.
    pub(super) fn tmdb_settings_changed(&mut self, prior: &crate::settings::Settings) {
        let (old, new) = (prior, &self.settings);
        if old.tmdb_api_key.trim() == new.tmdb_api_key.trim() && old.tmdb_auto == new.tmdb_auto {
            return;
        }
        self.tmdb.looked_up = None;
        // A season asked for with the old key says nothing about the new one.
        (self.tmdb.season, self.tmdb.season_failed) = (None, None);
        self.tmdb.answered();
        self.tmdb_look_up();
        self.tmdb_follow();
    }

    // Ask again for what TMDB failed to answer, if the disc is still named by it.
    fn tmdb_retry(&mut self) {
        let failed = self.tmdb_failure().is_some();
        // The one retry is spent, so a season the Kind rules out now must not stay failed.
        (self.tmdb.retry_at, self.tmdb.season_failed) = (None, None);
        if failed && self.tmdb_entry().is_none() {
            self.tmdb_look_up();
        }
    }

    // Fetch what the match in force still lacks: its season's episode names and its poster.
    pub(super) fn tmdb_follow(&mut self) {
        let wanted = self
            .tmdb_season()
            .filter(|&(id, _)| id > 0 && !self.tmdb_key().is_empty());
        if let Some((id, season)) = wanted {
            let have = matches!(self.tmdb.episodes, Some((i, s, _)) if (i, s) == (id, season));
            let asked = matches!(self.tmdb.season, Some((i, s, _)) if (i, s) == (id, season));
            // Every answer comes by here: a failure waits for `tmdb_retry`.
            let failed =
                matches!(self.tmdb.season_failed, Some((i, s, _)) if (i, s) == (id, season));
            if !have && !asked && !failed {
                self.tmdb.season = self
                    .ask_tmdb(Ask::Season(id, season))
                    .map(|rx| (id, season, rx));
            }
        }
        if let Some(entry) = self.tmdb_entry().cloned() {
            self.tmdb.want_poster(&entry);
        }
        self.tmdb_next_poster();
    }

    // One poster at a time.
    fn tmdb_next_poster(&mut self) {
        if self.tmdb.poster.is_some() {
            return;
        }
        if let Some(entry) = self.tmdb.poster_queue.pop_front() {
            let id = entry_id(&entry);
            match self.ask_tmdb(Ask::Poster(Box::new(entry))) {
                Some(rx) => self.tmdb.poster = Some((id, rx)),
                None => {
                    self.tmdb.posters.insert(id, None);
                }
            }
        }
    }

    /// Collect whatever TMDB has answered since the last tick.
    pub(super) fn poll_tmdb(&mut self) -> Vec<Effect> {
        if !self.tmdb.waiting() {
            return Vec::new();
        }
        let mut moved = false;
        // A rip under way took its names at Start.
        let retry = self.tmdb.retry_at.is_some_and(|at| Instant::now() >= at);
        if retry && !self.running() {
            self.tmdb_retry();
            moved = true;
        }
        if self.tmdb.due.is_some_and(|due| Instant::now() >= due) {
            self.tmdb_look_up();
            moved = true;
        }
        let answer = (self.tmdb.lookup.as_ref()).and_then(|(_, rx)| take_answer(rx));
        if let Some(asked) = answer
            && let Some((query, _)) = self.tmdb.lookup.take()
        {
            self.tmdb_looked_up(query, asked);
            moved = true;
        }
        let answer = (self.tmdb.season.as_ref()).and_then(|(_, _, rx)| take_answer(rx));
        if let Some(asked) = answer
            && let Some((id, season, _)) = self.tmdb.season.take()
        {
            self.tmdb_season_answered(id, season, asked);
            moved = true;
        }
        let answer = (self.tmdb.poster.as_ref()).and_then(|(_, rx)| take_answer(rx));
        if let Some(asked) = answer
            && let Some((id, _)) = self.tmdb.poster.take()
        {
            let poster = match asked {
                Ok(Answer::Poster(bytes)) => bytes.map(Arc::new),
                _ => None,
            };
            self.tmdb.posters.insert(id, poster);
            moved = true;
        }
        moved |= self.poll_tmdb_search();
        moved |= self.poll_tmdb_key();
        if !moved {
            return Vec::new();
        }
        self.tmdb_follow();
        vec![Effect::Redraw]
    }

    // Without names the episodes keep their numbers; Start asks once more.
    fn tmdb_season_answered(&mut self, id: u64, season: u16, asked: Asked) {
        // For a name or Kind the operator has left since, it says nothing about what is asked
        // for now, whose retry it must not touch. Wanted again, the season is asked for again.
        if self.tmdb_season() != Some((id, season)) {
            return;
        }
        let problem = match asked {
            Ok(Answer::Season(episodes)) => {
                self.tmdb.episodes = Some((id, season, episodes));
                self.tmdb.season_failed = None;
                self.tmdb.answered();
                return;
            }
            Ok(_) => Problem::Unreadable,
            Err(problem) => problem,
        };
        self.tmdb.season_failed = Some((id, season, problem));
        if self.tmdb.failed(problem) {
            self.say(LogKind::Notice, &problem_text(problem));
        }
    }

    fn tmdb_looked_up(&mut self, query: String, asked: Asked) {
        let outcome = match asked {
            Ok(Answer::Match(Some(found))) => Outcome::Found(found),
            Ok(_) => Outcome::Unsure,
            Err(problem) => Outcome::Failed(problem),
        };
        let news = match &outcome {
            Outcome::Failed(problem) => self.tmdb.failed(*problem),
            _ => {
                self.tmdb.answered();
                // That ended the season's retry as well: its match asks for it afresh.
                self.tmdb.season_failed = None;
                true
            }
        };
        self.tmdb.looked_up = Some((query, outcome));
        // The disc page says it too, but only while it is up.
        let line = self.tmdb_status();
        if news && !line.is_empty() {
            let kind = match self.tmdb_entry() {
                Some(_) => LogKind::Result,
                None => LogKind::Notice,
            };
            self.say(kind, &line);
        }
    }

    // The disc page's line on the match.
    fn tmdb_status(&self) -> String {
        let failure = self.tmdb_failure();
        if let Some(entry) = self.tmdb_entry() {
            let line = fmt_or(
                "gui.tmdb.matched",
                "Matched on TMDB: {entry}",
                &[("entry", &entry_line(entry))],
            );
            // Its episode names are missing: why.
            return match failure {
                Some(problem) => format!("{line}. {}", problem_text(problem)),
                None => line,
            };
        }
        if self.tmdb.due.is_some() || self.tmdb.lookup.is_some() {
            return get_or("gui.tmdb.searching", "Searching TMDB…");
        }
        match &self.tmdb.looked_up {
            Some((_, Outcome::Failed(problem))) => problem_text(*problem),
            // TMDB was sure, but of the kind the operator ruled out: show what it found.
            Some((query, Outcome::Found(found))) if *query == self.tmdb_query() => {
                format!("TMDB: {}", entry_line(found))
            }
            Some(_) => get_or(
                "gui.tmdb.unsure",
                "No sure match on TMDB. Search to pick one.",
            ),
            None => String::new(),
        }
    }

    /// The details row's match line and poster.
    pub(super) fn tmdb_line(&self) -> (String, Option<Poster>) {
        let poster = self.tmdb_entry().and_then(|e| self.tmdb.poster_of(e));
        (self.tmdb_status(), poster)
    }

    /// Put the match into what a rip is named from. The key goes along only for what is not
    /// known yet: a lookup still out or that failed, or a season without its episode names.
    pub(super) fn tmdb_naming(&self, naming: &mut crate::engine::TvNamingRequest) {
        naming.found = self.tmdb_entry().cloned();
        let season = self.tmdb_season();
        naming.episodes = match (&self.tmdb.episodes, season) {
            (Some((id, of, episodes)), Some(want)) if (*id, *of) == want => {
                Some((*of, episodes.clone()))
            }
            _ => None,
        };
        let pending =
            self.tmdb.due.is_some() || self.tmdb.lookup.is_some() || self.tmdb_failure().is_some();
        let nameless = season.is_some()
            && (naming.episodes.as_ref()).is_none_or(|(_, episodes)| episodes.is_empty());
        if (naming.found.is_none() && pending && self.tmdb_auto()) || nameless {
            naming.api_key = self.tmdb_key().to_string();
        }
    }

    // ── the search window ──

    /// Open the search for the disc's name, searching at once when there is a key.
    pub(super) fn open_tmdb_search(&mut self) -> Vec<Effect> {
        if !self.has_disc_titles() {
            return vec![Effect::Redraw];
        }
        let name = tmdb::clean_title(match self.details.name.trim() {
            "" => &self.disc_label,
            name => name,
        });
        self.tmdb.search = Some(Search::default());
        let mut fx = self.search_tmdb(&name);
        fx.push(Effect::ShowTmdbSearch);
        fx
    }

    /// Search for `query`; a later search replaces one still running.
    pub fn search_tmdb(&mut self, query: &str) -> Vec<Effect> {
        let query = query.trim();
        if self.tmdb.search.is_none() {
            return Vec::new();
        }
        let (note, asked) = if self.tmdb_key().is_empty() {
            (no_key_text(), None)
        } else if query.is_empty() {
            (String::new(), None)
        } else {
            match self.ask_tmdb(Ask::Search(query.to_string())) {
                Some(rx) => (get_or("gui.tmdb.searching", "Searching TMDB…"), Some(rx)),
                None => (problem_text(Problem::Offline), None),
            }
        };
        self.tmdb.poster_queue.clear();
        self.tmdb.search = Some(Search {
            query: query.to_string(),
            note,
            results: Vec::new(),
            asked,
        });
        self.tmdb_effects()
    }

    fn poll_tmdb_search(&mut self) -> bool {
        let Some(search) = self.tmdb.search.as_mut() else {
            return false;
        };
        let Some(asked) = search.asked.as_ref().and_then(take_answer) else {
            return false;
        };
        search.asked = None;
        search.note = String::new();
        match asked {
            Ok(Answer::Search(results)) if !results.is_empty() => {
                search.results = results.clone();
                for entry in &results {
                    self.tmdb.want_poster(entry);
                }
            }
            Ok(_) => {
                search.note = get_or(
                    "gui.tmdb.nothing",
                    "Nothing found on TMDB. Try a shorter or different name.",
                );
            }
            Err(problem) => search.note = problem_text(problem),
        }
        true
    }

    /// Use the search's result `index` for this disc: its name, year and kind.
    pub fn pick_tmdb(&mut self, index: usize) -> Vec<Effect> {
        let entry = (self.tmdb.search.as_ref()).and_then(|s| s.results.get(index).cloned());
        let Some(entry) = entry.filter(|_| self.has_disc_titles() && !self.running()) else {
            return vec![Effect::Redraw];
        };
        self.close_tmdb_search();
        // The pick answers any lookup still out.
        (self.tmdb.due, self.tmdb.lookup) = (None, None);
        (self.tmdb.retry_at, self.tmdb.season_failed) = (None, None);
        self.details.name = entry.title.trim().to_string();
        self.details.year = match entry.year {
            0 => String::new(),
            year => year.to_string(),
        };
        let kind = entry.media_type;
        self.tmdb.picked = Some(entry);
        let mut fx = self.set_detail_kind(DiscDetails::kind_index_of(kind));
        let line = self.tmdb_status();
        self.say(LogKind::Result, &line);
        self.tmdb_follow();
        fx.extend(self.tmdb_effects());
        fx
    }

    /// The search window closed.
    pub fn close_tmdb_search(&mut self) {
        self.tmdb.search = None;
        self.tmdb.poster_queue.clear();
    }

    /// The search window's content; `None` while it is closed.
    pub(super) fn search_view(&self) -> Option<SearchView> {
        let search = self.tmdb.search.as_ref()?;
        let row = |entry: &TmdbResult| SearchRow {
            heading: entry_line(entry),
            overview: entry.overview.trim().to_string(),
            poster: self.tmdb.poster_of(entry),
        };
        Some(SearchView {
            query: search.query.clone(),
            note: search.note.clone(),
            results: search.results.iter().map(row).collect(),
        })
    }

    // ── the Settings key test ──

    /// Ask TMDB whether it accepts `key`, the form's live value.
    pub(super) fn test_tmdb_key(&mut self, key: &str) -> Vec<Effect> {
        self.tmdb.key_check = None;
        self.tmdb.key_verdict = None;
        let key = key.trim().to_string();
        if key.is_empty() {
            let line = get_or("gui.tmdb.key_missing", "No TMDB API key set.");
            self.tmdb_key_verdict_is(LogKind::Result, line);
            return vec![Effect::Redraw];
        }
        let run = self.tmdb.ask;
        match spawn_worker("tmdb-key", move || run(&key, &Ask::Key)) {
            Ok(rx) => self.tmdb.key_check = Some(rx),
            Err(e) => self.tmdb_key_verdict_is(LogKind::Notice, e.to_string()),
        }
        self.tmdb_effects()
    }

    fn poll_tmdb_key(&mut self) -> bool {
        let Some(asked) = self.tmdb.key_check.as_ref().and_then(take_answer) else {
            return false;
        };
        self.tmdb.key_check = None;
        match asked {
            Ok(_) => self.tmdb_key_verdict_is(
                LogKind::Result,
                get_or("gui.tmdb.key_ok", "TMDB accepted the API key."),
            ),
            Err(problem) => self.tmdb_key_verdict_is(LogKind::Notice, problem_text(problem)),
        }
        true
    }

    fn tmdb_key_verdict_is(&mut self, kind: LogKind, line: String) {
        self.say(kind, &line);
        self.tmdb.key_verdict = Some(line);
    }

    /// The last key test's verdict, for a Settings window to show; `None` while one runs.
    #[allow(dead_code)] // a build without a Settings window compiles `ui` too
    pub fn tmdb_key_verdict(&self) -> Option<&str> {
        self.tmdb.key_verdict.as_deref()
    }
}

#[cfg(test)]
#[path = "ui_tmdb_tests.rs"]
mod tests;
