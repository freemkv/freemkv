//! Test fixture for the keys-up-front (KU-E1) server tests: a scannable AACS-encrypted BD
//! image with one playlist per stream file, and a key source that counts its requests.
//!
//! The MPLS/CLPI builders follow freemkv-engine's `test_fixtures` (itself after libfreemkv's
//! crate-private test builders). Each clip is BD LPCM audio in real TS/PES, so a title
//! muxes to a real MKV.
// The sidecar and counting-source helpers serve only the server's tests.
#![cfg_attr(not(feature = "server"), allow(dead_code))]

use libfreemkv::aacs::mkb::AacsVersion;
use libfreemkv::test_util::{BdFile, EncryptedBdImage, MemSource, encrypted_bd_image};
use libfreemkv::{Disc, SectorSource};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(crate) const K1: [u8; 16] = *b"\xA1KU-E1 srv key 1";
pub(crate) const VID: [u8; 16] = *b"\x5AKU-E1 server VD";

// Units per clip: at least `MIN_SAMPLE_UNITS` (8), so a sampled source can be asked.
const CLIP_UNITS: u32 = 10;
const AUDIO_PID: u16 = 0x1100;
const TITLE_SECS: u32 = 120;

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

// Source packet `k` of a clip: TP_extra_header (CPI 11₂ when `encrypted`) and one TS packet
// holding one whole LPCM PES, PTS spread over the title; the packets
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

/// A scanned fixture image and the disc its scan found.
pub(crate) struct Fx {
    pub img: EncryptedBdImage,
    pub disc: Disc,
}

impl Fx {
    /// Write the image to `dir/name` and return its path.
    pub(crate) fn write(&self, dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, &self.img.image).unwrap();
        p
    }

    /// Scan the image again: `Disc` is not `Clone`.
    pub(crate) fn scan(&self) -> Disc {
        let mut src = MemSource::new(self.img.image.clone());
        let cap = src.capacity_sectors();
        Disc::scan_image(&mut src, cap, &libfreemkv::ScanOptions::default()).unwrap()
    }
}

// The image's files, in `Fx.img.files` order.
const FILES: [&str; 4] = [
    "BDMV/index.bdmv",
    "BDMV/PLAYLIST/00000.mpls",
    "BDMV/CLIPINF/00000.clpi",
    "BDMV/STREAM/00000.m2ts",
];

fn unit_key_ro() -> Vec<u8> {
    libfreemkv::test_util::unit_key_ro(AacsVersion::V10, &[[0xEE; 16]], &[1u16])
}

/// The image as a disc folder under `root` (`AACS/` + `BDMV/`); returns the clip's path.
pub(crate) fn write_folder(fx: &Fx, root: &Path) -> PathBuf {
    let put = |rel: &str, bytes: &[u8]| {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, bytes).unwrap();
        p
    };
    put("AACS/Unit_Key_RO.inf", &unit_key_ro());
    let mut clip = PathBuf::new();
    for (rel, &(start, sectors)) in FILES.iter().zip(&fx.img.files) {
        let (a, n) = (start as usize * 2048, sectors as usize * 2048);
        clip = put(rel, &fx.img.image[a..a + n]);
    }
    // A loose clip has no MPLS: its first two packets become PAT and PMT, re-encrypted.
    let (start, sectors) = fx.img.files[3];
    let a = start as usize * 2048;
    let mut bytes = fx.img.plain[a..a + sectors as usize * 2048].to_vec();
    bytes[..192].copy_from_slice(&psi_packet(
        0,
        &[0, 0, 0xB0, 13, 0, 1, 0xC1, 0, 0, 0, 1, 0xE1, 0],
    ));
    let pmt = [
        2,
        0xB0,
        18,
        0,
        1,
        0xC1,
        0,
        0,
        0xE0 | (AUDIO_PID >> 8) as u8,
        AUDIO_PID as u8,
    ];
    let es = [
        0xF0,
        0,
        0x80,
        0xE0 | (AUDIO_PID >> 8) as u8,
        AUDIO_PID as u8,
        0xF0,
        0,
    ];
    bytes[192..384].copy_from_slice(&psi_packet(0x100, &[&[0][..], &pmt, &es, &[0; 4]].concat()));
    for unit in bytes.chunks_mut(6144) {
        assert!(libfreemkv::aacs::content::encrypt_unit(unit, &K1));
    }
    std::fs::write(&clip, &bytes).unwrap();
    clip
}

// A CPI-11₂ source packet carrying one PSI section (pointer field first) on `pid`.
fn psi_packet(pid: u16, section: &[u8]) -> [u8; 192] {
    let mut p = [0xFF; 192];
    p[..4].copy_from_slice(&[0xC0, 0, 0, 0]);
    p[4..8].copy_from_slice(&[0x47, 0x40 | (pid >> 8) as u8, pid as u8, 0x10]);
    p[8..8 + section.len()].copy_from_slice(section);
    p
}

/// A BD image with one title whose clip is encrypted with `K1` (one declared CPS unit).
pub(crate) fn bd_image() -> Fx {
    bd_image_langs(&[b"eng"])
}

/// [`bd_image`] whose title carries one audio track per entry of `langs`: the same disc
/// hash, layout and title identity, so it stands in for another read of the same disc.
pub(crate) fn bd_image_langs(langs: &[&[u8; 3]]) -> Fx {
    build(langs, Vec::new())
}

/// [`bd_image`] with BD+ files, which are `Fx.img.files[4..]`: two, and a backup of the first
/// that differs from it.
pub(crate) fn bdplus_image() -> Fx {
    let svm = |path: &str, sectors| BdFile::new(path, sectors, None);
    let files = vec![
        svm("BDSVM/00000.svm", 3),
        svm("BDSVM/00001.svm", 70),
        svm("BDSVM/BACKUP/00000.svm", 3),
    ];
    build(&[b"eng"], files)
}

fn build(langs: &[&[u8; 3]], more: Vec<BdFile>) -> Fx {
    let uk_ro = unit_key_ro();
    let mut files = vec![
        BdFile::new(FILES[0], 1, None),
        BdFile::new(FILES[1], 1, None),
        BdFile::new(FILES[2], 1, None),
        BdFile::new(FILES[3], CLIP_UNITS * 3, Some(K1)),
    ];
    files.extend(more);
    let mut img = encrypted_bd_image(&files, &uk_ro);
    let n_packets = CLIP_UNITS * 32;
    let (start, _) = img.files[3];
    for u in 0..CLIP_UNITS {
        let mut unit: Vec<u8> = (0..32)
            .flat_map(|j| lpcm_source_packet(u * 32 + j, n_packets, langs.len() as u32, true))
            .collect();
        let at = (start + u * 3) as usize * 2048;
        img.plain[at..at + unit.len()].copy_from_slice(&unit);
        assert!(libfreemkv::aacs::content::encrypt_unit(&mut unit, &K1));
        img.image[at..at + unit.len()].copy_from_slice(&unit);
    }
    for (f, bytes) in [
        (1, one_item_mpls(b"00000", langs)),
        (2, minimal_clpi(CLIP_UNITS * 32)),
    ] {
        let at = img.files[f].0 as usize * 2048;
        img.image[at..at + bytes.len()].copy_from_slice(&bytes);
    }
    let mut fx = Fx {
        img,
        disc: Disc {
            volume_id: String::new(),
            meta_title: None,
            format: libfreemkv::DiscFormat::BluRay,
            capacity_sectors: 0,
            capacity_bytes: 0,
            layers: 1,
            titles: Vec::new(),
            region: libfreemkv::disc::DiscRegion::Free,
            aacs: None,
            css: None,
            encrypted: false,
            aacs_error: None,
            css_error: None,
            layer_map: None,
            content_format: libfreemkv::ContentFormat::BdTs,
        },
    };
    fx.disc = fx.scan();
    assert_eq!(fx.disc.titles.len(), 1, "the fixture scans to one title");
    fx
}

/// How a [`held_drive`] comes back after it left the bus.
pub(crate) struct Back {
    /// Its firmware is still unlocked.
    pub unlocked: bool,
    /// What it serves then; `None`: the same as before.
    pub disc: Option<libfreemkv::test_util::FakeTransport>,
}

/// Set to `Some`: the drive left the bus and is back before its next command.
pub(crate) type Returns = Arc<std::sync::Mutex<Option<Back>>>;

// A drive as libfreemkv's transports show it. While `unlocked` it answers as freemkv firmware;
// `serves` answers the rest. A return is told once, before a command, as SPC-4's reset report.
struct HeldDrive {
    serves: libfreemkv::test_util::FakeTransport,
    unlocked: bool,
    returns: Returns,
}

impl libfreemkv::scsi::ScsiTransport for HeldDrive {
    fn prepare(
        &mut self,
        _timeout_ms: u32,
        _halt: Option<&libfreemkv::Halt>,
    ) -> libfreemkv::scsi::Result<()> {
        let Some(back) = self.returns.lock().unwrap().take() else {
            return Ok(());
        };
        self.unlocked = back.unlocked;
        if let Some(disc) = back.disc {
            self.serves = disc;
        }
        Err(libfreemkv::scsi::Error::ScsiError {
            opcode: 0,
            status: 2,
            sense: Some(libfreemkv::scsi::ScsiSense {
                sense_key: 6,
                asc: 0x29,
                ascq: 0,
            }),
        })
    }

    fn execute(
        &mut self,
        cdb: &[u8],
        direction: libfreemkv::scsi::DataDirection,
        data: &mut [u8],
        timeout_ms: u32,
    ) -> libfreemkv::scsi::Result<libfreemkv::scsi::ScsiResult> {
        let answer = self.serves.execute(cdb, direction, data, timeout_ms)?;
        if self.unlocked && cdb.starts_with(&[0x3C, 0x0E, 0xC0, 0xDE]) {
            let identity = b"freemkv 0.9.2\xFF\xFF\x01\x01\xFF\xFF";
            let n = identity.len().min(data.len());
            data[..n].copy_from_slice(&identity[..n]);
        }
        Ok(answer)
    }
}

/// `serves` as a drive a test can take off the bus, its firmware `unlocked` or not.
pub(crate) fn held_drive(
    serves: libfreemkv::test_util::FakeTransport,
    unlocked: bool,
) -> (libfreemkv::Drive, Returns) {
    let returns = Returns::default();
    let drive = HeldDrive {
        serves,
        unlocked,
        returns: returns.clone(),
    };
    (libfreemkv::Drive::from_transport(Box::new(drive)), returns)
}

/// [`bd_image`] with another title-key file, and so another disc hash; the rest is the same.
pub(crate) fn other_bd_image() -> Vec<u8> {
    let mut image = bd_image().img.image;
    let key = (image.windows(16)).position(|w| w == [0xEE; 16]);
    image[key.expect("the title-key file")] ^= 1;
    image
}

/// A sidecar mapfile beside `iso`: fully recovered, this disc's hash and, with
/// `vidfp`, a Volume ID fingerprint (all a J6 mapfile holds of the VID).
pub(crate) fn write_sidecar(fx: &Fx, iso: &Path, vidfp: bool) -> PathBuf {
    let path = freemkv_engine::mapfile_path_for(iso);
    let mut map =
        freemkv_engine::Mapfile::create(&path, fx.img.image.len() as u64, "ku-e1").unwrap();
    map.record(
        0,
        fx.img.image.len() as u64,
        freemkv_engine::SectorStatus::Finished,
    )
    .unwrap();
    map.set_disc_hash(&fx.disc.aacs.as_ref().unwrap().disc_hash);
    if vidfp {
        map.set_vid_fingerprint([0x5A; 32]);
    }
    map.flush().unwrap();
    path
}

/// A key source that counts its requests and holds no key.
pub(crate) struct Counting(pub Arc<AtomicUsize>);

impl libfreemkv::KeySource for Counting {
    fn get_unit_keys(
        &self,
        _: &dyn libfreemkv::keysource::ResolveCtx,
    ) -> libfreemkv::Result<Vec<libfreemkv::aacs::types::UnitKey>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Vec::new())
    }

    fn get_fmts_indexes(
        &self,
        _: &dyn libfreemkv::keysource::ResolveCtx,
    ) -> libfreemkv::Result<Vec<libfreemkv::aacs::types::UnitKey>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Vec::new())
    }

    fn label(&self) -> &'static str {
        "online"
    }
}

/// A factory of [`Counting`] sources sharing `calls`.
pub(crate) fn counting(calls: &Arc<AtomicUsize>) -> libfreemkv::KeySourceFactory {
    let calls = calls.clone();
    Arc::new(move || vec![Box::new(Counting(calls.clone())) as Box<dyn libfreemkv::KeySource>])
}

/// A key source that holds `key` and counts its requests.
pub(crate) struct Holds(pub Arc<AtomicUsize>, pub [u8; 16]);

impl libfreemkv::KeySource for Holds {
    fn get_unit_keys(
        &self,
        _: &dyn libfreemkv::keysource::ResolveCtx,
    ) -> libfreemkv::Result<Vec<libfreemkv::aacs::types::UnitKey>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(vec![libfreemkv::aacs::types::UnitKey::new(0, self.1)])
    }

    fn label(&self) -> &'static str {
        "online"
    }
}

/// A factory of [`Holds`] sources for `key`, sharing `calls`.
pub(crate) fn holding(calls: &Arc<AtomicUsize>, key: [u8; 16]) -> libfreemkv::KeySourceFactory {
    let calls = calls.clone();
    Arc::new(move || vec![Box::new(Holds(calls.clone(), key)) as Box<dyn libfreemkv::KeySource>])
}

/// A keydb at `path` whose entry for this disc holds only a media key: its unit key can be
/// derived only with the disc's Volume ID (KS-16), which is what makes E7034 apply (J23).
pub(crate) fn write_media_key_keydb(fx: &Fx, path: &Path) {
    let hash = &fx.disc.aacs.as_ref().unwrap().disc_hash;
    let hash = libfreemkv::hex::strip_hex_prefix(hash);
    std::fs::write(path, format!("0x{hash} = KU | M | 0x{}\n", "11".repeat(16))).unwrap();
}
