//! `/api/library*` and the Library's frames on the `/events` stream.
//!
//! Listings answer from index/queue snapshots. Mutations persist their state;
//! a Change match saves the identity, then queues its remux.
//! Media scanning and muxing belong to the indexer and worker threads.

use super::queue::{Job, JobState, Untaken};
use super::{Library, dirs, instance};
use crate::server::config::Config;
use crate::server::web::{json_response, percent_decode, read_json_body};
use serde_json::json;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

// Operator edits of the remux queue; adding jobs refuses through `queue_block`.
const QUEUE_EDITS: &[&str] = &[
    "/api/library/queue/remove",
    "/api/library/queue/stop-all",
    "/api/library/queue/clear-queued",
    "/api/library/queue/clear",
    "/api/library/queue/pause",
    "/api/library/queue/resume",
    "/api/library/staged/retry",
    "/api/library/staged/discard",
    "/api/library/debug",
];

fn snapshot(cfg: &Arc<RwLock<Config>>) -> Config {
    cfg.read().unwrap_or_else(|e| e.into_inner()).clone()
}

fn query_param(url: &str, name: &str) -> Option<String> {
    let query = url.split_once('?')?.1;
    query
        .split('&')
        .find_map(|kv| kv.strip_prefix(name)?.strip_prefix('='))
        .map(|v| percent_decode(&v.replace('+', " ")))
}

fn err(request: tiny_http::Request, code: u16, msg: &str) {
    json_response(
        request,
        code,
        &json!({"ok": false, "error": msg}).to_string(),
    );
}

fn targets_of(body: &str) -> Vec<PathBuf> {
    let v: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let mut out: Vec<PathBuf> = v
        .get("targets")
        .and_then(|t| t.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|t| t.as_str())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default();
    if let Some(t) = v.get("target").and_then(|t| t.as_str()) {
        out.push(PathBuf::from(t));
    }
    out
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct MatchRequest {
    source: PathBuf,
    expected_revision: u64,
    media: crate::server::planner::MediaMetadata,
    /// The operator's titles as `/api/library/titles` gave them, in order; absent = automatic.
    #[serde(default)]
    title_pick: Option<Vec<crate::title_identity::TitleIdentity>>,
}

/// Serve a `/api/library*` request; one that is not ours is handed back.
pub fn handle(
    request: tiny_http::Request,
    cfg: &Arc<RwLock<Config>>,
) -> Option<tiny_http::Request> {
    let url = request.url().to_string();
    let path = url.split('?').next().unwrap_or("").to_string();
    let get = *request.method() == tiny_http::Method::Get;
    let post = *request.method() == tiny_http::Method::Post;
    let c = snapshot(cfg);
    let lib = instance(&c);
    let d = dirs(&c);
    // A bulk queue before the first scan would silently queue nothing.
    let not_ready = |lib: &Library| lib.snapshot().dirs.as_ref() != Some(&d);
    let queued = |request, n: usize, eligible: usize| {
        json_response(
            request,
            200,
            &json!({"ok": true, "queued": n, "eligible": eligible}).to_string(),
        )
    };
    // Loading the queue file replaces the queue: a change made before it loads would be lost.
    if post
        && QUEUE_EDITS.contains(&path.as_str())
        && let Some(why) = lib.queue.unreadable()
    {
        err(request, 409, &why);
        return None;
    }
    match (get, post, path.as_str()) {
        (true, _, "/api/library") if query_param(&url, "download").is_some() => {
            download(request, &library_json(&lib, &c));
        }
        (true, _, "/api/library") => json_response(request, 200, &library_json(&lib, &c)),
        (true, _, "/api/library/match") => {
            let source = PathBuf::from(query_param(&url, "source").unwrap_or_default());
            if not_ready(&lib)
                || !lib
                    .listing(&d)
                    .rows
                    .iter()
                    .any(|r| r.iso.as_ref() == Some(&source))
            {
                err(request, 404, "source ISO is not in the current library");
            } else {
                match lib.match_view(&c, &source) {
                    Ok((saved, linked, checked)) => json_response(
                        request,
                        200,
                        &json!({"source": source, "saved": saved, "linked": linked, "unchecked": !checked,
                            "stale": saved.as_ref().is_some_and(|m| !lib.match_is_current(&source, m))}).to_string(),
                    ),
                    Err(error) => err(request, 409, &error.to_string()),
                }
            }
        }
        (true, _, "/api/library/titles") => {
            let source = PathBuf::from(query_param(&url, "source").unwrap_or_default());
            if not_ready(&lib)
                || !lib
                    .listing(&d)
                    .rows
                    .iter()
                    .any(|r| r.iso.as_ref() == Some(&source))
            {
                err(request, 404, "source ISO is not in the current library");
            } else {
                match super::worker::source_titles(&lib, &c, &source) {
                    Ok(body) => json_response(request, 200, &body.to_string()),
                    Err(error) => err(request, 409, &error.to_string()),
                }
            }
        }
        (_, true, "/api/library/match/remux") => {
            let Ok((request, body)) = read_json_body(request) else {
                return None;
            };
            let Ok(change) = serde_json::from_str::<MatchRequest>(&body) else {
                err(request, 400, "invalid confirmed source match request");
                return None;
            };
            match lib.confirm_match_and_queue(
                &c,
                &change.source,
                change.expected_revision,
                change.media,
                change.title_pick.filter(|pick| !pick.is_empty()),
            ) {
                Ok((saved, queued)) => json_response(
                    request,
                    200,
                    &json!({"ok": true, "saved": saved, "queued": queued}).to_string(),
                ),
                Err(error) if error.kind() == std::io::ErrorKind::InvalidInput => {
                    err(request, 400, &error.to_string())
                }
                Err(error) => err(request, 409, &error.to_string()),
            }
        }
        (true, _, "/api/library/raw") => {
            let path = PathBuf::from(query_param(&url, "path").unwrap_or_default());
            if !lib.audits.knows(&path) {
                err(request, 404, "no stored report for that file");
                return None;
            }
            let file = path.clone();
            use crate::server::health;
            match health::bounded(&path, health::CHECK_TIMEOUT, move || {
                super::media::raw(&file)
            }) {
                health::Bounded::Done(Ok(raw)) => {
                    json_response(request, 200, &json!({"sections": raw}).to_string())
                }
                health::Bounded::Done(Err(e)) => err(request, 503, &e.to_string()),
                _ => err(request, 503, "the library folder does not answer"),
            }
        }
        (true, _, "/api/library/console") => json_response(request, 200, &console_json(&lib)),
        (true, _, "/api/library/folders") => {
            json_response(request, 200, &folders_json(&lib, &d).to_string())
        }
        (true, _, "/api/library/log") => {
            let title = query_param(&url, "title").unwrap_or_default();
            if title.is_empty() {
                err(request, 400, "missing title");
                return None;
            }
            let text = log_tail(&lib, &title);
            if query_param(&url, "raw").is_some() {
                text_response(request, &text);
            } else {
                let lines = super::parse_log(&text);
                json_response(
                    request,
                    200,
                    &json!({"title": title, "lines": lines}).to_string(),
                );
            }
        }
        (_, true, "/api/library/rescan") => {
            lib.wake_indexer();
            json_response(request, 200, r#"{"ok":true}"#);
        }
        (_, true, "/api/library/reaudit") => {
            let Ok((request, body)) = read_json_body(request) else {
                return None;
            };
            let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
            let n = if v.get("all").and_then(|a| a.as_bool()) == Some(true) {
                lib.reaudit(None)
            } else {
                let paths: Vec<PathBuf> = v
                    .get("paths")
                    .and_then(|p| p.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|p| p.as_str())
                            .map(PathBuf::from)
                            .collect()
                    })
                    .unwrap_or_default();
                if paths.is_empty() {
                    err(request, 400, "missing paths");
                    return None;
                }
                lib.reaudit(Some(&paths))
            };
            json_response(
                request,
                200,
                &json!({"ok": true, "requeued": n}).to_string(),
            );
        }
        (_, true, "/api/library/queue/add") => {
            let Ok((request, body)) = read_json_body(request) else {
                return None;
            };
            let wanted = targets_of(&body);
            if wanted.is_empty() {
                err(request, 400, "missing target");
                return None;
            }
            if not_ready(&lib) {
                err(
                    request,
                    409,
                    "the library is still being scanned; try again in a moment",
                );
                return None;
            }
            let eligible = wanted.len();
            let wanted: std::collections::HashSet<PathBuf> = wanted.into_iter().collect();
            let pick = |r: &super::RowView| r.target.as_ref().is_some_and(|t| wanted.contains(t));
            let rows = lib.listing(&d).rows;
            let creates = rows.iter().any(|r| pick(r) && r.mkv.is_none());
            if let Some(why) = lib.queue_block(&d, creates) {
                err(request, 409, &why);
                return None;
            }
            match lib.enqueue_checked(&d, pick) {
                Ok(n) => {
                    // The Retry of a remux that kept the old MKV because the new one has loss.
                    if body_flag(&body, "accept_loss") {
                        let isos = rows
                            .iter()
                            .filter(|r| pick(r))
                            .filter_map(|r| r.iso.clone());
                        lib.queue.accept_loss(&isos.collect());
                    }
                    queued(request, n, eligible)
                }
                Err(error) => err(request, 500, &error),
            }
        }
        (_, true, "/api/library/queue/out-of-date") | (_, true, "/api/library/queue/all") => {
            if not_ready(&lib) {
                err(
                    request,
                    409,
                    "the library is still being scanned; try again in a moment",
                );
                return None;
            }
            if let Some(why) = lib.queue_block(&d, true) {
                err(request, 409, &why);
                return None;
            }
            let all = path.ends_with("/all");
            let pick = |r: &super::RowView| all || r.needs_remux;
            let eligible = lib
                .listing(&d)
                .rows
                .iter()
                .filter(|r| r.target.is_some() && r.iso.is_some() && pick(r))
                .count();
            match lib.enqueue_checked(&d, pick) {
                Ok(n) => queued(request, n, eligible),
                Err(error) => err(request, 500, &error),
            }
        }
        (_, true, "/api/library/queue/remove") => {
            let Ok((request, body)) = read_json_body(request) else {
                return None;
            };
            let targets = targets_of(&body);
            if targets.is_empty() {
                err(request, 400, "missing target");
                return None;
            }
            let n = targets
                .iter()
                .map(|t| lib.remove_queued(&d, t))
                .sum::<usize>();
            json_response(request, 200, &json!({"ok": true, "removed": n}).to_string());
        }
        (_, true, "/api/library/staged/retry") | (_, true, "/api/library/staged/discard") => {
            let Ok((request, body)) = read_json_body(request) else {
                return None;
            };
            let Some(target) = targets_of(&body).pop() else {
                err(request, 400, "missing target");
                return None;
            };
            if path.ends_with("/retry") {
                if lib.queue.retry_staged_now(&target) {
                    json_response(request, 200, &json!({"ok": true, "queued": 1}).to_string());
                } else {
                    err(request, 404, "no finished file is waiting for that title");
                }
                return None;
            }
            let stage = crate::server::health::remux_stage_dir();
            match discard_kept(&lib, &target, stage.as_deref(), false) {
                Ok(_) => json_response(request, 200, r#"{"ok":true,"discarded":true}"#),
                Err((code, msg)) => err(request, code, &msg),
            }
        }
        (_, true, "/api/library/staged/clear") => {
            let root = PathBuf::from(&c.staging_dir);
            let (mut discarded, mut failed) = clear_idle_staging(&root);
            if let Some(remux_stage) = crate::server::health::remux_stage_dir()
                && remux_stage != root
            {
                let (gone, kept) = clear_kept_remuxes(&lib, &remux_stage);
                discarded += gone;
                failed += kept;
            }
            // 1.8.3 folders no disc can match again are listed for the operator, never deleted.
            let legacy = crate::server::ripper::staging::unmatchable_legacy_jobs(&root);
            json_response(
                request,
                200,
                &json!({"ok": true, "discarded": discarded, "failed": failed, "legacy": legacy})
                    .to_string(),
            );
        }
        (_, true, "/api/library/queue/stop-all") => {
            let (running, removed) = lib.stop_all();
            let paused = lib.queue.read(|q| q.paused);
            json_response(
                request,
                200,
                &json!({"ok": true, "stopped": running, "removed": removed, "paused": paused})
                    .to_string(),
            );
        }
        (_, true, "/api/library/queue/clear-queued") => {
            let n = lib.queue.clear_queued();
            json_response(request, 200, &json!({"ok": true, "removed": n}).to_string());
        }
        (_, true, "/api/library/queue/clear") => {
            let n = lib.queue.clear_finished();
            json_response(request, 200, &json!({"ok": true, "cleared": n}).to_string());
        }
        (_, true, "/api/library/audit/pause") | (_, true, "/api/library/audit/resume") => {
            lib.audits.set_paused(path.ends_with("/pause"));
            json_response(request, 200, &audit_json(&lib).to_string());
        }
        (_, true, "/api/library/audit/stop-all") => {
            let running = lib.audits.status().running.is_some();
            let removed = lib.audits.stop_all();
            lib.touch_index();
            json_response(
                request,
                200,
                &json!({"ok": true, "stopped": running, "removed": removed}).to_string(),
            );
        }
        (_, true, "/api/library/queue/pause") | (_, true, "/api/library/queue/resume") => {
            lib.queue.set_paused(path.ends_with("/pause"));
            json_response(request, 200, &queue_json(&lib).to_string());
        }
        (_, true, "/api/library/debug") => {
            let Ok((request, body)) = read_json_body(request) else {
                return None;
            };
            let Some(on) = serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v.get("enabled")?.as_bool())
            else {
                err(request, 400, "missing enabled");
                return None;
            };
            lib.queue.set_debug_log(on);
            json_response(request, 200, &queue_json(&lib).to_string());
        }
        _ => return Some(request),
    }
    None
}

// Whether the JSON `body` sets `key` to true.
fn body_flag(body: &str, key: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body)
        .is_ok_and(|v| v.get(key).and_then(|b| b.as_bool()) == Some(true))
}

// Clear staging deletes only what holds nothing undelivered; staging owns the rule.
fn clear_idle_staging(root: &std::path::Path) -> (usize, usize) {
    crate::server::ripper::staging::clear_abandoned_staging(root)
}

// Delete the finished remuxes kept for Library jobs that failed or finished; one still
// queued to be copied in is not abandoned. Returns how many went and how many could not.
fn clear_kept_remuxes(lib: &Library, stage: &std::path::Path) -> (usize, usize) {
    clear_kept_remuxes_with(lib, stage, |_| {})
}

// `clear_kept_remuxes`, calling `picked` with each target between the snapshot and its take.
fn clear_kept_remuxes_with(
    lib: &Library,
    stage: &std::path::Path,
    picked: impl Fn(&std::path::Path),
) -> (usize, usize) {
    let abandoned =
        |j: &&Job| j.staged.is_some() && matches!(j.state, JobState::Failed | JobState::Done);
    let targets: Vec<PathBuf> =
        (lib.queue).read(|q| (q.jobs.iter().filter(abandoned).map(|j| j.target.clone())).collect());
    let (mut discarded, mut failed) = (0, 0);
    for target in targets {
        picked(&target);
        match discard_kept(lib, &target, Some(stage), true) {
            Ok(true) => discarded += 1,
            Ok(false) | Err((404, _)) => {}
            Err((_, msg)) => {
                failed += 1;
                tracing::warn!(target = %target.display(), error = %msg, "kept remux was not cleared");
            }
        }
    }
    (discarded, failed)
}

// Delete the finished file kept for `target`: only a kept pair directly in the staging
// folder, never while its job copies it in. `abandoned`: only one whose job failed or
// finished, checked as it is taken; `Ok(false)` when its job waits to copy it in again.
fn discard_kept(
    lib: &Library,
    target: &std::path::Path,
    stage: Option<&std::path::Path>,
    abandoned: bool,
) -> Result<bool, (u16, String)> {
    let kept = lib.queue.read(|q| {
        (q.jobs.iter().rev())
            .find(|j| j.owns_target(target) && j.staged.is_some())
            .and_then(|j| j.staged.clone())
    });
    let Some(kept) = kept else {
        return Err((404, "no finished file is kept for that title".into()));
    };
    if stage.is_none_or(|d| kept.parent() != Some(d)) {
        return Err((
            409,
            "the kept file is not in the remux staging folder; nothing was deleted".into(),
        ));
    }
    match lib.queue.take_staged(target, abandoned, &kept) {
        Ok(_) => {}
        // A kept remux whose job was deliberately re-queued is no failure however far the
        // copy-in got: waiting, already claimed, or already finished.
        Err(Untaken::Waiting) => return Ok(false),
        Err(Untaken::Copying | Untaken::Gone) if abandoned => return Ok(false),
        Err(Untaken::Gone) => {
            return Err((409, "the kept file changed; reload and try again".into()));
        }
        Err(Untaken::Copying) => {
            return Err((409, "it is being copied in right now; stop it first".into()));
        }
    }
    super::deliver::discard(&kept).map(|()| true).map_err(|e| {
        tracing::warn!(path = %kept.display(), error = %e, "kept remux could not be discarded");
        (500, format!("could not delete {}: {e}", kept.display()))
    })
}

// The listing as a file: `freemkv-library-<date>.json`, saved, not shown.
fn download(request: tiny_http::Request, body: &str) {
    let disposition = format!(
        "attachment; filename=\"freemkv-library-{}.json\"",
        crate::server::util::format_date()
    );
    let response = tiny_http::Response::from_string(body)
        .with_header(
            tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                .expect("static header"),
        )
        .with_header(
            tiny_http::Header::from_bytes(&b"Content-Disposition"[..], disposition.as_bytes())
                .expect("ascii header"),
        )
        .with_header(
            tiny_http::Header::from_bytes(&b"Cache-Control"[..], &b"no-store"[..])
                .expect("static header"),
        );
    let _ = request.respond(response);
}

fn text_response(request: tiny_http::Request, body: &str) {
    let response = tiny_http::Response::from_string(body)
        .with_header(
            tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"text/plain; charset=utf-8"[..])
                .expect("static header"),
        )
        .with_header(
            tiny_http::Header::from_bytes(&b"Cache-Control"[..], &b"no-store"[..])
                .expect("static header"),
        );
    let _ = request.respond(response);
}

fn queue_json(lib: &Library) -> serde_json::Value {
    lib.queue.read(|q| {
        json!({
            "paused": q.paused,
            "debug_log": q.debug_log,
            "queued": q.count(JobState::Queued),
            "running": q.running(),
            "done": q.count(JobState::Done),
            "failed": q.count(JobState::Failed),
            "jobs": q.jobs,
        })
    })
}

fn audit_json(lib: &Library) -> serde_json::Value {
    json!(lib.audits.status())
}

// The folders a remux uses, each with its last check, and why the queue waits (if it does).
fn folders_json(lib: &Library, d: &super::Dirs) -> serde_json::Value {
    json!({
        "folders": super::folder_views(d),
        "hold": lib.hold(),
    })
}

/// The body of `GET /api/library`. Reads memory only.
pub fn library_json(lib: &Library, cfg: &Config) -> String {
    let d = dirs(cfg);
    let listing = lib.listing(&d);
    let (major, minor, patch) = super::probe::running_version();
    json!({
        "version": format!("{major}.{minor}.{patch}"),
        "version_label": crate::server::VERSION_LABEL,
        "library_dir": d.library,
        "iso_dir": d.isos,
        "iso_subfolders": d.iso_subfolders,
        "incomplete": listing.incomplete,
        "scanning": listing.scanning,
        "indexing": lib.indexing(),
        "scanned_at": listing.scanned_at,
        "scan_ms": listing.scan_ms,
        "probing": listing.probing,
        "auditing": listing.auditing,
        "index_generation": lib.index_generation(),
        "rows": listing.rows,
        "queue": queue_json(lib),
        "live": lib.running(),
        "audits": audit_json(lib),
        "deep_audit": lib.deep_enabled(),
        "folders": super::folder_views(&d),
        "hold": lib.hold(),
    })
    .to_string()
}

fn console_json(lib: &Library) -> String {
    let (job, title, lines) = lib.console_job();
    json!({
        "job": job,
        "title": title,
        "running": lib.running(),
        "lines": lines,
        "queue": queue_json(lib),
    })
    .to_string()
}

// The last 256 KiB of a title's log.
fn log_tail(lib: &Library, title: &str) -> String {
    use std::io::{Read as _, Seek as _};
    const TAIL: u64 = 256 << 10;
    let Ok(mut f) = std::fs::File::open(lib.log_path(title)) else {
        return String::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let _ = f.seek(std::io::SeekFrom::Start(len.saturating_sub(TAIL)));
    let mut buf = Vec::new();
    let _ = f.take(TAIL).read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf).into_owned();
    if len > TAIL {
        text.split_once('\n')
            .map_or(text.clone(), |(_, rest)| rest.to_string())
    } else {
        text
    }
}

/// What an `/events` client has already been sent.
#[derive(Default)]
pub struct SseCursor {
    generation: (u64, u64, u64, u64, u64, u64),
    seq: u64,
    started: bool,
}

/// A `library` event for the SSE stream when anything moved since `cursor`.
/// Named, so a page that only listens for the rip state never sees it.
/// `dirs` names the folders whose health the frame carries.
pub fn sse_frame(cursor: &mut SseCursor, dirs: Option<&super::Dirs>) -> Option<String> {
    let lib = super::get()?;
    if !cursor.started {
        // A new client fetches the console once; the stream only adds to it.
        cursor.started = true;
        cursor.seq = lib.last_seq();
    }
    let (q, live) = lib.generation();
    let generation = (
        q,
        live,
        lib.index_generation(),
        lib.audits.generation(),
        lib.audits.progress_generation(),
        crate::server::health::generation(),
    );
    if generation == cursor.generation {
        return None;
    }
    cursor.generation = generation;
    let lines = lib.console_since(cursor.seq);
    if let Some(last) = lines.last() {
        cursor.seq = last.seq;
    }
    let (paused, queued) = (lib.queue).read(|q| (q.paused, q.count(JobState::Queued)));
    let body = json!({
        "queue_generation": q,
        "index_generation": generation.2,
        "audit_generation": generation.3,
        "audits": audit_json(&lib),
        "indexing": lib.indexing(),
        "running": lib.running(),
        "job_title": lib.job_title(),
        "paused": paused,
        "queued": queued,
        "lines": lines,
        "hold": lib.hold(),
        "folders": dirs.map(super::folder_views),
    });
    Some(format!("event: library\ndata: {body}\n\n"))
}

#[cfg(test)]
#[path = "api_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "api_cov_tests.rs"]
mod cov_tests;

#[cfg(test)]
#[path = "api_cov2_tests.rs"]
mod cov2_tests;
