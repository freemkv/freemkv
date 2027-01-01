use super::{explain, fe, recovery_terminal_result};

// A recovery aborted for loss is an ERROR, never a completed rip, for
// both output kinds; a halt is an Ok cancel. Mutation caught: returning
// Ok for aborted_for_loss, or dropping halt-outranks-loss precedence.
#[test]
fn a_loss_abort_or_a_dead_drive_is_an_error_not_a_completed_rip() {
    let ended = |halted, aborted_for_loss, wedged, want_iso| {
        let result = fe::MultipassResult {
            unreadable_bytes: 3 << 20,
            pending_bytes: 0,
            good_bytes: 1 << 30,
            main_lost_ms: 0.0,
            lost_bytes: 3 << 20,
            severity: fe::DamageSeverity::Serious,
            passes: 1,
            aborted_for_loss,
            halted,
            wedged,
            complete: false,
        };
        recovery_terminal_result(&result, want_iso, "d.iso")
    };
    for want_iso in [true, false] {
        // Halt → Ok cancel, image kept. It outranks a coincident abort: "you stopped it" wins.
        for (aborted, wedged) in [(false, false), (true, false), (false, true)] {
            assert!(matches!(
                ended(true, aborted, wedged, want_iso),
                Some(Ok(_))
            ));
        }
        // Loss abort, or a drive that stopped answering → Err that names the loss and the image.
        for (aborted, wedged) in [(true, false), (false, true)] {
            let said = ended(false, aborted, wedged, want_iso).expect("terminal");
            let said = said.expect_err("no completed rip");
            assert!(said.contains("d.iso") && said.contains("3.0"), "{said}");
            assert_eq!(said.contains("run again to resume"), wedged, "{said}");
        }
        // Neither terminal → proceed to the normal write/mux path.
        assert!(ended(false, false, false, want_iso).is_none());
    }
}

// explain must equal what the CLI renders for the same error.E<code> key
// (GUI/CLI parity). Mutation caught: reverting to hard-coded English
// arms, or a placeholder-carrying code (E7022's {hash}) leaking `{…}`.
#[test]
fn explain_localizes_through_the_catalog() {
    // Routed codes equal the catalog string the CLI uses for the same key.
    for code in [9048u16, 7028, 7029, 7030, 6013] {
        assert_eq!(
            explain(code),
            crate::strings::error_message(u32::from(code)),
            "E{code} must render from the catalog, not hard-coded English"
        );
    }
    // E7022 names the disc by a hash the GUI lacks: its argument-free sibling.
    // A keydb that cannot be read is not a missing key, so E8005 keeps its text.
    for (code, text) in [(7022u16, 7018), (8005, 8005)] {
        let msg = explain(code);
        assert_eq!(msg, crate::strings::error_message(text));
        assert!(!msg.contains('{'), "E{code} leaked a placeholder: {msg}");
    }
    // An unknown code keeps its number for a bug report, no placeholder.
    let unknown = explain(4242);
    assert!(unknown.contains("4242"), "{unknown}");
    assert!(!unknown.contains('{'), "{unknown}");
}
