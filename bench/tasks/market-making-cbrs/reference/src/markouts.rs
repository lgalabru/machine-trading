//! What its own fills earned: each step's change of position is a fill (the
//! bot never takes), marked out `horizon_slots` later against the oracle.
//! A maker whose fills haven't been run over can show more size; one whose
//! fills are, keeps it small.

/// The most fills waiting for their markout: a fill a step at most, and a
/// step is at least a slot, so the horizon's forty slots hold forty; more
/// are left unmarked.
const PENDING_MAX: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Markouts {
    horizon_slots: u64,
    /// (slot, signed size, oracle) of fills not yet marked out, oldest at
    /// `head`.
    pending: [(u64, f64, f64); PENDING_MAX],
    head: usize,
    len: usize,
    /// Marked-out fills: their count, and their size-weighted markout sum
    /// (bp times base units) and size.
    count: u32,
    markout_bps_size: f64,
    size: f64,
    last_position: Option<f64>,
}

impl Markouts {
    pub fn new(horizon_slots: u64) -> Self {
        assert!(horizon_slots > 0);
        Self {
            horizon_slots,
            pending: [(0, 0.0, 0.0); PENDING_MAX],
            head: 0,
            len: 0,
            count: 0,
            markout_bps_size: 0.0,
            size: 0.0,
            last_position: None,
        }
    }

    /// Record this step's fill, if the position moved, and mark out the
    /// fills `horizon_slots` old.
    pub fn step(&mut self, slot: u64, position: f64, oracle: f64) {
        assert!(oracle > 0.0);
        let filled = position - self.last_position.unwrap_or(position);
        self.last_position = Some(position);
        if filled.abs() > 1e-9 && self.len < PENDING_MAX {
            self.pending[(self.head + self.len) % PENDING_MAX] = (slot, filled, oracle);
            self.len += 1;
        }
        while self.len > 0 {
            let (at, size, then) = self.pending[self.head];
            if at + self.horizon_slots > slot {
                break;
            }
            self.head = (self.head + 1) % PENDING_MAX;
            self.len -= 1;
            let markout_bps = (oracle / then - 1.0) * 10_000.0 * size.signum();
            self.count += 1;
            self.markout_bps_size += markout_bps * size.abs();
            self.size += size.abs();
        }
    }

    /// Its fills' size-weighted markout, bp, once `at_least` are marked out.
    pub fn mean_bps(&self, at_least: u32) -> Option<f64> {
        (self.count >= at_least && self.size > 0.0).then(|| self.markout_bps_size / self.size)
    }

    pub fn holds(&self) -> bool {
        self.len <= PENDING_MAX && self.head < PENDING_MAX && self.size >= 0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fill_is_marked_out_at_its_horizon() {
        let mut markouts = Markouts::new(40);
        markouts.step(0, 0.0, 100.0);
        markouts.step(1, 2.0, 100.0);
        assert_eq!(markouts.mean_bps(1), None, "not yet");
        markouts.step(41, 2.0, 101.0);
        // Bought at 100, the oracle at 101 forty slots on: +100 bp.
        assert!((markouts.mean_bps(1).unwrap() - 100.0).abs() < 1e-9);
    }
}
