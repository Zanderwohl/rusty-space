//! Impulses that reshape an orbit, worked out from a path.
//!
//! Each gives a change of velocity in the orbital frame of
//! [`BurnFrame::Orbital`](crate::burn::BurnFrame): `x` prograde, `y` orbit normal, `z` in
//! the plane and outward. Nothing here changes the path; the caller applies the impulse.

use em_foundations::time::{Instant, TimeDelta};
use glam::DVec3;

use super::path::{Leg, Motion, Path};
use crate::burn;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Apsis {
    Periapsis,
    Apoapsis,
}

/// The first passage through `apsis` after `from` that the craft flies. A leg that ends
/// before reaching the apsis is passed over for the legs after it. `None` when no coast
/// from `from` on reaches one.
pub fn next_apsis(path: &Path, from: Instant, apsis: Apsis) -> Option<Instant> {
    path.leg_at(from)?;
    path.legs
        .iter()
        .filter(|leg| leg.end.is_none_or(|end| end > from))
        .find_map(|leg| apsis_on(leg, from.max(leg.start), apsis))
}

/// The periapsis of the first open orbit after `from` that the craft arrives on and reaches
/// the periapsis of: the closest point of an arrival in a body's sphere.
///
/// An arrival is an open leg about another body than the leg before it. An open leg a burn
/// starts is a departure, and its periapsis can still be ahead of the burn when the burn
/// was on the way down an eccentric orbit.
pub fn next_arrival_periapsis(path: &Path, from: Instant) -> Option<Instant> {
    path.leg_at(from)?;
    path.legs.iter().enumerate().find_map(|(index, leg)| {
        let arrives = index.checked_sub(1).is_none_or(|before| path.legs[before].primary != leg.primary);
        let open = matches!(&leg.motion, Motion::Coast { arc, .. } if arc.is_open());
        (arrives && open && leg.end.is_none_or(|end| end > from))
            .then(|| apsis_on(leg, from.max(leg.start), Apsis::Periapsis))?
    })
}

/// The passage after `from` on this leg, if the leg lasts that long.
fn apsis_on(leg: &Leg, from: Instant, apsis: Apsis) -> Option<Instant> {
    let Motion::Coast { arc, mu } = &leg.motion else { return None };
    let periapsis = arc.time_at_periapsis_passage(*mu);
    let time = if arc.is_open() {
        (apsis == Apsis::Periapsis && periapsis > from).then_some(periapsis)?
    } else {
        let period = arc.period(*mu);
        let first = match apsis {
            Apsis::Periapsis => periapsis,
            Apsis::Apoapsis => periapsis + period * 0.5,
        };
        let revolutions = ((from - first).to_seconds() / period.to_seconds()).floor() + 1.0;
        first + period * revolutions
    };
    (time.is_finite() && leg.end.is_none_or(|end| time < end)).then_some(time)
}

/// The impulse at `at` that leaves the craft on a circle at its present radius.
pub fn circularize(path: &Path, at: Instant) -> Option<DVec3> {
    let (position, velocity, mu) = coast_state(path, at)?;
    let speed = (mu / position.length()).sqrt();
    orbital(position, velocity, along_track(position, velocity)? * speed)
}

/// The change of velocity a continuous burn along the craft's motion needs to take it from
/// the orbit it is on at `at` to a circle of `radius_m`: the difference of the two circular
/// speeds, with the semi-major axis standing for the radius of the orbit left. Negative x,
/// against the motion, for a lower circle.
///
/// This is the cost of a slow spiral, and is right when the thrust is small beside
/// gravity. As an impulse it does not give that circle. `None` on an orbit with no period.
pub fn spiral(path: &Path, at: Instant, radius_m: f64) -> Option<DVec3> {
    let (position, velocity, mu) = coast_state(path, at)?;
    let semi_major_axis = 1.0 / (2.0 / position.length() - velocity.length_squared() / mu);
    if !(semi_major_axis > 0.0 && semi_major_axis.is_finite() && radius_m > 0.0 && radius_m.is_finite()) {
        return None;
    }
    Some(DVec3::X * ((mu / semi_major_axis).sqrt() - (mu / radius_m).sqrt()))
}

/// The impulse at `at` that makes this point an apsis and puts the opposite one at
/// `radius_m` from the primary's center.
pub fn set_opposite_apsis(path: &Path, at: Instant, radius_m: f64) -> Option<DVec3> {
    let (position, velocity, mu) = coast_state(path, at)?;
    let here = position.length();
    if !(radius_m > 0.0 && radius_m.is_finite()) {
        return None;
    }
    // Vis-viva with a = (here + radius) / 2.
    let speed = (2.0 * mu * radius_m / (here * (here + radius_m))).sqrt();
    orbital(position, velocity, along_track(position, velocity)? * speed)
}

/// The impulse at `at`, along the direction of motion, that puts `apsis` at `radius_m` from
/// the primary's center. It works anywhere on the orbit, within limits: an apoapsis cannot
/// be below the craft, and a periapsis has to be below `r cos(gamma)`, with `gamma` the
/// flight path angle, because a burn along the velocity leaves that angle as it is.
pub fn set_apsis(path: &Path, at: Instant, apsis: Apsis, radius_m: f64) -> Option<DVec3> {
    let (position, velocity, mu) = coast_state(path, at)?;
    let here = position.length();
    let level = position.cross(velocity).length() / velocity.length();
    if !(radius_m > 0.0 && radius_m.is_finite()) {
        return None;
    }
    // At an apsis `level` equals `here`, and asking for the radius the craft is at then
    // means a circle. The general expression below is 0 / 0 there.
    let at_apsis = (here - level) <= 1e-12 * here;
    if at_apsis && (radius_m - here).abs() <= 1e-12 * here {
        return orbital(position, velocity, velocity.normalize() * (mu / here).sqrt());
    }
    let reachable = match apsis {
        Apsis::Apoapsis => radius_m >= here,
        Apsis::Periapsis => radius_m < level || (at_apsis && radius_m <= here),
    };
    // Energy and angular momentum at the apsis and at the craft, solved for the speed here.
    let speed_squared = 2.0 * mu * (1.0 / here - 1.0 / radius_m) / (1.0 - (level / radius_m).powi(2));
    (reachable && speed_squared > 0.0 && speed_squared.is_finite())
        .then(|| orbital(position, velocity, velocity.normalize() * speed_squared.sqrt()))
        .flatten()
}

/// The orbit a craft is on after an impulse: both apsides from the primary's center, and
/// the unit normal of the plane. `apoapsis_m` is `None` for an orbit that escapes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    pub periapsis_m: f64,
    pub apoapsis_m: Option<f64>,
    pub normal: DVec3,
}

/// The orbit `path` would be on after an impulse of `delta_v` at `at`.
pub fn shape_after(path: &Path, at: Instant, delta_v: DVec3, frame: burn::BurnFrame) -> Option<Shape> {
    let (position, before, mu) = coast_state(path, at)?;
    let velocity = before
        + match frame {
            burn::BurnFrame::Orbital => burn::orbital_basis(position, before)? * delta_v,
            burn::BurnFrame::Inertial => delta_v,
        };
    let radius = position.length();
    let momentum = position.cross(velocity);
    let eccentricity =
        (((velocity.length_squared() - mu / radius) * position - position.dot(velocity) * velocity) / mu).length();
    let parameter = momentum.length_squared() / mu;
    Some(Shape {
        periapsis_m: parameter / (1.0 + eccentricity),
        apoapsis_m: (eccentricity < 1.0).then(|| parameter / (1.0 - eccentricity)),
        normal: momentum.try_normalize()?,
    })
}

/// How far from the primary the orbit at `at` is on the far side of it, half a turn of true
/// anomaly on. `None` for an open orbit that has no far side.
pub fn opposite_radius(path: &Path, at: Instant) -> Option<f64> {
    let (position, velocity, mu) = coast_state(path, at)?;
    let radius = position.length();
    let eccentricity =
        ((velocity.length_squared() - mu / radius) * position - position.dot(velocity) * velocity) / mu;
    // r = p / (1 + e cos(nu)), and half a turn on the cosine changes sign.
    let toward = 1.0 - eccentricity.dot(position) / radius;
    (toward > 0.0).then(|| position.cross(velocity).length_squared() / (mu * toward))
}

/// The impulse that turns the orbit's plane about the craft's position by `angle` radians.
/// A positive angle tilts the direction of motion toward the orbit normal.
///
/// With `opposite_radius_m` the craft's position also becomes an apsis, and the far side of
/// the orbit is that far from the primary. Without it the orbit keeps its shape.
pub fn change_plane(path: &Path, at: Instant, angle: f64, opposite_radius_m: Option<f64>) -> Option<DVec3> {
    let (position, velocity, mu) = coast_state(path, at)?;
    let normal = position.cross(velocity).try_normalize()?;
    let (sin, cos) = angle.sin_cos();
    let heading = along_track(position, velocity)? * cos + normal * sin;
    orbital(position, velocity, turned(position, velocity, mu, heading, opposite_radius_m)?)
}

/// The impulse that gives the orbit `inclination` radians to the plane with unit normal
/// `pole`, turning about the craft's position to the nearer of the two headings that do.
/// `opposite_radius_m` is as in [`change_plane`].
///
/// At latitude `l` above that plane only inclinations from `|l|` to `pi - |l|` exist. One
/// outside that range becomes the nearest inside it.
pub fn set_inclination(
    path: &Path,
    at: Instant,
    pole: DVec3,
    inclination: f64,
    opposite_radius_m: Option<f64>,
) -> Option<DVec3> {
    let (position, velocity, mu) = coast_state(path, at)?;
    let outward = position.try_normalize()?;
    // No east over the pole, where every heading gives a right angle.
    let east = pole.cross(outward).try_normalize()?;
    let north = outward.cross(east);
    // The orbit normal is north cos(az) - east sin(az), so cos(i) = cos(l) cos(az).
    let azimuth = (inclination.cos() / north.dot(pole)).clamp(-1.0, 1.0).acos();
    let northward = along_track(position, velocity)?.dot(north) >= 0.0;
    let heading = east * azimuth.cos() + north * if northward { azimuth.sin() } else { -azimuth.sin() };
    orbital(position, velocity, turned(position, velocity, mu, heading, opposite_radius_m)?)
}

/// The impulse that puts the orbit in the plane with unit `normal`, keeping its shape. The
/// craft has to be in that plane at `at`: see [`next_plane_crossing`].
pub fn match_plane(path: &Path, at: Instant, normal: DVec3) -> Option<DVec3> {
    let (position, velocity, mu) = coast_state(path, at)?;
    let heading = normal.cross(position).try_normalize()?;
    orbital(position, velocity, turned(position, velocity, mu, heading, None)?)
}

/// The velocity with its horizontal part along `heading`.
fn turned(
    position: DVec3,
    velocity: DVec3,
    mu: f64,
    heading: DVec3,
    opposite_radius_m: Option<f64>,
) -> Option<DVec3> {
    let here = position.length();
    let outward = position / here;
    match opposite_radius_m {
        None => {
            let radial = velocity.dot(outward);
            Some(outward * radial + heading * (velocity - outward * radial).length())
        }
        Some(radius) if radius > 0.0 && radius.is_finite() => {
            Some(heading * (2.0 * mu * radius / (here * (here + radius))).sqrt())
        }
        Some(_) => None,
    }
}

/// When `path` next passes through the plane through its primary with unit `normal`, at or
/// after `from`, and whether it is going toward the side `normal` points to. `ascending`
/// asks for one direction only.
///
/// Each coast from `from` on is searched for one revolution, or to its end, or for
/// [`OPEN_CROSSING_SPAN_SECONDS`] when it has neither.
pub fn next_plane_crossing(
    path: &Path,
    from: Instant,
    normal: DVec3,
    ascending: Option<bool>,
) -> Option<(Instant, bool)> {
    path.leg_at(from)?;
    path.legs
        .iter()
        .filter(|leg| leg.end.is_none_or(|end| end > from))
        .find_map(|leg| crossing_on(leg, from.max(leg.start), |position| position.dot(normal), ascending))
}

/// When `path` next is `radius_m` from its primary, at or after `from`, and whether it is
/// going outward. `outward` asks for one direction only. Searched as
/// [`next_plane_crossing`] is. An orbit that only touches the radius, at an apsis, does not
/// cross it.
pub fn next_radius_crossing(
    path: &Path,
    from: Instant,
    radius_m: f64,
    outward: Option<bool>,
) -> Option<(Instant, bool)> {
    path.leg_at(from)?;
    path.legs
        .iter()
        .filter(|leg| leg.end.is_none_or(|end| end > from))
        .find_map(|leg| crossing_on(leg, from.max(leg.start), |position| position.length() - radius_m, outward))
}

pub const OPEN_CROSSING_SPAN_SECONDS: f64 = 30.0 * 86_400.0;
const CROSSING_SAMPLES: usize = 256;

/// The first time after `from` on this leg that `height_of` the position changes sign, and
/// whether it rises.
fn crossing_on(
    leg: &Leg,
    from: Instant,
    height_of: impl Fn(DVec3) -> f64,
    ascending: Option<bool>,
) -> Option<(Instant, bool)> {
    let Motion::Coast { arc, mu } = &leg.motion else { return None };
    let to_end = leg.end.map(|end| (end - from).to_seconds());
    let period = (!arc.is_open()).then(|| arc.period(*mu).to_seconds());
    let span = match (period, to_end) {
        (Some(period), Some(to_end)) => period.min(to_end),
        (Some(span), None) | (None, Some(span)) => span,
        (None, None) => OPEN_CROSSING_SPAN_SECONDS,
    };
    let height = |seconds: f64| {
        let time = from + TimeDelta::from_seconds(seconds);
        leg.local_state_at(time).map(|(position, _)| height_of(position))
    };
    let offsets = sample_offsets(period.map(|period| (period, arc.eccentricity(), arc.time_at_periapsis_passage(*mu))), from, span);
    let mut before = height(offsets[0])?;
    for pair in offsets.windows(2) {
        let after = height(pair[1])?;
        let rising = before <= 0.0 && after > 0.0;
        let falling = before >= 0.0 && after < 0.0;
        if (rising || falling) && ascending.is_none_or(|wanted| wanted == rising) {
            // On the crossing already.
            if before == 0.0 {
                return Some((from + TimeDelta::from_seconds(pair[0]), rising));
            }
            let (mut low, mut high) = (pair[0], pair[1]);
            for _ in 0..60 {
                let mid = 0.5 * (low + high);
                if (height(mid)? < 0.0) == (before < 0.0) {
                    low = mid;
                } else {
                    high = mid;
                }
            }
            return Some((from + TimeDelta::from_seconds(0.5 * (low + high)), rising));
        }
        before = after;
    }
    None
}

/// Seconds after `from` to sample, in order, from 0 to `span`. A closed orbit, given as its
/// period, eccentricity and a periapsis passage, is sampled evenly in eccentric anomaly:
/// even steps of time would pass over both crossings of a very eccentric orbit when they
/// are near its periapsis.
fn sample_offsets(closed: Option<(f64, f64, Instant)>, from: Instant, span: f64) -> Vec<f64> {
    let count = CROSSING_SAMPLES as f64;
    let Some((period, eccentricity, periapsis)) = closed else {
        return (0..=CROSSING_SAMPLES).map(|i| span * i as f64 / count).collect();
    };
    let since_periapsis = (from - periapsis).to_seconds();
    let mut offsets: Vec<f64> = (0..CROSSING_SAMPLES)
        .map(|i| {
            let anomaly = std::f64::consts::TAU * i as f64 / count;
            let after_periapsis = period * (anomaly - eccentricity * anomaly.sin()) / std::f64::consts::TAU;
            (after_periapsis - since_periapsis).rem_euclid(period)
        })
        .filter(|offset| *offset > 0.0 && *offset < span)
        .collect();
    offsets.extend([0.0, span]);
    offsets.sort_by(f64::total_cmp);
    offsets
}

const ESCAPE_SAMPLES: usize = 256;

/// A burn that leaves the primary, from [`escape`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Escape {
    pub time: Instant,
    /// Orbital frame, meters a second.
    pub delta_v: DVec3,
    /// When the craft is the exit radius out. `None` with no exit radius.
    pub exit: Option<Instant>,
    /// Velocity relative to the primary at the exit, or at infinity with no exit radius.
    pub exit_velocity: DVec3,
}

/// The burn along the direction of motion, within one revolution of `from`, that leaves the
/// primary with `excess_speed_m_s` at infinity and is moving most nearly along `toward` when
/// it is `exit_radius_m` out, or at infinity with no radius.
///
/// Both are asked for at the time the craft is at the exit, `toward` for a unit direction.
/// With no exit radius that time is the burn's.
///
/// `None` on an orbit with no period, which is leaving already.
pub fn escape(
    path: &Path,
    from: Instant,
    excess_speed_m_s: f64,
    exit_radius_m: impl Fn(Instant) -> Option<f64>,
    toward: impl Fn(Instant) -> Option<DVec3>,
) -> Option<Escape> {
    let period = path.leg_at(from)?.period()?.to_seconds();
    if !(excess_speed_m_s >= 0.0 && excess_speed_m_s.is_finite()) {
        return None;
    }
    struct Leaving {
        /// The cosine of the angle between the craft's motion at the exit and `toward`.
        along: f64,
        /// Positive when the motion at the exit has yet to turn to `toward`, in the plane.
        short: f64,
        found: Escape,
    }
    let leaving = |seconds: f64| {
        let time = from + TimeDelta::from_seconds(seconds);
        let (position, velocity, mu) = coast_state(path, time)?;
        let radius = position.length();
        let wanted = velocity.try_normalize()? * (excess_speed_m_s.powi(2) + 2.0 * mu / radius).sqrt();
        let eccentricity_vector =
            ((wanted.length_squared() - mu / radius) * position - position.dot(wanted) * wanted) / mu;
        let eccentricity = eccentricity_vector.length();
        let toward_periapsis = eccentricity_vector.try_normalize()?;
        let normal = position.cross(wanted).try_normalize()?;
        let across = normal.cross(toward_periapsis);
        let parameter = position.cross(wanted).length_squared() / mu;
        let since_periapsis = |cos: f64, sin: f64| seconds_since_periapsis(mu, parameter, eccentricity, sin.atan2(cos));
        let here = since_periapsis(position.dot(toward_periapsis) / radius, position.dot(across) / radius);
        // r = p / (1 + e cos(nu)) solved for the anomaly at the exit, on the way out.
        let anomaly_at = |exit: f64| {
            let cos = ((parameter / exit - 1.0) / eccentricity).clamp(-1.0, 1.0);
            (cos, (1.0 - cos * cos).sqrt())
        };
        let exit_at = |there: f64| {
            let (cos, sin) = anomaly_at(there);
            time + TimeDelta::from_seconds(since_periapsis(cos, sin) - here)
        };
        // The exit radius is asked for at the exit, which it sets the time of. The radius
        // at the burn gives a first time, and the radius then is the one used.
        let radius_there = exit_radius_m(time).map(|first| exit_radius_m(exit_at(first)).unwrap_or(first));
        let exit = radius_there.map(exit_at);
        let there = radius_there.unwrap_or(f64::INFINITY);
        let (cos, sin) = anomaly_at(there);
        let heading = (across * (eccentricity + cos) - toward_periapsis * sin)
            .try_normalize()
            // A parabola at infinity, where the speed is zero and the way out is this.
            .unwrap_or(-toward_periapsis);
        let toward = toward(exit.unwrap_or(time))?;
        Some(Leaving {
            along: heading.dot(toward),
            short: heading.cross(toward).dot(normal),
            found: Escape {
                time,
                delta_v: orbital(position, velocity, wanted)?,
                exit,
                exit_velocity: heading * (excess_speed_m_s.powi(2) + 2.0 * mu / there).sqrt(),
            },
        })
    };
    let along = |seconds: f64| leaving(seconds).map_or(f64::NEG_INFINITY, |found| found.along);
    let step = period / ESCAPE_SAMPLES as f64;
    let best = (0..ESCAPE_SAMPLES).map(|i| i as f64 * step).max_by(|a, b| along(*a).total_cmp(&along(*b)))?;
    // `along` is flat at its greatest, which leaves the time loose by the square root of
    // the rounding. `short` crosses zero there, and a later burn turns the exit further.
    let short = |seconds: f64| leaving(seconds).map(|found| found.short);
    Some(leaving(crossing_near(best, step, period, short))?.found)
}

/// Where `f` crosses zero within a sample `step` of `best`, in seconds after the start of a
/// search over one revolution. `best` itself when `f` does not change sign there.
///
/// A greatest or least value found by sampling is loose by the square root of the rounding,
/// because the value is flat there. A quantity that crosses zero at the same place gives
/// the time to the rounding itself, so planning again finds the same burn.
fn crossing_near(best: f64, step: f64, period: f64, f: impl Fn(f64) -> Option<f64>) -> f64 {
    let brackets = |low: f64, high: f64| matches!((f(low), f(high)), (Some(low), Some(high)) if low * high < 0.0);
    // Nothing before the start is read: the path there may be another orbit, or none. When
    // the first sample is the best, the crossing may be just before it, which on a closed
    // orbit is also a revolution later.
    let first = ((best - step).max(0.0), best + step);
    let wrapped = (best == 0.0).then_some((period - step, period));
    let Some((mut low, mut high)) =
        [Some(first), wrapped].into_iter().flatten().find(|(low, high)| brackets(*low, *high))
    else {
        return best;
    };
    let rising = f(high).is_some_and(|high| high > 0.0);
    for _ in 0..60 {
        let middle = 0.5 * (low + high);
        match f(middle) {
            Some(value) if (value > 0.0) == rising => high = middle,
            Some(_) => low = middle,
            None => return best,
        }
    }
    0.5 * (low + high)
}

/// A burn that leaves the primary with a set velocity at infinity, from [`depart`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Departure {
    pub time: Instant,
    /// Orbital frame, meters a second.
    pub delta_v: DVec3,
    /// Position and velocity relative to the primary right after the burn.
    pub position: DVec3,
    pub velocity: DVec3,
}

/// The burn within one revolution of `from` that leaves the primary with velocity `excess`
/// at infinity, as a vector relative to the primary, where that burn is least. A plane
/// change is part of the burn, and moves the best place away from the one that suits the
/// speed alone.
///
/// `None` on an orbit with no period.
pub fn depart(path: &Path, from: Instant, excess: DVec3) -> Option<Departure> {
    let period = path.leg_at(from)?.period()?.to_seconds();
    let toward = excess.try_normalize()?;
    let half = 0.5 * excess.length();
    let burn = |seconds: f64| {
        let time = from + TimeDelta::from_seconds(seconds);
        let (position, velocity, mu) = coast_state(path, time)?;
        let radius = position.length();
        let outward = position / radius;
        // The velocity at `position` of the hyperbola with this asymptote (Battin).
        let d = (mu / ((1.0 + outward.dot(toward)) * radius) + half * half).sqrt();
        let wanted = toward * (d + half) + outward * (d - half);
        let delta_v = orbital(position, velocity, wanted)?;
        delta_v.is_finite().then_some(Departure { time, delta_v, position, velocity: wanted })
    };
    let size = |seconds: f64| burn(seconds).map_or(f64::INFINITY, |found| found.delta_v.length());
    let step = period / ESCAPE_SAMPLES as f64;
    let best = (0..ESCAPE_SAMPLES).map(|i| i as f64 * step).min_by(|a, b| size(*a).total_cmp(&size(*b)))?;
    // The slope of the burn's size, which crosses zero where the size is least.
    let reach = step / 8.0;
    let slope = |seconds: f64| {
        // Nothing before the start of the search is read. The slope there is one-sided.
        let (before, after) = (burn((seconds - reach).max(0.0))?, burn(seconds + reach)?);
        Some(after.delta_v.length_squared() - before.delta_v.length_squared())
    };
    burn(crossing_near(best, step, period, slope))
}

/// Where an orbit that escapes, at `position` and `velocity` about a primary of `mu`, is
/// `radius_m` out on its way away: the seconds until then, and the position and velocity
/// there. `None` for a closed orbit, and for a radius the craft is already past.
pub fn exit_state(mu: f64, position: DVec3, velocity: DVec3, radius_m: f64) -> Option<(f64, DVec3, DVec3)> {
    let radius = position.length();
    let eccentricity_vector =
        ((velocity.length_squared() - mu / radius) * position - position.dot(velocity) * velocity) / mu;
    let eccentricity = eccentricity_vector.length();
    // A burn to exactly escape speed leaves an eccentricity a rounding below one.
    if !(eccentricity >= 1.0 - PARABOLA_TOLERANCE && radius_m >= radius) {
        return None;
    }
    let toward_periapsis = eccentricity_vector.try_normalize()?;
    let across = position.cross(velocity).try_normalize()?.cross(toward_periapsis);
    let parameter = position.cross(velocity).length_squared() / mu;
    let since_periapsis = |cos: f64, sin: f64| seconds_since_periapsis(mu, parameter, eccentricity, sin.atan2(cos));
    let here = since_periapsis(position.dot(toward_periapsis) / radius, position.dot(across) / radius);
    let cos = ((parameter / radius_m - 1.0) / eccentricity).clamp(-1.0, 1.0);
    let sin = (1.0 - cos * cos).sqrt();
    Some((
        since_periapsis(cos, sin) - here,
        (toward_periapsis * cos + across * sin) * radius_m,
        (across * (eccentricity + cos) - toward_periapsis * sin) * (mu / parameter).sqrt(),
    ))
}

/// Below this, `e - 1` is rounding and the orbit is taken as a parabola.
const PARABOLA_TOLERANCE: f64 = 1e-9;

/// Seconds from periapsis to true anomaly `anomaly` on an open orbit with semi-latus rectum
/// `parameter` and `eccentricity` of 1 or more. Negative before periapsis.
fn seconds_since_periapsis(mu: f64, parameter: f64, eccentricity: f64, anomaly: f64) -> f64 {
    let half = (0.5 * anomaly).tan();
    if eccentricity - 1.0 < PARABOLA_TOLERANCE {
        // Barker's equation.
        return 0.5 * (parameter.powi(3) / mu).sqrt() * (half + half.powi(3) / 3.0);
    }
    let semi_major_axis = parameter / (eccentricity * eccentricity - 1.0);
    let hyperbolic = 2.0 * (((eccentricity - 1.0) / (eccentricity + 1.0)).sqrt() * half).atanh();
    (eccentricity * hyperbolic.sinh() - hyperbolic) * (semi_major_axis.powi(3) / mu).sqrt()
}

/// Position and velocity relative to the primary at `at`, and the primary's mu.
///
/// After everything already at `at` has applied, because an impulse added there applies
/// after it too.
fn coast_state(path: &Path, at: Instant) -> Option<(DVec3, DVec3, f64)> {
    let leg = path.leg_at(at)?;
    let Motion::Coast { mu, .. } = &leg.motion else { return None };
    let (position, velocity) = leg.local_state_at(at)?;
    Some((position, velocity, *mu))
}

/// The unit direction of motion with the radial part removed.
fn along_track(position: DVec3, velocity: DVec3) -> Option<DVec3> {
    let normal = position.cross(velocity).try_normalize()?;
    normal.cross(position).try_normalize()
}

fn orbital(position: DVec3, velocity: DVec3, wanted: DVec3) -> Option<DVec3> {
    Some(burn::orbital_basis(position, velocity)?.transpose() * (wanted - velocity))
}

#[cfg(test)]
mod tests {
    use em_foundations::time::TimeDelta;

    use super::*;
    use crate::appearance::Appearance;
    use crate::body::BodyInfo;
    use crate::burn::BurnFrame;
    use crate::flight::{Flight, Options};
    use crate::motive::Motive;
    use crate::system::{BodyDef, System};

    const MU: f64 = 6.674_30e-11 * 5.972e24;

    fn system() -> System {
        let mut system = System::new(6.674_30e-11);
        system
            .insert(BodyDef {
                info: BodyInfo { id: "Earth".into(), mass: 5.972e24, major: true, ..Default::default() },
                motive: Motive::fixed(DVec3::ZERO),
                rotation: None,
                appearance: Appearance::Empty,
            })
            .unwrap();
        system
    }

    /// Periapsis 7000 km, apoapsis 21000 km, deployed at periapsis.
    fn ellipse(system: &System) -> Flight {
        let (rp, ra) = (7.0e6, 21.0e6);
        let speed = (2.0 * MU * ra / (rp * (rp + ra))).sqrt();
        let earth = system.by_name("Earth").unwrap();
        Flight::deploy(system, earth, DVec3::X * rp, DVec3::Y * speed, 1000.0, Instant::J2000, None)
            .unwrap()
    }

    fn last_arc(flight: &Flight) -> (f64, f64) {
        let Motion::Coast { arc, .. } = &flight.path().legs.last().unwrap().motion else {
            panic!("the last leg is a burn")
        };
        (arc.periapsis(), arc.apoapsis().unwrap())
    }

    /// The craft's velocity once it is `radius` out, and the seconds it took, by stepping
    /// the two-body equations.
    fn state_at_radius(mut position: DVec3, mut velocity: DVec3, radius: f64) -> (DVec3, f64) {
        let acceleration = |position: DVec3| -position * MU / position.length().powi(3);
        let mut seconds = 0.0;
        while position.length() < radius {
            // Leapfrog, with a step that is short near the primary.
            let step = 1e-4 * position.length() / velocity.length();
            velocity += acceleration(position) * (0.5 * step);
            position += velocity * step;
            velocity += acceleration(position) * (0.5 * step);
            seconds += step;
        }
        (velocity, seconds)
    }

    #[test]
    fn an_escape_leaves_along_the_direction_asked() {
        let system = system();
        let flight = ellipse(&system);
        let toward = DVec3::new(0.6, -0.8, 0.0);
        for (excess, exit) in [(0.0, Some(9.0e8)), (3_000.0, Some(9.0e8)), (3_000.0, None)] {
            let found = escape(flight.path(), Instant::J2000, excess, |_| exit, |_| Some(toward)).unwrap();
            let delta_v = found.delta_v;
            assert!(delta_v.x > 0.0 && delta_v.y.abs() < 1e-6 && delta_v.z.abs() < 1e-6, "{delta_v:?}");
            let (position, velocity) = flight.path().local_state_at(found.time).unwrap();
            let after = velocity + burn::orbital_basis(position, velocity).unwrap() * delta_v;
            let energy = 0.5 * after.length_squared() - MU / position.length();
            assert!((energy - 0.5 * excess * excess).abs() < 1e-3 * MU / position.length());
            // With no exit radius the direction is the one at infinity, which 400 times
            // the starting radius is close to.
            let (out, seconds) = state_at_radius(position, after, exit.unwrap_or(400.0 * 21.0e6));
            let off = out.angle_between(toward).to_degrees();
            assert!(off < if exit.is_some() { 0.2 } else { 3.0 }, "{excess} {exit:?}: {off} degrees");
            if let Some(at) = found.exit {
                let planned = (at - found.time).to_seconds();
                assert!((planned - seconds).abs() < 2e-3 * seconds, "{excess}: {planned} s, stepped {seconds} s");
                assert!((found.exit_velocity - out).length() < 2e-3 * out.length(), "{:?} {out:?}", found.exit_velocity);
            } else {
                assert!((found.exit_velocity.length() - excess).abs() < 1e-9);
            }
        }
    }

    /// The direction is asked for at the exit, so one that turns with time is met there.
    #[test]
    fn an_escape_meets_a_direction_that_turns_during_the_climb() {
        let system = system();
        let flight = ellipse(&system);
        // A degree a day, as Earth's motion about the Sun turns.
        let toward = |time: Instant| {
            let angle = (time - Instant::J2000).to_seconds() / 86_400.0 * 1.0_f64.to_radians();
            Some(DVec3::new(angle.cos(), angle.sin(), 0.0))
        };
        let found = escape(flight.path(), Instant::J2000, 0.0, |_| Some(9.0e8), toward).unwrap();
        let exit = found.exit.unwrap();
        assert!((exit - found.time).to_seconds() > 5.0 * 86_400.0);
        let off = found.exit_velocity.angle_between(toward(exit).unwrap()).to_degrees();
        assert!(off < 1e-6, "{off} degrees");
    }

    /// A search that starts just before or just after the best burn still finds it
    /// exactly: at once, or a revolution later.
    #[test]
    fn an_escape_is_exact_when_the_best_burn_is_at_the_start_of_the_search() {
        let system = system();
        let flight = ellipse(&system);
        let toward = DVec3::new(0.6, -0.8, 0.0);
        let from = |from: Instant| escape(flight.path(), from, 500.0, |_| Some(9.0e8), |_| Some(toward)).unwrap();
        let best = from(Instant::J2000);
        let period = flight.path().legs[0].period().unwrap();
        for (shift, later) in [(-1e-3, 0.0), (1e-3, 1.0)] {
            let found = from(best.time + TimeDelta::from_seconds(shift));
            let wanted = best.time + period * later;
            assert!((found.time - wanted).to_seconds().abs() < 1e-6, "{shift}: {:?} {wanted:?}", found.time);
            assert!(found.exit_velocity.angle_between(toward).to_degrees() < 1e-6);
        }
    }

    /// A departure reaches the velocity asked for far out, plane change included, and its
    /// state at a radius is where stepping the equations puts it.
    #[test]
    fn a_departure_reaches_the_velocity_asked_for() {
        let system = system();
        let flight = ellipse(&system);
        for excess in [DVec3::new(1_800.0, -2_400.0, 0.0), DVec3::new(1_000.0, 2_000.0, 900.0)] {
            let found = depart(flight.path(), Instant::J2000, excess).unwrap();
            // A search from elsewhere in the revolution finds the same burn.
            let period = flight.path().legs[0].period().unwrap();
            let again = depart(flight.path(), found.time + period * 0.37, excess).unwrap();
            assert!((again.time - (found.time + period)).to_seconds().abs() < 1e-5, "{:?} {:?}", again.time, found.time);
            assert!((again.delta_v - found.delta_v).length() < 1e-6);
            let (position, velocity) = flight.path().local_state_at(found.time).unwrap();
            let after = velocity + burn::orbital_basis(position, velocity).unwrap() * found.delta_v;
            assert!((after - found.velocity).length() < 1e-6);
            let far = 2_000.0 * 21.0e6;
            let (out, seconds) = state_at_radius(position, after, far);
            // At a finite radius the craft is still a little faster than at infinity.
            let left = (excess.length_squared() + 2.0 * MU / far).sqrt();
            assert!((out.length() - left).abs() < 1e-3 * left);
            assert!(out.angle_between(excess).to_degrees() < 0.5, "{} degrees", out.angle_between(excess).to_degrees());
            let (planned, _, velocity_there) = exit_state(MU, position, after, far).unwrap();
            assert!((planned - seconds).abs() < 2e-3 * seconds);
            assert!((velocity_there - out).length() < 2e-3 * out.length());
        }
    }

    #[test]
    fn an_orbit_that_is_leaving_has_no_escape_burn() {
        let system = system();
        let earth = system.by_name("Earth").unwrap();
        let speed = 1.5 * (2.0 * MU / 7.0e6_f64).sqrt();
        let flight =
            Flight::deploy(&system, earth, DVec3::X * 7.0e6, DVec3::Y * speed, 1000.0, Instant::J2000, None).unwrap();
        assert!(escape(flight.path(), Instant::J2000, 0.0, |_| None, |_| Some(DVec3::X)).is_none());
    }

    #[test]
    fn circularizing_at_apoapsis_leaves_a_circle_there() {
        let system = system();
        let options = Options::default();
        let mut flight = ellipse(&system);
        let at = next_apsis(flight.path(), Instant::J2000, Apsis::Apoapsis).unwrap();
        let delta_v = circularize(flight.path(), at).unwrap();
        assert!(delta_v.x > 0.0 && delta_v.y.abs() < 1e-6 && delta_v.z.abs() < 1e-3, "{delta_v:?}");
        flight.impulse(&system, &options, at, delta_v, BurnFrame::Orbital, None, None).unwrap();
        let (periapsis, apoapsis) = last_arc(&flight);
        assert!((periapsis - 21.0e6).abs() < 1.0 && (apoapsis - 21.0e6).abs() < 1.0);
    }

    #[test]
    fn the_opposite_apsis_lands_where_asked() {
        let system = system();
        let options = Options::default();
        let mut flight = ellipse(&system);
        let after = Instant::J2000 + TimeDelta::from_seconds(60.0);
        let at = next_apsis(flight.path(), after, Apsis::Periapsis).unwrap();
        let delta_v = set_opposite_apsis(flight.path(), at, 42.0e6).unwrap();
        flight.impulse(&system, &options, at, delta_v, BurnFrame::Orbital, None, None).unwrap();
        let (periapsis, apoapsis) = last_arc(&flight);
        assert!((periapsis - 7.0e6).abs() < 1.0, "{periapsis}");
        assert!((apoapsis - 42.0e6).abs() < 1.0, "{apoapsis}");
    }

    /// A second node planned from the same instant must see the orbit the first one left.
    #[test]
    fn planning_reads_the_state_after_an_impulse_already_there() {
        let system = system();
        let options = Options::default();
        let mut flight = ellipse(&system);
        let at = next_apsis(flight.path(), Instant::J2000, Apsis::Apoapsis).unwrap();
        let delta_v = circularize(flight.path(), at).unwrap();
        flight.impulse(&system, &options, at, delta_v, BurnFrame::Orbital, None, None).unwrap();
        let again = circularize(flight.path(), at).unwrap();
        assert!(again.length() < 1e-6, "{again:?}");
        // The leg that ended at the node is passed over for the circle after it.
        assert!(next_apsis(flight.path(), Instant::J2000, Apsis::Apoapsis).is_some());
    }

    /// Away from an apsis, a burn along the velocity moves the asked apsis to the asked
    /// radius, and the preview agrees with the orbit flown.
    #[test]
    fn an_apsis_can_be_set_from_anywhere_on_the_orbit() {
        let system = system();
        let options = Options::default();
        for (apsis, radius) in [(Apsis::Apoapsis, 40.0e6), (Apsis::Periapsis, 6.6e6)] {
            for seconds in [900.0, 9_000.0] {
                let mut flight = ellipse(&system);
                let at = Instant::J2000 + TimeDelta::from_seconds(seconds);
                let delta_v = set_apsis(flight.path(), at, apsis, radius).unwrap();
                assert!(delta_v.y.abs() < 1e-6, "{delta_v:?}");
                let shape = shape_after(flight.path(), at, delta_v, BurnFrame::Orbital).unwrap();
                flight.impulse(&system, &options, at, delta_v, BurnFrame::Orbital, None, None).unwrap();
                let (periapsis, apoapsis) = last_arc(&flight);
                let set = if apsis == Apsis::Apoapsis { apoapsis } else { periapsis };
                assert!((set - radius).abs() < 1.0, "{apsis:?} {seconds} {set}");
                assert!((shape.periapsis_m - periapsis).abs() < 1.0, "{shape:?} {periapsis}");
                assert!((shape.apoapsis_m.unwrap() - apoapsis).abs() < 1.0, "{shape:?} {apoapsis}");
            }
        }
    }

    #[test]
    fn an_apsis_out_of_reach_has_no_solution() {
        let system = system();
        let flight = ellipse(&system);
        // About 12000 km out and climbing.
        let at = Instant::J2000 + TimeDelta::from_seconds(3_000.0);
        let (position, velocity) = flight.path().local_state_at(at).unwrap();
        let here = position.length();
        let level = position.cross(velocity).length() / velocity.length();
        assert!(level < here * 0.99);
        assert!(set_apsis(flight.path(), at, Apsis::Apoapsis, here * 0.9).is_none());
        assert!(set_apsis(flight.path(), at, Apsis::Periapsis, 0.5 * (level + here)).is_none());
        assert!(set_apsis(flight.path(), at, Apsis::Periapsis, level * 0.9).is_some());
        // At periapsis, the craft's own radius asks for a circle.
        let circle = set_apsis(flight.path(), Instant::J2000, Apsis::Apoapsis, 7.0e6).unwrap();
        let shape = shape_after(flight.path(), Instant::J2000, circle, BurnFrame::Orbital).unwrap();
        assert!((shape.apoapsis_m.unwrap() - 7.0e6).abs() < 1.0, "{shape:?}");
    }

    fn last_normal(flight: &Flight, at: Instant) -> DVec3 {
        let (position, velocity) = flight.path().legs.last().unwrap().local_state_at(at).unwrap();
        position.cross(velocity).normalize()
    }

    /// The ellipse lies in the XY plane. Turning it 10 degrees at periapsis tilts its normal
    /// by 10 degrees and leaves both apsides where they were.
    #[test]
    fn a_plane_change_turns_the_plane_and_keeps_the_shape() {
        let system = system();
        let options = Options::default();
        let mut flight = ellipse(&system);
        let at = Instant::J2000 + TimeDelta::from_seconds(900.0);
        assert!((opposite_radius(flight.path(), Instant::J2000).unwrap() - 21.0e6).abs() < 1.0);
        let delta_v = change_plane(flight.path(), at, 10.0_f64.to_radians(), None).unwrap();
        flight.impulse(&system, &options, at, delta_v, BurnFrame::Orbital, None, None).unwrap();
        let tilt = last_normal(&flight, at).angle_between(DVec3::Z).to_degrees();
        assert!((tilt - 10.0).abs() < 1e-6, "{tilt}");
        let (periapsis, apoapsis) = last_arc(&flight);
        assert!((periapsis - 7.0e6).abs() < 1.0 && (apoapsis - 21.0e6).abs() < 1.0, "{periapsis} {apoapsis}");
    }

    #[test]
    fn a_plane_change_can_set_the_far_side_of_the_orbit() {
        let system = system();
        let options = Options::default();
        let mut flight = ellipse(&system);
        let at = Instant::J2000;
        let delta_v = change_plane(flight.path(), at, -4.0_f64.to_radians(), Some(30.0e6)).unwrap();
        flight.impulse(&system, &options, at, delta_v, BurnFrame::Orbital, None, None).unwrap();
        let tilt = last_normal(&flight, at).angle_between(DVec3::Z).to_degrees();
        assert!((tilt - 4.0).abs() < 1e-6, "{tilt}");
        let (periapsis, apoapsis) = last_arc(&flight);
        assert!((periapsis - 7.0e6).abs() < 1.0 && (apoapsis - 30.0e6).abs() < 1.0, "{periapsis} {apoapsis}");
    }

    /// At periapsis the craft is on +X moving along +Y, with the orbit normal +Z. A positive
    /// angle burns toward the normal and tips the new normal toward -Y.
    #[test]
    fn a_positive_plane_change_tilts_the_motion_toward_the_normal() {
        let system = system();
        let options = Options::default();
        let mut flight = ellipse(&system);
        let delta_v = change_plane(flight.path(), Instant::J2000, 10.0_f64.to_radians(), None).unwrap();
        assert!(delta_v.y > 0.0, "{delta_v:?}");
        flight.impulse(&system, &options, Instant::J2000, delta_v, BurnFrame::Orbital, None, None).unwrap();
        let normal = last_normal(&flight, Instant::J2000);
        assert!(normal.y < 0.0 && normal.z > 0.0, "{normal:?}");
    }

    /// Away from the apsides, the far side is where the orbit is half a turn on.
    #[test]
    fn the_opposite_radius_is_the_orbit_half_a_turn_on() {
        let system = system();
        let flight = ellipse(&system);
        let path = flight.path();
        let at = Instant::J2000 + TimeDelta::from_seconds(3_000.0);
        let (here, _) = path.local_state_at(at).unwrap();
        let period = path.legs[0].period().unwrap().to_seconds();
        let opposite = (0..200_000)
            .map(|i| path.local_state_at(at + TimeDelta::from_seconds(period * f64::from(i) / 200_000.0)).unwrap().0)
            .min_by(|a, b| a.normalize().dot(here.normalize()).total_cmp(&b.normalize().dot(here.normalize())))
            .unwrap();
        let found = opposite_radius(path, at).unwrap();
        assert!((found - opposite.length()).abs() < 1e-3 * found, "{found} {}", opposite.length());
    }

    /// Eccentricity 0.99, with both crossings within 20 minutes of periapsis in a period of
    /// 67 days. Samples even in time would step over the pair.
    #[test]
    fn both_plane_crossings_near_a_fast_periapsis_are_found() {
        let system = system();
        let (rp, ra) = (7.0e6, 7.0e6 * 199.0);
        let speed = (2.0 * MU * ra / (rp * (rp + ra))).sqrt();
        let earth = system.by_name("Earth").unwrap();
        let flight =
            Flight::deploy(&system, earth, DVec3::X * rp, DVec3::Y * speed, 1000.0, Instant::J2000, None).unwrap();
        let path = flight.path();
        let period = path.legs[0].period().unwrap();
        let tilt = 20.0_f64.to_radians();
        let normal = DVec3::new(tilt.sin(), 0.0, tilt.cos());
        let from = Instant::J2000 + period - TimeDelta::from_seconds(5_000.0);
        for ascending in [true, false] {
            let (at, rising) = next_plane_crossing(path, from, normal, Some(ascending)).unwrap();
            assert_eq!(rising, ascending);
            assert!((at - from).to_seconds() < 10_000.0, "{ascending} {}", (at - from).to_seconds());
            let (position, _) = path.local_state_at(at).unwrap();
            assert!(position.x.abs() < 1.0, "{position:?}");
        }
    }

    /// A crossing past the end of the leg the craft is on is found on the leg after it.
    #[test]
    fn a_plane_crossing_is_found_past_a_later_impulse() {
        let system = system();
        let options = Options::default();
        let mut flight = ellipse(&system);
        let tilt = 20.0_f64.to_radians();
        let normal = DVec3::new(tilt.sin(), 0.0, tilt.cos());
        let (first, _) = next_plane_crossing(flight.path(), Instant::J2000, normal, None).unwrap();
        let before = Instant::J2000 + (first - Instant::J2000) * 0.5;
        flight.impulse(&system, &options, before, DVec3::X * 50.0, BurnFrame::Orbital, None, None).unwrap();
        let (at, _) = next_plane_crossing(flight.path(), Instant::J2000, normal, None).unwrap();
        assert!(at > before);
        let (position, _) = flight.path().local_state_at(at).unwrap();
        assert!(position.dot(normal).abs() < 1e-3, "{position:?}");
    }

    /// A plane tilted 20 degrees about the Y axis. The ellipse meets it on the Y axis, going
    /// up at one crossing and down at the other, and a burn at either puts it in the plane.
    #[test]
    fn matching_a_plane_at_a_crossing_puts_the_orbit_in_it() {
        let system = system();
        let options = Options::default();
        let tilt = 20.0_f64.to_radians();
        let normal = DVec3::new(tilt.sin(), 0.0, tilt.cos());
        for ascending in [true, false] {
            let mut flight = ellipse(&system);
            let (at, rising) =
                next_plane_crossing(flight.path(), Instant::J2000, normal, Some(ascending)).unwrap();
            assert_eq!(rising, ascending);
            let (position, _) = flight.path().local_state_at(at).unwrap();
            assert!(position.dot(normal).abs() < 1e-3 && position.x.abs() < 1.0, "{position:?}");
            let delta_v = match_plane(flight.path(), at, normal).unwrap();
            flight.impulse(&system, &options, at, delta_v, BurnFrame::Orbital, None, None).unwrap();
            let off = last_normal(&flight, at).angle_between(normal).to_degrees();
            assert!(off < 1e-6, "{off}");
            let (periapsis, apoapsis) = last_arc(&flight);
            assert!((periapsis - 7.0e6).abs() < 1.0 && (apoapsis - 21.0e6).abs() < 1.0);
        }
    }

    #[test]
    fn apsides_come_in_order_and_after_the_instant_asked() {
        let system = system();
        let flight = ellipse(&system);
        let path = flight.path();
        let apoapsis = next_apsis(path, Instant::J2000, Apsis::Apoapsis).unwrap();
        let periapsis = next_apsis(path, Instant::J2000, Apsis::Periapsis).unwrap();
        assert!(Instant::J2000 < apoapsis && apoapsis < periapsis);
        assert!(next_apsis(path, Instant::J2000 - TimeDelta::from_seconds(1.0), Apsis::Apoapsis).is_none());
        let later = next_apsis(path, apoapsis, Apsis::Apoapsis).unwrap();
        assert!(((later - apoapsis).to_seconds() - (periapsis - Instant::J2000).to_seconds()).abs() < 1e-3);
    }
}
