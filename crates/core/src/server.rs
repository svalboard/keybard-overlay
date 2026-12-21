//! Loopback-only static site and narrowly scoped Overlay API (port of `keybard_host/server.py`).

use crate::state::{ConfigError, HostState, is_int, python_json};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::io::{self, Read};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::Instant;
use tiny_http::{Header, Method, Request, Response, Server};

// Hosted Keybard sites that may use the Overlay API from the browser. They still
// need the per-session token for every write, and only the local copy is served.
// Exact origins on domains Svalboard controls: never a shared host such as
// svalboard.github.io, where every Pages site would share the origin.
pub const REMOTE_ORIGINS: &[&str] = &[
    "https://keybard.svalboard.com",      // stable
    "https://next.keybard.svalboard.com", // bleeding edge: prerelease (x) tags
];

/// `REMOTE_ORIGINS` as owned strings, for `make_server`.
pub fn remote_origins() -> Vec<String> {
    REMOTE_ORIGINS.iter().map(|o| o.to_string()).collect()
}

/// Process-wide monotonic clock in seconds (Python's `time.monotonic()`), used for
/// `polled_at` and `read_at`. It starts at 1.0 on first use, so 0.0 always means "never".
pub fn monotonic() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    1.0 + START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// Where the Keybard web build comes from: a folder, or files embedded in the binary.
pub trait Assets: Send + Sync {
    /// The file at `rel` ('/'-separated, relative to the web build's root), or None.
    fn read(&self, rel: &str) -> Option<Vec<u8>>;
}

/// A web build in a folder.
pub struct DirAssets {
    pub root: PathBuf,
}

impl DirAssets {
    pub fn new(root: impl Into<PathBuf>) -> DirAssets {
        DirAssets { root: root.into() }
    }
}

impl Assets for DirAssets {
    fn read(&self, rel: &str) -> Option<Vec<u8>> {
        // The server already keeps requests inside the build; refuse anything that could
        // leave the folder here too.
        let mut path = self.root.clone();
        for part in rel.split('/') {
            if part.is_empty() || part == "." || part == ".." || part.contains(['\\', ':', '\0']) {
                return None;
            }
            path.push(part);
        }
        if !path.is_file() {
            return None;
        }
        std::fs::read(path).ok()
    }
}

static POLICY: LazyLock<regex_lite::Regex> = LazyLock::new(|| {
    regex_lite::Regex::new(
        r#"(?i)^\s*<!doctype html>\s*<html[^>]*>\s*<head>\s*<meta charset="utf-8"\s*/?>\s*<meta http-equiv="Content-Security-Policy" content="([^"]+)">"#,
    )
    .unwrap()
});

/// The page's first element after <meta charset> must be the strict Keybard Paranoid policy.
pub fn paranoid_policy_ok(html: &str) -> bool {
    let Some(found) = POLICY.captures(html) else {
        return false;
    };
    let mut policy: Map<String, Value> = Map::new();
    for part in found[1].split(';').map(str::trim).filter(|p| !p.is_empty()) {
        let mut words = part.split_whitespace();
        let name = words.next().unwrap().to_string();
        policy.insert(name, words.map(|w| json!(w)).collect());
    }
    let list = |name: &str| -> Vec<&str> {
        policy
            .get(name)
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default()
    };
    let only_none = |name: &str| policy.contains_key(name) && list(name) == ["'none'"];
    let hash = |s: &str| {
        s.strip_prefix("'sha256-")
            .and_then(|s| s.strip_suffix('\''))
            .is_some_and(|b| {
                !b.is_empty()
                    && b.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"+/=".contains(&c))
            })
    };
    let scripts = list("script-src");
    only_none("default-src")
        && !scripts.is_empty()
        && scripts.iter().all(|s| hash(s))
        && list("connect-src")
            .iter()
            .all(|s| ["'self'", "data:", "blob:"].contains(s))
        && only_none("base-uri")
        && only_none("form-action")
}

/// Python's `repr()` of a string.
fn py_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

static SCRIPT_SRC: LazyLock<regex_lite::Regex> =
    LazyLock::new(|| regex_lite::Regex::new(r#"<script[^>]*\ssrc="([^"]+)""#).unwrap());
static LINK_HREF: LazyLock<regex_lite::Regex> = LazyLock::new(|| {
    regex_lite::Regex::new(r#"<link[^>]*\srel="(?:stylesheet|modulepreload)"[^>]*\shref="([^"]+)""#)
        .unwrap()
});
static SCHEME: LazyLock<regex_lite::Regex> =
    LazyLock::new(|| regex_lite::Regex::new(r"^[a-z]+://").unwrap());

/// Why a Keybard web build can't be served from the overlay's root, or None.
///
/// Every script and stylesheet must load from /assets/. A build made in Git Bash with
/// VITE_BASE_PATH=/ loads them from /Program Files/Git/assets/ instead (Git Bash rewrites
/// the path), so every one 404s and the overlay draws nothing.
pub fn web_base_problem(index_html: &str) -> Option<String> {
    let scripts: Vec<&str> = SCRIPT_SRC
        .captures_iter(index_html)
        .map(|c| c.get(1).unwrap().as_str())
        .collect();
    let links = LINK_HREF
        .captures_iter(index_html)
        .map(|c| c.get(1).unwrap().as_str());
    let wrong: Vec<&str> = scripts
        .iter()
        .copied()
        .chain(links)
        .filter(|u| {
            !(u.starts_with("/assets/")
                || u.starts_with("data:")
                || u.starts_with("blob:")
                || SCHEME.is_match(u))
        })
        .collect();
    if scripts.is_empty() || !wrong.is_empty() {
        let loads = if wrong.is_empty() {
            "no scripts".to_string()
        } else {
            format!(
                "[{}]",
                wrong
                    .iter()
                    .map(|u| py_repr(u))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        return Some(format!(
            "index.html loads {loads}, not /assets/: rebuild Keybard with VITE_BASE_PATH=/ from PowerShell (in Git Bash, also MSYS_NO_PATHCONV=1)"
        ));
    }
    None
}

/// True if the file is a Keybard Paranoid page (its policy only; see `load_paranoid_page`).
pub fn is_paranoid_page(index: &Path) -> io::Result<bool> {
    Ok(paranoid_policy_ok(&String::from_utf8_lossy(
        &std::fs::read(index)?,
    )))
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Replaces the first occurrence of `from` in `data`.
fn replace_once(data: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    match data.windows(from.len()).position(|w| w == from) {
        Some(i) => [&data[..i], to, &data[i + from.len()..]].concat(),
        None => data.to_vec(),
    }
}

/// Replaces every occurrence of `from` in `data`.
fn replace_all(data: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + to.len());
    let mut i = 0;
    while i < data.len() {
        if data[i..].starts_with(from) {
            out.extend_from_slice(to);
            i += from.len();
        } else {
            out.push(data[i]);
            i += 1;
        }
    }
    out
}

const HTML_TAG: &[u8] = b"<html lang=\"en\">";
const MARKED_HTML_TAG: &[u8] = b"<html lang=\"en\" data-keybard-host=\"true\">";

/// Bytes of the Keybard Paranoid page, verified against the shipped checksum and policy.
/// Errors: NotFound without index.html; InvalidData (Python's ValueError) when it doesn't verify.
pub fn load_paranoid_page(assets: &dyn Assets) -> io::Result<Vec<u8>> {
    let data = assets
        .read("index.html")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "index.html not found"))?;
    let expected: Vec<String> = match assets.read("SHA256SUMS.txt") {
        Some(sums) => String::from_utf8(sums)
            .map_err(|_| invalid("SHA256SUMS.txt is not UTF-8"))?
            .lines()
            .filter_map(|line| line.split_whitespace().next())
            .map(str::to_lowercase)
            .collect(),
        None => Vec::new(),
    };
    let digest: String = Sha256::digest(&data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if !expected.contains(&digest) {
        return Err(invalid(
            "index.html does not match the SHA256SUMS.txt shipped with it",
        ));
    }
    if !paranoid_policy_ok(&String::from_utf8_lossy(&data)) {
        return Err(invalid("index.html is not a Keybard Paranoid build"));
    }
    Ok(replace_once(&data, HTML_TAG, MARKED_HTML_TAG))
}

/// The API server, bound to 127.0.0.1 only. Requests are handled once `serve` starts threads.
pub struct LocalServer {
    port: u16,
    server: Mutex<Option<Arc<Server>>>,
    ctx: Arc<Ctx>,
    workers: Mutex<Vec<JoinHandle<()>>>,
    stopping: Arc<AtomicBool>,
}

impl LocalServer {
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Where /api/host/apps gets its answer (call before `serve`).
    pub fn set_apps(&self, apps: AppsFn) {
        *self.ctx.apps.lock().unwrap() = Some(apps);
    }

    /// GNOME on Wayland: what POST /api/host/gnome-extension runs (call before `serve`).
    /// Elsewhere it stays None and the endpoint answers 404.
    pub fn set_gnome_install(&self, install: GnomeInstallFn) {
        *self.ctx.gnome_install.lock().unwrap() = Some(install);
    }

    /// Starts `threads` handler threads (at least one).
    pub fn serve(&self, threads: usize) {
        let Some(server) = self.server.lock().unwrap().clone() else {
            return;
        };
        let mut workers = self.workers.lock().unwrap();
        for _ in 0..threads.max(1) {
            let (server, ctx, stopping) = (server.clone(), self.ctx.clone(), self.stopping.clone());
            workers.push(std::thread::spawn(move || {
                while !stopping.load(Ordering::SeqCst) {
                    match server.recv() {
                        Ok(request) => handle(request, &ctx),
                        Err(_) if stopping.load(Ordering::SeqCst) => break,
                        Err(_) => continue,
                    }
                }
            }));
        }
    }

    /// Stops the handler threads and closes the port.
    pub fn shutdown(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        let server = self.server.lock().unwrap().take();
        let workers: Vec<_> = self.workers.lock().unwrap().drain(..).collect();
        if let Some(server) = &server {
            for _ in 0..workers.len() {
                server.unblock();
            }
        }
        for worker in workers {
            let _ = worker.join();
        }
        drop(server); // the last reference: tiny_http closes the listener
    }
}

impl Drop for LocalServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct Ctx {
    port: u16,
    state: Arc<Mutex<HostState>>,
    assets: Arc<dyn Assets>,
    dispatch: Arc<dyn Fn(Value) + Send + Sync>,
    remote_origins: Vec<String>,
    paranoid: bool,
    // In paranoid mode `page` is the verified page bytes; nothing else is served.
    page: Option<Vec<u8>>,
    // Which release this is and which Keybard it serves, so Keybard can tell the user.
    build: Value,
    // App rules: the /api/host/apps reply (the app in front and the apps with windows).
    // None: the API answers with no app in front and no apps.
    apps: Mutex<Option<AppsFn>>,
    // GNOME on Wayland: install and turn on Keybard Overlay's own GNOME extension.
    gnome_install: Mutex<Option<GnomeInstallFn>>,
}

/// Builds the /api/host/apps reply; see `app_rules::apps_snapshot`.
pub type AppsFn = Arc<dyn Fn() -> Value + Send + Sync>;
/// Installs and turns on the bundled GNOME extension: (ok, one line for the person).
pub type GnomeInstallFn = Arc<dyn Fn() -> (bool, String) + Send + Sync>;

#[cfg(windows)]
fn bind_options(socket: &socket2::Socket) -> io::Result<()> {
    // On Windows SO_REUSEADDR lets a second process bind the same port; bind exclusively there.
    use std::os::windows::io::AsRawSocket;
    #[link(name = "ws2_32")]
    unsafe extern "system" {
        fn setsockopt(s: usize, level: i32, optname: i32, optval: *const u8, optlen: i32) -> i32;
    }
    const SOL_SOCKET: i32 = 0xffff;
    const SO_EXCLUSIVEADDRUSE: i32 = !4; // ~SO_REUSEADDR
    let on: i32 = 1;
    // SAFETY: a valid socket handle and a pointer to a live 4-byte int.
    let result = unsafe {
        setsockopt(
            socket.as_raw_socket() as usize,
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            (&on as *const i32).cast(),
            4,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(windows))]
fn bind_options(socket: &socket2::Socket) -> io::Result<()> {
    socket.set_reuse_address(true)
}

fn bind(port: u16) -> io::Result<TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    bind_options(&socket)?;
    socket.bind(&SocketAddr::from(([127, 0, 0, 1], port)).into())?;
    socket.listen(128)?;
    Ok(socket.into())
}

/// Binds 127.0.0.1:`port` (0: any free port). `remote_origins` is normally `remote_origins()`,
/// and empty in paranoid mode, where `page` is the verified Keybard Paranoid page.
/// `build` is `build_info::build_info(..)`, sent with the bootstrap.
pub fn make_server(
    state: Arc<Mutex<HostState>>,
    assets: Arc<dyn Assets>,
    dispatch: Arc<dyn Fn(Value) + Send + Sync>,
    port: u16,
    remote_origins: Vec<String>,
    paranoid: bool,
    page: Option<Vec<u8>>,
    build: Value,
) -> io::Result<LocalServer> {
    let listener = bind(port)?;
    let port = listener.local_addr()?.port();
    let server = Server::from_listener(listener, None).map_err(io::Error::other)?;
    Ok(LocalServer {
        port,
        server: Mutex::new(Some(Arc::new(server))),
        ctx: Arc::new(Ctx {
            port,
            state,
            assets,
            dispatch,
            remote_origins,
            paranoid,
            page,
            build,
            apps: Mutex::new(None),
            gnome_install: Mutex::new(None),
        }),
        workers: Mutex::new(Vec::new()),
        stopping: Arc::new(AtomicBool::new(false)),
    })
}

/// The first header with this name (case-insensitive), as Python's `headers.get`.
fn header<'a>(request: &'a Request, name: &str) -> Option<&'a str> {
    request
        .headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str())
}

/// Constant-time comparison (hmac.compare_digest): the time depends only on the lengths.
fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut diff = (a.len() != b.len()) as u8;
    for i in 0..a.len().max(b.len()) {
        diff |= a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0);
    }
    diff == 0
}

/// Python's `urlsplit(url)`: (path, query).
fn split_url(url: &str) -> (&str, &str) {
    let mut rest = url;
    if let Some(i) = rest.find(':')
        && i > 0
        && rest.as_bytes()[0].is_ascii_alphabetic()
        && rest[..i]
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"+-.".contains(&c))
    {
        rest = &rest[i + 1..];
    }
    if let Some(after) = rest.strip_prefix("//") {
        rest = &after[after.find(['/', '?', '#']).unwrap_or(after.len())..];
    }
    let rest = rest.split('#').next().unwrap();
    rest.split_once('?').unwrap_or((rest, ""))
}

fn hex(c: u8) -> Option<u8> {
    (c as char).to_digit(16).map(|d| d as u8)
}

/// Percent-decoding (`urllib.parse.unquote`); `plus` also turns '+' into a space.
fn unquote(s: &str, plus: bool) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                    out.push(h * 16 + l);
                    i += 3;
                    continue;
                }
                out.push(b'%');
            }
            b'+' if plus => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    out
}

/// Python's `parse_qs(query)`: blank values dropped, '&'-separated.
fn parse_qs(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| {
            (
                String::from_utf8_lossy(&unquote(k, true)).into_owned(),
                String::from_utf8_lossy(&unquote(v, true)).into_owned(),
            )
        })
        .collect()
}

/// Python's `int(text)` for base 10: Ok(Some(n)), Ok(None) when valid but beyond i64, or Err.
fn py_int(text: &str) -> Result<Option<i64>, String> {
    let error = || format!("invalid literal for int() with base 10: {}", py_repr(text));
    let t = text.trim();
    let (negative, digits) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let valid = !digits.is_empty()
        && !digits.starts_with('_')
        && !digits.ends_with('_')
        && !digits.contains("__")
        && digits.bytes().all(|c| c.is_ascii_digit() || c == b'_');
    if !valid {
        return Err(error());
    }
    let digits: String = digits.chars().filter(|c| *c != '_').collect();
    let n: Option<i64> = digits
        .parse::<i64>()
        .ok()
        .map(|n| if negative { -n } else { n });
    Ok(n)
}

/// Python's `posixpath.normpath` for an absolute path.
fn normpath(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    format!("/{}", parts.join("/"))
}

/// The asset a static request names, as SimpleHTTPRequestHandler's translate_path finds it:
/// '..', '.', and any part with a backslash or drive colon are dropped, so nothing outside the
/// web build can be named. None for a NUL byte or an undecodable path.
fn static_path(raw: &str) -> Option<String> {
    let path = raw.split('?').next().unwrap().split('#').next().unwrap();
    let trailing_slash = path.trim_end().ends_with('/');
    let decoded = String::from_utf8(unquote(path, false)).ok()?;
    if decoded.contains('\0') {
        return None;
    }
    let normalized = normpath(&decoded);
    let words: Vec<&str> = normalized
        .split('/')
        .filter(|w| !w.is_empty() && *w != "." && *w != ".." && !w.contains(['\\', ':']))
        .collect();
    let rel = words.join("/");
    if trailing_slash {
        Some(if rel.is_empty() {
            "index.html".into()
        } else {
            format!("{rel}/index.html")
        })
    } else if rel.is_empty() {
        None
    } else {
        Some(rel)
    }
}

fn mime(path: &str) -> &'static str {
    let ext = path
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "html" | "htm" => "text/html",
        "js" | "mjs" => "text/javascript",
        "css" => "text/css",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/vnd.microsoft.icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "txt" => "text/plain",
        "xml" => "text/xml",
        _ => "application/octet-stream",
    }
}

struct Reply {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

fn reply(value: Value, status: u16) -> Reply {
    Reply {
        status,
        headers: vec![
            ("Content-Type", "application/json".into()),
            ("Cache-Control", "no-store".into()),
            ("X-Content-Type-Options", "nosniff".into()),
        ],
        body: python_json(&value).into_bytes(),
    }
}

fn error(message: &str, status: u16) -> Reply {
    reply(json!({"error": message}), status)
}

/// What BaseHTTPRequestHandler.send_error sends.
fn error_page(status: u16, message: &str) -> Reply {
    // As Python's send_error: the message may quote the request, so it is escaped.
    let message = message
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;");
    let body = format!(
        "<!DOCTYPE HTML>\n<html lang=\"en\">\n    <head>\n        <meta charset=\"utf-8\">\n        <title>Error response</title>\n    </head>\n    <body>\n        <h1>Error response</h1>\n        <p>Error code: {status}</p>\n        <p>Message: {message}.</p>\n    </body>\n</html>\n"
    );
    Reply {
        status,
        headers: vec![("Content-Type", "text/html;charset=utf-8".into())],
        body: body.into_bytes(),
    }
}

fn html(body: Vec<u8>) -> Reply {
    Reply {
        status: 200,
        headers: vec![
            ("Content-Type", "text/html; charset=utf-8".into()),
            ("Cache-Control", "no-store".into()),
        ],
        body,
    }
}

struct Req<'a> {
    request: &'a Request,
    ctx: &'a Ctx,
}

impl Req<'_> {
    fn local_host(&self) -> bool {
        // Rejects DNS-rebinding requests addressed to another host name.
        let port = self.ctx.port;
        header(self.request, "Host")
            .is_some_and(|h| h == format!("127.0.0.1:{port}") || h == format!("localhost:{port}"))
    }

    fn origin_ok(&self) -> bool {
        let port = self.ctx.port;
        let origin = match header(self.request, "Origin") {
            Some(o) => o.to_string(),
            None => format!("http://{}", header(self.request, "Host").unwrap_or("")),
        };
        self.local_host()
            && (origin == format!("http://127.0.0.1:{port}")
                || origin == format!("http://localhost:{port}"))
    }

    fn remote_origin(&self) -> Option<String> {
        let origin = header(self.request, "Origin")?;
        (self.local_host() && self.ctx.remote_origins.iter().any(|o| o == origin))
            .then(|| origin.to_string())
    }

    fn api_ok(&self) -> bool {
        self.origin_ok() || self.remote_origin().is_some()
    }
}

/// Python's `http.server` turns a leading '//' into '/' (gh-87389, open redirects).
fn request_path(url: &str) -> String {
    if url.starts_with("//") {
        format!("/{}", url.trim_start_matches('/'))
    } else {
        url.to_string()
    }
}

/// How long /api/host/layout holds a request before answering with an unchanged layout.
pub const LAYOUT_WAIT_S: f64 = 10.0;
/// The most pages that may wait on /api/host/layout at once; one more is answered at once.
const LAYOUT_WAITERS_MAX: i64 = 16;

/// Long poll for Key legends: Automatic. Answers when the computer's layout is no longer
/// `known` (its osLayout id), or after LAYOUT_WAIT_S. Keybard asks only while its tab is
/// visible. The wait runs on a thread of its own, so waiting pages never hold up the server.
fn wait_for_layout(request: Request, ctx: Arc<Ctx>, known: String, origin: Option<String>) {
    let key = |state: &HostState| -> String {
        if state.os_layout.get("available") == Some(&Value::Bool(true)) {
            state
                .os_layout
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        } else {
            String::new()
        }
    };
    let answer = move |request: Request, layout: Value| {
        let mut out = reply(json!({"osLayout": layout}), 200);
        finish(&mut out, origin);
        send(request, out);
    };
    {
        let mut state = ctx.state.lock().unwrap();
        if key(&state) != known || state.layout_waiters >= LAYOUT_WAITERS_MAX {
            let layout = state.os_layout.clone();
            drop(state);
            return answer(request, layout);
        }
        // Counted from here, so the Overlay starts reading the layout before the thread runs.
        state.layout_waiters += 1;
    }
    std::thread::spawn(move || {
        let deadline = monotonic() + LAYOUT_WAIT_S;
        let layout = loop {
            {
                let mut state = ctx.state.lock().unwrap();
                if key(&state) != known || monotonic() >= deadline {
                    state.layout_waiters -= 1;
                    break state.os_layout.clone();
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        // A tab hidden or closed while waiting has gone: the answer is simply dropped.
        answer(request, layout);
    });
}

/// The headers every response carries, and the one a hosted Keybard page needs.
fn finish(reply: &mut Reply, remote_api_origin: Option<String>) {
    // No website may frame the Overlay's pages (clickjacking the Trainer controls).
    reply.headers.push(("X-Frame-Options", "DENY".into()));
    reply
        .headers
        .push(("Content-Security-Policy", "frame-ancestors 'none'".into()));
    if let Some(origin) = remote_api_origin {
        reply.headers.push(("Access-Control-Allow-Origin", origin));
        reply.headers.push(("Vary", "Origin".into()));
    }
}

fn send(request: Request, reply: Reply) {
    let mut response = Response::from_data(reply.body)
        .with_status_code(reply.status)
        .with_chunked_threshold(usize::MAX);
    for (name, value) in reply.headers {
        if let Ok(h) = Header::from_bytes(name.as_bytes(), value.as_bytes()) {
            response.add_header(h);
        }
    }
    let _ = request.respond(response);
}

fn handle(mut request: Request, ctx: &Arc<Ctx>) {
    let raw = request_path(request.url());
    let path = split_url(&raw).0.to_string();
    if path == "/api/host/layout" && matches!(request.method(), Method::Get) {
        let req = Req {
            request: &request,
            ctx,
        };
        if req.api_ok() {
            let known: String = parse_qs(split_url(&raw).1)
                .into_iter()
                .find(|(k, _)| k == "known")
                .map(|(_, v)| v.chars().take(64).collect())
                .unwrap_or_default();
            let origin = req.remote_origin();
            return wait_for_layout(request, ctx.clone(), known, origin);
        }
    }
    let reply = {
        let req = Req {
            request: &request,
            ctx,
        };
        match request.method() {
            Method::Get | Method::Head => do_get(&req, &raw),
            Method::Options => do_options(&req, &path),
            Method::Post => None,
            other => Some(error_page(
                501,
                &format!("Unsupported method ({})", py_repr(other.as_str())),
            )),
        }
    };
    let reply = match reply {
        Some(reply) => reply,
        None => do_post(&mut request, ctx, &raw),
    };
    let mut reply = reply;
    let origin = {
        let req = Req {
            request: &request,
            ctx,
        };
        req.remote_origin()
            .filter(|_| path.starts_with("/api/host/"))
    };
    finish(&mut reply, origin);
    send(request, reply);
}

fn do_options(req: &Req, path: &str) -> Option<Reply> {
    if req.remote_origin().is_none() || !path.starts_with("/api/host/") {
        return Some(error("Local origin required", 403));
    }
    Some(Reply {
        status: 204,
        headers: vec![
            ("Access-Control-Allow-Methods", "GET, POST".into()),
            (
                "Access-Control-Allow-Headers",
                "Content-Type, X-Keybard-Token".into(),
            ),
            ("Access-Control-Allow-Private-Network", "true".into()),
            ("Access-Control-Max-Age", "600".into()),
        ],
        body: Vec::new(),
    })
}

fn do_get(req: &Req, raw: &str) -> Option<Reply> {
    let ctx = req.ctx;
    let (path, query) = split_url(raw);
    let allowed = if path.starts_with("/api/host/") {
        req.api_ok()
    } else {
        req.origin_ok()
    };
    if !allowed {
        return Some(error("Local origin required", 403));
    }
    if path == "/api/host/apps" {
        // App rules: the app in front and the apps with windows, for Keybard's app picker.
        // Which apps someone runs is private, so this also needs the session token.
        let token = ctx.state.lock().unwrap().token.clone();
        if !same(header(req.request, "X-Keybard-Token").unwrap_or(""), &token) {
            return Some(error("Local host authorization required", 403));
        }
        let apps = ctx.apps.lock().unwrap().clone();
        let value = match apps {
            Some(apps) => apps(),
            None => {
                json!({"platform": crate::app_rules::platform_name(), "foreground": null, "apps": []})
            }
        };
        return Some(reply(value, 200));
    }
    if path == "/api/host/bootstrap" {
        let token = ctx.state.lock().unwrap().token.clone();
        let mut value = json!({"token": token, "apiVersion": 1, "paranoid": ctx.paranoid});
        if let (Some(value), Some(build)) = (value.as_object_mut(), ctx.build.as_object()) {
            // Python's dict(token=..., **build) can't replace these either.
            for (k, v) in build {
                if !matches!(k.as_str(), "token" | "apiVersion" | "paranoid") {
                    value.insert(k.clone(), v.clone());
                }
            }
        }
        return Some(reply(value, 200));
    }
    if path == "/api/host/state" {
        let query = parse_qs(query);
        let first = |name: &str| {
            query
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        };
        let revision = match py_int(first("layout").unwrap_or("-1")) {
            Ok(revision) => revision,
            Err(_) => return Some(error("Invalid layout revision", 400)),
        };
        let overlay: Vec<&str> = query
            .iter()
            .filter(|(k, _)| k == "overlay")
            .map(|(_, v)| v.as_str())
            .collect();
        let mut state = ctx.state.lock().unwrap();
        // A page drawing the overlay (?hostOverlay) shows the layer and held keys: read them fast.
        if overlay == ["1"] {
            state.polled_at = monotonic();
        }
        // The app's own overlay page, never a website, reports that it is still running.
        if req.origin_ok() && query.iter().any(|(k, v)| k == "alive" && v == "1") {
            state.alive_at = monotonic();
            return Some(reply(json!({"alive": true}), 200));
        }
        state.read_at = monotonic();
        // A revision beyond i64 is never the current one (None never matches either).
        return Some(reply(state.snapshot(revision), 200));
    }
    if let Some(page) = &ctx.page {
        if path != "/" && path != "/index.html" {
            return Some(error("Not found", 404));
        }
        return Some(html(page.clone()));
    }
    if path == "/" || path == "/index.html" {
        return Some(match ctx.assets.read("index.html") {
            Some(body) => html(replace_all(&body, HTML_TAG, MARKED_HTML_TAG)),
            None => error_page(404, "File not found"),
        });
    }
    if path.starts_with("/api/") {
        return Some(error("Unknown API", 404));
    }
    Some(
        match static_path(raw).and_then(|rel| ctx.assets.read(&rel).map(|body| (rel, body))) {
            Some((rel, body)) => Reply {
                status: 200,
                headers: vec![("Content-Type", mime(&rel).into())],
                body,
            },
            None => error_page(404, "File not found"),
        },
    )
}

/// A 400 with Python's `str(KeyError(name))`.
fn key_error(name: &str) -> (u16, String) {
    (400, format!("'{name}'"))
}

fn do_post(request: &mut Request, ctx: &Ctx, raw: &str) -> Reply {
    let (api_ok, origin_ok) = {
        let req = Req { request, ctx };
        (req.api_ok(), req.origin_ok())
    };
    let token = ctx.state.lock().unwrap().token.clone();
    if !api_ok || !same(header(request, "X-Keybard-Token").unwrap_or(""), &token) {
        return error("Local host authorization required", 403);
    }
    match post(request, ctx, raw, origin_ok) {
        Ok(reply) => reply,
        Err((status, message)) => error(&message, status),
    }
}

fn post(
    request: &mut Request,
    ctx: &Ctx,
    raw: &str,
    origin_ok: bool,
) -> Result<Reply, (u16, String)> {
    let bad = |m: &str| (400u16, m.to_string());
    let length = py_int(header(request, "Content-Length").unwrap_or("0")).map_err(|e| (400, e))?;
    let length = match length {
        Some(n) if (1..=16384).contains(&n) => n as u64,
        _ => return Err(bad("Invalid request size")),
    };
    let mut body = Vec::new();
    request
        .as_reader()
        .take(length)
        .read_to_end(&mut body)
        .map_err(|e| (400, e.to_string()))?;
    let value: Value = serde_json::from_slice(&body).map_err(|e| (400, e.to_string()))?;
    if !value.is_object() {
        return Err(bad("Expected an object"));
    }
    if raw == "/api/host/config" {
        let config = value.get("config").ok_or_else(|| key_error("config"))?;
        let revision = value.get("revision").ok_or_else(|| key_error("revision"))?;
        let result = ctx.state.lock().unwrap().configure(config, revision);
        let revision = match result {
            Ok(revision) => revision,
            Err(e @ ConfigError::Changed) => return Err((409, e.to_string())),
            Err(ConfigError::Invalid(e)) => return Err((400, e)),
            Err(ConfigError::Save(_)) => {
                return Err((500, "Could not save local preferences".into()));
            }
        };
        (ctx.dispatch)(json!({"op": "configure"}));
        return Ok(reply(json!({"revision": revision}), 200));
    }
    if raw == "/api/host/quit" {
        // A newer start asks this one to quit. Only the local page or program, never a website,
        // and never a paranoid Overlay, which takes no commands beyond its own.
        if ctx.paranoid || !origin_ok {
            return Ok(error("Local origin required", 403));
        }
        (ctx.dispatch)(json!({"op": "quit"}));
        return Ok(reply(json!({"accepted": true}), 202));
    }
    if raw == "/api/host/gnome-extension" {
        // GNOME on Wayland: install and turn on Keybard Overlay's own GNOME extension, on a click
        // in Keybard's App Layers panel (nothing but the bundled copy; see gnome.rs).
        let install = ctx.gnome_install.lock().unwrap().clone();
        let Some(install) = install else {
            return Ok(error("Not on GNOME on Wayland", 404));
        };
        let (ok, message) = install();
        let apps = ctx.apps.lock().unwrap().clone();
        let gnome = apps.map_or(Value::Null, |apps| {
            apps().get("gnome").cloned().unwrap_or(Value::Null)
        });
        return Ok(reply(
            json!({"ok": ok, "message": message, "gnome": gnome}),
            200,
        ));
    }
    if raw != "/api/host/command" {
        return Ok(error("Unknown API", 404));
    }
    const OPS: &[&str] = &[
        "show",
        "place",
        "connect",
        "disconnect",
        "reload",
        "refresh",
        "scan",
        "practice",
        "pointingLook",
    ];
    let test_state = std::env::var("KBO_TEST_STATE").as_deref() == Ok("1");
    let op = value
        .get("op")
        .and_then(Value::as_str)
        .filter(|op| OPS.contains(op) || (test_state && *op == "testState"));
    let Some(op) = op else {
        return Err(bad("Unknown command"));
    };
    if op == "show" && !value.get("value").is_some_and(Value::is_boolean) {
        return Err(bad("Expected boolean"));
    }
    if op == "practice" {
        let key = |x: &Value| is_int(x) && x.as_i64().is_some_and(|n| (0..60).contains(&n));
        let hidden_ok = value
            .get("hidden")
            .and_then(Value::as_array)
            .is_some_and(|h| h.len() <= 60 && h.iter().all(key));
        if !hidden_ok {
            return Err(bad("Invalid hidden keys"));
        }
        if let Some(target) = value.get("target").filter(|t| !t.is_null())
            && !key(target)
        {
            return Err(bad("Invalid target"));
        }
    }
    if op == "connect" && !value.get("id").is_some_and(Value::is_string) {
        return Err(bad("Expected device ID"));
    }
    if op == "pointingLook" {
        // How the overlay draws the board's pointing devices; never sent to the board.
        ctx.state
            .lock()
            .unwrap()
            .set_pointing_look(&value)
            .map_err(|e| (400, e))?;
    }
    (ctx.dispatch)(value);
    Ok(reply(json!({"accepted": true}), 202))
}
