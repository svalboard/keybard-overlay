//! When a board's reader reads the layer state (0x16) and the switch matrix (0x02).
//! Port of `keybard_host/device/schedule.py`.
//!
//! Each read is a Raw HID round trip, about 50-110 us of CPU on Windows. Reading both
//! every 8 ms is 250 exchanges a second per board, all the time, whether or not
//! anything shows the result. The plan says what is needed now:
//!
//! * held: something shows this board's held keys (the overlay on screen with
//!   "Highlight held keys" on, or a Keybard page polling the Overlay): read the
//!   layer and the matrix together, fast.
//! * watch: held keys aren't shown, but which board is in use matters (more than
//!   one board, following the one in use): sample the matrix with the layer, slowly.
//! * neither: the layer only, slowly.
//!
//! Separately, layer: the overlay shows this board's layer (on screen, or a page drawing
//! it). The layer is then read as fast as held keys would be, matrix or not, so turning
//! Highlight held keys off never slows layer changes.
//!
//! The rate adapts: FAST right after any change (a layer change, a held key, a key
//! let go), and while anything is held. After SETTLE seconds without a change it
//! backs off, doubling the interval each read, to the plan's ceiling: HELD_IDLE
//! while held keys or the layer are shown, IDLE otherwise. So an idle overlay shows a layer
//! change within IDLE (plus one round trip), and a key held on a shown board is
//! read within HELD_IDLE after a quiet spell, then every FAST.

use std::collections::BTreeSet;

use crate::protocol::LayerSnapshot;

pub const FAST: f64 = 0.008;
/// Shown held keys after a quiet spell: about one display frame.
pub const HELD_IDLE: f64 = 0.016;
/// Nothing shows held keys: about 4 reads a second, so a layer change shows within ~250 ms.
pub const IDLE: f64 = 0.25;
/// Seconds without a change before backing off from FAST.
pub const SETTLE: f64 = 0.5;

/// Pressed matrix positions, (row, col).
pub type Positions = BTreeSet<(u8, u8)>;

/// Pure timing for one connection's state reads; the clock is passed in.
#[derive(Clone, Debug)]
pub struct PollScheduler {
    pub held: bool,
    pub watch: bool,
    pub layer: bool,
    pub interval: f64,
    /// The first read is due at once.
    pub next_at: f64,
    pub last_change: f64,
    /// (layer snapshot, pressed positions) of the last read.
    pub last: Option<(LayerSnapshot, Option<Positions>)>,
    /// watch only: when the next matrix sample is due.
    pub matrix_next: f64,
}

impl PollScheduler {
    pub fn new(now: f64) -> Self {
        PollScheduler {
            held: true,
            watch: false,
            layer: true,
            interval: FAST,
            next_at: now,
            last_change: now,
            last: None,
            matrix_next: now,
        }
    }

    pub fn ceiling(&self) -> f64 {
        if self.held || self.layer {
            HELD_IDLE
        } else {
            IDLE
        }
    }

    pub fn wants_matrix(&self) -> bool {
        self.held || self.watch
    }

    /// Whether this read includes the matrix: every read while held keys are shown;
    /// while watching, every IDLE (every read while a key is held), however fast the layer is read.
    pub fn reads_matrix(&self, now: f64) -> bool {
        self.held || (self.watch && now >= self.matrix_next)
    }

    /// Apply a new plan. Starting to show held keys or the layer reads at once, and fast.
    /// `layer` None defaults to held (held keys are only shown with the layer).
    pub fn set_plan(&mut self, held: bool, watch: bool, now: f64, layer: Option<bool>) {
        let layer = layer.unwrap_or(held);
        if (held, watch, layer) == (self.held, self.watch, self.layer) {
            return;
        }
        let started =
            (held && !self.held) || (layer && !self.layer) || (watch && !self.watch && !self.held);
        if watch && !self.watch {
            self.matrix_next = now;
        }
        self.held = held;
        self.watch = watch;
        self.layer = layer;
        if !self.wants_matrix()
            && let Some(last) = self.last.as_mut()
        {
            // Matrix no longer read: forget it, so the next sample is compared fresh.
            last.1 = None;
        }
        if started {
            self.interval = FAST;
            self.next_at = now;
            self.last_change = now;
        } else {
            self.interval = self.interval.min(self.ceiling());
            self.next_at = self.next_at.min(now + self.interval);
        }
    }

    /// Read at once (a layout was just read), without changing the rate.
    pub fn read_now(&mut self, now: f64) {
        self.next_at = self.next_at.min(now);
    }

    pub fn due(&self, now: f64) -> bool {
        now >= self.next_at
    }

    /// Record one read (positions None when the matrix wasn't read) and schedule the next.
    /// Returns whether anything changed.
    pub fn done(
        &mut self,
        snapshot: LayerSnapshot,
        positions: Option<Positions>,
        now: f64,
    ) -> bool {
        let previous = self.last.take();
        let any_held = positions.as_ref().is_some_and(|p| !p.is_empty());
        let changed = match &previous {
            None => false,
            Some((prev_snapshot, prev_positions)) => {
                snapshot != *prev_snapshot
                    || matches!((&positions, prev_positions), (Some(now_p), Some(prev_p)) if now_p != prev_p)
            }
        };
        if positions.is_some() && !self.held {
            self.matrix_next = if any_held { now } else { now + IDLE };
        }
        // A read without the matrix keeps the last sample to compare the next one with.
        let kept = match (positions, previous) {
            (Some(p), _) => Some(p),
            (None, None) => None,
            (None, Some((_, prev))) => prev,
        };
        self.last = Some((snapshot, kept));
        if changed || any_held {
            self.last_change = now;
        }
        if changed || any_held || now - self.last_change < SETTLE {
            self.interval = FAST;
        } else {
            self.interval = self.ceiling().min(self.interval * 2.0);
        }
        self.next_at = now + self.interval;
        changed
    }
}
