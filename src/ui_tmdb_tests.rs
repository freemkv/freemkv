use super::super::tests::{opened, samurai};
use super::*;
use crate::ui::{App, Effect};

fn entry(title: &str, year: u16, kind: MediaKind, id: u64) -> TmdbResult {
    TmdbResult {
        title: title.into(),
        year,
        poster_url: format!("https://image.tmdb.org/t/p/w300/{id}.jpg"),
        overview: format!("About {title}."),
        media_type: kind,
        tmdb_id: id,
    }
}

// The start of a PNG of that size, up to its header; `tag` tells two apart.
fn png(width: u32, height: u32, tag: u8) -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    png.extend(width.to_be_bytes());
    png.extend(height.to_be_bytes());
    png.push(tag);
    png
}

// A TMDB with two entries: the film "Heat" and the series "Samurai Champloo".
fn tmdb(key: &str, ask: &Ask) -> Asked {
    if key != "KEY" {
        return Err(Problem::BadKey);
    }
    let film = entry("Heat", 1995, MediaKind::Movie, 1);
    let show = entry("Samurai Champloo", 2004, MediaKind::Tv, 1);
    Ok(match ask {
        Ask::Match(q) if q == "HEAT" || q == "Heat (1995)" => Answer::Match(Some(film)),
        Ask::Match(q) if q.starts_with("SAMURAI") => Answer::Match(Some(show)),
        Ask::Match(_) => Answer::Match(None),
        Ask::Search(q) if q == "nothing" => Answer::Search(Vec::new()),
        Ask::Search(_) => Answer::Search(vec![film, show]),
        Ask::Season(1, 1) => Answer::Season(vec![Episode {
            number: 1,
            name: "Tempestuous Temperaments".into(),
            runtime_min: 23,
        }]),
        Ask::Season(..) => Answer::Season(Vec::new()),
        Ask::Poster(e) => Answer::Poster(Some(png(154, 231, u8::from(e.media_type.is_tv())))),
        Ask::Key => Answer::KeyAccepted,
    })
}

// Tick until every TMDB answer is in.
fn settle(app: &mut App) {
    let until = Instant::now() + Duration::from_secs(10);
    while app.tmdb.busy() {
        assert!(Instant::now() < until, "TMDB never answered");
        app.tick();
        std::thread::sleep(Duration::from_millis(2));
    }
}

// The disc `label` opened with a working key, its match settled.
fn matched(label: &str) -> App {
    let mut app = keyed(label, "KEY");
    settle(&mut app);
    app
}

fn keyed(label: &str, key: &str) -> App {
    let mut app = opened(samurai(label));
    app.tmdb.ask = tmdb;
    app.settings.tmdb_api_key = key.into();
    app.tmdb_opened();
    app
}

fn details(app: &App) -> crate::ui::DetailsView {
    app.view().details.expect("details row")
}

#[test]
fn opening_a_disc_matches_it_and_names_its_file() {
    let mut app = keyed("HEAT", " KEY ");
    assert_eq!(details(&app).tmdb, "Searching TMDB…");
    settle(&mut app);
    let d = details(&app);
    assert_eq!(d.tmdb, "Matched on TMDB: Heat (1995) · Movie");
    assert_eq!(d.poster, Some(Arc::new(png(154, 231, 0))));
    assert_eq!(d.saves_as, "Saves as Heat_t1.mkv");
    assert_eq!((d.name.as_str(), d.year.as_str()), ("HEAT", ""));
    assert!(app.log.iter().any(|l| l.text == d.tmdb), "logged");
    // Start takes the match as it stands: no key, so no second lookup.
    let naming = app.naming_request(&[0]).expect("named");
    assert_eq!(naming.found.map(|f| f.tmdb_id), Some(1));
    assert!(naming.api_key.is_empty());
}

#[test]
fn without_a_key_or_with_matching_off_nothing_is_asked() {
    let app = keyed("HEAT", "");
    assert!(!app.tmdb.busy());
    assert_eq!(details(&app).tmdb, "");
    assert_eq!(details(&app).saves_as, "Saves as HEAT_t1.mkv");
    let mut app = opened(samurai("HEAT"));
    app.tmdb.ask = tmdb;
    app.settings.tmdb_api_key = "KEY".into();
    app.settings.tmdb_auto = false;
    app.tmdb_opened();
    app.set_detail(DetailField::Name, "Heat 2");
    assert!(!app.tmdb.busy());
    assert_eq!(details(&app).tmdb, "");
    assert!(app.naming_request(&[0]).unwrap().api_key.is_empty());
}

// TMDB calling a disc a series names it; which titles are ticked stays the disc's own say.
#[test]
fn an_automatic_match_never_changes_the_ticks() {
    let app = matched("SAMURAI_CHAMPLOO_VOL1");
    assert_eq!(app.tree.ticked_titles(), vec![0]);
    let d = details(&app);
    assert_eq!(
        d.tmdb,
        "Matched on TMDB: Samurai Champloo (2004) · TV series"
    );
    assert!(d.numbering, "Season and Disc are on offer");
    assert_eq!(d.kind_index, 0, "Kind stays Auto");
}

#[test]
fn a_series_shows_its_episode_names_on_the_ticked_titles() {
    let mut app = matched("SAMURAI_CHAMPLOO_S1");
    assert_eq!(app.tree.ticked_titles(), vec![1, 3, 0, 2]);
    let v = app.view();
    let d = v.details.unwrap();
    assert_eq!(
        d.saves_as,
        "Saves as Samurai Champloo S01E01 - Tempestuous Temperaments.mkv and 3 more"
    );
    assert_eq!(d.files.lines().count(), 4);
    let note = |title: usize| {
        let at = app.tree.arena.iter().position(|n| n.title_idx == title);
        v.title_notes[&at.unwrap()].clone()
    };
    assert!(note(1).starts_with("S01E01 · Tempestuous Temperaments"));
    assert!(note(3).starts_with("S01E02"), "{}", note(3));
    // Another season is fetched, and Start asks once more for one TMDB gave no names for.
    app.set_detail(DetailField::Season, "2");
    settle(&mut app);
    assert_eq!(app.tmdb.episodes.as_ref().map(|e| e.1), Some(2));
    let naming = app.naming_request(&[1, 3, 0, 2]).unwrap();
    assert_eq!(naming.api_key, "KEY");
}

#[test]
fn an_edited_name_is_looked_up_once_typing_pauses() {
    let mut app = matched("DISC_1");
    assert_eq!(
        details(&app).tmdb,
        "No sure match on TMDB. Search to pick one."
    );
    let fx = app.set_detail(DetailField::Name, "Heat");
    assert!(fx.contains(&Effect::StartTicking));
    app.set_detail(DetailField::Year, "1995");
    assert!(app.tmdb.lookup.is_none(), "typing has not paused");
    // Start does not wait: the rip asks for itself.
    assert_eq!(app.naming_request(&[0]).unwrap().api_key, "KEY");
    settle(&mut app);
    assert_eq!(details(&app).tmdb, "Matched on TMDB: Heat (1995) · Movie");
    // The match goes with the name it was for, and comes back with it.
    app.set_detail(DetailField::Name, "Heat 2");
    assert!(app.tmdb_entry().is_none());
    app.set_detail(DetailField::Name, "Heat");
    assert!(app.tmdb_entry().is_some() && !app.tmdb.busy());
    // A Kind the operator chose rules out an entry of the other kind.
    app.set_detail_kind(2);
    assert!(app.tmdb_entry().is_none());
}

#[test]
fn a_result_picked_from_the_search_sets_name_year_and_kind() {
    let mut app = matched("SAMURAI_CHAMPLOO_VOL1");
    let fx = app.dispatch(crate::ui::Cmd::SearchTmdb);
    assert!(fx.contains(&Effect::ShowTmdbSearch));
    assert_eq!(
        app.view().search.unwrap().query,
        tmdb::clean_title("SAMURAI_CHAMPLOO_VOL1")
    );
    settle(&mut app);
    let search = app.view().search.unwrap();
    assert_eq!(search.note, "");
    assert_eq!(search.results.len(), 2);
    assert_eq!(
        search.results[1].heading,
        "Samurai Champloo (2004) · TV series"
    );
    assert_eq!(search.results[1].overview, "About Samurai Champloo.");
    // The film and the series share TMDB's number 1 and still have their own posters.
    assert_eq!(search.results[0].poster, Some(Arc::new(png(154, 231, 0))));
    assert_eq!(search.results[1].poster, Some(Arc::new(png(154, 231, 1))));
    app.pick_tmdb(1);
    assert!(app.view().search.is_none(), "the window is done");
    let d = details(&app);
    assert_eq!(
        (d.name.as_str(), d.year.as_str(), d.kind_index),
        ("Samurai Champloo", "2004", 2)
    );
    assert_eq!(app.tree.ticked_titles(), vec![1, 3, 0, 2], "Kind re-ticks");
    assert!(d.tmdb.starts_with("Matched on TMDB: Samurai Champloo"));
    // Another name drops the pick.
    app.set_detail(DetailField::Name, "Something Else");
    assert!(app.tmdb_entry().is_none());
}

#[test]
fn a_search_says_why_it_shows_nothing() {
    let note = |app: &App| app.view().search.unwrap().note;
    let mut app = keyed("DISC_1", "");
    app.dispatch(crate::ui::Cmd::SearchTmdb);
    assert!(note(&app).contains("Add a TMDB API key"), "{}", note(&app));
    let mut app = matched("DISC_1");
    app.dispatch(crate::ui::Cmd::SearchTmdb);
    app.search_tmdb("nothing");
    settle(&mut app);
    assert!(note(&app).contains("Nothing found"), "{}", note(&app));
    app.settings.tmdb_api_key = "WRONG".into();
    app.search_tmdb("heat");
    settle(&mut app);
    assert!(note(&app).contains("rejected the API key"));
    app.close_tmdb_search();
    assert!(
        app.search_tmdb("heat").is_empty(),
        "a closed window is done"
    );
}

#[test]
fn a_failed_lookup_says_so_on_the_page_and_in_the_log() {
    let mut app = keyed("HEAT", "WRONG");
    settle(&mut app);
    let line = details(&app).tmdb;
    assert!(line.contains("rejected the API key"), "{line}");
    assert!(app.log.iter().any(|l| l.text == line));
    // A corrected key looks the disc up again; closing forgets it.
    let prior = app.settings.clone();
    app.settings.tmdb_api_key = "KEY".into();
    app.tmdb_settings_changed(&prior);
    settle(&mut app);
    assert!(app.tmdb_entry().is_some());
    app.dispatch(crate::ui::Cmd::Close);
    assert!(app.tmdb.looked_up.is_none());
}

#[test]
fn the_settings_test_reports_the_live_key() {
    let mut app = App::new();
    app.tmdb.ask = tmdb;
    for (key, want) in [
        ("KEY", "accepted the API key"),
        ("WRONG", "rejected the API key"),
        (" ", "No TMDB API key set"),
    ] {
        app.dispatch(crate::ui::Cmd::TestTmdb(key.into()));
        settle(&mut app);
        let verdict = app.tmdb_key_verdict().expect("a verdict");
        assert!(verdict.contains(want), "{key:?}: {verdict}");
    }
}

// [`tmdb`] for a key whose season requests are refused as too many.
fn busy_for_seasons(key: &str, ask: &Ask) -> Asked {
    match ask {
        Ask::Season(..) if key == "LIMITED" => Err(Problem::Busy),
        ask => tmdb("KEY", ask),
    }
}

fn commit_key(app: &mut App, key: &str) {
    let prior = app.settings.clone();
    app.settings.tmdb_api_key = key.into();
    app.tmdb_settings_changed(&prior);
}

// A season TMDB would not serve is no season without episodes: the page and the log say why
// the names are missing, and a new key asks for them again at once.
#[test]
fn a_failed_season_request_is_said_and_asked_again_with_a_new_key() {
    let mut app = keyed("SAMURAI_CHAMPLOO_S1", "KEY");
    app.tmdb.ask = busy_for_seasons;
    app.settings.tmdb_api_key = "LIMITED".into();
    app.tmdb_opened();
    settle(&mut app);
    let d = details(&app);
    assert!(d.tmdb.starts_with("Matched on TMDB: Samurai"), "{}", d.tmdb);
    assert!(d.tmdb.contains("too many requests"), "{}", d.tmdb);
    assert!(app.log.iter().any(|l| l.text.contains("too many requests")));
    assert!(
        d.saves_as
            .starts_with("Saves as Samurai Champloo S01E01.mkv")
    );
    commit_key(&mut app, "KEY");
    settle(&mut app);
    let d = details(&app);
    assert!(d.saves_as.contains("Tempestuous"), "{}", d.saves_as);
    assert!(!d.tmdb.contains("too many requests"), "{}", d.tmdb);
}

// A disc matched as a series whose season request was refused as one too many.
fn without_its_season() -> App {
    let mut app = keyed("SAMURAI_CHAMPLOO_S1", "KEY");
    app.tmdb.ask = busy_for_seasons;
    app.settings.tmdb_api_key = "LIMITED".into();
    app.tmdb_opened();
    settle(&mut app);
    app
}

// The season of a disc may not be on TMDB: that is an answer, not an outage to retry.
#[test]
fn a_season_tmdb_does_not_list_has_no_names() {
    let of = |problem| season_answer(Vec::new(), problem);
    for problem in [None, Some(Problem::Http(404))] {
        assert!(matches!(of(problem), Ok(Answer::Season(none)) if none.is_empty()));
    }
    for problem in [Problem::Http(500), Problem::Busy, Problem::Offline] {
        assert_eq!(of(Some(problem)).err(), Some(problem));
    }
}

// A failure whose retry was overtaken is not the last word on a season: a new lookup that
// ends at the same series, or a Kind that rules it out for a while, asks for it again.
#[test]
fn a_failed_season_is_asked_again_once_tmdb_answers() {
    let mut app = without_its_season();
    app.settings.tmdb_api_key = "KEY".into();
    app.set_detail(DetailField::Name, "SAMURAI CHAMPLOO");
    settle(&mut app);
    let d = details(&app);
    assert!(d.saves_as.contains("Tempestuous"), "{}", d.saves_as);

    let mut app = without_its_season();
    app.set_detail_kind(1);
    app.tmdb.retry_at = Some(Instant::now());
    app.tick();
    app.settings.tmdb_api_key = "KEY".into();
    app.set_detail_kind(0);
    settle(&mut app);
    let d = details(&app);
    assert!(d.saves_as.contains("Tempestuous"), "{}", d.saves_as);
}

// The answer to a season request made with the key before the last one is not waited for.
#[test]
fn a_season_answer_for_the_old_key_is_dropped() {
    let mut app = matched("SAMURAI_CHAMPLOO_S1");
    let (tx, rx) = std::sync::mpsc::channel();
    app.tmdb.episodes = None;
    app.tmdb.season = Some((1, 1, rx));
    app.settings.tmdb_api_key = "OLD".into();
    commit_key(&mut app, "KEY");
    let _ = tx.send(Err(Problem::BadKey));
    settle(&mut app);
    let d = details(&app);
    assert!(d.saves_as.contains("Tempestuous"), "{}", d.saves_as);
}

// TMDB text anyone can edit: controls (NUL would end a GTK string), reordering and invisible
// characters.
const HOSTILE: &str = "He\u{202e}a\u{200b}t\0\u{7}";

fn hostile(_: &str, ask: &Ask) -> Asked {
    let mut show = entry(HOSTILE, 1995, MediaKind::Tv, 5);
    show.overview = HOSTILE.into();
    Ok(match ask {
        Ask::Match(_) => Answer::Match(Some(show)),
        Ask::Search(_) => Answer::Search(vec![show]),
        Ask::Season(..) => Answer::Season(vec![Episode {
            number: 1,
            name: HOSTILE.into(),
            runtime_min: 0,
        }]),
        _ => Answer::Poster(None),
    })
}

#[test]
fn text_from_tmdb_is_cleaned_before_it_reaches_a_box_or_a_file_name() {
    let mut app = keyed("HEAT_S1", "KEY");
    app.tmdb.ask = hostile;
    app.tmdb_opened();
    settle(&mut app);
    let file = "Saves as Heat S01E01 - Heat.mkv";
    let d = details(&app);
    assert!(d.saves_as.starts_with(file), "{:?}", d.saves_as);
    let naming = app.naming_request(&app.tree.ticked_titles()).unwrap();
    assert_eq!(naming.found.map(|f| f.title).as_deref(), Some("Heat"));
    app.dispatch(crate::ui::Cmd::SearchTmdb);
    settle(&mut app);
    assert_eq!(app.view().search.unwrap().results[0].overview, "Heat");
    app.pick_tmdb(0);
    settle(&mut app);
    assert_eq!(details(&app).name, "Heat");
    assert!(details(&app).saves_as.starts_with(file));
}

fn offline(_: &str, _: &Ask) -> Asked {
    Err(Problem::Offline)
}

// A lookup that failed is no answer: the rip asks for itself.
#[test]
fn start_asks_again_after_a_failed_lookup() {
    let mut app = keyed("HEAT", "KEY");
    app.tmdb.ask = offline;
    app.tmdb_opened();
    settle(&mut app);
    let key = app.naming_request(&[0]).map(|naming| naming.api_key);
    assert_eq!(key.as_deref(), Some("KEY"));
    // An answer, even "nothing sure", is not asked for twice.
    let app = matched("DISC_1");
    assert!(app.naming_request(&[0]).is_none());
}

// The network is back: an edit that ends at the name that failed looks it up again.
#[test]
fn an_edit_back_to_the_name_that_failed_looks_it_up_again() {
    let mut app = keyed("HEAT", "KEY");
    app.tmdb.ask = offline;
    app.tmdb_opened();
    settle(&mut app);
    app.tmdb.ask = tmdb;
    app.set_detail(DetailField::Name, "HEATX");
    app.set_detail(DetailField::Name, "HEAT");
    let until = Instant::now() + Duration::from_secs(5);
    while app.tmdb_entry().is_none() {
        assert!(Instant::now() < until, "never asked again");
        app.tick();
        std::thread::sleep(Duration::from_millis(5));
    }
}

// TMDB was sure, only of the other kind: say what it found.
#[test]
fn a_match_of_the_other_kind_is_named_not_denied() {
    let mut app = matched("SAMURAI_CHAMPLOO_VOL1");
    app.set_detail_kind(1);
    assert!(app.tmdb_entry().is_none(), "it names nothing");
    let line = details(&app).tmdb;
    assert!(
        line.contains("Samurai Champloo (2004) · TV series"),
        "{line}"
    );
    assert!(!line.contains("Matched on TMDB"), "{line}");
}

// What TMDB failed to answer is asked again by itself, each time after twice as long, up to
// a limit; a rejected key is not. The log says it once.
#[test]
fn a_failed_request_is_retried_with_growing_pauses() {
    let mut app = keyed("HEAT", "KEY");
    app.tmdb.ask = offline;
    app.tmdb_opened();
    settle(&mut app);
    for doublings in 0..RETRY_DOUBLINGS + 2 {
        let pause = app.tmdb.retry_at.expect("another try") - Instant::now();
        let most = RETRY_PAUSE * 2u32.pow(doublings.min(RETRY_DOUBLINGS));
        assert!(pause <= most && pause > most / 2, "{pause:?} of {most:?}");
        assert!(!app.tick().contains(&Effect::StopTicking), "the timer runs");
        app.tmdb.retry_at = Some(Instant::now());
        app.tick();
        settle(&mut app);
        assert_eq!(app.tmdb.failures, doublings + 2, "asked again");
    }
    let line = details(&app).tmdb;
    assert_eq!(app.log.iter().filter(|l| l.text == line).count(), 1);
    app.tmdb.ask = tmdb;
    app.tmdb.retry_at = Some(Instant::now());
    app.tick();
    settle(&mut app);
    assert!(app.tmdb_entry().is_some());
    assert!(app.tmdb.retry_at.is_none() && app.tmdb.failures == 0);

    let mut app = keyed("HEAT", "WRONG");
    settle(&mut app);
    assert!(app.tmdb.retry_at.is_none(), "a rejected key waits");
}

// "Too many requests": typing must not bring the next one forward.
#[test]
fn editing_does_not_hurry_a_busy_tmdb() {
    let mut app = keyed("SAMURAI_CHAMPLOO_S1", "KEY");
    app.tmdb.ask = busy_for_seasons;
    app.settings.tmdb_api_key = "LIMITED".into();
    app.tmdb_opened();
    settle(&mut app);
    let at = app.tmdb.retry_at.expect("another try");
    app.set_detail(DetailField::FirstEpisode, "3");
    assert_eq!(app.tmdb.retry_at, Some(at));
    assert!(app.tmdb.season.is_none());
    app.settings.tmdb_api_key = "KEY".into();
    app.tmdb.retry_at = Some(Instant::now());
    app.tick();
    settle(&mut app);
    assert!(app.tmdb.season_failed.is_none() && app.tmdb.episodes.is_some());
}

// The answer to a season request for the name before an edit says nothing about the new name:
// the retry its failed lookup waits for stays, whether that answer is names or a failure.
#[test]
fn a_late_season_answer_leaves_the_new_names_retry_alone() {
    for late in [Ok(Answer::Season(Vec::new())), Err(Problem::BadKey)] {
        let mut app = matched("SAMURAI_CHAMPLOO_S1");
        let (tx, rx) = std::sync::mpsc::channel();
        (app.tmdb.episodes, app.tmdb.season) = (None, Some((1, 1, rx)));
        app.tmdb.ask = offline;
        app.set_detail(DetailField::Name, "HEATX");
        app.tmdb.due = Some(Instant::now());
        let until = Instant::now() + Duration::from_secs(10);
        while app.tmdb.retry_at.is_none() {
            assert!(Instant::now() < until, "the lookup never failed");
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        let at = app.tmdb.retry_at;
        tx.send(late).unwrap();
        app.tick();
        assert!(app.tmdb.season.is_none(), "answered");
        assert_eq!((app.tmdb.retry_at, app.tmdb.failures), (at, 1));
        assert!(details(&app).tmdb.contains("Could not reach TMDB"));
    }
}

// The film "Fargo", and the series of that name in the search.
fn fargo(_: &str, ask: &Ask) -> Asked {
    Ok(match ask {
        Ask::Match(_) => Answer::Match(Some(entry("Fargo", 1996, MediaKind::Movie, 1))),
        Ask::Search(_) => Answer::Search(vec![entry("Fargo", 2014, MediaKind::Tv, 2)]),
        Ask::Season(..) => Answer::Season(Vec::new()),
        _ => Answer::Poster(None),
    })
}

// TMDB has no year for it, so a typed one cannot contradict the pick.
#[test]
fn a_year_typed_for_a_pick_without_one_keeps_it() {
    let mut app = keyed("DISC_1", "");
    (app.details.name, app.details.year) = ("Lost Reel".into(), "1999".into());
    app.tmdb.picked = Some(entry("Lost Reel", 0, MediaKind::Movie, 7));
    assert!(app.tmdb_entry().is_some());
}

// A pick the Kind rules out does not stand in the way of the sure match of the right kind.
#[test]
fn a_pick_of_the_other_kind_gives_way_to_the_match() {
    let mut app = keyed("DISC_1", "KEY");
    app.tmdb.ask = fargo;
    app.tmdb_opened();
    settle(&mut app);
    app.dispatch(crate::ui::Cmd::SearchTmdb);
    app.search_tmdb("Fargo");
    settle(&mut app);
    app.pick_tmdb(0);
    app.set_detail_kind(1);
    app.set_detail(DetailField::Year, "");
    settle(&mut app);
    assert_eq!(app.tmdb_entry().map(|e| e.year), Some(1996));
    let line = details(&app).tmdb;
    assert_eq!(line, "Matched on TMDB: Fargo (1996) · Movie");
    // Back to the series, the pick is what names the disc again.
    app.set_detail_kind(2);
    assert_eq!(app.tmdb_entry().map(|e| e.year), Some(2014));
}

fn huge_poster(_: &str, ask: &Ask) -> Asked {
    match ask {
        Ask::Poster(_) => Ok(Answer::Poster(Some(png(16_000, 16_000, 0)))),
        ask => tmdb("KEY", ask),
    }
}

// A small file can hold a picture of a gigabyte: no window is given one to decode.
#[test]
fn a_poster_of_a_monstrous_size_is_not_shown() {
    let mut app = keyed("HEAT", "KEY");
    app.tmdb.ask = huge_poster;
    app.tmdb_opened();
    settle(&mut app);
    let d = details(&app);
    assert_eq!(d.tmdb, "Matched on TMDB: Heat (1995) · Movie");
    assert_eq!(d.poster, None);
}

// The picture's size is read from the file's own header, past whatever comes before it; one
// whose size cannot be read is not decoded either.
#[test]
fn a_posters_size_is_read_from_its_header() {
    // SOI, an APP0 and a DHT segment, a fill byte, then a frame header `sof` of that size.
    let jpeg = |sof: u8, width: u16, height: u16| {
        let mut file = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 1, 2, 0xFF, 0xC4, 0, 3, 9];
        file.extend([0xFF, 0xFF, sof, 0, 11, 8]);
        file.extend(height.to_be_bytes());
        file.extend(width.to_be_bytes());
        file
    };
    for sof in [0xC0, 0xC2] {
        assert_eq!(jpeg_size(&jpeg(sof, 154, 231)), Some((154, 231)));
        assert!(poster_fits(&jpeg(sof, 2000, 3000)));
        assert!(!poster_fits(&jpeg(sof, 2001, 3000)));
        assert!(!poster_fits(&jpeg(sof, 2000, 3001)));
        assert!(!poster_fits(&jpeg(sof, 154, 0)));
    }
    assert!(poster_fits(&png(2000, 3000, 0)) && !poster_fits(&png(2000, 3001, 0)));
    let whole = jpeg(0xC0, 154, 231);
    for cut in 0..whole.len() {
        assert!(!poster_fits(&whole[..cut]), "{cut}");
    }
    // Picture data before any frame header, a segment that ends nowhere, and other files.
    let scan: &[u8] = &[
        0xFF, 0xD8, 0xFF, 0xDA, 0, 2, 0xFF, 0xC0, 0, 11, 8, 0, 9, 0, 9,
    ];
    let endless: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0xFF, 0xFF, 0];
    for file in [scan, endless, b"GIF89a", b"\x89PNG\r\n\x1a\n"] {
        assert!(!poster_fits(file), "{file:?}");
    }
}
