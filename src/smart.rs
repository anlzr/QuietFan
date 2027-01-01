//! Pure advisory fan-target policy. No hardware writes or dependencies.
//! The returned number is a controller *target*, not measured RPM.
//! The observed Huawei response can deviate substantially from that target;
//! neither this heuristic nor an exclusion band establishes acoustic/thermal safety.
//! Use only on the already supported model and retain the existing guarded manual path.

use std::time::{Duration, Instant};

pub const MIN_TARGET: u16 = 2800;
pub const MAX_TARGET: u16 = 4200;
pub const TARGET_STEP: u16 = 100;
/// Stop suggesting experimental manual operation before the existing 85°C guard.
pub const STOP_TEMP: i32 = 80;
const MIN_TEMP: i32 = 15;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AvoidBand {
    /// Inclusive forbidden target-command interval; not actual fan RPM.
    pub low: u16,
    pub high: u16,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub avoid_bands: Vec<AvoidBand>,
    /// Time that demand must remain below the previous target before reducing it.
    pub down_hold: Duration,
    /// Minimum time per 100-RPM target reduction.
    pub down_step: Duration,
    /// Maximum age of a sensor reading. Also bounds consecutive-sample gaps.
    pub max_sample_age: Duration,
    /// Ascending (temperature °C, controller target) points.
    /// The built-in conservative advisory curve is always a lower bound.
    pub curve: Vec<(i32, u16)>,
}

const BASE_CURVE: &[(i32, u16)] = &[(45, 2800), (55, 3000), (65, 3500), (70, 3900), (75, 4200)];

impl Default for Config {
    fn default() -> Self {
        Self {
            avoid_bands: Vec::new(),
            down_hold: Duration::from_secs(10),
            down_step: Duration::from_secs(1),
            max_sample_age: Duration::from_secs(3),
            curve: BASE_CURVE.to_vec(),
        }
    }
}

impl Config {
    pub fn valid(&self) -> bool {
        !self.max_sample_age.is_zero()
            && self.max_sample_age <= Duration::from_secs(5)
            && !self.down_step.is_zero()
            && !self.curve.is_empty()
            && self
                .curve
                .iter()
                .all(|&(t, r)| (MIN_TEMP..STOP_TEMP).contains(&t) && valid_target(r))
            && self
                .curve
                .windows(2)
                .all(|p| p[0].0 < p[1].0 && p[0].1 <= p[1].1)
            && self
                .avoid_bands
                .iter()
                .all(|b| b.low >= MIN_TARGET && b.high <= MAX_TARGET && b.low <= b.high)
    }

    /// Snap only upward to avoid a band; no recommendation when no valid
    /// command exists at or above the requested level.
    fn next_allowed(&self, demand: u16) -> Option<u16> {
        (demand..=MAX_TARGET)
            .step_by(TARGET_STEP as usize)
            .find(|&r| {
                !self
                    .avoid_bands
                    .iter()
                    .any(|b| (b.low..=b.high).contains(&r))
            })
    }
}

fn valid_target(rpm: u16) -> bool {
    (MIN_TARGET..=MAX_TARGET).contains(&rpm) && rpm % TARGET_STEP == 0
}

fn curve_target(curve: &[(i32, u16)], temp: i32) -> u16 {
    if temp <= curve[0].0 {
        return curve[0].1;
    }

    for points in curve.windows(2) {
        let [(t0, r0), (t1, r1)] = [points[0], points[1]];
        if temp <= t1 {
            // Round up to a supported target so interpolation never undershoots.
            let span = (t1 - t0) as u32;
            let steps = ((r1 - r0) / TARGET_STEP) as u32;
            let numerator = steps * (temp - t0) as u32;
            let extra_steps = (numerator + span - 1) / span;
            return r0 + (extra_steps as u16) * TARGET_STEP;
        }
    }

    curve.last().unwrap().1
}

#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub rpm: i32,
    pub temp: i32,
    /// Monotonic time at which this measurement was acquired (use the start of
    /// a blocking sensor read, if the device cannot supply a timestamp).
    pub observed_at: Instant,
}

#[derive(Default, Debug)]
pub struct SmartQuiet {
    target: Option<u16>,
    last_observed: Option<Instant>,
    last_demand: Option<u16>,
    down_since: Option<Instant>,
    last_step_at: Option<Instant>,
}

impl SmartQuiet {
    /// Call when profile/bands change, resuming after sleep or ending a session.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn reset_cooldown(&mut self) {
        self.down_since = None;
        self.last_step_at = None;
    }

    fn unavailable(&mut self) -> Option<u16> {
        self.reset();
        None
    }

    /// Recommend a command but never perform an operation on the laptop.
    /// None means no manual recommendation: leave/return control to the default
    /// OEM mode via the existing verified application path, and do not auto-apply.
    pub fn update(&mut self, now: Instant, sample: Option<Sample>, cfg: &Config) -> Option<u16> {
        let Some(sample) = sample else {
            return self.unavailable();
        };
        let Some(age) = now.checked_duration_since(sample.observed_at) else {
            return self.unavailable();
        };
        if !cfg.valid()
            || age > cfg.max_sample_age
            || !(0..=12000).contains(&sample.rpm)
            || !(MIN_TEMP..STOP_TEMP).contains(&sample.temp)
        {
            return self.unavailable();
        }

        if let Some(previous) = self.last_observed {
            let Some(gap) = sample.observed_at.checked_duration_since(previous) else {
                return self.unavailable();
            };
            // Do not count unobserved periods as continuous cooling.
            if gap > cfg.max_sample_age {
                self.reset_cooldown();
            }
        }
        let observed = sample.observed_at;
        self.last_observed = Some(observed);

        // A custom curve can increase the baseline recommendation but may not
        // override it downward. This is a conservative heuristic, not a
        // calibrated OEM safe operating envelope.
        let raw = curve_target(&cfg.curve, sample.temp).max(curve_target(BASE_CURVE, sample.temp));
        let Some(demand) = cfg.next_allowed(raw) else {
            return self.unavailable();
        };

        // A changed exclusion band must never induce a downward jump.
        let Some(current) = cfg.next_allowed(self.target.unwrap_or(demand)) else {
            return self.unavailable();
        };
        let previous_demand = self.last_demand;
        self.last_demand = Some(demand);

        if demand >= current {
            self.reset_cooldown();
            self.target = Some(demand);
            return self.target;
        }

        // If demand rises again, even below target, start the cooldown hold
        // afresh. Upward changes above current are immediate in the branch above.
        if previous_demand.is_some_and(|p| demand > p) || Some(current) != self.target {
            self.reset_cooldown();
        }

        let since = *self.down_since.get_or_insert(observed);
        let held = observed.duration_since(since);
        if held < cfg.down_hold {
            self.target = Some(current);
            return self.target;
        }

        // Accumulate the allowed decrease until a full exclusion band can be
        // skipped downward; snap back upward in the meantime. This avoids
        // dwelling in a band or stalling forever just above it. A large
        // gap between readings resets the hold, so sleeping cannot earn budget.
        let step_ns = cfg.down_step.as_nanos();
        let budget = match self.last_step_at {
            Some(last) => observed.duration_since(last).as_nanos() / step_ns,
            None => held.saturating_sub(cfg.down_hold).as_nanos() / step_ns + 1,
        };
        let distance = ((current - demand) / TARGET_STEP) as u128;
        let steps = budget.min(distance) as u16;
        let candidate = current - steps * TARGET_STEP;
        let Some(next) = cfg.next_allowed(candidate) else {
            return self.unavailable();
        };
        if next < current {
            self.last_step_at = Some(observed);
        }
        self.target = Some(next);
        self.target
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: Instant, second: u64) -> Instant {
        start + Duration::from_secs(second)
    }

    fn observe(
        smart: &mut SmartQuiet,
        cfg: &Config,
        start: Instant,
        second: u64,
        temp: i32,
    ) -> Option<u16> {
        let now = at(start, second);
        smart.update(
            now,
            Some(Sample {
                rpm: 3000,
                temp,
                observed_at: now,
            }),
            cfg,
        )
    }

    #[test]
    fn immediate_upward_and_held_then_stepwise_downward_changes() {
        let start = Instant::now();
        let mut smart = SmartQuiet::default();
        let cfg = Config::default();
        assert_eq!(observe(&mut smart, &cfg, start, 0, 45), Some(2800));
        assert_eq!(observe(&mut smart, &cfg, start, 1, 70), Some(3900));
        for second in 2..12 {
            assert_eq!(observe(&mut smart, &cfg, start, second, 45), Some(3900));
        }
        assert_eq!(observe(&mut smart, &cfg, start, 12, 45), Some(3800));
        assert_eq!(observe(&mut smart, &cfg, start, 13, 45), Some(3700));
        assert_eq!(observe(&mut smart, &cfg, start, 14, 75), Some(4200));
    }

    #[test]
    fn a_demand_increase_below_current_restarts_cooldown() {
        let start = Instant::now();
        let mut smart = SmartQuiet::default();
        let mut cfg = Config::default();
        cfg.down_hold = Duration::from_secs(3);
        assert_eq!(observe(&mut smart, &cfg, start, 0, 75), Some(4200));
        assert_eq!(observe(&mut smart, &cfg, start, 1, 45), Some(4200));
        assert_eq!(observe(&mut smart, &cfg, start, 2, 45), Some(4200));
        assert_eq!(observe(&mut smart, &cfg, start, 3, 55), Some(4200));
        assert_eq!(observe(&mut smart, &cfg, start, 4, 45), Some(4200));
        assert_eq!(observe(&mut smart, &cfg, start, 5, 45), Some(4200));
        assert_eq!(observe(&mut smart, &cfg, start, 6, 45), Some(4100));
    }

    #[test]
    fn missing_observations_cannot_earn_cooldown_time() {
        let start = Instant::now();
        let mut smart = SmartQuiet::default();
        let cfg = Config::default();
        assert_eq!(observe(&mut smart, &cfg, start, 0, 75), Some(4200));
        assert_eq!(observe(&mut smart, &cfg, start, 1, 45), Some(4200));
        assert_eq!(observe(&mut smart, &cfg, start, 30, 45), Some(4200));
    }

    #[test]
    fn bands_snap_up_and_honor_multiple_overlaps() {
        let start = Instant::now();
        let mut smart = SmartQuiet::default();
        let mut cfg = Config::default();
        cfg.avoid_bands = vec![
            AvoidBand {
                low: 3400,
                high: 3600,
            },
            AvoidBand {
                low: 3700,
                high: 3800,
            },
        ];
        assert_eq!(observe(&mut smart, &cfg, start, 0, 65), Some(3900));
        assert_eq!(observe(&mut smart, &cfg, start, 1, 72), Some(4100));
        cfg.avoid_bands.push(AvoidBand {
            low: 4200,
            high: 4200,
        });
        assert_eq!(observe(&mut smart, &cfg, start, 2, 75), None);
    }

    #[test]
    fn enough_decrease_budget_to_cross_a_forbidden_band() {
        let start = Instant::now();
        let mut smart = SmartQuiet::default();
        let mut cfg = Config::default();
        cfg.down_hold = Duration::from_secs(3);
        cfg.avoid_bands.push(AvoidBand {
            low: 3900,
            high: 4100,
        });
        assert_eq!(observe(&mut smart, &cfg, start, 0, 75), Some(4200));
        for second in 1..7 {
            assert_eq!(observe(&mut smart, &cfg, start, second, 45), Some(4200));
        }
        assert_eq!(observe(&mut smart, &cfg, start, 7, 45), Some(3800));
        assert_eq!(observe(&mut smart, &cfg, start, 8, 45), Some(3700));
    }

    #[test]
    fn invalid_stale_hot_and_future_samples_have_no_recommendation() {
        let start = Instant::now();
        let mut smart = SmartQuiet::default();
        let cfg = Config::default();
        assert_eq!(observe(&mut smart, &cfg, start, 0, 75), Some(4200));
        let now = at(start, 5);
        assert_eq!(
            smart.update(
                now,
                Some(Sample {
                    rpm: 3000,
                    temp: 45,
                    observed_at: start
                }),
                &cfg
            ),
            None
        );
        assert_eq!(
            smart.update(
                now,
                Some(Sample {
                    rpm: 3000,
                    temp: 45,
                    observed_at: at(start, 6)
                }),
                &cfg
            ),
            None
        );
        assert_eq!(
            smart.update(
                now,
                Some(Sample {
                    rpm: -1,
                    temp: 45,
                    observed_at: now
                }),
                &cfg
            ),
            None
        );
        assert_eq!(
            smart.update(
                now,
                Some(Sample {
                    rpm: 12001,
                    temp: 45,
                    observed_at: now
                }),
                &cfg
            ),
            None
        );
        assert_eq!(
            smart.update(
                now,
                Some(Sample {
                    rpm: 3000,
                    temp: 14,
                    observed_at: now
                }),
                &cfg
            ),
            None
        );
        assert_eq!(observe(&mut smart, &cfg, start, 6, 80), None);
        assert_eq!(observe(&mut smart, &cfg, start, 7, 45), Some(2800));
        assert_eq!(smart.update(at(start, 8), None, &cfg), None);
    }

    #[test]
    fn repeated_samples_do_not_advance_hold_and_out_of_order_samples_reset() {
        let start = Instant::now();
        let mut smart = SmartQuiet::default();
        let mut cfg = Config::default();
        cfg.down_hold = Duration::from_secs(1);
        assert_eq!(observe(&mut smart, &cfg, start, 0, 75), Some(4200));
        let cool = Sample {
            rpm: 3000,
            temp: 45,
            observed_at: at(start, 1),
        };
        assert_eq!(smart.update(at(start, 1), Some(cool), &cfg), Some(4200));
        assert_eq!(smart.update(at(start, 2), Some(cool), &cfg), Some(4200));
        assert_eq!(smart.update(at(start, 3), Some(cool), &cfg), Some(4200));
        assert_eq!(smart.update(at(start, 4), Some(cool), &cfg), Some(4200));
        assert_eq!(
            smart.update(
                at(start, 4),
                Some(Sample {
                    observed_at: start,
                    ..cool
                }),
                &cfg
            ),
            None
        );
    }

    #[test]
    fn custom_curve_is_rounded_up_and_cannot_reduce_base_curve() {
        let start = Instant::now();
        let mut smart = SmartQuiet::default();
        let mut cfg = Config::default();
        cfg.curve = vec![(45, 3000), (55, 3500)];
        assert_eq!(observe(&mut smart, &cfg, start, 0, 46), Some(3100));
        assert_eq!(observe(&mut smart, &cfg, start, 1, 75), Some(4200));
        cfg.curve = vec![(45, 3050)];
        assert_eq!(observe(&mut smart, &cfg, start, 2, 45), None);
        cfg.curve = vec![(45, 3000)];
        cfg.down_step = Duration::ZERO;
        assert_eq!(observe(&mut smart, &cfg, start, 3, 45), None);
    }
}
