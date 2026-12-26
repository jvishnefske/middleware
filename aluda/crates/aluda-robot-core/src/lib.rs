//! Shared `no_std` go-to-goal controller core for the differential-drive
//! robot (`robot-simulation-use-case.md` v0.3 §2.3).
//!
//! This crate holds exactly the controller arithmetic — the block from the
//! pose/goal error through the independently clamped wheel commands — so the
//! simulator, the lowered IR, and generated wasm targets all evaluate the
//! same expressions in the same order with the same `libm` kernels. No
//! allocation, no `std`.
//!
//! Controller (§2.3, discrete go-to-goal; goal is a scenario INPUT, RL-011):
//!
//! ```text
//! dx = xg - x;  dy = yg - y
//! rho   = sqrt(dx*dx + dy*dy)
//! beta  = atan2(dy, dx);  delta = beta - theta
//! alpha = atan2(sin(delta), cos(delta))            // normative (RL-015)
//! v     = min(max(kv * rho, 0), vmax)
//! omega = kw * tanh(rho / rho_gate) * alpha
//! ```
//!
//! Wheel commands (§2.3, after the controller):
//!
//! ```text
//! w_r_raw = (v + omega * track/2) / r
//! w_l_raw = (v - omega * track/2) / r
//! w_r = clamp(w_r_raw, -wmax, wmax);  w_l = clamp(w_l_raw, -wmax, wmax)
//! ```
//!
//! Each wheel clamps **independently** (no ratio-preserving rescale).

#![no_std]

/// Controller and plant-geometry parameters for one [`controller_step`]
/// evaluation (§2.3/§2.4).
///
/// Parameter-path correspondence in the simulator: `plant.r`, `plant.track`,
/// `controller.kv`, `controller.kw`, `controller.vmax`, `controller.wmax`,
/// `controller.rho_gate`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CtrlParams {
    /// Wheel radius `r` in metres.
    pub r: f64,
    /// Track width `track` in metres.
    pub track: f64,
    /// Linear-speed gain `kv`.
    pub kv: f64,
    /// Turn gain `kw`.
    pub kw: f64,
    /// Commanded linear-speed limit `vmax` (m/s).
    pub vmax: f64,
    /// Wheel angular-speed limit `wmax` (rad/s), applied per wheel.
    pub wmax: f64,
    /// Distance gate `rho_gate` for the `tanh` turn attenuation (metres).
    pub rho_gate: f64,
}

impl CtrlParams {
    /// Reference defaults (§2.4), identical to the simulator's base
    /// parameter set.
    pub const DEFAULT: Self = Self {
        r: 0.05,
        track: 0.30,
        kv: 0.8,
        kw: 3.0,
        vmax: 0.5,
        wmax: 12.0,
        rho_gate: 0.05,
    };
}

impl Default for CtrlParams {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// One controller sample's outputs: the commanded values after their own
/// limits (`v`, `omega`), the independently clamped wheel commands
/// (`w_r`, `w_l`), and whether either pre-clamp wheel command had
/// `|w_raw| >= wmax`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CtrlOutput {
    /// Commanded linear speed after `clamp(kv * rho, 0, vmax)` (m/s).
    pub v: f64,
    /// Commanded turn rate `kw * tanh(rho / rho_gate) * alpha` (rad/s).
    pub omega: f64,
    /// Right wheel command after its independent clamp (rad/s).
    pub w_r: f64,
    /// Left wheel command after its independent clamp (rad/s).
    pub w_l: f64,
    /// `true` when either pre-clamp wheel command had `|w_raw| >= wmax`.
    pub saturated: bool,
}

/// `x` held to `[lo, hi]`, bit-identical to [`f64::clamp`] whenever
/// `lo <= hi` — including for a NaN `x`, which fails both comparisons and
/// so comes back unchanged, exactly as `clamp` returns it.
///
/// Written out rather than calling `clamp` because `clamp` asserts
/// `lo <= hi`, and that assertion is only discharged at compile time when
/// the bounds are literals. Once the limits come from the image's own
/// parameter block (so a browser can produce a payload without a
/// compiler, `aluda-payload-image`), they are opaque to the optimizer,
/// the assertion survives, and it drags `core::fmt`'s panic formatting
/// into the payload: measured at **+24.9 KB and +34 functions** on the
/// `wasm32-unknown-unknown` image, 10.5 KB to 35.4 KB. This form is the
/// normative method's own `min(max(..))` shape (§2.3) and costs nothing.
#[inline]
#[must_use]
fn held(x: f64, lo: f64, hi: f64) -> f64 {
    if x < lo {
        lo
    } else if x > hi {
        hi
    } else {
        x
    }
}

/// One discrete go-to-goal controller evaluation (§2.3).
///
/// `pose` is `[x, y, theta]`; `goal` is `[xg, yg]` — the goal is a scenario
/// input, not a parameter (RL-011). The arithmetic is the normative
/// reference method verbatim: all transcendentals via `libm` kernels, and
/// the heading error via `alpha = atan2(sin(delta), cos(delta))` (RL-015).
#[must_use]
pub fn controller_step(pose: [f64; 3], goal: [f64; 2], p: &CtrlParams) -> CtrlOutput {
    let (x, y, theta) = (pose[0], pose[1], pose[2]);
    let (xg, yg) = (goal[0], goal[1]);
    let dx = xg - x;
    let dy = yg - y;
    let rho = libm::sqrt(dx * dx + dy * dy);
    let beta = libm::atan2(dy, dx);
    let delta = beta - theta;
    // Normative formulation (RL-015): alpha = atan2(sin(delta), cos(delta)).
    let alpha = libm::atan2(libm::sin(delta), libm::cos(delta));
    let v = held(p.kv * rho, 0.0, p.vmax);
    let omega = p.kw * libm::tanh(rho / p.rho_gate) * alpha;

    let w_r_raw = (v + omega * p.track / 2.0) / p.r;
    let w_l_raw = (v - omega * p.track / 2.0) / p.r;
    let saturated = libm::fabs(w_r_raw) >= p.wmax || libm::fabs(w_l_raw) >= p.wmax;

    CtrlOutput {
        v,
        omega,
        // Clamp each wheel independently to [-wmax, wmax] (§2.3).
        w_r: held(w_r_raw, -p.wmax, p.wmax),
        w_l: held(w_l_raw, -p.wmax, p.wmax),
        saturated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `held` replaced `f64::clamp` in the two normative limit sites, so
    /// the two must agree bit for bit wherever `clamp` is defined
    /// (`lo <= hi`) — including the cases that distinguish `clamp` from
    /// `min`/`max`: a NaN input, and the signed zeroes.
    #[test]
    fn held_is_bit_identical_to_clamp() {
        let bounds = [
            (0.0f64, 0.5f64),
            (-12.0, 12.0),
            (-4.0, 4.0),
            (0.0, 0.0),
            (-1.0, f64::INFINITY),
            (f64::NEG_INFINITY, 1.0),
        ];
        let xs = [
            0.0,
            -0.0,
            1e-300,
            -1e-300,
            0.25,
            0.5,
            0.75,
            -13.0,
            13.0,
            12.0,
            -12.0,
            f64::MIN_POSITIVE,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NAN,
        ];
        for (lo, hi) in bounds {
            for x in xs {
                let want = x.clamp(lo, hi);
                let got = held(x, lo, hi);
                assert_eq!(
                    got.to_bits(),
                    want.to_bits(),
                    "held({x:?}, {lo:?}, {hi:?}) = {got:?}, clamp = {want:?}"
                );
            }
        }
    }

    /// The normative §2.3 limits, exercised through the real entry point:
    /// `v` is held to `[0, vmax]` and each wheel independently to
    /// `[-wmax, wmax]`, with `saturated` set from the *pre*-clamp values.
    #[test]
    fn controller_limits_follow_the_normative_method() {
        let p = CtrlParams::DEFAULT;
        // Far from the goal and pointing straight at it: v is held at
        // vmax, omega is zero, and both wheels run at vmax / r = 10.
        let out = controller_step([0.0, 0.0, 0.0], [100.0, 0.0], &p);
        assert_eq!(out.v.to_bits(), p.vmax.to_bits());
        assert_eq!(out.w_r.to_bits(), 10.0f64.to_bits());
        assert_eq!(out.w_l.to_bits(), 10.0f64.to_bits());
        assert!(!out.saturated);
        // At the goal: zero distance, so zero commanded speed.
        let at = controller_step([1.0, 1.0, 0.3], [1.0, 1.0], &p);
        assert_eq!(at.v.to_bits(), 0.0f64.to_bits());
        assert!(!at.saturated);
        // A goal square to the left: the right wheel's raw command
        // exceeds wmax and is held there, the left wheel's does not, and
        // `saturated` reports the pre-clamp excess. The clamp is
        // per wheel: the left command keeps its unscaled value.
        let turn = controller_step([0.0, 0.0, 0.0], [0.0, 1.0], &p);
        assert!(turn.saturated);
        assert_eq!(turn.w_r.to_bits(), p.wmax.to_bits());
        assert_eq!(turn.w_l.to_bits(), (-4.137_166_941_154_069f64).to_bits());
        assert!(turn.w_l > -p.wmax, "the left wheel is not at its limit");
    }
}
