//! End-to-end cloud save synchronization against a local fake Galaxy storage.

use flate2::write::ZlibEncoder;
use flate2::Compression;
use gogdl_core::clock::format_rfc3339;
use gogdl_core::{Endpoints, GogClient, GogOptions, SaveForce, SaveMode, SaveSyncRequest};
use md5::{Digest, Md5};
use serde_json::json;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

struct Request {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

struct Response {
    status: &'static str,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

#[derive(Default)]
struct Cloud {
    objects: BTreeMap<String, Object>,
}

struct Object {
    body: Vec<u8>,
    hash: String,
    modified: String,
}

struct TestServer {
    base: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl TestServer {
    fn start() -> (Self, Arc<Mutex<Cloud>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let cloud = Arc::new(Mutex::new(Cloud::default()));
        let state = cloud.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let server_base = base.clone();
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = handle(&mut stream, &state, &server_base);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        (
            Self {
                base,
                stop,
                handle: Some(handle),
            },
            cloud,
        )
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

fn handle(stream: &mut TcpStream, cloud: &Mutex<Cloud>, base: &str) -> std::io::Result<()> {
    let request = read_request(stream)?;
    let response = route(&request, cloud, base);
    let mut header = format!(
        "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        response.status,
        response.body.len()
    );
    for (name, value) in &response.headers {
        header.push_str(&format!("{name}: {value}\r\n"));
    }
    header.push_str("\r\n");
    stream.write_all(header.as_bytes())?;
    stream.write_all(&response.body)?;
    stream.flush()?;
    Ok(())
}

fn read_request(stream: &mut TcpStream) -> std::io::Result<Request> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let path = parts
        .next()
        .unwrap_or("/")
        .split('?')
        .next()
        .unwrap_or("/")
        .to_string();
    let mut headers = BTreeMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let length = headers
        .get("content-length")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    Ok(Request {
        method,
        path,
        headers,
        body,
    })
}

fn route(request: &Request, cloud: &Mutex<Cloud>, base: &str) -> Response {
    if request.path == "/products/100/os/windows/builds" {
        let body = json!({
            "total_count": 1,
            "items": [{
                "build_id": "build-1",
                "branch": null,
                "generation": 2,
                "link": format!("{base}/meta/build")
            }]
        });
        return json_response(&body);
    }
    if request.path == "/meta/build" {
        let meta = json!({
            "baseProductId": "100",
            "installDirectory": "Test Game",
            "clientId": "client-id",
            "clientSecret": "client-secret",
            "buildId": "build-1",
            "depots": [{"productId":"100","languages":["*"],"manifest":"abc"}],
            "products": [{"productId":"100","name":"Test Game"}]
        });
        return Response {
            status: "200 OK",
            headers: vec![("Content-Type", "application/octet-stream".to_string())],
            body: zlib(&serde_json::to_vec(&meta).unwrap()),
        };
    }
    let list_path = "/v1/42/client-id";
    if request.path == list_path && request.method == "GET" {
        let cloud = cloud.lock().unwrap();
        let entries: Vec<serde_json::Value> = cloud
            .objects
            .iter()
            .map(|(name, object)| {
                json!({
                    "name": name,
                    "hash": object.hash,
                    "last_modified": object.modified,
                    "size": object.body.len()
                })
            })
            .collect();
        return json_response(&entries);
    }
    if let Some(path) = request
        .path
        .strip_prefix(&format!("{list_path}/__default/"))
    {
        let name = format!("__default/{path}");
        match request.method.as_str() {
            "PUT" => {
                let hash = request
                    .headers
                    .get("etag")
                    .cloned()
                    .unwrap_or_else(|| md5(&request.body));
                let modified = request
                    .headers
                    .get("x-object-meta-locallastmodified")
                    .cloned()
                    .unwrap_or_else(|| format_rfc3339(1_700_000_000));
                cloud.lock().unwrap().objects.insert(
                    name,
                    Object {
                        body: request.body.clone(),
                        hash,
                        modified,
                    },
                );
                Response {
                    status: "201 Created",
                    headers: vec![],
                    body: Vec::new(),
                }
            }
            "GET" => {
                let cloud = cloud.lock().unwrap();
                match cloud.objects.get(&name) {
                    Some(object) => Response {
                        status: "200 OK",
                        headers: vec![
                            ("Content-Type", "application/octet-stream".to_string()),
                            ("Content-Encoding", "gzip".to_string()),
                            ("X-Object-Meta-LocalLastModified", object.modified.clone()),
                        ],
                        body: object.body.clone(),
                    },
                    None => Response {
                        status: "404 Not Found",
                        headers: vec![],
                        body: Vec::new(),
                    },
                }
            }
            "DELETE" => {
                cloud.lock().unwrap().objects.remove(&name);
                Response {
                    status: "204 No Content",
                    headers: vec![],
                    body: Vec::new(),
                }
            }
            _ => Response {
                status: "405 Method Not Allowed",
                headers: vec![],
                body: Vec::new(),
            },
        }
    } else {
        Response {
            status: "404 Not Found",
            headers: vec![],
            body: Vec::new(),
        }
    }
}

fn json_response<T: serde::Serialize>(value: &T) -> Response {
    Response {
        status: "200 OK",
        headers: vec![("Content-Type", "application/json".to_string())],
        body: serde_json::to_vec(value).unwrap(),
    }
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
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let value = json!({
        "46899977096215655": {
            "access_token": "base-access",
            "expires_in": 3600,
            "refresh_token": "base-refresh",
            "loginTime": now,
            "user_id": "42",
            "token_type": "bearer"
        },
        "client-id": {
            "access_token": "client-access",
            "expires_in": 3600,
            "refresh_token": "base-refresh",
            "loginTime": now,
            "user_id": "42",
            "token_type": "bearer"
        }
    });
    std::fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
}

fn set_mtime(path: &Path, timestamp: f64) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    let time = UNIX_EPOCH + Duration::from_secs_f64(timestamp);
    file.set_times(std::fs::FileTimes::new().set_modified(time))
        .unwrap();
}

fn test_client(server: &TestServer, directory: &Path) -> GogClient {
    let auth = directory.join("auth.json");
    auth_file(&auth);
    GogClient::with_options(GogOptions {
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
    .unwrap()
}

#[test]
fn uploads_downloads_detects_conflict_and_clears() {
    let (server, cloud) = TestServer::start();
    let directory = tempfile::tempdir().unwrap();
    let client = test_client(&server, directory.path());

    let saves = directory.path().join("saves");
    std::fs::create_dir_all(saves.join("slot")).unwrap();
    std::fs::write(saves.join("slot/a.sav"), b"alpha").unwrap();
    std::fs::write(saves.join("b.sav"), b"bravo").unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    set_mtime(&saves.join("slot/a.sav"), now);
    set_mtime(&saves.join("b.sav"), now);

    let first = client
        .save_sync(&SaveSyncRequest::new("100", &saves, 0.0))
        .unwrap();
    assert_eq!(first.action, gogdl_core::SaveAction::Upload);
    assert_eq!(first.uploaded, 2);
    assert_eq!(cloud.lock().unwrap().objects.len(), 2);
    assert!(cloud
        .lock()
        .unwrap()
        .objects
        .contains_key("__default/slot/a.sav"));

    let downloaded = directory.path().join("restored");
    let second = client
        .save_sync(&SaveSyncRequest::new("100", &downloaded, first.timestamp))
        .unwrap();
    assert_eq!(second.action, gogdl_core::SaveAction::Download);
    assert_eq!(second.downloaded, 2);
    assert_eq!(
        std::fs::read(downloaded.join("slot/a.sav")).unwrap(),
        b"alpha"
    );
    assert_eq!(std::fs::read(downloaded.join("b.sav")).unwrap(), b"bravo");

    std::fs::write(downloaded.join("slot/a.sav"), b"changed").unwrap();
    set_mtime(&downloaded.join("slot/a.sav"), now + 10.0);
    let third = client
        .save_sync(&SaveSyncRequest::new("100", &downloaded, first.timestamp))
        .unwrap();
    assert_eq!(third.action, gogdl_core::SaveAction::Upload);
    assert_eq!(third.uploaded, 1);

    // Both sides change after the last timestamp: conflict, no write.
    std::fs::write(downloaded.join("b.sav"), b"local-change").unwrap();
    set_mtime(&downloaded.join("b.sav"), now + 20.0);
    {
        let mut state = cloud.lock().unwrap();
        let object = state.objects.get_mut("__default/slot/a.sav").unwrap();
        object.modified = format_rfc3339((now + 30.0) as i64);
        object.hash = "different".to_string();
    }
    let conflict = client
        .save_sync(&SaveSyncRequest::new("100", &downloaded, third.timestamp))
        .unwrap();
    assert_eq!(conflict.action, gogdl_core::SaveAction::Conflict);
    assert_eq!(conflict.timestamp, third.timestamp);
    assert!(conflict
        .notes
        .iter()
        .any(|note| note.contains("in conflict")));
    assert_eq!(
        std::fs::read(downloaded.join("b.sav")).unwrap(),
        b"local-change"
    );

    let mut forced = SaveSyncRequest::new("100", &downloaded, conflict.timestamp);
    forced.force = SaveForce::Download;
    let forced = client.save_sync(&forced).unwrap();
    assert_eq!(forced.action, gogdl_core::SaveAction::Download);
    assert_eq!(forced.downloaded, 2);
    assert_eq!(std::fs::read(downloaded.join("b.sav")).unwrap(), b"bravo");

    let mut no_upload = SaveSyncRequest::new("100", &downloaded, now + 35.0);
    no_upload.mode = SaveMode::DownloadOnly;
    std::fs::write(downloaded.join("b.sav"), b"newer").unwrap();
    set_mtime(&downloaded.join("b.sav"), now + 40.0);
    let refused = client.save_sync(&no_upload).unwrap();
    assert_eq!(refused.action, gogdl_core::SaveAction::None);
    assert_eq!(refused.uploaded, 0);
    assert_eq!(refused.timestamp, now + 35.0);
    assert!(refused
        .notes
        .iter()
        .any(|note| note.contains("upload is not allowed")));

    let deleted = client
        .save_clear("100", gogdl_core::Platform::Windows, "__default")
        .unwrap();
    assert_eq!(deleted, 2);
    assert!(cloud.lock().unwrap().objects.is_empty());
}

#[test]
fn file_deletions_are_mirrored_when_other_files_remain() {
    let (server, cloud) = TestServer::start();
    let directory = tempfile::tempdir().unwrap();
    let client = test_client(&server, directory.path());
    let saves = directory.path().join("saves");
    std::fs::create_dir_all(&saves).unwrap();

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    for name in ["a.sav", "b.sav", "c.sav"] {
        let path = saves.join(name);
        std::fs::write(&path, name.as_bytes()).unwrap();
        set_mtime(&path, now);
    }

    let first = client
        .save_sync(&SaveSyncRequest::new("100", &saves, 0.0))
        .unwrap();
    assert_eq!(first.action, gogdl_core::SaveAction::Upload);
    assert_eq!(first.uploaded, 3);

    // Another device deleted a cloud object. The file is unchanged locally,
    // so the local copy is deleted.
    cloud.lock().unwrap().objects.remove("__default/a.sav");
    let remote_delete = client
        .save_sync(&SaveSyncRequest::new("100", &saves, first.timestamp))
        .unwrap();
    assert_eq!(remote_delete.action, gogdl_core::SaveAction::Download);
    assert_eq!(remote_delete.deleted_local, 1);
    assert!(!saves.join("a.sav").exists());

    // A local deletion is uploaded while a.sav is already absent.
    std::fs::remove_file(saves.join("b.sav")).unwrap();
    let local_delete = client
        .save_sync(&SaveSyncRequest::new(
            "100",
            &saves,
            remote_delete.timestamp,
        ))
        .unwrap();
    assert_eq!(local_delete.action, gogdl_core::SaveAction::Upload);
    assert_eq!(local_delete.deleted_remote, 1);
    assert!(!cloud
        .lock()
        .unwrap()
        .objects
        .contains_key("__default/b.sav"));
    assert!(cloud
        .lock()
        .unwrap()
        .objects
        .contains_key("__default/c.sav"));
}
