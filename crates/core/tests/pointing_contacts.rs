//! Port of tests/test_pointing_contacts.py: touch contacts in the overlay, the 0x2F read
//! (native touchpad), merged into the motion.

mod common;

use common::{C, FakeDevice, c, contacts_payload, motion_payload};
use keybard_overlay_core::protocol::{
    MAX_CONTACTS, POINTING_CONTACTS, POINTING_CONTACTS_FLAG2, POINTING_MOTION_FLAG2, SvalReader,
    pad_unit, parse_pointing_contacts, parse_pointing_motion, with_pad_contacts,
};
use serde_json::{Value, json};

fn right(mut contact: C) -> C {
    contact.right = true;
    contact
}

fn ids(list: &Value) -> Vec<u64> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_u64().unwrap())
        .collect()
}

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap()
}

fn close(a: f64, b: f64) {
    assert!((a - b).abs() < 5e-4, "{a} != {b}"); // assertAlmostEqual(places=3)
}

#[test]
fn test_flag_and_command() {
    assert_eq!((POINTING_CONTACTS_FLAG2, POINTING_CONTACTS), (0x20, 0x2F));
}

#[test]
fn test_known_contacts_land_on_their_pad() {
    let r = parse_pointing_contacts(&contacts_payload(
        7,
        &[c(3, 100, 200), c(4, 1900, 1700), right(c(9, 2047, 0))],
        24,
    ))
    .unwrap();
    assert_eq!(r["reporting"], json!(true));
    assert_eq!(r["pads"], json!({"left": true, "right": true}));
    assert_eq!(ids(&r["left"]), [3, 4]);
    let (a, b) = (&r["left"][0], &r["left"][1]);
    close(f(&a["x"]), 100.0 / 2047.0 * 2.0 - 1.0);
    close(f(&a["y"]), 200.0 / 1791.0 * 2.0 - 1.0);
    close(f(&b["x"]), 1900.0 / 2047.0 * 2.0 - 1.0);
    // the right pad's top-right corner
    assert_eq!(
        (&r["right"][0]["x"], &r["right"][0]["y"]),
        (&json!(1.0), &json!(-1.0))
    );
}

#[test]
fn test_lifting_left_out_palms_flagged_bad_replies_refused() {
    let mut lifting = c(1, 5, 5);
    lifting.tip = false;
    let mut palm = c(2, 0, 1791);
    palm.conf = false;
    let r = parse_pointing_contacts(&contacts_payload(3, &[lifting, palm], 24)).unwrap();
    assert_eq!(
        r["left"],
        json!([{"id": 2, "x": -1.0, "y": 1.0, "confident": false}])
    );
    assert_eq!(parse_pointing_contacts(&[0; 24]), None); // format 0: no data
    assert_eq!(
        parse_pointing_contacts(&contacts_payload(1, &[], 24)[..3]),
        None
    );
    let two = contacts_payload(1, &[c(1, 1, 1), c(2, 2, 2)], 24);
    assert_eq!(parse_pointing_contacts(&two[..4 + 4]), None); // cut short of its count
    assert!(parse_pointing_contacts(&two[..4 + 8]).is_some());
    assert_eq!(
        (
            pad_unit(0, 2048),
            pad_unit(2047, 2048),
            pad_unit(9999, 1792)
        ),
        (-1.0, 1.0, 1.0)
    );
}

#[test]
fn test_six_contacts_three_on_each_pad() {
    assert_eq!(MAX_CONTACTS, 6);
    let six: Vec<C> = (0..6u32)
        .map(|i| {
            let contact = c(i as u8, 300 * (i + 1), 250 * (i + 1));
            if i >= 3 { right(contact) } else { contact }
        })
        .collect();
    let r = parse_pointing_contacts(&contacts_payload(7, &six, 64 - 7)).unwrap();
    assert_eq!(ids(&r["left"]), [0, 1, 2]);
    assert_eq!(ids(&r["right"]), [3, 4, 5]);
    close(f(&r["right"][2]["x"]), 1800.0 / 2047.0 * 2.0 - 1.0);
}

#[test]
fn test_three_on_each_pad_with_one_left_out() {
    // The touchpad reports 5; the sixth finger follows with bit 7 and an ID of its own space.
    let mut out = right(c(3, 1800, 1500));
    out.out = true;
    let six = [
        c(0, 100, 100),
        c(1, 600, 600),
        c(2, 1200, 1200),
        right(c(3, 200, 300)),
        right(c(4, 900, 900)),
        out,
    ];
    let r = parse_pointing_contacts(&contacts_payload(7, &six, 64 - 7)).unwrap();
    assert_eq!(r["left"].as_array().unwrap().len(), 3);
    let flags: Vec<(u64, bool)> = r["right"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["id"].as_u64().unwrap(),
                c.get("leftOut").is_some_and(|v| v == true),
            )
        })
        .collect();
    assert_eq!(flags, [(3, false), (4, false), (3, true)]);
    assert_eq!(r["right"][2]["confident"], json!(true));
    close(f(&r["right"][2]["x"]), 1800.0 / 2047.0 * 2.0 - 1.0);
}

#[test]
fn test_five_contact_firmware_on_32_byte_reports() {
    let five: Vec<C> = (0..5u32)
        .map(|i| {
            let contact = c(i as u8, 100 * i, 100 * i);
            if i >= 2 { right(contact) } else { contact }
        })
        .collect();
    let r = parse_pointing_contacts(&contacts_payload(7, &five, 32 - 7)).unwrap();
    assert_eq!(
        (
            r["left"].as_array().unwrap().len(),
            r["right"].as_array().unwrap().len()
        ),
        (2, 3)
    );
    let mut counted_six = contacts_payload(7, &five, 32 - 7);
    counted_six[3] = 6;
    assert_eq!(parse_pointing_contacts(&counted_six), None); // no room for a sixth
}

#[test]
fn test_no_more_than_six_whatever_the_count() {
    let seven: Vec<C> = (0..7).map(|i| c(i, 10, 10)).collect();
    let r = parse_pointing_contacts(&contacts_payload(3, &seven, 64 - 7)).unwrap();
    assert_eq!(r["left"].as_array().unwrap().len(), 6);
}

#[test]
fn test_six_contacts_read_from_a_64_byte_board() {
    let six: Vec<C> = (0..6u8)
        .map(|i| {
            let contact = c(i, 1024, 896);
            if i >= 3 { right(contact) } else { contact }
        })
        .collect();
    let device = FakeDevice::contacts(contacts_payload(7, &six, 64 - 7));
    device.s().size = 64;
    device.s().feature_flags2 = POINTING_MOTION_FLAG2 | POINTING_CONTACTS_FLAG2;
    let mut reader = SvalReader::new(device.boxed());
    reader.info().unwrap();
    let m = reader.pointing_motion().unwrap().unwrap();
    assert_eq!(
        (
            m["left"]["contacts"].as_array().unwrap().len(),
            m["right"]["contacts"].as_array().unwrap().len()
        ),
        (3, 3)
    );
}

#[test]
fn test_merged_into_the_motion_only_with_the_flag() {
    let payload = contacts_payload(3, &[c(0, 1024, 896)], 24);
    let device = FakeDevice::contacts(payload.clone());
    device.s().feature_flags2 = POINTING_MOTION_FLAG2;
    let mut reader = SvalReader::new(device.boxed());
    reader.info().unwrap();
    assert!(
        reader.pointing_motion().unwrap().unwrap()["left"]
            .get("contacts")
            .is_none()
    );
    assert!(
        !device
            .writes()
            .iter()
            .any(|p| p[6..8] == [0xDF, POINTING_CONTACTS])
    );
    let device = FakeDevice::contacts(payload);
    device.s().feature_flags2 = POINTING_MOTION_FLAG2 | POINTING_CONTACTS_FLAG2;
    let mut reader = SvalReader::new(device.boxed());
    reader.info().unwrap();
    let m = reader.pointing_motion().unwrap().unwrap();
    assert_eq!(m["left"]["contacts"].as_array().unwrap().len(), 1);
    assert!(m["right"].get("contacts").is_none()); // no pad on the right in this reply
}

#[test]
fn test_not_reporting_leaves_the_motion() {
    let motion = parse_pointing_motion(&motion_payload(0, 16, (1, 4, 0), (0, 0, 0), None));
    let contacts = parse_pointing_contacts(&contacts_payload(6, &[], 24));
    let merged = with_pad_contacts(motion, contacts.as_ref()).unwrap();
    assert!(merged["left"].get("contacts").is_none());
}
