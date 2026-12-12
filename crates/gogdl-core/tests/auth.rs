//! Token refresh and auth-file compatibility against a local auth server.

use gogdl_core::{Endpoints, GogClient, GogOptions};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

struct Server {
    base: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = handle(&mut stream);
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

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle(stream: &mut TcpStream) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header == "\r\n" {
            break;
        }
    }
    let path = line
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .split('?')
        .next()
        .unwrap_or("/");
    let body = if path == "/token" {
        // No refresh_token on purpose: the old token must be kept.
        serde_json::to_vec(&json!({
            "access_token": "new-access",
            "expires_in": 3600,
            "user_id": "42",
            "session_id": "new-session",
            "token_type": "bearer"
        }))
        .unwrap()
    } else if path == "/user/data/games" {
        br#"{"owned":[]}"#.to_vec()
    } else {
        Vec::new()
    };
    let status = if body.is_empty() {
        "404 Not Found"
    } else {
        "200 OK"
    };
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(&body)?;
    stream.flush()?;
    Ok(())
}

#[test]
fn refreshes_an_expired_session_and_preserves_the_refresh_token() {
    let server = Server::start();
    let directory = tempfile::tempdir().unwrap();
    let auth = directory.path().join("auth.json");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let initial = json!({
        "46899977096215655": {
            "access_token": "old-access",
            "expires_in": 3600,
            "refresh_token": "old-refresh",
            "loginTime": now - 7200.0,
            "user_id": "42",
            "session_id": "old-session",
            "token_type": "bearer",
            "custom_device": "keep-me"
        },
        "client-id": {
            "access_token": "client-access",
            "expires_in": 3600,
            "refresh_token": "old-refresh",
            "loginTime": now,
            "user_id": "42"
        }
    });
    std::fs::write(&auth, serde_json::to_vec(&initial).unwrap()).unwrap();

    let client = GogClient::with_options(GogOptions {
        auth_path: auth.clone(),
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

    assert!(client.auth_status().unwrap().expired);
    let owned = client.owned_ids().unwrap();
    assert!(owned.is_empty());

    let stored: Value = serde_json::from_slice(&std::fs::read(&auth).unwrap()).unwrap();
    let base = &stored["46899977096215655"];
    assert_eq!(base["access_token"], "new-access");
    assert_eq!(base["refresh_token"], "old-refresh");
    assert_eq!(base["user_id"], "42");
    assert_eq!(base["custom_device"], "keep-me");
    assert!(stored.get("client-id").is_some());
    assert!(!client.auth_status().unwrap().expired);

    client.logout().unwrap();
    let stored: Value = serde_json::from_slice(&std::fs::read(&auth).unwrap()).unwrap();
    assert!(stored.get("46899977096215655").is_none());
    assert!(stored.get("client-id").is_some());
}
