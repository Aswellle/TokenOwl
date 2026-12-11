//! Shared loopback mock-server helper for adapter-level integration tests.
//! Everything runs against 127.0.0.1 TCP servers; no real provider endpoint
//! is contacted.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A loopback server that answers every accepted connection with the same
/// canned raw HTTP response, counting requests so tests can prove exactly
/// which endpoints were contacted.
pub struct RecordingServer {
    pub base_url: String,
    pub paths: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    /// Arrival time of each accepted request, in accept order. Concurrency is
    /// proven by overlapping arrival windows, not by a wall-clock total that
    /// a loaded machine can inflate into a false failure.
    #[allow(dead_code)] // only the concurrency test reads the timeline
    pub arrivals: std::sync::Arc<std::sync::Mutex<Vec<std::time::Instant>>>,
    /// Time each response finished writing, in completion order.
    #[allow(dead_code)] // only the concurrency test reads the timeline
    pub sends: std::sync::Arc<std::sync::Mutex<Vec<std::time::Instant>>>,
}

impl RecordingServer {
    pub fn requested_paths(&self) -> Vec<String> {
        self.paths.lock().expect("paths lock").clone()
    }

    #[allow(dead_code)] // only the concurrency test reads the timeline
    pub fn request_arrivals(&self) -> Vec<std::time::Instant> {
        self.arrivals.lock().expect("arrivals lock").clone()
    }

    #[allow(dead_code)] // only the concurrency test reads the timeline
    pub fn response_sends(&self) -> Vec<std::time::Instant> {
        self.sends.lock().expect("sends lock").clone()
    }
}

/// Spawns a server answering every request with one canned response.
#[allow(dead_code)]
pub fn spawn_server(response: String) -> RecordingServer {
    spawn_router(move |path| (response.clone(), path.to_owned()))
}

/// Spawns a server that picks its response per request path via `route`.
/// The connection count feeds the shared path log; a per-request route lets
/// tests serve different endpoints from one process.
pub fn spawn_router(route: impl Fn(&str) -> (String, String) + Send + 'static) -> RecordingServer {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local address");
    let hits = Arc::new(AtomicUsize::new(0));
    let paths: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let arrivals: Arc<std::sync::Mutex<Vec<std::time::Instant>>> = Arc::default();
    let sends: Arc<std::sync::Mutex<Vec<std::time::Instant>>> = Arc::default();
    let counter = Arc::clone(&hits);
    let seen = Arc::clone(&paths);
    let accepted_at = Arc::clone(&arrivals);
    let sent_at = Arc::clone(&sends);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                break;
            };
            counter.fetch_add(1, Ordering::SeqCst);
            let mut buffer = [0u8; 8192];
            let request = stream.read(&mut buffer).unwrap_or(0);
            let head = String::from_utf8_lossy(&buffer[..request]).to_string();
            let path = head
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_owned();
            seen.lock().expect("paths lock").push(path.clone());
            accepted_at
                .lock()
                .expect("arrivals lock")
                .push(std::time::Instant::now());
            let (response, _) = route(&path);
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            sent_at
                .lock()
                .expect("sends lock")
                .push(std::time::Instant::now());
        }
    });
    RecordingServer {
        base_url: format!("http://{addr}"),
        paths,
        arrivals,
        sends,
    }
}

/// Spawns a server that delays each response by a per-path amount before
/// answering — the fixture that proves independent endpoints overlap instead
/// of serializing their timeouts. Only the concurrency test uses it, and this
/// module is compiled into every test crate, so the lint is allowed here.
#[allow(dead_code)]
pub fn spawn_delayed_router(
    route: impl Fn(&str) -> (String, std::time::Duration) + Send + 'static,
) -> RecordingServer {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local address");
    let hits = Arc::new(AtomicUsize::new(0));
    let paths: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let arrivals: Arc<std::sync::Mutex<Vec<std::time::Instant>>> = Arc::default();
    let sends: Arc<std::sync::Mutex<Vec<std::time::Instant>>> = Arc::default();
    let counter = Arc::clone(&hits);
    let seen = Arc::clone(&paths);
    let accepted_at = Arc::clone(&arrivals);
    let sent_at = Arc::clone(&sends);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                break;
            };
            counter.fetch_add(1, Ordering::SeqCst);
            let mut buffer = [0u8; 8192];
            let request = stream.read(&mut buffer).unwrap_or(0);
            let head = String::from_utf8_lossy(&buffer[..request]).to_string();
            let path = head
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_owned();
            seen.lock().expect("paths lock").push(path.clone());
            accepted_at
                .lock()
                .expect("arrivals lock")
                .push(std::time::Instant::now());
            let (response, delay) = route(&path);
            let sent_at = Arc::clone(&sent_at);
            // One thread per connection: a delayed response must not block the
            // server's next accept, or the test would measure the fixture's
            // serialization instead of the adapter's concurrency.
            std::thread::spawn(move || {
                std::thread::sleep(delay);
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
                sent_at
                    .lock()
                    .expect("sends lock")
                    .push(std::time::Instant::now());
            });
        }
    });
    RecordingServer {
        base_url: format!("http://{addr}"),
        paths,
        arrivals,
        sends,
    }
}

/// A canned JSON response with the given status code.
pub fn json_response(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}
