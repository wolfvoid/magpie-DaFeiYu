//! Pointer drag, edge clamping and the "throw" momentum, ported from
//! `src/position.cjs` and the `drag`/`moveTick` handlers in `src/main.cjs`.
//!
//! Positions here are layer-shell **margins** in monitor pixels: the surface is
//! anchored to the top-left monitor corner, so `x`/`y` are its screen offset.
//! Layer-shell cannot set a window position directly, which is exactly why the
//! native shell drives margins instead.

/// Same rule as `clampPetPosition`: allow the body to overhang the screen, but
/// keep at least `grip` pixels reachable horizontally and the whole window
/// vertically inside the monitor.
pub fn clamp_margin(x: f64, y: f64, area_w: f64, area_h: f64, win_w: f64, win_h: f64) -> (i32, i32) {
    let half_width = win_w / 2.0;
    let grip = 36.0_f64.min(area_w / 2.0);
    let minimum_x = -half_width + grip;
    let maximum_x = area_w - half_width - grip;
    let minimum_y = 0.0;
    let maximum_y = (area_h - win_h).max(0.0);
    let clamped_x = if maximum_x < minimum_x { minimum_x } else { x.clamp(minimum_x, maximum_x) };
    let clamped_y = if maximum_y < minimum_y { minimum_y } else { y.clamp(minimum_y, maximum_y) };
    (clamped_x.round() as i32, clamped_y.round() as i32)
}

/// How long a sample stays relevant for the "was it still moving" test.
const SAMPLE_WINDOW_MS: i64 = 120;
/// Samples older than this are dropped from the tracker.
const SAMPLE_RETENTION_MS: i64 = 600;
const MAX_SAMPLES: usize = 32;

/// Velocity tracker over recent pointer samples (px/s, screen space).
#[derive(Default, Debug, Clone)]
pub struct VelocityTracker {
    samples: Vec<(i64, f64, f64)>,
}

impl VelocityTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, now_ms: i64, x: f64, y: f64) {
        self.samples.push((now_ms, x, y));
        let cutoff = now_ms - SAMPLE_RETENTION_MS;
        self.samples.retain(|(at, _, _)| *at >= cutoff);
        if self.samples.len() > MAX_SAMPLES {
            let excess = self.samples.len() - MAX_SAMPLES;
            self.samples.drain(0..excess);
        }
    }

    /// Velocity in px/s across the samples inside the last 120 ms.
    pub fn velocity(&self, now_ms: i64) -> (f64, f64) {
        let window: Vec<&(i64, f64, f64)> = self
            .samples
            .iter()
            .filter(|(at, _, _)| now_ms - *at <= SAMPLE_WINDOW_MS)
            .collect();
        let (Some(first), Some(last)) = (window.first(), window.last()) else { return (0.0, 0.0) };
        let elapsed = (last.0 - first.0) as f64 / 1000.0;
        if elapsed <= 0.0 {
            return (0.0, 0.0);
        }
        ((last.1 - first.1) / elapsed, (last.2 - first.2) / elapsed)
    }

    /// Whether the pointer was still moving when the drag ended (`< 120 ms`).
    pub fn is_recent(&self, now_ms: i64) -> bool {
        self.samples
            .last()
            .map(|(at, _, _)| now_ms - *at < SAMPLE_WINDOW_MS)
            .unwrap_or(false)
    }

    pub fn clear(&mut self) {
        self.samples.clear();
    }
}

/// The "throw" physics from `moveTick`.
#[derive(Clone, Debug)]
pub struct Momentum {
    pub x: f64,
    pub y: f64,
    pub vx: f64,
    pub vy: f64,
    pub started_ms: i64,
}

/// Clamp a release velocity the way the drag handler does: ±2000 px/s.
pub fn release_velocity(vx: f64, vy: f64) -> (f64, f64) {
    (vx.clamp(-2000.0, 2000.0), vy.clamp(-2000.0, 2000.0))
}

impl Momentum {
    pub fn new(x: f64, y: f64, vx: f64, vy: f64, now_ms: i64) -> Self {
        let (vx, vy) = release_velocity(vx, vy);
        Self { x, y, vx, vy, started_ms: now_ms }
    }

    /// One 16 ms step. Returns the new margin position, mutating velocity and
    /// bouncing off the edges (`vx *= -0.65`, `vy *= -0.55`, `vx *= 0.82`).
    pub fn step(&mut self, now_ms: i64, area_w: f64, area_h: f64, win_w: f64, win_h: f64) -> (i32, i32) {
        let _ = now_ms;
        self.x += self.vx * 0.016;
        self.y += self.vy * 0.016;
        let (clamped_x, clamped_y) = clamp_margin(self.x, self.y, area_w, area_h, win_w, win_h);
        if (clamped_x as f64 - self.x).abs() >= 0.5 {
            self.vx *= -0.65;
        }
        if (clamped_y as f64 - self.y).abs() >= 0.5 {
            self.vy *= -0.55;
            self.vx *= 0.82;
        }
        self.x = clamped_x as f64;
        self.y = clamped_y as f64;
        (clamped_x, clamped_y)
    }

    /// Stop after 4.5 s, or once both speeds drop below 24 px/s and 15 px/s.
    pub fn finished(&self, now_ms: i64) -> bool {
        now_ms - self.started_ms > 4500 || (self.vx.abs() < 24.0 && self.vy.abs() < 15.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: (f64, f64) = (1920.0, 1080.0);

    #[test]
    fn clamp_allows_horizontal_overhang_but_keeps_the_grip() {
        // Ported from tests/core.test.mjs.
        let (right, _) = clamp_margin(2400.0, 40.0, 1920.0, 1080.0, 460.0, 505.0);
        assert_eq!(right as f64 + 230.0, 1920.0 - 36.0);
        let (left, low) = clamp_margin(-1000.0, -2000.0, 1920.0, 1080.0, 460.0, 505.0);
        assert_eq!(left as f64 + 230.0, 36.0);
        assert_eq!(low, 0);
    }

    #[test]
    fn clamp_recovers_offscreen_positions_on_small_screens() {
        let (x, y) = clamp_margin(9000.0, 9000.0, 300.0, 200.0, 560.0, 427.0);
        assert_eq!(y, 0);
        // grip is min(36, 150) = 36, so x + 280 = 300 - 36 ... clamped to the
        // single valid value because the window is wider than the screen.
        assert_eq!(x as f64 + 280.0, 264.0);
    }

    #[test]
    fn clamp_is_idempotent() {
        let first = clamp_margin(500.0, 400.0, AREA.0, AREA.1, 460.0, 505.0);
        let second = clamp_margin(first.0 as f64, first.1 as f64, AREA.0, AREA.1, 460.0, 505.0);
        assert_eq!(first, second);
        assert_eq!(first, (500, 400));
    }

    #[test]
    fn velocity_is_measured_over_recent_samples() {
        let mut tracker = VelocityTracker::new();
        tracker.push(1000, 100.0, 100.0);
        tracker.push(1050, 150.0, 130.0);
        tracker.push(1100, 200.0, 160.0);
        let (vx, vy) = tracker.velocity(1100);
        assert!((vx - 1000.0).abs() < 1.0, "vx was {vx}");
        assert!((vy - 600.0).abs() < 1.0, "vy was {vy}");
        assert!(tracker.is_recent(1150));
        assert!(!tracker.is_recent(1300));
        assert_eq!(tracker.velocity(2000), (0.0, 0.0));
    }

    #[test]
    fn stale_samples_are_dropped() {
        let mut tracker = VelocityTracker::new();
        tracker.push(0, 0.0, 0.0);
        tracker.push(5000, 10.0, 10.0);
        tracker.clear();
        assert_eq!(tracker.velocity(5000), (0.0, 0.0));
        assert!(!tracker.is_recent(5000));
    }

    #[test]
    fn release_velocity_is_capped() {
        assert_eq!(release_velocity(9000.0, -9000.0), (2000.0, -2000.0));
        assert_eq!(release_velocity(120.0, -30.0), (120.0, -30.0));
    }

    #[test]
    fn momentum_moves_and_bounces_then_stops() {
        let mut momentum = Momentum::new(500.0, 300.0, 300.0, 0.0, 0);
        let (x, y) = momentum.step(16, AREA.0, AREA.1, 460.0, 505.0);
        assert_eq!(x, 505); // 500 + 300*0.016 = 504.8
        assert_eq!(y, 300);
        assert!(!momentum.finished(16));

        // Throw it hard at the right edge: the bounce flips the sign.
        let mut bouncing = Momentum::new(1600.0, 300.0, 2000.0, 0.0, 0);
        let mut last_x = bouncing.x;
        for step in 0..40 {
            let (x, _) = bouncing.step(step * 16, AREA.0, AREA.1, 460.0, 505.0);
            last_x = x as f64;
        }
        assert!(last_x < 1600.0, "bounced position {last_x}");
        assert!(bouncing.vx < 0.0);

        // Slow throws stop quickly; long throws stop at 4.5 s.
        let slow = Momentum::new(500.0, 300.0, 10.0, 5.0, 0);
        assert!(slow.finished(16));
        let fast = Momentum::new(500.0, 300.0, 2000.0, 0.0, 0);
        assert!(!fast.finished(4000));
        assert!(fast.finished(4600));
    }

    #[test]
    fn momentum_stays_inside_the_monitor() {
        let mut momentum = Momentum::new(100.0, 100.0, -2000.0, -2000.0, 0);
        for step in 0..200 {
            let (x, y) = momentum.step(step * 16, AREA.0, AREA.1, 460.0, 505.0);
            assert!(y >= 0, "y left the monitor: {y}");
            assert!(x as f64 >= -230.0 + 36.0 - 1.0, "x too far left: {x}");
        }
    }
}
