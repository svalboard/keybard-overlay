//! Keeping the overlay page alive, and saying in overlay.log when it wasn't: its warnings and
//! errors, a renderer that crashed or was killed, a page that didn't load. Port of
//! `LocalPage.javaScriptConsoleMessage` and `Surface.renderer_gone` in keybard_host/__main__.py.
//! The app shell feeds these from its web view (WebView2's DevTools events on Windows).

use serde_json::Value;

/// The path of a page address, without its scheme, host or query (never a whole address).
pub fn url_path(url: &str) -> String {
    let rest = match url.split_once("://") {
        Some((_, rest)) => rest.find('/').map_or("", |at| &rest[at..]),
        None => url,
    };
    rest.split(['?', '#']).next().unwrap_or("").to_string()
}

/// A console message the log keeps: (warning | error, text, path, line). Info and debug messages
/// are left out, as Qt's InfoMessageLevel is. `event` is the DevTools event's name, `params` its
/// parameters (Runtime.consoleAPICalled or Runtime.exceptionThrown).
pub fn console_message(event: &str, params: &Value) -> Option<(&'static str, String, String, i64)> {
    match event {
        "Runtime.consoleAPICalled" => {
            let kind = match params["type"].as_str()? {
                "warning" => "warning",
                "error" | "assert" => "error",
                _ => return None,
            };
            let text = params["args"]
                .as_array()
                .map(|args| {
                    args.iter()
                        .map(|arg| match &arg["value"] {
                            Value::String(s) => s.clone(),
                            Value::Null => arg["description"].as_str().map_or_else(
                                || arg["type"].as_str().unwrap_or("").to_string(),
                                str::to_string,
                            ),
                            other => other.to_string(),
                        })
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            let frame = &params["stackTrace"]["callFrames"][0];
            Some((
                kind,
                text,
                url_path(frame["url"].as_str().unwrap_or("")),
                frame["lineNumber"].as_i64().map_or(0, |n| n + 1),
            ))
        }
        "Runtime.exceptionThrown" => {
            let details = &params["exceptionDetails"];
            let headline = details["exception"]["description"]
                .as_str()
                .and_then(|d| d.lines().next())
                .unwrap_or("");
            let text = match details["text"].as_str().unwrap_or("Uncaught") {
                t if headline.is_empty() => t.to_string(),
                t => format!("{t} {headline}"),
            };
            Some((
                "error",
                text,
                url_path(details["url"].as_str().unwrap_or("")),
                details["lineNumber"].as_i64().map_or(0, |n| n + 1),
            ))
        }
        _ => None,
    }
}

/// The log line for a console message, as Python writes it.
pub fn console_line(kind: &str, text: &str, path: &str, line: i64) -> String {
    let text: String = text.chars().take(300).collect();
    let path = if path.is_empty() { "page" } else { path };
    format!("overlay page {kind}: {text} ({path}:{line})")
}

/// The same message again within this many seconds is logged once.
pub const REPEAT: f64 = 10.0;

/// Leaves out a message the same as the last one, within [`REPEAT`] seconds.
#[derive(Default)]
pub struct Repeats {
    last: Option<(String, f64)>,
}

impl Repeats {
    pub fn fresh(&mut self, message: &str, now: f64) -> bool {
        if let Some((last, at)) = &self.last
            && last == message
            && now - at < REPEAT
        {
            return false;
        }
        self.last = Some((message.to_string(), now));
        true
    }
}

/// When to load a page whose renderer ended: at once the first time, after a pause if it keeps
/// dying (more than 3 in a minute), so a renderer that can't start doesn't spin.
#[derive(Default)]
pub struct RendererLosses {
    times: Vec<f64>,
}

impl RendererLosses {
    /// Seconds to wait before loading the page again.
    pub fn lost(&mut self, now: f64) -> f64 {
        self.times.retain(|t| now - t < 60.0);
        self.times.push(now);
        if self.times.len() <= 3 { 0.0 } else { 30.0 }
    }
}

/// The log line for a renderer that ended.
pub fn renderer_line(status: &str, code: i64, delay: f64) -> String {
    let later = if delay > 0.0 {
        format!(" in {} s", delay as i64)
    } else {
        String::new()
    };
    format!("overlay renderer ended ({status}, exit code {code}); reloading the overlay{later}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn paths_only() {
        assert_eq!(
            url_path("http://127.0.0.1:5178/assets/index-abc.js?v=1"),
            "/assets/index-abc.js"
        );
        assert_eq!(url_path("http://127.0.0.1:5178/?hostOverlay=1"), "/");
        assert_eq!(url_path(""), "");
        assert_eq!(url_path("https://example.com"), "");
    }

    #[test]
    fn warnings_and_errors_only() {
        let warn = json!({"type": "warning", "args": [{"type": "string", "value": "Keybard Overlay: no update for 1400 ms; the preview is paused"}],
            "stackTrace": {"callFrames": [{"url": "http://127.0.0.1:5178/assets/index-x.js", "lineNumber": 41}]}});
        let (kind, text, path, line) = console_message("Runtime.consoleAPICalled", &warn).unwrap();
        assert_eq!(
            console_line(kind, &text, &path, line),
            "overlay page warning: Keybard Overlay: no update for 1400 ms; the preview is paused (/assets/index-x.js:42)"
        );
        let log = json!({"type": "log", "args": [{"type": "string", "value": "x"}]});
        assert!(console_message("Runtime.consoleAPICalled", &log).is_none());
        let error = json!({"type": "error", "args": [{"type": "number", "value": 3}, {"type": "object", "description": "Error: boom"}]});
        let (kind, text, path, _) = console_message("Runtime.consoleAPICalled", &error).unwrap();
        assert_eq!(
            (kind, text.as_str(), path.as_str()),
            ("error", "3 Error: boom", "")
        );
        assert!(
            console_line(kind, &"x".repeat(400), "", 0)
                .contains(&format!("{} (page:0)", "x".repeat(300)))
        );
        let thrown = json!({"exceptionDetails": {"text": "Uncaught", "lineNumber": 9, "url": "http://127.0.0.1:1/a.js",
            "exception": {"description": "TypeError: x is not a function\n    at f (a.js:10:3)"}}});
        let (kind, text, path, line) = console_message("Runtime.exceptionThrown", &thrown).unwrap();
        assert_eq!(
            console_line(kind, &text, &path, line),
            "overlay page error: Uncaught TypeError: x is not a function (/a.js:10)"
        );
    }

    #[test]
    fn repeats_within_ten_seconds_are_left_out() {
        let mut r = Repeats::default();
        assert!(r.fresh("a", 0.0));
        assert!(!r.fresh("a", 5.0));
        assert!(r.fresh("b", 6.0));
        assert!(r.fresh("a", 7.0));
        assert!(r.fresh("a", 17.5));
    }

    #[test]
    fn a_renderer_that_keeps_dying_waits() {
        let mut r = RendererLosses::default();
        assert_eq!(r.lost(0.0), 0.0);
        assert_eq!(r.lost(1.0), 0.0);
        assert_eq!(r.lost(2.0), 0.0);
        assert_eq!(r.lost(3.0), 30.0);
        assert_eq!(r.lost(70.0), 0.0); // a minute later: at once again
        assert_eq!(
            renderer_line("RenderProcessExited", 1, 30.0),
            "overlay renderer ended (RenderProcessExited, exit code 1); reloading the overlay in 30 s"
        );
        assert_eq!(
            renderer_line("crashed", -1, 0.0),
            "overlay renderer ended (crashed, exit code -1); reloading the overlay"
        );
    }
}
