//! Matching the open disc on TMDB: the lookup when it opens (and after its name is edited),
//! the search window, the season's episode names, the posters and the Settings key test.
//!
//! A match only names files. It never changes which titles are ticked or how episodes are
//! numbered, unless the operator picks one from the search: that sets the Kind, as the Kind
//! chooser does. Every request runs on a worker; [`App::poll_tmdb`] collects the answers.

use super::{App, DetailField, DiscDetails, Effect, LogKind, Page, is_container, spawn_worker};
use crate::engine::{PlannedFiles, tmdb_heading};
use crate::strings::{fmt_or, get_or};
use freemkv_engine::metadata::tmdb::{self, Episode, Problem, TmdbResult};
use freemkv_engine::metadata::{MediaKind, MediaMetadata};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

/// How long typing in Name or Year must pause before the new name is looked up.
const TYPING_PAUSE: Duration = Duration::from_millis(800);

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

type Asked = Result<Answer, Problem>;

/// Asks TMDB with an API key: a seam, so tests never reach the network.
pub(super) type AskFn = fn(&str, &Ask) -> Asked;

/// Unit tests get a TMDB that knows nothing.
const ASK: AskFn = if cfg!(test) {
    |_, _| Ok(Answer::Match(None))
} else {
    ask_tmdb
};

fn ask_tmdb(key: &str, ask: &Ask) -> Asked {
    let client = tmdb::Client::new(key, &freemkv_engine::NoopSink);
    // An empty answer is only "nothing found" when no request failed.
    let answered = |answer: Answer| match client.problem() {
        Some(problem) => Err(problem),
        None => Ok(answer),
    };
    match ask {
        Ask::Match(query) => match client.lookup(query) {
            Ok(found) => Ok(Answer::Match(found.filter(|found| {
                tmdb::is_confident_match(query, &found.title, found.year)
            }))),
            Err(_) => Err(client.problem().unwrap_or(Problem::Unreadable)),
        },
        Ask::Search(query) => answered(Answer::Search(client.search(query, SEARCH_RESULTS))),
        Ask::Season(id, season) => answered(Answer::Season(client.season_episodes(*id, *season))),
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

// Why TMDB did not answer, and what to do about it.
fn problem_text(problem: Problem) -> String {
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

    // The open source is a disc with titles: what the details row shows for.
    fn tmdb_applies(&self) -> bool {
        self.pick_scan.as_ref().is_some_and(|s| s.title_count > 0)
            && !self.source.is_empty()
            && !is_container(&self.source)
    }

    // What the disc is looked up as: its name, with a typed year that must then agree.
    fn tmdb_query(&self) -> String {
        let name = match self.details.name.trim() {
            "" => self.disc_label.trim(),
            name => name,
        };
        match self.details.year.trim().parse::<u16>() {
            Ok(year) if (1000..=9999).contains(&year) && !name.is_empty() => {
                format!("{name} ({year})")
            }
            _ => name.to_string(),
        }
    }

    // The entry naming this disc: the operator's pick while Name and Year still say so, else
    // the sure match for the name as it stands. A chosen Kind rules out the other kind.
    fn tmdb_entry(&self) -> Option<&TmdbResult> {
        let d = &self.details;
        let picked = self.tmdb.picked.as_ref().filter(|p| {
            let year = d.year.trim();
            d.name.trim() == p.title.trim() && (year.is_empty() || year == p.year.to_string())
        });
        let found = || match &self.tmdb.looked_up {
            Some((query, Outcome::Found(found))) if *query == self.tmdb_query() => Some(found),
            _ => None,
        };
        picked
            .or_else(found)
            .filter(|e| d.kind.is_none_or(|kind| kind == e.media_type))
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

    // Run one question on a worker.
    fn ask_tmdb(&self, ask: Ask) -> Option<Receiver<Asked>> {
        let (run, key) = (self.tmdb.ask, self.tmdb_key().to_string());
        spawn_worker("tmdb", move || run(&key, &ask)).ok()
    }

    // `Redraw`, plus the timer while an answer is still to come.
    fn tmdb_effects(&self) -> Vec<Effect> {
        let mut fx = vec![Effect::Redraw];
        if self.tmdb.busy() {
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
        if self.tmdb_auto() && self.tmdb_applies() && !query.is_empty() {
            self.tmdb.lookup = self
                .ask_tmdb(Ask::Match(query.clone()))
                .map(|rx| (query, rx));
        }
    }

    /// The details changed: a new name is looked up once typing pauses, and a series'
    /// season may need its episode names.
    pub(super) fn tmdb_edited(&mut self, field: DetailField) -> Vec<Effect> {
        if matches!(field, DetailField::Name | DetailField::Year) {
            let query = self.tmdb_query();
            let known = self.tmdb_entry().is_some()
                || (self.tmdb.looked_up.as_ref()).is_some_and(|(of, _)| *of == query);
            // An answer still out is for the old name.
            self.tmdb.lookup = None;
            let wanted = !known && self.tmdb_auto() && self.tmdb_applies() && !query.is_empty();
            self.tmdb.due = wanted.then(|| Instant::now() + TYPING_PAUSE);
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
        self.tmdb_look_up();
        self.tmdb_follow();
    }

    // Fetch what the match in force still lacks: its season's episode names and its poster.
    pub(super) fn tmdb_follow(&mut self) {
        let wanted = self
            .tmdb_season()
            .filter(|&(id, _)| id > 0 && !self.tmdb_key().is_empty());
        if let Some((id, season)) = wanted {
            let have = matches!(self.tmdb.episodes, Some((i, s, _)) if (i, s) == (id, season));
            let asked = matches!(self.tmdb.season, Some((i, s, _)) if (i, s) == (id, season));
            if !have && !asked {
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
        if !self.tmdb.busy() {
            return Vec::new();
        }
        let mut moved = false;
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
            // Without names the episodes keep their numbers; Start asks once more.
            let episodes = match asked {
                Ok(Answer::Season(episodes)) => episodes,
                _ => Vec::new(),
            };
            self.tmdb.episodes = Some((id, season, episodes));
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

    fn tmdb_looked_up(&mut self, query: String, asked: Asked) {
        let outcome = match asked {
            Ok(Answer::Match(Some(found))) => Outcome::Found(found),
            Ok(_) => Outcome::Unsure,
            Err(problem) => Outcome::Failed(problem),
        };
        self.tmdb.looked_up = Some((query, outcome));
        // The disc page says it too, but only while it is up.
        let line = self.tmdb_status();
        if !line.is_empty() {
            let kind = match self.tmdb_entry() {
                Some(_) => LogKind::Result,
                None => LogKind::Notice,
            };
            self.say(kind, &line);
        }
    }

    // The disc page's line on the match.
    fn tmdb_status(&self) -> String {
        if let Some(entry) = self.tmdb_entry() {
            return fmt_or(
                "gui.tmdb.matched",
                "Matched on TMDB: {entry}",
                &[("entry", &entry_line(entry))],
            );
        }
        if self.tmdb.due.is_some() || self.tmdb.lookup.is_some() {
            return get_or("gui.tmdb.searching", "Searching TMDB…");
        }
        match &self.tmdb.looked_up {
            Some((_, Outcome::Failed(problem))) => problem_text(*problem),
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

    /// Whether the match says the disc is a series, for a disc whose Kind is Auto.
    pub(super) fn tmdb_says_tv(&self) -> bool {
        self.tmdb_entry().is_some_and(|e| e.media_type.is_tv())
    }

    /// Put the match into what a rip is named from. The key goes along only for what is not
    /// known yet: a lookup still out, or a season without its episode names.
    pub(super) fn tmdb_naming(&self, naming: &mut crate::engine::TvNamingRequest) {
        naming.found = self.tmdb_entry().cloned();
        let season = self.tmdb_season();
        naming.episodes = match (&self.tmdb.episodes, season) {
            (Some((id, of, episodes)), Some(want)) if (*id, *of) == want => {
                Some((*of, episodes.clone()))
            }
            _ => None,
        };
        let pending = self.tmdb.due.is_some() || self.tmdb.lookup.is_some();
        let nameless = season.is_some()
            && (naming.episodes.as_ref()).is_none_or(|(_, episodes)| episodes.is_empty());
        if (naming.found.is_none() && pending && self.tmdb_auto()) || nameless {
            naming.api_key = self.tmdb_key().to_string();
        }
    }

    /// The files Start would write for the ticked titles; empty off the disc page.
    pub(super) fn planned_files(&self) -> PlannedFiles {
        if self.page != Page::Titles || !self.tmdb_applies() {
            return PlannedFiles::default();
        }
        let ticked = self.tree.ticked_titles();
        if ticked.is_empty() {
            return PlannedFiles::default();
        }
        crate::engine::planned_files(
            self.naming_request(&ticked).as_ref(),
            &self.effective_format(),
            &self.settings.filename_template,
            &self.disc_label,
            &ticked,
        )
    }

    // ── the search window ──

    /// Open the search for the disc's name, searching at once when there is a key.
    pub(super) fn open_tmdb_search(&mut self) -> Vec<Effect> {
        if !self.tmdb_applies() {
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
        let Some(entry) = entry.filter(|_| self.tmdb_applies() && !self.running()) else {
            return vec![Effect::Redraw];
        };
        self.close_tmdb_search();
        // The pick answers any lookup still out.
        (self.tmdb.due, self.tmdb.lookup) = (None, None);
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
            overview: crate::strings::sanitize_display(entry.overview.trim()),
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
