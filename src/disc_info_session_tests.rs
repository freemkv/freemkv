//! `report_session` over a fake drive serving a scanned BD image: every report shape runs.
use super::{report_session, title_lines};
use crate::ku_fixtures::{Fx, bd_image};
use crate::output::Output;
use crate::pipe::KeyConfig;
use libfreemkv::test_util::FakeTransport;

fn session(fx: &Fx) -> libfreemkv::DiscSession {
    let (t, _fake) = FakeTransport::new();
    let drive = libfreemkv::Drive::from_transport(Box::new(t.with_image(fx.img.image.clone())));
    libfreemkv::DiscSession::from_drive(drive)
}

// Six titles, one more than the short listing shows: `full` lists them all, the default and
// `basic` five and how many are left, and only `basic` leaves the streams out.
#[test]
fn a_clear_disc_reports_in_every_listing_mode() {
    let fx = bd_image(&[None; 6], 1);
    let more = crate::strings::fmt("disc.more_titles", &[("count", "1")]);
    let audio = format!("{}:", crate::strings::get("disc.audio"));
    for (full, basic, rows, tracks) in [
        (false, false, 5, 5),
        (true, false, 6, 6),
        (false, true, 5, 0),
    ] {
        let out = Output::new(false, false);
        let ((), text) = crate::output::capture(|| {
            let keys = KeyConfig::default();
            report_session(session(&fx), &out, false, full, basic, &keys)
        });
        let count = |needle: &str| text.lines().filter(|l| l.contains(needle)).count();
        assert_eq!(count(".mpls"), rows, "full={full} basic={basic}: {text}");
        assert_eq!(count(&audio), tracks, "full={full} basic={basic}: {text}");
        assert_eq!(text.contains(&more), !full, "full={full}: {text}");
        let listing = title_lines(&fx.disc, full, false, basic).join("\n");
        assert!(text.contains(&listing), "full={full} basic={basic}: {text}");
    }
}

#[test]
fn a_verbose_report_on_an_encrypted_disc_runs_the_key_block() {
    let fx = bd_image(&[Some([0x11; 16]), None], 1);
    let tmp = tempfile::tempdir().unwrap();
    let keys = KeyConfig {
        keydb_path: Some(tmp.path().join("no-keydb.cfg").display().to_string()),
        ..KeyConfig::default()
    };
    let out = Output::new(true, false);
    let ((), text) =
        crate::output::capture(|| report_session(session(&fx), &out, true, false, false, &keys));
    let hash = &fx.disc.aacs.as_ref().unwrap().disc_hash;
    assert!(text.contains(&format!("Disc hash: {hash}")), "{text}");
    assert!(text.contains("Keys: none (0 unit keys)"), "{text}");
    // The drive gave no Volume ID, so there is no serial number, and no error about it.
    assert!(!text.contains("Serial number"), "{text}");
    assert!(text.contains("00000.mpls"), "{text}");
    // Without `-v` there is no key block, and `-q` prints nothing at all.
    let out = Output::new(false, false);
    let ((), text) =
        crate::output::capture(|| report_session(session(&fx), &out, false, false, false, &keys));
    assert!(!text.contains("Keys: "), "{text}");
    let out = Output::new(false, true);
    let ((), text) =
        crate::output::capture(|| report_session(session(&fx), &out, false, true, false, &keys));
    assert_eq!(text, "");
}
