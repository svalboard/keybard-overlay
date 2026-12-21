//! Every connected Svalboard at once, and which one the overlay shows.
//! Port of `keybard_host/boards.py`.
//!
//! The overlay reads every Svalboard on the computer: each board's layout, layer,
//! held keys and pointing motion. It shows one board's keys at a time, chosen like
//! this (`Follower::choose`):
//!
//! * The board in use is shown. Using a board means a held key, or pointing or
//!   touch motion (`MOTION_COUNTS` or more counts in one read, or a finger on a pad).
//! * No flicker: the overlay moves to another board only while that board is in
//!   use and the shown board has been idle for `QUIET` seconds. Using two boards at
//!   once keeps the one already shown.
//! * Boards with keys come first. A board whose keymap is blank (a pointing tester
//!   with no keys) is shown only when no board with keys is connected.
//! * A keyless board's touchpads or trackballs are drawn in the shown layout while
//!   it's in use: its devices take the place of the shown board's on their hands,
//!   with its motion and touches, and the shown board's keys keep showing. They go
//!   back `LEND_HOLD` seconds after its last motion, or as soon as the shown board's
//!   own pointing device moves. So typing on one board while touching a pad tester
//!   shows the typing board's held keys and the tester's touches together.
//! * Before any board is used, the board shown last time is preferred (the
//!   preferences' "remembered" board), then the first board ready.
//! * "Show this board only" pins one board (by serial): only it is shown, with no
//!   borrowed devices, and the overlay waits while it's unplugged.
//!
//! Serialized boards and motion reads are `serde_json::Value`s with the Python shapes.
//! Times are `f64` seconds on the host's monotonic clock. `Board` is pure state: the host
//! keeps each board's reader (worker) itself, by the board's key.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::hid::DeviceInfo;

pub const QUIET: f64 = 1.0;
pub const LEND_HOLD: f64 = 3.0;
pub const MOTION_COUNTS: f64 = 3.0;

/// Python truthiness of a JSON value.
pub(crate) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// A stable id for each enumerated board: from its USB serial, so it survives
/// a firmware update re-enumerating the board, else from its HID path.
///
/// Returned in enumeration order, as Python's dict is; a later device with the same id
/// replaces the earlier one in its place.
pub fn device_keys(devices: &[DeviceInfo]) -> Vec<(String, DeviceInfo)> {
    let mut out: Vec<(String, DeviceInfo)> = Vec::new();
    for d in devices {
        let serial = d.serial_number.as_deref().filter(|s| !s.is_empty());
        let unique = serial.is_some_and(|s| {
            devices
                .iter()
                .filter(|o| o.serial_number.as_deref() == Some(s))
                .count()
                == 1
        });
        let mut source = Vec::new();
        match serial {
            Some(s) if unique => {
                source.extend_from_slice(b"serial:");
                source.extend_from_slice(s.as_bytes());
            }
            _ => {
                source.extend_from_slice(b"path:");
                source.extend_from_slice(&d.path);
            }
        }
        let digest = Sha256::digest(&source);
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        let key = hex[..20].to_string();
        match out.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = d.clone(),
            None => out.push((key, d.clone())),
        }
    }
    out
}

/// Keycodes that mean "no key" (`device.model.DISABLED`) or "the layer below"
/// (`device.model.TRANSPARENT`): numbers 0 and 1, or their names.
fn blank_code(code: &Value) -> bool {
    match code {
        Value::Number(n) => n.as_f64().is_some_and(|f| f == 0.0 || f == 1.0),
        Value::Bool(_) => true, // Python: False == 0, True == 1
        Value::String(s) => {
            matches!(
                s.as_str(),
                "KC_NO" | "XXXXXXX" | "KC_TRNS" | "KC_TRANSPARENT" | "_______"
            )
        }
        _ => false,
    }
}

/// Whether a serialized board has any key assigned on any layer (not blank, KC_NO or KC_TRNS).
pub fn has_keys(board: Option<&Value>) -> bool {
    let Some(board) = board.filter(|b| truthy(b)) else {
        return false;
    };
    if !board.get("keylayout").is_some_and(truthy) {
        return false;
    }
    let Some(Value::Array(layers)) = board.get("keymap") else {
        return false;
    };
    layers.iter().any(|layer| match layer {
        Value::Array(codes) => codes.iter().any(|code| !blank_code(code)),
        _ => false,
    })
}

/// Each hand's pointing module from a serialized board: {"left": "touchpad", ...} without the empty hands.
pub fn kinds(board: Option<&Value>) -> Map<String, Value> {
    match board.and_then(|b| b.get("pointing")) {
        Some(Value::Object(pointing)) => pointing
            .iter()
            .filter(|(_, kind)| truthy(kind))
            .map(|(side, kind)| (side.clone(), kind.clone()))
            .collect(),
        _ => Map::new(),
    }
}

/// Whether a POINTING_MOTION read shows someone using a device: real movement, or a finger on a pad.
pub fn motion_used(motion: Option<&Value>) -> bool {
    let Some(motion) = motion.filter(|m| truthy(m)) else {
        return false;
    };
    for side in ["left", "right"] {
        let Some(hand) = motion.get(side) else {
            continue;
        };
        let count = |axis: &str| hand.get(axis).and_then(Value::as_f64).unwrap_or(0.0).abs();
        if count("dx") + count("dy") >= MOTION_COUNTS || hand.get("contacts").is_some_and(truthy) {
            return true;
        }
    }
    false
}

/// One connected board, as the overlay knows it.
#[derive(Clone, Debug)]
pub struct Board {
    pub key: String,
    pub device: DeviceInfo,
    pub order: i64,
    /// The serialized profile; None until the first read.
    pub board: Option<Value>,
    /// Profile read and still connected.
    pub ready: bool,
    /// Reading its layout again (Reload).
    pub loading: bool,
    pub active: i64,
    pub default: Option<i64>,
    pub valid: bool,
    pub pressed: Vec<Value>,
    pub matrix_available: Option<bool>,
    pub modifiers: Option<Value>,
    /// None until the first layer read; false: firmware without modifier reports (before x4.5).
    pub modifiers_reported: Option<bool>,
    pub status: String,
    pub last_state: f64,
    pub last_press: f64,
    /// Last held key or pointing motion.
    pub used: f64,
    /// Last pointing motion.
    pub moved: f64,
    pub generation: u64,
    /// (held, watch) last given to the reader (DeviceWorker.set_press_tracking).
    pub poll_plan: Option<(bool, bool, bool)>,
    /// Bumped with each profile read.
    pub revision: u64,
}

impl Board {
    pub fn new(key: impl Into<String>, device: DeviceInfo, order: i64) -> Board {
        Board {
            key: key.into(),
            device,
            order,
            board: None,
            ready: false,
            loading: false,
            active: 0,
            default: None,
            valid: false,
            pressed: Vec::new(),
            matrix_available: None,
            modifiers: None,
            modifiers_reported: None,
            status: "Connecting…".to_string(),
            last_state: 0.0,
            last_press: 0.0,
            used: 0.0,
            moved: 0.0,
            generation: 0,
            poll_plan: None,
            revision: 0,
        }
    }

    pub fn serial(&self) -> &str {
        self.device.serial_number.as_deref().unwrap_or("")
    }

    pub fn name(&self) -> String {
        if let Some(name) = self
            .device
            .product_string
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            return name.to_string();
        }
        match self.board.as_ref().and_then(|b| b.get("name")) {
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            _ => "Svalboard".to_string(),
        }
    }

    pub fn keyed(&self) -> bool {
        has_keys(self.board.as_ref())
    }

    pub fn summary(&self) -> Value {
        json!({
            "id": self.key,
            "name": self.name(),
            "serial": self.serial(),
            "status": self.status,
            "ready": self.ready,
            "keys": self.keyed(),
            "pointing": Value::Object(kinds(self.board.as_ref())),
        })
    }
}

/// The first item with the greatest key, as Python's `max` picks (Rust's `max_by` picks the last).
fn first_max<'a, T, K: PartialOrd>(
    items: impl IntoIterator<Item = &'a T>,
    key: impl Fn(&T) -> K,
) -> Option<&'a T> {
    let mut best: Option<(&'a T, K)> = None;
    for item in items {
        let k = key(item);
        if best.as_ref().is_none_or(|(_, b)| k > *b) {
            best = Some((item, k));
        }
    }
    best.map(|(item, _)| item)
}

/// Picks the board the overlay shows, and a keyless board whose devices it borrows.
#[derive(Clone, Debug, Default)]
pub struct Follower {
    /// Serial shown before any board is used.
    pub preferred: Option<String>,
    /// Serial (or id) of the one board to show, or None.
    pub pinned: Option<String>,
    pub shown: Option<String>,
    pub lender: Option<String>,
}

impl Follower {
    pub fn new(preferred: Option<String>, pinned: Option<String>) -> Follower {
        Follower {
            preferred,
            pinned,
            shown: None,
            lender: None,
        }
    }

    pub fn pinned_board<'a>(&self, boards: &[&'a Board]) -> Option<&'a Board> {
        let pinned = self.pinned.as_deref()?;
        boards
            .iter()
            .copied()
            .find(|b| b.serial() == pinned || b.key == pinned)
    }

    /// Update and return (shown id, lender id) for the boards, given in the host's order
    /// (Python's `{id: Board}` insertion order).
    pub fn choose<'a>(
        &mut self,
        boards: impl IntoIterator<Item = &'a Board>,
        now: f64,
    ) -> (Option<String>, Option<String>) {
        let all: Vec<&Board> = boards.into_iter().collect();
        let mut ready: Vec<&Board> = all
            .iter()
            .copied()
            .filter(|b| b.ready && b.board.is_some())
            .collect();
        ready.sort_by_key(|b| b.order); // stable, as Python's sorted
        if self.pinned.is_some() {
            let board = self.pinned_board(&all);
            self.shown = board
                .filter(|b| ready.iter().any(|r| std::ptr::eq(*r, *b)))
                .map(|b| b.key.clone());
            self.lender = None;
            return (self.shown.clone(), self.lender.clone());
        }
        let keyed: Vec<&Board> = ready.iter().copied().filter(|b| b.keyed()).collect();
        let candidates = if keyed.is_empty() {
            ready.clone()
        } else {
            keyed
        };
        let mut current: Option<&Board> = self
            .shown
            .as_deref()
            .and_then(|key| candidates.iter().copied().find(|b| b.key == key));
        if current.is_none() || !candidates.iter().any(|b| b.used != 0.0) {
            // Nothing used yet: the board shown last time, then the first one ready.
            let preferred = self
                .preferred
                .as_deref()
                .filter(|p| !p.is_empty())
                .and_then(|p| candidates.iter().copied().find(|b| b.serial() == p));
            if current.is_none() || (preferred.is_some() && current.is_some_and(|c| c.used == 0.0))
            {
                current = first_max(candidates.iter(), |b| {
                    let is_preferred = preferred.is_some_and(|p| std::ptr::eq(p, *b));
                    (b.used, is_preferred, -b.order)
                })
                .copied();
            }
        } else if let Some(shown) = current {
            let others: Vec<&Board> = candidates
                .iter()
                .copied()
                .filter(|b| !std::ptr::eq(*b, shown))
                .collect();
            let challenger = first_max(others.iter(), |b| b.used).copied();
            if let Some(challenger) = challenger
                && now - challenger.used < QUIET
                && now - shown.used >= QUIET
            {
                current = Some(challenger);
            }
        }
        self.shown = current.map(|b| b.key.clone());
        self.lender = self.choose_lender(current, &ready, now);
        (self.shown.clone(), self.lender.clone())
    }

    fn choose_lender(&self, shown: Option<&Board>, ready: &[&Board], now: f64) -> Option<String> {
        let shown = shown.filter(|s| s.keyed())?;
        let lenders: Vec<&Board> = ready
            .iter()
            .copied()
            .filter(|b| {
                !std::ptr::eq(*b, shown) && !b.keyed() && !kinds(b.board.as_ref()).is_empty()
            })
            .collect();
        let kept = self
            .lender
            .as_deref()
            .and_then(|key| lenders.iter().copied().find(|b| b.key == key));
        if let Some(lender) = kept {
            // Kept while in use; handed back when idle, or when the shown board's own device moves.
            if now - lender.moved < LEND_HOLD
                && !(shown.moved > lender.moved && now - lender.moved >= QUIET)
            {
                return Some(lender.key.clone());
            }
        }
        let recent: Vec<&Board> = lenders
            .iter()
            .copied()
            .filter(|b| b.moved != 0.0 && now - b.moved < QUIET)
            .collect();
        if !recent.is_empty() && now - shown.moved >= QUIET {
            return first_max(recent.iter(), |b| b.moved).map(|b| b.key.clone());
        }
        None
    }
}

/// The board the overlay draws: the shown board, with the lender's devices on the lender's hands.
pub fn composite(shown: Option<&Board>, lender: Option<&Board>) -> Option<Value> {
    let mut board = shown?.board.clone()?;
    if let Some(lender_board) = lender.and_then(|l| l.board.as_ref())
        && let Value::Object(map) = &mut board
    {
        let mut pointing = match map.get("pointing") {
            Some(Value::Object(p)) => p.clone(),
            _ => Map::new(),
        };
        for (side, kind) in kinds(Some(lender_board)) {
            pointing.insert(side, kind);
        }
        map.insert("pointing".to_string(), Value::Object(pointing));
    }
    Some(board)
}

/// The hands whose devices come from the lender.
pub fn lent_sides(lender: Option<&Board>) -> Vec<&'static str> {
    let Some(lender) = lender else {
        return Vec::new();
    };
    let kinds = kinds(lender.board.as_ref());
    ["left", "right"]
        .into_iter()
        .filter(|side| kinds.contains_key(*side))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAILY: &str = "sval:E4000000000000A1";
    const TOUCH: &str = "sval:E4000000000000B2";
    const SPARE: &str = "sval:E4000000000000C3";

    fn keylayout() -> Value {
        let mut map = Map::new();
        for i in 0..60 {
            map.insert(
                i.to_string(),
                json!({"row": i / 6, "col": i % 6, "x": i % 6, "y": i / 6, "w": 1, "h": 1}),
            );
        }
        Value::Object(map)
    }

    fn serialized(name: &str, keyed: bool, pointing: Value) -> Value {
        let keymap = json!([vec![if keyed { 4 } else { 0 }; 60], vec![1; 60]]);
        json!({"name": name, "uid": "1", "keymap": keymap, "keylayout": keylayout(),
               "pointing": if pointing.is_null() { json!({}) } else { pointing }})
    }

    fn device(serial: &str, name: &str, path: Option<&[u8]>) -> DeviceInfo {
        DeviceInfo {
            serial_number: Some(serial.to_string()),
            product_string: Some(name.to_string()),
            path: path.map_or_else(|| serial.as_bytes().to_vec(), |p| p.to_vec()),
            ..DeviceInfo::default()
        }
    }

    fn board(serial: &str, name: &str, keyed: bool, pointing: Value, order: i64) -> Board {
        let mut b = Board::new(serial, device(serial, name, None), order);
        b.board = Some(serialized(name, keyed, pointing));
        b.ready = true;
        b.valid = true;
        b
    }

    fn still(extra: Value) -> Value {
        let mut hand = json!({"valid": true, "scrolling": false, "touchValid": false, "fingers": 0,
                              "dx": 0, "dy": 0, "touchX": 0, "touchY": 0});
        if let (Value::Object(h), Value::Object(e)) = (&mut hand, extra) {
            h.extend(e);
        }
        hand
    }

    fn motion(left: Option<Value>, right: Option<Value>) -> Value {
        json!({"sniper": false, "boost": false, "elapsedMs": 16,
               "left": left.unwrap_or_else(|| still(json!({}))),
               "right": right.unwrap_or_else(|| still(json!({})))})
    }

    // ActivityTests

    #[test]
    fn test_a_blank_keymap_has_no_keys() {
        let kl = keylayout();
        assert!(has_keys(Some(&serialized("A", true, Value::Null))));
        assert!(!has_keys(Some(&serialized("T", false, Value::Null))));
        let mut no_layout = serialized("A", true, Value::Null);
        no_layout["keylayout"] = json!({});
        assert!(!has_keys(Some(&no_layout)));
        assert!(!has_keys(Some(
            &json!({"keymap": [["KC_NO", "KC_TRNS", "_______"]], "keylayout": kl})
        )));
        assert!(has_keys(Some(
            &json!({"keymap": [["KC_NO", "KC_A"]], "keylayout": kl})
        )));
    }

    #[test]
    fn test_motion_counts_only_real_movement_or_a_finger() {
        assert!(!motion_used(None));
        assert!(!motion_used(Some(&motion(
            None,
            Some(still(json!({"dx": 1, "dy": 1})))
        )))); // sensor jitter
        assert!(motion_used(Some(&motion(
            None,
            Some(still(json!({"dx": 2, "dy": -1})))
        ))));
        assert!(!motion_used(Some(&motion(
            Some(still(json!({"contacts": []}))),
            None
        )))); // pad, no finger
        let finger = json!({"contacts": [{"id": 0, "x": 0, "y": 0, "confident": true}]});
        assert!(motion_used(Some(&motion(Some(still(finger)), None))));
    }

    #[test]
    fn test_ids_follow_the_serial_across_a_firmware_update() {
        let keys = |list: Vec<(String, DeviceInfo)>| -> Vec<String> {
            let mut k: Vec<String> = list.into_iter().map(|(k, _)| k).collect();
            k.sort();
            k
        };
        let before = device_keys(&[
            device(DAILY, "A", Some(b"\\\\?\\hid#vid_303a&pid_4044&rev_0f02")),
            device(TOUCH, "T", None),
        ]);
        let after = device_keys(&[
            device(DAILY, "A", Some(b"\\\\?\\hid#vid_303a&pid_4044&rev_0f03")),
            device(TOUCH, "T", None),
        ]);
        assert_eq!(keys(before), keys(after));
        // Two boards with one serial (or none) are told apart by path.
        let same = device_keys(&[
            device("", "A", Some(b"p1")),
            device("", "B", Some(b"p2")),
            device("X", "C", Some(b"p3")),
            device("X", "D", Some(b"p4")),
        ]);
        assert_eq!(same.len(), 4);
    }

    #[test]
    fn ids_are_the_python_sha256_prefixes() {
        // hashlib.sha256(b'serial:' + serial).hexdigest()[:20], and the same for b'path:' + path.
        let keys = device_keys(&[device("abc", "A", None), device("", "B", Some(b"p1"))]);
        assert_eq!(keys[0].0, "604f0a45c557f6e6668a");
        assert_eq!(keys[1].0, "6463f9c540d4846b8459");
    }

    // FollowTests

    struct Fixture {
        daily: Board,
        touch: Board,
        spare: Board,
    }

    impl Fixture {
        fn new() -> Fixture {
            Fixture {
                daily: board(
                    DAILY,
                    "Daily",
                    true,
                    json!({"left": "trackball", "right": "trackball"}),
                    1,
                ),
                touch: board(
                    TOUCH,
                    "Touch",
                    false,
                    json!({"left": "touchpad", "right": "touchpad"}),
                    2,
                ),
                spare: board(SPARE, "Spare", true, json!({"right": "trackball"}), 3),
            }
        }

        fn boards(&self) -> [&Board; 3] {
            [&self.daily, &self.touch, &self.spare]
        }

        fn choose(&self, follower: &mut Follower, now: f64) -> (Option<String>, Option<String>) {
            follower.choose(self.boards(), now)
        }
    }

    fn pair(shown: Option<&str>, lender: Option<&str>) -> (Option<String>, Option<String>) {
        (shown.map(str::to_string), lender.map(str::to_string))
    }

    fn preferred(serial: &str) -> Follower {
        Follower::new(Some(serial.to_string()), None)
    }

    #[test]
    fn test_before_any_use_the_board_shown_last_time_is_shown() {
        let f = Fixture::new();
        let mut follower = preferred(SPARE);
        assert_eq!(f.choose(&mut follower, 10.0), pair(Some(SPARE), None));
        assert_eq!(
            f.choose(&mut Follower::default(), 10.0),
            pair(Some(DAILY), None)
        ); // else the first one ready
    }

    #[test]
    fn test_the_preferred_board_takes_over_when_it_becomes_ready_before_any_use() {
        let mut f = Fixture::new();
        let mut follower = preferred(DAILY);
        f.daily.ready = false;
        assert_eq!(f.choose(&mut follower, 10.0).0.as_deref(), Some(SPARE));
        f.daily.ready = true;
        assert_eq!(f.choose(&mut follower, 10.1).0.as_deref(), Some(DAILY));
    }

    #[test]
    fn test_switches_to_the_board_in_use_only_after_the_shown_one_is_quiet() {
        let mut f = Fixture::new();
        let mut follower = preferred(DAILY);
        f.choose(&mut follower, 10.0);
        f.daily.used = 10.0;
        f.spare.used = 10.2; // both in use: the shown one stays
        assert_eq!(f.choose(&mut follower, 10.2).0.as_deref(), Some(DAILY));
        f.daily.used = 10.5;
        f.spare.used = 10.6;
        assert_eq!(
            f.choose(&mut follower, 10.6 + QUIET / 2.0).0.as_deref(),
            Some(DAILY)
        );
        f.spare.used = 11.6;
        assert_eq!(f.choose(&mut follower, 11.6).0.as_deref(), Some(SPARE));
    }

    #[test]
    fn test_no_flicker_between_two_boards_in_use_together() {
        let mut f = Fixture::new();
        let mut follower = preferred(DAILY);
        f.choose(&mut follower, 9.0);
        let mut shown = std::collections::BTreeSet::new();
        for step in 0..200 {
            // 10 s of interleaved use, 50 ms apart; the daily driver first
            let now = 10.0 + step as f64 * 0.05;
            if step % 2 == 1 {
                f.spare.used = now;
            } else {
                f.daily.used = now;
            }
            shown.insert(f.choose(&mut follower, now).0);
        }
        assert_eq!(
            shown.into_iter().collect::<Vec<_>>(),
            vec![Some(DAILY.to_string())]
        );
    }

    #[test]
    fn test_a_board_used_once_while_another_was_busy_doesnt_take_over_later() {
        let mut f = Fixture::new();
        let mut follower = preferred(DAILY);
        f.choose(&mut follower, 9.0);
        f.daily.used = 10.0;
        f.spare.used = 10.1;
        f.choose(&mut follower, 10.1);
        assert_eq!(f.choose(&mut follower, 13.0).0.as_deref(), Some(DAILY)); // idle since: stays
    }

    #[test]
    fn test_a_keyless_board_is_shown_only_without_a_keyed_board() {
        let mut f = Fixture::new();
        let mut follower = Follower::default();
        f.touch.used = 20.0;
        f.touch.moved = 20.0;
        assert_ne!(f.choose(&mut follower, 20.0).0.as_deref(), Some(TOUCH));
        assert_eq!(
            Follower::default().choose([&f.touch], 20.0),
            pair(Some(TOUCH), None)
        );
    }

    #[test]
    fn test_a_touch_board_lends_its_pads_and_hands_them_back() {
        let mut f = Fixture::new();
        let mut follower = preferred(DAILY);
        f.choose(&mut follower, 10.0);
        f.daily.used = 10.0; // typing on the daily driver
        f.touch.used = 10.1; // touching the pad tester
        f.touch.moved = 10.1;
        assert_eq!(
            f.choose(&mut follower, 10.1),
            pair(Some(DAILY), Some(TOUCH))
        );
        let drawn = composite(Some(&f.daily), Some(&f.touch)).unwrap();
        assert_eq!(
            drawn["pointing"],
            json!({"left": "touchpad", "right": "touchpad"})
        );
        assert_eq!(drawn["keymap"], f.daily.board.as_ref().unwrap()["keymap"]); // still the daily driver's keys
        assert_eq!(lent_sides(Some(&f.touch)), vec!["left", "right"]);
        assert_eq!(
            f.choose(&mut follower, 10.1 + LEND_HOLD - 0.1),
            pair(Some(DAILY), Some(TOUCH))
        );
        assert_eq!(
            f.choose(&mut follower, 10.1 + LEND_HOLD + 0.1),
            pair(Some(DAILY), None)
        );
    }

    #[test]
    fn test_the_shown_boards_own_trackball_takes_its_hands_back() {
        let mut f = Fixture::new();
        let mut follower = preferred(DAILY);
        f.touch.used = 10.0;
        f.touch.moved = 10.0;
        assert_eq!(
            f.choose(&mut follower, 10.0),
            pair(Some(DAILY), Some(TOUCH))
        );
        f.daily.used = 10.5; // too soon after the touch: kept
        f.daily.moved = 10.5;
        assert_eq!(
            f.choose(&mut follower, 10.5),
            pair(Some(DAILY), Some(TOUCH))
        );
        f.daily.used = 11.2;
        f.daily.moved = 11.2;
        assert_eq!(f.choose(&mut follower, 11.2), pair(Some(DAILY), None));
    }

    #[test]
    fn test_a_touch_while_the_shown_trackball_rolls_isnt_lent() {
        let mut f = Fixture::new();
        let mut follower = preferred(DAILY);
        f.daily.used = 10.0;
        f.daily.moved = 10.0;
        f.touch.used = 10.2;
        f.touch.moved = 10.2;
        assert_eq!(f.choose(&mut follower, 10.2), pair(Some(DAILY), None));
    }

    #[test]
    fn test_a_pin_shows_that_board_only() {
        let mut f = Fixture::new();
        let mut follower = Follower::new(Some(DAILY.into()), Some(SPARE.into()));
        f.daily.used = 10.0;
        f.touch.used = 10.0;
        f.touch.moved = 10.0;
        assert_eq!(f.choose(&mut follower, 10.0), pair(Some(SPARE), None));
        follower.pinned = Some(TOUCH.into());
        assert_eq!(f.choose(&mut follower, 10.0), pair(Some(TOUCH), None));
        follower.pinned = Some("sval:unplugged".into());
        assert_eq!(f.choose(&mut follower, 10.0), pair(None, None)); // waits for it
    }

    #[test]
    fn board_summary_and_name() {
        let mut b = board(
            DAILY,
            "Daily",
            true,
            json!({"left": "trackball", "right": null}),
            1,
        );
        assert_eq!(
            b.summary(),
            json!({"id": DAILY, "name": "Daily", "serial": DAILY, "status": "Connecting…",
                   "ready": true, "keys": true, "pointing": {"left": "trackball"}})
        );
        b.device.product_string = None;
        assert_eq!(b.name(), "Daily"); // from the profile
        b.board = None;
        assert_eq!(b.name(), "Svalboard");
    }
}
