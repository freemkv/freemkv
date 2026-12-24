//! A host name, not a literal, goes through the bounded resolver thread.
use super::resolve_and_guard;

// Loopback is allowed (`is_blocked_ip`: only addresses nothing can answer on are refused), so
// a keydb served on this machine by name is fetched.
#[test]
fn a_named_host_is_resolved_on_the_bounded_resolver() {
    let addrs = resolve_and_guard("http://localhost:8080/keydb.cfg")
        .unwrap_or_else(|e| panic!("localhost was refused: {e}"));
    assert!(!addrs.is_empty());
    assert!(
        addrs
            .iter()
            .all(|a| a.port() == 8080 && a.ip().is_loopback()),
        "{addrs:?}"
    );
}
