use super::*;

#[test]
fn the_no_data_error_names_the_unreadable_amount() {
    crate::strings::set_locale("en");
    let msg = iso_no_data_error(1_048_576);
    assert!(msg.contains("1.0"), "unreadable MB must appear: {msg}");
    // MiB with one decimal: 3.5 MiB, not 3.67 MB or 3670016 bytes.
    let msg = iso_no_data_error(3_670_016);
    assert!(msg.contains("3.5"), "{msg}");
}

#[test]
fn the_retry_hint_is_not_empty() {
    crate::strings::set_locale("en");
    assert!(retry_with_multipass_hint().contains("--multipass"));
}

#[test]
fn a_kept_aacs_folder_is_named_and_a_renamed_one_is_silent() {
    use libfreemkv::whole_disc::{DecryptedNames, NamesKept};
    crate::strings::set_locale("en");
    let kept = |cause| DecryptedNames::Kept { cause };
    let renamed = DecryptedNames::Renamed {
        mirror_sectors_restored: 1,
    };
    assert_eq!(names_note(None, true), None);
    assert_eq!(names_note(Some(&renamed), true), None);
    assert_eq!(names_note(Some(&renamed), false), None);
    for iso in [true, false] {
        for cause in [
            NamesKept::Damaged,
            NamesKept::Collision,
            NamesKept::Unexpected,
        ] {
            let note = names_note(Some(&kept(cause)), iso).expect("a kept name is reported");
            assert!(
                note.contains("keeps its AACS folder") && note.contains("VLC"),
                "{note}"
            );
            // Only a damaged ISO can be renamed by a later run.
            let retry = iso && cause == NamesKept::Damaged;
            assert_eq!(
                note.contains("renames the folder to SCAA"),
                retry,
                "{cause:?} iso={iso}: {note}"
            );
        }
    }
}

// Only a copy that read everything and is still not complete has blank parts to tell of.
#[test]
fn parts_no_key_opens_are_said_to_be_blank() {
    crate::strings::set_locale("en");
    let note = undecrypted_note(false, 0, 0).expect("the copy is not whole");
    assert!(note.contains("could not be decrypted") && note.contains("blank"));
    for (complete, unreadable, pending) in [(true, 0, 0), (false, 1, 0), (false, 0, 1)] {
        assert_eq!(undecrypted_note(complete, unreadable, pending), None);
    }
}
