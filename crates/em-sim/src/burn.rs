//! A finite burn, integrated once and stored as samples.
//!
//! Thrust has no closed-form orbit, so the burn is integrated once and kept as a table.
//! Interpolating the table answers for any instant inside the burn, which is what lets a
//! burn sit on a timeline that is scrubbed in both directions.

use em_foundations::time::{Instant, TimeDelta};
use glam::{DMat3, DVec3};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The axes a burn direction is given in.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum BurnFrame {
    /// `x` prograde, `y` orbit normal, `z` in the orbit plane, perpendicular to prograde and
    /// pointing away from the primary. `z` is radial only on a circular orbit. About the
    /// current primary. During a finite burn the axes follow the craft.
    Orbital,
    /// Simulation axes.
    Inertial,
}

/// A burn that fits in [`DENSE_STEPS`] steps this long or shorter is integrated at one
/// fixed step and every step is kept.
const TARGET_STEP_SECONDS: f64 = 1.0;
/// The largest step, as a fraction of `sqrt(r^3 / mu)`: about 1/300 of a circular orbit at
/// that radius. Past it Runge-Kutta no longer follows the curve.
const MAX_STEP_OF_TIMESCALE: f64 = 0.02;
const MIN_STEPS: usize = 8;
const DENSE_STEPS: usize = 20_000;
/// A longer burn steps at [`MAX_STEP_OF_TIMESCALE`] of the orbit it is on at each step, so
/// the step grows as a spiral climbs, and keeps this many samples a revolution. The cubic
/// between kept samples is then within about 2 m in low Earth orbit.
const KEPT_PER_REVOLUTION: f64 = 64.0;
/// Seconds between kept samples, over `sqrt(r^3 / mu)`.
const KEPT_REVOLUTION_SHARE: f64 = std::f64::consts::TAU / KEPT_PER_REVOLUTION;
/// The largest step of a long burn, as a share of the time its mass would last.
const MAX_STEP_OF_MASS: f64 = 0.01;
/// Long burns kept, so compiling the same mission again does not integrate them again.
const KEPT_LONG_BURNS: usize = 16;
/// The most samples kept across them, about 64 MB.
const KEPT_SAMPLES: usize = 1_000_000;
/// About 12,000 revolutions.
const MAX_STEPS: usize = 4_000_000;

#[derive(Serialize, Deserialize, Clone, PartialEq, Copy, Debug)]
struct Sample {
    position: DVec3,
    velocity: DVec3,
    mass_kg: f64,
}

/// State through a burn, relative to its primary, as samples from `start`. A clone shares
/// the samples.
#[derive(Clone, PartialEq, Debug)]
pub struct BurnTable(Arc<Table>);

impl Serialize for BurnTable {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for BurnTable {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Table::deserialize(deserializer).map(|table| Self(Arc::new(table)))
    }
}

#[derive(Serialize, Deserialize, PartialEq, Debug)]
struct Table {
    start: Instant,
    /// Seconds after `start` of each sample, rising.
    seconds: Vec<f64>,
    samples: Vec<Sample>,
    hit_surface: bool,
    #[serde(default)]
    left_sphere: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum BurnError {
    /// No thrust, no duration, more mass than the craft has, or inputs that are not numbers.
    NotPossible,
    /// More than [`MAX_STEPS`] steps, or a short burn so near its primary that one second
    /// is too long a step.
    TooLong,
}

#[derive(Clone, Copy)]
pub struct BurnInput {
    pub start: Instant,
    pub duration: TimeDelta,
    /// Relative to the primary.
    pub position: DVec3,
    pub velocity: DVec3,
    pub mass_kg: f64,
    /// The mass the burn may not go below, kilograms.
    pub dry_mass_kg: f64,
    /// Of the primary, m^3/s^2.
    pub mu: f64,
    /// Of the primary, meters. The burn stops if it reaches it.
    pub surface_radius: f64,
    /// Meters from the primary past which its gravity alone no longer describes the
    /// motion. The burn stops there. Infinite for a primary with no sphere of influence.
    pub sphere_radius: f64,
    pub direction: DVec3,
    pub frame: BurnFrame,
    pub thrust_n: f64,
    pub exhaust_velocity_m_s: f64,
}

/// Columns: prograde, orbit normal, and the in-plane outward perpendicular to prograde.
pub fn orbital_basis(position: DVec3, velocity: DVec3) -> Option<DMat3> {
    let prograde = velocity.try_normalize()?;
    let normal = position.cross(velocity).try_normalize()?;
    Some(DMat3::from_cols(prograde, normal, prograde.cross(normal)))
}

/// `vector` given in `frame`, expressed in simulation axes.
pub fn to_inertial(
    frame: BurnFrame,
    vector: DVec3,
    position: DVec3,
    velocity: DVec3,
) -> Option<DVec3> {
    match frame {
        BurnFrame::Inertial => Some(vector),
        BurnFrame::Orbital => Some(orbital_basis(position, velocity)? * vector),
    }
}

impl BurnInput {
    /// Every field, exactly, for telling one burn from another.
    fn bits(&self) -> Vec<u64> {
        let vectors = [self.position, self.velocity, self.direction].map(|v| v.to_array());
        let numbers = [
            self.start.to_j2000_seconds(),
            self.duration.to_seconds(),
            self.mass_kg,
            self.dry_mass_kg,
            self.mu,
            self.surface_radius,
            self.sphere_radius,
            self.thrust_n,
            self.exhaust_velocity_m_s,
        ];
        let frame = matches!(self.frame, BurnFrame::Orbital) as u64;
        vectors.iter().flatten().chain(&numbers).map(|x| x.to_bits()).chain([frame]).collect()
    }
}

impl BurnTable {
    pub fn integrate(input: &BurnInput) -> Result<Self, BurnError> {
        type Kept = VecDeque<(Vec<u64>, Result<BurnTable, BurnError>)>;
        static LONG_BURNS: Mutex<Kept> = Mutex::new(VecDeque::new());

        let long = input.duration.to_seconds() > DENSE_STEPS as f64 * TARGET_STEP_SECONDS;
        if !long {
            return Self::integrate_steps(input).unwrap_or(Err(BurnError::NotPossible));
        }
        let key = input.bits();
        if let Ok(mut burns) = LONG_BURNS.lock()
            && let Some(at) = burns.iter().position(|(from, _)| *from == key)
        {
            // To the back, so the burns of one mission do not push each other out.
            let found = burns.remove(at).expect("the position just found");
            let result = found.1.clone();
            burns.push_back(found);
            return result;
        }
        // A refusal is kept too: one found on the last step costs as much as a burn.
        let result = Self::integrate_steps(input).unwrap_or(Err(BurnError::NotPossible));
        if let Ok(mut burns) = LONG_BURNS.lock() {
            burns.push_back((key, result.clone()));
            let samples = |burns: &Kept| -> usize {
                burns.iter().map(|(_, kept)| kept.as_ref().map_or(0, |table| table.0.samples.len())).sum()
            };
            while burns.len() > 1 && (burns.len() > KEPT_LONG_BURNS || samples(&burns) > KEPT_SAMPLES) {
                burns.pop_front();
            }
        }
        result
    }

    /// `None` where a state stops being a usable number.
    fn integrate_steps(input: &BurnInput) -> Option<Result<Self, BurnError>> {
        let duration = input.duration.to_seconds();
        let mass_flow = input.thrust_n / input.exhaust_velocity_m_s;
        let usable = duration > 0.0
            && duration.is_finite()
            && input.thrust_n > 0.0
            && input.exhaust_velocity_m_s > 0.0
            && input.mass_kg > mass_flow * duration
            && input.mass_kg - mass_flow * duration
                >= input.dry_mass_kg * (1.0 - crate::flight::DRY_MASS_SLACK);
        if !usable {
            return Some(Err(BurnError::NotPossible));
        }
        let direction = input.direction.try_normalize()?;

        let steps = ((duration / TARGET_STEP_SECONDS).ceil() as usize).max(MIN_STEPS);
        let dense = steps <= DENSE_STEPS;
        let fixed = duration / steps as f64;

        let derivative = |s: &Sample| -> Option<(DVec3, DVec3)> {
            let r = s.position.length();
            let thrust = to_inertial(input.frame, direction, s.position, s.velocity)?;
            let acceleration =
                -input.mu * s.position / (r * r * r) + thrust * (input.thrust_n / s.mass_kg);
            Some((s.velocity, acceleration))
        };
        let offset = |s: &Sample, d: (DVec3, DVec3), dt: f64| Sample {
            position: s.position + d.0 * dt,
            velocity: s.velocity + d.1 * dt,
            mass_kg: s.mass_kg - mass_flow * dt,
        };

        let state =
            Sample { position: input.position, velocity: input.velocity, mass_kg: input.mass_kg };
        // A step short beside the orbit, the burn and the time the mass takes to change.
        let step_most = |s: &Sample| {
            let r = s.position.length();
            (MAX_STEP_OF_TIMESCALE * (r * r * r / input.mu).sqrt())
                .min(duration / MIN_STEPS as f64)
                .min(MAX_STEP_OF_MASS * s.mass_kg / mass_flow)
        };
        // Judged from the first step, so a burn that cannot fit is refused before any work.
        if !dense && duration / step_most(&state) > MAX_STEPS as f64 {
            return Some(Err(BurnError::TooLong));
        }

        let mut state = state;
        let mut samples = vec![state];
        let mut seconds = vec![0.0];
        let (mut hit_surface, mut left_sphere) = (false, false);
        let (mut elapsed, mut taken) = (0.0_f64, 0_usize);
        while elapsed < duration {
            let r = state.position.length();
            let limit = MAX_STEP_OF_TIMESCALE * (r * r * r / input.mu).sqrt();
            let h = match dense {
                true if fixed > limit => return Some(Err(BurnError::TooLong)),
                true => fixed,
                false => step_most(&state).min(duration - elapsed),
            };
            if taken == MAX_STEPS {
                return Some(Err(BurnError::TooLong));
            }
            // Classical fourth-order Runge-Kutta.
            let k1 = derivative(&state)?;
            let k2 = derivative(&offset(&state, k1, h / 2.0))?;
            let k3 = derivative(&offset(&state, k2, h / 2.0))?;
            let k4 = derivative(&offset(&state, k3, h))?;
            let slope = (
                (k1.0 + 2.0 * k2.0 + 2.0 * k3.0 + k4.0) / 6.0,
                (k1.1 + 2.0 * k2.1 + 2.0 * k3.1 + k4.1) / 6.0,
            );
            state = offset(&state, slope, h);
            if !state.position.is_finite() || !state.velocity.is_finite() {
                return None;
            }
            taken += 1;
            // A product for the fixed step, so the last sample is at the duration exactly.
            elapsed = if dense { fixed * taken as f64 } else { elapsed + h };
            let last = dense && taken == steps || !dense && duration - elapsed <= f64::EPSILON * duration;
            if last {
                elapsed = duration;
            }
            hit_surface = state.position.length() <= input.surface_radius;
            left_sphere = state.position.length() > input.sphere_radius;
            let stopped = hit_surface || left_sphere;
            let apart = (KEPT_REVOLUTION_SHARE * limit / MAX_STEP_OF_TIMESCALE).min(duration / MIN_STEPS as f64);
            if dense || last || stopped || elapsed - seconds[seconds.len() - 1] >= apart * (1.0 - 1e-9) {
                samples.push(state);
                seconds.push(elapsed);
            }
            if stopped {
                break;
            }
        }
        Some(Ok(Self(Arc::new(Table { start: input.start, seconds, samples, hit_surface, left_sphere }))))
    }

    /// The burn was cut short at the primary's surface. [`end`](Self::end) is the contact,
    /// to within one step.
    pub fn hit_surface(&self) -> bool {
        self.0.hit_surface
    }

    /// The burn was cut short at [`BurnInput::sphere_radius`].
    pub fn left_sphere(&self) -> bool {
        self.0.left_sphere
    }

    pub fn start(&self) -> Instant {
        self.0.start
    }

    pub fn end(&self) -> Instant {
        self.0.start + TimeDelta::from_seconds(self.0.seconds[self.0.seconds.len() - 1])
    }

    /// Position and velocity relative to the primary. Clamped to the burn's ends.
    pub fn state_at(&self, time: Instant) -> (DVec3, DVec3) {
        let (a, b, u, h) = self.bracket(time);
        // Cubic Hermite on position; the velocity is its derivative, so the two agree.
        let (u2, u3) = (u * u, u * u * u);
        let position = (2.0 * u3 - 3.0 * u2 + 1.0) * a.position
            + (u3 - 2.0 * u2 + u) * h * a.velocity
            + (-2.0 * u3 + 3.0 * u2) * b.position
            + (u3 - u2) * h * b.velocity;
        let velocity = (6.0 * u2 - 6.0 * u) / h * a.position
            + (3.0 * u2 - 4.0 * u + 1.0) * a.velocity
            + (-6.0 * u2 + 6.0 * u) / h * b.position
            + (3.0 * u2 - 2.0 * u) * b.velocity;
        (position, velocity)
    }

    pub fn mass_at(&self, time: Instant) -> f64 {
        let (a, b, u, _) = self.bracket(time);
        a.mass_kg + (b.mass_kg - a.mass_kg) * u
    }

    /// The samples either side of `time`, how far between them it is from 0 to 1, and the
    /// seconds between them.
    fn bracket(&self, time: Instant) -> (&Sample, &Sample, f64, f64) {
        let Table { start, seconds, samples, .. } = &*self.0;
        let last = samples.len() - 1;
        let x = (time - *start).to_seconds().clamp(0.0, seconds[last]);
        let i = seconds.partition_point(|at| *at <= x).saturating_sub(1).min(last - 1);
        let h = seconds[i + 1] - seconds[i];
        (&samples[i], &samples[i + 1], (x - seconds[i]) / h, h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EARTH_MU: f64 = 3.986004418e14;
    const SUN_MU: f64 = 1.32712440018e20;

    fn input(radius: f64, mu: f64, thrust_n: f64, seconds: f64) -> BurnInput {
        BurnInput {
            start: Instant::from_seconds_since_j2000(50.0),
            duration: TimeDelta::from_seconds(seconds),
            position: DVec3::X * radius,
            velocity: DVec3::Y * (mu / radius).sqrt(),
            mass_kg: 1_000.0,
            dry_mass_kg: 0.0,
            mu,
            surface_radius: 0.0,
            sphere_radius: f64::INFINITY,
            direction: DVec3::X,
            frame: BurnFrame::Orbital,
            thrust_n,
            exhaust_velocity_m_s: 30_000.0,
        }
    }

    /// A long burn's thinned table agrees with the same burn flown as two short ones that
    /// keep every one-second step, at the join and at the end.
    #[test]
    fn a_long_burns_table_matches_one_second_steps() {
        let long = input(6.771e6, EARTH_MU, 5.0, 30_000.0);
        let table = BurnTable::integrate(&long).unwrap();
        assert_eq!(table.end(), long.start + long.duration);
        assert!(table.0.samples.len() < 1_000, "{} samples", table.0.samples.len());

        let first = BurnTable::integrate(&BurnInput { duration: TimeDelta::from_seconds(15_000.0), ..long }).unwrap();
        let middle = first.end();
        let (position, velocity) = first.state_at(middle);
        let second = BurnTable::integrate(&BurnInput {
            start: middle,
            duration: TimeDelta::from_seconds(15_000.0),
            position,
            velocity,
            mass_kg: first.mass_at(middle),
            ..long
        })
        .unwrap();
        // Not a kept sample of the long table, so this is the cubic between two.
        let apart = (table.state_at(middle).0 - position).length();
        assert!(apart < 10.0, "{apart} m at the middle");
        let end = second.end();
        let apart = (table.state_at(end).0 - second.state_at(end).0).length();
        assert!(apart < 10.0, "{apart} m at the end");
        // The mass is a running sum over 30,000 steps on one side.
        assert!((table.mass_at(end) - second.mass_at(end)).abs() < 1e-6);
    }

    /// Far from its primary the orbit allows one step for the whole burn. The burn still
    /// gets its least number.
    #[test]
    fn a_long_burn_far_out_is_not_one_step() {
        let table = BurnTable::integrate(&input(1.496e11, SUN_MU, 5.0, 30_000.0)).unwrap();
        assert!(table.0.samples.len() > MIN_STEPS, "{} samples", table.0.samples.len());
    }

    #[test]
    fn a_long_burn_stops_at_the_sphere_and_at_the_surface() {
        let out = BurnInput { sphere_radius: 7.0e6, ..input(6.771e6, EARTH_MU, 5.0, 2.0e6) };
        let table = BurnTable::integrate(&out).unwrap();
        assert!(table.left_sphere() && !table.hit_surface());
        assert!(table.end() < out.start + out.duration);
        assert!(table.state_at(table.end()).0.length() > 7.0e6);

        let down = BurnInput { direction: -DVec3::X, surface_radius: 6.471e6, ..input(6.771e6, EARTH_MU, 5.0, 2.0e6) };
        let table = BurnTable::integrate(&down).unwrap();
        assert!(table.hit_surface() && !table.left_sphere());
        assert!(table.state_at(table.end()).0.length() <= 6.471e6);
    }

    /// The same burn asked for twice is integrated once.
    #[test]
    fn a_long_burn_is_kept() {
        let burn = input(6.9e6, EARTH_MU, 3.0, 40_000.0);
        let (first, again) = (BurnTable::integrate(&burn).unwrap(), BurnTable::integrate(&burn).unwrap());
        assert!(Arc::ptr_eq(&first.0, &again.0));
    }
}
