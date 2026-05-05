//! Load-profile phase model (design §3.3, §8.4).

use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PhaseId(pub u16);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Easing {
    Linear,
    Step,
    Exp,
}

#[derive(Debug, Clone)]
pub struct Phase {
    pub id: PhaseId,
    pub name: String,
    pub kind: PhaseKind,
    pub duration: Duration,
}

#[derive(Debug, Clone, Copy)]
pub enum PhaseKind {
    /// Excluded from final-summary stats.
    Warmup,
    /// Constant rps for the whole phase.
    Constant { rps: f64 },
    /// Linear/easing ramp from `from_rps` to `to_rps`.
    Ramp {
        from_rps: f64,
        to_rps: f64,
        easing: Easing,
    },
    /// In-flight requests are allowed to complete; rate is 0.
    Drain,
}

/// Interpolate between `from` and `to` over the elapsed fraction
/// `elapsed / total`, with the given easing curve.
#[must_use]
pub fn lerp(from: f64, to: f64, elapsed: Duration, total: Duration, easing: Easing) -> f64 {
    if total.as_nanos() == 0 {
        return to;
    }
    let t = (elapsed.as_secs_f64() / total.as_secs_f64()).clamp(0.0, 1.0);
    match easing {
        Easing::Linear => from + (to - from) * t,
        Easing::Step => {
            if t >= 1.0 {
                to
            } else {
                from
            }
        }
        Easing::Exp => {
            // 1 - e^(-3t): a smooth ease-out, ~95% reached at t=1.
            let factor = 1.0 - (-3.0 * t).exp();
            from + (to - from) * factor
        }
    }
}

/// Compute the rate at a moment within a phase.
#[must_use]
pub fn rate_at(phase: &Phase, elapsed: Duration) -> f64 {
    match phase.kind {
        PhaseKind::Warmup | PhaseKind::Drain => 0.0,
        PhaseKind::Constant { rps } => rps,
        PhaseKind::Ramp {
            from_rps,
            to_rps,
            easing,
        } => lerp(from_rps, to_rps, elapsed, phase.duration, easing),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn lerp_linear_endpoints() {
        assert!((lerp(0.0, 100.0, ms(0), ms(1000), Easing::Linear) - 0.0).abs() < 1e-9);
        assert!((lerp(0.0, 100.0, ms(1000), ms(1000), Easing::Linear) - 100.0).abs() < 1e-9);
        assert!((lerp(0.0, 100.0, ms(500), ms(1000), Easing::Linear) - 50.0).abs() < 1e-6);
    }

    #[test]
    fn lerp_step_jumps_at_end() {
        assert!((lerp(10.0, 90.0, ms(0), ms(1000), Easing::Step) - 10.0).abs() < 1e-9);
        assert!((lerp(10.0, 90.0, ms(999), ms(1000), Easing::Step) - 10.0).abs() < 1e-9);
        assert!((lerp(10.0, 90.0, ms(1000), ms(1000), Easing::Step) - 90.0).abs() < 1e-9);
    }

    #[test]
    fn lerp_exp_is_monotonic() {
        let mut prev = 0.0;
        for t in 0..=10 {
            let v = lerp(0.0, 100.0, ms(t * 100), ms(1000), Easing::Exp);
            assert!(v + 1e-9 >= prev, "non-monotonic: {prev} -> {v} at t={t}");
            prev = v;
        }
    }

    #[test]
    fn lerp_clamps_past_total() {
        let v = lerp(0.0, 100.0, ms(5000), ms(1000), Easing::Linear);
        assert!((v - 100.0).abs() < 1e-9);
    }

    #[test]
    fn lerp_zero_total_returns_to() {
        let v = lerp(10.0, 90.0, ms(0), ms(0), Easing::Linear);
        assert!((v - 90.0).abs() < 1e-9);
    }

    #[test]
    fn rate_at_for_kinds() {
        let warmup = Phase {
            id: PhaseId(0),
            name: "warmup".into(),
            kind: PhaseKind::Warmup,
            duration: ms(1000),
        };
        assert_eq!(rate_at(&warmup, ms(0)), 0.0);

        let constant = Phase {
            id: PhaseId(1),
            name: "steady".into(),
            kind: PhaseKind::Constant { rps: 1000.0 },
            duration: ms(1000),
        };
        assert_eq!(rate_at(&constant, ms(500)), 1000.0);

        let ramp = Phase {
            id: PhaseId(2),
            name: "up".into(),
            kind: PhaseKind::Ramp {
                from_rps: 0.0,
                to_rps: 100.0,
                easing: Easing::Linear,
            },
            duration: ms(1000),
        };
        assert!((rate_at(&ramp, ms(500)) - 50.0).abs() < 1e-6);
    }
}
