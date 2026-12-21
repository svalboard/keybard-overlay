//! App updates from Svalboard's release feeds.
//!
//! Two channels, named as users know them: Stable (`v` release tags) and Unstable (`x`
//! tags). Each has its own feed, a static JSON file the release workflow writes. An Unstable
//! install also reads the Stable feed and takes whichever is newer, because a `v` release
//! follows its `x` and must replace it. Versions are compared as semantic versions, where
//! `x4.6` is `4.6.0-x` and so sorts just below `v4.6` (`4.6.0`); see
//! `keybard_overlay_core::version`.
//!
//! Nothing is installed without a click: a check only adds a line to the tray menu. Paranoid
//! mode has no updater at all, and makes no request.

use crate::Msg;
use keybard_overlay_core::menus::Updates;
use keybard_overlay_core::version::{self, Channel};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::AppHandle;
use tauri_plugin_updater::{Update, UpdaterExt};

pub const STABLE_FEED: &str = "https://keybard.svalboard.com/overlay/stable.json";
pub const UNSTABLE_FEED: &str = "https://next.keybard.svalboard.com/overlay/unstable.json";

#[derive(Clone)]
pub struct Updater {
    app: AppHandle,
    tx: Sender<Msg>,
    view: Arc<Mutex<Updates>>,
    pending: Arc<Mutex<Option<Update>>>,
    settings: PathBuf,
    /// A feed given on the command line replaces both channels' feeds (testing).
    feed: Option<String>,
}

fn channel_name(channel: Channel) -> &'static str {
    match channel {
        Channel::Stable => "stable",
        Channel::Unstable => "unstable",
    }
}

/// The feeds a channel reads, first to last.
pub fn feeds(channel: &str, feed: Option<&str>) -> Vec<String> {
    match (feed, channel) {
        (Some(feed), _) => vec![feed.to_string()],
        (None, "unstable") => vec![UNSTABLE_FEED.to_string(), STABLE_FEED.to_string()],
        (None, _) => vec![STABLE_FEED.to_string()],
    }
}

/// The release tag an update is shown as: the feed's own `tag`, else its version.
pub fn shown_tag(raw: &Value, version: &str) -> String {
    raw.get("tag")
        .and_then(Value::as_str)
        .filter(|tag| version::parse_release_tag(tag).is_some())
        .map_or(version.to_string(), str::to_string)
}

impl Updater {
    /// None where updates don't apply: paranoid mode, and builds that are not a release
    /// (unless a feed is given to test with).
    pub fn new(
        app: AppHandle,
        tx: Sender<Msg>,
        build: &Value,
        settings: PathBuf,
        feed: Option<String>,
        paranoid: bool,
    ) -> Option<Updater> {
        if paranoid {
            return None;
        }
        let built = build["version"].as_str().and_then(version::channel_of);
        if built.is_none() && feed.is_none() {
            return None;
        }
        let saved = crate::settings::read(&settings)
            .get("updateChannel")
            .and_then(Value::as_str)
            .map(str::to_string)
            .filter(|c| c == "stable" || c == "unstable");
        let channel = saved.unwrap_or(channel_name(built.unwrap_or(Channel::Stable)).to_string());
        Some(Updater {
            app,
            tx,
            view: Arc::new(Mutex::new(Updates {
                note: String::new(),
                available: None,
                channel,
            })),
            pending: Arc::default(),
            settings,
            feed,
        })
    }

    pub fn view(&self) -> Updates {
        self.view.lock().unwrap().clone()
    }

    fn note(&self, note: &str) {
        self.view.lock().unwrap().note = note.to_string();
        let _ = self.tx.send(Msg::MenuDirty);
    }

    pub fn set_channel(&self, channel: &str) {
        if channel != "stable" && channel != "unstable" {
            return;
        }
        {
            let mut view = self.view.lock().unwrap();
            view.channel = channel.to_string();
            view.available = None;
        }
        *self.pending.lock().unwrap() = None;
        crate::settings::set(&self.settings, "updateChannel", json!(channel));
        self.check();
    }

    /// Reads the channel's feeds and offers the newest release that is newer than this one.
    pub fn check(&self) {
        let me = self.clone();
        self.note("Checking…");
        tauri::async_runtime::spawn(async move {
            let channel = me.view().channel;
            let mut best: Option<Update> = None;
            let (mut failed, mut missing) = (false, false);
            for feed in feeds(&channel, me.feed.as_deref()) {
                let found = async {
                    let url = feed.parse().map_err(|e| format!("{e}"))?;
                    let updater = me
                        .app
                        .updater_builder()
                        .endpoints(vec![url])
                        .map_err(|e| e.to_string())?
                        .timeout(Duration::from_secs(20))
                        .build()
                        .map_err(|e| e.to_string())?;
                    updater.check().await.map_err(|e| e.to_string())
                }
                .await;
                match found {
                    Ok(Some(update)) => {
                        if best
                            .as_ref()
                            .is_none_or(|b| version::is_newer(&update.version, &b.version))
                        {
                            best = Some(update);
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        eprintln!("[update] {feed}: {e}");
                        // A feed that isn't there (none is published before the first release
                        // with this app) is not a failure to tell the user about.
                        if e.contains("valid release JSON") {
                            missing = true;
                        } else {
                            failed = true;
                        }
                    }
                }
            }
            {
                let mut view = me.view.lock().unwrap();
                view.available = best.as_ref().map(|u| shown_tag(&u.raw_json, &u.version));
                view.note = match (&best, failed, missing) {
                    (Some(_), _, _) => String::new(),
                    (None, true, _) => "Could not check for updates".to_string(),
                    (None, false, true) => "No update information yet".to_string(),
                    (None, false, false) => "Up to date".to_string(),
                };
                eprintln!(
                    "[update] channel {channel}: available {:?}, note {:?}",
                    view.available, view.note
                );
            }
            *me.pending.lock().unwrap() = best;
            let _ = me.tx.send(Msg::MenuDirty);
        });
    }

    /// Downloads the offered release, checks its signature, installs it and restarts.
    pub fn install(&self) {
        let Some(update) = self.pending.lock().unwrap().clone() else {
            return;
        };
        let me = self.clone();
        self.note("Downloading…");
        tauri::async_runtime::spawn(async move {
            match update.download_and_install(|_, _| {}, || {}).await {
                Ok(()) => me.app.restart(),
                Err(e) => {
                    eprintln!("[update] install failed: {e}");
                    me.note("Update failed");
                }
            }
        });
    }

    /// The first check a minute after starting, then once a day.
    pub fn check_daily(&self) {
        let me = self.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(if me.feed.is_some() { 1 } else { 60 }));
            loop {
                me.check();
                std::thread::sleep(Duration::from_secs(24 * 60 * 60));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_reads_only_the_stable_feed_and_unstable_reads_both() {
        assert_eq!(feeds("stable", None), [STABLE_FEED]);
        assert_eq!(feeds("unstable", None), [UNSTABLE_FEED, STABLE_FEED]);
        assert_eq!(
            feeds("unstable", Some("http://127.0.0.1:1/f.json")),
            ["http://127.0.0.1:1/f.json"]
        );
    }

    #[test]
    fn feeds_are_on_the_two_keybard_sites_only() {
        for feed in [STABLE_FEED, UNSTABLE_FEED] {
            assert!(
                feed.starts_with("https://keybard.svalboard.com/")
                    || feed.starts_with("https://next.keybard.svalboard.com/"),
                "{feed}"
            );
            assert!(!feed.contains("github.io"));
        }
    }

    #[test]
    fn an_update_is_named_by_its_release_tag() {
        assert_eq!(shown_tag(&json!({"tag": "v4.7"}), "4.7.0"), "v4.7");
        assert_eq!(shown_tag(&json!({"tag": "x4.7.1"}), "4.7.1-x"), "x4.7.1");
        // A feed without a tag, or with something that isn't a release tag: the version.
        assert_eq!(shown_tag(&json!({}), "4.7.0"), "4.7.0");
        assert_eq!(shown_tag(&json!({"tag": "<b>v4</b>"}), "4.7.0"), "4.7.0");
    }
}
