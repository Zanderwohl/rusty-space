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
use glam::{DMat2, DMat3, DVec2, DVec3};

use crate::event::{Pass, PassSide};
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
/// A transfer whose gap is still above this after every pass is not returned. It is well
/// under the change of impulse that planning again rewrites, so a transfer that is
/// returned is found again as it is from another first guess.
const USABLE_M_S: f64 = 1e-6;

/// A flyby of the target, from [`fly`]. Velocities are about the target's parent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Flyby {
    /// The closest distance to the target's center, meters.
    pub periapsis_m: f64,
    /// The craft's speed there relative to the target, meters a second.
    pub periapsis_speed: f64,
    /// When the craft enters the target's sphere and when it leaves.
    pub enter: Instant,
    pub exit: Instant,
    /// The craft's velocity at `enter` and at `exit`.
    pub arrival_velocity: DVec3,
    pub exit_velocity: DVec3,
    /// The target's velocity at `exit`.
    pub target_velocity: DVec3,
}

/// The burn within one revolution of `from` that sends `track` to `target` at `arrive`.
///
/// The hyperbola about the primary is followed to the edge of the primary's sphere, and the
/// conic about the parent runs from there, so the compiled track meets the target as far as
/// the two agree on where that edge is.
///
/// Without `pass` the conic about the parent reaches the target's center at `arrive`. With
/// it, the craft is at its closest to the target then, and the conic about the parent ends
/// where the flyby's hyperbola enters the target's sphere. A target with no mass has no
/// such hyperbola, and is aimed at its center.
///
/// The candidate's `depart` is the time of the burn.
pub fn transfer(
    system: &System,
    track: &Track,
    target: BodyIndex,
    from: Instant,
    arrive: Instant,
    pass: Option<Pass>,
) -> Option<Candidate> {
    Some(fly(system, track, target, from, arrive, pass)?.0)
}

/// The place the craft enters the target's sphere moves with the velocity it arrives at,
/// which moves with that place. Between Ganymede and Callisto, whose spheres are large for
/// the distance flown, each round leaves 0.4 of the change, and 19 bring it under a meter.
const ENTRY_ROUNDS: usize = 40;
/// A change of that place below this, in meters, ends the rounds.
const ENTRY_SETTLED_M: f64 = 1.0;

/// [`transfer`], and with `pass` the flyby it ends in.
pub fn fly(
    system: &System,
    track: &Track,
    target: BodyIndex,
    from: Instant,
    arrive: Instant,
    pass: Option<Pass>,
) -> Option<(Candidate, Option<Flyby>)> {
    let about = About::at(system, track, from)?;
    let (center, target_velocity) = about.state(system, target, arrive)?;
    let (centered, approach, mut excess) = aimed(system, track, &about, from, center, arrive, target_velocity, None)?;
    let mu = system.gravitational_constant() * system.mass(target);
    let Some(pass) = pass.filter(|_| mu > 0.0) else { return Some((centered, None)) };
    let periapsis = system.radius(target) + pass.altitude_m;
    let edge = |time: Instant, toward: DVec3| Some(influence::soi_at(system, target, time)?.radius_toward(toward));

    let mut radius = influence::soi_at(system, target, arrive)?.bounding_radius();
    // The centered arrival ignores the target's pull, so its speed is the speed far out.
    // At the edge of the sphere the craft is faster by what it has fallen.
    let fallen = (approach.length_squared() + 2.0 * mu / radius).sqrt();
    let (mut found, mut approach) = (centered, approach.try_normalize()? * fallen);
    let mut enter = arrive;
    let mut entry = DVec3::ZERO;
    let mut settled = false;
    for _ in 0..ENTRY_ROUNDS {
        let ends = Hyperbola::through(mu, periapsis, approach, target_velocity, pass.side, radius)?.ends(radius)?;
        enter = arrive - TimeDelta::from_seconds(ends.seconds);
        radius = edge(enter, ends.entry.0)?;
        if (ends.entry.0 - entry).length() < ENTRY_SETTLED_M {
            settled = true;
            break;
        }
        entry = ends.entry.0;
        let (target_position, target_velocity) = about.state(system, target, enter)?;
        // Each round starts from the last one's answer, which is a few passes from its own.
        (found, approach, excess) =
            aimed(system, track, &about, from, target_position + entry, enter, target_velocity, Some(excess))?;
    }
    if !settled {
        return None;
    }
    let hyperbola = Hyperbola::through(mu, periapsis, approach, target_velocity, pass.side, radius)?;
    let arrival_velocity = about.state(system, target, enter)?.1 + hyperbola.ends(radius)?.entry.1;
    // The sphere may be another size where the craft leaves it.
    let mut leaving = hyperbola.ends(radius)?;
    for _ in 0..2 {
        let at = arrive + TimeDelta::from_seconds(leaving.seconds);
        leaving = hyperbola.ends(edge(at, leaving.exit.0)?)?;
    }
    let exit = arrive + TimeDelta::from_seconds(leaving.seconds);
    let target_velocity = about.state(system, target, exit)?.1;
    let flyby = Flyby {
        periapsis_m: periapsis,
        periapsis_speed: hyperbola.periapsis_speed,
        enter,
        exit,
        arrival_velocity,
        exit_velocity: target_velocity + leaving.exit.1,
        target_velocity,
    };
    let beside = Candidate { arrive, approach: periapsis, relative_speed: hyperbola.periapsis_speed, ..found };
    Some((beside, Some(flyby)))
}

/// A flyby's path about its target, by where it is closest.
struct Hyperbola {
    mu: f64,
    periapsis: f64,
    periapsis_speed: f64,
    /// From the target to the closest point, and the craft's direction there.
    outward: DVec3,
    along: DVec3,
}

/// Where a [`Hyperbola`] crosses a radius: position and velocity relative to the target on
/// the way in and on the way out, each `seconds` from the closest point.
struct Ends {
    seconds: f64,
    entry: (DVec3, DVec3),
    exit: (DVec3, DVec3),
}

impl Hyperbola {
    /// The hyperbola that is `periapsis` from the center at its closest, and at `radius` on
    /// the way in has velocity `approach` relative to the target. It passes ahead of the
    /// target along `target_velocity` for [`PassSide::Before`], behind for `After`.
    fn through(
        mu: f64,
        periapsis: f64,
        approach: DVec3,
        target_velocity: DVec3,
        side: PassSide,
        radius: f64,
    ) -> Option<Self> {
        let heading = approach.try_normalize()?;
        // An arrival straight along the target's motion has no before or after.
        let ahead = target_velocity.reject_from_normalized(heading).try_normalize()?;
        let beside = match side {
            PassSide::Before => ahead,
            PassSide::After => -ahead,
        };
        let excess = approach.length_squared() - 2.0 * mu / radius;
        if !(excess > 0.0 && periapsis > 0.0 && periapsis < radius) {
            return None;
        }
        let periapsis_speed = (excess + 2.0 * mu / periapsis).sqrt();
        // In the hyperbola's own axes, how far the velocity at `radius` is turned from the
        // direction at the closest point. Turning `heading` back by it gives those axes.
        let flat = Self { mu, periapsis, periapsis_speed, outward: DVec3::X, along: DVec3::Y };
        let (_, velocity) = flat.ends(radius)?.entry;
        let turned = velocity.x.atan2(velocity.y);
        Some(Self {
            outward: heading * turned.sin() + beside * turned.cos(),
            along: heading * turned.cos() - beside * turned.sin(),
            ..flat
        })
    }

    fn ends(&self, radius: f64) -> Option<Ends> {
        let (seconds, position, velocity) = maneuver::exit_state(
            self.mu,
            self.outward * self.periapsis,
            self.along * self.periapsis_speed,
            radius,
        )?;
        // The way in is the way out mirrored in the line through the closest point, with
        // the velocity reversed.
        let mirror = |vector: DVec3| 2.0 * vector.dot(self.outward) * self.outward - vector;
        Some(Ends { seconds, entry: (mirror(position), -mirror(velocity)), exit: (position, velocity) })
    }
}

/// [`transfer`] to the point `there` about the parent at `arrive`, the velocity the craft
/// arrives with relative to `target_velocity`, and the velocity at infinity it leaves the
/// primary with. `start` is a first guess at the last.
fn aimed(
    system: &System,
    track: &Track,
    about: &About,
    from: Instant,
    there: DVec3,
    arrive: Instant,
    target_velocity: DVec3,
    start: Option<DVec3>,
) -> Option<(Candidate, DVec3, DVec3)> {
    let (here, primary_velocity) = about.state(system, about.primary, from)?;
    let (leave, _) = conic(about.parent_mu, here, there, (arrive - from).to_seconds(), primary_velocity)?;
    // The first pass treats the sphere as a point, where the velocity at its edge is the
    // velocity at infinity.
    let mut excess = start.unwrap_or(leave - primary_velocity);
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
        found = Some((burn, meet, short.length(), excess));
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
    let (burn, meet, gap, excess) = found?;
    let before = track.local_state_at(burn.time)?.1;
    let approach = meet - target_velocity;
    let candidate = Candidate {
        depart: burn.time,
        arrive,
        delta_v: burn.velocity - before,
        approach: 0.0,
        relative_speed: approach.length(),
        timed: true,
    };
    (gap < USABLE_M_S).then_some((candidate, approach, excess))
}

/// The steps [`refine`] takes. One that stays inside the distance it looked halves that
/// distance, and near the lowest point each step squares the error, so ten are plenty.
const REFINE_STEPS: usize = 10;

/// A departure and arrival near the ones given whose [`cost`] is lower, for a cell of a
/// grid that is cheaper than its neighbors. `reach` is the grid's spacing in departure
/// time and in flight time. No departure before `earliest` is tried.
///
/// Each step samples the cost at the point and `reach` around it, fits the slope and the
/// curvature in both times together, and moves to the fit's lowest point when the cost
/// there is lower. The two are fitted together because the cheap region runs at a slant
/// across the grid, where a search along one time and then the other makes little way.
pub fn refine(
    system: &System,
    track: &Track,
    target: BodyIndex,
    depart: Instant,
    arrive: Instant,
    reach: (TimeDelta, TimeDelta),
    earliest: Instant,
) -> (Instant, Instant) {
    let earliest = earliest.min(depart);
    let cost_at = |at: DVec2| {
        let depart = earliest + TimeDelta::from_seconds(at.x);
        (at.x >= 0.0 && at.y > 0.0).then(|| cost(system, track, target, depart, depart + TimeDelta::from_seconds(at.y)))?
    };
    // Departure after `earliest` and flight time, both in seconds.
    let mut at = DVec2::new((depart - earliest).to_seconds(), (arrive - depart).to_seconds());
    let Some(mut lowest) = cost_at(at) else { return (depart, arrive) };
    let mut reach = DVec2::new(reach.0.to_seconds(), reach.1.to_seconds());
    for _ in 0..REFINE_STEPS {
        // In units of `reach`, so the two times are of a size.
        let sample = |x: f64, y: f64| cost_at(at + reach * DVec2::new(x, y));
        let around = [sample(-1.0, 0.0), sample(1.0, 0.0), sample(0.0, -1.0), sample(0.0, 1.0), sample(1.0, 1.0)];
        let fitted = match around {
            [Some(west), Some(east), Some(south), Some(north), Some(corner)] => {
                let slope = DVec2::new(east - west, north - south) * 0.5;
                let (xx, yy) = (east - 2.0 * lowest + west, north - 2.0 * lowest + south);
                let xy = corner - east - north + lowest;
                let curve = DMat2::from_cols(DVec2::new(xx, xy), DVec2::new(xy, yy));
                // A fit that does not curve upward every way has no lowest point.
                (xx > 0.0 && curve.determinant() > 0.0).then(|| -(curve.inverse() * slope))
            }
            _ => None,
        };
        let inside = fitted.is_some_and(|step| step.abs().max_element() <= 1.0);
        let tried = [
            fitted.map(|step| step.clamp(DVec2::splat(-1.0), DVec2::splat(1.0))),
            Some(DVec2::NEG_X),
            Some(DVec2::X),
            Some(DVec2::NEG_Y),
            Some(DVec2::Y),
            Some(DVec2::ONE),
        ];
        let best = tried
            .into_iter()
            .flatten()
            .filter_map(|step| Some((step, sample(step.x, step.y)?)))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .filter(|(_, cost)| *cost < lowest);
        if let Some((step, cost)) = best {
            (at, lowest) = (at + reach * step, cost);
        }
        // Still running down a slope keeps the distance it looks.
        if inside || best.is_none() {
            reach *= 0.5;
        }
    }
    let depart = earliest + TimeDelta::from_seconds(at.x);
    (depart, depart + TimeDelta::from_seconds(at.y))
}

/// The cells of a grid of costs that are cheaper than every cell next to them, cheapest
/// first, `most` at most. `costs` is column by column, each of `rows` cells; `None` has no
/// transfer. Returns each as (column, row).
///
/// A cell on the grid's edge is left out, and so is one beside a cell with no transfer:
/// the cost may keep falling past either, so the cell is cheaper than the neighbors it has
/// without being the bottom of anything.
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
                .all(|(across, up)| at(column + across, row + up).is_some_and(|other| cost <= other));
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
