use super::*;
use crate::ui::{Check, MenuEntry, Row, menu_layout};

#[test]
fn every_menu_row_the_layout_names_has_an_action_or_is_standard_text() {
    for group in menu_layout(false) {
        for entry in group.entries {
            let MenuEntry::Item(mi) = entry else { continue };
            if gating_cmd(&mi.action).is_none() {
                assert!(action_name_for(&mi.action).is_none());
                continue;
            }
            assert!(
                action_name_for(&mi.action).is_some(),
                "{:?} is in the layout but has no Linux action",
                mi.action
            );
        }
    }
}

#[test]
fn action_names_are_unique() {
    let mut names: Vec<&str> = ACTIONS.iter().map(|(n, _)| *n).collect();
    names.extend([REVEAL_ACTION, OPEN_ACTION]);
    let n = names.len();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), n);
}

#[test]
fn a_second_launch_hands_over_a_source_the_first_can_find() {
    let args = |source| launch_args("freemkv".into(), source);
    assert_eq!(args(None), ["freemkv"]);
    assert_eq!(
        args(Some("disc:///dev/sr0")),
        ["freemkv", "disc:///dev/sr0"]
    );
    let here = std::env::current_dir().unwrap().join("movie.iso");
    assert_eq!(args(Some("movie.iso")), ["freemkv", here.to_str().unwrap()]);
}

#[test]
fn open_disc_is_blocked_mid_rip_like_open_and_cancel_is_never_a_menu_row() {
    let od = gating_cmd(&MenuAction::OpenDisc).unwrap();
    assert!(crate::ui::blocked_while_running(&od));
    assert!(action_name_for(&MenuAction::Cmd(Cmd::Cancel)).is_none());
    assert!(gating_cmd(&MenuAction::StandardCopy).is_none());
    // The log stays usable while ripping.
    let tl = gating_cmd(&MenuAction::Cmd(Cmd::ToggleLog)).unwrap();
    assert!(!crate::ui::blocked_while_running(&tl));
}

#[test]
fn accelerators_are_spelled_the_way_gtk_parses_them() {
    assert_eq!(accel_string(&Accel::primary("o")), "<Primary>o");
    assert_eq!(
        accel_string(&Accel::primary_shift("A")),
        "<Primary><Shift>a"
    );
    assert_eq!(accel_string(&Accel::primary(",")), "<Primary>comma");
    assert_eq!(accel_string(&Accel::bare("F1")), "F1");
}

#[test]
fn every_layout_accelerator_is_a_well_formed_gtk_string() {
    for group in menu_layout(false) {
        for entry in group.entries {
            let MenuEntry::Item(mi) = entry else { continue };
            let Some(a) = mi.accel else { continue };
            let s = accel_string(&a);
            let key = s.rsplit('>').next().unwrap();
            assert!(
                key.chars().all(|c| c.is_ascii_alphanumeric()),
                "{s} would not parse as a GTK accelerator"
            );
        }
    }
}

#[test]
fn the_format_rows_are_every_offered_format_in_order() {
    let groups = crate::ui::output_formats(true, true);
    let labels = flat_format_labels(&groups);
    let flat: Vec<&str> = groups.iter().flatten().copied().collect();
    assert_eq!(labels.len(), flat.len());
    for (label, canon) in labels.iter().zip(flat) {
        assert_eq!(crate::ui::format_from_label(label, true, true), Some(canon));
    }
}

#[test]
fn page_names_are_distinct_and_only_rip_pages_hand_the_log_the_height() {
    let pages = [Page::Empty, Page::Titles, Page::Progress, Page::Result];
    let mut names: Vec<_> = pages.iter().map(|p| page_name(*p)).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), 4);
    assert!(!log_fills(Page::Titles) && !log_fills(Page::Empty));
    assert!(log_fills(Page::Progress) && log_fills(Page::Result));
}

fn row(i: usize, depth: u8, t: &str) -> Row {
    Row {
        index: i,
        depth,
        type_s: t.into(),
        desc: format!("d{i}"),
        length: String::new(),
        size: String::new(),
        lang: String::new(),
        item: String::new(),
        format: String::new(),
        notes: String::new(),
        check: Some(Check::Off),
        check_enabled: true,
    }
}

#[test]
fn the_tree_shape_follows_the_core_parent_walk() {
    let rows = vec![
        row(0, 0, "Disc"),
        row(1, 1, "Title"),
        row(2, 2, "Audio"),
        row(3, 1, "Title"),
    ];
    let (roots, kids) = crate::ui::tree_shape(&rows);
    assert_eq!(roots, vec![0]);
    assert_eq!(kids[0], vec![1, 3]);
    assert_eq!(kids[1], vec![2]);
    assert!(kids[2].is_empty() && kids[3].is_empty());
}

#[test]
fn row_titles_drop_the_label_column_colon() {
    assert_eq!(row_title("Default output :"), "Default output");
    assert_eq!(row_title("Sortie par défaut\u{a0}:"), "Sortie par défaut");
    assert_eq!(row_title("出力："), "出力");
    assert_eq!(row_title("No colon"), "No colon");
}

#[test]
fn settings_dropdowns_round_trip_their_stored_value() {
    for key in [
        "container",
        "selection",
        "rip_mode",
        "key_source",
        "log_level",
        "language",
    ] {
        let opts = settings_options(key);
        assert!(!opts.is_empty(), "{key} has no options");
        for (i, (canon, _)) in opts.iter().enumerate() {
            assert_eq!(option_index(&opts, canon), i as u32, "{key}/{canon}");
        }
        assert_eq!(option_index(&opts, "__not_offered__"), 0);
    }
}

#[test]
fn a_stored_language_off_the_curated_list_still_gets_a_row() {
    let codes = lang_picker_codes("deu,zz9");
    assert_eq!(codes.len(), crate::ui::PICKER_LANGUAGES.len() + 1);
    assert_eq!(codes.last().map(String::as_str), Some("zz9"));
    assert_eq!(
        lang_picker_codes("").len(),
        crate::ui::PICKER_LANGUAGES.len()
    );
}
