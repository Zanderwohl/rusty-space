//! Working an impulse out from the settings kept on it, and doing so again for every
//! impulse a change to the log comes before.

use std::collections::BTreeSet;

use em_foundations::time::{Instant, TimeDelta};
use em_sim::crossing::BodyPath;
use em_sim::flight::maneuver::{self, Apsis};
use em_sim::{influence, propagate};
use em_sim::system::System;
use glam::DVec3;

use crate::compile::{Compiled, Options, compile_after, compile_family};
use crate::event::{BurnFrame, BurnPlace, EscapeWay, Event, EventKind, Goal, Plane, PlanePlace};
use crate::id::{CraftId, EventId};
use crate::log::MissionLog;
use crate::plan::{self, Approach};
use crate::planetary;
use crate::track::Track;

/// An impulse a [`Goal`] asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Planned {
    pub time: Instant,
    pub delta_v: DVec3,
    pub frame: BurnFrame,
}

/// What an impulse is planned against.
pub struct Base<'a> {
    /// The craft's track without the impulse being planned.
    pub track: &'a Track,
    /// Where the search for an apsis or a plane crossing starts.
    pub from: Instant,
    /// When a goal placed "at time" burns.
    pub at_time: Instant,
}

impl<'a> Base<'a> {
    /// For an impulse already at `time`, with `before` from [`track_before`]. The search
    /// starts half a revolution earlier, so a goal placed at an apsis or a node means the
    /// passage nearest the impulse, and planning again leaves it where it is.
    pub fn for_node(before: &'a Track, time: Instant) -> Self {
        let from = before.legs.last().map_or(time, |leg| match leg.period() {
            Some(period) => (time - period * 0.5).max(leg.start),
            None => leg.start,
        });
        Self { track: before, from, at_time: time }
    }

    pub fn place_time(&self, system: &System, at: BurnPlace) -> Option<Instant> {
        match at {
            BurnPlace::Altitude { altitude_m } => {
                let radius = surface_radius(system, self.track, self.from)? + altitude_m;
                let crossing = |outward| {
                    maneuver::next_radius_crossing(self.track, self.from, radius, Some(outward)).map(|(time, _)| time)
                };
                // The nearer to `at_time`, so planning an impulse again keeps its passage.
                let away = |time: &Instant| (*time - self.at_time).to_seconds().abs();
                [crossing(true), crossing(false)].into_iter().flatten().min_by(|a, b| away(a).total_cmp(&away(b)))
            }
            BurnPlace::Periapsis => maneuver::next_apsis(self.track, self.from, Apsis::Periapsis),
            BurnPlace::Apoapsis => maneuver::next_apsis(self.track, self.from, Apsis::Apoapsis),
            BurnPlace::Time => Some(self.at_time),
        }
    }

    /// Nodes are on `plane` about the primary.
    pub fn plane_time(&self, system: &System, at: PlanePlace, plane: Plane) -> Option<Instant> {
        let ascending = match at {
            PlanePlace::Time => return Some(self.at_time),
            PlanePlace::AscendingNode => true,
            PlanePlace::DescendingNode => false,
        };
        let pole = pole_of(system, self.track, self.from, plane)?;
        maneuver::next_plane_crossing(self.track, self.from, pole, Some(ascending)).map(|(time, _)| time)
    }
}

/// `track` as it would be without the impulse `event` at `time`: the legs before it, with
/// the last left to coast on.
pub fn track_before(track: &Track, event: EventId, time: Instant) -> Track {
    let mut before = track.clone();
    let id = Some(event.as_u128());
    // By the impulse's own keyframe where it has one: a centered burn starts before `time`,
    // and another event at `time` can have closed the impulse's leg with no length.
    match track.keyframes.iter().position(|keyframe| keyframe.event == id) {
        Some(own) => {
            before.path.legs.truncate(track.legs_before(own));
            before.path.keyframes.truncate(own);
        }
        // An impulse that is not in the track, or did not apply.
        None => {
            before.path.legs.retain(|leg| leg.start < time || leg.end == Some(time));
            before.path.keyframes.retain(|keyframe| keyframe.time < time);
        }
    }
    if let Some(last) = before.path.legs.last_mut() {
        last.end = None;
    }
    before.path.end = None;
    before
}

/// The rotation pole of the primary `track` is about at `time`, in simulation axes.
pub fn pole(system: &System, track: &Track, time: Instant) -> Option<DVec3> {
    pole_of(system, track, time, Plane::Equator)
}

/// The unit normal of `plane` about the primary `track` is about at `time`.
pub fn pole_of(system: &System, track: &Track, time: Instant, plane: Plane) -> Option<DVec3> {
    let primary = system.index_of(track.leg_at(time)?.primary)?;
    Some(plane.to_ecliptic(system, primary) * DVec3::Z)
}

/// The radius of the primary `track` is about at `time`, meters.
pub fn surface_radius(system: &System, track: &Track, time: Instant) -> Option<f64> {
    Some(system.radius(system.index_of(track.leg_at(time)?.primary)?))
}

/// The closest approach a Match velocity goal burns at: the nearest the base track comes to
/// the target on its last leg. `None` for any other goal.
///
/// The search starts where that leg does, whatever the clock or the impulse's time, so
/// planning the impulse again finds the same approach.
pub fn approach_for(system: &System, base: &Base, goal: &Goal) -> Option<Approach> {
    let Goal::MatchVelocity { target } = goal else { return None };
    let target = BodyPath::new(system, system.by_name(target)?);
    plan::closest_approach(system, base.track, &target, base.track.legs.last()?.start)
}

/// An escape burn and what the craft is doing once it is out of the primary's sphere.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EscapePlan {
    pub burn: maneuver::Escape,
    /// Velocity about the primary's parent on leaving the sphere, meters a second.
    pub velocity_after: DVec3,
    /// The primary's own velocity about its parent then.
    pub primary_velocity: DVec3,
}

/// The burn an [`Goal::Escape`] asks for. The primary's motion and the size of its sphere
/// are read at the time the craft reaches the sphere's edge.
pub fn escape(system: &System, base: &Base, way: EscapeWay, excess_m_s: f64) -> Option<EscapePlan> {
    let sign = match way {
        EscapeWay::Fastest => 1.0,
        EscapeWay::Slowest => -1.0,
    };
    let primary = system.index_of(base.track.leg_at(base.from)?.primary)?;
    let primary_velocity = |time: Instant| Some(propagate::local_state_at(system, primary, time)?.1);
    let toward = |time: Instant| (primary_velocity(time)? * sign).try_normalize();
    let exit = |time: Instant| Some(influence::soi_at(system, primary, time)?.bounding_radius());
    let burn = maneuver::escape(base.track, base.from, excess_m_s, exit, toward)?;
    let primary_velocity = primary_velocity(burn.exit.unwrap_or(burn.time))?;
    Some(EscapePlan { burn, velocity_after: primary_velocity + burn.exit_velocity, primary_velocity })
}

/// A [`Goal::Return`] burn and the orbit about the parent it leaves the craft on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReturnPlan {
    pub time: Instant,
    /// Orbital frame, meters a second.
    pub delta_v: DVec3,
    /// When the craft leaves the moon's sphere.
    pub exit: Instant,
    /// Velocity about the parent then, and the moon's own.
    pub velocity_after: DVec3,
    pub primary_velocity: DVec3,
    /// Which apsis about the parent is at the altitude asked for, and the speed there.
    pub apsis: Apsis,
    pub apsis_speed: f64,
}

/// A change of the velocity at infinity below this, meters a second, ends the search of
/// [`return_from`]. From the Moon it moves an apsis at the Earth by under a millimeter.
const RETURN_SETTLED_M_S: f64 = 1e-11;
const RETURN_STEPS_MOST: usize = 60;

/// The burn a [`Goal::Return`] asks for: an [`escape`] against the moon's motion for an
/// apsis below the moon, along it for one above, with the velocity at infinity that puts
/// the apsis `altitude_m` above the parent.
///
/// The orbit about the parent is read where the craft leaves the moon's sphere, as the
/// compiler does. `None` for an altitude the least escape already passes: one between the
/// periapsis and the apoapsis of a craft that leaves with nothing to spare.
pub fn return_from(system: &System, base: &Base, altitude_m: f64) -> Option<ReturnPlan> {
    let track = base.track;
    let primary = system.index_of(track.leg_at(base.from)?.primary)?;
    let parent = influence::primary_at(system, primary, base.from)?;
    let mu = |body| system.gravitational_constant() * system.mass(body);
    let (primary_mu, parent_mu) = (mu(primary), mu(parent));
    let wanted = system.radius(parent) + altitude_m;
    let (moon_position, moon_velocity) = propagate::local_state_at(system, primary, base.from)?;
    let (distance, moon_speed) = (moon_position.length(), moon_velocity.length());
    let (apsis, way) = match wanted < distance {
        true => (Apsis::Periapsis, EscapeWay::Slowest),
        false => (Apsis::Apoapsis, EscapeWay::Fastest),
    };
    // The plan for a velocity at infinity, and how far its apsis is from the one wanted, as
    // a difference of reciprocals: that of an apoapsis passes through zero when the craft
    // escapes the parent too, where the apoapsis itself jumps from infinity.
    let leaving = |excess: f64| {
        let found = escape(system, base, way, excess)?.burn;
        let (position, velocity) = track.local_state_at(found.time)?;
        let velocity = velocity + em_sim::burn::orbital_basis(position, velocity)? * found.delta_v;
        let mut edge = influence::soi_at(system, primary, found.time)?.bounding_radius();
        let mut exit = maneuver::exit_state(primary_mu, position, velocity, edge)?;
        for _ in 0..2 {
            let at = found.time + TimeDelta::from_seconds(exit.0);
            edge = influence::soi_at(system, primary, at)?.radius_toward(exit.1);
            exit = maneuver::exit_state(primary_mu, position, velocity, edge)?;
        }
        let at = found.time + TimeDelta::from_seconds(exit.0);
        let (moon_position, primary_velocity) = propagate::local_state_at(system, primary, at)?;
        let (position, velocity) = (moon_position + exit.1, primary_velocity + exit.2);
        let parameter = position.cross(velocity).length_squared() / parent_mu;
        let energy = 0.5 * velocity.length_squared() - parent_mu / position.length();
        let eccentricity = (1.0 + 2.0 * energy * parameter / parent_mu).max(0.0).sqrt();
        let reciprocal = match apsis {
            Apsis::Periapsis => (1.0 + eccentricity) / parameter,
            Apsis::Apoapsis => (1.0 - eccentricity) / parameter,
        };
        let plan = ReturnPlan {
            time: found.time,
            delta_v: found.delta_v,
            exit: at,
            velocity_after: velocity,
            primary_velocity,
            apsis,
            apsis_speed: (2.0 * (energy + parent_mu / wanted)).max(0.0).sqrt(),
        };
        let miss = match apsis {
            Apsis::Periapsis => 1.0 / wanted - reciprocal,
            Apsis::Apoapsis => reciprocal - 1.0 / wanted,
        };
        miss.is_finite().then_some((plan, miss))
    };
    // The speed at the edge of the sphere that stops the craft about the parent, for a
    // periapsis, or frees it from the parent, for an apoapsis. No apsis needs more.
    let edge = influence::soi_at(system, primary, base.from)?.bounding_radius();
    let most_at_edge = match apsis {
        Apsis::Periapsis => moon_speed,
        Apsis::Apoapsis => (2.0 * parent_mu / distance).sqrt() - moon_speed,
    };
    let mut high = (most_at_edge * most_at_edge - 2.0 * primary_mu / edge).max(0.0).sqrt();
    let mut low = 0.0;
    let (mut found, mut miss_low) = leaving(low)?;
    let (_, mut miss_high) = leaving(high)?;
    if !(miss_low > 0.0 && miss_high < 0.0) {
        return (miss_low == 0.0).then_some(found);
    }
    // False position. An end that stays put twice running has its miss halved, so both
    // ends keep closing in (Illinois).
    let mut moved_low = None;
    let mut settled = false;
    for _ in 0..RETURN_STEPS_MOST {
        let middle = (low * miss_high - high * miss_low) / (miss_high - miss_low);
        let (plan, miss) = leaving(middle)?;
        found = plan;
        let is_low = miss > 0.0;
        if is_low {
            (low, miss_low) = (middle, miss);
        } else {
            (high, miss_high) = (middle, miss);
        }
        match (is_low, moved_low == Some(is_low)) {
            (true, true) => miss_high *= 0.5,
            (false, true) => miss_low *= 0.5,
            _ => {}
        }
        moved_low = Some(is_low);
        if high - low < RETURN_SETTLED_M_S || miss == 0.0 {
            settled = true;
            break;
        }
    }
    // An answer the search stopped short of would not be found again from another start.
    settled.then_some(found)
}

/// The impulse `goal` asks for. `None` when it has no solution, and for a transfer with no
/// flight time, whose impulse is a chosen candidate. `approach` is what Match velocity burns at.
pub fn impulse(system: &System, base: &Base, goal: &Goal, approach: Option<Approach>) -> Option<Planned> {
    let track = base.track;
    let orbital = |time: Instant, delta_v: DVec3| Planned { time, delta_v, frame: BurnFrame::Orbital };
    let set_apsis = |apsis: Apsis, at: BurnPlace, altitude_m: f64| {
        let time = base.place_time(system, at)?;
        let radius = surface_radius(system, track, time)? + altitude_m;
        Some(orbital(time, maneuver::set_apsis(track, time, apsis, radius)?))
    };
    match goal {
        Goal::Escape { way, excess_m_s } => {
            let found = escape(system, base, *way, *excess_m_s)?;
            Some(orbital(found.burn.time, found.burn.delta_v))
        }
        Goal::Spiral { altitude_m } => {
            let time = base.at_time;
            let radius = surface_radius(system, track, time)? + altitude_m;
            Some(orbital(time, maneuver::spiral(track, time, radius)?))
        }
        Goal::Return { altitude_m } => {
            let found = return_from(system, base, *altitude_m)?;
            Some(orbital(found.time, found.delta_v))
        }
        Goal::Capture { apoapsis_altitude_m } => {
            let time = maneuver::next_arrival_periapsis(track, base.from)?;
            let delta_v = match apoapsis_altitude_m {
                Some(altitude_m) => {
                    let radius = surface_radius(system, track, time)? + altitude_m;
                    maneuver::set_opposite_apsis(track, time, radius)?
                }
                None => maneuver::circularize(track, time)?,
            };
            Some(orbital(time, delta_v))
        }
        Goal::Transfer { target, flight_seconds, pass } => {
            let body = system.by_name(target)?;
            let depart = base.at_time;
            let arrive = depart + TimeDelta::from_seconds((*flight_seconds)?);
            if planetary::reaches(system, track, body, depart) {
                // The burn is looked for within a revolution, as an apsis is.
                let found = planetary::transfer(system, track, body, base.from, arrive, *pass)?;
                return Some(Planned { time: found.depart, delta_v: found.delta_v, frame: BurnFrame::Inertial });
            }
            let target = BodyPath::new(system, body);
            let transfer = plan::transfer(system, track, depart, &target, arrive)?;
            Some(Planned { time: depart, delta_v: transfer.departure_delta_v, frame: BurnFrame::Inertial })
        }
        Goal::Circularize { at } => {
            let time = base.place_time(system, *at)?;
            Some(orbital(time, maneuver::circularize(track, time)?))
        }
        Goal::Apoapsis { at, altitude_m } => set_apsis(Apsis::Apoapsis, *at, *altitude_m),
        Goal::Periapsis { at, altitude_m } => set_apsis(Apsis::Periapsis, *at, *altitude_m),
        Goal::Plane { at, angle_deg, inclination_to, opposite_altitude_m } => {
            let time = base.plane_time(system, *at, inclination_to.unwrap_or(Plane::Equator))?;
            let opposite = match opposite_altitude_m {
                Some(altitude_m) => Some(surface_radius(system, track, time)? + altitude_m),
                None => None,
            };
            let angle = angle_deg.to_radians();
            let delta_v = match inclination_to {
                Some(plane) => {
                    maneuver::set_inclination(track, time, pole_of(system, track, time, *plane)?, angle, opposite)?
                }
                None => maneuver::change_plane(track, time, angle, opposite)?,
            };
            Some(orbital(time, delta_v))
        }
        Goal::MatchPlane { target } => {
            let from = base.from;
            let target = system.by_name(target)?;
            let (position, velocity) = propagate::local_state_at(system, target, from)?;
            let mut normal = position.cross(velocity).try_normalize()?;
            // A target going around the other way shares a plane with the craft when their
            // normals are opposite. Turning to its normal would reverse the craft's orbit.
            let (position, velocity) = track.local_state_at(from)?;
            if normal.dot(position.cross(velocity)) < 0.0 {
                normal = -normal;
            }
            // The cheaper of the next crossing each way: the slower one, further out.
            [true, false]
                .into_iter()
                .filter_map(|ascending| {
                    let (time, _) = maneuver::next_plane_crossing(track, from, normal, Some(ascending))?;
                    Some((time, maneuver::match_plane(track, time, normal)?))
                })
                .min_by(|a, b| a.1.length().total_cmp(&b.1.length()))
                .map(|(time, delta_v)| orbital(time, delta_v))
        }
        Goal::MatchVelocity { .. } => {
            let approach = approach?;
            let coasting = track
                .leg_at(approach.time)
                .is_some_and(|leg| matches!(leg.motion, em_sim::flight::Motion::Coast { .. }));
            coasting.then_some(Planned {
                time: approach.time,
                delta_v: approach.relative_velocity,
                frame: BurnFrame::Inertial,
            })
        }
    }
}

/// Planning an impulse again from an unchanged track gives the same numbers, to rounding.
/// An `Instant` in this century is exact to about 1e-7 s, and a burn found by a search can
/// land one step either side, which moves its size by more than f64 rounding does.
/// A burn in simulation axes turns with the orbit, by a hundredth of a millimeter a second
/// for each microsecond in low orbit.
const SAME_SECONDS: f64 = 1e-6;
const SAME_M_S: f64 = 1e-4;

/// Work out again each of `craft`'s impulses that has a goal, earliest first, each against
/// the track the ones before it leave. An impulse that comes out different is overwritten
/// in `log` under its own id, so `log` must be a working copy. Returns those impulses.
///
/// A transfer with no flight time keeps its impulse, and so does a goal that has no
/// solution any more.
pub fn replan(system: &System, log: &mut MissionLog, options: &Options, craft: CraftId) -> Vec<Event> {
    replan_after(system, log, options, craft, None)
}

/// [`replan`] for the impulses at `from` and later, with `previous` as
/// [`compile_after`] takes it: tracks from a log that has the same events before `from`.
/// Impulses before `from` are planned against tracks that have not changed, and are left.
pub fn replan_after(
    system: &System,
    log: &mut MissionLog,
    options: &Options,
    craft: CraftId,
    previous: Option<(&Compiled, Instant)>,
) -> Vec<Event> {
    let family = log.family(craft);
    let mut rewritten = Vec::new();
    let mut seen = BTreeSet::new();
    // The family's tracks, and the time from which a rewrite has left them out of date.
    let mut compiled: Option<(Compiled, Option<Instant>)> = None;
    // A rewrite can land earlier than `from`, and the impulses after it follow.
    let mut floor = previous.map(|(_, from)| from);
    loop {
        let next = log
            .in_order()
            .into_iter()
            .filter(|event| event.craft == craft && !seen.contains(&event.id))
            .filter(|event| floor.is_none_or(|floor| event.time >= floor))
            .find(|event| matches!(&event.kind, EventKind::Impulse { goal: Some(_), .. }))
            .cloned();
        let Some(mut event) = next else { break };
        seen.insert(event.id);
        let current = match (compiled.take(), previous) {
            (Some((current, None)), _) => current,
            (Some((stale, Some(from))), _) => compile_after(system, log, options, &family, &stale, from),
            (None, Some((previous, from))) => compile_after(system, log, options, &family, previous, from),
            (None, None) => compile_family(system, log, options, &family),
        };
        let (current, _) = compiled.insert((current, None));
        let Some(compiled_track) = current.tracks.get(&craft) else { break };
        let EventKind::Impulse { delta_v, frame, goal: Some(goal), .. } = &mut event.kind else { continue };
        let before = track_before(compiled_track, event.id, event.time);
        let base = Base::for_node(&before, event.time);
        let Some(planned) = impulse(system, &base, goal, approach_for(system, &base, goal)) else { continue };
        let same = (planned.time - event.time).to_seconds().abs() < SAME_SECONDS
            && planned.frame == *frame
            && (planned.delta_v - *delta_v).length() < SAME_M_S;
        if same {
            continue;
        }
        (*delta_v, *frame) = (planned.delta_v, planned.frame);
        // A transfer whose burn moves still arrives when it did.
        if let Goal::Transfer { flight_seconds: Some(flight), .. } = goal {
            *flight -= (planned.time - event.time).to_seconds();
        }
        let stale_from = event.time.min(planned.time);
        floor = floor.map(|floor| floor.min(stale_from));
        event.time = planned.time;
        log.overwrite(event.clone());
        rewritten.push(event);
        if let Some((_, stale)) = &mut compiled {
            *stale = Some(stale_from);
        }
    }
    rewritten
}
