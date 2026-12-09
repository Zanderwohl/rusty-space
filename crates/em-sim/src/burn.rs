//! A finite burn, integrated once and stored as samples.
//!
//! Thrust has no closed-form orbit, so the burn is integrated once and kept as a table.
//! Interpolating the table answers for any instant inside the burn, which is what lets a
//! burn sit on a timeline that is scrubbed in both directions.

use em_foundations::time::{Instant, TimeDelta};
use glam::{DMat3, DVec3};
use serde::{Deserialize, Serialize};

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
/// About 12,000 revolutions.
const MAX_STEPS: usize = 4_000_000;

#[derive(Serialize, Deserialize, Clone, PartialEq, Copy, Debug)]
struct Sample {
    position: DVec3,
    velocity: DVec3,
    mass_kg: f64,
}

/// State through a burn, relative to its primary, as samples from `start`.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct BurnTable {
    start: Instant,
    /// Seconds after `start` of each sample, rising.
    seconds: Vec<f64>,
    samples: Vec<Sample>,
    hit_surface: bool,
}

#[derive(Debug)]
pub enum BurnError {
    /// No thrust, no duration, more mass than the craft has, or inputs that are not numbers.
    NotPossible,
    /// More than [`MAX_STEPS`] steps, or a short burn so near its primary that one second
    /// is too long a step.
    TooLong,
}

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

impl BurnTable {
    pub fn integrate(input: &BurnInput) -> Result<Self, BurnError> {
        Self::integrate_steps(input).unwrap_or(Err(BurnError::NotPossible))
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
            // A burn sized to empty the tanks lands on the dry mass to rounding.
            && input.mass_kg - mass_flow * duration >= input.dry_mass_kg * (1.0 - 1e-12);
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

        let mut state =
            Sample { position: input.position, velocity: input.velocity, mass_kg: input.mass_kg };
        let mut samples = vec![state];
        let mut seconds = vec![0.0];
        let mut hit_surface = false;
        let (mut elapsed, mut taken) = (0.0_f64, 0_usize);
        while elapsed < duration {
            let r = state.position.length();
            let timescale = (r * r * r / input.mu).sqrt();
            let limit = MAX_STEP_OF_TIMESCALE * timescale;
            let h = match dense {
                true if fixed > limit => return Some(Err(BurnError::TooLong)),
                true => fixed,
                false => limit.min(duration - elapsed),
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
            let apart = std::f64::consts::TAU * timescale / KEPT_PER_REVOLUTION;
            if dense || last || hit_surface || elapsed - seconds[seconds.len() - 1] >= apart {
                samples.push(state);
                seconds.push(elapsed);
            }
            if hit_surface {
                break;
            }
        }
        Some(Ok(Self { start: input.start, seconds, samples, hit_surface }))
    }

    /// The burn was cut short at the primary's surface. [`end`](Self::end) is the contact,
    /// to within one step.
    pub fn hit_surface(&self) -> bool {
        self.hit_surface
    }

    pub fn start(&self) -> Instant {
        self.start
    }

    pub fn end(&self) -> Instant {
        self.start + TimeDelta::from_seconds(self.seconds[self.seconds.len() - 1])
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
        let last = self.samples.len() - 1;
        let x = (time - self.start).to_seconds().clamp(0.0, self.seconds[last]);
        let i = self.seconds.partition_point(|at| *at <= x).saturating_sub(1).min(last - 1);
        let h = self.seconds[i + 1] - self.seconds[i];
        (&self.samples[i], &self.samples[i + 1], (x - self.seconds[i]) / h, h)
    }
}
