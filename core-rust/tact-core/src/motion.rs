//! Pure-offline spring dynamics and cubic-bezier easing curves.
//!
//! Aligned with the Interact® (`interact.asecond0.com`) motion specification:
//! - `SNAPPY` (`stiffness: 480, damping: 34, mass: 0.7`): rapid candidate/pill tracking.
//! - `GENTLE` (`stiffness: 280, damping: 30, mass: 0.9`): navigation & segmented controls.
//! - `SOFT` (`stiffness: 190, damping: 25, mass: 0.9`): ambient returns.
//! - `ease_out_interact`: exact `cubic-bezier(0.22, 1.0, 0.36, 1.0)`.
//!
//! Zero heap allocations, zero external dependencies, velocity-preserving retargeting.

/// Physical spring configuration `(stiffness, damping, mass)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpringParams {
    pub stiffness: f32,
    pub damping: f32,
    pub mass: f32,
}

impl SpringParams {
    /// Rapid, crisp spring for candidate selection pills & immediate UI feedback.
    pub const SNAPPY: Self = Self {
        stiffness: 480.0,
        damping: 34.0,
        mass: 0.7,
    };

    /// Balanced spring for sidebar navigation pills, segmented sliders & switches.
    pub const GENTLE: Self = Self {
        stiffness: 280.0,
        damping: 30.0,
        mass: 0.9,
    };

    /// Soft ambient spring for gentle returns.
    pub const SOFT: Self = Self {
        stiffness: 190.0,
        damping: 25.0,
        mass: 0.9,
    };
}

/// 1D damped harmonic oscillator with velocity-preserving mid-flight retargeting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring1D {
    value: f32,
    velocity: f32,
    target: f32,
    params: SpringParams,
}

impl Spring1D {
    /// Construct a settled spring already resting at `value`.
    pub const fn new_settled(value: f32, params: SpringParams) -> Self {
        Self {
            value,
            velocity: 0.0,
            target: value,
            params,
        }
    }

    /// Current simulated position.
    #[inline]
    pub const fn value(&self) -> f32 {
        self.value
    }

    /// Current target position.
    #[inline]
    pub const fn target(&self) -> f32 {
        self.target
    }

    /// Current velocity in units/sec.
    #[inline]
    pub const fn velocity(&self) -> f32 {
        self.velocity
    }

    /// Returns `true` when both position error and velocity are within rest thresholds.
    #[inline]
    pub fn is_settled(&self) -> bool {
        (self.value - self.target).abs() < 0.002 && self.velocity.abs() < 0.02
    }

    /// Update the target while preserving current position and velocity for seamless interruption.
    #[inline]
    pub fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    /// Snap immediately to `value` with zero velocity (used when Reduced Motion is active).
    #[inline]
    pub fn snap(&mut self, value: f32) {
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
    }

    /// Advance the spring by `dt_secs`, clamped to `<= 0.100s` and subdivided into `<= 0.004s`
    /// semi-implicit Euler substeps for unconditional numerical stability.
    ///
    /// Returns `true` if the spring is still actively animating, or `false` once settled.
    pub fn step(&mut self, dt_secs: f32) -> bool {
        if self.is_settled() {
            self.value = self.target;
            self.velocity = 0.0;
            return false;
        }

        let dt = dt_secs.clamp(0.0, 0.100);
        if dt <= 0.0 {
            return true;
        }

        const MAX_SUBSTEP: f32 = 0.004;
        let substeps = ((dt / MAX_SUBSTEP).ceil() as u32).max(1);
        let h = dt / (substeps as f32);
        let k = self.params.stiffness;
        let c = self.params.damping;
        let inv_m = if self.params.mass > 1e-5 {
            1.0 / self.params.mass
        } else {
            1.0
        };

        for _ in 0..substeps {
            let acc = (-k * (self.value - self.target) - c * self.velocity) * inv_m;
            self.velocity += acc * h;
            self.value += self.velocity * h;
        }

        if self.is_settled() {
            self.value = self.target;
            self.velocity = 0.0;
            false
        } else {
            true
        }
    }
}

/// Evaluate Interact® `--ease-out`: `cubic-bezier(0.22, 1.0, 0.36, 1.0)`.
///
/// Solves `x(u) = t` via 4 Newton-Raphson iterations and returns `y(u)`.
pub fn ease_out_interact(t: f32) -> f32 {
    let tc = t.clamp(0.0, 1.0);
    if tc <= 0.0 {
        return 0.0;
    }
    if tc >= 1.0 {
        return 1.0;
    }

    const X1: f32 = 0.22;
    const Y1: f32 = 1.0;
    const X2: f32 = 0.36;
    const Y2: f32 = 1.0;

    // Horner coefficients for cubic Bezier B(u) with P0=0, P3=1:
    // B(u) = ((a*u + b)*u + c)*u
    let ax = 3.0 * X1 - 3.0 * X2 + 1.0;
    let bx = 3.0 * X2 - 6.0 * X1;
    let cx = 3.0 * X1;

    let mut u = tc;
    for _ in 0..4 {
        let x = ((ax * u + bx) * u + cx) * u - tc;
        let dx = (3.0 * ax * u + 2.0 * bx) * u + cx;
        if dx.abs() < 1e-6 {
            break;
        }
        u = (u - x / dx).clamp(0.0, 1.0);
    }

    let ay = 3.0 * Y1 - 3.0 * Y2 + 1.0;
    let by = 3.0 * Y2 - 6.0 * Y1;
    let cy = 3.0 * Y1;
    ((ay * u + by) * u + cy) * u
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_presets_converge_cleanly() {
        for params in [
            SpringParams::SNAPPY,
            SpringParams::GENTLE,
            SpringParams::SOFT,
        ] {
            let mut s = Spring1D::new_settled(0.0, params);
            s.set_target(100.0);
            let mut steps = 0;
            while s.step(1.0 / 60.0) {
                steps += 1;
                assert!(steps < 300, "spring {params:?} failed to settle in 5s");
            }
            assert!(s.is_settled());
            assert_eq!(s.value(), 100.0);
            assert_eq!(s.velocity(), 0.0);
        }
    }

    #[test]
    fn retargeting_preserves_midflight_position_and_velocity() {
        let mut s = Spring1D::new_settled(0.0, SpringParams::SNAPPY);
        s.set_target(100.0);
        for _ in 0..3 {
            s.step(1.0 / 60.0);
        }
        let mid_val = s.value();
        let mid_vel = s.velocity();
        assert!(mid_val > 0.0 && mid_val < 100.0);
        assert!(mid_vel > 0.0);

        s.set_target(25.0);
        assert_eq!(s.value(), mid_val);
        assert_eq!(s.velocity(), mid_vel);
        assert_eq!(s.target(), 25.0);

        while s.step(1.0 / 60.0) {}
        assert_eq!(s.value(), 25.0);
    }

    #[test]
    fn large_dt_is_stable_and_snap_converges_immediately() {
        let mut s = Spring1D::new_settled(10.0, SpringParams::GENTLE);
        s.set_target(200.0);
        assert!(s.step(0.1));
        assert!(s.value().is_finite());

        s.snap(42.5);
        assert!(s.is_settled());
        assert_eq!(s.value(), 42.5);
        assert_eq!(s.target(), 42.5);
        assert_eq!(s.velocity(), 0.0);
    }

    #[test]
    fn ease_out_interact_endpoints_and_monotonicity() {
        assert_eq!(ease_out_interact(-0.5), 0.0);
        assert_eq!(ease_out_interact(0.0), 0.0);
        assert_eq!(ease_out_interact(1.0), 1.0);
        assert_eq!(ease_out_interact(1.5), 1.0);

        let mut prev = 0.0;
        for i in 1..=20 {
            let t = i as f32 / 20.0;
            let y = ease_out_interact(t);
            assert!(y >= prev && y <= 1.0);
            prev = y;
        }
        // cubic-bezier(0.22, 1, 0.36, 1) has strong early ease-out progress
        assert!(ease_out_interact(0.25) > 0.6);
    }
}
