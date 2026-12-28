//! Test fixtures for freemkv's keys-up-front (KU-F1) tests, ported from the engine's
//! KU-E1 `test_fixtures`: a scannable AACS-encrypted BD image (one playlist per stream
//! file), counting fake key sources, a sidecar mapfile, and a self-removing temp dir.
//! Each clip is BD LPCM audio in real TS/PES, so a title muxes to a verifiable MKV.

use libfreemkv::aacs::mkb::AacsVersion;
use libfreemkv::aacs::types::UnitKey;
use libfreemkv::keysource::ResolveCtx;
use libfreemkv::test_util::{BdFile, EncryptedBdImage, MemSource, encrypted_bd_image};
use libfreemkv::{Disc, KeySource, KeySourceFactory, SectorSource};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const K1: [u8; 16] = *b"\xA1KU-F1 key one!!";
pub const K2: [u8; 16] = *b"\xB2KU-F1 key two!!";
pub const VID: [u8; 16] = *b"\x5AKU-F1 volumeID!";

/// Units per clip: at least `MIN_SAMPLE_UNITS` (8) encrypted units, so a
/// sample-dependent source is asked with this piece alone (KU §2.3 step 9.2).
pub const CLIP_UNITS: u32 = 10;

/// The clips' one elementary stream: BD LPCM stereo 48 kHz 16-bit on this PID.
pub const AUDIO_PID: u16 = 0x1100;
/// Each title's running time; its clip's audio spans it.
pub const TITLE_SECS: u32 = 120;

// A one-PlayItem MPLS on `clip` whose STN lists one LPCM stream per entry of `langs`, on
// PIDs from `AUDIO_PID` up; in/out times in 45 kHz ticks from 1 s.
fn one_item_mpls(clip: &[u8; 5], langs: &[&[u8; 3]]) -> Vec<u8> {
    let mut item = clip.to_vec();
    item.extend_from_slice(b"M2TS");
    item.extend_from_slice(&[0u8; 3]);
    item.extend_from_slice(&45_000u32.to_be_bytes());
    item.extend_from_slice(&(45_000u32 * (1 + TITLE_SECS)).to_be_bytes());
    item.extend_from_slice(&[0u8; 12]);
    let mut stn = vec![0u8; 16];
    stn[5] = langs.len() as u8;
    for (pid, lang) in (AUDIO_PID..).zip(langs) {
        stn.extend_from_slice(&[3, 0x01]);
        stn.extend_from_slice(&pid.to_be_bytes());
        stn.extend_from_slice(&[5, 0x80, 0x31]);
        stn.extend_from_slice(lang.as_slice());
    }
    item.extend_from_slice(&stn);
    let mut pl = vec![0u8; 6];
    pl.extend_from_slice(&1u16.to_be_bytes());
    pl.extend_from_slice(&[0u8; 2]);
    pl.extend_from_slice(&(item.len() as u16).to_be_bytes());
    pl.extend_from_slice(&item);
    let pl_len = (pl.len() - 4) as u32;
    pl[0..4].copy_from_slice(&pl_len.to_be_bytes());
    let mut buf = b"MPLS0200".to_vec();
    buf.extend_from_slice(&40u32.to_be_bytes());
    buf.extend_from_slice(&[0u8; 28]);
    buf.extend_from_slice(&pl);
    buf
}

// Source packet `k` of a clip: a TP_extra_header (CPI 11₂ when `encrypted`, KS-5) and one
// TS packet holding one whole LPCM PES (private_stream_1), PTS spread over the title; the packets
// go to the `tracks` audio PIDs in turn.
fn lpcm_source_packet(k: u32, n: u32, tracks: u32, encrypted: bool) -> [u8; 192] {
    const AUDIO: usize = 160;
    let pid = AUDIO_PID + (k % tracks) as u16;
    let mut p = [0u8; 192];
    p[..4].copy_from_slice(&(k * 100).to_be_bytes());
    p[0] = if encrypted { p[0] | 0xC0 } else { p[0] & 0x3F };
    let ts = &mut p[4..];
    ts[..4].copy_from_slice(&[0x47, 0x40 | (pid >> 8) as u8, pid as u8, 0x30]);
    ts[3] |= ((k / tracks) & 0x0F) as u8;
    let stuffing = 188 - 4 - 1 - (14 + 4 + AUDIO);
    ts[4] = stuffing as u8;
    ts[5] = 0x00;
    ts[6..5 + stuffing].fill(0xFF);
    let pts = 90_000u64 + u64::from(k) * 90_000 * u64::from(TITLE_SECS) / u64::from(n);
    let pes = &mut ts[5 + stuffing..];
    pes[..4].copy_from_slice(&[0, 0, 1, 0xBD]);
    pes[4..6].copy_from_slice(&((8 + 4 + AUDIO) as u16).to_be_bytes());
    pes[6..9].copy_from_slice(&[0x81, 0x80, 5]);
    pes[9] = 0x21 | ((pts >> 29) & 0x0E) as u8;
    pes[10..12].copy_from_slice(&((((pts >> 14) & 0xFFFE) | 1) as u16).to_be_bytes());
    pes[12..14].copy_from_slice(&((((pts << 1) & 0xFFFE) | 1) as u16).to_be_bytes());
    pes[14..16].copy_from_slice(&(AUDIO as u16).to_be_bytes());
    pes[16] = 0x31;
    pes[17] = 0x40;
    for (i, b) in pes[18..18 + AUDIO].iter_mut().enumerate() {
        *b = (k as usize * 7 + i) as u8;
    }
    p
}

// A CLPI with what `clpi::parse` needs: magic and the source packet count at 56.
fn minimal_clpi(source_packets: u32) -> Vec<u8> {
    let mut d = vec![0u8; 60];
    d[0..4].copy_from_slice(b"HDMV");
    d[4..8].copy_from_slice(b"0200");
    d[56..60].copy_from_slice(&source_packets.to_be_bytes());
    d
}

/// A scanned fixture: the image a drive would serve, the disc its scan found, and the
/// sectors holding its playlists and `Unit_Key_RO.inf`.
pub struct Fx {
    pub img: EncryptedBdImage,
    pub disc: Disc,
    /// `(start, sectors)` of every MPLS and of `/AACS/Unit_Key_RO.inf`.
    pub metadata: Vec<(u32, u32)>,
}

impl Fx {
    pub fn source(&self) -> MemSource {
        MemSource::new(self.img.image.clone())
    }

    /// Write the image to `dir/name` and return its path.
    pub fn write(&self, dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, &self.img.image).unwrap();
        p
    }

    /// `(start, sectors)` of stream file `i` (clip `i`).
    pub fn clip(&self, i: usize) -> (u32, u32) {
        self.img.files[self.img.files.len() - self.disc.titles.len() + i]
    }
}

/// A BD image with one title per entry of `clips` (each `CLIP_UNITS` units encrypted with
/// its key, `None` = clear), declaring `declared` CPS units. Scanned like a real image.
pub fn bd_image(clips: &[Option<[u8; 16]>], declared: usize) -> Fx {
    let sized: Vec<(Option<[u8; 16]>, u32)> = clips.iter().map(|k| (*k, CLIP_UNITS)).collect();
    bd_image_sized(&sized, declared)
}

/// [`bd_image`] with each clip's length in units (a larger title's piece is asked first).
pub fn bd_image_sized(sized: &[(Option<[u8; 16]>, u32)], declared: usize) -> Fx {
    build(sized, declared, &[b"eng"])
}

/// Audio languages for [`bd_image_langs`]: the disc's default first, then another.
pub const ENG_DEU: [&[u8; 3]; 2] = [b"eng", b"deu"];

/// [`bd_image`] whose titles each carry one audio track per entry of `langs`.
pub fn bd_image_langs(clips: &[Option<[u8; 16]>], declared: usize, langs: &[&[u8; 3]]) -> Fx {
    let sized: Vec<(Option<[u8; 16]>, u32)> = clips.iter().map(|k| (*k, CLIP_UNITS)).collect();
    build(&sized, declared, langs)
}

fn build(sized: &[(Option<[u8; 16]>, u32)], declared: usize, langs: &[&[u8; 3]]) -> Fx {
    let clips: Vec<Option<[u8; 16]>> = sized.iter().map(|c| c.0).collect();
    let uk_ro = libfreemkv::test_util::unit_key_ro(
        AacsVersion::V10,
        &vec![[0xEE; 16]; declared],
        &vec![1u16; clips.len()],
    );
    let n = clips.len();
    let mut files = vec![BdFile::new("BDMV/index.bdmv", 1, None)];
    for i in 0..n {
        files.push(BdFile::new(format!("BDMV/PLAYLIST/{i:05}.mpls"), 1, None));
    }
    for i in 0..n {
        files.push(BdFile::new(format!("BDMV/CLIPINF/{i:05}.clpi"), 1, None));
    }
    for (i, key) in clips.iter().enumerate() {
        files.push(BdFile::new(
            format!("BDMV/STREAM/{i:05}.m2ts"),
            sized[i].1 * 3,
            *key,
        ));
    }
    let mut img = encrypted_bd_image(&files, &uk_ro);
    for (i, key) in clips.iter().enumerate() {
        let (start, _) = img.files[1 + 2 * n + i];
        let n_packets = sized[i].1 * 32;
        for u in 0..sized[i].1 {
            let mut unit: Vec<u8> = (0..32)
                .flat_map(|j| {
                    lpcm_source_packet(u * 32 + j, n_packets, langs.len() as u32, key.is_some())
                })
                .collect();
            let at = (start + u * 3) as usize * 2048;
            img.plain[at..at + unit.len()].copy_from_slice(&unit);
            if let Some(k) = key {
                assert!(libfreemkv::aacs::content::encrypt_unit(&mut unit, k));
            }
            img.image[at..at + unit.len()].copy_from_slice(&unit);
        }
    }
    for (i, &(_, units)) in sized.iter().enumerate() {
        let clip = format!("{i:05}");
        let clip: [u8; 5] = clip.as_bytes().try_into().unwrap();
        for (f, bytes) in [
            (1 + i, one_item_mpls(&clip, langs)),
            (1 + n + i, minimal_clpi(units * 32)),
        ] {
            let at = img.files[f].0 as usize * 2048;
            img.image[at..at + bytes.len()].copy_from_slice(&bytes);
        }
    }
    let mut src = MemSource::new(img.image.clone());
    let cap = src.capacity_sectors();
    let disc = Disc::scan_image(&mut src, cap, &libfreemkv::ScanOptions::default()).unwrap();
    assert_eq!(
        disc.titles.len(),
        n,
        "the fixture scans to one title per clip"
    );
    let mut metadata: Vec<(u32, u32)> = img.files[1..=n].to_vec();
    metadata.push(uk_ro_extent(&img));
    Fx {
        img,
        disc,
        metadata,
    }
}

// The one extent of `/AACS/Unit_Key_RO.inf` in the image.
fn uk_ro_extent(img: &EncryptedBdImage) -> (u32, u32) {
    let mut src = MemSource::new(img.image.clone());
    let fs = libfreemkv::read_filesystem(&mut src).unwrap();
    fs.file_extents(&mut src, "/AACS/Unit_Key_RO.inf").unwrap()[0]
}

/// One request a fake source answered.
#[derive(Clone, Debug)]
pub struct Call {
    pub who: &'static str,
    pub vid: Option<[u8; 16]>,
    /// A forensic (FMTS index-key) request (KU §5.1).
    pub forensic: bool,
    /// Files under the watched directory when the request was made.
    pub outputs: usize,
}

/// Every request the fakes of one factory answered, shared across its builds, and the
/// directory whose files a request counts (FK1: every request before the first output).
#[derive(Clone, Default)]
pub struct Calls(pub Arc<Mutex<Vec<Call>>>, pub Arc<Mutex<Option<PathBuf>>>);

impl Calls {
    /// Count the files under `dir` at each later request (see [`Call::outputs`]).
    pub fn watch(&self, dir: &Path) {
        *self.1.lock().unwrap() = Some(dir.to_path_buf());
    }
    fn outputs(&self) -> usize {
        self.1
            .lock()
            .unwrap()
            .as_deref()
            .map_or(0, |d| files_under(d).len())
    }
    pub fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }
    pub fn all(&self) -> Vec<Call> {
        self.0.lock().unwrap().clone()
    }
    pub fn forensic(&self) -> usize {
        self.all().iter().filter(|c| c.forensic).count()
    }
}

/// How a fake answers.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// A keydb: every held key, asked once per resolve (sample-independent).
    Keydb,
    /// An online service: the held key that opens the samples, asked per piece.
    Online,
    /// An online service that can derive the key only with the disc's VID (KS-16).
    OnlineNeedsVid,
    /// A keydb that matched the disc and holds its Media Key but got no VID: no key, the
    /// "matched > no VID" miss path (KU J23: a Km path, so the VID would help).
    KeydbKmNoVid,
    /// An online service that answers with a failure (a 5xx): E7028, not transport class.
    Unavailable,
    /// An online service that refuses for now (HTTP 429): E7030.
    RateLimited,
    /// An online service that never answers (transport class: `resolve` retries it, J13).
    Down,
    /// A keydb that answers its first request, then fails to read (E8002, `KeydbInvalid`).
    KeydbThenUnreadable,
    /// A key service that never answers: the call returns only on the ctx's Stop, as the
    /// ST-K1 worker does mid-flight (stop design v5 §2.7), or after 10 s.
    Hang,
    /// A keydb whose bytes arrive in [`TRICKLE_CHUNKS`] chunks [`TRICKLE_GAP`] apart, each
    /// bumping `ResolveCtx::progress()` (stop design v5 FT15f), then every held key.
    Trickle,
    /// A keydb whose call is a CPU phase (a parse, a CSS crack) moving no byte for
    /// [`SLOW_CALL`] (stop design v5 FT15g), then every held key.
    Slow,
}

/// [`Answer::Trickle`]'s gap between chunks and its chunk count.
pub const TRICKLE_GAP: std::time::Duration = std::time::Duration::from_millis(200);
pub const TRICKLE_CHUNKS: u32 = 6;
/// [`Answer::Slow`]'s call length.
pub const SLOW_CALL: std::time::Duration = std::time::Duration::from_millis(1200);

impl Answer {
    fn is_online(self) -> bool {
        !matches!(
            self,
            Answer::Keydb
                | Answer::KeydbKmNoVid
                | Answer::KeydbThenUnreadable
                | Answer::Trickle
                | Answer::Slow
        )
    }
}

struct Fake {
    who: &'static str,
    answer: Answer,
    keys: Vec<[u8; 16]>,
    fmts: Vec<[u8; 16]>,
    calls: Calls,
}

// Whether `key` opens `unit`: every decrypted source packet has TS sync (KS-2).
fn opens(unit: &[u8], key: &[u8; 16]) -> bool {
    let mut u = unit.to_vec();
    libfreemkv::test_util::decrypt_unit(&mut u, key);
    u.chunks(192).all(|p| p[4] == 0x47)
}

impl Fake {
    fn answer(&self, ctx: &dyn ResolveCtx) -> libfreemkv::Result<Vec<UnitKey>> {
        let vid = ctx.vid().map(|v| v.0);
        let outputs = self.calls.outputs();
        self.calls.0.lock().unwrap().push(Call {
            who: self.who,
            vid,
            forensic: false,
            outputs,
        });
        if self.answer == Answer::Hang {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while std::time::Instant::now() < until {
                if let Some(h) = ctx.halt() {
                    h.check()?;
                }
                std::thread::sleep(libfreemkv::halt::WAIT_SLICE);
            }
            return Err(libfreemkv::Error::KeyServiceUnavailable);
        }
        if self.answer == Answer::Trickle {
            for _ in 0..TRICKLE_CHUNKS {
                std::thread::sleep(TRICKLE_GAP);
                if let Some(p) = ctx.progress() {
                    p.bump();
                }
            }
        }
        if self.answer == Answer::Slow {
            std::thread::sleep(SLOW_CALL);
        }
        if self.answer == Answer::RateLimited {
            return Err(libfreemkv::Error::KeyServiceRateLimited);
        }
        if matches!(self.answer, Answer::Unavailable | Answer::Down) {
            return Err(libfreemkv::Error::KeyServiceUnavailable);
        }
        let asked_before = self
            .calls
            .all()
            .iter()
            .filter(|c| c.who == self.who)
            .count()
            > 1;
        if self.answer == Answer::KeydbThenUnreadable && asked_before {
            return Err(libfreemkv::Error::KeydbInvalid);
        }
        let keys: Vec<[u8; 16]> = match self.answer {
            Answer::Keydb
            | Answer::Unavailable
            | Answer::RateLimited
            | Answer::Down
            | Answer::Hang
            | Answer::Trickle
            | Answer::Slow
            | Answer::KeydbThenUnreadable => self.keys.clone(),
            Answer::KeydbKmNoVid => Vec::new(),
            Answer::OnlineNeedsVid if vid.is_none() => Vec::new(),
            Answer::Online | Answer::OnlineNeedsVid => {
                let samples = ctx.samples(usize::MAX).unwrap_or_default();
                let first = samples.first().cloned().unwrap_or_default();
                self.keys
                    .iter()
                    .filter(|k| first.len() == 6144 && opens(&first, k))
                    .copied()
                    .collect()
            }
        };
        Ok(keys
            .into_iter()
            .enumerate()
            .map(|(i, k)| UnitKey::new(i as u32, k))
            .collect())
    }
}

impl KeySource for Fake {
    fn get_unit_keys(&self, ctx: &dyn ResolveCtx) -> libfreemkv::Result<Vec<UnitKey>> {
        self.answer(ctx)
    }
    fn get_fmts_indexes(&self, ctx: &dyn ResolveCtx) -> libfreemkv::Result<Vec<UnitKey>> {
        let call = Call {
            who: self.who,
            vid: ctx.vid().map(|v| v.0),
            forensic: true,
            outputs: self.calls.outputs(),
        };
        self.calls.0.lock().unwrap().push(call);
        Ok(self
            .fmts
            .iter()
            .enumerate()
            .map(|(i, k)| UnitKey::new(i as u32, *k))
            .collect())
    }
    fn label(&self) -> &'static str {
        self.who
    }
    fn resolve_unit_keys(
        &self,
        ctx: &dyn ResolveCtx,
    ) -> libfreemkv::Result<libfreemkv::keysource::UnitKeyResolution> {
        let keys = self.answer(ctx)?;
        let km_no_vid = self.answer == Answer::KeydbKmNoVid;
        Ok(libfreemkv::keysource::UnitKeyResolution {
            keys,
            matched: km_no_vid,
            miss_path: if km_no_vid {
                vec![libfreemkv::aacs::trace::KeyNode::NoVid]
            } else {
                Vec::new()
            },
            ..Default::default()
        })
    }
    fn last_failure_was_transport(&self) -> bool {
        self.answer == Answer::Down
    }
    fn answer_depends_on_samples(&self) -> bool {
        self.answer.is_online()
    }
    fn uses_vid(&self) -> bool {
        self.answer.is_online()
    }
}

/// A factory building one fake per `(answer, keys)`, recording into `calls`. The
/// returned `Arc` also counts the factory's own holders (LK7: nothing may keep it).
pub fn factory(specs: &[(Answer, &[[u8; 16]])], calls: &Calls) -> KeySourceFactory {
    fmts_factory(specs, &[], calls)
}

/// [`factory`] whose sources also answer the forensic index keys `fmts` (KU §5.2).
pub fn fmts_factory(
    specs: &[(Answer, &[[u8; 16]])],
    fmts: &[[u8; 16]],
    calls: &Calls,
) -> KeySourceFactory {
    let specs: Vec<(Answer, Vec<[u8; 16]>)> = specs.iter().map(|(a, k)| (*a, k.to_vec())).collect();
    let (fmts, calls) = (fmts.to_vec(), calls.clone());
    Arc::new(move || {
        specs
            .iter()
            .map(|(answer, keys)| {
                Box::new(Fake {
                    who: if answer.is_online() {
                        "online"
                    } else {
                        "keydb"
                    },
                    answer: *answer,
                    keys: keys.clone(),
                    fmts: fmts.clone(),
                    calls: calls.clone(),
                }) as Box<dyn KeySource>
            })
            .collect()
    })
}

/// Resolve `scope` over `fx` from `specs`, the way a rip's up-front resolve does.
pub fn resolve(
    fx: &Fx,
    scope: libfreemkv::keys::KeyScope,
    specs: &[(Answer, &[[u8; 16]])],
    calls: &Calls,
) -> libfreemkv::Result<libfreemkv::keys::KeyRing> {
    let f = factory(specs, calls);
    libfreemkv::keys::KeyRing::acquire_for_disc(
        &fx.disc,
        &mut fx.source(),
        scope,
        &f,
        libfreemkv::keys::AcquireOptions::default(),
        &libfreemkv::Ctx::default(),
    )
    .map(|r| r.keys)
}

/// A temp directory removed on drop (freemkv has no `tempfile` dev-dependency).
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(name: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("fmkv-kuf1-{name}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Write the sidecar mapfile an interrupted capture of `fx` leaves beside `iso`: all read,
/// the disc hash, and (when `vidfp`) the VID fingerprint, never the VID (KU §4.1).
pub fn sidecar(fx: &Fx, iso: &Path, vidfp: bool) {
    use freemkv_engine::{Mapfile, SectorStatus, mapfile_path_for, vid_fingerprint};
    let len = fx.img.image.len() as u64;
    let mut map = Mapfile::create(&mapfile_path_for(iso), len, "t").unwrap();
    map.record(0, len, SectorStatus::Finished).unwrap();
    map.set_disc_hash(&fx.disc.aacs.as_ref().unwrap().disc_hash);
    if vidfp {
        map.set_vid_fingerprint(vid_fingerprint(&VID));
    }
    map.flush().unwrap();
}

/// A fresh scan of the fixture's image (`Disc` is not `Clone`).
pub fn rescan(fx: &Fx) -> Disc {
    let mut src = fx.source();
    let cap = src.capacity_sectors();
    Disc::scan_image(&mut src, cap, &libfreemkv::ScanOptions::default()).unwrap()
}

/// The fixture's disc as a drive scans it: the same disc, with its Volume ID.
pub fn drive_disc(fx: &Fx) -> Disc {
    let mut d = rescan(fx);
    d.aacs.as_mut().unwrap().volume_id = VID;
    d
}

/// Every file under `dir`, recursively.
pub fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(files_under(&p));
        } else {
            out.push(p);
        }
    }
    out
}

/// FK10: no file under `dir` holds any of `secrets`, raw or as hex (KU §2.1 invariant 5).
pub fn assert_no_secret_on_disk(dir: &Path, secrets: &[[u8; 16]]) {
    for f in files_under(dir) {
        let bytes = std::fs::read(&f).unwrap();
        let text = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
        for s in secrets {
            let hex: String = s.iter().map(|b| format!("{b:02x}")).collect();
            assert!(
                !bytes.windows(16).any(|w| w == s),
                "raw secret in {}",
                f.display()
            );
            assert!(!text.contains(&hex), "secret hex in {}", f.display());
        }
    }
}

/// FK3 (KU §7.3 "cli_and_gui_same_requests_same_verdicts"): one scenario both shells rip
/// (every title, to MKV) from the same image, and the requests and verdict both must reach.
pub struct Fk3Case {
    pub name: &'static str,
    pub clips: Vec<Option<[u8; 16]>>,
    pub specs: Vec<(Answer, Vec<[u8; 16]>)>,
    pub vidfp: bool,
    pub requests: usize,
    /// The refusal's code, `None` for a finished rip.
    pub code: Option<u16>,
}

impl Fk3Case {
    /// The image, written into `dir` (with its sidecar mapfile when `vidfp`).
    pub fn image(&self, dir: &Path) -> PathBuf {
        let fx = bd_image(&self.clips, self.clips.len());
        let iso = fx.write(dir, "disc.iso");
        if self.vidfp {
            sidecar(&fx, &iso, true);
        }
        iso
    }
    pub fn sources(&self, calls: &Calls) -> KeySourceFactory {
        let specs: Vec<(Answer, &[[u8; 16]])> =
            self.specs.iter().map(|(a, k)| (*a, k.as_slice())).collect();
        factory(&specs, calls)
    }
}

/// The FK3 table: every key held; one group missing (E7022, KU §2.5 "`-t all` … refuse
/// the whole rip up front"); a key only the VID derives (E7034, KU §4.2).
pub fn fk3_cases() -> Vec<Fk3Case> {
    vec![
        Fk3Case {
            name: "keyed",
            clips: vec![Some(K1), Some(K2)],
            specs: vec![(Answer::Online, vec![K1, K2])],
            vidfp: false,
            requests: 2,
            code: None,
        },
        Fk3Case {
            name: "missing",
            clips: vec![Some(K1), Some(K2)],
            specs: vec![(Answer::Online, vec![K1])],
            vidfp: false,
            requests: 2,
            code: Some(libfreemkv::error::E_NO_DISC_KEY),
        },
        Fk3Case {
            name: "needs-vid",
            clips: vec![Some(K1)],
            specs: vec![(Answer::OnlineNeedsVid, vec![K1])],
            vidfp: true,
            requests: 1,
            code: Some(libfreemkv::error::E_AACS_VID_NEEDS_DISC),
        },
    ]
}

/// Write a keydb at `path` whose entry for `fx`'s disc holds the unit key `key`: what a real
/// key source reads, for a run on a thread `with_sources` does not reach.
pub fn write_keydb(fx: &Fx, path: &Path, key: &[u8; 16]) {
    let hash = libfreemkv::hex::strip_hex_prefix(&fx.disc.aacs.as_ref().unwrap().disc_hash);
    let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
    std::fs::write(path, format!("0x{hash} = KU | U | 1-0x{hex}\n")).unwrap();
}

/// Stream bytes with every packet's copy-permission bits cleared: all a decrypt may change
/// beside the cipher (KS-5).
pub fn without_cpi(mut clip: Vec<u8>) -> Vec<u8> {
    clip.chunks_mut(192).for_each(|p| p[0] &= 0x3F);
    clip
}

/// The plaintext of `fx`'s stream file `i`, [`without_cpi`].
pub fn plain_clip(fx: &Fx, i: usize) -> Vec<u8> {
    let (start, sectors) = fx.clip(i);
    let at = start as usize * 2048;
    without_cpi(fx.img.plain[at..at + sectors as usize * 2048].to_vec())
}

// The children of an EBML master's body: each element's ID, marker bits kept, and payload.
fn ebml_children(mut body: &[u8]) -> Vec<(u32, &[u8])> {
    let mut out = Vec::new();
    while let Some(&first) = body.first() {
        let id_len = first.leading_zeros() as usize + 1;
        let Some(&lead) = body.get(id_len) else {
            break;
        };
        let size_len = lead.leading_zeros() as usize + 1;
        let at = id_len + size_len;
        if id_len > 4 || size_len > 8 || at > body.len() {
            break;
        }
        let id = (body[..id_len].iter()).fold(0u32, |n, &b| (n << 8) | u32::from(b));
        let lead = u64::from(lead) & ((1u64 << (8 - size_len)) - 1);
        let size = (body[id_len + 1..at].iter()).fold(lead, |n, &b| (n << 8) | u64::from(b));
        // An unknown-size element runs to the end of its parent.
        let end = body
            .len()
            .min(at.saturating_add(usize::try_from(size).unwrap_or(usize::MAX)));
        out.push((id, &body[at..end]));
        body = &body[end..];
    }
    out
}

fn ebml_child(body: &[u8], id: u32) -> Option<&[u8]> {
    let found = ebml_children(body).into_iter().find(|(i, _)| *i == id);
    found.map(|(_, payload)| payload)
}

/// Each audio track of the MKV at `path`, in track order: its language and whether it is
/// the default track. RFC 9559: Tracks 0x1654AE6B, TrackEntry 0xAE, TrackType 0x83 (2 =
/// audio), Language 0x22B59C, FlagDefault 0x88 (1 when absent).
pub fn audio_tracks(path: &Path) -> Vec<(String, bool)> {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let segment = ebml_child(&bytes, 0x1853_8067).expect("a Segment");
    let tracks = ebml_child(segment, 0x1654_AE6B).expect("a Tracks element");
    ebml_children(tracks)
        .into_iter()
        .filter(|(id, entry)| *id == 0xAE && ebml_child(entry, 0x83).is_some_and(|t| t == [2u8]))
        .map(|(_, entry)| {
            let language = ebml_child(entry, 0x22_B59C).unwrap_or(b"eng");
            let default = ebml_child(entry, 0x88).is_none_or(|v| v.iter().any(|&b| b != 0));
            (String::from_utf8_lossy(language).into_owned(), default)
        })
        .collect()
}

/// What [`audio_tracks`] reads from a title of an [`ENG_DEU`] image muxed with German as the
/// default output audio.
pub fn german_default() -> Vec<(String, bool)> {
    vec![("eng".into(), false), ("deu".into(), true)]
}

/// The `E<code>` a shell's failure text names, if any.
pub fn named_code(text: &str) -> Option<u16> {
    text.match_indices('E').find_map(|(at, _)| {
        let digits: String = text[at + 1..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        (digits.len() == 4).then(|| digits.parse().ok()).flatten()
    })
}
