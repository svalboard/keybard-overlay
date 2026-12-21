//! Pointing devices in the overlay: a scripted demo for review without a board.
//! Port of `keybard_host/host_pointing.py`.
//!
//! The overlay draws the devices and the sniper and boost pills itself (Keybard's
//! PointingOverlayLayer); the Host only forwards the board's POINTING_MOTION (0x2D).
//! Motion reads are JSON values in the shape `device/protocol.py` parses from 0x2D.

use std::f64::consts::PI;

use serde_json::{Value, json};

/// Counts per mm of trackball surface the demo reports, as a sensor at the default
/// CPI would; the demo reports no CPI, so the overlay assumes the same default
/// (DEFAULT_TRACKBALL_CPI in Keybard's src/components/pointing-viz/ball-gearing.ts).
pub const DEFAULT_TRACKBALL_CPI: f64 = 800.0;
pub const TRACKBALL_COUNTS_PER_MM: f64 = DEFAULT_TRACKBALL_CPI / 25.4;

/// A Velocity Scroll curve.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Curve {
    pub dead_mm: f64,
    pub gain: f64,
    pub exponent: f64,
    pub max_nps: f64,
}

impl Curve {
    pub fn to_json(self) -> Value {
        json!({"deadMm": self.dead_mm, "gain": self.gain, "exponent": self.exponent, "maxNps": self.max_nps})
    }
}

/// Velocity Scroll's build-time defaults (velocity_scroll.h), for the demo: a board reports its own.
pub const VELOCITY_BALL: Curve = Curve {
    dead_mm: 0.8,
    gain: 12.0,
    exponent: 1.5,
    max_nps: 60.0,
};
pub const VELOCITY_PAD: Curve = Curve {
    dead_mm: 1.5,
    gain: 16.0,
    exponent: 1.5,
    max_nps: 60.0,
};

/// Python's `round(x)`: to the nearest integer, ties to even.
fn round_int(x: f64) -> i64 {
    x.round_ties_even() as i64
}

/// Python's `round(x, 2)`, closely: to two decimals, ties to even.
fn round2(x: f64) -> f64 {
    (x * 100.0).round_ties_even() / 100.0
}

/// Signed notches/s for an offset along one axis (the firmware's sval_vs_speed).
pub fn velocity_speed(curve: Curve, offset_mm: f64) -> f64 {
    let past = offset_mm.abs() - curve.dead_mm;
    if past <= 0.0 {
        return 0.0;
    }
    let nps = curve
        .max_nps
        .min(curve.gain * (past / 10.0).powf(curve.exponent));
    if offset_mm < 0.0 { -nps } else { nps }
}

/// The demo trackball's offset in mm at t seconds (Keybard's velocityPath for a trackball).
pub fn velocity_path(t: f64) -> (f64, f64) {
    let u = t.rem_euclid(9.0) / 9.0;
    let y = 34.0 * (0.62 * (u * 2.0 * PI).cos() + 0.18 * (u * 4.0 * PI).sin());
    let x = 34.0 * 0.16 * (u * 3.0 * PI + 0.6).sin();
    (x, y)
}

fn still() -> Value {
    json!({"valid": true, "scrolling": false, "touchValid": false, "fingers": 0,
           "dx": 0, "dy": 0, "touchX": 0, "touchY": 0})
}

fn moving(dx: i64, dy: i64) -> Value {
    let mut hand = still();
    hand["dx"] = json!(dx);
    hand["dy"] = json!(dy);
    hand
}

/// --demo-velocity: Velocity Scroll held on the right trackball, its offset moving.
pub fn demo_velocity(t: f64, dt: f64) -> Value {
    let (x0, y0) = velocity_path(t - dt);
    let (x1, y1) = velocity_path(t);
    let right = moving(
        round_int((x1 - x0) * TRACKBALL_COUNTS_PER_MM),
        round_int((y1 - y0) * TRACKBALL_COUNTS_PER_MM),
    );
    let state = json!({
        "held": true, "padHand": null, "axisLock": false, "lockedAxis": "none",
        "offsetMm": {"x": round2(x1), "y": round2(y1)},
        "speedNps": {"h": round2(velocity_speed(VELOCITY_BALL, x1)),
                     "v": round2(-velocity_speed(VELOCITY_BALL, y1))},
        "ball": VELOCITY_BALL.to_json(), "pad": VELOCITY_PAD.to_json(),
    });
    json!({"sniper": false, "boost": false, "elapsedMs": (dt * 1000.0) as i64,
           "left": still(), "right": right, "velocityScroll": state})
}

/// A scripted POINTING_MOTION value: the right trackball rolls, sniper on (as parsed from 0x2D).
/// With velocity: Velocity Scroll held on it instead (demo_velocity).
pub fn demo_motion(t: f64, dt: f64, velocity: bool) -> Value {
    if velocity {
        return demo_velocity(t, dt);
    }
    let u = t.rem_euclid(8.0);
    let env = if std::env::var_os("KBO_STEADY").is_some() {
        1.0
    } else {
        ((u - 0.7) / 0.7).clamp(0.0, 1.0) * (1.0 - ((u - 5.6) / 1.0).clamp(0.0, 1.0))
    };
    let vx = 1.25 * ((0.9 * t).sin() + 0.55 * (2.1 * t + 1.0).sin()) * env;
    let vy = 1.25 * ((0.7 * t + 0.3).cos() + 0.45 * (1.7 * t).sin()) * env;
    let counts = dt * 22.0 * TRACKBALL_COUNTS_PER_MM;
    json!({"sniper": true, "boost": false, "elapsedMs": (dt * 1000.0) as i64,
           "left": still(), "right": moving(round_int(vx * counts), round_int(vy * counts))})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_demo_motion_shape() {
        let m = demo_motion(3.0, 0.016, false);
        assert!(
            m["sniper"] == json!(true)
                && m["right"]["valid"] == json!(true)
                && m["left"]["valid"] == json!(true)
        );
        assert_eq!(m["left"]["dx"], json!(0));
        assert!(m.get("velocityScroll").is_none());
    }

    #[test]
    fn test_demo_velocity_shape() {
        let m = demo_motion(0.0, 0.016, true);
        let v = &m["velocityScroll"];
        assert!(v["held"] == json!(true) && v["padHand"].is_null() && m["sniper"] == json!(false));
        assert!(v["offsetMm"]["y"].as_f64().unwrap() > 10.0); // starts away from the anchor, toward the user
        assert!(v["speedNps"]["v"].as_f64().unwrap() < 0.0); // which scrolls down
        assert_eq!(v["ball"]["maxNps"], json!(60.0));
    }

    #[test]
    fn demo_motion_matches_python_values() {
        // From the Python: demo_motion(3.0, .016) and demo_motion(0.0, .016, velocity=True).
        let m = demo_motion(3.0, 0.016, false);
        assert_eq!(
            (&m["right"]["dx"], &m["right"]["dy"], &m["elapsedMs"]),
            (&json!(12), &json!(-16), &json!(16))
        );
        let v = demo_motion(0.0, 0.016, true);
        assert_eq!(
            v["velocityScroll"]["offsetMm"],
            json!({"x": 3.07, "y": 21.08})
        );
        assert_eq!(
            v["velocityScroll"]["speedNps"],
            json!({"h": 1.3, "v": -34.66})
        );
        assert_eq!(
            (&v["right"]["dx"], &v["right"]["dy"]),
            (&json!(191), &json!(4))
        );
        // t, demo (dt .016) dx, dy, velocity (dt .033) dx, dy, offset x, y, speed h, v
        let table: &[(f64, i64, i64, i64, i64, f64, f64, f64, f64)] = &[
            (0.5, 0, 0, 3, 2, 4.91, 23.74, 3.16, -41.7),
            (1.3, 7, 8, -2, -14, 5.03, 18.92, 3.3, -29.26),
            (2.7, 12, -14, -6, -22, -1.53, -10.11, -0.24, 10.78),
            (4.4, -16, -8, 3, 8, -4.79, -21.88, -3.02, 36.73),
            (6.1, -1, -4, 5, 8, 3.52, -4.42, 1.71, 2.61),
            (7.9, 0, 0, -5, 11, 2.85, 9.05, 1.12, -8.99),
            (12.3, -6, -7, -4, -13, -4.31, -20.19, -2.49, 32.4),
        ];
        for &(t, dx, dy, vdx, vdy, ox, oy, h, sv) in table {
            let a = demo_motion(t, 0.016, false);
            let b = demo_motion(t, 0.033, true);
            assert_eq!(
                (a["right"]["dx"].as_i64(), a["right"]["dy"].as_i64()),
                (Some(dx), Some(dy)),
                "{t}"
            );
            assert_eq!(
                (b["right"]["dx"].as_i64(), b["right"]["dy"].as_i64()),
                (Some(vdx), Some(vdy)),
                "{t}"
            );
            assert_eq!(
                b["velocityScroll"]["offsetMm"],
                json!({"x": ox, "y": oy}),
                "{t}"
            );
            assert_eq!(
                b["velocityScroll"]["speedNps"],
                json!({"h": h, "v": sv}),
                "{t}"
            );
        }
    }

    #[test]
    fn velocity_speed_has_a_dead_zone_and_a_cap() {
        assert_eq!(velocity_speed(VELOCITY_BALL, 0.5), 0.0);
        assert!(velocity_speed(VELOCITY_BALL, -5.0) < 0.0);
        assert_eq!(velocity_speed(VELOCITY_BALL, 1000.0), 60.0);
    }
}
