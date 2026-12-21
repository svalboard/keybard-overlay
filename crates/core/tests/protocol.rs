//! Port of tests/test_protocol.py: the wrapper, the lease, the allowlist and report sizes.

mod common;

use std::sync::{Arc, Mutex};

use common::{FakeDevice, raw_hid_descriptor};
use keybard_overlay_core::hid::DeviceInfo;
use keybard_overlay_core::protocol::{
    DEFAULT_LAYER_STATE_FLAG, Error, LayerSnapshot, MODIFIER_STATE_FLAG2, Modifiers, READ_COMMANDS,
    SvalReader, allowed_length, candidates, device_report_size, report_size_from_descriptor,
};

fn reader(device: &FakeDevice) -> SvalReader {
    SvalReader::new(device.boxed())
}

fn mods(shift: bool, caps_lock: bool, altgr: bool) -> Option<Modifiers> {
    Some(Modifiers {
        shift,
        caps_lock,
        altgr,
    })
}

#[test]
fn test_info_and_unsigned_mask() {
    let device = FakeDevice::new();
    let mut reader = reader(&device);
    assert_eq!(reader.info().unwrap(), (3, device.uid()));
    assert_eq!(reader.layer_state().unwrap(), 1 << 31);
    assert!(
        device
            .writes()
            .iter()
            .all(|p| p.len() == 33 && p[0] == 0 && p[1] == 0xDD)
    );
}

#[test]
fn test_default_layer_capability_and_legacy_padding() {
    let device = FakeDevice::new();
    let mut reader = reader(&device);
    for version in [2, 3] {
        device.s().version = version;
        for padding in [[0; 4], [0xFF; 4], [2, 0, 0, 0]] {
            device.s().legacy_padding = padding;
            reader.info().unwrap();
            assert_eq!(
                reader.layer_snapshot().unwrap(),
                LayerSnapshot::new(1 << 31, None)
            );
        }
    }
    device.s().feature_flags = DEFAULT_LAYER_STATE_FLAG | 8;
    reader.info().unwrap();
    for default in [0, 1, 4, (1 << 31) | 2, 0xFFFF_FFFF] {
        device.s().default_mask = default;
        assert_eq!(
            reader.layer_snapshot().unwrap(),
            LayerSnapshot::new(1 << 31, Some(default))
        );
    }
    // A fresh handshake must clear capabilities after a firmware downgrade.
    device.s().feature_flags = 0;
    reader.info().unwrap();
    assert_eq!(reader.layer_snapshot().unwrap().default, None);
}

#[test]
fn test_shift_and_caps_lock_come_from_the_board() {
    let device = FakeDevice::new();
    let mut reader = reader(&device);
    reader.info().unwrap();
    assert_eq!(reader.layer_snapshot().unwrap().modifiers, None); // Not advertised: trailing bytes are ignored.
    device.s().feature_flags2 = MODIFIER_STATE_FLAG2;
    reader.info().unwrap();
    // (HID mods, status) -> shift, capsLock. Status bit 0 Caps Word, bit 1 Caps Lock LED.
    for (m, status, shift, caps) in [
        (0, 0, false, false),
        (0x02, 0, true, false),
        (0x20, 0, true, false),
        (0x01 | 0x04 | 0x08, 0, false, false),
        (0, 2, false, true),
        (0, 1, false, true),
        (0, 3, false, false),
        (0x02, 1, true, true),
    ] {
        {
            let mut s = device.s();
            s.mods = m;
            s.status = status;
        }
        assert_eq!(
            reader.layer_snapshot().unwrap().modifiers,
            mods(shift, caps, false),
            "{m} {status}"
        );
    }
    // Right Alt (0x40) is AltGr, with or without Shift.
    for (m, shift) in [(0x40, false), (0x42, true)] {
        {
            let mut s = device.s();
            s.mods = m;
            s.status = 0;
        }
        assert_eq!(
            reader.layer_snapshot().unwrap().modifiers,
            mods(shift, false, true),
            "{m}"
        );
    }
    device.s().feature_flags2 = 0; // A downgrade drops it on the next handshake.
    reader.info().unwrap();
    assert_eq!(reader.layer_snapshot().unwrap().modifiers, None);
}

#[test]
fn modifiers_serialize_with_the_web_keys() {
    let snapshot = LayerSnapshot {
        active: 1,
        default: None,
        modifiers: mods(true, false, true),
    };
    assert_eq!(
        serde_json::to_string(&snapshot.modifiers).unwrap(),
        r#"{"shift":true,"capsLock":false,"altgr":true}"#
    );
}

#[test]
fn test_pressed_matrix_covers_both_hands_chords_and_release() {
    let device = FakeDevice::new();
    let mut reader = reader(&device);
    device.s().matrix_rows[0] = 0b100001;
    device.s().matrix_rows[9] = 0b100010;
    assert_eq!(
        reader
            .pressed_keys()
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>(),
        [(0, 0), (0, 5), (9, 1), (9, 5)]
    );
    device.s().matrix_rows = [0; 10];
    assert!(reader.pressed_keys().unwrap().is_empty());
    for args in [[1u8, 0], [3, 1], [0, 0]] {
        assert!(matches!(
            reader.read(0x02, &args, 0xFE),
            Err(Error::Value(_))
        ));
    }
    device.s().matrix_rows[0] = 0x80;
    let error = reader.pressed_keys().unwrap_err();
    assert!(
        error.is_protocol() && error.to_string().contains("column bits"),
        "{error}"
    );
}

/// Stronger than the Python test: every protocol, every command and every argument length
/// up to the largest report. Only the allowlist's exact (command, length) pairs get through.
#[test]
fn no_request_outside_the_allowlist_reaches_the_device() {
    let device = FakeDevice::new();
    let mut reader = reader(&device);
    for protocol in 0..=255u8 {
        for command in 0..=255u8 {
            for length in 0..=8usize {
                if allowed_length(protocol, command) == Some(length) {
                    continue;
                }
                assert_eq!(
                    reader
                        .read(command, &vec![0; length], protocol)
                        .unwrap_err(),
                    Error::Value(
                        "Command or argument length is outside the trainer read allowlist".into()
                    )
                );
            }
        }
    }
    assert!(device.writes().is_empty());
    // Only the matrix read at row zero, whatever its two argument bytes say otherwise.
    for a in 0..=255u8 {
        for b in [0u8, 1, 0xFF] {
            if [a, b] != [3, 0] {
                assert_eq!(
                    reader.read(0x02, &[a, b], 0xFE).unwrap_err(),
                    Error::Value("Only the read-only switch matrix at row zero is allowed".into())
                );
            }
        }
    }
    assert!(device.writes().is_empty());
    // The allowlist holds reads only: no VIA setter (0x03 set keycode, 0x05 set buffer,
    // 0x07-0x09 lighting, 0x0D-0x0F macro writes, 0x13 set buffer) and no Sval setter.
    let allowed: Vec<(u8, u8)> = READ_COMMANDS
        .iter()
        .flat_map(|(p, cs)| cs.iter().map(move |(c, _)| (*p, *c)))
        .collect();
    assert_eq!(
        allowed,
        [
            (0xDF, 0x00),
            (0xDF, 0x01),
            (0xDF, 0x0D),
            (0xDF, 0x0E),
            (0xDF, 0x16),
            (0xDF, 0x18),
            (0xDF, 0x19),
            (0xDF, 0x1B),
            (0xDF, 0x2D),
            (0xDF, 0x2F),
            (0xFE, 0x02),
            (0xFE, 0x11),
            (0xFE, 0x12)
        ]
    );
}

/// Every packet a whole profile read sends is a lease bootstrap or an allowlisted read.
#[test]
fn a_whole_profile_read_sends_only_allowlisted_reads() {
    let device = FakeDevice::new();
    device.s().definition = common::fragment_definition();
    device.s().hardware = vec![255; 10];
    device.s().selections = vec![255; 10];
    device.s().keycodes[..2].copy_from_slice(&[0x5700, 0x7700]);
    let mut reader = reader(&device);
    let (_, uid) = reader.info().unwrap();
    reader.read_profile(uid, &mut |_| {}, false).unwrap();
    reader.layer_snapshot().unwrap();
    reader.pressed_keys().unwrap();
    let writes = device.writes();
    assert!(writes.len() > 100);
    for packet in writes {
        assert_eq!(packet[1], 0xDD);
        if packet[2..6] == [0; 4] {
            continue; // bootstrap: [0xDD][0:4][nonce:20], nothing else
        }
        let length = allowed_length(packet[6], packet[7]).expect("an allowlisted command");
        assert!(
            packet[8 + length..].iter().all(|&b| b == 0),
            "only the allowed argument bytes"
        );
    }
}

#[test]
fn test_foreign_replies_ignored() {
    let device = FakeDevice::new();
    device.s().foreign = true;
    assert_eq!(reader(&device).info().unwrap(), (3, device.uid()));
}

#[test]
fn test_expired_lease_rebootstraps_and_retries() {
    let device = FakeDevice::new();
    let mut reader = reader(&device);
    reader.info().unwrap();
    let first_id = reader.client_id;
    device.s().expire_once = true;
    assert_eq!(reader.layer_state().unwrap(), device.s().mask);
    assert_ne!(reader.client_id, first_id);
}

#[test]
fn test_renews_before_quantized_ttl() {
    let now = Arc::new(Mutex::new(0.0));
    let device = FakeDevice::new();
    let clock = now.clone();
    let mut reader = SvalReader::new(device.boxed()).with_clock(move || *clock.lock().unwrap());
    reader.info().unwrap();
    let first_id = reader.client_id;
    *now.lock().unwrap() = 51.0;
    reader.layer_state().unwrap();
    assert_ne!(reader.client_id, first_id);
}

#[test]
fn test_short_write_and_short_report_rejected() {
    let device = FakeDevice::new();
    device.s().write_override = Some(1);
    let error = reader(&device).info().unwrap_err();
    assert_eq!(error, Error::Protocol("Incomplete HID write".into()));
    let device = FakeDevice::new();
    device.s().read_override = Some(vec![0xDD]);
    let error = reader(&device).info().unwrap_err();
    assert_eq!(error, Error::Protocol("Malformed HID report length".into()));
}

#[test]
fn test_timeout_is_bounded() {
    let now = Arc::new(Mutex::new(0.0f64));
    let device = FakeDevice::new();
    device.s().read_override = Some(Vec::new());
    let clock = now.clone();
    let error = SvalReader::new(device.boxed())
        .with_clock(move || {
            let mut t = clock.lock().unwrap();
            *t += 0.05;
            *t
        })
        .info()
        .unwrap_err();
    assert_eq!(
        error,
        Error::Protocol("Svalboard response timed out".into())
    );
    assert!(*now.lock().unwrap() < 1.0);
}

#[test]
fn test_unrecognized_protocol_rejected() {
    let device = FakeDevice::new();
    device.s().version = 999;
    assert_eq!(
        reader(&device).info().unwrap_err().to_string(),
        "Sval protocol 999 is not supported"
    );
}

fn info(path: &[u8], vendor_id: u16, product_id: u16, usage_page: u16, usage: u16) -> DeviceInfo {
    DeviceInfo {
        path: path.to_vec(),
        vendor_id,
        product_id,
        product_string: Some("Svalboard".into()),
        usage_page,
        usage,
        ..DeviceInfo::default()
    }
}

#[test]
fn test_multiple_boards_and_custom_usb_ids_are_discovered() {
    let left = info(b"left", 0x303A, 0x4044, 0xFF61, 0x62);
    let devices = [
        left.clone(),
        left,
        info(b"right", 0x303A, 0x4045, 0xFF61, 0x62),
        info(b"main", 0x303A, 0x4049, 0xFF61, 0x62),
        info(b"custom", 0xCAFE, 0x1234, 0xFF61, 0x62),
        info(b"mouse", 0x303A, 0x4044, 1, 2),
    ];
    let paths: Vec<Vec<u8>> = candidates(&devices).into_iter().map(|d| d.path).collect();
    assert_eq!(
        paths,
        [
            b"left".to_vec(),
            b"right".to_vec(),
            b"main".to_vec(),
            b"custom".to_vec()
        ]
    );
}

#[test]
fn test_only_sval_usage_is_enumerated() {
    let devices = [
        info(b"sval", 0, 0, 0xFF61, 0x62),
        info(b"raw-hid", 0, 0, 0xFF60, 0x61),
        info(b"keyboard", 0, 0, 1, 6),
        info(b"pointer", 0, 0, 1, 2),
    ];
    let paths: Vec<Vec<u8>> = candidates(&devices).into_iter().map(|d| d.path).collect();
    assert_eq!(paths, [b"sval".to_vec()]);
}

#[test]
fn test_descriptor_gives_32_or_64() {
    assert_eq!(
        report_size_from_descriptor(&raw_hid_descriptor(32)),
        Some(32)
    );
    assert_eq!(
        report_size_from_descriptor(&raw_hid_descriptor(64)),
        Some(64)
    );
}

#[test]
fn test_unusable_descriptor_gives_none() {
    assert_eq!(report_size_from_descriptor(b""), None);
    // No output report
    let d = raw_hid_descriptor(32);
    assert_eq!(report_size_from_descriptor(&d[..d.len() - 3]), None);
    // Too small for the protocol
    assert_eq!(report_size_from_descriptor(&raw_hid_descriptor(8)), None);
}

#[test]
fn test_binding_without_descriptor_support() {
    assert_eq!(device_report_size(FakeDevice::new().boxed().as_mut()), None);
    assert_eq!(
        device_report_size(FakeDevice::described(64).boxed().as_mut()),
        Some(64)
    );
}

fn packets(device: &FakeDevice, protocol: u8, command: u8) -> Vec<Vec<u8>> {
    device
        .writes()
        .into_iter()
        .filter(|p| p[6..8] == [protocol, command])
        .collect()
}

#[test]
fn test_64_byte_board_from_descriptor_reads_whole_profile() {
    for cap in [22, 54] {
        let device = FakeDevice::described(64);
        device.s().chunk_cap = cap;
        let mut reader = reader(&device);
        assert_eq!(reader.report_size, Some(64));
        let (_, uid) = reader.info().unwrap();
        let profile = reader.read_profile(uid, &mut |_| {}, false).unwrap();
        assert_eq!(profile.layers.len(), 32);
        assert!(device.writes().iter().all(|p| p.len() == 65));
        let keymap = packets(&device, 0xFE, 0x12);
        // 32 layers x 120 bytes in 54-byte chunks, read twice to check it is stable
        assert_eq!(keymap.len(), 2 * (32 * 120usize).div_ceil(54));
        assert_eq!(keymap[0][10], 54);
        assert_eq!(u16::from_be_bytes([keymap[1][8], keymap[1][9]]), 54);
        let chunks = packets(&device, 0xDF, 0x0E);
        assert_eq!(chunks[0][10], 54);
        let compressed = device.s().compressed.clone().unwrap();
        assert_eq!(chunks.len(), compressed.len().div_ceil(cap as usize));
    }
}

#[test]
fn test_32_byte_board_from_descriptor() {
    let device = FakeDevice::described(32);
    let mut reader = reader(&device);
    let (_, uid) = reader.info().unwrap();
    reader.read_profile(uid, &mut |_| {}, false).unwrap();
    assert!(device.writes().iter().all(|p| p.len() == 33));
    assert_eq!(packets(&device, 0xFE, 0x12)[0][10], 22);
}

#[test]
fn test_probe_finds_64_without_descriptor() {
    let device = FakeDevice::new();
    device.s().size = 64;
    device.s().strict_size = true;
    let mut reader = reader(&device);
    assert_eq!(reader.report_size, None);
    reader.info().unwrap();
    assert_eq!(reader.report_size, Some(64));
    // The 32-byte bootstrap went unanswered; the 64-byte one was answered
    let lengths: Vec<usize> = device.writes().iter().map(Vec::len).collect();
    assert_eq!(lengths[..2], [33, 65]);
    assert!(lengths[1..].iter().all(|&n| n == 65));
    reader.layer_state().unwrap();
    assert_eq!(device.writes().last().unwrap().len(), 65);
}

#[test]
fn test_probe_keeps_32_and_padding_boards_answer_at_32() {
    for size in [32, 64] {
        let device = FakeDevice::new();
        device.s().size = size; // Windows pads a 32-byte write to the report length
        let mut reader = reader(&device);
        reader.info().unwrap();
        assert_eq!(reader.report_size, Some(size));
        let writes = device.writes();
        assert_eq!(writes[0].len(), 33);
        assert!(writes[1..].iter().all(|p| p.len() == size + 1));
    }
}

#[test]
fn test_windows_padded_write_count_is_a_complete_write() {
    // hidapi on Windows returns the padded length (65) for any write to a 64-byte board.
    let device = FakeDevice::described(64);
    device.s().strict_size = false;
    device.s().padded_count = true;
    let mut reader = reader(&device);
    let (_, uid) = reader.info().unwrap();
    reader.read_profile(uid, &mut |_| {}, false).unwrap();
    // More than was asked for is still a complete write.
    let device = FakeDevice::new();
    device.s().write_extra = 32;
    assert_eq!(
        SvalReader::new(device.boxed())
            .with_report_size(32)
            .info()
            .unwrap(),
        (3, device.uid())
    );
}

#[test]
fn test_probe_moves_on_when_the_write_count_shows_another_size() {
    let device = FakeDevice::new();
    device.s().size = 64;
    device.s().padded_count = true;
    let mut reader = reader(&device);
    reader.info().unwrap();
    assert_eq!(reader.report_size, Some(64));
    // The 33-byte write came back as 65, so the probe went straight to 64 bytes.
    let lengths: Vec<usize> = device.writes().iter().map(Vec::len).collect();
    assert_eq!(lengths[..2], [33, 65]);
}

#[test]
fn test_reply_of_the_wrong_length_rejected() {
    let device = FakeDevice::new();
    device.s().size = 64;
    let error = SvalReader::new(device.boxed())
        .with_report_size(32)
        .info()
        .unwrap_err();
    assert_eq!(error, Error::Protocol("Malformed HID report length".into()));
}
