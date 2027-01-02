/// Bytes per disc sector, `u64`-typed for autorip's sector↔byte arithmetic
/// (predominantly `u64`) so call sites need no per-site cast. Re-exports
/// libfreemkv's single source of truth — not a re-declared literal.
pub const SECTOR_BYTES: u64 = libfreemkv::consts::SECTOR_BYTES_U64;

/// Bytes per mebibyte (2^20), `f64` for human-readable MB/s and MB display
/// math. Single source so the two prior spellings (`1_048_576.0` and
/// `1024.0 * 1024.0`) can't drift.
pub const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;

/// Bytes per gibibyte (2^30), `f64` for human-readable GB display math.
pub const BYTES_PER_GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// Milliseconds per second, `f64` for the lost-video time math that converts
/// between the millisecond-resolution damage accounting and second-resolution
/// display/threshold values.
pub const MILLIS_PER_SEC: f64 = 1000.0;

/// Current epoch seconds.
pub fn epoch_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Nanoseconds since the epoch, for an id no other call gets.
pub(crate) fn epoch_nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

/// `m`'s guard. A panic under an earlier guard does not take the value from later readers.
pub(crate) fn locked<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Howard Hinnant's civil-from-days. Returns (year, month, day) UTC.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

/// Format the current UTC date as YYYY-MM-DD.
pub fn format_date() -> String {
    date_at(epoch_secs())
}

fn date_at(secs: u64) -> String {
    let (y, m, d) = civil_from_days((secs / 86400) as i64);
    format!("{:04}-{:02}-{:02}", y, m, d)
}

/// Format current UTC time as ISO-8601 (YYYY-MM-DDTHH:MM:SSZ).
pub fn format_iso_datetime() -> String {
    iso_datetime_at(epoch_secs())
}

pub(crate) fn iso_datetime_at(secs: u64) -> String {
    let (y, mo, d) = civil_from_days((secs / 86400) as i64);
    let day = (secs % 86400) as u32;
    let h = day / 3600;
    let mi = (day % 3600) / 60;
    let s = day % 60;
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// Filesystem-safe ISO timestamp: YYYY-MM-DDTHH-MM-SSZ (colons replaced).
/// Used for rip-archive filenames so they sort correctly and are portable.
pub fn format_iso_datetime_filename() -> String {
    format_iso_datetime().replace(':', "-")
}

// ─── Filename / display helpers — consolidated here as the source of truth.

// Fallback path segment when sanitization yields nothing usable: a constant,
// filesystem-trivial, non-traversing segment callers always receive.
const SAFE_FALLBACK: &str = "untitled";

// Longest path segment the sanitizers return. Filesystems cap a name at 255 bytes; the
// callers append `_N`, `.iso`/`.mkv` and marker suffixes, so a disc-supplied 300-character
// title must not reach the limit. Sanitized segments are ASCII, so chars are bytes.
const MAX_SEGMENT_LEN: usize = 200;

fn ensure_safe_segment(s: String) -> String {
    // Strip leading dots (hidden-file / "." / ".." defense).
    let stripped = s.trim_start_matches('.');
    let stripped = &stripped[..stripped.len().min(MAX_SEGMENT_LEN)];
    // Reject empty or all-dots results (e.g. "", ".", "..", "...").
    if stripped.is_empty() || stripped.chars().all(|c| c == '.') {
        return SAFE_FALLBACK.to_string();
    }
    stripped.to_string()
}

/// Sanitize a name for use as a filesystem path segment with **no spaces**.
/// Used for staging directories and file basenames where snake_case is
/// preferred (so logs and shell commands don't need quoting).
///
/// Keeps `[A-Za-z0-9 \-_.]`, drops everything else, then collapses spaces
/// to underscores. The result can never be empty, `.`, `..`, or all-dots —
/// those collapse to a safe fallback (see `ensure_safe_segment`).
pub fn sanitize_path_compact(name: &str) -> String {
    let filtered = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == ' ' || *c == '-' || *c == '_' || *c == '.')
        .collect::<String>()
        .trim()
        .replace(' ', "_");
    ensure_safe_segment(filtered)
}

/// A delivered file's modification time, pinned explicitly before its writer
/// closes: `t` rounded down to an even whole second, exact on every filesystem
/// (FAT included). SMB servers keep an explicitly set time across the deferred
/// close and rename, which journaled delivery identities depend on.
pub fn pinned_mtime(t: std::time::SystemTime) -> std::time::SystemTime {
    match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(since) => std::time::UNIX_EPOCH + std::time::Duration::from_secs(since.as_secs() & !1),
        Err(_) => t,
    }
}

/// What a journal proves about a file it wrote: its size and the modification time
/// pinned before close (see [`pinned_mtime`]); a rename-path stamp is the source's
/// own unpinned time. Never a device or inode: SMB mounts
/// number devices per mount and derive inodes from names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Stamp {
    pub size: u64,
    pub modified: std::time::SystemTime,
}

impl Stamp {
    /// The stamp of the regular file at `path`; a symlink or directory is an error.
    pub fn read(path: &std::path::Path) -> std::io::Result<Self> {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        // No-follow open closes the check-then-open window for a swapped-in symlink, and a
        // non-blocking one lets a swapped-in FIFO be refused below instead of hanging.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::custom_flags(
            &mut options,
            libc::O_NOFOLLOW | libc::O_NONBLOCK,
        );
        // Read through an open handle: SMB clients refresh cached attributes on open.
        let metadata = options.open(path)?.metadata()?;
        if !metadata.is_file() {
            return Err(std::io::Error::other(format!(
                "not a regular file: {}",
                path.display()
            )));
        }
        #[cfg(not(unix))]
        if !std::fs::symlink_metadata(path)?.is_file() {
            return Err(std::io::Error::other(format!(
                "not a regular file: {}",
                path.display()
            )));
        }
        Ok(Self {
            size: metadata.len(),
            modified: metadata.modified()?,
        })
    }

    /// Whether `path` still carries this stamp. A missing file stays `NotFound`.
    pub fn verify(&self, path: &std::path::Path) -> std::io::Result<()> {
        if Self::read(path)? != *self {
            return Err(std::io::Error::other(format!(
                "file changed since it was recorded: {}",
                path.display()
            )));
        }
        Ok(())
    }
}

/// Set the file's modification time to [`pinned_mtime`] of its own, before the
/// writer closes it, so a deferred SMB close cannot restamp it.
#[cfg(test)]
pub fn pin_mtime(path: &std::path::Path) -> std::io::Result<()> {
    let file = std::fs::File::options().write(true).open(path)?;
    let modified = file.metadata()?.modified()?;
    file.set_modified(pinned_mtime(modified))
}

/// How many discs may hide behind one title before we stop trying. A title
/// with 64 distinct discs behind it is a bug, not a boxset.
pub const MAX_DISC_VARIANTS: u32 = 64;

/// THE "another disc of the same title" naming rule, in one place.
///
/// Yields the variant numbers (1, 2, 3, ... [`MAX_DISC_VARIANTS`]) and
/// returns the first one `claimable` accepts. Callers supply what
/// "claimable" means in their domain (e.g. a staging dir carrying this
/// disc's `.disc-label`, or a library file whose bytes are this disc's
/// output) and render the result with [`disc_variant_name`]. `None` means
/// every variant is taken by some other disc; treat that as an error.
pub fn disc_variant(mut claimable: impl FnMut(u32) -> bool) -> Option<u32> {
    (1..=MAX_DISC_VARIANTS).find(|n| claimable(*n))
}

/// Render a [`disc_variant`] number onto a base name: variant 1 is the bare
/// `base` (the first disc keeps the plain title — display and existing library
/// naming must not change), 2 and up append `_2`, `_3`, ...
pub fn disc_variant_name(base: &str, variant: u32) -> String {
    if variant <= 1 {
        base.to_string()
    } else {
        format!("{base}_{variant}")
    }
}

/// Sanitize a name for a user-visible directory (e.g. the final library
/// destination `movies/Aurora Drift (2024)/`). Spaces preserved; apostrophes
/// kept (filesystems handle them, omitting them mangles "What's Up Doc").
///
/// Same path-segment safety guarantee as [`sanitize_path_compact`]: the
/// result is never empty, `.`, `..`, or all-dots (see the engine's `sanitize_display`).
pub fn sanitize_path_display(name: &str) -> String {
    // One rule with the desktop and the engine's library layout.
    freemkv_engine::metadata::sanitize_display(name)
}

/// Format a number of seconds as `Xh YYm`. Used by the rip card and the
/// disc info banner.
pub fn format_duration_hm(secs: f64) -> String {
    let h = (secs / 3600.0) as u32;
    let m = ((secs % 3600.0) / 60.0) as u32;
    format!("{}h {:02}m", h, m)
}

/// A source file read by `include_str!`, with line endings normalised to `\n`.
///
/// Several tests pin a call site by matching its source text, because the site
/// is only reachable after a real disc scan and an argument swap there would
/// pass every unit test. Those patterns are written with `\n`, but a checkout
/// on Windows has `core.autocrlf=true` by default, so the file arrives with
/// `\r\n` and every multi-line pattern misses — a green suite on Linux and a
/// red one on Windows, over a difference that has nothing to do with the code
/// under test.
#[cfg(test)]
pub fn source_lf(src: &str) -> std::borrow::Cow<'_, str> {
    if src.contains('\r') {
        std::borrow::Cow::Owned(src.replace("\r\n", "\n"))
    } else {
        std::borrow::Cow::Borrowed(src)
    }
}

/// Create the folder `path` (one level) only on a live parent: refused when the parent is
/// missing or an empty folder, which is what an unmounted share's mount point looks like
/// (a write there would land on the local disk). An existing folder at `path` is fine.
pub(crate) fn create_dir_on_live_parent(path: &std::path::Path) -> std::io::Result<()> {
    if std::fs::metadata(path).is_ok_and(|m| m.is_dir()) {
        return Ok(());
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| std::io::Error::other(format!("{} has no parent folder", path.display())))?;
    let mut entries = std::fs::read_dir(parent).map_err(|e| {
        std::io::Error::new(
            e.kind(),
            format!("the folder above {} is not there: {e}", path.display()),
        )
    })?;
    if entries.next().is_none() {
        return Err(std::io::Error::other(format!(
            "not created: the folder above {} is empty (an unmounted share's mount point?)",
            path.display()
        )));
    }
    match std::fs::create_dir(path) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
        other => other,
    }
}

/// Run the test `path` alone in a child process with `env` set, returning its exit status.
/// Panics unless the child ran exactly that one test: a filter matching nothing exits 0.
#[cfg(test)]
pub(crate) fn child_test(path: &str, env: &str) -> std::process::ExitStatus {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", path, "--nocapture"])
        .env(env, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("running 1 test\n"),
        "{path}: the child process did not run exactly this test:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.code() != Some(0) || stdout.contains("test result: ok. 1 passed"),
        "{path}: the child exited 0 without passing it:\n{stdout}"
    );
    out.status
}

/// Put `bytes` in the place of the file at `path`, of the same length and with the same
/// modification time: the key snapshot sees no change, a key source that is asked again does.
#[cfg(test)]
pub(crate) fn swap_unseen(path: &std::path::Path, bytes: &[u8]) {
    let old = std::fs::metadata(path).unwrap();
    assert_eq!(old.len(), bytes.len() as u64);
    let new = path.with_extension("swap");
    std::fs::write(&new, bytes).unwrap();
    let file = std::fs::File::options().write(true).open(&new).unwrap();
    file.set_modified(old.modified().unwrap()).unwrap();
    drop(file);
    std::fs::rename(&new, path).unwrap();
}

#[cfg(test)]
#[path = "util_tests.rs"]
mod tests;
