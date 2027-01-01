//! Daemon helpers with no process-wide side effects: the health probe, the KEYDB fetch
//! logging, bounded child waits, chown and the NFS mount fallbacks.
use super::*;
use std::io::{Read, Write};

// A one-shot HTTP listener answering every request with `reply`.
fn serve(reply: &'static [u8]) -> (u16, std::thread::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let h = std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let mut buf = [0u8; 1024];
        let _ = sock.read(&mut buf);
        let _ = sock.write_all(reply);
    });
    (port, h)
}

// A port nothing listens on: bound, then released.
fn closed_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

#[test]
fn the_health_probe_passes_only_on_a_200_status_line() {
    let (port, h) = serve(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
    assert_eq!(probe_health(port), 0);
    h.join().unwrap();
    let (port, h) = serve(b"HTTP/1.0 200 OK\r\n\r\n");
    assert_eq!(probe_health(port), 0);
    h.join().unwrap();
    let (port, h) = serve(b"HTTP/1.1 503 Service Unavailable\r\n\r\n");
    assert_eq!(probe_health(port), 1);
    h.join().unwrap();
    // EOF before a full status line.
    let (port, h) = serve(b"HTTP/1");
    assert_eq!(probe_health(port), 1);
    h.join().unwrap();
    assert_eq!(probe_health(closed_port()), 1);
}

fn keydb_cfg(path: &std::path::Path) -> std::sync::RwLock<config::Config> {
    std::sync::RwLock::new(config::Config {
        keydb_path: Some(path.to_string_lossy().into_owned()),
        ..config::Config::default()
    })
}

const KEYDB_OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 42\r\nConnection: close\r\n\r\n\
      0xDEADBEEFDEADBEEFDEADBEEFDEADBEEF = Test\n";

// One tick against a server that answers `reply`; the wait it asks for.
fn tick(cfg: &std::sync::RwLock<config::Config>, reply: &'static [u8]) -> Duration {
    let (port, h) = serve(reply);
    cfg.write().unwrap().keydb_url = format!("http://127.0.0.1:{port}/k");
    let wait = keydb_tick(cfg);
    h.join().unwrap();
    wait
}

// A first fetch that fails is tried again soon, not a day later; a restart goes by the
// file's own date, so a server restarted daily still refreshes it.
#[test]
fn keydb_is_fetched_when_missing_or_a_day_old() {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("keydb.cfg");
    let cfg = keydb_cfg(&dest);
    let gone = b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n";
    assert_eq!(tick(&cfg, gone), KEYDB_RETRY);
    assert!(!dest.exists());
    assert_eq!(tick(&cfg, KEYDB_OK), DAILY);
    assert!(dest.is_file());
    // An hour old: not fetched (nothing listens any more), due in the day's other 23 hours.
    let age = |hours: u64| {
        let file = std::fs::File::options().append(true).open(&dest).unwrap();
        let at = std::time::SystemTime::now() - Duration::from_secs(hours * 3600);
        file.set_modified(at).unwrap();
    };
    age(1);
    let wait = keydb_tick(&cfg);
    assert!(
        wait <= Duration::from_secs(23 * 3600) && wait > KEYDB_RETRY,
        "{wait:?}"
    );
    age(25);
    assert_eq!(keydb_tick(&cfg), KEYDB_RETRY, "a day old and unreachable");
    assert_eq!(tick(&cfg, KEYDB_OK), DAILY);
    cfg.write().unwrap().keydb_url.clear();
    assert_eq!(keydb_tick(&cfg), DAILY);
    // A save under a regular file cannot create its directory.
    let blocked = keydb_cfg(&dest.join("sub").join("keydb.cfg"));
    assert_eq!(tick(&blocked, KEYDB_OK), KEYDB_RETRY);
}

#[cfg(unix)]
#[test]
fn wait_bounded_returns_a_quick_exit_and_kills_a_slow_child() {
    let quick = std::process::Command::new("true").spawn().unwrap();
    let st = wait_bounded(quick, Duration::from_secs(10)).expect("exited in time");
    assert!(st.success());
    let slow = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let t = Instant::now();
    assert!(wait_bounded(slow, Duration::from_millis(200)).is_none());
    assert!(t.elapsed() < Duration::from_secs(10));
}

#[cfg(unix)]
#[test]
fn own_tree_leaves_mounts_and_symlink_targets_alone() {
    use std::os::unix::fs::MetadataExt as _;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("tree");
    std::fs::create_dir_all(root.join("a/b")).unwrap();
    std::fs::create_dir(root.join("output")).unwrap();
    std::os::unix::fs::symlink("/", root.join("link")).unwrap();
    let me = std::fs::metadata(&root).unwrap();
    own_tree(&root, me.uid(), me.gid(), "").expect("already owned right: nothing to do");
    // Only root may give files away, so for others each entry reached is a refusal.
    let mounts = format!("nas:/x {} nfs rw 0 0\n", root.join("output").display());
    let (uid, gid) = (me.uid() + 1, me.gid());
    let given = own_tree(&root, uid, gid, &mounts);
    let owner = |name: &str| std::fs::symlink_metadata(root.join(name)).unwrap().uid();
    assert_eq!(owner("output"), me.uid());
    assert_ne!(std::fs::metadata("/").unwrap().uid(), uid);
    match me.uid() {
        0 => assert_eq!((owner("a/b"), owner("link")), (uid, uid)),
        _ => assert!(given.is_err()),
    }
    assert!(own_tree(&tmp.path().join("missing"), uid, gid, "").is_err());
}

// Others' ids need root, which a test run has not; the image build checks those.
#[cfg(target_os = "linux")]
#[test]
fn new_files_belong_to_the_configured_owner() {
    use std::os::unix::fs::MetadataExt as _;
    let tmp = tempfile::tempdir().unwrap();
    let me = std::fs::metadata(tmp.path()).unwrap();
    let root = me.uid() == 0;
    let (uid, gid) = if root {
        (12345, 12346)
    } else {
        (me.uid(), me.gid())
    };
    let file = tmp.path().join("made");
    // The ids are per thread: this one's are left as they are.
    let made = file.clone();
    std::thread::spawn(move || {
        own_new_files(uid, gid).unwrap();
        // A later thread inherits them, and still writes into another's 0700 folder.
        std::thread::spawn(move || std::fs::write(made, b"x").unwrap()).join()
    })
    .join()
    .unwrap()
    .unwrap();
    let made = std::fs::metadata(&file).unwrap();
    assert_eq!((made.uid(), made.gid()), (uid, gid));
    if !root {
        let refused = std::thread::spawn(move || own_new_files(uid + 1, gid).is_err());
        assert!(
            refused.join().unwrap(),
            "an id that was not taken is reported"
        );
    }
}

#[cfg(unix)]
#[test]
fn owner_numbers_are_checked() {
    let id = |raw: &str| env_number("PUID", Some(raw.into()), 10, u32::MAX - 1);
    assert_eq!(
        (id("1000"), id(" 99 "), id("0")),
        (Some(1000), Some(99), Some(0))
    );
    for bad in ["", "abc", "-1", "+1", "1000:1000", "4294967295"] {
        assert_eq!(id(bad), None, "{bad:?}");
    }
    let mask = |raw: &str| env_number("UMASK", Some(raw.into()), 8, 0o777);
    assert_eq!((mask("022"), mask("0002")), (Some(0o022), Some(0o002)));
    assert_eq!((mask("088"), mask("7777")), (None, None));
}

#[test]
fn is_mountpoint_agrees_with_the_mount_table() {
    let table = mount_table().unwrap_or_default();
    assert_eq!(is_mountpoint("/"), listed_in(&table, "/"));
    assert!(!is_mountpoint("/fmkv-surely-not-mounted"));
}

#[cfg(unix)]
#[test]
fn an_unmountable_share_reports_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let share = NfsShare {
        source: "127.0.0.1:/fmkv-no-such-export".into(),
        mountpoint: tmp.path().display().to_string(),
        opts: "vers=4.1,soft,timeo=1,retrans=0,retry=0".into(),
    };
    assert!(!mount_nfs(&share));
    assert!(!remount_nfs(&share, false));
    // Not mounted, so the lazy unmount fails and no mount is attempted.
    assert!(!remount_nfs(&share, true));
}
