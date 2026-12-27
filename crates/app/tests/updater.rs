//! Tauri's updater, as Nightcap drives it, against a feed server on this machine: which feed each channel
//! reads, that nothing is downgraded, and that only a file signed with the key is installed.
//!
//! The fixtures were signed with a throwaway key (`tauri signer generate` and `sign`); its private half
//! was not kept.
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use nightcap::update::plugin::PluginSource;
use nightcap::update::{Package, Source};
use tauri::test::{MockRuntime, mock_builder, mock_context, noop_assets};

const APPIMAGE: &[u8] = include_bytes!("fixtures/update.AppImage");
const SIGNATURE: &str = include_str!("fixtures/update.AppImage.sig");
const PUBKEY: &str = include_str!("fixtures/update.pub");

/// Serves `latest.json`, `beta.json` and the release's file, and remembers what was asked for.
struct Server {
    url: String,
    asked: Arc<Mutex<Vec<String>>>,
}

fn serve(latest: &str, beta: &str, file: &'static [u8]) -> Server {
    serve_feeds(latest, Some(beta), file)
}

/// `beta` None: there is no `beta.json`, as before the first release is published.
fn serve_feeds(latest: &str, beta: Option<&str>, file: &'static [u8]) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let feed = |version: &str| {
        let release = serde_json::json!({ "url": format!("{url}/update.AppImage"), "signature": SIGNATURE.trim() });
        serde_json::json!({ "version": version, "platforms": { "linux-x86_64": release } }).to_string().into_bytes()
    };
    let (latest, beta) = (feed(latest), beta.map(feed));
    let asked = Arc::new(Mutex::new(vec![]));
    let seen = asked.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let request = lines.next().unwrap().unwrap();
            while lines.next().is_some_and(|line| !line.unwrap().is_empty()) {}
            let path = request.split(' ').nth(1).unwrap().to_owned();
            let (status, body) = match path.as_str() {
                "/latest.json" => ("200 OK", &latest[..]),
                "/beta.json" => beta.as_deref().map_or(("404 Not Found", &b""[..]), |beta| ("200 OK", beta)),
                _ => ("200 OK", file),
            };
            seen.lock().unwrap().push(path);
            let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
        }
    });
    Server { url, asked }
}

/// An installed Nightcap of `version`, its AppImage a file in `dir`.
fn installed(
    version: &str,
    server: &Server,
    dir: &tempfile::TempDir,
) -> (tauri::App<MockRuntime>, PluginSource<MockRuntime>) {
    let mut context = mock_context(noop_assets());
    context.package_info_mut().version = version.parse().unwrap();
    let config = serde_json::json!({ "pubkey": PUBKEY.trim(), "dangerousInsecureTransportProtocol": true });
    context.config_mut().plugins.0.insert("updater".into(), config);
    let app = mock_builder().plugin(tauri_plugin_updater::Builder::new().build()).build(context).unwrap();
    let appimage = dir.path().join("Nightcap.AppImage");
    std::fs::write(&appimage, b"\x7fELF the installed one").unwrap();
    let source = PluginSource::new(app.handle().clone(), Some(server.url.clone())).replacing(appimage);
    (app, source)
}

fn found(source: &PluginSource<MockRuntime>, beta: bool) -> Option<Arc<dyn Package>> {
    source.check(beta).unwrap()
}

#[test]
fn each_channel_reads_its_own_feed() {
    let server = serve("0.3.0", "0.4.0-beta.1", APPIMAGE);
    let dir = tempfile::tempdir().unwrap();
    let (_app, source) = installed("0.2.0", &server, &dir);
    assert_eq!(found(&source, false).unwrap().version(), "0.3.0");
    assert_eq!(found(&source, true).unwrap().version(), "0.4.0-beta.1");
    assert_eq!(*server.asked.lock().unwrap(), ["/latest.json", "/beta.json"]);
}

#[test]
fn without_a_beta_feed_beta_updates_offers_the_release() {
    let server = serve_feeds("0.3.0", None, APPIMAGE);
    let dir = tempfile::tempdir().unwrap();
    let (_app, source) = installed("0.1.0", &server, &dir);
    assert_eq!(found(&source, true).unwrap().version(), "0.3.0");
    assert_eq!(*server.asked.lock().unwrap(), ["/beta.json", "/latest.json"]);
}

#[test]
fn an_installed_beta_is_never_downgraded() {
    let server = serve("0.2.0", "0.3.0-beta.1", APPIMAGE);
    let dir = tempfile::tempdir().unwrap();
    let (_app, source) = installed("0.3.0-beta.1", &server, &dir);
    assert!(found(&source, false).is_none());
    assert!(found(&source, true).is_none());
}

#[test]
fn a_signed_release_replaces_the_appimage() {
    let server = serve("0.3.0", "0.3.0", APPIMAGE);
    let dir = tempfile::tempdir().unwrap();
    let (_app, source) = installed("0.2.0", &server, &dir);
    let package = found(&source, false).unwrap();
    let bytes = package.download().unwrap();
    package.install(&bytes).unwrap();
    assert_eq!(std::fs::read(dir.path().join("Nightcap.AppImage")).unwrap(), APPIMAGE);
}

#[test]
fn a_file_that_the_key_didnt_sign_is_refused() {
    let server = serve("0.3.0", "0.3.0", b"\x7fELF somebody else's");
    let dir = tempfile::tempdir().unwrap();
    let (_app, source) = installed("0.2.0", &server, &dir);
    let package = found(&source, false).unwrap();
    assert!(package.download().is_err());
    assert!(package.install(b"\x7fELF somebody else's").is_err());
    assert_eq!(std::fs::read(dir.path().join("Nightcap.AppImage")).unwrap(), b"\x7fELF the installed one");
}
