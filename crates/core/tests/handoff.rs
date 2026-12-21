//! Ports of tests/test_handoff.py, tests/test_build.py and tests/test_open_keybard.py.

#[path = "common_server/mod.rs"]
mod common;

use common::{Options, TempDir, serve};
use keybard_overlay_core::build_info::{build_info, build_label};
use keybard_overlay_core::handoff::{
    Action, KEYBARD_URL, Outcome, REFUSED, ask_to_quit, controls_url, fetch_bootstrap, hand_off,
    refusal, running_mode, same_build,
};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::time::Duration;

fn mine() -> Value {
    json!({"version": "altgr-rc4", "keybardCommit": "bbbbbbb", "testBuild": true})
}
const URL: &str = "http://127.0.0.1:5178/";

fn old(version: &str, commit: &str) -> Value {
    json!({"token": "t", "version": version, "keybardCommit": commit, "testBuild": true})
}

fn merged(base: &Value, change: Value) -> Value {
    let mut out = base.clone();
    for (k, v) in change.as_object().unwrap() {
        out[k] = v.clone();
    }
    out
}

// --- Compare ---

#[test]
fn test_same_build_needs_every_field_equal() {
    assert!(same_build(&mine(), &mine().clone()));
    for change in [
        json!({"version": "x"}),
        json!({"keybardCommit": "c"}),
        json!({"testBuild": false}),
    ] {
        assert!(!same_build(&mine(), &merged(&mine(), change)));
    }
}

#[test]
fn test_label_names_the_build() {
    assert_eq!(
        build_label(Some(&mine())),
        "Keybard Overlay altgr-rc4 · Keybard bbbbbbb · test build"
    );
    assert_eq!(
        build_label(Some(
            &json!({"version": "v4.3.6", "keybardCommit": null, "testBuild": false})
        )),
        "Keybard Overlay v4.3.6"
    );
    assert_eq!(build_label(None), "an older Keybard Overlay");
    assert_eq!(build_label(Some(&json!({}))), "an older Keybard Overlay");
    assert_eq!(
        build_label(Some(&json!({"version": "unknown"}))),
        "an older Keybard Overlay"
    );
}

// --- HandOff ---

/// (outcome, tokens asked with, lock tries).
fn run_hand_off(
    running: Option<Value>,
    accepts: bool,
    release_after: usize,
    wait: f64,
) -> (Outcome, Vec<Option<String>>, usize) {
    let asked = RefCell::new(Vec::new());
    let tries = RefCell::new(0usize);
    let outcome = hand_off(
        URL,
        &mine(),
        || {
            *tries.borrow_mut() += 1;
            *tries.borrow() > release_after
        },
        |_| running.clone(),
        |_, token| {
            asked.borrow_mut().push(token.map(str::to_string));
            accepts
        },
        Duration::from_secs_f64(wait),
        |_| {},
    );
    (outcome, asked.into_inner(), tries.into_inner())
}

#[test]
fn test_same_build_opens_the_running_controls_and_does_not_ask() {
    let running = merged(
        &old("altgr-rc3", "aaaaaaa"),
        json!({"version": "altgr-rc4", "keybardCommit": "bbbbbbb"}),
    );
    let (outcome, asked, _) = run_hand_off(Some(running), true, 0, 1.0);
    assert_eq!(outcome.action, Action::Open);
    assert!(asked.is_empty());
}

#[test]
fn test_different_build_that_cooperates_is_replaced() {
    let (outcome, asked, tries) = run_hand_off(Some(old("altgr-rc3", "aaaaaaa")), true, 3, 1.0);
    assert_eq!(outcome.action, Action::Start);
    assert_eq!(asked, vec![Some("t".to_string())]);
    assert_eq!(tries, 4);
}

#[test]
fn test_silent_old_build_gets_a_clear_message() {
    let (outcome, _, _) = run_hand_off(Some(old("altgr-rc3", "aaaaaaa")), false, 0, 1.0);
    assert_eq!(outcome.action, Action::Refuse);
    assert_eq!(
        outcome.message,
        "Another Keybard Overlay (Keybard Overlay altgr-rc3 · Keybard aaaaaaa · test build) is running. Quit it from its tray icon, then start this one again."
    );
}

#[test]
fn test_build_with_no_version_is_called_older_and_still_asked() {
    let (outcome, asked, _) = run_hand_off(Some(json!({"token": "t"})), false, 0, 1.0);
    assert_eq!(asked, vec![Some("t".to_string())]);
    assert!(outcome.message.contains("(an older build)"));
}

#[test]
fn test_unreachable_host_refuses() {
    let (outcome, asked, _) = run_hand_off(None, true, 0, 1.0);
    assert_eq!(outcome.action, Action::Refuse);
    assert!(asked.is_empty());
    assert_eq!(outcome.message, refusal(None));
}

#[test]
fn test_agreed_to_quit_but_never_lets_go_refuses_after_waiting() {
    let (outcome, _, _) = run_hand_off(Some(old("altgr-rc3", "aaaaaaa")), true, usize::MAX, 0.0);
    assert_eq!(outcome.action, Action::Refuse);
}

#[test]
fn refused_exit_code_and_action_names() {
    assert_eq!(REFUSED, 3);
    assert_eq!(
        [
            Action::Open.as_str(),
            Action::Start.as_str(),
            Action::Refuse.as_str()
        ],
        ["open", "start", "refuse"]
    );
}

// --- QuitEndpoint ---

#[test]
fn test_bootstrap_reports_the_build_and_quit_needs_the_token() {
    let s = serve(Options::default());
    let data = fetch_bootstrap(&s.url, Duration::from_secs(2)).unwrap();
    for key in ["version", "keybardCommit", "testBuild", "token"] {
        assert!(data.get(key).is_some(), "{key}");
    }
    assert!(!ask_to_quit(&s.url, Some("wrong"), Duration::from_secs(3)));
    assert!(s.commands().is_empty());
    assert!(ask_to_quit(
        &s.url,
        data["token"].as_str(),
        Duration::from_secs(3)
    ));
    assert_eq!(s.commands(), vec![json!({"op": "quit"})]);
}

#[test]
fn running_mode_reads_the_bootstrap() {
    let normal = serve(Options::default());
    assert_eq!(running_mode(&normal.url), Some(false));
    let paranoid = serve(Options {
        remote: vec![],
        paranoid: true,
        page: Some(b"<html></html>".to_vec()),
        ..Options::default()
    });
    assert_eq!(running_mode(&paranoid.url), Some(true));
    let port = normal.server.port();
    normal.server.shutdown();
    assert_eq!(running_mode(&format!("http://127.0.0.1:{port}/")), None);
}

#[test]
fn a_real_hand_off_to_a_cooperating_overlay() {
    let s = serve(Options {
        build: json!({"version": "old", "keybardCommit": null, "testBuild": false}),
        ..Options::default()
    });
    let outcome = keybard_overlay_core::handoff::hand_off_default(&s.url, &mine(), || true);
    assert_eq!(outcome.action, Action::Start);
    assert_eq!(s.commands(), vec![json!({"op": "quit"})]);
    let same = serve(Options {
        build: mine(),
        ..Options::default()
    });
    assert_eq!(
        keybard_overlay_core::handoff::hand_off_default(&same.url, &mine(), || true).action,
        Action::Open
    );
    assert!(same.commands().is_empty());
}

// --- test_build.py ---

fn info(text: Option<&str>) -> Value {
    let tmp = TempDir::new();
    let path = tmp.path().join("build.json");
    if let Some(text) = text {
        std::fs::write(&path, text).unwrap();
    }
    build_info(&path)
}

#[test]
fn test_release_build_reports_tag_and_keybard_commit() {
    assert_eq!(
        info(Some(
            r#"{"version": "vLaunch2", "keybardCommit": "5954334", "testBuild": false}"#
        )),
        json!({"version": "vLaunch2", "keybardCommit": "5954334", "testBuild": false})
    );
}

#[test]
fn test_missing_or_bad_file_is_a_development_build() {
    let long = json!({"version": "x".repeat(65)}).to_string();
    for text in [
        None,
        Some("not json"),
        Some(r#"{"version": 7, "keybardCommit": ""}"#),
        Some(long.as_str()),
    ] {
        assert_eq!(
            info(text),
            json!({"version": "dev", "keybardCommit": null, "testBuild": false}),
            "{text:?}"
        );
    }
}

#[test]
fn test_a_test_build_says_so() {
    assert_eq!(
        info(Some(r#"{"version": "altgr-rc4", "testBuild": true}"#))["testBuild"],
        true
    );
    assert_eq!(
        info(Some(r#"{"version": "altgr-rc4", "testBuild": 1}"#))["testBuild"],
        false
    );
}

// --- test_open_keybard.py ---

#[test]
fn test_opens_the_overlay_page_on_the_website() {
    assert_eq!(KEYBARD_URL, "https://keybard.svalboard.com/#overlay");
    assert_eq!(
        controls_url(false, "http://127.0.0.1:5178/", KEYBARD_URL),
        KEYBARD_URL
    );
}

#[test]
fn test_paranoid_mode_stays_on_its_own_keybard() {
    assert_eq!(
        controls_url(true, "http://127.0.0.1:5178/", KEYBARD_URL),
        "http://127.0.0.1:5178/"
    );
}
