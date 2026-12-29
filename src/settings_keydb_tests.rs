use super::install_keydb;

const KEYDB: &[u8] =
    b"0x1111111111111111111111111111111111111111 = Test | V | 0x22222222222222222222222222222222\n";

#[test]
fn installing_keydb_creates_its_writable_data_directory() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("data/freemkv/keydb.cfg");
    install_keydb(KEYDB, path.to_str().unwrap()).unwrap();
    assert_eq!(std::fs::read(path).unwrap(), KEYDB);
}

#[test]
fn write_failure_keeps_destination_and_action_in_translated_error() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("keydb.cfg");
    std::fs::create_dir(&path).unwrap();
    let error = install_keydb(KEYDB, path.to_str().unwrap()).unwrap_err();
    assert!(error.contains(path.to_str().unwrap()), "{error}");
    assert!(error.contains("directory write permissions"), "{error}");
    assert!(path.is_dir());
}

#[test]
fn invalid_keydb_does_not_claim_a_permissions_problem() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("keydb.cfg");
    let error = install_keydb(b"not a key database", path.to_str().unwrap()).unwrap_err();
    assert!(!error.contains("permissions"), "{error}");
    assert!(!path.exists());
}

#[test]
fn keydb_status_reports_presence_and_age() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("keydb.cfg");
    let mut s = super::Settings {
        keydb_path: path.display().to_string(),
        ..super::Settings::default()
    };
    let missing = s.keydb_status();
    std::fs::write(&path, vec![b'x'; 4096]).unwrap();
    let today = s.keydb_status();
    assert_ne!(today, missing);
    assert!(today.contains('4'), "{today}");
    let day = std::time::Duration::from_secs(86_400);
    let f = std::fs::File::options().write(true).open(&path).unwrap();
    for ago in [day + day / 2, day * 5] {
        f.set_modified(std::time::SystemTime::now() - ago).unwrap();
        let older = s.keydb_status();
        assert_ne!(older, today, "{older}");
    }
    s.keydb_path = temp.path().join("none.cfg").display().to_string();
    assert_eq!(s.keydb_status(), missing);
}

// A one-request server on a loopback port that answers `reply`; the keydb URL it serves.
fn serving(reply: Vec<u8>) -> (String, std::thread::JoinHandle<()>) {
    use std::io::{Read as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/keydb.cfg", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let (mut head, mut byte) = (Vec::new(), [0u8; 1]);
        while !head.ends_with(b"\r\n\r\n") && sock.read(&mut byte).is_ok_and(|n| n == 1) {
            head.push(byte[0]);
        }
        let _ = sock.write_all(&reply);
    });
    (url, server)
}

fn reply(status: &str, body: &[u8]) -> Vec<u8> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    [head.as_bytes(), body].concat()
}

// What the app shows when the download itself failed with `code`: its catalog text too, with
// the error's own data in it, as the CLI shows.
fn download_failed(code: u16, detail: &str) -> String {
    let text = crate::strings::error_message_with(u32::from(code), detail);
    assert!(text.contains(detail) && text.len() > detail.len(), "{text}");
    crate::strings::fmt_or(
        "gui.log.keydb_download_failed",
        "Download failed: {error}",
        &[("error", &format!("E{code} {text}"))],
    )
}

// A server that answers, but not with a keydb: an error page, nothing at all, or junk. The
// keydb already installed stays as it was, and the message says which it was.
#[test]
fn a_reply_that_is_no_keydb_never_replaces_the_installed_one() {
    let temp = tempfile::tempdir().unwrap();
    let dest = temp.path().join("keydb.cfg");
    std::fs::write(&dest, KEYDB).unwrap();
    let update = |bytes: Vec<u8>| {
        let (url, server) = serving(bytes);
        let refused = super::update_keydb(&url, dest.to_str().unwrap()).unwrap_err();
        server.join().unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), KEYDB, "{refused}");
        refused
    };
    // An error page that would parse as a keydb is still an error.
    assert_eq!(
        update(reply("500 Internal Server Error", KEYDB)),
        download_failed(libfreemkv::error::E_KEYDB_HTTP, "500")
    );
    assert_eq!(
        update(reply("200 OK", b"")),
        crate::strings::get_or("gui.log.keydb_download_empty", "Download was empty")
    );
    let junk = update(reply("200 OK", b"<html>not a key database</html>"));
    let invalid = libfreemkv::error::E_KEYDB_INVALID;
    let why = crate::strings::error_message(u32::from(invalid));
    assert!(junk.contains(&format!("E{invalid} {why}")), "{junk}");
    assert_ne!(
        junk,
        crate::strings::get_or("gui.log.keydb_download_empty", "Download was empty")
    );
    // The same server answering with a keydb does install it.
    let other = [KEYDB, KEYDB].concat();
    let (url, server) = serving(reply("200 OK", &other));
    super::update_keydb(&url, dest.to_str().unwrap()).unwrap();
    server.join().unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), other);
}

#[test]
fn update_keydb_refuses_a_missing_url_or_destination_and_a_failed_download() {
    let no_url = super::update_keydb("  ", "/tmp/k.cfg").unwrap_err();
    let no_path = super::update_keydb("https://example.com/k", " ").unwrap_err();
    assert_ne!(no_url, no_path);
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let temp = tempfile::tempdir().unwrap();
    let dest = temp.path().join("keydb.cfg");
    let url = format!("http://127.0.0.1:{port}/keydb.cfg");
    assert_eq!(
        super::update_keydb(&url, dest.to_str().unwrap()).unwrap_err(),
        download_failed(
            libfreemkv::error::E_KEYDB_CONNECT,
            &format!("127.0.0.1:{port}")
        )
    );
    assert!(!dest.exists());
}
