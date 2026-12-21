//! What a new Overlay start does when another Overlay already holds the single-instance lock
//! (port of `keybard_host/handoff.py`, plus `running_mode`, `controls_url` and `KEYBARD_URL`
//! from `keybard_host/__main__.py`).
//!
//! Same build: show the running one's controls. Another build: ask it to quit (localhost only,
//! with its session token), wait for the lock, then start. If it can't be asked or doesn't let
//! go, say so plainly and exit, so nobody keeps testing an old build without knowing.
//! No process is ever killed by name.

use crate::build_info::build_label;
use serde_json::{Value, json};
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// Exit code of a start that refused; the start scripts show the message.
pub const REFUSED: i32 = 3;

/// The Keybard page that Open Keybard opens.
pub const KEYBARD_URL: &str = "https://keybard.svalboard.com/#overlay";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// The same build is running: show its controls.
    Open,
    /// The other build let go of the lock: start.
    Start,
    /// Exit with `REFUSED` and show the message.
    Refuse,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Action::Open => "open",
            Action::Start => "start",
            Action::Refuse => "refuse",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub action: Action,
    pub message: String,
}

impl Outcome {
    fn new(action: Action, message: String) -> Outcome {
        Outcome { action, message }
    }
}

pub fn refusal(running: Option<&Value>) -> String {
    let older = match running {
        None => true,
        Some(r) => {
            !crate::build_info::truthy(Some(r))
                || matches!(r.get("version"), None | Some(Value::Null))
                || r.get("version").and_then(Value::as_str) == Some("unknown")
        }
    };
    let name = if older {
        "an older build".to_string()
    } else {
        build_label(running)
    };
    format!(
        "Another Keybard Overlay ({name}) is running. Quit it from its tray icon, then start this one again."
    )
}

pub fn same_build(a: &Value, b: &Value) -> bool {
    ["version", "keybardCommit", "testBuild"]
        .iter()
        .all(|k| a.get(k).unwrap_or(&Value::Null) == b.get(k).unwrap_or(&Value::Null))
}

/// A reply from `request`.
#[derive(Clone, Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// The first header with this name (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// One plain HTTP/1.1 request to an `http://host:port/` URL (loopback in practice), with
/// `Connection: close`. `target` is sent as is after the URL's own path is dropped when it
/// starts with '/', or appended to it otherwise. Headers are sent in order after Host
/// (a `Host` given in `headers` replaces the default one).
pub fn request(
    method: &str,
    url: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    timeout: Duration,
) -> io::Result<HttpResponse> {
    let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidInput, m.to_string());
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| bad("only http:// URLs"))?;
    let (authority, base) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| bad("bad port"))?),
        None => (authority, 80),
    };
    let target = if target.starts_with('/') {
        target.to_string()
    } else {
        format!("{base}{target}")
    };
    let addr = (host, port)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| bad("no address"))?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    // As urllib: the port is left out of Host for port 80.
    let host_header = if port == 80 {
        host.to_string()
    } else {
        authority.to_string()
    };
    let mut head = format!("{method} {target} HTTP/1.1\r\n");
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("Host")) {
        head += &format!("Host: {host_header}\r\n");
    }
    for (k, v) in headers {
        head += &format!("{k}: {v}\r\n");
    }
    if let Some(body) = body {
        head += &format!("Content-Length: {}\r\n", body.len());
    }
    head += "Connection: close\r\n\r\n";
    stream.write_all(head.as_bytes())?;
    if let Some(body) = body {
        stream.write_all(body)?;
    }
    let mut raw = Vec::new();
    stream.take(8 << 20).read_to_end(&mut raw)?;
    parse_response(&raw)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad HTTP response"))
}

fn parse_response(raw: &[u8]) -> Option<HttpResponse> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..end]).ok()?;
    let mut lines = head.split("\r\n");
    let status: u16 = lines.next()?.split_whitespace().nth(1)?.parse().ok()?;
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    let rest = &raw[end + 4..];
    let find = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };
    let body = if find("Transfer-Encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        let mut body = Vec::new();
        let mut rest = rest;
        loop {
            let line_end = rest.windows(2).position(|w| w == b"\r\n")?;
            let size = std::str::from_utf8(&rest[..line_end]).ok()?;
            let size = usize::from_str_radix(size.split(';').next()?.trim(), 16).ok()?;
            rest = &rest[line_end + 2..];
            if size == 0 {
                break;
            }
            body.extend_from_slice(rest.get(..size)?);
            rest = rest.get(size + 2..)?;
        }
        body
    } else if let Some(length) = find("Content-Length").and_then(|v| v.parse::<usize>().ok()) {
        rest.get(..length)?.to_vec()
    } else {
        rest.to_vec()
    };
    Some(HttpResponse {
        status,
        headers,
        body,
    })
}

/// The running Overlay's bootstrap (build and session token), or None if it doesn't answer.
pub fn fetch_bootstrap(url: &str, timeout: Duration) -> Option<Value> {
    let r = request("GET", url, "api/host/bootstrap", &[], None, timeout).ok()?;
    if !(200..300).contains(&r.status) {
        return None;
    }
    serde_json::from_slice::<Value>(&r.body)
        .ok()
        .filter(Value::is_object)
}

/// True if the running Overlay accepted. An Overlay from before this existed answers 404.
pub fn ask_to_quit(url: &str, token: Option<&str>, timeout: Duration) -> bool {
    let headers = [
        ("X-Keybard-Token", token.unwrap_or("")),
        ("Content-Type", "application/json"),
    ];
    request("POST", url, "api/host/quit", &headers, Some(b"{}"), timeout)
        .is_ok_and(|r| r.status == 202)
}

/// `mine`: this build's `build_info()`. `try_lock()`: one short attempt at the lock, true if taken.
/// `fetch` and `ask` are normally `fetch_bootstrap` (2 s) and `ask_to_quit` (3 s); `wait` is
/// normally 10 s and `sleep` `std::thread::sleep`. See `hand_off_default`.
pub fn hand_off(
    url: &str,
    mine: &Value,
    mut try_lock: impl FnMut() -> bool,
    mut fetch: impl FnMut(&str) -> Option<Value>,
    mut ask: impl FnMut(&str, Option<&str>) -> bool,
    wait: Duration,
    mut sleep: impl FnMut(Duration),
) -> Outcome {
    let Some(running) = fetch(url) else {
        return Outcome::new(Action::Refuse, refusal(None));
    };
    let version = running
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let theirs = json!({
        "version": version,
        "keybardCommit": running.get("keybardCommit").cloned().unwrap_or(Value::Null),
        "testBuild": running.get("testBuild") == Some(&Value::Bool(true)),
    });
    if version != "unknown" && same_build(mine, &theirs) {
        return Outcome::new(Action::Open, String::new());
    }
    if !ask(url, running.get("token").and_then(Value::as_str)) {
        return Outcome::new(Action::Refuse, refusal(Some(&theirs)));
    }
    let deadline = Instant::now() + wait;
    loop {
        if try_lock() {
            return Outcome::new(Action::Start, String::new());
        }
        if Instant::now() >= deadline {
            return Outcome::new(Action::Refuse, refusal(Some(&theirs)));
        }
        sleep(Duration::from_millis(200));
    }
}

/// `hand_off` with the real bootstrap fetch, quit request, a 10 s wait and real sleeps.
pub fn hand_off_default(url: &str, mine: &Value, try_lock: impl FnMut() -> bool) -> Outcome {
    hand_off(
        url,
        mine,
        try_lock,
        |u| fetch_bootstrap(u, Duration::from_secs(2)),
        |u, t| ask_to_quit(u, t, Duration::from_secs(3)),
        Duration::from_secs(10),
        std::thread::sleep,
    )
}

/// True/False for a running Overlay's paranoid mode, None if it can't be told.
pub fn running_mode(url: &str) -> Option<bool> {
    fetch_bootstrap(url, Duration::from_secs(2))
        .map(|b| b.get("paranoid") == Some(&Value::Bool(true)))
}

/// Where Open Keybard goes: the website's Overlay page, or in paranoid mode the
/// Keybard Paranoid this Overlay serves itself, since paranoid mode trusts no website.
pub fn controls_url(paranoid: bool, local_url: &str, keybard_url: &str) -> String {
    if paranoid { local_url } else { keybard_url }.to_string()
}

/// The settings folder's name (it names the lock too). A test instance (`--instance <name>`)
/// gets its own, so it never hands off to, asks to quit, or shares files with the installed
/// one. 'Keybard Host' is the app's earlier name; it stays for upgrade safety.
pub fn instance_folder(instance: Option<&str>) -> Result<String, String> {
    let Some(name) = instance else {
        return Ok("Keybard Host".to_string());
    };
    let ok = !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !ok {
        return Err("--instance takes a short name of letters, digits, - and _".to_string());
    }
    Ok(format!("Keybard Host {name}"))
}

#[cfg(test)]
mod instance_tests {
    use super::*;

    #[test]
    fn instance_folders() {
        assert_eq!(instance_folder(None).unwrap(), "Keybard Host");
        assert_eq!(
            instance_folder(Some("test-2_b")).unwrap(),
            "Keybard Host test-2_b"
        );
        for bad in ["", "a b", "../x", "x/y", &"x".repeat(33), "é"] {
            assert!(instance_folder(Some(bad)).is_err(), "{bad}");
        }
    }
}
