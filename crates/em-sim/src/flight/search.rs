//! Following a coast: sphere-of-influence joins and impacts.

use em_foundations::time::{Instant, TimeDelta};
use glam::DVec3;

use super::path::{KeyframeKind, Motion};
use super::{Flight, Options};
use crate::crossing::{self, Crossing, Traveler};
use crate::id::BodyIndex;
use crate::motive::kepler::KeplerMotive;
use crate::system::System;
use crate::{collision, influence, patch, propagate};

/// A second of flight past a join, so the next search does not find the same crossing.
pub(super) const JOIN_CLEARANCE: TimeDelta = TimeDelta::from_seconds(1.0);

/// Closer to a parabola than this, in eccentricity, and the conic is not used as it stands.
const PARABOLIC_BAND: f64 = 1e-6;
/// The fraction of its speed a near-parabolic state gains to become a usable hyperbola.
const PARABOLIC_NUDGE: f64 = 1e-5;

/// The conic through this state, for a coast leg.
///
/// A parabola has no finite semi-major axis, and next to one the elements lose their digits:
/// `a` and `e` come from separate formulas and can disagree about which side they are on.
/// Such a state is given [`PARABOLIC_NUDGE`] more speed, 0.1 m/s at Earth escape, which
/// makes it a hyperbola with elements that work. The craft's later path differs by that
/// much from the one asked for.
pub(super) fn coast_arc(
    primary: &str,
    mu: f64,
    position: DVec3,
    velocity: DVec3,
    time: Instant,
) -> Option<KeplerMotive> {
    let usable = |arc: &KeplerMotive| {
        let (a, e) = (arc.semi_major_axis(), arc.eccentricity());
        (e - 1.0).abs() > PARABOLIC_BAND && (e < 1.0) == (a > 0.0)
    };
    let escape_speed = (2.0 * mu / position.length()).sqrt();
    let near_escape = (velocity.length() / escape_speed - 1.0).abs() < PARABOLIC_NUDGE;
    match patch::arc_from_state(primary, mu, position, velocity, time) {
        Some(arc) if usable(&arc) => Some(arc),
        _ if near_escape => {
            let nudged = velocity * (escape_speed * (1.0 + PARABOLIC_NUDGE) / velocity.length());
            patch::arc_from_state(primary, mu, position, nudged, time).filter(usable)
        }
        _ => None,
    }
}

/// One coast, followed past its leg's end, for the searches.
struct ArcPath<'a> {
    system: &'a System,
    primary: BodyIndex,
    arc: &'a KeplerMotive,
    mu: f64,
}

impl ArcPath<'_> {
    /// `2 pi sqrt(|a|^3 / mu)`: the period of a closed orbit, and the same time constant
    /// for a hyperbola, which has no period.
    fn timescale(&self) -> f64 {
        let a = self.arc.semi_major_axis().abs();
        std::f64::consts::TAU * (a * a * a / self.mu).sqrt()
    }
}

impl ArcPath<'_> {
    /// For an open arc, a time by which it has left the primary's sphere, and how long
    /// after periapsis that is, in seconds.
    ///
    /// The conic's time constant is no guide to this. A fast hyperbola's shrinks with its
    /// speed while the sphere does not, and one near a parabola has a time constant of
    /// centuries.
    fn open_exit(&self, from: Instant) -> Option<(Instant, f64)> {
        /// The sphere is measured at one instant and can be larger later.
        const MARGIN: f64 = 1.5;
        if !self.arc.is_open() {
            return None;
        }
        let edge = influence::soi_at(self.system, self.primary, from)?.bounding_radius() * MARGIN;
        let (a, e) = (self.arc.semi_major_axis(), self.arc.eccentricity());
        // r = a (1 - e cosh H), with a negative.
        let hyperbolic = em_foundations::math::acosh(((1.0 - edge / a) / e).max(1.0));
        let mean = e * em_foundations::math::sinh(hyperbolic) - hyperbolic;
        let rate = (self.mu / (a * a * a).abs()).sqrt();
        let after_periapsis = mean / rate;
        let exit =
            self.arc.time_at_periapsis_passage(self.mu) + TimeDelta::from_seconds(after_periapsis);
        (exit.is_finite() && after_periapsis > 0.0).then_some((exit, after_periapsis))
    }
}

impl Traveler for ArcPath<'_> {
    fn state_at(&self, time: Instant) -> Option<(DVec3, DVec3)> {
        let (position, velocity) = self.arc.state_vectors(time, self.mu)?;
        let (primary_position, primary_velocity) =
            propagate::state_at(self.system, self.primary, time)?;
        Some((primary_position + position, primary_velocity + velocity))
    }

    fn local_state_at(&self, time: Instant) -> Option<(DVec3, DVec3)> {
        self.arc.state_vectors(time, self.mu)
    }

    fn period_at(&self, _time: Instant) -> Option<TimeDelta> {
        let period = self.arc.period(self.mu);
        (!self.arc.is_open() && period.is_finite() && period.to_seconds() > 0.0).then_some(period)
    }

    fn timescale_at(&self, time: Instant) -> Option<TimeDelta> {
        // Sets the sampling density. An open arc is sampled no more coarsely than its
        // passage through the sphere calls for.
        let scale = match self.open_exit(time) {
            Some((_, after_periapsis)) => self.timescale().min(after_periapsis),
            None => self.timescale(),
        };
        scale.is_finite().then(|| TimeDelta::from_seconds(scale))
    }
}

/// Follow the open coast to `until`, or as far as the search looks, laying down joins and
/// ending the track on an impact.
pub(super) fn advance(system: &System, options: &Options, builder: &mut Flight, until: Option<Instant>) {
    while builder.path.end.is_none() && builder.joins < options.max_joins {
        let Some(leg) = builder.path.legs.last() else { return };
        let Motion::Coast { arc, mu } = &leg.motion else { return };
        let Some(primary) = system.index_of(leg.primary) else { return };
        let arc = arc.clone();
        let path = ArcPath { system, primary, arc: &arc, mu: *mu };

        let scale = path.timescale();
        if !(scale.is_finite() && scale > 0.0) {
            return;
        }
        // Anchored at the leg's start, so searching in slices does not move the horizon.
        let horizon = match path.open_exit(leg.start) {
            Some((exit, _)) => exit,
            None => leg.start + TimeDelta::from_seconds(scale * options.search_revolutions),
        };
        let window_end = until.map_or(horizon, |until| until.min(horizon));
        if window_end <= builder.cursor {
            return;
        }
        let window = (builder.cursor, window_end);

        // A conic about its own primary reaches the surface only if its periapsis does.
        let impact = (arc.periapsis() <= system.radius(primary))
            .then(|| collision::impact_with(system, &path, primary, window))
            .flatten();
        let join = next_join(system, &path, primary, window);

        match (impact, join) {
            (Some(impact), join) if join.as_ref().is_none_or(|(c, _)| impact.time <= c.time) => {
                builder.finish(impact.time, KeyframeKind::Impact(system.id(primary)), None);
                return;
            }
            (_, Some((crossing, next_primary))) => {
                let time = crossing.time;
                let Some((primary_position, primary_velocity)) =
                    propagate::state_at(system, next_primary, time)
                else {
                    builder.cursor = window_end;
                    return;
                };
                let pushed = builder.push_coast(
                    system,
                    next_primary,
                    crossing.position - primary_position,
                    crossing.velocity - primary_velocity,
                    time,
                );
                if pushed.is_err() {
                    builder.cursor = window_end;
                    return;
                }
                let kind = if crossing.entering {
                    KeyframeKind::SoiEnter(system.id(crossing.body))
                } else {
                    KeyframeKind::SoiExit(system.id(crossing.body))
                };
                builder.keyframe(time, kind, None);
                builder.joins += 1;
                builder.cursor = time + JOIN_CLEARANCE;
            }
            _ => {
                builder.cursor = window_end;
                return;
            }
        }
    }
}

/// The first crossing in `window` that changes primary, and the new primary.
///
/// Leaving the primary's own sphere hands the craft to the next body out; entering a
/// child's hands it to that child. Any other crossing changes nothing and is skipped.
fn next_join(
    system: &System,
    path: &ArcPath,
    primary: BodyIndex,
    window: (Instant, Instant),
) -> Option<(Crossing, BodyIndex)> {
    let targets = influence::spheres_within_at(system, primary, window.0);
    if targets.is_empty() {
        return None;
    }
    let (mut from, end) = window;
    while from < end {
        let found = crossing::first_crossing_of(system, path, &targets, from, end - from)?;
        let next_primary = match (found.body == primary, found.entering) {
            (true, false) => influence::primary_at(system, primary, found.time),
            (false, true) => Some(found.body),
            _ => None,
        };
        if let Some(next_primary) = next_primary {
            return Some((found, next_primary));
        }
        from = found.time + JOIN_CLEARANCE;
    }
    None
}
