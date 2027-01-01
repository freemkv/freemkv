//! One request to the REAL key server for a host certificate, through the sources a drive's
//! scan asks. qa.yml's `plan-media` runs it; every request costs quota.
//!
//! Nothing here may print the certificate, the private key, the token or the URL: compare
//! them to a bool and fail with fixed text.

use freemkv_unlock::{HostCert, aacs1_host_cert_fault};

fn setting(name: &str) -> String {
    match std::env::var(name) {
        Ok(value) if !value.trim().is_empty() => value,
        _ => panic!("{name} is unset or empty, so the key server was not asked"),
    }
}

#[test]
#[ignore = "asks the real key server, which costs quota; needs FMKV_KEY_URL and FMKV_KEY_AUTH"]
fn the_key_server_gives_one_valid_host_certificate() {
    let (url, token) = (setting("FMKV_KEY_URL"), setting("FMKV_KEY_AUTH"));
    assert!(
        freemkv_keysources::clean_pasted(&url).ends_with("/decode"),
        "FMKV_KEY_URL does not end in /decode, so the app asks no host certificate of it"
    );
    // For a failure: only the events with an HTTP status or an error code, which hold no secret.
    tracing_subscriber::fmt()
        .with_env_filter(
            "off,freemkv::keysource[{http_status}]=info,freemkv::keysource[{error_code}]=warn",
        )
        .with_ansi(false)
        .with_test_writer()
        .init();

    let sources = freemkv::rip_keys::cert_sources(&freemkv_engine::KeyParams {
        key_url: Some(url),
        key_auth: Some(token),
        online_only: true,
        ..Default::default()
    });
    let [source] = &sources[..] else {
        panic!("the app refuses FMKV_KEY_URL: not https, or no usable host");
    };
    let certs = source.host_certs_with_halt(None, None).unwrap_or_default();
    // Ends here without one: after a failed request, a second ask would be a second request.
    let [cert] = &certs[..] else {
        panic!(
            "the key server gave no host certificate; the log above has its HTTP status, if it answered"
        );
    };

    let fault = aacs1_host_cert_fault(&HostCert {
        private_key: cert.private_key,
        certificate: cert.certificate.clone(),
        private_key_v2: None,
        certificate_v2: None,
    });
    if let Some(check) = fault {
        panic!("the key server's host certificate fails this check: {check}");
    }

    // From memory: the source keeps a received certificate for the rest of the day.
    let again = source.host_certs_with_halt(None, None).unwrap_or_default();
    let same = matches!(&again[..], [c] if c.certificate == cert.certificate
        && c.private_key == cert.private_key);
    assert!(same, "a second ask did not give the same certificate");
}
