//! Port of tests/test_pointing.py's device-layer parts: the 0x2D read and its parsing
//! (MotionTests, test_velocity_scroll_block, PointingFactorsTest) and the late pointing
//! module re-read (LatePointingTests).

mod common;

use std::sync::{Arc, Mutex};

use common::{FakeDevice, late_pointing_device, motion_default, motion_payload};
use keybard_overlay_core::model::{demo_profile, serialize_profile};
use keybard_overlay_core::protocol::{
    HOST_MOTION_READER, POINTING_MOTION, POINTING_MOTION_FLAG2, POINTING_MOTION_READERS_FLAG2,
    READ_COMMANDS, SvalReader, allowed_length, parse_pointing_motion, pointing_kinds,
    unsettled_pointing,
};
use serde_json::{Value, json};

fn kinds(left: Option<&str>, right: Option<&str>) -> Vec<(String, Option<String>)> {
    vec![
        ("left".into(), left.map(String::from)),
        ("right".into(), right.map(String::from)),
    ]
}

#[test]
fn test_read_only_allowlist_gains_only_the_motion_and_contacts_reads() {
    assert_eq!(allowed_length(0xDF, 0x2D), Some(1)); // the reader id
    assert_eq!(allowed_length(0xDF, 0x2F), Some(0)); // contacts: no arguments
    let df: Vec<u8> = READ_COMMANDS
        .iter()
        .find(|(p, _)| *p == 0xDF)
        .unwrap()
        .1
        .iter()
        .map(|(c, _)| *c)
        .collect();
    assert_eq!(
        df,
        [0x00, 0x01, 0x0D, 0x0E, 0x16, 0x18, 0x19, 0x1B, 0x2D, 0x2F]
    );
    assert_eq!(allowed_length(0xDF, 0x1A), None); // the fragment write stays out
    assert_eq!(POINTING_MOTION_FLAG2, 0x08);
}

#[test]
fn test_parse() {
    let m =
        parse_pointing_motion(&motion_payload(3, 20, (1, -5, 7), (0x11, 300, -2), None)).unwrap();
    assert_eq!(
        (&m["sniper"], &m["boost"], &m["elapsedMs"]),
        (&json!(true), &json!(true), &json!(20))
    );
    assert_eq!(
        (&m["left"]["valid"], &m["left"]["dx"], &m["left"]["dy"]),
        (&json!(true), &json!(-5), &json!(7))
    );
    assert_eq!(
        (
            &m["right"]["dx"],
            &m["right"]["dy"],
            &m["right"]["touchValid"]
        ),
        (&json!(300), &json!(-2), &json!(true))
    );
    assert_eq!(parse_pointing_motion(&[0; 24]), None); // format 0: no data
    assert_eq!(parse_pointing_motion(&motion_default()[..20]), None);
}

#[test]
fn motion_keys_and_types_match_python() {
    let m = parse_pointing_motion(&motion_payload(
        1,
        16,
        (1, -5, 7),
        (0, 0, 0),
        Some((2, 1600, 0)),
    ))
    .unwrap();
    let keys: Vec<&String> = m.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["sniper", "boost", "elapsedMs", "left", "right"]);
    assert_eq!(
        serde_json::to_string(&m["left"]).unwrap(),
        r#"{"valid":true,"scrolling":false,"touchValid":false,"fingers":0,"dx":-5,"dy":7,"touchX":0,"touchY":0,"cpi":1600}"#
    );
}

#[test]
fn test_never_sent_without_the_flag() {
    let device = FakeDevice::motion();
    let mut reader = SvalReader::new(device.boxed());
    reader.info().unwrap();
    assert_eq!(reader.pointing_motion().unwrap(), None);
    assert!(
        !device
            .writes()
            .iter()
            .any(|p| p[6..8] == [0xDF, POINTING_MOTION])
    );
}

#[test]
fn test_read_with_the_flag() {
    let device = FakeDevice::motion();
    device.s().feature_flags2 = POINTING_MOTION_FLAG2;
    let mut reader = SvalReader::new(device.boxed());
    reader.info().unwrap();
    let m = reader.pointing_motion().unwrap().unwrap();
    assert_eq!(m["sniper"], json!(true));
    assert_eq!(
        (&m["right"]["dx"], &m["right"]["dy"]),
        (&json!(300), &json!(-2))
    );
}

#[test]
fn test_parse_cpi_extension() {
    let m = parse_pointing_motion(&motion_payload(
        0,
        16,
        (1, 4, 0),
        (1, 0, 0),
        Some((2, 1600, 0)),
    ))
    .unwrap();
    assert_eq!(m["left"]["cpi"], json!(1600));
    assert!(m["right"].get("cpi").is_none()); // 0: no CPI-based sensor
    let m = parse_pointing_motion(&motion_payload(0, 16, (1, 4, 0), (0, 0, 0), None)).unwrap();
    assert!(m["left"].get("cpi").is_none()); // 32-byte reports
    let mut older = motion_default();
    older.resize(52, 0);
    assert!(
        parse_pointing_motion(&older).unwrap()["left"]
            .get("cpi")
            .is_none()
    ); // older firmware: zeros
}

#[test]
fn test_reader_two_with_the_readers_flag() {
    assert_eq!(
        (POINTING_MOTION_READERS_FLAG2, HOST_MOTION_READER),
        (0x10, 2)
    );
    let device = FakeDevice::motion();
    {
        let mut s = device.s();
        s.size = 64;
        s.feature_flags2 = POINTING_MOTION_FLAG2 | POINTING_MOTION_READERS_FLAG2;
        s.motion = Some(motion_payload(
            0,
            16,
            (1, 9, 0),
            (0, 0, 0),
            Some((2, 1200, 0)),
        ));
    }
    let mut reader = SvalReader::new(device.boxed());
    reader.info().unwrap();
    let m = reader.pointing_motion().unwrap().unwrap();
    assert_eq!(device.writes().last().unwrap()[8], HOST_MOTION_READER);
    assert_eq!(
        (&m["left"]["dx"], &m["left"]["cpi"]),
        (&json!(9), &json!(1200))
    );
}

#[test]
fn test_reader_zero_without_the_readers_flag() {
    let device = FakeDevice::motion();
    device.s().feature_flags2 = POINTING_MOTION_FLAG2;
    let mut reader = SvalReader::new(device.boxed());
    reader.info().unwrap();
    reader.pointing_motion().unwrap();
    assert_eq!(device.writes().last().unwrap()[8], 0);
}

#[test]
fn test_kinds_from_widget_fragments() {
    let definition = json!({
        "fragments": {"tb": {"id": 9, "widget": {"module": "trackball"}}, "tp": {"id": 7, "widget": {"module": "touchpad"}}},
        "composition": {"instances": [
            {"id": "left_pointing", "fragment_options": [{"fragment": "tb", "matrix_map": []}, {"fragment": "tp", "matrix_map": []}]},
            {"id": "right_pointing", "fragment_options": [{"fragment": "tb", "matrix_map": []}]}]}});
    assert_eq!(
        pointing_kinds(&definition, &[7, 9]),
        kinds(Some("touchpad"), Some("trackball"))
    );
    assert_eq!(
        pointing_kinds(&definition, &[255, 9]),
        kinds(None, Some("trackball"))
    );
    assert_eq!(pointing_kinds(&json!({}), &[]), kinds(None, None));
}

#[test]
fn test_unsettled_pointing_lists_unknown_modules_only() {
    let definition = json!({
        "fragments": {"tb": {"id": 9, "widget": {"module": "trackball"}}, "key": {"id": 1}},
        "composition": {"instances": [
            {"id": "left_thumb", "fragment_options": [{"fragment": "key"}]},
            {"id": "left_pointing", "fragment_options": [{"fragment": "tb"}]},
            {"id": "right_pointing", "fragment_options": [{"fragment": "tb"}]}]}});
    assert_eq!(unsettled_pointing(&definition, &[255, 255, 9]), [1]);
    assert!(unsettled_pointing(&definition, &[255, 9, 9]).is_empty());
    assert!(unsettled_pointing(&json!({}), &[]).is_empty());
}

#[test]
fn test_pointing_settled_rereads_the_hardware_bytes() {
    // The other half reports its module a second or two after power-up: 255 until then.
    let device = FakeDevice::new();
    let mut reader = SvalReader::new(device.boxed());
    reader.info().unwrap();
    assert!(!reader.pointing_settled().unwrap()); // nothing unknown: no read
    reader.pointing_unsettled = vec![0];
    device.s().hardware = vec![255, 9];
    assert!(!reader.pointing_settled().unwrap());
    device.s().hardware = vec![9, 9];
    assert!(reader.pointing_settled().unwrap());
}

#[test]
fn test_profile_carries_kinds() {
    let mut profile = demo_profile();
    profile.pointing = kinds(Some("touchpad"), Some("trackball"));
    assert_eq!(
        serialize_profile(&profile)["pointing"],
        json!({"left": "touchpad", "right": "trackball"})
    );
    assert_eq!(serialize_profile(&demo_profile())["pointing"], json!({}));
}

#[test]
fn test_velocity_scroll_block() {
    // The block at payload 29-52 after the per-reader extension: held, right pad finger,
    // offset (1.5, -12.34) mm, speed (0, 8.5) notch/s, and both curves.
    let mut block = vec![0x56, 0x07];
    for v in [150i16, -1234, 0, 850] {
        block.extend_from_slice(&v.to_le_bytes());
    }
    for v in [6000u16, 80, 1200, 1500, 150, 1600, 1500] {
        block.extend_from_slice(&v.to_le_bytes());
    }
    let mut payload = motion_payload(0, 16, (1, 0, 0), (0, 0, 0), Some((2, 0, 0)));
    payload.extend_from_slice(&block);
    let m = parse_pointing_motion(&payload).unwrap();
    let v = &m["velocityScroll"];
    assert_eq!(
        (&v["held"], &v["padHand"], &v["lockedAxis"]),
        (&json!(true), &json!("right"), &json!("none"))
    );
    assert_eq!(v["offsetMm"], json!({"x": 1.5, "y": -12.34}));
    assert_eq!(v["speedNps"], json!({"h": 0.0, "v": 8.5}));
    assert_eq!(
        v["ball"],
        json!({"deadMm": 0.8, "gain": 12.0, "exponent": 1.5, "maxNps": 60.0})
    );
    assert_eq!(
        v["pad"],
        json!({"deadMm": 1.5, "gain": 16.0, "exponent": 1.5, "maxNps": 60.0})
    );
    // Floats stay floats in the JSON the page gets, as Python's json.dumps writes them.
    assert_eq!(
        serde_json::to_string(&v["speedNps"]).unwrap(),
        r#"{"h":0.0,"v":8.5}"#
    );
    // Firmware without the block (zeros), and 32-byte reports (too short), report none.
    let mut zeros = motion_payload(0, 16, (0, 0, 0), (0, 0, 0), Some((2, 0, 0)));
    zeros.resize(57, 0);
    assert!(
        parse_pointing_motion(&zeros)
            .unwrap()
            .get("velocityScroll")
            .is_none()
    );
    assert!(
        parse_pointing_motion(&motion_default())
            .unwrap()
            .get("velocityScroll")
            .is_none()
    );
}

fn factors_payload(length: usize, factors: Option<[u8; 3]>) -> Vec<u8> {
    let mut data = vec![0u8; length];
    data[0] = 1;
    data[1] = 0b11;
    if let Some(f) = factors {
        data[53..56].copy_from_slice(&f);
    }
    data
}

#[test]
fn test_reported() {
    let m = parse_pointing_motion(&factors_payload(57, Some([0x46, 3, 5]))).unwrap();
    assert_eq!(m["factors"], json!({"sniperDivisor": 3, "boostFactor": 5}));
    let m = parse_pointing_motion(&factors_payload(57, Some([0x46, 0, 0]))).unwrap();
    assert_eq!(m["factors"], json!({"sniperDivisor": 1, "boostFactor": 1}));
}

#[test]
fn test_not_reported() {
    assert!(
        parse_pointing_motion(&factors_payload(57, None))
            .unwrap()
            .get("factors")
            .is_none()
    );
    assert!(
        parse_pointing_motion(&factors_payload(24, None))
            .unwrap()
            .get("factors")
            .is_none()
    );
}

/// LatePointingTests: the firmware probes again until 30 s after power-on, so "none"
/// early on can become a module.
struct Late {
    now: Arc<Mutex<f64>>,
    device: FakeDevice,
    reader: SvalReader,
}

impl Late {
    fn new() -> Late {
        let now = Arc::new(Mutex::new(100.0));
        let device = late_pointing_device();
        let clock = now.clone();
        let mut reader = SvalReader::new(device.boxed()).with_clock(move || *clock.lock().unwrap());
        reader.info().unwrap();
        Late {
            now,
            device,
            reader,
        }
    }

    fn advance(&self, seconds: f64) {
        *self.now.lock().unwrap() += seconds;
    }

    fn reads_0x18(&self) -> usize {
        self.device
            .writes()
            .iter()
            .filter(|p| p[6..8] == [0xDF, 0x18])
            .count()
    }

    fn pointing(&mut self, reuse: bool) -> Value {
        let uid = self.device.uid();
        serialize_profile(&self.reader.read_profile(uid, &mut |_| {}, reuse).unwrap())["pointing"]
            .clone()
    }
}

#[test]
fn test_a_none_slot_that_turns_into_a_trackball_is_drawn() {
    let mut t = Late::new();
    assert_eq!(t.pointing(false), json!({"left": null, "right": null}));
    assert!(t.reader.pointing_watching());
    t.advance(2.0);
    assert!(!t.reader.pointing_settled().unwrap());
    // The board's 30 s probe finds the right trackball.
    t.advance(28.0);
    t.device.s().hardware = [vec![255; 10], vec![4, 6]].concat();
    assert!(t.reader.pointing_settled().unwrap());
    assert_eq!(
        t.pointing(true),
        json!({"left": null, "right": "trackball"})
    );
    // The left hand still reads none and the window is still open: watched until 35 s.
    assert!(t.reader.pointing_watching());
    t.advance(6.0);
    assert!(!t.reader.pointing_watching());
}

#[test]
fn test_a_slot_that_stays_none_is_not_read_after_35_s() {
    let mut t = Late::new();
    t.pointing(false);
    t.advance(34.9);
    assert!(t.reader.pointing_watching());
    assert!(!t.reader.pointing_settled().unwrap());
    t.advance(0.2);
    assert!(!t.reader.pointing_watching());
    let before = t.reads_0x18();
    assert!(before > 0);
    assert!(!t.reader.pointing_settled().unwrap());
    assert_eq!(t.reads_0x18(), before);
    // A later profile read (a layout refresh) doesn't open the window again.
    t.pointing(true);
    assert!(!t.reader.pointing_watching());
}

#[test]
fn test_a_module_present_at_the_first_read_causes_no_rereads() {
    let mut t = Late::new();
    t.device.s().hardware = [vec![255; 10], vec![6, 6]].concat();
    assert_eq!(
        t.pointing(false),
        json!({"left": "trackball", "right": "trackball"})
    );
    assert!(!t.reader.pointing_watching());
    let before = t.reads_0x18();
    assert!(!t.reader.pointing_settled().unwrap());
    assert_eq!(t.reads_0x18(), before);
}
