//! Fakes shared by the device-layer tests: a Svalboard that answers the Sval wrapper
//! (tests/test_protocol.py's FakeDevice), plus payload builders from test_pointing.py and
//! test_pointing_contacts.py. Nothing here opens a real HID device.
#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use keybard_overlay_core::hid::HidIo;
use keybard_overlay_core::protocol::{
    DEFAULT_LAYER_STATE_FLAG, MODIFIER_STATE_FLAG2, POINTING_CONTACTS, POINTING_MOTION,
};
use serde_json::{Value, json};

pub struct Fake {
    pub writes: Vec<Vec<u8>>,
    pub queue: VecDeque<Vec<u8>>,
    pub client: u32,
    pub expire_once: bool,
    pub foreign: bool,
    pub version: u32,
    pub feature_flags: u8,
    pub feature_flags2: u8,
    /// GET_INFO's fifth feature byte (bit 0: app rules), and the status APP_FOREGROUND answers.
    pub feature_flags5: u8,
    pub app_status: u8,
    /// APP_FOREGROUND STATUS: the layers keys use now and the default layer state.
    pub app_layers: u32,
    pub app_default: u32,
    /// APP_RULES: the record (header and used rules) INFO and READ answer from.
    pub app_record: Vec<u8>,
    /// APP_RULES ops received, in order.
    pub app_rules_ops: Vec<u8>,
    pub mods: u8,
    pub status: u8,
    pub default_mask: u32,
    pub legacy_padding: [u8; 4],
    pub uid: u64,
    pub mask: u32,
    pub layer_count: u8,
    pub keycodes: Vec<u16>,
    pub definition: Value,
    pub hardware: Vec<u8>,
    pub selections: Vec<u8>,
    pub labels: HashMap<u8, BTreeMap<u16, String>>,
    pub dances: HashMap<u16, [u16; 5]>,
    pub compressed: Option<Vec<u8>>,
    pub corrupt_chunk: bool,
    pub change_keymap: bool,
    pub matrix_rows: [u8; 10],
    pub matrix_unsupported: bool,
    /// The board's raw HID report length, and the firmware's definition chunk cap.
    pub size: usize,
    pub chunk_cap: u8,
    /// Ignore writes of another length (as hidraw does) rather than pad them (as Windows does).
    pub strict_size: bool,
    /// Windows hidapi pads a short write to the report length and returns the padded count.
    pub padded_count: bool,
    /// MotionDevice / ContactsDevice: answer 0x2D / 0x2F with these payloads.
    pub motion: Option<Vec<u8>>,
    pub contacts: Option<Vec<u8>>,
    /// DescribedDevice: the report descriptor the binding gives.
    pub descriptor: Option<Vec<u8>>,
    /// `device.write = lambda p: n`: every write returns n and nothing is answered.
    pub write_override: Option<usize>,
    /// Added to every write's count.
    pub write_extra: usize,
    /// `device.read = lambda *args: reply`.
    pub read_override: Option<Vec<u8>>,
}

#[derive(Clone)]
pub struct FakeDevice(pub Arc<Mutex<Fake>>);

pub fn lzma_alone(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    lzma_rs::lzma_compress(&mut &data[..], &mut out).unwrap();
    out
}

impl FakeDevice {
    pub fn new() -> FakeDevice {
        let mut labels = HashMap::new();
        labels.insert(
            0,
            BTreeMap::from([(0, "Base".to_string()), (2, "Navigation".to_string())]),
        );
        labels.insert(1, BTreeMap::from([(0, "Escape dance".to_string())]));
        labels.insert(2, BTreeMap::from([(0, "Greeting".to_string())]));
        FakeDevice(Arc::new(Mutex::new(Fake {
            writes: Vec::new(),
            queue: VecDeque::new(),
            client: 7,
            expire_once: false,
            foreign: false,
            version: 3,
            feature_flags: 0,
            feature_flags2: 0,
            feature_flags5: 0,
            app_status: 0,
            app_layers: 0,
            app_default: 1,
            app_record: vec![0, 0, 0, 0],
            app_rules_ops: Vec::new(),
            mods: 0,
            status: 0,
            default_mask: 1,
            legacy_padding: [0xA5; 4],
            uid: 0x1122334455667788,
            mask: 1 << 31,
            layer_count: 32,
            keycodes: vec![4; 32 * 60],
            definition: json!({"name": "Test Svalboard", "matrix": {"rows": 10, "cols": 6}}),
            hardware: Vec::new(),
            selections: Vec::new(),
            labels,
            dances: HashMap::from([(0, [41, 0xE0, 43, 0, 200])]),
            compressed: None,
            corrupt_chunk: false,
            change_keymap: false,
            matrix_rows: [0; 10],
            matrix_unsupported: false,
            size: 32,
            chunk_cap: 22,
            strict_size: false,
            padded_count: false,
            motion: None,
            contacts: None,
            descriptor: None,
            write_override: None,
            write_extra: 0,
            read_override: None,
        })))
    }

    /// A fake board whose binding gives a report descriptor (DescribedDevice).
    pub fn described(size: usize) -> FakeDevice {
        let device = FakeDevice::new();
        {
            let mut s = device.s();
            s.size = size;
            s.strict_size = true;
            s.descriptor = Some(raw_hid_descriptor(size as u8));
        }
        device
    }

    /// MotionDevice: answers 0x2D with a motion payload.
    pub fn motion() -> FakeDevice {
        let device = FakeDevice::new();
        device.s().motion = Some(motion_payload(1, 16, (1, -5, 7), (1, 300, -2), None));
        device
    }

    /// ContactsDevice: a MotionDevice that also answers 0x2F.
    pub fn contacts(payload: Vec<u8>) -> FakeDevice {
        let device = FakeDevice::motion();
        device.s().contacts = Some(payload);
        device
    }

    pub fn s(&self) -> MutexGuard<'_, Fake> {
        self.0.lock().unwrap()
    }

    pub fn boxed(&self) -> Box<dyn HidIo> {
        Box::new(self.clone())
    }

    pub fn uid(&self) -> u64 {
        self.s().uid
    }

    pub fn writes(&self) -> Vec<Vec<u8>> {
        self.s().writes.clone()
    }
}

fn reply_for(packet: &[u8], size: usize) -> Vec<u8> {
    let mut reply = packet[1..].to_vec();
    reply.resize(size, 0);
    reply
}

fn set_data(reply: &mut Vec<u8>, data: &[u8], size: usize) {
    let mut data = data.to_vec();
    if data.len() < size - 7 {
        data.resize(size - 7, 0);
    }
    reply.truncate(7);
    reply.extend_from_slice(&data);
}

impl Fake {
    fn answer_extra(
        &mut self,
        packet: &[u8],
        command: u8,
        payload: Option<Vec<u8>>,
    ) -> Option<usize> {
        let payload = payload?;
        if packet[6..8] != [0xDF, command] || packet[2..6] == [0; 4] {
            return None;
        }
        self.writes.push(packet.to_vec());
        let mut reply = reply_for(packet, self.size);
        set_data(&mut reply, &payload, self.size);
        self.queue.push_back(reply);
        Some(packet.len())
    }

    fn write_packet(&mut self, packet: &[u8]) -> usize {
        if let Some(n) = self.answer_extra(packet, POINTING_MOTION, self.motion.clone()) {
            return n;
        }
        if let Some(n) = self.answer_extra(packet, POINTING_CONTACTS, self.contacts.clone()) {
            return n;
        }
        self.writes.push(packet.to_vec());
        if self.strict_size && packet.len() - 1 != self.size {
            return packet.len();
        }
        let size = self.size;
        let mut reply = reply_for(packet, size);
        if reply[1..5] == [0; 4] {
            self.client += 1;
            reply[25..29].copy_from_slice(&self.client.to_le_bytes());
            reply[29..31].copy_from_slice(&120u16.to_le_bytes());
        } else if self.expire_once {
            self.expire_once = false;
            reply[5] = 0xFF;
            reply[6] = 1;
        } else if reply[5..7] == [0xDF, 0] {
            reply[7..11].copy_from_slice(&self.version.to_le_bytes());
            reply[11..19].copy_from_slice(&self.uid.to_le_bytes());
            reply[19] = self.feature_flags;
            reply[24] = self.feature_flags2;
            reply[27] = self.feature_flags5;
        } else {
            let (protocol, command) = (reply[5], reply[6]);
            let args = reply[7..].to_vec();
            let mut data: Vec<u8> = Vec::new();
            match (protocol, command) {
                (0xDF, 0x16) => {
                    data.extend_from_slice(&self.mask.to_le_bytes());
                    if self.feature_flags & DEFAULT_LAYER_STATE_FLAG != 0 {
                        data.extend_from_slice(&self.default_mask.to_le_bytes());
                    } else {
                        data.extend_from_slice(&self.legacy_padding);
                    }
                    if self.feature_flags2 & MODIFIER_STATE_FLAG2 != 0 {
                        data.extend_from_slice(&[self.mods, self.status]);
                    } else {
                        data.extend_from_slice(&[0xA5, 0xA5]);
                    }
                }
                (0xDF, 0x0D) | (0xDF, 0x0E) => {
                    if self.compressed.is_none() {
                        self.compressed = Some(lzma_alone(
                            serde_json::to_string(&self.definition).unwrap().as_bytes(),
                        ));
                    }
                    let compressed = self.compressed.as_ref().unwrap();
                    if command == 0x0D {
                        data.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
                    } else {
                        let offset = u16::from_le_bytes([args[0], args[1]]) as usize;
                        let count = args[2].min(self.chunk_cap) as usize;
                        let end = (offset + count).min(compressed.len());
                        let chunk = &compressed[offset.min(end)..end];
                        data.extend_from_slice(&args[..2]);
                        data.push(chunk.len() as u8 - u8::from(self.corrupt_chunk));
                        data.extend_from_slice(chunk);
                    }
                }
                (0xDF, 0x18) | (0xDF, 0x19) => {
                    let values = if command == 0x18 {
                        &self.hardware
                    } else {
                        &self.selections
                    };
                    data.push(values.len() as u8);
                    data.extend_from_slice(values);
                }
                (0xFE, 0x02) => {
                    assert_eq!(args[..2], [3, 0]);
                    data.extend_from_slice(&args[..2]);
                    data.extend_from_slice(&self.matrix_rows);
                    if self.matrix_unsupported {
                        reply[6] = 0xFF;
                    }
                }
                (0xFE, 0x11) => data.push(self.layer_count),
                (0xFE, 0x12) => {
                    let offset = u16::from_be_bytes([args[0], args[1]]) as usize;
                    let count = args[2] as usize;
                    if offset == 0 && self.change_keymap {
                        self.keycodes[0] += 1;
                    }
                    let raw: Vec<u8> = self.keycodes.iter().flat_map(|c| c.to_be_bytes()).collect();
                    data.extend_from_slice(&args[..3]);
                    let end = (offset + count).min(raw.len());
                    data.extend_from_slice(&raw[offset.min(end)..end]);
                }
                (0xDF, 0x1B) => {
                    let (kind, start) = (args[0], u16::from_le_bytes([args[1], args[2]]));
                    let labels = &self.labels[&kind];
                    let found = labels.range(start..).next();
                    data.push(kind);
                    data.push(u8::from(found.is_some()));
                    data.extend_from_slice(&found.map_or(0, |(i, _)| *i).to_le_bytes());
                    let mut label = found.map_or(Vec::new(), |(_, l)| l.as_bytes().to_vec());
                    if label.len() < 16 {
                        label.resize(16, 0);
                    }
                    data.extend_from_slice(&label);
                }
                (0xDF, 0x01) => {
                    let index = u16::from_le_bytes([args[0], args[1]]);
                    data.extend_from_slice(&args[..2]);
                    for c in self.dances[&index] {
                        data.extend_from_slice(&c.to_le_bytes());
                    }
                }
                (0xDF, 0x40) => {
                    if args[0] == 0 {
                        // STATUS: 31 bytes, which a 32-byte report can't carry (status 3).
                        let mut status = vec![0u8; 31];
                        status[1] = if size - 7 >= 31 { self.app_status } else { 3 };
                        status[18..22].copy_from_slice(&self.app_default.to_le_bytes());
                        status[26..30].copy_from_slice(&self.app_layers.to_le_bytes());
                        status.truncate(size - 7);
                        data.extend_from_slice(&status);
                    } else {
                        data.extend_from_slice(&[args[0], self.app_status]);
                        if args[0] == 1 {
                            data.extend_from_slice(&[0xFF, 0]);
                        }
                    }
                }
                (0xDF, 0x41) => {
                    self.app_rules_ops.push(args[0]);
                    if args[0] == 0 {
                        let rec = &self.app_record;
                        if rec.first() == Some(&1) {
                            data.extend_from_slice(&[0, 0, 1, 64, 24, rec[1]]);
                            data.extend_from_slice(&1540u16.to_le_bytes());
                            data.extend_from_slice(&[48, 16]);
                        } else {
                            // Format 2 (an empty record is a board that never stored rules).
                            let used = if rec.len() >= 4 && rec[0] == 2 {
                                rec.len() as u16
                            } else {
                                0
                            };
                            data.extend_from_slice(&[
                                0,
                                0,
                                2,
                                64,
                                12,
                                rec.get(1).copied().unwrap_or(0),
                            ]);
                            data.extend_from_slice(&1792u16.to_le_bytes());
                            data.extend_from_slice(&[48, 16]);
                            data.extend_from_slice(&used.to_le_bytes());
                            data.extend_from_slice(&[64, rec.get(2).copied().unwrap_or(0)]);
                        }
                    } else {
                        let offset = usize::from(u16::from_le_bytes([args[1], args[2]]));
                        let length = usize::from(args[3]);
                        data.extend_from_slice(&[1, 0, args[1], args[2], args[3]]);
                        let mut part = self.app_record.get(offset..).unwrap_or(&[]).to_vec();
                        part.resize(length, 0);
                        data.extend_from_slice(&part);
                    }
                }
                _ => panic!("Unexpected command {protocol:02X}:{command:02X}"),
            }
            set_data(&mut reply, &data, size);
        }
        if self.foreign {
            let mut other = reply.clone();
            other[1..5].copy_from_slice(&9999u32.to_le_bytes());
            self.queue.push_back(other);
        }
        self.queue.push_back(reply);
        if self.padded_count {
            packet.len().max(self.size + 1)
        } else {
            packet.len()
        }
    }
}

impl HidIo for FakeDevice {
    fn write(&mut self, data: &[u8]) -> Result<usize, String> {
        let mut s = self.s();
        if let Some(n) = s.write_override {
            return Ok(n);
        }
        let n = s.write_packet(data);
        Ok(n + s.write_extra)
    }

    fn read_timeout(&mut self, buf: &mut [u8], _timeout_ms: i32) -> Result<usize, String> {
        let mut s = self.s();
        let reply = match &s.read_override {
            Some(reply) => reply.clone(),
            None => s.queue.pop_front().unwrap_or_default(),
        };
        let n = reply.len().min(buf.len());
        buf[..n].copy_from_slice(&reply[..n]);
        Ok(n)
    }

    fn report_descriptor(&mut self) -> Option<Vec<u8>> {
        self.s().descriptor.clone()
    }
}

/// QMK's raw HID report descriptor, with `size`-byte input and output reports.
pub fn raw_hid_descriptor(size: u8) -> Vec<u8> {
    vec![
        0x06, 0x60, 0xFF, 0x09, 0x61, 0xA1, 0x01, 0x09, 0x62, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x95,
        size, 0x75, 0x08, 0x81, 0x02, 0x09, 0x63, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x95, size, 0x75,
        0x08, 0x91, 0x02, 0xC0,
    ]
}

/// Independent fixture: deliberately use fragment IDs unlike option indices.
pub fn fragment_definition() -> Value {
    let instances: Vec<Value> = (0..10)
        .map(|r| {
            if r == 0 || r == 5 {
                json!({"fragment": "thumb", "matrix_map": (0..6).map(|c| json!([r, c])).collect::<Vec<_>>()})
            } else {
                json!({"fragment_options": [
                    {"fragment": "five", "matrix_map": (0..5).map(|c| json!([r, c])).collect::<Vec<_>>()},
                    {"fragment": "six", "matrix_map": (0..6).map(|c| json!([r, c])).collect::<Vec<_>>(), "default": true}
                ]})
            }
        })
        .collect();
    json!({
        "name": "Svalboard", "matrix": {"rows": 10, "cols": 6},
        "fragment_schema_version": 1,
        "fragments": {"five": {"id": 40}, "six": {"id": 90}, "thumb": {"id": 5}},
        "composition": {"instances": instances},
    })
}

/// format, modes, ms, left block, right block, axis: what follows the 0x2D echo.
/// ext=(reader, left_cpi, right_cpi) appends the per-reader extension.
pub fn motion_payload(
    modes: u8,
    ms: u8,
    left: (u8, i16, i16),
    right: (u8, i16, i16),
    ext: Option<(u8, u16, u16)>,
) -> Vec<u8> {
    let hand = |(flags, dx, dy): (u8, i16, i16)| {
        let mut out = vec![flags];
        out.extend_from_slice(&dx.to_le_bytes());
        out.extend_from_slice(&dy.to_le_bytes());
        out.extend_from_slice(&[0; 5]);
        out
    };
    let mut out = vec![1, modes, ms];
    out.extend(hand(left));
    out.extend(hand(right));
    out.push(0);
    if let Some((reader, left_cpi, right_cpi)) = ext {
        out.push(reader);
        out.extend_from_slice(&left_cpi.to_le_bytes());
        out.extend_from_slice(&right_cpi.to_le_bytes());
    }
    out
}

/// motion_payload() with every default.
pub fn motion_default() -> Vec<u8> {
    motion_payload(0, 16, (0, 0, 0), (0, 0, 0), None)
}

/// One contact for contacts_payload: id, x, y, and the flags (tip and conf default on).
#[derive(Clone, Copy)]
pub struct C {
    pub id: u8,
    pub x: u32,
    pub y: u32,
    pub tip: bool,
    pub conf: bool,
    pub right: bool,
    pub out: bool,
}

pub fn c(id: u8, x: u32, y: u32) -> C {
    C {
        id,
        x,
        y,
        tip: true,
        conf: true,
        right: false,
        out: false,
    }
}

/// What follows the 0x2F echo, packed as the firmware packs it (ptp.c, sval_ptp_contacts).
pub fn contacts_payload(flags: u8, contacts: &[C], length: usize) -> Vec<u8> {
    let mut out = vec![0u8; length];
    out[0] = 1;
    out[1] = flags;
    out[3] = contacts.len() as u8;
    for (i, c) in contacts.iter().enumerate() {
        let o = 4 + 4 * i;
        out[o] = (c.id & 15)
            | if c.tip { 0x10 } else { 0 }
            | if c.conf { 0x20 } else { 0 }
            | if c.right { 0x40 } else { 0 }
            | if c.out { 0x80 } else { 0 };
        out[o + 1..o + 4].copy_from_slice(&(c.x | (c.y << 12)).to_le_bytes()[..3]);
    }
    out
}

/// A board whose two pointing slots read "no pointing module" (id 4) at first.
pub fn late_pointing_device() -> FakeDevice {
    let device = FakeDevice::new();
    {
        let mut s = device.s();
        let mut definition = fragment_definition();
        let fragments = definition["fragments"].as_object_mut().unwrap();
        fragments.insert(
            "pointing_none".into(),
            json!({"id": 4, "kle": [], "widget": {"kind": "pointing", "module": "none", "w": 2.5, "h": 2.5}}),
        );
        fragments.insert(
            "pmw3389".into(),
            json!({"id": 6, "kle": [], "widget": {"kind": "pointing", "module": "trackball", "sensor": "pmw3389", "w": 2.5, "h": 2.5}}),
        );
        for side in ["left", "right"] {
            definition["composition"]["instances"]
                .as_array_mut()
                .unwrap()
                .push(json!({
                    "hardware_detect": true,
                    "fragment_options": [
                        {"fragment": "pointing_none", "matrix_map": [], "default": true},
                        {"fragment": "pmw3389", "matrix_map": []}],
                    "id": format!("{side}_pointing"),
                }));
        }
        s.definition = definition;
        s.hardware = [vec![255; 10], vec![4, 4]].concat();
        s.selections = vec![255; 12];
    }
    device
}
