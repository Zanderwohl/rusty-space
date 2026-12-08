//! Transfer planning: the impulse that takes a craft to a moving target.
//!
//! A plan is a suggestion. It becomes part of a mission only when its impulse is inserted
//! into the log as an [`EventKind::Impulse`].

use em_foundations::kepler::lambert::{self, Way};
use em_foundations::time::{Instant, TimeDelta};
use em_sim::crossing::Traveler;
use em_sim::flight::{KeyframeKind, TrackPath};
use em_sim::propagate;
use em_sim::system::System;
use glam::DVec3;

use crate::event::{BurnFrame, EventKind};
use crate::track::Track;

#[derive(Clone, Copy, Debug)]
pub struct Transfer {
    pub depart: Instant,
    pub arrive: Instant,
    /// Change of velocity at departure, simulation axes, meters a second.
    pub departure_delta_v: DVec3,
    /// The craft's velocity relative to the target on arrival. Its negative is the impulse
    /// that matches velocities: a rendezvous burn, or the excess a capture has to remove.
    pub arrival_velocity: DVec3,
    /// How many times the craft passes the arrival point before it arrives there.
    pub revolutions: u32,
}

/// A transfer never waits more revolutions than this.
pub const MAX_REVOLUTIONS: u32 = 8;

impl Transfer {
    /// Both impulses together, meters a second.
    pub fn total_delta_v(&self) -> f64 {
        self.departure_delta_v.length() + self.arrival_velocity.length()
    }

    pub fn departure_impulse(&self) -> EventKind {
        EventKind::Impulse {
            delta_v: self.departure_delta_v,
            frame: BurnFrame::Inertial,
            exhaust_velocity_m_s: None,
        }
    }

    pub fn arrival_impulse(&self) -> EventKind {
        EventKind::Impulse {
            delta_v: -self.arrival_velocity,
            frame: BurnFrame::Inertial,
            exhaust_velocity_m_s: None,
        }
    }
}

/// The cheapest transfer from `track` at `depart` to where `target` is at `arrive`, over
/// both ways round and every count of whole revolutions the time allows, up to
/// [`MAX_REVOLUTIONS`]. A transfer that passes below the primary's surface is left out.
///
/// The waiting revolutions are checked against the surface only. One that leaves the
/// primary's sphere, or passes through a moon's, compiles into a different flight.
///
/// The transfer is a conic about the craft's primary at `depart`, so the target has to be
/// reachable inside that sphere: a moon from planetary orbit, a planet from solar orbit, or
/// another craft about the same body. A body target is aimed at its center.
pub fn transfer(
    system: &System,
    track: &Track,
    depart: Instant,
    target: &dyn Traveler,
    arrive: Instant,
) -> Option<Transfer> {
    let leg = track.leg_at(depart)?;
    let primary = system.index_of(leg.primary)?;
    let mu = system.gravitational_constant() * system.mass(primary);
    let surface = system.radius(primary);
    let (position, velocity) = leg.local_state_at(depart)?;

    let (primary_position, primary_velocity) = propagate::state_at(system, primary, arrive)?;
    let (target_position, target_velocity) = target.state_at(arrive)?;
    let target_position = target_position - primary_position;
    let target_velocity = target_velocity - primary_velocity;

    let flight = (arrive - depart).to_seconds();
    let most = lambert::most_revolutions(mu, position, target_position, flight).min(MAX_REVOLUTIONS);
    let angle = position.angle_between(target_position);
    let mut best: Option<Transfer> = None;
    for way in [Way::Short, Way::Long] {
        let swept = match way {
            Way::Short => angle,
            Way::Long => std::f64::consts::TAU - angle,
        };
        let direct = lambert::solve(mu, position, target_position, flight, way).map(|found| (0, found));
        let waiting = (1..=most).flat_map(|revolutions| {
            lambert::solve_both_branches(mu, position, target_position, flight, way, revolutions)
                .into_iter()
                .flatten()
                .map(move |found| (revolutions, found))
        });
        for (revolutions, (departure, arrival)) in direct.into_iter().chain(waiting) {
            let swept = swept + std::f64::consts::TAU * revolutions as f64;
            if lowest_radius(mu, position, departure, target_position, swept) < surface {
                continue;
            }
            let transfer = Transfer {
                depart,
                arrive,
                departure_delta_v: departure - velocity,
                arrival_velocity: arrival - target_velocity,
                revolutions,
            };
            if best.is_none_or(|best| transfer.total_delta_v().total_cmp(&best.total_delta_v()).is_lt()) {
                best = Some(transfer);
            }
        }
    }
    best
}

/// The least distance from the primary on a conic arc that leaves `position` at `velocity`,
/// sweeps `swept` radians of true anomaly and ends at `end`.
fn lowest_radius(mu: f64, position: DVec3, velocity: DVec3, end: DVec3, swept: f64) -> f64 {
    let radius = position.length();
    let ends = radius.min(end.length());
    let eccentricity_vector =
        ((velocity.length_squared() - mu / radius) * position - position.dot(velocity) * velocity) / mu;
    let eccentricity = eccentricity_vector.length();
    // A circle has no periapsis to pass.
    if eccentricity < 1e-12 {
        return ends;
    }
    let periapsis = position.cross(velocity).length_squared() / (mu * (1.0 + eccentricity));
    let cos_anomaly = (eccentricity_vector.dot(position) / (eccentricity * radius)).clamp(-1.0, 1.0);
    // In (-pi, pi]: negative while the craft is falling toward periapsis.
    let anomaly = cos_anomaly.acos().copysign(position.dot(velocity));
    let to_periapsis = if anomaly < 0.0 { -anomaly } else { std::f64::consts::TAU - anomaly };
    if swept > to_periapsis { periapsis } else { ends }
}

/// The cheapest transfer over a grid of departure times and flight times.
///
/// The grid is the data of a porkchop plot; this returns its minimum. `steps` counts the
/// departure times and the flight times sampled, ends included.
pub fn cheapest(
    system: &System,
    track: &Track,
    target: &dyn Traveler,
    departures: (Instant, Instant),
    flight_times: (TimeDelta, TimeDelta),
    steps: (usize, usize),
) -> Option<Transfer> {
    grid(system, track, target, departures, flight_times, steps)
        .into_iter()
        .flatten()
        .min_by(|a, b| a.total_delta_v().total_cmp(&b.total_delta_v()))
}

/// Every transfer on the grid, row by departure time, column by flight time. `None` where
/// no transfer exists.
pub fn grid(
    system: &System,
    track: &Track,
    target: &dyn Traveler,
    departures: (Instant, Instant),
    flight_times: (TimeDelta, TimeDelta),
    steps: (usize, usize),
) -> Vec<Option<Transfer>> {
    let steps = (steps.0.max(2), steps.1.max(2));
    let fraction = |i: usize, of: usize| i as f64 / (of - 1) as f64;
    let mut cells = Vec::with_capacity(steps.0 * steps.1);
    for i in 0..steps.0 {
        let depart = departures.0 + (departures.1 - departures.0) * fraction(i, steps.0);
        for j in 0..steps.1 {
            let flight = flight_times.0 + (flight_times.1 - flight_times.0) * fraction(j, steps.1);
            cells.push(transfer(system, track, depart, target, depart + flight));
        }
    }
    cells
}

/// Where a craft comes nearest a target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Approach {
    pub time: Instant,
    /// Meters, center to center.
    pub distance: f64,
    /// The target's velocity less the craft's, simulation axes, meters a second. As an
    /// inertial impulse at `time` it matches the craft's velocity to the target's.
    pub relative_velocity: DVec3,
}

/// The nearest `track` comes to `target` from its last impulse on, or from `now` when that
/// is later. Earlier legs are left out: they are the orbit the craft is leaving.
///
/// An endless last leg is searched for two revolutions of the craft or of the target,
/// whichever is longer, and for [`OPEN_APPROACH_SPAN_SECONDS`] when neither has a period.
pub fn closest_approach(
    system: &System,
    track: &Track,
    target: &dyn Traveler,
    now: Instant,
) -> Option<Approach> {
    let last_impulse = track
        .keyframes
        .iter()
        .rev()
        .find(|keyframe| matches!(keyframe.kind, KeyframeKind::Impulse | KeyframeKind::BurnEnd))
        .map(|keyframe| keyframe.time);
    let from = [track.start(), last_impulse, Some(now)].into_iter().flatten().fold(now, Instant::max);
    let until = match track.end {
        Some(end) => end,
        None => {
            let revolution = [track.legs.last()?.period(), target.period_at(from)]
                .into_iter()
                .flatten()
                .map(|period| 2.0 * period.to_seconds())
                .fold(None, |longest: Option<f64>, seconds| Some(longest.map_or(seconds, |l| l.max(seconds))));
            from + TimeDelta::from_seconds(revolution.unwrap_or(OPEN_APPROACH_SPAN_SECONDS))
        }
    };
    let span = (until - from).to_seconds();
    if !(span > 0.0) {
        return None;
    }
    let craft = TrackPath { system, track: &track.path };
    let apart = |seconds: f64| {
        let time = from + TimeDelta::from_seconds(seconds);
        let (position, velocity) = craft.state_at(time)?;
        let (target_position, target_velocity) = target.state_at(time)?;
        Some(Approach {
            time,
            distance: (target_position - position).length(),
            relative_velocity: target_velocity - velocity,
        })
    };
    let distance = |seconds: f64| apart(seconds).map_or(f64::INFINITY, |approach| approach.distance);

    let step = span / APPROACH_SAMPLES as f64;
    let nearest = (0..=APPROACH_SAMPLES)
        .map(|i| i as f64 * step)
        .min_by(|a, b| distance(*a).total_cmp(&distance(*b)))?;
    // Ternary search between the neighboring samples, where the distance has one minimum
    // if the samples are dense enough.
    let (mut low, mut high) = ((nearest - step).max(0.0), (nearest + step).min(span));
    for _ in 0..60 {
        let third = (high - low) / 3.0;
        if distance(low + third) < distance(high - third) {
            high -= third;
        } else {
            low += third;
        }
    }
    apart(0.5 * (low + high))
}

/// Samples of the span [`closest_approach`] searches. At two revolutions of the slower
/// path, each sample is under half a degree of it.
const APPROACH_SAMPLES: usize = 2_048;

/// How far [`closest_approach`] looks along a last leg with no period.
pub const OPEN_APPROACH_SPAN_SECONDS: f64 = 30.0 * 86_400.0;

#[cfg(test)]
mod tests {
    use super::*;

    const MU: f64 = 3.986004418e14;

    /// An ellipse from 7,000 km down to 3,000 km. Leaving apoapsis, a quarter turn stays
    /// above the ends of the arc, and more than half a turn passes periapsis.
    #[test]
    fn an_arc_is_lowest_at_periapsis_only_when_it_passes_it() {
        let (apoapsis, periapsis) = (7.0e6, 3.0e6);
        let a = 0.5 * (apoapsis + periapsis);
        let position = DVec3::X * apoapsis;
        let velocity = DVec3::Y * (MU * (2.0 / apoapsis - 1.0 / a)).sqrt();
        let quarter = DVec3::new(0.0, 4.2e6, 0.0);
        let short = lowest_radius(MU, position, velocity, quarter, 0.5 * std::f64::consts::PI);
        assert_eq!(short, 4.2e6);
        let past = lowest_radius(MU, position, velocity, quarter, 1.5 * std::f64::consts::PI);
        assert!((past - periapsis).abs() < 1.0, "{past}");

        // Falling toward periapsis and stopping short of it, then going past it.
        let falling = DVec3::new(0.0, 4.2e6, 0.0);
        let inward = DVec3::new(-8_000.0, -3_000.0, 0.0);
        let stops = lowest_radius(MU, falling, inward, DVec3::X * -4.0e6, 0.1);
        assert_eq!(stops, 4.0e6);
        let passes = lowest_radius(MU, falling, inward, DVec3::X * 5.0e6, std::f64::consts::PI);
        assert!(passes < 4.0e6, "{passes}");
    }
}
