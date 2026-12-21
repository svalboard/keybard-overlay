//! Port of tests/test_board_layout.py: bounded definitions, fragment geometry and whole
//! profile reads. (test_common_encoded_behaviors_and_unknown_values is in model.rs.)

mod common;

use common::{FakeDevice, fragment_definition, lzma_alone};
use keybard_overlay_core::board_layout::{
    decode_definition, decode_definition_with_limit, geometry_from_definition,
};
use keybard_overlay_core::model::Keycode;
use keybard_overlay_core::protocol::{Error, SvalReader, allowed_length};
use serde_json::{Value, json};

/// Payloads Python's lzma module wrote (FORMAT_ALONE): fragment_definition() at preset 9
/// (a 64 MiB dictionary), and 1 MiB + 1 and exactly 1 MiB of spaces.
fn python_payload(line: usize) -> Vec<u8> {
    let hex = include_str!("fixtures/python-lzma-alone.txt")
        .lines()
        .nth(line)
        .unwrap()
        .trim();
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn hw(values: &[(u8, usize)]) -> Vec<u8> {
    values.iter().flat_map(|&(v, n)| vec![v; n]).collect()
}

#[test]
fn test_definition_uses_firmware_lzma_alone_with_large_dictionary() {
    let definition = fragment_definition();
    let payload = python_payload(0);
    assert_eq!(
        u32::from_le_bytes(payload[1..5].try_into().unwrap()),
        64 << 20
    );
    assert_eq!(decode_definition(&payload).unwrap(), definition);
    // lzma-rs output too (the test fakes use it).
    let ours = lzma_alone(definition.to_string().as_bytes());
    assert_eq!(decode_definition(&ours).unwrap(), definition);
    let mut xz = Vec::new();
    lzma_rs::xz_compress(&mut &b"{}"[..], &mut xz).unwrap();
    let mut extra = payload.clone();
    extra.extend_from_slice(b"extra");
    for bad in [
        &payload[..payload.len() - 1],
        &extra[..],
        b"invalid",
        &xz[..],
    ] {
        assert!(
            decode_definition(bad).is_err(),
            "{:?}",
            &bad[..10.min(bad.len())]
        );
    }
}

#[test]
fn test_bounded_definition_and_matrix_validation() {
    let error = decode_definition_with_limit(&lzma_alone(&[b' '; 101]), 100).unwrap_err();
    assert!(error.contains("oversized"), "{error}");
    // The real bound, on Python-written streams: one byte over is refused as oversized;
    // exactly 1 MiB passes the bound (and then fails as JSON).
    assert_eq!(
        decode_definition(&python_payload(1)).unwrap_err(),
        "Incomplete or oversized board definition"
    );
    assert_eq!(
        decode_definition(&python_payload(2)).unwrap_err(),
        "Invalid compressed board definition"
    );
    for value in [
        json!([]),
        json!({}),
        json!({"matrix": {"rows": 6, "cols": 10}}),
    ] {
        let error = decode_definition(&lzma_alone(value.to_string().as_bytes())).unwrap_err();
        assert_eq!(error, "Expected a Svalboard 10×6 matrix definition");
    }
}

#[test]
fn test_geometry_defaults_and_saved_options() {
    let mut definition = fragment_definition();
    let automatic = geometry_from_definition(&definition, &[255; 10], &[255; 10]).unwrap();
    assert_eq!(automatic.len(), 60);
    let spots: std::collections::BTreeSet<(u64, u64)> = automatic
        .iter()
        .map(|k| (k.x.to_bits(), k.y.to_bits()))
        .collect();
    assert_eq!(spots.len(), 60);
    let saved = geometry_from_definition(&definition, &[255; 10], &[0; 10]).unwrap();
    assert_eq!(saved.len(), 52);
    assert_eq!(
        automatic
            .iter()
            .filter(|k| k.direction == "second south")
            .count(),
        8
    );
    // Hardware uses ID 40, saved selection uses index 1 (ID 90).
    assert_eq!(
        geometry_from_definition(&definition, &[40; 10], &[1; 10])
            .unwrap()
            .len(),
        60
    );
    for instance in definition["composition"]["instances"]
        .as_array_mut()
        .unwrap()
    {
        instance["allow_override"] = json!(false);
    }
    assert_eq!(
        geometry_from_definition(&definition, &[40; 10], &[1; 10])
            .unwrap()
            .len(),
        52
    );
}

fn with_pointing_slots(definition: &mut Value, allow_override: bool) {
    definition["fragments"]["pointing_none"] = json!({"id": 4});
    definition["fragments"]["pmw3389"] = json!({"id": 6});
    let mut pointing = json!({"hardware_detect": true, "fragment_options": [
        {"fragment": "pointing_none", "matrix_map": [], "default": true},
        {"fragment": "pmw3389", "matrix_map": []}]});
    if !allow_override {
        for option in pointing["fragment_options"].as_array_mut().unwrap() {
            option["allow_override"] = json!(false);
        }
    }
    let instances = definition["composition"]["instances"]
        .as_array_mut()
        .unwrap();
    instances.push(pointing.clone());
    instances.push(pointing);
}

#[test]
fn test_zero_key_pointing_instances() {
    // Firmware with pointing fragments (svalboard/qmk#23): zero-key instances per hand.
    let mut definition = fragment_definition();
    with_pointing_slots(&mut definition, false);
    for hardware in [[255, 255], [6, 6], [6, 4]] {
        let mut state = vec![255; 10];
        state.extend_from_slice(&hardware);
        let keys = geometry_from_definition(&definition, &state, &[255; 12]).unwrap();
        assert_eq!(keys.len(), 60, "{hardware:?}");
    }
    let mut missing = definition.clone();
    missing["composition"]["instances"][10]["fragment_options"][0]
        .as_object_mut()
        .unwrap()
        .remove("matrix_map");
    let error = geometry_from_definition(&missing, &[255; 12], &[255; 12]).unwrap_err();
    assert!(error.contains("matrix map"), "{error}");
}

#[test]
fn test_pointing_slot_settling_mid_load_does_not_abort() {
    // 0x18 reads 0xFF for a pointing slot until the module probe settles.
    let device = FakeDevice::new();
    {
        let mut s = device.s();
        let mut definition = fragment_definition();
        with_pointing_slots(&mut definition, true);
        s.definition = definition;
        s.hardware = vec![255; 12];
        s.selections = hw(&[(255, 10), (9, 2)]); // a stray byte in a slot that has no keys
    }
    let mut reader = SvalReader::new(device.boxed());
    let uid = device.uid();
    let d = device.clone();
    let profile = reader
        .read_profile(
            uid,
            &mut |message| {
                if message.contains("labels") {
                    d.s().hardware = hw(&[(255, 10), (6, 1), (4, 1)]);
                }
            },
            false,
        )
        .unwrap();
    assert_eq!(profile.keys.len(), 60);
    // A change in a slot that has keys still aborts the load.
    device.s().hardware = vec![255; 12];
    let d = device.clone();
    let error = reader
        .read_profile(
            uid,
            &mut |message| {
                if message.contains("labels") {
                    d.s().selections = hw(&[(0, 10), (9, 2)]);
                }
            },
            false,
        )
        .unwrap_err();
    assert_eq!(
        error,
        Error::Protocol("Cluster selection changed during loading; reload".into())
    );
}

#[test]
fn test_bad_fragment_metadata_never_produces_partial_geometry() {
    let original = fragment_definition();
    let mut cases = Vec::new();
    let mut wrong = original.clone();
    wrong["composition"]["instances"][1]["fragment_options"][0]["fragment"] = json!([]);
    cases.push(wrong);
    let mut wrong = original.clone();
    wrong["composition"]["instances"][0]["matrix_map"] = json!([[20, 0]]);
    cases.push(wrong);
    let mut wrong = original.clone();
    wrong["composition"]["instances"][0]["matrix_map"] = json!([[1, 0]]);
    cases.push(wrong);
    for definition in &cases {
        assert!(geometry_from_definition(definition, &[255; 10], &[255; 10]).is_err());
    }
    assert!(geometry_from_definition(&original, &[], &[]).is_err());
    assert!(geometry_from_definition(&original, &[255; 10], &[9; 10]).is_err());
}

#[test]
fn test_complete_profile_reads_all_layers_labels_and_behaviors() {
    let device = FakeDevice::new();
    {
        let mut s = device.s();
        let mut definition = fragment_definition();
        definition["customKeycodes"] = json!([{"name": "Pointer mode", "shortName": "Pointer"}]);
        s.definition = definition;
        s.hardware = vec![255; 10];
        s.selections = vec![255; 10];
        s.keycodes[..6].copy_from_slice(&[0x5700, 0x7700, 0x7E40, 0x4128, 0x2104, 1]);
        *s.keycodes.last_mut().unwrap() = 0x5223;
    }
    let mut reader = SvalReader::new(device.boxed());
    let (_, uid) = reader.info().unwrap();
    let profile = reader.read_profile(uid, &mut |_| {}, false).unwrap();
    assert_eq!(
        (profile.uid, profile.layers.len(), profile.keys.len()),
        (Some(uid), 32, 60)
    );
    assert!(profile.from_board);
    assert_eq!(profile.layers[31][9][5], Keycode::Code(0x5223));
    assert_eq!(profile.layer_name(2), "Navigation");
    assert_eq!(profile.layer_name(5), "Layer 5");
    assert!(profile.label(&Keycode::Code(0x5700)).contains("tap: Esc"));
    assert!(profile.label(&Keycode::Code(0x5700)).contains("hold: Ctrl"));
    assert_eq!(profile.label(&Keycode::Code(0x7700)), "Macro 0\nGreeting");
    assert_eq!(profile.label(&Keycode::Code(0x7E40)), "Pointer");
    assert_eq!(profile.label(&Keycode::Code(0x4128)), "Enter\nL1 hold");
    for packet in device.writes() {
        assert_eq!(packet.len(), 33);
        if packet[2..6] != [0; 4] {
            assert!(allowed_length(packet[6], packet[7]).is_some());
        }
    }
    let offsets: Vec<u16> = device
        .writes()
        .iter()
        .filter(|p| p[6..8] == [0xFE, 0x12])
        .map(|p| u16::from_be_bytes([p[8], p[9]]))
        .collect();
    assert_eq!(offsets.iter().filter(|&&o| o == 0).count(), 2); // Two identical passes before publishing.
    assert!(*offsets.iter().max().unwrap() > 255); // Byte order tested beyond a single-byte offset.
}

fn commands(device: &FakeDevice) -> Vec<[u8; 2]> {
    device
        .writes()
        .iter()
        .filter(|p| p[2..6] != [0; 4])
        .map(|p| [p[6], p[7]])
        .collect()
}

#[test]
fn test_refresh_reuses_the_definition_but_rereads_keys_and_positions() {
    let device = FakeDevice::new();
    {
        let mut s = device.s();
        s.definition = fragment_definition();
        s.hardware = vec![255; 10];
        s.selections = vec![255; 10];
    }
    let mut reader = SvalReader::new(device.boxed());
    let (_, uid) = reader.info().unwrap();
    // Without a definition read on this connection, a refresh reads it anyway.
    reader.read_profile(uid, &mut |_| {}, true).unwrap();
    assert!(commands(&device).contains(&[0xDF, 0x0E]));
    device.s().writes.clear();
    device.s().keycodes[0] = 0x0005;
    device.s().selections = vec![0; 10];
    let profile = reader.read_profile(uid, &mut |_| {}, true).unwrap();
    let sent = commands(&device);
    assert!(!sent.contains(&[0xDF, 0x0D]));
    assert!(!sent.contains(&[0xDF, 0x0E]));
    assert!(sent.contains(&[0xDF, 0x19])); // Hardware positions can change without new firmware.
    assert_eq!(profile.layers[0][0][0], Keycode::Code(5));
    assert_eq!(profile.keys.len(), 52);
    // A full reload reads the definition again.
    device.s().writes.clear();
    reader.read_profile(uid, &mut |_| {}, false).unwrap();
    assert!(commands(&device).contains(&[0xDF, 0x0E]));
}

#[test]
fn test_unstable_keymap_truncated_definition_and_uid_change_rejected() {
    let device = FakeDevice::new();
    device.s().change_keymap = true;
    let error = SvalReader::new(device.boxed())
        .read_profile(device.uid(), &mut |_| {}, false)
        .unwrap_err();
    assert_eq!(
        error,
        Error::Protocol("Keymap changed during loading; finish editing and reload".into())
    );
    let device = FakeDevice::new();
    device.s().corrupt_chunk = true;
    let error = SvalReader::new(device.boxed())
        .read_profile(device.uid(), &mut |_| {}, false)
        .unwrap_err();
    assert_eq!(
        error,
        Error::Protocol("Truncated board definition chunk".into())
    );
    let device = FakeDevice::new();
    let error = SvalReader::new(device.boxed())
        .read_profile(42, &mut |_| {}, false)
        .unwrap_err();
    assert_eq!(
        error,
        Error::Protocol("Board identity changed during loading".into())
    );
}

#[test]
fn test_geometry_changed_during_read_rejected() {
    let device = FakeDevice::new();
    {
        let mut s = device.s();
        s.definition = fragment_definition();
        s.hardware = vec![255; 10];
        s.selections = vec![255; 10];
    }
    let mut reader = SvalReader::new(device.boxed());
    let d = device.clone();
    let error = reader
        .read_profile(
            device.uid(),
            &mut |message| {
                if message.contains("labels") {
                    d.s().selections = vec![0; 10];
                }
            },
            false,
        )
        .unwrap_err();
    assert_eq!(
        error,
        Error::Protocol("Cluster selection changed during loading; reload".into())
    );
}

#[test]
fn test_cancellation_stops_transfer_and_clears_deadline() {
    let device = FakeDevice::new();
    let d = device.clone();
    let mut reader =
        SvalReader::new(device.boxed()).with_cancelled(move || d.s().writes.len() >= 5);
    assert_eq!(
        reader
            .read_profile(device.uid(), &mut |_| {}, false)
            .unwrap_err(),
        Error::Cancelled
    );
    assert_eq!(device.writes().len(), 5);
    assert_eq!(reader.load_deadline, None);
}

#[test]
fn custom_keycode_and_board_name_validation() {
    for (custom, message) in [
        (json!({"a": 1}), "Invalid custom keycode definitions"),
        (
            json!(vec![json!({"name": "x"}); 65]),
            "Invalid custom keycode definitions",
        ),
        (json!([1]), "Invalid custom keycode definition"),
        (json!([{"name": ""}]), "Invalid custom keycode label"),
        (
            json!([{"shortName": "", "name": "a\u{7}"}]),
            "Invalid custom keycode label",
        ),
    ] {
        let device = FakeDevice::new();
        device.s().definition["customKeycodes"] = custom;
        let error = SvalReader::new(device.boxed())
            .read_profile(device.uid(), &mut |_| {}, false)
            .unwrap_err();
        assert_eq!(error, Error::Value(message.into()));
    }
    let device = FakeDevice::new();
    device.s().definition["customKeycodes"] = json!([{"shortName": "", "name": "Two\nlines"}]);
    device.s().definition["name"] = json!("Bad\u{1}name");
    let profile = SvalReader::new(device.boxed())
        .read_profile(device.uid(), &mut |_| {}, false)
        .unwrap();
    assert_eq!(profile.name, "Svalboard · board");
    assert_eq!(profile.code_labels[&0x7E00], "Two\nlines");
    assert_eq!(profile.code_labels[&0x7E40], "Two\nlines");
}
