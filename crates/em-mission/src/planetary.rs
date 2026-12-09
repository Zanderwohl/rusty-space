//! Transfers to a body that orbits the same parent as the craft's primary: another planet
//! from a planet's orbit, or another moon from a moon's.
//!
//! The flight is two conics. The craft leaves its primary on a hyperbola, and from the edge
//! of the primary's sphere it flies a conic about the parent that meets the target. The
//! burn is in the parking orbit and includes whatever plane change the hyperbola needs.

use em_foundations::kepler::lambert::{self, Way};
use em_foundations::time::{Instant, TimeDelta};
use em_sim::crossing::{BodyPath, Traveler};
use em_sim::flight::maneuver;
use em_sim::id::BodyIndex;
use em_sim::system::System;
use em_sim::{influence, propagate};
use glam::{DMat3, DVec3};

use crate::plan::Candidate;
use crate::track::Track;

/// The craft's primary, the body that primary orbits, and each one's mu.
struct About {
    primary: BodyIndex,
    parent: BodyIndex,
    primary_mu: f64,
    parent_mu: f64,
}

impl About {
    fn at(system: &System, track: &Track, time: Instant) -> Option<Self> {
        let primary = system.index_of(track.leg_at(time)?.primary)?;
        let parent = influence::primary_at(system, primary, time)?;
        let mu = |body: BodyIndex| system.gravitational_constant() * system.mass(body);
        Some(Self { primary, parent, primary_mu: mu(primary), parent_mu: mu(parent) })
    }

    /// Position and velocity of `body` relative to the parent.
    fn state(&self, system: &System, body: BodyIndex, time: Instant) -> Option<(DVec3, DVec3)> {
        let (position, velocity) = propagate::state_at(system, body, time)?;
        let (parent_position, parent_velocity) = propagate::state_at(system, self.parent, time)?;
        Some((position - parent_position, velocity - parent_velocity))
    }
}

/// Whether `target` is reached this way by `track` at `time`: it orbits the body the
/// craft's primary orbits, and is not that primary.
pub fn reaches(system: &System, track: &Track, target: BodyIndex, time: Instant) -> bool {
    About::at(system, track, time).is_some_and(|about| {
        target != about.primary && influence::primary_at(system, target, time) == Some(about.parent)
    })
}

/// The conic about the parent from `from` to `to` in `seconds`, by the way round whose
/// starting velocity is nearer `like`. Velocities at each end.
fn conic(mu: f64, from: DVec3, to: DVec3, seconds: f64, like: DVec3) -> Option<(DVec3, DVec3)> {
    [Way::Short, Way::Long]
        .into_iter()
        .filter_map(|way| lambert::solve(mu, from, to, seconds, way))
        .min_by(|a, b| (a.0 - like).length().total_cmp(&(b.0 - like).length()))
}

/// The departure and flight times worth searching for a transfer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Window {
    pub departures: (Instant, Instant),
    pub flights: (TimeDelta, TimeDelta),
}

/// A synodic period is this many of the slower body's revolutions at most. Two bodies with
/// nearly the same period would otherwise give a span of centuries.
const WINDOW_REVOLUTIONS_MOST: f64 = 4.0;

/// One synodic period of departures from `now`, so every phase of the two bodies is in it,
/// and flights from half to one and a half times the half-ellipse between their distances.
pub fn window(system: &System, track: &Track, target: BodyIndex, now: Instant) -> Option<Window> {
    let from = track.start().map_or(now, |start| now.max(start));
    let about = About::at(system, track, from)?;
    let period = |body: BodyIndex| BodyPath::new(system, body).period_at(from).map(|period| period.to_seconds());
    let own = period(about.primary)?;
    let span = match period(target) {
        Some(other) => {
            let rate = (1.0 / own - 1.0 / other).abs();
            let synodic = if rate > 0.0 { 1.0 / rate } else { f64::INFINITY };
            synodic.min(WINDOW_REVOLUTIONS_MOST * own.max(other))
        }
        None => own,
    };
    let (here, there) = (about.state(system, about.primary, from)?.0, about.state(system, target, from)?.0);
    let semi_major_axis = 0.5 * (here.length() + there.length());
    let half_ellipse = std::f64::consts::PI * (semi_major_axis.powi(3) / about.parent_mu).sqrt();
    Some(Window {
        departures: (from, from + TimeDelta::from_seconds(span)),
        flights: (TimeDelta::from_seconds(0.5 * half_ellipse), TimeDelta::from_seconds(1.5 * half_ellipse)),
    })
}

/// What a transfer leaving about `depart` and arriving at `arrive` costs: the parking-orbit
/// burn and the speed relative to the target on arrival, meters a second.
///
/// The primary's sphere is taken as a point, which is close enough to compare transfers
/// and a few times cheaper than [`transfer`].
pub fn cost(system: &System, track: &Track, target: BodyIndex, depart: Instant, arrive: Instant) -> Option<f64> {
    let about = About::at(system, track, depart)?;
    let (here, primary_velocity) = about.state(system, about.primary, depart)?;
    let (there, target_velocity) = about.state(system, target, arrive)?;
    let (leave, meet) = conic(about.parent_mu, here, there, (arrive - depart).to_seconds(), primary_velocity)?;
    let burn = maneuver::depart(track, depart, leave - primary_velocity)?;
    Some(burn.delta_v.length() + (meet - target_velocity).length())
}

/// The passes that bring the craft's velocity at the edge of the primary's sphere to what
/// the conic about the parent needs.
const PASSES_MOST: usize = 24;
/// The gap, in meters a second, below which the passes stop.
const CLOSED_M_S: f64 = 1e-8;
/// A transfer whose gap is still above this after every pass is not returned.
const USABLE_M_S: f64 = 1e-2;

/// The burn within one revolution of `from` that sends `track` to `target` at `arrive`.
///
/// The hyperbola about the primary is followed to the edge of the primary's sphere, and the
/// conic about the parent runs from there, so the compiled track meets the target as far as
/// the two agree on where that edge is. A body target is aimed at its center.
///
/// The candidate's `depart` is the time of the burn.
pub fn transfer(
    system: &System,
    track: &Track,
    target: BodyIndex,
    from: Instant,
    arrive: Instant,
) -> Option<Candidate> {
    let about = About::at(system, track, from)?;
    let (there, target_velocity) = about.state(system, target, arrive)?;
    let (here, primary_velocity) = about.state(system, about.primary, from)?;
    let (leave, _) = conic(about.parent_mu, here, there, (arrive - from).to_seconds(), primary_velocity)?;
    // The first pass treats the sphere as a point, where the velocity at its edge is the
    // velocity at infinity.
    let mut excess = leave - primary_velocity;
    let mut found = None;
    // Broyden's method on the gap as a function of `excess`. Adding the gap to `excess`
    // alone overshoots a plane change and closes it by less than half a pass, in turns.
    // `inverse` estimates the inverse of the gap's slope, which starts as that plain step.
    let mut inverse = DMat3::from_diagonal(DVec3::splat(-1.0));
    let mut last: Option<(DVec3, DVec3)> = None;
    for _ in 0..PASSES_MOST {
        let burn = maneuver::depart(track, from, excess)?;
        // The edge is nearer the parent's side for some models, and the primary moves
        // during the climb, so it is asked for again where the craft comes out.
        let mut edge = influence::soi_at(system, about.primary, burn.time)?.bounding_radius();
        let mut exit = maneuver::exit_state(about.primary_mu, burn.position, burn.velocity, edge)?;
        for _ in 0..2 {
            let at = burn.time + TimeDelta::from_seconds(exit.0);
            edge = influence::soi_at(system, about.primary, at)?.radius_toward(exit.1);
            exit = maneuver::exit_state(about.primary_mu, burn.position, burn.velocity, edge)?;
        }
        let (seconds, position, velocity) = exit;
        let at = burn.time + TimeDelta::from_seconds(seconds);
        let (primary_position, primary_velocity) = about.state(system, about.primary, at)?;
        let (leave, meet) = conic(
            about.parent_mu,
            primary_position + position,
            there,
            (arrive - at).to_seconds(),
            primary_velocity + velocity,
        )?;
        let short = leave - primary_velocity - velocity;
        found = Some((burn, meet, short.length()));
        if short.length() < CLOSED_M_S {
            break;
        }
        if let Some((excess_then, short_then)) = last {
            let (step, change) = (excess - excess_then, short - short_then);
            let moved = inverse * change;
            let scale = step.dot(moved);
            if scale.abs() > f64::MIN_POSITIVE {
                let (left, right) = (step - moved, inverse.transpose() * step / scale);
                inverse += DMat3::from_cols(left * right.x, left * right.y, left * right.z);
            }
        }
        last = Some((excess, short));
        excess -= inverse * short;
    }
    let (burn, meet, gap) = found?;
    let before = track.local_state_at(burn.time)?.1;
    (gap < USABLE_M_S).then_some(Candidate {
        depart: burn.time,
        arrive,
        delta_v: burn.velocity - before,
        approach: 0.0,
        relative_speed: (meet - target_velocity).length(),
    })
}

/// The cells of a grid of costs that are cheaper than every cell next to them, cheapest
/// first, `most` at most. `costs` is column by column, each of `rows` cells; `None` has no
/// transfer. Returns each as (column, row).
///
/// A cell on the grid's edge is left out: the cost may keep falling past the edge, so it
/// is cheaper than its neighbors without being the bottom of anything.
pub fn minima(costs: &[Option<f64>], rows: usize, most: usize) -> Vec<(usize, usize)> {
    if rows == 0 {
        return Vec::new();
    }
    let columns = costs.len() / rows;
    let at = |column: isize, row: isize| {
        let inside = (0..columns as isize).contains(&column) && (0..rows as isize).contains(&row);
        inside.then(|| costs[column as usize * rows + row as usize]).flatten()
    };
    let mut found: Vec<(f64, usize, usize)> = Vec::new();
    for column in 1..columns as isize - 1 {
        for row in 1..rows as isize - 1 {
            let Some(cost) = at(column, row) else { continue };
            let least = (-1..=1)
                .flat_map(|across| (-1..=1).map(move |up| (across, up)))
                .filter(|step| *step != (0, 0))
                .all(|(across, up)| at(column + across, row + up).is_none_or(|other| cost <= other));
            if least {
                found.push((cost, column as usize, row as usize));
            }
        }
    }
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    // Two cells of one flat floor both pass the test above. Keep the first of neighbors.
    let mut kept: Vec<(usize, usize)> = Vec::new();
    for (_, column, row) in found {
        let near = kept.iter().any(|(c, r)| c.abs_diff(column) <= 1 && r.abs_diff(row) <= 1);
        if !near && kept.len() < most {
            kept.push((column, row));
        }
    }
    kept
}
