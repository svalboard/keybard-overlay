//! Ports of tests/test_server.py, the server parts of test_pointing.py and test_boards.py,
//! plus security checks the Python tests don't make.

#[path = "common_server/mod.rs"]
mod common;

use common::{Options, TempDir, json, serve};
use keybard_overlay_core::server::{
    DirAssets, REMOTE_ORIGINS, is_paranoid_page, load_paranoid_page, paranoid_policy_ok,
    web_base_problem,
};
use keybard_overlay_core::state::defaults;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const PROD: &str = "https://keybard.svalboard.com";
const STRICT: &str = "default-src 'none'; script-src 'sha256-AAAA'; style-src 'unsafe-inline'; connect-src 'self' data: blob:; base-uri 'none'; form-action 'none'";

fn paranoid_page(policy: &str) -> String {
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"UTF-8\" />\n<meta http-equiv=\"Content-Security-Policy\" content=\"{policy}\">\n</head><body></body></html>"
    )
}

// --- ServerTests ---

#[test]
fn test_local_assets_and_authorized_commands() {
    let s = serve(Options::default());
    let r = s.get("/", &[]);
    assert!(String::from_utf8_lossy(&r.body).contains("data-keybard-host=\"true\""));
    assert_eq!(
        s.post(
            "/api/host/command",
            &json!({"op": "show", "value": false}),
            &[]
        )
        .status,
        202
    );
    // Keybard asks for a refresh after it writes to the board.
    assert_eq!(
        s.post("/api/host/command", &json!({"op": "refresh"}), &[])
            .status,
        202
    );
    assert_eq!(
        s.commands(),
        vec![
            json!({"op": "show", "value": false}),
            json!({"op": "refresh"})
        ]
    );
}

#[test]
fn test_foreign_origin_missing_token_and_write_commands_rejected() {
    let s = serve(Options::default());
    let token = s.token();
    let cases: Vec<(Value, Option<Vec<(&str, &str)>>, u16)> = vec![
        (
            json!({"op": "show", "value": true}),
            Some(vec![
                ("X-Keybard-Token", token.as_str()),
                ("Origin", "https://evil.example"),
            ]),
            403,
        ),
        (
            json!({"op": "show", "value": true}),
            Some(vec![("Content-Type", "application/json")]),
            403,
        ),
        (json!({"op": "flash"}), None, 400),
        (
            json!({"op": "practice", "hidden": [99], "target": null}),
            None,
            400,
        ),
    ];
    for (value, headers, expected) in cases {
        let r = match headers {
            Some(h) => s.post_with("/api/host/command", &value, &h),
            None => s.post("/api/host/command", &value, &[]),
        };
        assert_eq!(r.status, expected, "{value}");
    }
    assert!(s.commands().is_empty());
}

#[test]
fn test_configuration_revision_conflict() {
    let s = serve(Options::default());
    let r = s.post(
        "/api/host/config",
        &json!({"config": defaults(), "revision": 0}),
        &[],
    );
    assert_eq!(json(&r)["revision"], 1);
    let r = s.post(
        "/api/host/config",
        &json!({"config": defaults(), "revision": 0}),
        &[],
    );
    assert_eq!(r.status, 409);
    assert_eq!(
        json(&r)["error"],
        "Configuration changed; refresh and try again"
    );
}

// --- RemoteOriginTests ---

#[test]
fn test_hosted_keybard_reads_state_and_posts_with_token() {
    let s = serve(Options::default());
    let r = s.get("/api/host/bootstrap", &[("Origin", PROD)]);
    assert_eq!(r.header("Access-Control-Allow-Origin"), Some(PROD));
    assert_eq!(json(&r)["token"], s.token());
    let r = s.get("/api/host/state?layout=-1", &[("Origin", PROD)]);
    assert_eq!(r.header("Access-Control-Allow-Origin"), Some(PROD));
    let r = s.post(
        "/api/host/command",
        &json!({"op": "show", "value": true}),
        &[("Origin", PROD)],
    );
    assert_eq!(r.status, 202);
    assert_eq!(r.header("Access-Control-Allow-Origin"), Some(PROD));
    assert_eq!(s.commands(), vec![json!({"op": "show", "value": true})]);
}

#[test]
fn test_only_a_page_drawing_the_overlay_marks_it_on_show() {
    let s = serve(Options::default());
    // Keybard's Overlay dialog polls without the flag: it shows neither layer nor held keys.
    s.get("/api/host/state?layout=-1", &[("Origin", PROD)]);
    assert_eq!(s.state.lock().unwrap().polled_at, 0.0);
    s.get("/api/host/state?layout=-1&overlay=1", &[("Origin", PROD)]);
    assert!(s.state.lock().unwrap().polled_at > 0.0);
}

#[test]
fn test_preflight_allows_token_header_for_hosted_keybard_only() {
    let s = serve(Options::default());
    let r = s.send(
        "OPTIONS",
        "/api/host/command",
        &[
            ("Origin", PROD),
            ("Access-Control-Request-Method", "POST"),
            ("Access-Control-Request-Private-Network", "true"),
        ],
        None,
    );
    assert_eq!(r.status, 204);
    assert_eq!(r.header("Access-Control-Allow-Origin"), Some(PROD));
    assert!(
        r.header("Access-Control-Allow-Headers")
            .unwrap()
            .contains("X-Keybard-Token")
    );
    assert_eq!(
        r.header("Access-Control-Allow-Private-Network"),
        Some("true")
    );
    assert_eq!(r.header("Access-Control-Allow-Methods"), Some("GET, POST"));
    assert_eq!(r.header("Access-Control-Max-Age"), Some("600"));
    let r = s.send(
        "OPTIONS",
        "/api/host/command",
        &[
            ("Origin", "https://evil.example"),
            ("Access-Control-Request-Method", "POST"),
        ],
        None,
    );
    assert_eq!(r.status, 403);
}

#[test]
fn test_hosted_keybard_still_needs_token_and_cannot_load_local_assets() {
    let s = serve(Options::default());
    let r = s.post_with(
        "/api/host/command",
        &json!({"op": "show", "value": true}),
        &[("Content-Type", "application/json"), ("Origin", PROD)],
    );
    assert_eq!(r.status, 403);
    assert_eq!(s.get("/", &[("Origin", PROD)]).status, 403);
}

#[test]
fn test_bleeding_edge_site_is_trusted_like_stable() {
    let s = serve(Options::default());
    let origin = "https://next.keybard.svalboard.com";
    let r = s.get("/api/host/bootstrap", &[("Origin", origin)]);
    assert_eq!(r.header("Access-Control-Allow-Origin"), Some(origin));
    assert_eq!(
        s.post(
            "/api/host/command",
            &json!({"op": "refresh"}),
            &[("Origin", origin)]
        )
        .status,
        202
    );
    assert_eq!(s.commands(), vec![json!({"op": "refresh"})]);
}

#[test]
fn test_untrusted_origins_and_rebinding_rejected() {
    let s = serve(Options::default());
    let lookalikes = [
        "https://svalboard.github.io",
        "http://next.keybard.svalboard.com",
        "https://next.keybard.svalboard.com.evil.example",
        "https://evilnext.keybard.svalboard.com",
        "https://keybard.svalboard.com:8443",
    ];
    let mut cases: Vec<Vec<(&str, &str)>> = vec![
        vec![("Origin", "https://evil.example")],
        vec![("Origin", PROD), ("Host", "evil.example:5178")],
    ];
    cases.extend(lookalikes.iter().map(|o| vec![("Origin", *o)]));
    for headers in cases {
        let r = s.get("/api/host/bootstrap", &headers);
        assert_eq!(r.status, 403, "{headers:?}");
        assert_eq!(r.header("Access-Control-Allow-Origin"), None);
    }
}

// --- Utf8IndexTests ---

#[test]
fn test_non_ascii_index_is_served_as_utf8() {
    let s = serve(Options {
        index: "<html lang=\"en\"><body>Svalboard → Keybard é</body></html>",
        ..Options::default()
    });
    let body = String::from_utf8(s.get("/", &[]).body).unwrap();
    assert!(body.contains("→ Keybard é"));
    assert!(body.contains("data-keybard-host=\"true\""));
}

// --- HardeningTests (test_contained_browser_blocks_non_loopback_traffic is browser.py's) ---

#[test]
fn test_bootstrap_reports_release_and_bundled_keybard() {
    // A source checkout has no build.json: a development build.
    let s = serve(Options::default());
    let data = json(&s.get("/api/host/bootstrap", &[]));
    assert_eq!(
        (&data["version"], &data["keybardCommit"]),
        (&json!("dev"), &Value::Null)
    );
    let paranoid = serve(Options {
        remote: vec![],
        paranoid: true,
        ..Options::default()
    });
    assert_eq!(
        json(&paranoid.get("/api/host/bootstrap", &[]))["paranoid"],
        true
    );
}

#[test]
fn test_paranoid_mode_only_serves_a_verified_paranoid_page() {
    let dir = TempDir::new();
    let root = dir.path().join("web-paranoid");
    std::fs::create_dir_all(&root).unwrap();
    let good = paranoid_page(STRICT);
    std::fs::write(root.join("index.html"), &good).unwrap();
    assert!(is_paranoid_page(&root.join("index.html")).unwrap());
    let assets = DirAssets::new(&root);
    assert!(load_paranoid_page(&assets).is_err()); // no checksum file
    let digest: String = Sha256::digest(good.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    std::fs::write(
        root.join("SHA256SUMS.txt"),
        format!("{digest}  index.html\n"),
    )
    .unwrap();
    let page = load_paranoid_page(&assets).unwrap();
    assert!(String::from_utf8_lossy(&page).contains("data-keybard-host=\"true\""));
    for weak in [
        STRICT.replace("script-src 'sha256-AAAA'", "script-src https:"),
        STRICT.replace("connect-src 'self'", "connect-src *"),
        STRICT.replace("default-src 'none'", "default-src 'self'"),
    ] {
        assert!(!paranoid_policy_ok(&paranoid_page(&weak)), "{weak}");
    }
    assert!(!paranoid_policy_ok(&format!("<!-- {good} -->")));
    std::fs::write(root.join("index.html"), format!("{good}<!-- tampered -->")).unwrap();
    let e = load_paranoid_page(&assets).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidData);
    let s = common::serve_in(
        dir,
        root,
        Options {
            remote: vec![],
            paranoid: true,
            page: Some(page.clone()),
            ..Options::default()
        },
    );
    assert_eq!(s.get("/?hostOverlay=1", &[]).body, page);
    for path in ["/SHA256SUMS.txt", "/other.html", "/assets/x.js"] {
        assert_eq!(s.get(path, &[]).status, 404, "{path}");
    }
}

#[cfg(windows)]
#[test]
fn test_second_host_cannot_share_the_port() {
    use keybard_overlay_core::server::make_server;
    use keybard_overlay_core::state::HostState;
    use std::sync::{Arc, Mutex};
    let s = serve(Options::default());
    let state = Arc::new(Mutex::new(HostState::new(s.dir.path().join("p2.json"))));
    let second = make_server(
        state,
        Arc::new(DirAssets::new(&s.root)),
        Arc::new(|_| {}),
        s.server.port(),
        vec![],
        false,
        None,
        json!({}),
    );
    assert!(second.is_err());
}

// --- test_pointing.py: test_no_github_io_origin and LookOpTests ---

#[test]
fn test_no_github_io_origin() {
    assert!(!REMOTE_ORIGINS.iter().any(|o| o.contains("github.io")));
    assert_eq!(
        REMOTE_ORIGINS,
        [
            "https://keybard.svalboard.com",
            "https://next.keybard.svalboard.com"
        ]
    );
}

#[test]
fn test_look_op_accepted_and_stored_never_dispatched_to_board() {
    let s = serve(Options::default());
    let r = s.post(
        "/api/host/command",
        &json!({"op": "pointingLook", "uid": "42", "left": "black", "sparkle": 0.75}),
        &[],
    );
    assert_eq!(r.status, 202);
    assert_eq!(
        s.state.lock().unwrap().pointing_looks["42"],
        json!({"left": "black", "sparkle": 0.75})
    );
    let r = s.post(
        "/api/host/command",
        &json!({"op": "pointingLook", "uid": "42", "left": "gold"}),
        &[],
    );
    assert_eq!(r.status, 400);
}

#[test]
fn test_config_with_pointing_settings() {
    let s = serve(Options::default());
    let mut config = defaults();
    config["showPointing"] = json!(true);
    let r = s.post(
        "/api/host/config",
        &json!({"config": config, "revision": 0}),
        &[],
    );
    assert_eq!(json(&r)["revision"], 1);
    assert_eq!(s.state.lock().unwrap().config["showPointing"], true);
}

// --- test_boards.py: WebBuildTests ---

#[test]
fn test_a_build_with_the_git_bash_base_is_refused() {
    let good = r#"<script type="module" crossorigin src="/assets/index-a.js"></script><link rel="stylesheet" crossorigin href="/assets/index-b.css">"#;
    assert_eq!(web_base_problem(good), None);
    let broken = good.replace("/assets/", "/Program Files/Git/assets/");
    assert!(
        web_base_problem(&broken)
            .unwrap()
            .contains("/Program Files/Git/assets/index-a.js")
    );
    let moved = good.replace("\"/assets/index-b", "\"/keybard/assets/index-b");
    assert!(
        web_base_problem(&moved)
            .unwrap()
            .contains("/keybard/assets/")
    );
    assert!(web_base_problem("<html></html>").is_some());
}

// --- Added: security checks the Python tests don't make ---

#[test]
fn web_base_problem_message_matches_python() {
    let broken = r#"<script src="/x/a.js"></script><link rel="modulepreload" href="https://cdn.example/b.js"><link rel="stylesheet" href="/y/b.css">"#;
    assert_eq!(
        web_base_problem(broken).unwrap(),
        "index.html loads ['/x/a.js', '/y/b.css'], not /assets/: rebuild Keybard with VITE_BASE_PATH=/ from PowerShell (in Git Bash, also MSYS_NO_PATHCONV=1)"
    );
    assert!(
        web_base_problem("<link rel=\"stylesheet\" href=\"/assets/a.css\">")
            .unwrap()
            .contains("loads no scripts,")
    );
}

#[test]
fn a_github_io_origin_is_refused_everywhere() {
    let s = serve(Options::default());
    let evil = [("Origin", "https://svalboard.github.io")];
    for path in ["/api/host/bootstrap", "/api/host/state", "/", "/index.html"] {
        let r = s.get(path, &evil);
        assert_eq!(r.status, 403, "{path}");
        assert_eq!(r.header("Access-Control-Allow-Origin"), None);
    }
    let r = s.post("/api/host/command", &json!({"op": "refresh"}), &evil);
    assert_eq!(r.status, 403);
    assert_eq!(json(&r)["error"], "Local host authorization required");
    let r = s.send("OPTIONS", "/api/host/command", &evil, None);
    assert_eq!(r.status, 403);
    assert_eq!(r.header("Access-Control-Allow-Origin"), None);
    assert!(s.commands().is_empty());
}

#[test]
fn a_rebinding_host_is_refused() {
    let s = serve(Options::default());
    let port = s.server.port();
    let hosts = [
        "evil.example".to_string(),
        format!("evil.example:{port}"),
        format!("127.0.0.1.evil.example:{port}"),
        "127.0.0.1".to_string(),
        "localhost".to_string(),
        format!("127.0.0.1:{}", port.wrapping_add(1)),
        format!("[::1]:{port}"),
    ];
    for host in &hosts {
        for path in ["/", "/api/host/bootstrap", "/assets/a.js"] {
            let r = s.get(path, &[("Host", host)]);
            assert_eq!(r.status, 403, "{host} {path}");
        }
        // Even with the right Origin, the Host must be ours.
        let origin = format!("http://127.0.0.1:{port}");
        let r = s.get(
            "/api/host/bootstrap",
            &[("Host", host), ("Origin", &origin)],
        );
        assert_eq!(r.status, 403, "{host}");
        let r = s.post(
            "/api/host/command",
            &json!({"op": "refresh"}),
            &[("Host", host)],
        );
        assert_eq!(r.status, 403, "{host}");
        let r = s.post(
            "/api/host/command",
            &json!({"op": "refresh"}),
            &[("Host", host), ("Origin", PROD)],
        );
        assert_eq!(r.status, 403, "{host}");
    }
    // localhost:<port> is ours, as in Python.
    let local = format!("localhost:{port}");
    assert_eq!(
        s.get("/api/host/bootstrap", &[("Host", &local)]).status,
        200
    );
    assert!(s.commands().is_empty());
}

#[test]
fn a_remote_origin_cannot_fetch_the_page_or_assets() {
    let s = serve(Options::default());
    std::fs::create_dir_all(s.root.join("assets")).unwrap();
    std::fs::write(s.root.join("assets/a.js"), "x").unwrap();
    for origin in [PROD, "https://next.keybard.svalboard.com"] {
        for path in ["/", "/index.html", "/assets/a.js", "/api/other"] {
            let r = s.get(path, &[("Origin", origin)]);
            assert_eq!(r.status, 403, "{origin} {path}");
            assert_eq!(r.header("Access-Control-Allow-Origin"), None);
        }
    }
    // The local page loads them.
    assert_eq!(s.get("/assets/a.js", &[]).status, 200);
}

#[test]
fn a_website_cannot_quit_the_app() {
    let s = serve(Options::default());
    for origin in [
        PROD,
        "https://next.keybard.svalboard.com",
        "https://evil.example",
        "null",
    ] {
        let r = s.post("/api/host/quit", &json!({}), &[("Origin", origin)]);
        assert_eq!(r.status, 403, "{origin}");
        assert_eq!(
            json(&r)["error"],
            if origin.contains("keybard") {
                "Local origin required"
            } else {
                "Local host authorization required"
            }
        );
    }
    // The local program needs the token too.
    let r = s.post_with(
        "/api/host/quit",
        &json!({}),
        &[("X-Keybard-Token", "wrong")],
    );
    assert_eq!(r.status, 403);
    assert!(s.commands().is_empty());
    assert_eq!(s.post("/api/host/quit", &json!({}), &[]).status, 202);
    assert_eq!(s.commands(), vec![json!({"op": "quit"})]);
}

#[test]
fn path_traversal_is_impossible() {
    let s = serve(Options::default());
    std::fs::write(s.dir.path().join("secret.txt"), "SECRET").unwrap();
    std::fs::create_dir_all(s.root.join("assets")).unwrap();
    std::fs::write(s.root.join("assets/a.js"), "let a").unwrap();
    let absolute = s
        .dir
        .path()
        .join("secret.txt")
        .to_string_lossy()
        .replace('\\', "/");
    let attempts = [
        "/../secret.txt".to_string(),
        "/assets/../../secret.txt".to_string(),
        "/%2e%2e/secret.txt".to_string(),
        "/%2E%2E%2Fsecret.txt".to_string(),
        "/assets/..%2f..%2fsecret.txt".to_string(),
        "/..%5csecret.txt".to_string(),
        "/assets/%2e%2e%5c%2e%2e%5csecret.txt".to_string(),
        "/..\\secret.txt".to_string(),
        "/assets\\..\\..\\secret.txt".to_string(),
        format!("/{absolute}"),
        format!("/{}", absolute.replace(':', "%3a")),
        format!("//{absolute}"),
        "/secret.txt%00.js".to_string(),
        "/%00".to_string(),
        "/assets/a.js%00".to_string(),
        "/C:/Windows/win.ini".to_string(),
        "/C:%5cWindows%5cwin.ini".to_string(),
        "/assets/C:secret.txt".to_string(),
        "/assets/a.js:$DATA".to_string(),
        // Windows device names are not files: never opened (CON would block a reader).
        "/CON".to_string(),
        "/nul".to_string(),
        "/assets/COM1.js".to_string(),
        "/assets/aux".to_string(),
    ];
    for path in &attempts {
        let r = s.get(path, &[]);
        assert!(
            !String::from_utf8_lossy(&r.body).contains("SECRET"),
            "{path}"
        );
        assert_ne!(r.status, 200, "{path}");
    }
    let r = s.get("/assets/a.js", &[]);
    assert_eq!((r.status, r.body.as_slice()), (200, b"let a".as_slice()));
    assert_eq!(r.header("Content-Type"), Some("text/javascript"));
    // Percent-encoding inside the build still works.
    std::fs::write(s.root.join("assets/a b.js"), "spaced").unwrap();
    assert_eq!(s.get("/assets/a%20b.js", &[]).body, b"spaced");
    // Python normalizes '..' inside the build the same way.
    assert_eq!(s.get("/assets/x/../a.js", &[]).body, b"let a");
}

#[test]
fn preflight_is_refused_for_non_api_paths_and_local_origins() {
    let s = serve(Options::default());
    let port = s.server.port();
    for (path, origin) in [
        ("/", PROD.to_string()),
        ("/index.html", PROD.to_string()),
        ("/api/other", PROD.to_string()),
        ("/api/host/command", format!("http://127.0.0.1:{port}")),
    ] {
        let r = s.send(
            "OPTIONS",
            path,
            &[
                ("Origin", &origin),
                ("Access-Control-Request-Method", "POST"),
            ],
            None,
        );
        assert_eq!(r.status, 403, "{path} {origin}");
        assert_eq!(json(&r)["error"], "Local origin required");
        assert_eq!(r.header("Access-Control-Allow-Private-Network"), None);
    }
}

#[test]
fn every_response_refuses_framing_and_json_is_not_cached() {
    let s = serve(Options::default());
    let responses = [
        s.get("/", &[]),
        s.get("/missing.js", &[]),
        s.get("/api/host/nope", &[]),
        s.get("/api/host/bootstrap", &[("Origin", "https://evil.example")]),
        s.send("OPTIONS", "/api/host/command", &[("Origin", PROD)], None),
        s.post("/api/host/command", &json!({"op": "x"}), &[]),
        s.send("PUT", "/", &[], None),
    ];
    for r in &responses {
        assert_eq!(r.header("X-Frame-Options"), Some("DENY"), "{}", r.status);
        assert_eq!(
            r.header("Content-Security-Policy"),
            Some("frame-ancestors 'none'")
        );
    }
    for r in &responses[2..6] {
        if r.status == 204 {
            continue;
        }
        assert_eq!(r.header("Content-Type"), Some("application/json"));
        assert_eq!(r.header("Cache-Control"), Some("no-store"));
        assert_eq!(r.header("X-Content-Type-Options"), Some("nosniff"));
    }
    assert_eq!(responses[0].header("Cache-Control"), Some("no-store"));
    assert_eq!(responses[6].status, 501);
}

#[test]
fn post_needs_the_exact_token_a_bounded_body_and_an_object() {
    let s = serve(Options::default());
    let token = s.token();
    let mut wrong = token.clone().into_bytes();
    wrong[0] = if wrong[0] == b'A' { b'B' } else { b'A' };
    let wrong = String::from_utf8(wrong).unwrap();
    for t in [
        wrong.as_str(),
        "",
        &token[..token.len() - 1],
        &format!("{token}x"),
        &token.to_lowercase(),
    ] {
        if t == token {
            continue;
        }
        let r = s.post_with(
            "/api/host/command",
            &json!({"op": "refresh"}),
            &[("X-Keybard-Token", t)],
        );
        assert_eq!(r.status, 403, "{t}");
    }
    // Only the Content-Length header, no body.
    let send = |length: Option<&str>| {
        let mut headers = vec![("X-Keybard-Token", token.as_str())];
        if let Some(l) = length {
            headers.push(("Content-Length", l));
        }
        s.send("POST", "/api/host/command", &headers, None)
    };
    assert_eq!(json(&send(Some("0")))["error"], "Invalid request size");
    assert_eq!(json(&send(None))["error"], "Invalid request size");
    assert_eq!(json(&send(Some("-1")))["error"], "Invalid request size");
    assert_eq!(json(&send(Some("16385")))["error"], "Invalid request size");
    let r = s.send(
        "POST",
        "/api/host/command",
        &[("X-Keybard-Token", &token)],
        Some(&vec![b' '; 16385]),
    );
    assert_eq!(
        (r.status, json(&r)["error"].clone()),
        (400, json!("Invalid request size"))
    );
    assert_eq!(
        json(&send(Some("abc")))["error"],
        "invalid literal for int() with base 10: 'abc'"
    );
    for body in ["[]", "\"x\"", "7", "null"] {
        let r = s.send(
            "POST",
            "/api/host/command",
            &[("X-Keybard-Token", &token)],
            Some(body.as_bytes()),
        );
        assert_eq!(
            (r.status, json(&r)["error"].clone()),
            (400, json!("Expected an object")),
            "{body}"
        );
    }
    let r = s.send(
        "POST",
        "/api/host/command",
        &[("X-Keybard-Token", &token)],
        Some(b"{bad"),
    );
    assert_eq!(r.status, 400);
    // The biggest body allowed is accepted.
    let mut big = br#"{"op": "refresh"}"#.to_vec();
    big.resize(16384, b' ');
    assert_eq!(
        s.send(
            "POST",
            "/api/host/command",
            &[("X-Keybard-Token", &token)],
            Some(&big)
        )
        .status,
        202
    );
    assert!(s.commands().len() == 1);
}

#[test]
fn commands_are_validated_with_pythons_messages() {
    let s = serve(Options::default());
    let cases = [
        (json!({"op": "flash"}), "Unknown command"),
        (json!({"op": 1}), "Unknown command"),
        (json!({}), "Unknown command"),
        (json!({"op": "show"}), "Expected boolean"),
        (json!({"op": "show", "value": 1}), "Expected boolean"),
        (json!({"op": "practice"}), "Invalid hidden keys"),
        (
            json!({"op": "practice", "hidden": [true]}),
            "Invalid hidden keys",
        ),
        (
            json!({"op": "practice", "hidden": [1.0]}),
            "Invalid hidden keys",
        ),
        (
            json!({"op": "practice", "hidden": [-1]}),
            "Invalid hidden keys",
        ),
        (
            json!({"op": "practice", "hidden": vec![0; 61]}),
            "Invalid hidden keys",
        ),
        (
            json!({"op": "practice", "hidden": [], "target": 60}),
            "Invalid target",
        ),
        (
            json!({"op": "practice", "hidden": [], "target": false}),
            "Invalid target",
        ),
        (json!({"op": "connect"}), "Expected device ID"),
        (json!({"op": "connect", "id": 3}), "Expected device ID"),
        (
            json!({"op": "pointingLook", "uid": "1", "left": ["red"]}),
            "unhashable type: 'list'",
        ),
        (
            json!({"op": "pointingLook", "uid": "x"}),
            "Invalid board uid",
        ),
    ];
    for (value, message) in cases {
        let r = s.post("/api/host/command", &value, &[]);
        assert_eq!(
            (r.status, json(&r)["error"].clone()),
            (400, json!(message)),
            "{value}"
        );
    }
    assert!(s.commands().is_empty());
    for value in [
        json!({"op": "place"}),
        json!({"op": "connect", "id": "sval:1"}),
        json!({"op": "disconnect"}),
        json!({"op": "reload"}),
        json!({"op": "scan"}),
        json!({"op": "practice", "hidden": [0, 59], "target": null}),
        json!({"op": "practice", "hidden": vec![0; 60], "target": 59}),
    ] {
        assert_eq!(
            s.post("/api/host/command", &value, &[]).status,
            202,
            "{value}"
        );
    }
    assert_eq!(s.commands().len(), 7);
}

#[test]
fn config_errors_and_unknown_apis() {
    let s = serve(Options::default());
    let r = s.post("/api/host/config", &json!({"revision": 0}), &[]);
    assert_eq!(
        (r.status, json(&r)["error"].clone()),
        (400, json!("'config'"))
    );
    let r = s.post("/api/host/config", &json!({"config": {}}), &[]);
    assert_eq!(
        (r.status, json(&r)["error"].clone()),
        (400, json!("'revision'"))
    );
    // Validation comes before the revision check, as in Python.
    let r = s.post(
        "/api/host/config",
        &json!({"config": {"scale": 1}, "revision": 7}),
        &[],
    );
    assert_eq!(
        (r.status, json(&r)["error"].clone()),
        (400, json!("Invalid numeric preference"))
    );
    let r = s.post(
        "/api/host/config",
        &json!({"config": {}, "revision": true}),
        &[],
    );
    assert_eq!(r.status, 409);
    let r = s.post(
        "/api/host/config?x=1",
        &json!({"config": {}, "revision": 0}),
        &[],
    );
    assert_eq!(
        (r.status, json(&r)["error"].clone()),
        (404, json!("Unknown API"))
    );
    assert_eq!(s.get("/api/host/nope", &[]).status, 404);
    assert_eq!(json(&s.get("/api/other", &[]))["error"], "Unknown API");
    assert!(s.commands().is_empty());
    // A configuration that saves is dispatched.
    assert_eq!(
        s.post(
            "/api/host/config",
            &json!({"config": {}, "revision": 0}),
            &[]
        )
        .status,
        200
    );
    assert_eq!(s.commands(), vec![json!({"op": "configure"})]);
}

#[test]
fn a_failed_save_is_a_500_and_keeps_the_settings() {
    let s = serve(Options::default());
    // A folder where the temporary file would go makes the save fail.
    let path = s.state.lock().unwrap().path.clone();
    std::fs::create_dir_all(path.with_extension("tmp")).unwrap();
    std::fs::write(path.with_extension("tmp").join("x"), "x").unwrap();
    let r = s.post(
        "/api/host/config",
        &json!({"config": {"scale": 90}, "revision": 0}),
        &[],
    );
    assert_eq!(
        (r.status, json(&r)["error"].clone()),
        (500, json!("Could not save local preferences"))
    );
    let state = s.state.lock().unwrap();
    assert_eq!(
        (state.config["scale"].clone(), state.revision),
        (json!(100), 0)
    );
}

#[test]
fn state_reads_follow_the_query_like_python() {
    let s = serve(Options::default());
    {
        let mut state = s.state.lock().unwrap();
        state.board = json!({"keymap": [[4]]});
        state.layout_revision = 3;
    }
    let read = |q: &str| json(&s.get(&format!("/api/host/state{q}"), &[]));
    assert_eq!(read("?layout=3")["board"], Value::Null);
    assert_eq!(read("?layout=%203%20")["board"], Value::Null);
    assert_eq!(read("?layout=+3")["board"], Value::Null);
    assert_eq!(read("?layout=2")["board"]["keymap"], json!([[4]]));
    assert_eq!(read("")["board"]["keymap"], json!([[4]]));
    assert_eq!(read("?layout=")["board"]["keymap"], json!([[4]]));
    assert_eq!(
        read("?layout=99999999999999999999999")["board"]["keymap"],
        json!([[4]])
    );
    let r = s.get("/api/host/state?layout=abc", &[]);
    assert_eq!(
        (r.status, json(&r)["error"].clone()),
        (400, json!("Invalid layout revision"))
    );
    // read_at on every read; polled_at only for exactly one overlay=1.
    assert!(s.state.lock().unwrap().read_at > 0.0);
    s.get("/api/host/state?overlay=1&overlay=1", &[]);
    s.get("/api/host/state?overlay=2", &[]);
    assert_eq!(s.state.lock().unwrap().polled_at, 0.0);
    s.get("/api/host/state?overlay=1", &[]);
    assert!(s.state.lock().unwrap().polled_at > 0.0);
}

#[test]
fn bootstrap_payload_has_pythons_fields_in_order() {
    let s = serve(Options {
        build: json!({"version": "x4.5", "keybardCommit": "abcdef0", "testBuild": false}),
        ..Options::default()
    });
    let data = json(&s.get("/api/host/bootstrap", &[]));
    let keys: Vec<&String> = data.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        [
            "token",
            "apiVersion",
            "paranoid",
            "version",
            "keybardCommit",
            "testBuild"
        ]
    );
    assert_eq!(data["apiVersion"], 1);
    assert_eq!(data["version"], "x4.5");
}

#[test]
fn paranoid_mode_refuses_websites_and_quit() {
    let s = serve(Options {
        remote: vec![],
        paranoid: true,
        page: Some(b"<html></html>".to_vec()),
        ..Options::default()
    });
    assert_eq!(
        s.get("/api/host/bootstrap", &[("Origin", PROD)]).status,
        403
    );
    assert_eq!(s.post("/api/host/quit", &json!({}), &[]).status, 403);
    assert_eq!(s.get("/index.html", &[]).body, b"<html></html>");
    assert_eq!(s.get("/", &[]).header("Cache-Control"), Some("no-store"));
    assert!(s.commands().is_empty());
}

#[test]
fn binds_loopback_ipv4_only() {
    let s = serve(Options::default());
    assert!(std::net::TcpStream::connect(("::1", s.server.port())).is_err());
    assert!(std::net::TcpStream::connect(("127.0.0.1", s.server.port())).is_ok());
}

#[cfg(windows)]
#[test]
fn another_socket_cannot_take_the_port_even_with_reuse() {
    use socket2::{Domain, Socket, Type};
    let s = serve(Options::default());
    let socket = Socket::new(Domain::IPV4, Type::STREAM, None).unwrap();
    socket.set_reuse_address(true).unwrap();
    let addr: std::net::SocketAddr = ([127, 0, 0, 1], s.server.port()).into();
    assert!(socket.bind(&addr.into()).is_err());
}

#[test]
fn shutdown_closes_the_port() {
    let s = serve(Options::default());
    let port = s.server.port();
    s.server.shutdown();
    // tiny_http's accept thread lets go of the listener just after.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
        assert!(std::time::Instant::now() < deadline, "the port stayed open");
        std::thread::yield_now();
    }
}

#[test]
fn paranoid_policy_needs_every_rule() {
    assert!(paranoid_policy_ok(&paranoid_page(STRICT)));
    for weak in [
        STRICT.replace("; base-uri 'none'", ""),
        STRICT.replace("; form-action 'none'", ""),
        STRICT.replace(
            "script-src 'sha256-AAAA'",
            "script-src 'sha256-AAAA' 'unsafe-inline'",
        ),
        STRICT.replace("script-src 'sha256-AAAA'; ", ""),
        STRICT.replace(
            "connect-src 'self' data: blob:",
            "connect-src 'self' https://evil.example",
        ),
        STRICT.replace("default-src 'none'", "default-src 'none' 'self'"),
    ] {
        assert!(!paranoid_policy_ok(&paranoid_page(&weak)), "{weak}");
    }
    // No connect-src at all falls back to default-src 'none': allowed, as in Python.
    assert!(paranoid_policy_ok(&paranoid_page(
        &STRICT.replace("connect-src 'self' data: blob:; ", "")
    )));
}

#[test]
fn an_error_page_never_echoes_markup_from_the_request() {
    use std::io::{Read, Write};
    let server = serve(Options::default());
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", server.server.port())).unwrap();
    stream.set_read_timeout(Some(common::TIMEOUT)).unwrap();
    write!(
        stream,
        "<script>alert(1)</script> / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
        server.server.port()
    )
    .unwrap();
    let mut answer = String::new();
    let _ = stream.read_to_string(&mut answer);
    assert!(!answer.contains("<script>"), "{answer}");
}

#[test]
fn test_layout_long_poll_answers_at_a_switch() {
    use std::time::{Duration, Instant};
    const PROD: &str = "https://keybard.svalboard.com";
    let server = serve(Options::default());
    let german =
        json!({"available": true, "layoutId": "german", "name": "German", "id": "00000407"});
    let french =
        json!({"available": true, "layoutId": "french", "name": "French", "id": "0000040C"});
    server.state.lock().unwrap().os_layout = german.clone();
    // A page that doesn't know the current layout is answered at once.
    let r = server.get("/api/host/layout?known=", &[("Origin", PROD)]);
    assert_eq!(r.status, 200);
    assert_eq!(r.header("Access-Control-Allow-Origin"), Some(PROD));
    assert_eq!(r.header("X-Frame-Options"), Some("DENY"));
    assert_eq!(common::json(&r)["osLayout"], german);
    // One that does waits, and is answered when the layout switches.
    let (state, to) = (server.state.clone(), french.clone());
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        // While it waits the Overlay knows someone is waiting, so it keeps reading the layout.
        assert_eq!(state.lock().unwrap().layout_waiters, 1);
        state.lock().unwrap().os_layout = to;
    });
    let start = Instant::now();
    let r = server.get("/api/host/layout?known=00000407", &[("Origin", PROD)]);
    assert_eq!(common::json(&r)["osLayout"], french);
    assert!(
        start.elapsed() >= Duration::from_millis(250) && start.elapsed() < Duration::from_secs(2)
    );
    assert_eq!(server.state.lock().unwrap().layout_waiters, 0);
    // Waiting pages never hold up the server: more of them than it has threads, and it still answers.
    let waiting: Vec<_> = (0..6)
        .map(|_| {
            let url = server.url.clone();
            std::thread::spawn(move || {
                keybard_overlay_core::handoff::request(
                    "GET",
                    &url,
                    "/api/host/layout?known=0000040C",
                    &[("Origin", PROD)],
                    None,
                    Duration::from_secs(15),
                )
            })
        })
        .collect();
    let deadline = Instant::now() + Duration::from_secs(2);
    while server.state.lock().unwrap().layout_waiters < 6 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(server.state.lock().unwrap().layout_waiters, 6);
    assert_eq!(server.get("/api/host/bootstrap", &[]).status, 200);
    server.state.lock().unwrap().os_layout = german.clone();
    for thread in waiting {
        assert_eq!(
            common::json(&thread.join().unwrap().unwrap())["osLayout"],
            german
        );
    }
    assert_eq!(server.state.lock().unwrap().layout_waiters, 0);
    // A foreign origin can't wait on it, and it is never a way to write.
    assert_eq!(
        server
            .get(
                "/api/host/layout?known=",
                &[("Origin", "https://evil.example")]
            )
            .status,
        403
    );
    assert_eq!(
        server
            .get(
                "/api/host/layout?known=",
                &[("Origin", "https://svalboard.github.io")]
            )
            .status,
        403
    );
    assert_eq!(
        server
            .get("/api/host/layout?known=", &[("Host", "evil.example")])
            .status,
        403
    );
}

#[test]
fn only_the_apps_own_page_can_say_it_is_alive() {
    let server = serve(Options::default());
    assert_eq!(server.state.lock().unwrap().alive_at, 0.0);
    // A website's read is an ordinary state read, whatever it adds to the address.
    let r = server.get(
        "/api/host/state?alive=1",
        &[("Origin", "https://keybard.svalboard.com")],
    );
    assert_eq!(r.status, 200);
    assert!(common::json(&r).get("config").is_some());
    assert_eq!(server.state.lock().unwrap().alive_at, 0.0);
    let r = server.get("/api/host/state?alive=1", &[]);
    assert_eq!(common::json(&r), json!({"alive": true}));
    assert!(server.state.lock().unwrap().alive_at > 0.0);
}
