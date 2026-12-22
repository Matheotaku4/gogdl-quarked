//! CLI checks for `GOGDL_QUARKED_TEST_ENDPOINTS`.
//!
//! Every test drives the real `gogdl` binary. The fake server counts every
//! connection so a refused configuration proves that no token was sent.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const LOOPBACK_ONLY: &str = "GOGDL_QUARKED_TEST_ENDPOINTS n'accepte que la boucle locale";

#[derive(Clone, Copy)]
enum Mode {
    /// Answer every request with an empty owned library.
    EmptyLibrary,
    /// Redirect every request to a remote host.
    RedirectOutside,
}

struct Server {
    base: String,
    requests: Arc<AtomicUsize>,
    last_authorization: Arc<Mutex<Option<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Server {
    fn start(mode: Mode) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(AtomicUsize::new(0));
        let last_authorization = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_requests = requests.clone();
        let thread_auth = last_authorization.clone();
        let thread_stop = stop.clone();
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let requests = thread_requests.clone();
                        let last_authorization = thread_auth.clone();
                        thread::spawn(move || {
                            let _ = handle(stream, mode, requests, last_authorization);
                        });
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
            requests,
            last_authorization,
            stop,
            handle: Some(handle),
        }
    }

    fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }

    fn authorization(&self) -> Option<String> {
        self.last_authorization.lock().unwrap().clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle(
    mut stream: TcpStream,
    mode: Mode,
    requests: Arc<AtomicUsize>,
    last_authorization: Arc<Mutex<Option<String>>>,
) -> std::io::Result<()> {
    requests.fetch_add(1, Ordering::SeqCst);
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header == "\r\n" || header == "\n" {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("authorization") {
                *last_authorization.lock().unwrap() = Some(value.trim().to_string());
            }
        }
    }
    let response = match mode {
        Mode::EmptyLibrary => {
            let body = br#"{"owned":[]}"#;
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .into_bytes()
            .into_iter()
            .chain(body.iter().copied())
            .collect::<Vec<u8>>()
        }
        Mode::RedirectOutside => {
            b"HTTP/1.1 302 Found\r\nLocation: http://example.com/outside\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
        }
    };
    stream.write_all(&response)?;
    stream.flush()?;
    Ok(())
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "gogdl-test-endpoints-{name}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn write_auth(path: &Path) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let value = serde_json::json!({
        "46899977096215655": {
            "access_token": "fake-access-token",
            "expires_in": 3600,
            "refresh_token": "fake-refresh-token",
            "loginTime": now,
            "user_id": "42",
            "token_type": "bearer"
        },
        "client-id": {
            "access_token": "fake-client-access-token",
            "expires_in": 3600,
            "refresh_token": "fake-refresh-token",
            "loginTime": now,
            "user_id": "42",
            "token_type": "bearer"
        }
    });
    std::fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
}

fn local_endpoints(base: &str) -> serde_json::Value {
    serde_json::json!({
        "auth": base,
        "embed": base,
        "api": base,
        "content_system": base,
        "cdn": base,
        "cloud": base,
        "gameplay": base,
        "users": base
    })
}

fn run_gogdl(dir: &TempDir, auth: &Path, endpoints: &serde_json::Value, args: &[&str]) -> Output {
    let endpoints_path = dir.path.join("endpoints.json");
    std::fs::write(&endpoints_path, serde_json::to_vec(endpoints).unwrap()).unwrap();
    Command::new(env!("CARGO_BIN_EXE_gogdl"))
        .arg("--auth-config-path")
        .arg(auth)
        .args(args)
        .env("GOGDL_QUARKED_TEST_ENDPOINTS", &endpoints_path)
        .env("GOGDL_QUARKED_AUTH", auth)
        .output()
        .unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn accepts_loopback_endpoints_and_sends_the_token_only_there() {
    let dir = TempDir::new("accepted");
    let auth = dir.path.join("auth.json");
    write_auth(&auth);
    let server = Server::start(Mode::EmptyLibrary);
    let endpoints = local_endpoints(&server.base);

    let status = run_gogdl(&dir, &auth, &endpoints, &["auth", "--status"]);
    assert_eq!(status.status.code(), Some(0), "{}", stderr(&status));
    let stdout = String::from_utf8_lossy(&status.stdout);
    assert!(stdout.contains("\"logged_in\": true"), "{stdout}");
    assert_eq!(server.requests(), 0);

    // A real request reaches the local server with the fake bearer token.
    let library = run_gogdl(&dir, &auth, &endpoints, &["library"]);
    assert_eq!(library.status.code(), Some(1), "{}", stderr(&library));
    assert!(
        !stderr(&library).contains("boucle locale"),
        "{}",
        stderr(&library)
    );
    assert!(server.requests() >= 1);
    assert_eq!(
        server.authorization().as_deref(),
        Some("Bearer fake-access-token")
    );
}

#[test]
fn refuses_non_loopback_endpoints_with_code_2_and_no_request() {
    let dir = TempDir::new("refused");
    let auth = dir.path.join("auth.json");
    write_auth(&auth);
    let server = Server::start(Mode::EmptyLibrary);
    let local = server.base.clone();
    let local_port = local.strip_prefix("http://").unwrap().to_string();

    let cases: Vec<(&str, String)> = vec![
        ("auth", "https://auth.gog.com".to_string()),
        ("cloud", "http://example.com".to_string()),
        ("api", "file:///tmp/endpoints.json".to_string()),
        ("cloud", format!("https://{local_port}")),
        ("embed", "http://example.com:80".to_string()),
        ("users", "http://127.0.0.1".to_string()),
        ("gameplay", format!("http://user@{local_port}")),
    ];
    for (key, value) in cases {
        let mut endpoints = local_endpoints(&local);
        endpoints[key] = serde_json::Value::String(value.clone());
        let output = run_gogdl(&dir, &auth, &endpoints, &["library"]);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{key}={value}: {}",
            stderr(&output)
        );
        let message = stderr(&output);
        assert!(message.contains(LOOPBACK_ONLY), "{key}={value}: {message}");
        assert!(
            !String::from_utf8_lossy(&output.stdout).contains("fake-access-token"),
            "{key}={value}: token printed"
        );
        assert_eq!(
            server.requests(),
            0,
            "{key}={value}: a request was sent before validation"
        );
    }
    assert!(server.authorization().is_none());
}

#[test]
fn refuses_a_redirect_to_a_non_local_host() {
    let dir = TempDir::new("redirect");
    let auth = dir.path.join("auth.json");
    write_auth(&auth);
    let server = Server::start(Mode::RedirectOutside);
    let endpoints = local_endpoints(&server.base);

    let output = run_gogdl(&dir, &auth, &endpoints, &["library"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let message = stderr(&output);
    assert!(message.contains(LOOPBACK_ONLY), "{message}");
    // `library` tries the owned-games call, then its local fallback; both stay
    // on the local server and neither follows the redirect.
    assert!(
        (1..=2).contains(&server.requests()),
        "unexpected local request count: {}",
        server.requests()
    );
}
