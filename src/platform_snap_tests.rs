use super::snap::rebase;
use std::path::Path;

const CURRENT: &str = "/home/a/snap/freemkv/19";

fn moved(path: &str) -> Option<String> {
    rebase(path, Some(Path::new(CURRENT)))
}

// freemkv#120: a keydb path saved under revision 12 follows the data to revision 19.
#[test]
fn a_path_under_an_earlier_revision_moves_to_the_current_one() {
    assert_eq!(
        moved("/home/a/snap/freemkv/12/.local/share/freemkv/keydb.cfg").as_deref(),
        Some("/home/a/snap/freemkv/19/.local/share/freemkv/keydb.cfg")
    );
    assert_eq!(
        moved("/home/a/snap/freemkv/12/Videos").as_deref(),
        Some("/home/a/snap/freemkv/19/Videos")
    );
    assert_eq!(
        moved("/home/a/snap/freemkv/x2").as_deref(),
        Some("/home/a/snap/freemkv/19"),
        "a local-install revision dir itself"
    );
}

#[test]
fn paths_outside_another_revision_are_left_alone() {
    for path in [
        "/home/a/snap/freemkv/19/.local/share/freemkv/keydb.cfg",
        "/home/a/snap/freemkv/common/keydb.cfg",
        "/home/a/snap/freemkv/current/keydb.cfg",
        "/home/a/snap/otherapp/12/keydb.cfg",
        "/home/a/Videos",
        "/media/disk/rips",
        "",
    ] {
        assert_eq!(moved(path), None, "{path}");
    }
}

#[test]
fn outside_a_snap_nothing_moves() {
    let path = "/home/a/snap/freemkv/12/keydb.cfg";
    assert_eq!(rebase(path, None), None);
    assert_eq!(rebase(path, Some(Path::new("relative/19"))), None);
}
