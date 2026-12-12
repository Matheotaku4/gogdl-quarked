//! End-to-end install against a local fake GOG content system.

use flate2::write::ZlibEncoder;
use flate2::Compression;
use gogdl_core::{DlcSelection, Endpoints, GogClient, GogOptions, InstallRequest, NoopProgress};
use md5::{Digest, Md5};
use serde_json::json;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

struct TestServer {
    base: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl TestServer {
    fn start<F>(build_routes: F) -> Self
    where
        F: FnOnce(&str) -> HashMap<String, (String, Vec<u8>)>,
    {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let routes = Arc::new(build_routes(&base));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = handle_connection(&mut stream, &routes);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            base,
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle_connection(
    stream: &mut TcpStream,
    routes: &HashMap<String, (String, Vec<u8>)>,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
    }
    let path = request_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .split('?')
        .next()
        .unwrap_or("/")
        .to_string();
    let (status, content_type, body) = match routes.get(&path) {
        Some((content_type, body)) => ("200 OK", content_type.as_str(), body.clone()),
        None => ("404 Not Found", "text/plain", b"missing route".to_vec()),
    };
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(&body)?;
    stream.flush()?;
    Ok(())
}

fn zlib(data: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

fn md5(data: &[u8]) -> String {
    let mut digest = Md5::new();
    digest.update(data);
    format!("{:x}", digest.finalize())
}

fn auth_file(path: &Path) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let value = json!({
        "46899977096215655": {
            "access_token": "test-access",
            "expires_in": 3600,
            "refresh_token": "test-refresh",
            "loginTime": now,
            "user_id": "42",
            "session_id": "99",
            "token_type": "bearer"
        }
    });
    std::fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
}

fn routes_for_game(
    base: &str,
    game: &[u8],
    first: &[u8],
    second: &[u8],
    manifest_name: &str,
) -> HashMap<String, (String, Vec<u8>)> {
    let game_z = zlib(game);
    let first_z = zlib(first);
    let second_z = zlib(second);
    let build_meta = json!({
        "baseProductId": "100",
        "installDirectory": "Test Game",
        "clientId": "client-id",
        "clientSecret": "client-secret",
        "buildId": "build-1",
        "versionName": "1.0",
        "depots": [{
            "productId": "100",
            "languages": ["en-US", "*"],
            "osBitness": ["64"],
            "compressedSize": 100,
            "size": 200,
            "manifest": manifest_name
        }],
        "products": [{"productId": "100", "name": "Test Game"}],
        "dependencies": []
    });
    let depot = json!({
        "depot": {"items": [
            {"type": "DepotFile", "path": "/bin/game.exe", "flags": ["executable"],
             "chunks": [{"size": game.len(), "compressedSize": game_z.len(),
                         "md5": md5(game), "compressedMd5": md5(&game_z)}]},
            {"type": "DepotFile", "path": "/data.dat",
             "chunks": [
                {"size": first.len(), "compressedSize": first_z.len(),
                 "md5": md5(first), "compressedMd5": md5(&first_z)},
                {"size": second.len(), "compressedSize": second_z.len(),
                 "md5": md5(second), "compressedMd5": md5(&second_z)}
             ]},
            {"type": "DepotFile", "path": "/empty.txt", "chunks": []},
            {"type": "DepotDirectory", "path": "/docs"},
            {"type": "DepotLink", "path": "/latest.dat", "target": "data.dat"}
        ]}
    });

    let mut routes = HashMap::from([
        (
            "/products/100/os/windows/builds".to_string(),
            (
                "application/json".to_string(),
                serde_json::to_vec(&json!({
                    "total_count": 1,
                    "items": [{
                        "build_id": "build-1", "version_name": "1.0", "branch": null,
                        "generation": 2, "link": format!("{base}/meta/build")
                    }]
                }))
                .unwrap(),
            ),
        ),
        (
            "/meta/build".to_string(),
            (
                "application/octet-stream".to_string(),
                zlib(&serde_json::to_vec(&build_meta).unwrap()),
            ),
        ),
        (
            format!("/content-system/v2/meta/01/23/{manifest_name}"),
            (
                "application/octet-stream".to_string(),
                zlib(&serde_json::to_vec(&depot).unwrap()),
            ),
        ),
        (
            "/products/100/secure_link".to_string(),
            (
                "application/json".to_string(),
                serde_json::to_vec(&json!({
                    "urls": [{
                        "url_format": format!("{base}/chunks/{{path}}"),
                        "parameters": {"path": "/cdn"}
                    }]
                }))
                .unwrap(),
            ),
        ),
        (
            "/user/data/games".to_string(),
            (
                "application/json".to_string(),
                br#"{"owned":[100]}"#.to_vec(),
            ),
        ),
    ]);
    for compressed in [&game_z, &first_z, &second_z] {
        let hash = md5(compressed);
        routes.insert(
            format!("/chunks/cdn/{}/{}/{hash}", &hash[0..2], &hash[2..4]),
            ("application/octet-stream".to_string(), compressed.clone()),
        );
    }
    routes
}

#[test]
fn installs_verifies_resumes_and_repairs() {
    let game = b"MZ-test-executable".to_vec();
    let first = b"first-half-".to_vec();
    let second = b"second-half".to_vec();
    let manifest_name = "0123456789abcdef0123456789abcdef";
    let server =
        TestServer::start(|base| routes_for_game(base, &game, &first, &second, manifest_name));
    let directory = tempfile::tempdir().unwrap();
    let auth = directory.path().join("auth.json");
    auth_file(&auth);
    let client = GogClient::with_options(GogOptions {
        auth_path: auth,
        endpoints: Endpoints {
            auth: server.base.clone(),
            embed: server.base.clone(),
            api: server.base.clone(),
            content_system: server.base.clone(),
            cdn: server.base.clone(),
            cloud: server.base.clone(),
            gameplay: server.base.clone(),
            users: server.base.clone(),
        },
        ..Default::default()
    })
    .unwrap();

    let destination = directory.path().join("games");
    let mut request = InstallRequest::new("100", &destination);
    request.dlcs = DlcSelection::default();
    let progress = NoopProgress;
    let first_report = client.install(&request, &progress).unwrap();
    assert_eq!(first_report.build_id, "build-1");
    assert_eq!(first_report.files_total, 3);

    let install = destination.join("Test Game");
    assert_eq!(std::fs::read(install.join("bin/game.exe")).unwrap(), game);
    assert_eq!(
        std::fs::read(install.join("data.dat")).unwrap(),
        [first.clone(), second.clone()].concat()
    );
    assert_eq!(std::fs::read(install.join("empty.txt")).unwrap(), b"");
    assert_eq!(
        std::fs::read_link(install.join("latest.dat")).unwrap(),
        Path::new("data.dat")
    );
    assert!(install.join("goggame-100.info").is_file());
    assert!(install.join(".gogdl-quarked/state.json").is_file());
    let mode = std::fs::metadata(install.join("bin/game.exe"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o111, 0o111);
    let info: serde_json::Value =
        serde_json::from_slice(&std::fs::read(install.join("goggame-100.info")).unwrap()).unwrap();
    assert_eq!(info["gameId"], "100");
    assert_eq!(info["playTasks"][0]["path"], "bin/game.exe");
    assert_eq!(info["playTasks"][0]["workingDir"], "bin");

    let second_report = client.install(&request, &progress).unwrap();
    assert_eq!(second_report.chunks_downloaded, 0);
    assert_eq!(second_report.bytes_written, 0);
    assert_eq!(second_report.files_unchanged, 3);

    std::fs::write(install.join("data.dat"), b"XXXXXXXXXX").unwrap();
    let repair_report = client.install(&request, &progress).unwrap();
    assert_eq!(repair_report.chunks_downloaded, 2);
    assert_eq!(
        std::fs::read(install.join("data.dat")).unwrap(),
        [first, second].concat()
    );

    // Repair hashes equal-size files and replaces only the bad chunk.
    let mut same_size = std::fs::read(install.join("data.dat")).unwrap();
    same_size[0] ^= 0xff;
    std::fs::write(install.join("data.dat"), same_size).unwrap();
    request.repair = true;
    let hashed = client.install(&request, &progress).unwrap();
    assert_eq!(hashed.chunks_downloaded, 1);
    request.repair = false;

    let verify = client.verify_install(&request).unwrap();
    assert_eq!(verify.files_ok, 3);
    assert_eq!(verify.files_missing, 0);
    assert!(verify.invalid_links.is_empty());

    // A symlink in the install tree must not let a repair write outside it.
    let outside = directory.path().join("outside.dat");
    std::fs::write(&outside, b"outside").unwrap();
    std::fs::remove_file(install.join("data.dat")).unwrap();
    std::os::unix::fs::symlink(&outside, install.join("data.dat")).unwrap();
    let error = client.install(&request, &progress).unwrap_err();
    assert!(matches!(error, gogdl_core::Error::UnsafePath(_)));
    assert_eq!(std::fs::read(&outside).unwrap(), b"outside");

    // The same applies to a symlinked parent directory.
    let outside_dir = directory.path().join("outside-dir");
    std::fs::create_dir(&outside_dir).unwrap();
    std::fs::remove_dir_all(install.join("bin")).unwrap();
    std::os::unix::fs::symlink(&outside_dir, install.join("bin")).unwrap();
    let error = client.verify_install(&request).unwrap_err();
    assert!(matches!(error, gogdl_core::Error::UnsafePath(_)));
}

#[test]
fn unsafe_depot_paths_are_rejected() {
    let manifest_name = "fedcba9876543210fedcba9876543210";
    let server = TestServer::start(|base| {
        let mut routes = routes_for_game(base, b"game", b"one", b"two", manifest_name);
        let unsafe_depot = json!({
            "depot": {"items": [
                {"type": "DepotFile", "path": "/../../etc/passwd", "chunks": []}
            ]}
        });
        routes.insert(
            format!("/content-system/v2/meta/fe/dc/{manifest_name}"),
            (
                "application/octet-stream".to_string(),
                zlib(&serde_json::to_vec(&unsafe_depot).unwrap()),
            ),
        );
        let build_meta = json!({
            "baseProductId": "100",
            "installDirectory": "Test Game",
            "buildId": "build-1",
            "depots": [{
                "productId": "100",
                "languages": ["*"],
                "compressedSize": 1,
                "size": 1,
                "manifest": manifest_name
            }],
            "products": [{"productId": "100", "name": "Test Game"}]
        });
        routes.insert(
            "/meta/build".to_string(),
            (
                "application/octet-stream".to_string(),
                zlib(&serde_json::to_vec(&build_meta).unwrap()),
            ),
        );
        routes
    });
    let directory = tempfile::tempdir().unwrap();
    let auth = directory.path().join("auth.json");
    auth_file(&auth);
    let client = GogClient::with_options(GogOptions {
        auth_path: auth,
        endpoints: Endpoints {
            auth: server.base.clone(),
            embed: server.base.clone(),
            api: server.base.clone(),
            content_system: server.base.clone(),
            cdn: server.base.clone(),
            cloud: server.base.clone(),
            gameplay: server.base.clone(),
            users: server.base.clone(),
        },
        ..Default::default()
    })
    .unwrap();
    let request = InstallRequest::new("100", directory.path().join("games"));
    let error = client.install(&request, &NoopProgress).unwrap_err();
    assert!(matches!(error, gogdl_core::Error::UnsafePath(_)));
}
