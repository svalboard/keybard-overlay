//! Shared test helpers: temporary folders and a real server on port 0 spoken to over TcpStream.
#![allow(dead_code)]

use keybard_overlay_core::build_info::build_info;
use keybard_overlay_core::handoff::{HttpResponse, request};
use keybard_overlay_core::server::{DirAssets, LocalServer, make_server, remote_origins};
use keybard_overlay_core::state::HostState;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new() -> TempDir {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let mut random = [0u8; 8];
        getrandom::fill(&mut random).unwrap();
        let name = format!(
            "kbo-test-{}-{}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::SeqCst),
            random
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub const TIMEOUT: Duration = Duration::from_secs(5);

pub struct TestServer {
    pub server: LocalServer,
    pub state: Arc<Mutex<HostState>>,
    pub commands: Arc<Mutex<Vec<Value>>>,
    pub url: String,
    pub root: PathBuf,
    pub dir: TempDir,
}

pub struct Options {
    pub index: &'static str,
    pub remote: Vec<String>,
    pub paranoid: bool,
    pub page: Option<Vec<u8>>,
    pub build: Value,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            index: "<html lang=\"en\"><body>Keybard</body></html>",
            remote: remote_origins(),
            paranoid: false,
            page: None,
            // A source checkout has no build.json: a development build.
            build: build_info(Path::new("no-such-dir/build.json")),
        }
    }
}

/// A server like the Python tests' setUp: index.html in a temporary folder, prefs.json beside it.
pub fn serve(options: Options) -> TestServer {
    let dir = TempDir::new();
    let root = dir.path().join("web");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("index.html"), options.index).unwrap();
    serve_in(dir, root, options)
}

pub fn serve_in(dir: TempDir, root: PathBuf, options: Options) -> TestServer {
    let state = Arc::new(Mutex::new(HostState::new(dir.path().join("prefs.json"))));
    let commands = Arc::new(Mutex::new(Vec::new()));
    let sink = commands.clone();
    let server = make_server(
        state.clone(),
        Arc::new(DirAssets::new(&root)),
        Arc::new(move |v| sink.lock().unwrap().push(v)),
        0,
        options.remote,
        options.paranoid,
        options.page,
        options.build,
    )
    .unwrap();
    server.serve(4);
    let url = format!("http://127.0.0.1:{}/", server.port());
    TestServer {
        server,
        state,
        commands,
        url,
        root,
        dir,
    }
}

impl TestServer {
    pub fn token(&self) -> String {
        self.state.lock().unwrap().token.clone()
    }

    pub fn commands(&self) -> Vec<Value> {
        self.commands.lock().unwrap().clone()
    }

    pub fn get(&self, path: &str, headers: &[(&str, &str)]) -> HttpResponse {
        request("GET", &self.url, path, headers, None, TIMEOUT).unwrap()
    }

    pub fn send(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
    ) -> HttpResponse {
        request(method, &self.url, path, headers, body, TIMEOUT).unwrap()
    }

    /// POST with the token and JSON content type, plus `extra` headers.
    pub fn post(&self, path: &str, value: &Value, extra: &[(&str, &str)]) -> HttpResponse {
        let token = self.token();
        let mut headers = vec![
            ("X-Keybard-Token", token.as_str()),
            ("Content-Type", "application/json"),
        ];
        headers.extend_from_slice(extra);
        self.send("POST", path, &headers, Some(value.to_string().as_bytes()))
    }

    /// POST with exactly these headers.
    pub fn post_with(&self, path: &str, value: &Value, headers: &[(&str, &str)]) -> HttpResponse {
        self.send("POST", path, headers, Some(value.to_string().as_bytes()))
    }
}

pub fn json(r: &HttpResponse) -> Value {
    serde_json::from_slice(&r.body).unwrap()
}
