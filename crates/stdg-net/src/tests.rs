use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::sync::Arc;

use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};

use super::*;

fn url(s: &str) -> Result<ServerUrl, ServerUrlError> {
    ServerUrl::try_from(s)
}

#[test]
fn urls_need_an_http_scheme_and_a_host() {
    assert_eq!(url("https://h/").unwrap().as_str(), "https://h");
    assert_eq!(
        ServerUrl::parse(" http://h:3000/base// ", HttpPolicy::AllowHttp)
            .unwrap()
            .as_str(),
        "http://h:3000/base"
    );
    assert!(matches!(url("ftp://h"), Err(ServerUrlError::Scheme(_))));
    assert!(matches!(url("h:3000"), Err(ServerUrlError::Scheme(_))));
    assert!(matches!(url("HTTPS://h"), Err(ServerUrlError::Scheme(_))));
    assert!(matches!(url("https://"), Err(ServerUrlError::NoHost(_))));
    assert!(matches!(url("https:///x"), Err(ServerUrlError::NoHost(_))));
    assert!(matches!(
        url("https://h?x=1"),
        Err(ServerUrlError::Invalid(_))
    ));
    assert!(matches!(
        url("https://a b"),
        Err(ServerUrlError::Invalid(_))
    ));
    assert_eq!("https://h".parse::<ServerUrl>(), url("https://h"));
}

#[test]
fn joins_paths_with_one_slash_and_keeps_absolute_urls() {
    let base = url("https://h/stdg/").unwrap();
    assert_eq!(base.join("/cdn/a.jpg"), "https://h/stdg/cdn/a.jpg");
    assert_eq!(base.join("healthz"), "https://h/stdg/healthz");
    assert_eq!(base.join("https://o/x.jpg"), "https://o/x.jpg");
}

#[test]
fn plain_http_is_refused_except_for_this_machine() {
    for ok in [
        "https://games.example.org",
        "http://localhost",
        "http://LOCALHOST:3000/x",
        "http://127.0.0.1:3999",
        "http://[::1]:3000",
    ] {
        assert!(url(ok).is_ok(), "{ok}");
    }
    for refused in [
        "http://example.org",
        "http://localhost.example.org",
        "http://127.0.0.2",
        "http://192.168.1.2:3000",
    ] {
        assert!(
            matches!(url(refused), Err(ServerUrlError::Insecure(_))),
            "{refused}"
        );
        assert!(ServerUrl::parse(refused, HttpPolicy::AllowHttp).is_ok());
    }
    let message = url("http://example.org").unwrap_err().to_string();
    assert!(message.contains("STDG_ALLOW_HTTP=1"), "{message}");
}

#[test]
fn credentials_cannot_hide_the_real_host() {
    assert!(matches!(
        url("http://localhost@evil.example"),
        Err(ServerUrlError::Invalid(_))
    ));
    assert!(matches!(
        url("https://user:pw@h"),
        Err(ServerUrlError::Invalid(_))
    ));
    // An `@` in the path is fine.
    assert!(url("https://h/a@b").is_ok());
}

#[test]
fn hosts_lose_port_and_brackets() {
    assert_eq!(url("https://h:8443/x").unwrap().host(), "h");
    assert_eq!(url("http://[::1]:3000").unwrap().host(), "::1");
}

#[test]
fn only_one_allows_http() {
    assert_eq!(HttpPolicy::from_value(Some("1")), HttpPolicy::AllowHttp);
    assert_eq!(HttpPolicy::from_value(Some(" 1 ")), HttpPolicy::AllowHttp);
    for other in [None, Some(""), Some("0"), Some("yes"), Some("true")] {
        assert_eq!(HttpPolicy::from_value(other), HttpPolicy::HttpsOnly);
    }
}

/// A CA, and a certificate for 127.0.0.1 it signed with its key.
struct TestPki {
    ca_pem: String,
    leaf: rustls::pki_types::CertificateDer<'static>,
    leaf_key: rustls::pki_types::PrivateKeyDer<'static>,
}

fn test_pki() -> TestPki {
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = CertifiedIssuer::self_signed(ca_params, KeyPair::generate().unwrap()).unwrap();
    let leaf_key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec!["127.0.0.1".to_owned()])
        .unwrap()
        .signed_by(&leaf_key, &ca)
        .unwrap();
    TestPki {
        ca_pem: ca.pem(),
        leaf: leaf.der().clone(),
        leaf_key: rustls::pki_types::PrivateKeyDer::Pkcs8(leaf_key.serialize_der().into()),
    }
}

fn write(dir: &tempfile::TempDir, name: &str, content: &str) -> PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, content).unwrap();
    path
}

#[test]
fn ca_files_may_hold_several_certificates() {
    let dir = tempfile::tempdir().unwrap();
    let one = test_pki().ca_pem;
    let two = format!("{one}\n{}", test_pki().ca_pem);
    assert_eq!(
        load_ca(&write(&dir, "one.crt", &one), "test")
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        load_ca(&write(&dir, "two.crt", &two), "test")
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn bad_ca_files_are_clear_errors() {
    let dir = tempfile::tempdir().unwrap();
    let missing = load_ca(&dir.path().join("absent.crt"), "$STDG_SERVER_CA").unwrap_err();
    assert!(matches!(missing, CaError::Read { .. }));
    let message = missing.to_string();
    assert!(
        message.contains("$STDG_SERVER_CA") && message.contains("absent.crt"),
        "{message}"
    );

    let empty = load_ca(&write(&dir, "empty.crt", "not a cert\n"), "x").unwrap_err();
    assert!(matches!(empty, CaError::NoCertificate { .. }), "{empty}");

    let broken = "-----BEGIN CERTIFICATE-----\n@@@\n-----END CERTIFICATE-----\n";
    let broken = load_ca(&write(&dir, "broken.crt", broken), "x").unwrap_err();
    assert!(matches!(broken, CaError::Parse { .. }), "{broken}");
}

#[test]
fn the_root_store_gains_the_extra_ca() {
    let dir = tempfile::tempdir().unwrap();
    let ca = load_ca(&write(&dir, "ca.crt", &test_pki().ca_pem), "test").unwrap();
    let base = root_store(&[]).len();
    assert!(base > 100, "Mozilla's roots: {base}");
    assert_eq!(root_store(&ca).len(), base + 1);
    assert_eq!(root_certs(&ca).len(), root_certs(&[]).len() + 1);
}

/// Answers `ok` over TLS to `connections` clients, with `pki`'s leaf.
fn tls_server(pki: &TestPki, connections: usize) -> u16 {
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(crypto_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![pki.leaf.clone()], pki.leaf_key.clone_key())
        .unwrap();
    let config = Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().take(connections) {
            let Ok(stream) = stream else { continue };
            let Ok(conn) = rustls::ServerConnection::new(config.clone()) else {
                continue;
            };
            let mut tls = rustls::StreamOwned::new(conn, stream);
            let mut request = [0u8; 1024];
            // A client refusing the certificate ends the handshake here.
            if tls.read(&mut request).is_err() {
                continue;
            }
            let _ = tls
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
            let _ = tls.flush();
        }
    });
    port
}

#[test]
fn an_agent_trusts_a_server_signed_by_the_extra_ca_only() {
    let pki = test_pki();
    let dir = tempfile::tempdir().unwrap();
    let ca = load_ca(&write(&dir, "ca.crt", &pki.ca_pem), "test").unwrap();
    let port = tls_server(&pki, 2);
    let url = format!("https://127.0.0.1:{port}/healthz");
    let timeout = Duration::from_secs(10);

    assert!(
        http_agent(timeout, &[]).get(&url).call().is_err(),
        "an unknown CA must be refused"
    );
    let mut response = http_agent(timeout, &ca).get(&url).call().unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.body_mut().read_to_string().unwrap(), "ok");
}
