//! Decode bounded firmware definitions and select populated Svalboard positions.
//! Port of `keybard_host/device/board_layout.py`.

use std::collections::{BTreeSet, HashSet};
use std::io::{self, Write};

use serde_json::Value;

use crate::geometry::{Fragment, KEYS, Key, compose, json_eq_int, json_int, keys_for_positions};

pub const MAX_DEFINITION_BYTES: usize = 1024 * 1024;
/// The decoder's memory limit, as Python's `memlimit`.
const MEMLIMIT: usize = 128 * 1024 * 1024;

const INCOMPLETE: &str = "Incomplete or oversized board definition";
const INVALID: &str = "Invalid compressed board definition";

/// Collects decoded bytes, refusing more than `cap`.
struct CappedWriter {
    out: Vec<u8>,
    cap: usize,
    overflow: bool,
}

impl Write for CappedWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.out.len() + buf.len() > self.cap {
            self.overflow = true;
            return Err(io::Error::other("oversized"));
        }
        self.out.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Decodes a firmware definition: LZMA "alone" format, at most [`MAX_DEFINITION_BYTES`]
/// of JSON, the stream complete with nothing after it, and a Svalboard 10 x 6 matrix.
pub fn decode_definition(payload: &[u8]) -> Result<Value, String> {
    decode_definition_with_limit(payload, MAX_DEFINITION_BYTES)
}

/// [`decode_definition`] with another output bound (tests use a small one).
pub fn decode_definition_with_limit(payload: &[u8], max_bytes: usize) -> Result<Value, String> {
    let raw = decompress(payload, max_bytes)?;
    let definition: Value = serde_json::from_slice(&raw).map_err(|_| INVALID.to_string())?;
    let matrix_ok = definition
        .get("matrix")
        .and_then(Value::as_object)
        .is_some_and(|m| {
            m.len() == 2 && json_eq_int(m.get("rows"), 10) && json_eq_int(m.get("cols"), 6)
        });
    if !definition.is_object() || !matrix_ok {
        return Err("Expected a Svalboard 10×6 matrix definition".to_string());
    }
    Ok(definition)
}

fn decompress(payload: &[u8], max_bytes: usize) -> Result<Vec<u8>, String> {
    // The dictionary buffer only grows as output is written, so capping it at the output
    // bound keeps memory bounded however large a dictionary the header claims.
    let options = lzma_rs::decompress::Options {
        unpacked_size: lzma_rs::decompress::UnpackedSize::ReadFromHeader,
        memlimit: Some(MEMLIMIT.min(max_bytes + 1)),
        allow_incomplete: false,
    };
    let mut writer = CappedWriter {
        out: Vec::new(),
        cap: max_bytes,
        overflow: false,
    };
    let mut input: &[u8] = payload;
    // The payload is the board's: never let a decoder bug take the worker thread down.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        lzma_rs::lzma_decompress_with_options(&mut input, &mut writer, &options)
    }));
    match result {
        Err(_) => Err(INVALID.to_string()),
        Ok(Err(error)) => {
            if writer.overflow {
                return Err(INCOMPLETE.to_string());
            }
            Err(match error {
                // Ran out of input (or memory budget, i.e. output): not a complete stream.
                lzma_rs::error::Error::HeaderTooShort(_) => INCOMPLETE,
                lzma_rs::error::Error::IoError(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                    INCOMPLETE
                }
                lzma_rs::error::Error::LzmaError(m)
                    if m.contains("too short") || m.contains("memory limit") =>
                {
                    INCOMPLETE
                }
                _ => INVALID,
            }
            .to_string())
        }
        Ok(Ok(())) => {
            if writer.overflow || writer.out.len() > max_bytes || !input.is_empty() {
                return Err(INCOMPLETE.to_string());
            }
            Ok(writer.out)
        }
    }
}

/// Indices of fragment instances that add no keys, e.g. a pointing module slot.
///
/// Their 0x18 byte reads 0xFF until the module probe settles, so they never
/// affect the layout and are left out of any before/after comparison.
pub fn keyless_instances(definition: &Value) -> HashSet<usize> {
    let mut keyless = HashSet::new();
    let Some(instances) = composition_instances(definition) else {
        return keyless;
    };
    for (index, instance) in instances.iter().enumerate() {
        let Some(map) = instance.as_object() else {
            continue;
        };
        let options: Vec<&Value> = if map.contains_key("fragment") {
            vec![instance]
        } else {
            match map.get("fragment_options") {
                Some(Value::Array(a)) => a.iter().collect(),
                _ => continue,
            }
        };
        if !options.is_empty()
            && options.iter().all(|o| {
                o.is_object()
                    && o.get("matrix_map")
                        .is_some_and(|m| m.as_array().is_some_and(Vec::is_empty))
            })
        {
            keyless.insert(index);
        }
    }
    keyless
}

/// `(definition.get("composition") or {}).get("instances")` when it is a list.
pub(crate) fn composition_instances(definition: &Value) -> Option<&Vec<Value>> {
    definition.get("composition")?.get("instances")?.as_array()
}

/// The keys of a board: Keybard's composition of its selected fragments, or the
/// schematic default for older definitions.
pub fn geometry_from_definition(
    definition: &Value,
    hardware: &[u8],
    selections: &[u8],
) -> Result<Vec<Key>, String> {
    let has = |k: &str| definition.get(k).is_some();
    if !has("fragment_schema_version") && !has("fragments") {
        // Older definitions lack fragments. This remains explicitly a schematic.
        return Ok(KEYS.clone());
    }
    if !json_eq_int(definition.get("fragment_schema_version"), 1) {
        return Err("Unsupported Svalboard fragment schema".to_string());
    }
    let fragments = definition.get("fragments").and_then(Value::as_object);
    let composition = definition.get("composition").and_then(Value::as_object);
    let (Some(fragments), Some(composition)) = (fragments, composition) else {
        return Err("Invalid fragment definition".to_string());
    };
    let instances = match composition.get("instances") {
        Some(Value::Array(a)) if (1..=21).contains(&a.len()) => a,
        _ => return Err("Invalid fragment instance count".to_string()),
    };
    if hardware.len() != instances.len() || selections.len() != instances.len() {
        return Err("Fragment state does not match board definition".to_string());
    }
    let mut positions: BTreeSet<(u8, u8)> = BTreeSet::new();
    // (kle, placement, matrix_map) per keyed instance, for Keybard's composition.
    let mut selected: Vec<Fragment> = Vec::new();
    let keyless = keyless_instances(definition);
    let fragment_named = |name: Option<&Value>| {
        name.and_then(Value::as_str)
            .and_then(|n| fragments.get(n))
            .filter(|f| f.is_object())
    };
    for (index, instance) in instances.iter().enumerate() {
        let Some(map) = instance.as_object() else {
            return Err("Invalid fragment instance".to_string());
        };
        if keyless.contains(&index) {
            continue; // no keys, so neither its hardware byte nor a stray selection matters
        }
        let mut option = instance;
        if !map.contains_key("fragment") {
            let options = match map.get("fragment_options") {
                Some(Value::Array(a))
                    if !a.is_empty()
                        && a.iter().all(|o| {
                            o.is_object() && o.get("fragment").is_some_and(Value::is_string)
                        }) =>
                {
                    a
                }
                _ => return Err("Invalid fragment options".to_string()),
            };
            let detected = options.iter().find(|o| {
                hardware[index] != 255
                    && fragment_named(o.get("fragment"))
                        .is_some_and(|f| json_eq_int(f.get("id"), i64::from(hardware[index])))
            });
            if let Some(detected) =
                detected.filter(|_| map.get("allow_override") == Some(&Value::Bool(false)))
            {
                option = detected;
            } else if selections[index] != 255 {
                let Some(saved) = options.get(selections[index] as usize) else {
                    return Err("Invalid saved fragment selection".to_string());
                };
                option = saved; // EEPROM stores option index, not fragment ID.
            } else if let Some(detected) = detected {
                option = detected;
            } else {
                option = options
                    .iter()
                    .find(|o| o.get("default") == Some(&Value::Bool(true)))
                    .unwrap_or(&options[0]);
            }
        }
        let Some(fragment) = fragment_named(option.get("fragment")) else {
            return Err("Unknown selected fragment".to_string());
        };
        let Some(Value::Array(matrix_map)) = option.get("matrix_map") else {
            // [] is a zero-key fragment, e.g. a pointing module
            return Err("Missing selected fragment matrix map".to_string());
        };
        let mut map_positions = Vec::new();
        for position in matrix_map {
            let pair = position.as_array().filter(|p| p.len() == 2);
            let values = pair.map(|p| (json_int(&p[0]), json_int(&p[1])));
            let Some((Some(row), Some(col))) = values else {
                return Err("Invalid fragment matrix position".to_string());
            };
            if !((0..10).contains(&row) && (0..6).contains(&col)) {
                return Err("Invalid fragment matrix position".to_string());
            }
            let pos = (row as u8, col as u8);
            if !positions.insert(pos) {
                return Err("Overlapping fragment matrix positions".to_string());
            }
            map_positions.push(pos);
        }
        let kle = fragment.get("kle").cloned().unwrap_or(Value::Null);
        let placement = option.get("placement").cloned().unwrap_or(Value::Null);
        selected.push((kle, placement, map_positions));
    }
    // Lay the keys out as Keybard does when every fragment has its KLE; else the schematic.
    if selected
        .iter()
        .all(|(kle, placement, _)| kle.is_array() && placement.is_object())
        && let Ok(keys) = compose(&selected)
    {
        return Ok(keys);
    }
    keys_for_positions(&positions)
}
