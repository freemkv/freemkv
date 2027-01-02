//! Disc images for the app benchmark, made here from noise: no disc data.
//!
//!     bench-image bluray|dvd MIB OUT.iso FOLDER
//!
//! `bluray` is one AACS-encrypted title of H.264 and two AC-3 tracks at about 27 Mbit/s, with
//! its unit key on stdout. `dvd` is one CSS-scrambled title of MPEG-2 and one AC-3 track at
//! about 7 Mbit/s, whose key is cracked as on a disc. FOLDER, which must not exist, gets the
//! disc's files; the streams are those of libfreemkv's `benches/rip.rs`.

use libfreemkv::aacs::mkb::AacsVersion;
use libfreemkv::css::lfsr::descramble_sector;
use libfreemkv::mux::__bench::ac3_frame;
use libfreemkv::test_util::{encrypt_unit, unit_key_ro};
use libfreemkv::{DirImage, SectorSource};
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use titles::test_util::bluray::{MarkSpec, PiSpec, build_clpi, build_mpls};
use titles::test_util::dvd::{build_vmg, build_vts};

const SECTOR: usize = 2048;
const UNIT: usize = 6144;
const GOP: u64 = 24;
// 90 kHz ticks: one picture at 23.976, one AC-3 frame.
const PICTURE: u64 = 3754;
const AC3: u64 = 2880;
// The largest VOB part, and the largest extent of a file: 1 GiB less a sector.
const VOB_SECTORS: u64 = 524_287;
const UNIT_KEY: [u8; 16] = *b"app-bench unit k";
const TITLE_KEY: [u8; 5] = [0x42, 0x13, 0x37, 0xBE, 0xEF];

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, kind, mib, iso, folder] = &args[..] else {
        panic!("usage: bench-image bluray|dvd MIB OUT.iso FOLDER");
    };
    let len = mib.parse::<u64>().expect("MIB") << 20;
    let root = Path::new(folder);
    std::fs::create_dir(root).expect("new folder");
    match kind.as_str() {
        "bluray" => bluray(root, len),
        "dvd" => dvd(root, len),
        other => panic!("no such disc: {other}"),
    }
    image(root, Path::new(iso));
}

// The folder as a UDF image, sector for sector.
fn image(root: &Path, iso: &Path) {
    let mut from = DirImage::open(root).expect("disc folder");
    let mut to = File::create(iso).expect("image");
    let (end, mut at) = (from.capacity_sectors(), 0u32);
    let mut buf = vec![0u8; 512 * SECTOR];
    while at < end {
        let n = (end - at).min(512);
        let part = &mut buf[..n as usize * SECTOR];
        from.read_sectors(at, n as u16, part, false).expect("read");
        to.write_all(part).expect("write");
        at += n;
    }
}

fn put(path: PathBuf, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("folder");
    std::fs::write(path, bytes).expect("write");
}

// Noise as coded video is: no zero byte, so no start code.
struct Noise(u32);

impl Noise {
    fn fill(&mut self, out: &mut Vec<u8>, to: usize) {
        while out.len() < to {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            let word = (self.0 | 0x0101_0101).to_le_bytes();
            out.extend_from_slice(&word[..(to - out.len()).min(4)]);
        }
    }
}

// A PES header's `PTS` field.
fn pts_field(pts: u64) -> [u8; 5] {
    [
        0x21 | (((pts >> 30) as u8 & 0x07) << 1),
        (pts >> 22) as u8,
        (((pts >> 15) as u8) << 1) | 1,
        (pts >> 7) as u8,
        ((pts as u8) << 1) | 1,
    ]
}

// Encrypts what is written to it, one aligned unit at a time.
struct Units<W> {
    to: W,
    unit: Vec<u8>,
}

impl<W: Write> Write for Units<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let n = data.len().min(UNIT - self.unit.len());
        self.unit.extend_from_slice(&data[..n]);
        if self.unit.len() == UNIT {
            self.unit.chunks_mut(192).for_each(|p| p[0] |= 0xC0);
            assert!(encrypt_unit(&mut self.unit, &UNIT_KEY), "whole unit");
            self.to.write_all(&self.unit)?;
            self.unit.clear();
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        assert!(self.unit.is_empty(), "whole units");
        self.to.flush()
    }
}

fn bluray(root: &Path, len: u64) {
    let audio = [0x1100u16, 0x1101];
    let stream = root.join("BDMV/STREAM/00001.m2ts");
    put(stream.clone(), &[]);
    let mut out = Units {
        to: BufWriter::new(File::create(stream).expect("stream")),
        unit: Vec::with_capacity(UNIT),
    };
    let (mut noise, mut cc, mut packets) = (Noise(0x2545_F491), [0u8; 3], 0u64);
    let frame = ac3_frame(30);
    let (mut picture, mut sound) = (0u64, 0u64);
    while packets * 192 < len {
        // 4 slices, 40 to 240 KB.
        let key = picture.is_multiple_of(GOP);
        let size = if key {
            240_000
        } else {
            100_000 + (picture as usize * 7919) % 60_000
        };
        let mut es = vec![0, 0, 0, 1, 0x09, 0xF0];
        if key {
            es.extend_from_slice(&[0, 0, 1, 0x67, 0x64, 0x00, 0x29, 0xAC, 0x80]);
            es.extend_from_slice(&[0, 0, 1, 0x68, 0xEE, 0x3C, 0x80]);
        }
        for s in 1..=4 {
            let first = match (s, key) {
                (1, true) => 0x88,
                (1, false) => 0x9A,
                _ => 0x42,
            };
            es.extend_from_slice(&[0, 0, 1, if key { 0x65 } else { 0x41 }, first]);
            noise.fill(&mut es, size / 4 * s);
        }
        let pts = 90_000 + picture * PICTURE;
        packets += ts_pes(&mut out, 0x1011, 0xE0, pts, &es, &mut cc[0]);
        picture += 1;
        while sound * AC3 < picture * PICTURE {
            for (i, &pid) in audio.iter().enumerate() {
                let pts = 90_000 + sound * AC3;
                packets += ts_pes(&mut out, pid, 0xBD, pts, &frame, &mut cc[1 + i]);
            }
            sound += 1;
        }
    }
    // Whole aligned units: null packets fill the last one.
    while !packets.is_multiple_of(32) {
        let mut pkt = [0xFFu8; 192];
        pkt[..8].copy_from_slice(&[0, 0, 0, 0, 0x47, 0x1F, 0xFF, 0x10]);
        out.write_all(&pkt).expect("write");
        packets += 1;
    }
    out.flush().expect("flush");

    // H.264 1080p 23.976, then AC-3 stereo 48 kHz in two languages; times in 45 kHz ticks.
    let entry = |pid: u16, attrs: &[u8]| {
        let mut e = vec![3, 0x01];
        e.extend_from_slice(&pid.to_be_bytes());
        e.push(attrs.len() as u8);
        e.extend_from_slice(attrs);
        e
    };
    let streams = [
        entry(0x1011, &[0x1B, 0x61]),
        entry(audio[0], &[0x81, 0x31, b'e', b'n', b'g']),
        entry(audio[1], &[0x81, 0x31, b'd', b'e', b'u']),
    ];
    let long = (picture * PICTURE / 2) as u32;
    let item = PiSpec {
        clip_id: *b"00001",
        in_time: 45_000,
        out_time: 45_000 + long,
    };
    let marks: Vec<MarkSpec> = (0..12)
        .map(|n| MarkSpec {
            mark_type: 1,
            play_item_ref: 0,
            timestamp: 45_000 + long / 12 * n,
        })
        .collect();
    let mpls = build_mpls(&[item], (1, 2, 0, 0, 0, 0, 0, 0), &streams, &marks);
    put(root.join("BDMV/PLAYLIST/00001.mpls"), &mpls);
    put(
        root.join("BDMV/CLIPINF/00001.clpi"),
        &build_clpi(packets as u32),
    );
    let keys = unit_key_ro(AacsVersion::V10, &[*b"app-bench sealed"], &[1]);
    put(root.join("AACS/Unit_Key_RO.inf"), &keys);
    let hex: String = UNIT_KEY.iter().map(|b| format!("{b:02X}")).collect();
    println!("{hex}");
}

// One PES cut into 192-byte source packets; returns how many.
fn ts_pes(out: &mut impl Write, pid: u16, id: u8, pts: u64, es: &[u8], cc: &mut u8) -> u64 {
    let mut pes = vec![0, 0, 1, id, 0, 0, 0x84, 0x80, 5];
    if id != 0xE0 {
        pes[4..6].copy_from_slice(&(es.len() as u16 + 8).to_be_bytes());
    }
    pes.extend_from_slice(&pts_field(pts));
    pes.extend_from_slice(es);
    for (i, chunk) in pes.chunks(184).enumerate() {
        let mut pkt = [0xFFu8; 192];
        pkt[..4].fill(0);
        pkt[4] = 0x47;
        pkt[5] = (pid >> 8) as u8 | if i == 0 { 0x40 } else { 0 };
        pkt[6] = pid as u8;
        let stuff = 184 - chunk.len();
        pkt[7] = if stuff == 0 { 0x10 } else { 0x30 } | *cc;
        if stuff > 0 {
            pkt[8] = (stuff - 1) as u8;
        }
        if stuff > 1 {
            pkt[9] = 0;
        }
        pkt[192 - chunk.len()..].copy_from_slice(chunk);
        *cc = (*cc + 1) & 0x0F;
        out.write_all(&pkt).expect("write");
    }
    pes.len().div_ceil(184) as u64
}

// The title's VOB parts, a new one after each `VOB_SECTORS`.
struct Vobs {
    folder: PathBuf,
    out: Option<BufWriter<File>>,
    packs: u64,
}

impl Vobs {
    fn put(&mut self, pack: &[u8; SECTOR]) {
        if self.packs.is_multiple_of(VOB_SECTORS) {
            self.flush();
            let name = format!("VTS_01_{}.VOB", self.packs / VOB_SECTORS + 1);
            let file = File::create(self.folder.join(name)).expect("VOB");
            self.out = Some(BufWriter::new(file));
        }
        let out = self.out.as_mut().expect("open part");
        out.write_all(pack).expect("write");
        self.packs += 1;
    }

    fn flush(&mut self) {
        if let Some(mut out) = self.out.take() {
            out.flush().expect("flush");
        }
    }
}

fn dvd(root: &Path, len: u64) {
    let scrambler = Scrambler::new();
    let folder = root.join("VIDEO_TS");
    std::fs::create_dir(&folder).expect("folder");
    let mut out = Vobs {
        folder: folder.clone(),
        out: None,
        packs: 0,
    };
    let mut noise = Noise(0x1234_5678);
    let frame = ac3_frame(28);
    let (mut picture, mut sound) = (0u64, 0u64);
    while out.packs * (SECTOR as u64) < len {
        // A picture fills its packs, the first with a PTS.
        let key = picture.is_multiple_of(GOP);
        let n = if key { 40 } else { 10 + picture as usize % 12 };
        let size = 2020 + (n - 1) * 2025;
        let mut es = Vec::with_capacity(size);
        let mut unit = |head: &[u8]| {
            es.extend_from_slice(&[0, 0, 1]);
            es.extend_from_slice(head);
        };
        if key {
            unit(&[0xB3, 0x2D, 0x01, 0xE0, 0x31, 0xFF, 0xFF, 0xE0, 0x18]);
            unit(&[0xB5, 0x14, 0x8A, 0x00, 0x01, 0x00, 0x00]);
        }
        let temporal = (picture % GOP) as u8;
        let low = temporal << 6;
        if key {
            unit(&[0x00, temporal >> 2, low | 0x0F, 0xFF, 0xF8]);
        } else {
            unit(&[0x00, temporal >> 2, low | 0x17, 0xFF, 0xF8, 0x80]);
        }
        unit(&[0xB5, 0x8F, 0xFF, 0xF3, 0x80, 0x80]);
        for s in 1..=30 {
            es.extend_from_slice(&[0, 0, 1, s as u8, 0x2A]);
            noise.fill(&mut es, size * s / 30);
        }
        if key {
            // Stuffing across the edge of the scrambled part: what cracks the key on a disc.
            es[2020..2220].fill(0xFF);
        }
        let pts = 90_000 + picture * PICTURE;
        let mut rest = &es[..];
        while !rest.is_empty() {
            let first = rest.len() == size;
            let mut head = vec![0, 0, 1, 0xE0, 0x07, 0xEC, 0x90];
            head.extend_from_slice(if first { &[0x80, 5] } else { &[0, 0] });
            if first {
                head.extend_from_slice(&pts_field(pts));
            }
            let (body, tail) = rest.split_at(SECTOR - 14 - head.len());
            rest = tail;
            head.extend_from_slice(body);
            out.put(&scrambler.scramble(pack(pts, &head)));
        }
        picture += 1;
        while sound * AC3 < picture * PICTURE {
            let pts = 90_000 + sound * AC3;
            let fill = SECTOR - 14 - 9 - 4 - frame.len();
            let mut pes = vec![0, 0, 1, 0xBD, 0x07, 0xEC, 0x80, 0x80, fill as u8];
            pes.extend_from_slice(&pts_field(pts));
            pes.resize(9 + fill, 0xFF);
            pes.extend_from_slice(&[0x80, 1, 0, 1]);
            pes.extend_from_slice(&frame);
            out.put(&pack(pts, &pes));
            sound += 1;
        }
    }
    out.flush();

    // One program of one cell. `build_vts` makes a file of 4 sectors, which the VOBs follow,
    // with its PGC 256 bytes into sector 2; a cell's time is 4 bytes into its entry at 0xF0.
    let cell = [(0, out.packs as u32 - 1)];
    let mut vts = build_vts(4, 0x4C, &[(0x04, 0x01, *b"en")], &[], &cell, false);
    let pgc = 2 * SECTOR + 0x100;
    let time = bcd_time(picture * PICTURE / 90_000);
    vts[pgc + 4..pgc + 8].copy_from_slice(&time);
    vts[pgc + 0xF4..pgc + 0xF8].copy_from_slice(&time);
    put(folder.join("VTS_01_0.IFO"), &vts);
    put(folder.join("VIDEO_TS.IFO"), &build_vmg(&[(1, 1, 1)]));
}

// A DVD playback time at 29.97 pictures a second, no odd pictures.
fn bcd_time(secs: u64) -> [u8; 4] {
    let bcd = |n: u64| (n / 10 * 16 + n % 10) as u8;
    [bcd(secs / 3600), bcd(secs / 60 % 60), bcd(secs % 60), 0xC0]
}

// A 2048-byte MPEG-2 pack: its header with an SCR a little before `pts`, then `pes`.
fn pack(pts: u64, pes: &[u8]) -> [u8; SECTOR] {
    let scr = pts - 45_000;
    let mut p = [0xFFu8; SECTOR];
    p[..4].copy_from_slice(&[0, 0, 1, 0xBA]);
    p[4] = 0x44 | ((scr >> 27) as u8 & 0x38) | ((scr >> 28) as u8 & 0x03);
    p[5] = (scr >> 20) as u8;
    p[6] = 0x04 | ((scr >> 12) as u8 & 0xF8) | ((scr >> 13) as u8 & 0x03);
    p[7] = (scr >> 5) as u8;
    p[8] = 0x04 | ((scr << 3) as u8);
    p[9..14].copy_from_slice(&[0x01, 0x01, 0x89, 0xC3, 0xF8]);
    p[14..14 + pes.len()].copy_from_slice(pes);
    p
}

// The inverse of the CSS descramble, built from it: the cipher byte each plain byte comes from.
struct Scrambler([u8; 256]);

impl Scrambler {
    fn new() -> Self {
        let mut inverse = [0u8; 256];
        for b in 0..=255u8 {
            inverse[usize::from(Self::descrambled(b, [0; 5]) ^ Self::descrambled(0, [0; 5]))] = b;
        }
        Scrambler(inverse)
    }

    // Byte 0x80 of a pack of `b`s descrambled: the substituted `b` under the key stream.
    fn descrambled(b: u8, seed: [u8; 5]) -> u8 {
        Self::body(b, seed)[0x80]
    }

    fn body(b: u8, seed: [u8; 5]) -> [u8; SECTOR] {
        let mut s = [b; SECTOR];
        s[0x14] = 0x10;
        s[0x54..0x59].copy_from_slice(&seed);
        descramble_sector(&TITLE_KEY, &mut s);
        s
    }

    fn scramble(&self, mut s: [u8; SECTOR]) -> [u8; SECTOR] {
        let seed = s[0x54..0x59].try_into().expect("seed");
        // `inverse` maps `T[b] ^ T[0]` to `b`, and a pack of zeros gives `T[0] ^ stream`.
        let stream = Self::body(0, seed);
        for (b, k) in s.iter_mut().zip(stream).skip(0x80) {
            *b = self.0[usize::from(*b ^ k)];
        }
        s
    }
}
