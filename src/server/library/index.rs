//! The cross-list: library MKVs and source ISOs matched into rows.
//!
//! MKVs live as `Title/Title.mkv` under the library folder; ISOs sit flat in
//! the ISO folder (plus one level of subfolders such as `dvd/` or `bd/` when
//! enabled). A recorded rip-time link wins; otherwise the two sides meet on
//! [`normalise_title`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// `"Fast & Furious (2009)"` and `"FastAndFurious"` both become `"fastandfurious"`:
/// lowercase, `&` read as "and", any `(YYYY)` dropped, then letters and digits only
/// (any script). A title with none keeps its trimmed lowercase text, so it never
/// shares a key with every other such title.
pub fn normalise_title(s: &str) -> String {
    let lower = s.to_lowercase().replace('&', "and");
    let mut out = String::with_capacity(lower.len());
    let chars: Vec<char> = lower.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let year = chars.len() - i >= 6
            && chars[i] == '('
            && chars[i + 1..i + 5].iter().all(|c| c.is_ascii_digit())
            && chars[i + 5] == ')';
        if year {
            i += 6;
            continue;
        }
        if chars[i].is_alphanumeric() {
            out.push(chars[i]);
        }
        i += 1;
    }
    if out.is_empty() {
        return lower.trim().to_string();
    }
    out
}

/// The first `(YYYY)` in a title, which normalising drops.
fn title_year(s: &str) -> Option<u32> {
    let b = s.as_bytes();
    (0..b.len().saturating_sub(5)).find_map(|i| {
        let w = &b[i..i + 6];
        (w[0] == b'(' && w[5] == b')' && w[1..5].iter().all(u8::is_ascii_digit))
            .then(|| s[i + 1..i + 5].parse().ok())
            .flatten()
    })
}

/// One MKV found under the library folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MkvFile {
    pub path: PathBuf,
    /// The title folder (first path component), or the file stem for a loose file.
    pub title: String,
}

/// One ISO found in the ISO folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IsoFile {
    pub path: PathBuf,
    /// The file stem, which is how autorip names a kept ISO (`Title (Year).iso`).
    pub title: String,
}

/// What a listing saw, plus whether any part of it could not be read.
#[derive(Debug)]
pub struct Listing<T> {
    pub files: Vec<T>,
    pub incomplete: bool,
}

impl<T> Default for Listing<T> {
    fn default() -> Self {
        Self {
            files: Vec::new(),
            incomplete: false,
        }
    }
}

fn has_ext(p: &Path, ext: &str) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

// A hidden or NAS system entry (`.AppleDouble`, `._Title.mkv`, `@eaDir`, `#recycle`): never a
// title. Other `#` names stay listed, since films have them (`#Alive (2020)`).
fn is_system_name(name: &str) -> bool {
    name.starts_with(['.', '@'])
        || ["#recycle", "#snapshot", "lost+found", "$RECYCLE.BIN"]
            .iter()
            .any(|s| name.eq_ignore_ascii_case(s))
}

// The `ext` files under `root`, folders entered `depth` deep (every depth when `None`), sorted.
// Links are followed only by a bounded walk, which cannot loop; a dangling one is no file.
fn walk<T>(root: &Path, ext: &str, depth: Option<u8>, file: impl Fn(PathBuf) -> T) -> Listing<T> {
    let (mut paths, mut incomplete) = (Vec::new(), false);
    let mut dirs = vec![(root.to_path_buf(), 0u8)];
    while let Some((dir, level)) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            incomplete = true;
            continue;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                incomplete = true;
                continue;
            };
            if is_system_name(&entry.file_name().to_string_lossy()) {
                continue;
            }
            let path = entry.path();
            let is_dir = match entry.file_type() {
                Ok(t) if t.is_symlink() && depth.is_some() => {
                    std::fs::metadata(&path).map(|m| m.is_dir())
                }
                other => other.map(|t| t.is_dir()),
            };
            match is_dir {
                Ok(true) if depth.is_none_or(|d| level < d) => {
                    dirs.push((path, level.saturating_add(1)));
                }
                Ok(false) if has_ext(&path, ext) => match path.to_str() {
                    Some(_) => paths.push(path),
                    // Its name cannot be saved in any of the library's JSON files.
                    None => tracing::warn!(?path, "not listed: the file name is not UTF-8"),
                },
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => incomplete = true,
                _ => {}
            }
        }
    }
    paths.sort();
    Listing {
        files: paths.into_iter().map(file).collect(),
        incomplete,
    }
}

/// Every `.mkv` under `root` (any depth). A `.partial` is never listed.
pub fn list_mkvs(root: &Path) -> Listing<MkvFile> {
    walk(root, "mkv", None, |path| MkvFile {
        title: mkv_title(root, &path),
        path,
    })
}

pub(crate) fn mkv_title(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let mut parts = rel.components();
    let first = parts.next();
    match (first, parts.next()) {
        (Some(dir), Some(_)) => dir.as_os_str().to_string_lossy().into_owned(),
        _ => stem(path),
    }
}

pub(super) fn stem(p: &Path) -> String {
    p.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The `.iso` files directly in `root`, and with `subfolders` also those one
/// folder down (`dvd/`, `hddvd/`, `bd/`, ...).
pub fn list_isos(root: &Path, subfolders: bool) -> Listing<IsoFile> {
    walk(root, "iso", Some(u8::from(subfolders)), |path| IsoFile {
        title: stem(&path),
        path,
    })
}

/// How a row can be treated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RowKind {
    /// One ISO and one MKV: the MKV can be remuxed in place.
    Remux,
    /// One ISO and no MKV yet: a remux creates `Title/Title.mkv`.
    IsoOnly,
    /// An MKV with no ISO: listed, never touched.
    MkvOnly,
    /// More than one candidate on a side: listed, never touched.
    Ambiguous,
}

/// Why a row is ambiguous.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RowNote {
    SeveralIsos { count: usize },
    SeveralMkvs { count: usize },
}

/// One title in the cross-list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub key: String,
    pub title: String,
    pub kind: RowKind,
    pub note: Option<RowNote>,
    /// The MKV on disk, when there is exactly one.
    pub mkv: Option<PathBuf>,
    /// The ISO, when there is exactly one.
    pub iso: Option<PathBuf>,
    /// Where a remux writes: the MKV for `Remux`, `Title/Title.mkv` for `IsoOnly`.
    pub target: Option<PathBuf>,
    /// The pairing came from a link recorded at rip time.
    pub linked: bool,
    /// For `SeveralIsos`: the ISOs that collide on this title.
    pub several_isos: Vec<PathBuf>,
}

impl Row {
    pub fn remuxable(&self) -> bool {
        matches!(self.kind, RowKind::Remux | RowKind::IsoOnly)
    }
}

/// `name` made safe as one path segment. Unlike the rip-side sanitisers it keeps
/// brackets, so `Title (Year)` survives as the library names it.
pub fn safe_segment(name: &str) -> String {
    let kept: String = name
        .chars()
        .filter(|c| !c.is_control() && !r#"/\:*?"<>|"#.contains(*c))
        .collect();
    let trimmed = kept.trim().trim_start_matches('.').trim();
    if trimmed.is_empty() {
        "untitled".to_string()
    } else {
        trimmed.to_string()
    }
}

/// A stable hash of a whole path (FNV-1a): the same across builds and restarts.
pub(crate) fn path_hash(path: &Path) -> u64 {
    path.as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
        })
}

/// Where an ISO-only title's MKV goes: `<library>/<Title>/<Title>.mkv`.
pub fn new_mkv_target(library: &Path, iso_title: &str) -> PathBuf {
    let name = safe_segment(iso_title);
    library.join(&name).join(format!("{name}.mkv"))
}

/// Match `mkvs` and `isos` into rows. `links` maps an MKV path to the ISO it was
/// ripped from; a linked pair is its own row and takes no part in title matching.
pub fn classify(
    library: &Path,
    mkvs: &[MkvFile],
    isos: &[IsoFile],
    links: &HashMap<PathBuf, PathBuf>,
) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut linked_isos = std::collections::HashSet::new();
    let mut unlinked_mkvs = Vec::new();
    let iso_at: HashMap<&Path, &IsoFile> = isos.iter().map(|f| (f.path.as_path(), f)).collect();
    for m in mkvs {
        match links
            .get(&m.path)
            .and_then(|i| iso_at.get(i.as_path()).copied())
        {
            Some(iso) => {
                linked_isos.insert(iso.path.clone());
                rows.push(Row {
                    key: normalise_title(&m.title),
                    title: m.title.clone(),
                    kind: RowKind::Remux,
                    note: None,
                    mkv: Some(m.path.clone()),
                    iso: Some(iso.path.clone()),
                    target: Some(m.path.clone()),
                    linked: true,
                    several_isos: Vec::new(),
                });
            }
            None => unlinked_mkvs.push(m),
        }
    }

    let mut groups: BTreeMap<String, (Vec<&MkvFile>, Vec<&IsoFile>)> = BTreeMap::new();
    for m in unlinked_mkvs {
        groups
            .entry(normalise_title(&m.title))
            .or_default()
            .0
            .push(m);
    }
    for i in isos.iter().filter(|i| !linked_isos.contains(&i.path)) {
        groups
            .entry(normalise_title(&i.title))
            .or_default()
            .1
            .push(i);
    }
    for (key, (ms, is)) in groups {
        // Remakes share a name: same key, different years, different films.
        let years: BTreeSet<u32> = ms
            .iter()
            .map(|m| title_year(&m.title))
            .chain(is.iter().map(|i| title_year(&i.title)))
            .flatten()
            .collect();
        if years.len() < 2 {
            rows.extend(group_rows(library, key, &ms, &is));
            continue;
        }
        for year in years.iter().map(|y| Some(*y)).chain([None]) {
            let ms: Vec<&MkvFile> = ms
                .iter()
                .copied()
                .filter(|m| title_year(&m.title) == year)
                .collect();
            let is: Vec<&IsoFile> = is
                .iter()
                .copied()
                .filter(|i| title_year(&i.title) == year)
                .collect();
            if !ms.is_empty() || !is.is_empty() {
                let key = year.map_or_else(|| key.clone(), |y| format!("{key}-{y}"));
                rows.extend(group_rows(library, key, &ms, &is));
            }
        }
    }
    rows.sort_by(|a, b| {
        a.title
            .to_lowercase()
            .cmp(&b.title.to_lowercase())
            .then(a.target.cmp(&b.target))
    });
    rows
}

// A title's only MKV is its feature when named after its folder; an extra or an episode is not,
// so the ISO then makes its own `Title/Title.mkv` and never lands on that file.
fn group_rows(library: &Path, key: String, ms: &[&MkvFile], is: &[&IsoFile]) -> Vec<Row> {
    match (ms, is) {
        ([m], [_]) if normalise_title(&stem(&m.path)) != normalise_title(&m.title) => vec![
            group_row(library, key.clone(), ms, &[]),
            group_row(library, key, &[], is),
        ],
        _ => vec![group_row(library, key, ms, is)],
    }
}

fn group_row(library: &Path, key: String, ms: &[&MkvFile], is: &[&IsoFile]) -> Row {
    // A title folder may also hold extras; `Title/Title.mkv` is the feature.
    let canonical: Vec<&MkvFile> = ms
        .iter()
        .copied()
        .filter(|m| stem(&m.path) == m.title)
        .collect();
    let ms = if ms.len() > 1 && canonical.len() == 1 {
        &canonical[..]
    } else {
        ms
    };
    let title = ms
        .first()
        .map(|m| m.title.clone())
        .or_else(|| is.first().map(|i| i.title.clone()))
        .unwrap_or_default();
    let mkv = (ms.len() == 1).then(|| ms[0].path.clone());
    let iso = (is.len() == 1).then(|| is[0].path.clone());
    let (kind, note) = if is.len() > 1 {
        (
            RowKind::Ambiguous,
            Some(RowNote::SeveralIsos { count: is.len() }),
        )
    } else if ms.len() > 1 {
        (
            RowKind::Ambiguous,
            Some(RowNote::SeveralMkvs { count: ms.len() }),
        )
    } else if is.len() == 1 && ms.len() == 1 {
        (RowKind::Remux, None)
    } else if is.len() == 1 {
        (RowKind::IsoOnly, None)
    } else {
        (RowKind::MkvOnly, None)
    };
    let target = match kind {
        RowKind::Remux => mkv.clone(),
        RowKind::IsoOnly => Some(new_mkv_target(library, &is[0].title)),
        _ => None,
    };
    Row {
        key,
        title,
        kind,
        note,
        mkv,
        iso,
        target,
        linked: false,
        several_isos: if is.len() > 1 {
            is.iter().map(|i| i.path.clone()).collect()
        } else {
            Vec::new()
        },
    }
}

#[cfg(test)]
#[path = "index_tests.rs"]
mod tests;
