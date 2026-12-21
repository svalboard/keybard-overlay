//! Read-only Sval v2/v3 client with the mandatory client wrapper.
//! Port of `keybard_host/device/protocol.py`.
//!
//! The one property that matters most: this client can never send a write command to a
//! board. Every read goes through [`SvalReader::read`], which refuses anything outside
//! [`READ_COMMANDS`] (command and exact argument length). The only other packets are the
//! lease bootstrap, whose shape is fixed, and which app is in front (APP_FOREGROUND, 0x40,
//! SET or CLEAR, [`SvalReader::app_foreground`]), sent only to a board that advertises app
//! rules: runtime state the board forgets after 15 s, nothing stored.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::board_layout::{
    composition_instances, decode_definition, geometry_from_definition, keyless_instances,
};
use crate::geometry::json_eq_int;
use crate::hid::{DeviceInfo, HidIo};
use crate::model::{Keycode, Layer, Profile, legend, str_printable};

pub const USAGE_PAGE: u16 = 0xFF61;
pub const USAGE: u16 = 0x62;
/// Raw HID report length: 32 bytes on today's firmware, 64 on newer builds. It is
/// read from the device's report descriptor. When the binding can't give one, the
/// first exchange probes: it writes 32 bytes, then 64 if that goes unanswered, and
/// keeps the length of the first valid reply.
pub const REPORT_SIZE: usize = 32; // default, and the first size probed
pub const SUPPORTED_REPORT_SIZES: [usize; 2] = [32, 64];
/// [0xDD][client_id:4][protocol]
pub const WRAPPER_OVERHEAD: usize = 6;
/// Framing in front of a transfer's data, wrapper included: VIA keymap buffer
/// [wrapper][cmd][offset:2][size] and Sval definition chunk [wrapper][cmd][offset:2][size].
pub const CHUNK_HEADER: usize = WRAPPER_OVERHEAD + 4;
pub const DEFAULT_LAYER_STATE_FLAG: u8 = 1 << 6;
/// Second feature byte: 0x16 appends the board's modifiers and Caps Word / Caps Lock.
pub const MODIFIER_STATE_FLAG2: u8 = 1 << 2;
/// Second feature byte, bit 3: the board answers POINTING_MOTION (0x2D), a read that
/// returns and clears each hand's pointing motion since the last read.
pub const POINTING_MOTION_FLAG2: u8 = 1 << 3;
pub const POINTING_MOTION: u8 = 0x2D;
/// Second feature byte, bit 4: 0x2D keeps counts per reader id (the request's one
/// argument byte) and reports each hand's CPI, so the Host and Keybard polling one
/// board each see all of the motion. The Host reads as reader 2 (Keybard is 1);
/// without the flag it sends 0, which every firmware treats as the one shared reader.
pub const POINTING_MOTION_READERS_FLAG2: u8 = 1 << 4;
pub const HOST_MOTION_READER: u8 = 2;
/// Second feature byte, bit 5: the board answers POINTING_CONTACTS (0x2F), a snapshot
/// of every touch contact on its pad (native touchpad builds). Reading clears nothing.
pub const POINTING_CONTACTS_FLAG2: u8 = 1 << 5;
pub const POINTING_CONTACTS: u8 = 0x2F;
/// The most contacts a 0x2F reply carries: three fingers on each pad. The count byte says
/// how many follow, so firmware that sends at most 5 reads the same.
pub const MAX_CONTACTS: usize = 6;
pub const PAD_COUNTS_X: u32 = 2048;
pub const PAD_COUNTS_Y: u32 = 1792;
/// Left and right Shift in the HID modifier byte.
pub const SHIFT_BITS: u8 = 0x22;
/// Right Alt in the HID modifier byte: AltGr on layouts that have one.
pub const ALTGR_BIT: u8 = 0x40;

/// Fifth feature byte (GET_INFO byte 22), bit 0: the board runs app rules and takes
/// APP_FOREGROUND (0x40). Older firmware leaves it zero or sends a shorter reply.
pub const APP_RULES_FLAG5: u8 = 0x01;
pub const APP_FOREGROUND: u8 = 0x40;
pub const APP_STATUS: u8 = 0x00;
pub const APP_SET: u8 = 0x01;
pub const APP_CLEAR: u8 = 0x02;
/// APP_FOREGROUND status: the request reached the half without USB, which runs no rules.
pub const APP_STATUS_NOT_USB_HALF: u8 = 2;
/// APP_RULES (0x41): only INFO and READ are ever sent from here, to learn the rules' sites
/// (site rules); never a write.
pub const APP_RULES: u8 = 0x41;
pub const APP_RULES_INFO: u8 = 0x00;
pub const APP_RULES_READ: u8 = 0x01;
/// The record format the board keeps now (packed rules with their full text), and the first one
/// (pre-release builds: 24-byte rules with a 13-byte label), still read.
pub const APP_RULES_FORMAT: u8 = 2;
pub const APP_RULE_HEAD_BYTES: usize = 12;
pub const APP_RULES_FORMAT_V1: u8 = 1;
pub const APP_RULE_V1_BYTES: usize = 24;
/// Format 2: header byte 2 bit 0, App Layers is off; a rule's flags bit 0, the rule is off.
pub const APP_RULES_ALL_OFF: u8 = 0x01;
pub const APP_RULE_OFF: u8 = 0x01;
pub const APP_RULES_RECORD_MAX: usize = 1792;
pub const APP_RULES_HEADER: usize = 4;
pub const APP_RULES_MAX: usize = 64;
pub const APP_RULES_CHUNK: usize = 48;

/// The rules that are on in an APP_RULES record (format 1 or 2), as (app ID, text): none while
/// App Layers is off, and none for an empty record. Format 2 rules are packed: 12 fixed bytes,
/// then their text (the full app key or site); format 1 has a 13-byte label in a 24-byte rule.
pub fn app_rules_parse(record: &[u8]) -> Result<Vec<(u32, String)>, Error> {
    if record.len() < APP_RULES_HEADER || (record[0] == 0 && record[1] == 0) {
        return Ok(Vec::new());
    }
    let count = usize::from(record[1]).min(APP_RULES_MAX);
    let id = |r: &[u8]| u32::from_le_bytes([r[0], r[1], r[2], r[3]]);
    let mut rules = Vec::new();
    match record[0] {
        APP_RULES_FORMAT_V1 => {
            for i in 0..count {
                let at = APP_RULES_HEADER + i * APP_RULE_V1_BYTES;
                let Some(rule) = record.get(at..at + APP_RULE_V1_BYTES) else {
                    break;
                };
                if rule[10] & APP_RULE_OFF != 0 {
                    continue;
                }
                let raw = &rule[11..24];
                let end = raw.iter().position(|b| *b == 0).unwrap_or(raw.len());
                rules.push((id(rule), String::from_utf8_lossy(&raw[..end]).into_owned()));
            }
        }
        APP_RULES_FORMAT => {
            if record[2] & APP_RULES_ALL_OFF != 0 {
                return Ok(Vec::new());
            }
            let mut at = APP_RULES_HEADER;
            for _ in 0..count {
                let Some(head) = record.get(at..at + APP_RULE_HEAD_BYTES) else {
                    return Err(Error::Protocol(
                        "App rules record ends inside a rule".into(),
                    ));
                };
                let n = usize::from(head[11]);
                let Some(text) = record.get(at + APP_RULE_HEAD_BYTES..at + APP_RULE_HEAD_BYTES + n)
                else {
                    return Err(Error::Protocol(
                        "App rules record ends inside a rule's text".into(),
                    ));
                };
                if head[10] & APP_RULE_OFF == 0 {
                    rules.push((id(head), String::from_utf8_lossy(text).into_owned()));
                }
                at += APP_RULE_HEAD_BYTES + n;
            }
        }
        other => {
            return Err(Error::Protocol(format!(
                "Unknown app rules record format {other}"
            )));
        }
    }
    Ok(rules)
}

/// Protocol -> command -> exact request argument length. No setter is expressible.
pub const READ_COMMANDS: &[(u8, &[(u8, usize)])] = &[
    (
        0xDF,
        &[
            (0x00, 0),
            (0x01, 2),
            (0x0D, 0),
            (0x0E, 3),
            (0x16, 0),
            (0x18, 0),
            (0x19, 0),
            (0x1B, 3),
            (0x2D, 1),
            (0x2F, 0),
        ],
    ),
    (0xFE, &[(0x02, 2), (0x11, 0), (0x12, 3)]),
];

/// The exact argument length the allowlist gives a read command, or None when the
/// command is not a read this client may send.
pub fn allowed_length(protocol: u8, command: u8) -> Option<usize> {
    READ_COMMANDS
        .iter()
        .find(|(p, _)| *p == protocol)
        .and_then(|(_, commands)| commands.iter().find(|(c, _)| *c == command))
        .map(|(_, length)| *length)
}

/// The sniper and boost factors in a 0x2D payload: 'F' at 53, then the divisor and the multiplier.
pub const POINTING_FACTORS_OFF: usize = 53;
/// Velocity Scroll's block in a 0x2D payload: offsets 29-52, marked by 0x56 at 29.
pub const VELOCITY_SCROLL_OFF: usize = 29;
pub const VELOCITY_SCROLL_LEN: usize = 24;
pub const VELOCITY_SCROLL_MAGIC: u8 = 0x56;
/// How long after the first profile read a hand that showed "no pointing module"
/// is still re-read: the firmware's last probe is 30 s after power-on.
pub const POINTING_NONE_WATCH: f64 = 35.0;

/// The board's own Shift, Caps Lock and AltGr.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Modifiers {
    pub shift: bool,
    #[serde(rename = "capsLock")]
    pub caps_lock: bool,
    pub altgr: bool,
}

/// One 0x16 read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct LayerSnapshot {
    pub active: u32,
    /// None means not advertised; zero is a valid mask.
    pub default: Option<u32>,
    /// The board's own Shift and Caps Lock, or None on firmware that doesn't report them.
    /// Caps Word counts as Caps Lock: it capitalizes letters and leaves symbols alone.
    pub modifiers: Option<Modifiers>,
}

impl LayerSnapshot {
    pub fn new(active: u32, default: Option<u32>) -> Self {
        LayerSnapshot {
            active,
            default,
            modifiers: None,
        }
    }
}

/// Everything a board read can fail with. `Display` is the message the Python shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// ProtocolError: the board answered wrongly, or not at all.
    Protocol(String),
    /// ClientExpired (a ProtocolError): the board dropped this client's lease.
    ClientExpired(String),
    /// UnsupportedCommand (a ProtocolError): the board doesn't know this read.
    Unsupported(String),
    /// Cancelled: the reader's owner is stopping.
    Cancelled,
    /// ValueError: a request outside the allowlist, or invalid board data.
    Value(String),
    /// OSError: the HID layer failed.
    Hid(String),
}

impl Error {
    /// Whether Python would see this as a ProtocolError (or a subclass).
    pub fn is_protocol(&self) -> bool {
        matches!(
            self,
            Error::Protocol(_) | Error::ClientExpired(_) | Error::Unsupported(_)
        )
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Protocol(m)
            | Error::ClientExpired(m)
            | Error::Unsupported(m)
            | Error::Value(m)
            | Error::Hid(m) => f.write_str(m),
            Error::Cancelled => Ok(()),
        }
    }
}

impl std::error::Error for Error {}

fn protocol(message: impl Into<String>) -> Error {
    Error::Protocol(message.into())
}

fn le(data: &[u8]) -> u64 {
    data.iter()
        .rev()
        .fold(0u64, |acc, &b| (acc << 8) | u64::from(b))
}

fn le16(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

fn le_i16(data: &[u8], offset: usize) -> i16 {
    i16::from_le_bytes([data[offset], data[offset + 1]])
}

/// A POINTING_MOTION reply's payload (after the command echo) as a JSON object, or None.
///
/// format(1) modes(1) ms(1) left(10) right(10) axis(1); each hand: flags(1) dx(2) dy(2)
/// h(1) v(1) buttons(1) touch_x(1) touch_y(1). Counts are raw sensor counts. Newer
/// firmware on 64-byte reports adds reader(1) left_cpi(2) right_cpi(2); a hand's
/// 'cpi' is set only when the board reports one (non-zero).
pub fn parse_pointing_motion(data: &[u8]) -> Option<Value> {
    if data.len() < 24 || data[0] != 1 {
        return None;
    }
    let hand = |offset: usize| -> Map<String, Value> {
        let flags = data[offset];
        let mut m = Map::new();
        m.insert("valid".into(), json!(flags & 1 != 0));
        m.insert("scrolling".into(), json!(flags & 2 != 0));
        m.insert("touchValid".into(), json!(flags & 0x10 != 0));
        m.insert("fingers".into(), json!((flags >> 5) & 3));
        m.insert("dx".into(), json!(le_i16(data, offset + 1)));
        m.insert("dy".into(), json!(le_i16(data, offset + 3)));
        m.insert("touchX".into(), json!(data[offset + 8]));
        m.insert("touchY".into(), json!(data[offset + 9]));
        m
    };
    let modes = data[1];
    let (mut left, mut right) = (hand(3), hand(13));
    if data.len() >= 29 {
        for (block, offset) in [(&mut left, 25), (&mut right, 27)] {
            let cpi = le16(data, offset);
            if cpi != 0 {
                block.insert("cpi".into(), json!(cpi));
            }
        }
    }
    let mut motion = Map::new();
    motion.insert("sniper".into(), json!(modes & 1 != 0));
    motion.insert("boost".into(), json!(modes & 2 != 0));
    motion.insert("elapsedMs".into(), json!(data[2]));
    motion.insert("left".into(), Value::Object(left));
    motion.insert("right".into(), Value::Object(right));
    if let Some(velocity) = parse_velocity_scroll(data) {
        motion.insert("velocityScroll".into(), velocity);
    }
    // The sniper divisor and boost multiplier in force: payload 53 is 'F', then 54 and 55.
    // Firmware without them leaves 53 zero (and a 32-byte report has no room): no factors sent.
    if data.len() > POINTING_FACTORS_OFF + 2 && data[POINTING_FACTORS_OFF] == 0x46 {
        motion.insert(
            "factors".into(),
            json!({
                "sniperDivisor": data[POINTING_FACTORS_OFF + 1].max(1),
                "boostFactor": data[POINTING_FACTORS_OFF + 2].max(1),
            }),
        );
    }
    Some(Value::Object(motion))
}

/// Velocity Scroll's state and curves from a 0x2D payload, as Keybard's VelocityScrollState, or None.
///
/// magic(1) flags(1) offset x, y (int16, 0.01 mm) speed h, v (int16, 0.01 notch/s, +up)
/// max (uint16, 0.01 notch/s), then dead zone (0.01 mm), gain (0.01 notch/s) and exponent
/// (0.001) for the trackball and for the touchpad. Older firmware leaves the magic zero.
pub fn parse_velocity_scroll(data: &[u8]) -> Option<Value> {
    let o = VELOCITY_SCROLL_OFF;
    if data.len() < o + VELOCITY_SCROLL_LEN || data[o] != VELOCITY_SCROLL_MAGIC {
        return None;
    }
    let flags = data[o + 1];
    let s16 = |k: usize| f64::from(le_i16(data, o + k));
    let u16_ = |k: usize| f64::from(le16(data, o + k));
    let top = u16_(10) / 100.0;
    let curve = |k: usize| json!({"deadMm": u16_(k) / 100.0, "gain": u16_(k + 2) / 100.0, "exponent": u16_(k + 4) / 1000.0, "maxNps": top});
    let lock = (flags >> 4) & 3;
    let pad_hand = if flags & 2 != 0 {
        json!(if flags & 4 != 0 { "right" } else { "left" })
    } else {
        Value::Null
    };
    let locked_axis = match lock {
        1 => "vertical",
        2 => "horizontal",
        _ => "none",
    };
    Some(json!({
        "held": flags & 1 != 0,
        "padHand": pad_hand,
        "axisLock": flags & 8 != 0,
        "lockedAxis": locked_axis,
        "offsetMm": {"x": s16(2) / 100.0, "y": s16(4) / 100.0},
        "speedNps": {"h": s16(6) / 100.0, "v": s16(8) / 100.0},
        "ball": curve(12),
        "pad": curve(18),
    }))
}

/// A pad count as -1..1: 0 is one edge, counts - 1 the other (as Keybard's padUnit).
pub fn pad_unit(count: u32, counts: u32) -> f64 {
    let count = count.min(counts - 1);
    f64::from(count) / f64::from(counts - 1) * 2.0 - 1.0
}

/// Python's `round(x, 4)`: the double nearest the correctly rounded decimal.
fn round4(x: f64) -> f64 {
    format!("{x:.4}").parse().unwrap_or(x)
}

/// A POINTING_CONTACTS reply's payload (after the command echo) as a JSON object, or None.
///
/// format(1) flags(1) age_ms(1) n(1), then n x 4 bytes: [0] bits 0-3 contact ID, bit 4
/// tip, bit 5 confidence, bit 6 right pad, bit 7 a finger the touchpad left out (its ID is
/// from a space of its own; it comes back with leftOut=true); [1..3] x | y << 12 little-endian,
/// x 0..2047 across that pad, y 0..1791 down it. n is at most MAX_CONTACTS; a reply must hold
/// every contact it counts. Contacts lifting (tip clear) are left out; x and y come back as
/// -1..1 from the pad's left and top edges.
pub fn parse_pointing_contacts(data: &[u8]) -> Option<Value> {
    if data.len() < 4 || data[0] != 1 {
        return None;
    }
    let n = MAX_CONTACTS.min(data[3] as usize);
    if data.len() < 4 + 4 * n {
        return None;
    }
    let flags = data[1];
    let (mut left, mut right) = (Vec::new(), Vec::new());
    for i in 0..n {
        let b = data[4 + 4 * i];
        if b & 0x10 == 0 {
            continue;
        }
        let w = le(&data[5 + 4 * i..8 + 4 * i]) as u32;
        let mut contact = Map::new();
        contact.insert("id".into(), json!(b & 15));
        contact.insert("x".into(), json!(round4(pad_unit(w & 0xFFF, PAD_COUNTS_X))));
        contact.insert(
            "y".into(),
            json!(round4(pad_unit((w >> 12) & 0xFFF, PAD_COUNTS_Y))),
        );
        contact.insert("confident".into(), json!(b & 0x20 != 0));
        if b & 0x80 != 0 {
            // a finger the touchpad left out: listed after the rest, IDs of its own
            contact.insert("leftOut".into(), json!(true));
        }
        if b & 0x40 != 0 { &mut right } else { &mut left }.push(Value::Object(contact));
    }
    Some(json!({
        "reporting": flags & 1 != 0,
        "pads": {"left": flags & 2 != 0, "right": flags & 4 != 0},
        "left": left,
        "right": right,
    }))
}

/// The motion object with each touchpad hand's contacts (an empty list when no finger is down).
pub fn with_pad_contacts(motion: Option<Value>, contacts: Option<&Value>) -> Option<Value> {
    let mut motion = motion?;
    let Some(contacts) = contacts else {
        return Some(motion);
    };
    if contacts["reporting"] != Value::Bool(true) {
        return Some(motion);
    }
    for side in ["left", "right"] {
        if contacts["pads"][side] == Value::Bool(true)
            && let Some(hand) = motion.get_mut(side).and_then(Value::as_object_mut)
        {
            hand.insert("contacts".into(), contacts[side].clone());
        }
    }
    Some(motion)
}

/// The options of one fragment instance: itself when it names a fragment, else its
/// fragment_options (`[instance] if "fragment" in instance else ... or []`).
fn instance_options(instance: &Map<String, Value>, whole: &Value) -> Vec<Value> {
    if instance.contains_key("fragment") {
        vec![whole.clone()]
    } else {
        match instance.get("fragment_options") {
            Some(Value::Array(a)) => a.clone(),
            _ => Vec::new(),
        }
    }
}

fn pointing_parts(definition: &Value) -> Option<(&Map<String, Value>, &Vec<Value>)> {
    let fragments = definition.get("fragments")?.as_object()?;
    Some((fragments, composition_instances(definition)?))
}

/// The fragment an option names, when it is an object.
fn option_fragment<'a>(
    fragments: &'a Map<String, Value>,
    option: &Value,
) -> Option<&'a Map<String, Value>> {
    fragments
        .get(option.as_object()?.get("fragment")?.as_str()?)?
        .as_object()
}

/// Each hand's pointing module ("trackball", "touchpad", "trackpoint") from the
/// definition's widget fragments and the 0x18 hardware bytes; None where not known.
/// Returned as [("left", ...), ("right", ...)], the shape `Profile::pointing` keeps.
pub fn pointing_kinds(definition: &Value, hardware: &[u8]) -> Vec<(String, Option<String>)> {
    let mut left = None;
    let mut right = None;
    if let Some((fragments, instances)) = pointing_parts(definition) {
        for (index, instance) in instances.iter().enumerate() {
            let Some(map) = instance.as_object() else {
                continue;
            };
            if index >= hardware.len() || hardware[index] == 255 {
                continue;
            }
            let id = map.get("id").and_then(Value::as_str).unwrap_or("");
            let side = if id.starts_with("left_") {
                &mut left
            } else if id.starts_with("right_") {
                &mut right
            } else {
                continue;
            };
            for option in instance_options(map, instance) {
                let Some(fragment) = option_fragment(fragments, &option) else {
                    continue;
                };
                if let Some(Value::Object(widget)) = fragment.get("widget")
                    && json_eq_int(fragment.get("id"), i64::from(hardware[index]))
                    && let Some(module) = widget.get("module").and_then(Value::as_str)
                    && matches!(module, "trackball" | "touchpad" | "trackpoint")
                {
                    *side = Some(module.to_string());
                }
            }
        }
    }
    vec![("left".to_string(), left), ("right".to_string(), right)]
}

/// Indices of pointing instances whose 0x18 byte is still 255 (unknown).
///
/// The firmware reports the other half's pointing module as 255 until that half
/// has said what it has, a second or two after power-up; a read that early must
/// be repeated, or that hand's device never shows.
pub fn unsettled_pointing(definition: &Value, hardware: &[u8]) -> Vec<usize> {
    let Some((fragments, instances)) = pointing_parts(definition) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (index, instance) in instances.iter().enumerate() {
        let Some(map) = instance.as_object() else {
            continue;
        };
        if index >= hardware.len() || hardware[index] != 255 {
            continue;
        }
        if instance_options(map, instance).iter().any(|o| {
            option_fragment(fragments, o)
                .is_some_and(|f| f.get("widget").is_some_and(Value::is_object))
        }) {
            out.push(index);
        }
    }
    out
}

/// Indices of pointing instances whose 0x18 byte says "no pointing module".
///
/// The firmware probes for a module again up to 30 s after power-on, so "none"
/// early on can still turn into a module; see POINTING_NONE_WATCH.
pub fn none_pointing(definition: &Value, hardware: &[u8]) -> Vec<usize> {
    let Some((fragments, instances)) = pointing_parts(definition) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (index, instance) in instances.iter().enumerate() {
        let Some(map) = instance.as_object() else {
            continue;
        };
        if index >= hardware.len() || hardware[index] == 255 {
            continue;
        }
        for option in instance_options(map, instance) {
            let Some(fragment) = option_fragment(fragments, &option) else {
                continue;
            };
            if let Some(Value::Object(widget)) = fragment.get("widget")
                && json_eq_int(fragment.get("id"), i64::from(hardware[index]))
                && widget.get("module").and_then(Value::as_str) == Some("none")
            {
                out.push(index);
                break;
            }
        }
    }
    out
}

/// Bytes in the first output report of a HID report descriptor, or None.
///
/// Walks the short items, tracking Report Size, Report Count and Report ID
/// (with Push/Pop), and sums the Output items of the first report ID seen.
pub fn report_size_from_descriptor(descriptor: &[u8]) -> Option<usize> {
    let data = descriptor;
    #[derive(Clone, Copy, Default)]
    struct State {
        size: u64,
        count: u64,
        id: u64,
    }
    let mut state = State::default();
    let mut stack: Vec<State> = Vec::new();
    let mut bits: HashMap<u64, u64> = HashMap::new();
    let mut first_id = None;
    let mut i = 0;
    while i < data.len() {
        let prefix = data[i];
        if prefix == 0xFE {
            // long item: [0xFE][data size][tag][data]
            if i + 1 >= data.len() {
                break;
            }
            i += 3 + data[i + 1] as usize;
            continue;
        }
        let length = [0, 1, 2, 4][(prefix & 3) as usize];
        let end = (i + 1 + length).min(data.len());
        let value = le(&data[(i + 1).min(end)..end]);
        let (kind, tag) = ((prefix >> 2) & 3, prefix >> 4);
        i += 1 + length;
        if kind == 1 {
            // global
            match tag {
                7 => state.size = value,
                8 => state.id = value,
                9 => state.count = value,
                10 => stack.push(state),
                11 => {
                    if let Some(s) = stack.pop() {
                        state = s;
                    }
                }
                _ => {}
            }
        } else if kind == 0 && tag == 9 {
            // main: Output
            if first_id.is_none() {
                first_id = Some(state.id);
            }
            let entry = bits.entry(state.id).or_insert(0);
            *entry = entry.saturating_add(state.size.saturating_mul(state.count));
        }
    }
    let size = bits[&first_id?] / 8;
    let size = usize::try_from(size).ok()?;
    (size >= REPORT_SIZE).then_some(size)
}

/// The device's raw HID report length from its descriptor, or None if unreadable.
pub fn device_report_size(device: &mut dyn HidIo) -> Option<usize> {
    report_size_from_descriptor(&device.report_descriptor()?)
}

/// Product IDs vary across Svalboards and firmware builds. Match the dedicated
/// Sval collection, as Keybard does; never probe keyboard or pointer collections.
pub fn candidates(devices: &[DeviceInfo]) -> Vec<DeviceInfo> {
    let mut result = Vec::new();
    let mut seen: BTreeSet<Vec<u8>> = BTreeSet::new();
    for device in devices {
        if device.usage_page != USAGE_PAGE || device.usage != USAGE {
            continue;
        }
        if device.path.is_empty() || !seen.insert(device.path.clone()) {
            continue;
        }
        result.push(device.clone());
    }
    result
}

/// The read loop's view of a board reader; [`SvalReader`] is the real one, and tests
/// drive the loop with fakes.
pub trait BoardReader: Send {
    fn info(&mut self) -> Result<(u32, u64), Error>;
    fn checkpoint(&mut self) -> Result<(), Error>;
    fn layer_snapshot(&mut self) -> Result<LayerSnapshot, Error>;
    fn pressed_keys(&mut self) -> Result<BTreeSet<(u8, u8)>, Error>;
    fn read_profile(
        &mut self,
        uid: u64,
        progress: &mut dyn FnMut(&str),
        reuse_definition: bool,
    ) -> Result<Profile, Error>;
    fn pointing_motion(&mut self) -> Result<Option<Value>, Error>;
    fn pointing_watching(&mut self) -> bool;
    fn pointing_settled(&mut self) -> Result<bool, Error>;
    fn feature_flags(&self) -> u8;
    fn feature_flags2(&self) -> u8;
    /// Whether the board takes APP_FOREGROUND (known after `info`).
    fn app_rules(&self) -> bool {
        false
    }
    /// SET: the app in front (0: none), with the board's default lifetime. Returns the
    /// reply's (status, rule index or 0xFF, flags).
    fn app_foreground(&mut self, _app_id: u32) -> Result<(u8, u8, u8), Error> {
        Err(Error::Unsupported(
            "Board does not advertise app rules".into(),
        ))
    }
    /// CLEAR: the host is leaving. Sent even while the reader is being stopped.
    fn app_clear(&mut self) -> Result<u8, Error> {
        Err(Error::Unsupported(
            "Board does not advertise app rules".into(),
        ))
    }
    /// The rules in use as (app ID, label), from APP_RULES INFO and READ (never a write).
    fn app_rules_read(&mut self) -> Result<Vec<(u32, String)>, Error> {
        Err(Error::Unsupported(
            "Board does not advertise app rules".into(),
        ))
    }
}

/// The strictly read-only Sval client over one open HID interface.
pub struct SvalReader {
    device: Box<dyn HidIo>,
    /// None until known: then the first exchange probes 32, then 64.
    pub report_size: Option<usize>,
    clock: Box<dyn Fn() -> f64 + Send>,
    cancelled: Box<dyn Fn() -> bool + Send>,
    pub client_id: u32,
    renew_at: f64,
    pub feature_flags: u8,
    pub feature_flags2: u8,
    pub feature_flags5: u8,
    pub load_deadline: Option<f64>,
    /// The last board definition read: it only changes with new firmware, so a refresh reuses it.
    cached_definition: Option<Value>,
    /// The 0x18 hardware bytes of the last profile read, and its pointing instances still unknown.
    pub profile_hardware: Vec<u8>,
    pub pointing_unsettled: Vec<usize>,
    /// Pointing instances that read "no module", re-read until pointing_none_until
    /// (the clock time POINTING_NONE_WATCH after this connection's first profile read).
    pub pointing_none: Vec<usize>,
    pub pointing_none_until: Option<f64>,
}

impl SvalReader {
    /// A reader on the process clock, never cancelled, with the report size from the
    /// device's descriptor when it has one.
    pub fn new(mut device: Box<dyn HidIo>) -> SvalReader {
        let report_size = device_report_size(device.as_mut());
        SvalReader {
            device,
            report_size,
            clock: Box::new(crate::worker::monotonic),
            cancelled: Box::new(|| false),
            client_id: 0,
            renew_at: 0.0,
            feature_flags: 0,
            feature_flags2: 0,
            feature_flags5: 0,
            load_deadline: None,
            cached_definition: None,
            profile_hardware: Vec::new(),
            pointing_unsettled: Vec::new(),
            pointing_none: Vec::new(),
            pointing_none_until: None,
        }
    }

    /// Replaces the clock (seconds, like Python's `time.monotonic`).
    pub fn with_clock(mut self, clock: impl Fn() -> f64 + Send + 'static) -> Self {
        self.clock = Box::new(clock);
        self
    }

    /// Sets the check that stops a transfer when its owner is stopping.
    pub fn with_cancelled(mut self, cancelled: impl Fn() -> bool + Send + 'static) -> Self {
        self.cancelled = Box::new(cancelled);
        self
    }

    /// Fixes the report size instead of reading or probing it.
    pub fn with_report_size(mut self, size: usize) -> Self {
        if size != 0 {
            self.report_size = Some(size);
        }
        self
    }

    fn now(&self) -> f64 {
        (self.clock)()
    }

    pub fn checkpoint(&mut self) -> Result<(), Error> {
        if (self.cancelled)() {
            return Err(Error::Cancelled);
        }
        if let Some(deadline) = self.load_deadline
            && self.now() > deadline
        {
            return Err(protocol("Loading the board layout timed out"));
        }
        Ok(())
    }

    fn exchange<T>(
        &mut self,
        request: &[u8],
        accept: &mut dyn FnMut(&[u8]) -> Result<Option<T>, Error>,
    ) -> Result<T, Error> {
        self.checkpoint()?;
        let sizes: Vec<usize> = match self.report_size {
            Some(size) => vec![size],
            None => SUPPORTED_REPORT_SIZES.to_vec(),
        };
        let mut sent = false;
        // Room for a longer report than expected, so one is seen (and refused), not cut short.
        let mut buf = vec![0u8; self.report_size.unwrap_or(0).max(SUPPORTED_REPORT_SIZES[1]) + 1];
        for size in sizes {
            if request.len() > size {
                return Err(protocol("Oversized request"));
            }
            let mut packet = vec![0u8; size + 1];
            packet[1..1 + request.len()].copy_from_slice(request);
            let written = self.device.write(&packet).map_err(Error::Hid)?;
            // Windows hidapi pads a short write to the device's report length and
            // returns that count, so more than asked is a complete write. While the
            // size is unknown, any other count means this is not the device's size.
            if self.report_size.is_some() {
                if written < packet.len() {
                    return Err(protocol("Incomplete HID write"));
                }
            } else if written != packet.len() {
                continue;
            }
            sent = true;
            let deadline = self.now() + 0.25;
            while self.now() < deadline {
                self.checkpoint()?;
                let n = self.device.read_timeout(&mut buf, 30).map_err(Error::Hid)?;
                if n == 0 {
                    continue;
                }
                let reply = &buf[..n.min(buf.len())];
                let bad_length = match self.report_size {
                    Some(size) => reply.len() != size,
                    None => !SUPPORTED_REPORT_SIZES.contains(&reply.len()),
                };
                if bad_length {
                    return Err(protocol("Malformed HID report length"));
                }
                if let Some(result) = accept(reply)? {
                    if self.report_size.is_none() {
                        self.report_size = Some(reply.len());
                    }
                    return Ok(result);
                }
            }
        }
        if !sent {
            return Err(protocol("Incomplete HID write"));
        }
        Err(protocol("Svalboard response timed out"))
    }

    /// Data bytes per keymap or definition chunk: 22 at 32 bytes, 54 at 64.
    pub fn chunk_size(&self) -> usize {
        self.report_size.unwrap_or(REPORT_SIZE) - CHUNK_HEADER
    }

    fn bootstrap(&mut self) -> Result<(), Error> {
        let mut nonce = [0u8; 20];
        getrandom::fill(&mut nonce).map_err(|e| Error::Hid(e.to_string()))?;
        let mut prefix = vec![0xDD, 0, 0, 0, 0];
        prefix.extend_from_slice(&nonce);
        let expected = prefix.clone();
        let (client, ttl) = self.exchange(&prefix, &mut |reply: &[u8]| {
            if reply[..25] != expected[..] {
                return Ok(None);
            }
            let client = le(&reply[25..29]) as u32;
            let ttl = le16(reply, 29);
            if client == 0 || client == 0xFFFF_FFFF || ttl < 66 {
                return Err(protocol("Invalid Sval client lease"));
            }
            Ok(Some((client, ttl)))
        })?;
        self.client_id = client;
        self.renew_at = self.now() + 50f64.min((f64::from(ttl) - 65.536) / 2.0);
        Ok(())
    }

    /// One wrapped read. Anything outside [`READ_COMMANDS`] is refused before a byte is
    /// written; the switch matrix read is further pinned to row zero.
    pub fn read(&mut self, command: u8, args: &[u8], protocol_id: u8) -> Result<Vec<u8>, Error> {
        if allowed_length(protocol_id, command) != Some(args.len()) {
            return Err(Error::Value(
                "Command or argument length is outside the trainer read allowlist".into(),
            ));
        }
        if protocol_id == 0xFE && command == 0x02 && args != b"\x03\x00" {
            return Err(Error::Value(
                "Only the read-only switch matrix at row zero is allowed".into(),
            ));
        }
        self.transact(command, args, protocol_id)
    }

    fn transact(&mut self, command: u8, args: &[u8], protocol_id: u8) -> Result<Vec<u8>, Error> {
        let echo_length = if protocol_id == 0xFE && command == 0x12 {
            3
        } else if (protocol_id == 0xDF && (command == 0x01 || command == 0x0E))
            || (protocol_id == 0xFE && command == 0x02)
        {
            2
        } else if protocol_id == 0xDF
            && (command == 0x1B || command == APP_FOREGROUND || command == APP_RULES)
        {
            1
        } else {
            0
        };
        for attempt in 0..2 {
            self.checkpoint()?;
            if self.client_id == 0 || self.now() >= self.renew_at {
                self.bootstrap()?;
            }
            let mut prefix = vec![0xDD];
            prefix.extend_from_slice(&self.client_id.to_le_bytes());
            let mut request = prefix.clone();
            request.extend_from_slice(&[protocol_id, command]);
            request.extend_from_slice(args);
            let result = self.exchange(&request, &mut |reply: &[u8]| {
                if reply[..5] != prefix[..] {
                    return Ok(None);
                }
                if reply[5] == 0xFF {
                    if reply[6] == 1 {
                        return Err(Error::ClientExpired("Sval client lease expired".into()));
                    }
                    return Err(protocol(format!("Sval wrapper error {}", reply[6])));
                }
                if reply[5] != protocol_id {
                    return Ok(None);
                }
                if reply[6] == 0xFF {
                    return Err(Error::Unsupported(format!(
                        "Board does not support read command {protocol_id:02X}:{command:02X}"
                    )));
                }
                if reply[6] != command {
                    return Ok(None);
                }
                let data = &reply[7..];
                if data[..echo_length.min(data.len())] != args[..echo_length] {
                    return Ok(None);
                }
                Ok(Some(data.to_vec()))
            });
            match result {
                Err(Error::ClientExpired(m)) => {
                    self.client_id = 0;
                    if attempt == 1 {
                        return Err(Error::ClientExpired(m));
                    }
                }
                other => return other,
            }
        }
        Err(protocol("Unable to obtain client lease"))
    }

    /// The protocol version and the board's UID; refreshes the feature flags.
    pub fn info(&mut self) -> Result<(u32, u64), Error> {
        let data = self.read(0x00, &[], 0xDF)?;
        let version = le(&data[..4]);
        if version != 2 && version != 3 {
            return Err(protocol(format!(
                "Sval protocol {version} is not supported"
            )));
        }
        self.feature_flags = data[12];
        self.feature_flags2 = if data.len() > 17 { data[17] } else { 0 };
        self.feature_flags5 = if data.len() > 20 { data[20] } else { 0 };
        Ok((version as u32, le(&data[4..12])))
    }

    /// Whether the board takes APP_FOREGROUND (known after `info`).
    pub fn app_rules(&self) -> bool {
        self.feature_flags5 & APP_RULES_FLAG5 != 0
    }

    /// SET: the app in front (0: none); lifetime 0 is the board's 15 s. Returns the reply's
    /// (status, rule index or 0xFF, flags). Never sent to a board without app rules.
    pub fn app_foreground(&mut self, app_id: u32) -> Result<(u8, u8, u8), Error> {
        if !self.app_rules() {
            return Err(Error::Unsupported(
                "Board does not advertise app rules".into(),
            ));
        }
        let mut args = vec![APP_SET];
        args.extend_from_slice(&app_id.to_le_bytes());
        args.push(0);
        let data = self.transact(APP_FOREGROUND, &args, 0xDF)?;
        Ok((data[1], data[2], data[3]))
    }

    /// CLEAR: the host is leaving, so no app is in front now. Sent even while stopping.
    pub fn app_clear(&mut self) -> Result<u8, Error> {
        if !self.app_rules() {
            return Err(Error::Unsupported(
                "Board does not advertise app rules".into(),
            ));
        }
        self.cancelled = Box::new(|| false);
        Ok(self.transact(APP_FOREGROUND, &[APP_CLEAR], 0xDF)?[1])
    }

    /// The rules in use as (app ID, label), from APP_RULES INFO and READ (never a write).
    /// A reply that doesn't fit is a protocol error; a board with no rules gives none.
    pub fn app_rules_read(&mut self) -> Result<Vec<(u32, String)>, Error> {
        if !self.app_rules() {
            return Err(Error::Unsupported(
                "Board does not advertise app rules".into(),
            ));
        }
        let info = self.transact(APP_RULES, &[APP_RULES_INFO], 0xDF)?;
        if info.len() < 10 || info[1] != 0 {
            return Err(Error::Protocol("App rules INFO failed".into()));
        }
        let v1 = info[2] == APP_RULES_FORMAT_V1 && usize::from(info[4]) == APP_RULE_V1_BYTES;
        if !v1 && (info[2] != APP_RULES_FORMAT || usize::from(info[4]) != APP_RULE_HEAD_BYTES) {
            return Err(Error::Protocol(format!(
                "Unknown app rules format {}",
                info[2]
            )));
        }
        let count = usize::from(info[5]).min(APP_RULES_MAX);
        let total = if v1 {
            APP_RULES_HEADER + count * APP_RULE_V1_BYTES
        } else if info.len() >= 12 {
            usize::from(u16::from_le_bytes([info[10], info[11]])).min(APP_RULES_RECORD_MAX)
        } else {
            return Err(Error::Protocol("App rules INFO too short".into()));
        };
        if total < APP_RULES_HEADER {
            return Ok(Vec::new());
        }
        // Reply data: [op][status][offset:2][len][bytes], after the 7-byte wrapper and command.
        let board_chunk = if info[8] == 0 {
            APP_RULES_CHUNK
        } else {
            usize::from(info[8])
        };
        let chunk = board_chunk
            .min(APP_RULES_CHUNK)
            .min(self.report_size.unwrap_or(REPORT_SIZE).saturating_sub(12))
            .max(1);
        let mut record = Vec::with_capacity(total);
        let mut offset = 0;
        while offset < total {
            let length = chunk.min(total - offset);
            let mut args = vec![APP_RULES_READ];
            args.extend_from_slice(&(offset as u16).to_le_bytes());
            args.push(length as u8);
            let data = self.transact(APP_RULES, &args, 0xDF)?;
            if data.len() < 5 + length
                || data[1] != 0
                || usize::from(u16::from_le_bytes([data[2], data[3]])) != offset
                || usize::from(data[4]) != length
            {
                return Err(Error::Protocol("App rules READ failed".into()));
            }
            record.extend_from_slice(&data[5..5 + length]);
            offset += length;
        }
        app_rules_parse(&record)
    }

    /// With app rules, the layers keys use now and the default layer state, from
    /// APP_FOREGROUND STATUS: a rule changes layers without touching the user's own state
    /// (0x16). None on other firmware, or when the read fails or the report is too short,
    /// so callers use 0x16.
    pub fn app_layers(&mut self) -> Option<(u32, u32)> {
        if !self.app_rules() {
            return None;
        }
        let data = self.transact(APP_FOREGROUND, &[APP_STATUS], 0xDF).ok()?;
        if data.len() < 31 || data[1] != 0 {
            return None;
        }
        Some((le(&data[26..30]) as u32, le(&data[18..22]) as u32))
    }

    pub fn layer_state(&mut self) -> Result<u32, Error> {
        if let Some((active, _)) = self.app_layers() {
            return Ok(active);
        }
        Ok(le(&self.read(0x16, &[], 0xDF)?[..4]) as u32)
    }

    pub fn layer_snapshot(&mut self) -> Result<LayerSnapshot, Error> {
        let data = self.read(0x16, &[], 0xDF)?;
        let default =
            (self.feature_flags & DEFAULT_LAYER_STATE_FLAG != 0).then(|| le(&data[4..8]) as u32);
        let modifiers = (self.feature_flags2 & MODIFIER_STATE_FLAG2 != 0).then(|| {
            let (mods, status) = (data[8], data[9]);
            Modifiers {
                shift: mods & SHIFT_BITS != 0,
                caps_lock: (status & 2 != 0) != (status & 1 != 0),
                altgr: mods & ALTGR_BIT != 0,
            }
        });
        // The layers to show: a rule's, with app rules; 0x16 still gives the modifiers.
        let (active, default) = match self.app_layers() {
            Some((active, default)) => (active, Some(default)),
            None => (le(&data[..4]) as u32, default),
        };
        Ok(LayerSnapshot {
            active,
            default,
            modifiers,
        })
    }

    /// Each hand's motion since the last read, or None on firmware without 0x2D (never sent there).
    pub fn pointing_motion(&mut self) -> Result<Option<Value>, Error> {
        if self.feature_flags2 & POINTING_MOTION_FLAG2 == 0 {
            return Ok(None);
        }
        let reader = if self.feature_flags2 & POINTING_MOTION_READERS_FLAG2 != 0 {
            HOST_MOTION_READER
        } else {
            0
        };
        let mut motion = parse_pointing_motion(&self.read(POINTING_MOTION, &[reader], 0xDF)?);
        if motion.is_some() && self.feature_flags2 & POINTING_CONTACTS_FLAG2 != 0 {
            let contacts = self.pointing_contacts()?;
            motion = with_pad_contacts(motion, contacts.as_ref());
        }
        Ok(motion)
    }

    /// Every touch contact on its pad, or None on firmware without 0x2F (never sent there).
    pub fn pointing_contacts(&mut self) -> Result<Option<Value>, Error> {
        if self.feature_flags2 & POINTING_CONTACTS_FLAG2 == 0 {
            return Ok(None);
        }
        Ok(parse_pointing_contacts(&self.read(
            POINTING_CONTACTS,
            &[],
            0xDF,
        )?))
    }

    /// VIA GET_KEYBOARD_VALUE / SWITCH_MATRIX_STATE, row offset zero.
    /// Svalboard's 10 rows x 6 columns fit in ten bytes after the two echoes.
    pub fn pressed_keys(&mut self) -> Result<BTreeSet<(u8, u8)>, Error> {
        let data = self.read(0x02, b"\x03\x00", 0xFE)?;
        let rows = &data[2..12];
        if rows.iter().any(|row| row & 0xC0 != 0) {
            return Err(protocol("Invalid Svalboard matrix column bits"));
        }
        let mut out = BTreeSet::new();
        for (row, bits) in rows.iter().enumerate() {
            for col in 0..6u8 {
                if bits & (1 << col) != 0 {
                    out.insert((row as u8, col));
                }
            }
        }
        Ok(out)
    }

    /// The board definition, read in chunks and decoded.
    pub fn definition(&mut self) -> Result<Value, Error> {
        let size = le(&self.read(0x0D, &[], 0xDF)?[..4]);
        if !(1..=65536).contains(&size) {
            return Err(protocol(
                "Board definition exceeds the 16-bit transfer range",
            ));
        }
        let size = size as usize;
        let mut payload = Vec::with_capacity(size);
        while payload.len() < size {
            let count = self.chunk_size().min(size - payload.len());
            let mut args = (payload.len() as u16).to_le_bytes().to_vec();
            args.push(count as u8);
            let data = self.read(0x0E, &args, 0xDF)?;
            // The firmware may send less than asked (it caps chunks at 22 bytes), never none
            let got = data[2] as usize;
            if !(1..=count).contains(&got) {
                return Err(protocol("Truncated board definition chunk"));
            }
            payload.extend_from_slice(&data[3..3 + got]);
        }
        decode_definition(&payload).map_err(Error::Value)
    }

    /// The 0x18 (hardware) or 0x19 (saved selection) fragment bytes.
    pub fn fragment_state(&mut self, command: u8) -> Result<Vec<u8>, Error> {
        if command != 0x18 && command != 0x19 {
            return Err(Error::Value("Not a fragment read".into()));
        }
        let data = self.read(command, &[], 0xDF)?;
        if data[0] > 21 {
            return Err(protocol("Invalid fragment state count"));
        }
        Ok(data[1..1 + data[0] as usize].to_vec())
    }

    /// The "no module" instances still worth re-reading (none after POINTING_NONE_WATCH).
    pub fn pointing_none_watched(&self) -> Vec<usize> {
        match self.pointing_none_until {
            Some(until) if !self.pointing_none.is_empty() && self.now() < until => {
                self.pointing_none.clone()
            }
            _ => Vec::new(),
        }
    }

    /// True while a pointing instance may still change: unknown, or "no module" early on.
    pub fn pointing_watching(&self) -> bool {
        !self.pointing_unsettled.is_empty() || !self.pointing_none_watched().is_empty()
    }

    /// True once a pointing module unknown at the last profile read is known, or one that
    /// read "no module" now reads something else (one 0x18 read).
    pub fn pointing_settled(&mut self) -> Result<bool, Error> {
        let none = self.pointing_none_watched();
        if self.pointing_unsettled.is_empty() && none.is_empty() {
            return Ok(false);
        }
        let hardware = self.fragment_state(0x18)?;
        if self
            .pointing_unsettled
            .iter()
            .any(|&i| i < hardware.len() && hardware[i] != 255)
        {
            return Ok(true);
        }
        Ok(none.iter().any(|&i| {
            i < hardware.len()
                && hardware[i] != 255
                && Some(&hardware[i]) != self.profile_hardware.get(i)
        }))
    }

    /// The layer count and the raw big-endian keymap.
    pub fn keymap(&mut self) -> Result<(usize, Vec<u8>), Error> {
        let count = self.read(0x11, &[], 0xFE)?[0] as usize;
        if !(1..=32).contains(&count) {
            return Err(protocol("Board layer count must be 1–32"));
        }
        let size = count * 10 * 6 * 2;
        let mut raw = Vec::with_capacity(size);
        while raw.len() < size {
            let amount = self.chunk_size().min(size - raw.len());
            let mut args = (raw.len() as u16).to_be_bytes().to_vec();
            args.push(amount as u8);
            let data = self.read(0x12, &args, 0xFE)?;
            let end = (3 + amount).min(data.len());
            raw.extend_from_slice(&data[3..end]);
        }
        Ok((count, raw))
    }

    /// Read sparse v2/v3 UTF-8 labels, requiring strictly advancing indices.
    pub fn labels(&mut self, kind: u8, limit: usize) -> Result<BTreeMap<usize, String>, Error> {
        let mut labels = BTreeMap::new();
        let mut start = 0usize;
        while start < limit {
            let mut args = vec![kind];
            args.extend_from_slice(&(start as u16).to_le_bytes());
            let data = self.read(0x1B, &args, 0xDF)?;
            let (found, index) = (data[1], le16(&data, 2) as usize);
            if found != 0 && found != 1 {
                return Err(protocol("Invalid label lookup response"));
            }
            if found == 0 {
                break;
            }
            if !(start <= index && index < limit) {
                return Err(protocol("Invalid label lookup index"));
            }
            let raw = &data[4..20];
            let raw = raw.split(|&b| b == 0).next().unwrap_or(raw);
            let label =
                std::str::from_utf8(raw).map_err(|_| protocol("Invalid UTF-8 board label"))?;
            labels.insert(
                index,
                label
                    .chars()
                    .filter(|&c| crate::model::is_printable(c))
                    .collect(),
            );
            start = index + 1;
        }
        Ok(labels)
    }

    /// Publishable only after all reads succeed; no partial layout escapes.
    ///
    /// `reuse_definition` skips re-reading the board definition (about a third of the
    /// transfer) when one was read on this connection; everything else is read again.
    pub fn read_profile(
        &mut self,
        uid: u64,
        progress: &mut dyn FnMut(&str),
        reuse_definition: bool,
    ) -> Result<Profile, Error> {
        self.load_deadline = Some(self.now() + 60.0);
        let result = self.read_profile_inner(uid, progress, reuse_definition);
        self.load_deadline = None;
        result
    }

    fn read_profile_inner(
        &mut self,
        uid: u64,
        progress: &mut dyn FnMut(&str),
        reuse_definition: bool,
    ) -> Result<Profile, Error> {
        let definition = match (&self.cached_definition, reuse_definition) {
            (Some(cached), true) => cached.clone(),
            _ => {
                progress("Reading board definition…");
                let definition = self.definition()?;
                self.cached_definition = Some(definition.clone());
                definition
            }
        };
        let has_fragments = definition.get("fragments").is_some()
            || definition.get("fragment_schema_version").is_some();
        let hardware = if has_fragments {
            self.fragment_state(0x18)?
        } else {
            Vec::new()
        };
        let selections = if has_fragments {
            self.fragment_state(0x19)?
        } else {
            Vec::new()
        };
        let keys =
            geometry_from_definition(&definition, &hardware, &selections).map_err(Error::Value)?;
        progress("Reading keymap from board…");
        let mut previous = self.keymap()?;
        let mut stable = None;
        for _ in 0..3 {
            self.checkpoint()?;
            let current = self.keymap()?;
            if current == previous {
                stable = Some(current);
                break;
            }
            previous = current;
        }
        let Some((count, raw)) = stable else {
            return Err(protocol(
                "Keymap changed during loading; finish editing and reload",
            ));
        };
        let layers: Vec<Vec<Vec<u16>>> = (0..count)
            .map(|layer| {
                (0..10)
                    .map(|row| {
                        (0..6)
                            .map(|col| {
                                let at = 2 * ((layer * 10 + row) * 6 + col);
                                u16::from_be_bytes([raw[at], raw[at + 1]])
                            })
                            .collect()
                    })
                    .collect()
            })
            .collect();
        let name = match definition.get("name") {
            None => "Svalboard".to_string(),
            Some(Value::String(n))
                if !n.is_empty() && n.chars().count() <= 128 && str_printable(n) =>
            {
                n.clone()
            }
            Some(_) => "Svalboard".to_string(),
        };
        let keycode_layers: Vec<Layer> = layers
            .iter()
            .map(|layer| {
                layer
                    .iter()
                    .map(|row| row.iter().map(|&c| Keycode::Code(c)).collect())
                    .collect()
            })
            .collect();
        let mut profile = Profile::new(format!("{name} · board"), Some(uid), keycode_layers);
        progress("Reading layer and behavior labels…");
        let layer_names = self.labels(0, count)?;
        let td_names = self.labels(1, 256)?;
        let macro_names = self.labels(2, 256)?;
        let mut code_labels: BTreeMap<u16, String> = BTreeMap::new();
        let custom = match definition.get("customKeycodes") {
            None => Vec::new(),
            Some(Value::Array(items)) if items.len() <= 64 => items.clone(),
            Some(_) => return Err(Error::Value("Invalid custom keycode definitions".into())),
        };
        for (index, item) in custom.iter().enumerate() {
            let Value::Object(item) = item else {
                return Err(Error::Value("Invalid custom keycode definition".into()));
            };
            let label = match item.get("shortName") {
                Some(v) if crate::geometry::truthy(v) => Some(v),
                _ => item.get("name"),
            };
            let label = match label {
                Some(Value::String(l))
                    if (1..=128).contains(&l.chars().count())
                        && l.chars()
                            .all(|c| crate::model::is_printable(c) || c == '\n') =>
                {
                    l.clone()
                }
                _ => return Err(Error::Value("Invalid custom keycode label".into())),
            };
            code_labels.insert(0x7E00 + index as u16, label.clone());
            if index < 32 {
                code_labels.insert(0x7E40 + index as u16, label);
            }
        }
        let used_codes: BTreeSet<u16> = layers.iter().flatten().flatten().copied().collect();
        for &code in &used_codes {
            if (0x5700..=0x57FF).contains(&code) {
                let index = code - 0x5700;
                let data = self.read(0x01, &index.to_le_bytes(), 0xDF)?;
                let values = [2, 4, 6, 8].map(|i| le16(&data, i));
                // Keep TD references explicit to avoid recursive definitions.
                let actions: Vec<String> = ["tap", "hold", "double", "tap-hold"]
                    .iter()
                    .zip(values)
                    .filter(|(_, value)| *value != 0)
                    .map(|(name, value)| format!("{name}: {}", legend(&Keycode::Code(value))))
                    .collect();
                let title = td_names
                    .get(&(index as usize))
                    .cloned()
                    .unwrap_or_else(|| format!("TD({index})"));
                let suffix = if actions.is_empty() {
                    String::new()
                } else {
                    format!("\n{}", actions.join(" / "))
                };
                code_labels.insert(code, title + &suffix);
            }
            let macro_index = if (0x7700..=0x777F).contains(&code) {
                Some(usize::from(code - 0x7700))
            } else if (0x7680..=0x76FF).contains(&code) {
                Some(usize::from(code - 0x7680 + 128))
            } else {
                None
            };
            if let Some(index) = macro_index
                && let Some(name) = macro_names.get(&index)
            {
                code_labels.insert(code, format!("Macro {index}\n{name}"));
            }
        }
        // Recheck identity and geometry selection around the transfer.
        if self.info()?.1 != uid {
            return Err(protocol("Board identity changed during loading"));
        }
        if has_fragments {
            let keyless = keyless_instances(&definition);
            let keyed = |state: &[u8]| -> Vec<u8> {
                state
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| !keyless.contains(i))
                    .map(|(_, v)| *v)
                    .collect()
            };
            let changed = keyed(&hardware) != keyed(&self.fragment_state(0x18)?)
                || keyed(&selections) != keyed(&self.fragment_state(0x19)?);
            if changed {
                return Err(protocol("Cluster selection changed during loading; reload"));
            }
        }
        let pointing = if has_fragments {
            pointing_kinds(&definition, &hardware)
        } else {
            Vec::new()
        };
        self.profile_hardware = hardware.clone();
        self.pointing_unsettled = if has_fragments {
            unsettled_pointing(&definition, &hardware)
        } else {
            Vec::new()
        };
        self.pointing_none = if has_fragments {
            none_pointing(&definition, &hardware)
        } else {
            Vec::new()
        };
        if self.pointing_none_until.is_none() {
            self.pointing_none_until = Some(self.now() + POINTING_NONE_WATCH);
        }
        profile.keys = keys;
        profile.layer_names = layer_names;
        profile.code_labels = code_labels;
        profile.from_board = true;
        profile.pointing = pointing;
        Ok(profile)
    }
}

impl BoardReader for SvalReader {
    fn info(&mut self) -> Result<(u32, u64), Error> {
        SvalReader::info(self)
    }
    fn checkpoint(&mut self) -> Result<(), Error> {
        SvalReader::checkpoint(self)
    }
    fn layer_snapshot(&mut self) -> Result<LayerSnapshot, Error> {
        SvalReader::layer_snapshot(self)
    }
    fn pressed_keys(&mut self) -> Result<BTreeSet<(u8, u8)>, Error> {
        SvalReader::pressed_keys(self)
    }
    fn read_profile(
        &mut self,
        uid: u64,
        progress: &mut dyn FnMut(&str),
        reuse_definition: bool,
    ) -> Result<Profile, Error> {
        SvalReader::read_profile(self, uid, progress, reuse_definition)
    }
    fn pointing_motion(&mut self) -> Result<Option<Value>, Error> {
        SvalReader::pointing_motion(self)
    }
    fn pointing_watching(&mut self) -> bool {
        SvalReader::pointing_watching(self)
    }
    fn pointing_settled(&mut self) -> Result<bool, Error> {
        SvalReader::pointing_settled(self)
    }
    fn feature_flags(&self) -> u8 {
        self.feature_flags
    }
    fn feature_flags2(&self) -> u8 {
        self.feature_flags2
    }
    fn app_rules(&self) -> bool {
        SvalReader::app_rules(self)
    }
    fn app_foreground(&mut self, app_id: u32) -> Result<(u8, u8, u8), Error> {
        SvalReader::app_foreground(self, app_id)
    }
    fn app_clear(&mut self) -> Result<u8, Error> {
        SvalReader::app_clear(self)
    }
    fn app_rules_read(&mut self) -> Result<Vec<(u32, String)>, Error> {
        SvalReader::app_rules_read(self)
    }
}
