//! Working an impulse out from the settings kept on it, and doing so again for every
//! impulse a change to the log comes before.

use std::collections::BTreeSet;

use em_foundations::time::{Instant, TimeDelta};
use em_sim::crossing::BodyPath;
use em_sim::flight::maneuver::{self, Apsis};
use em_sim::{influence, propagate};
use em_sim::system::System;
use glam::DVec3;

use crate::compile::{Options, compile_family};
use crate::event::{BurnFrame, BurnPlace, EscapeWay, Event, EventKind, Goal, Plane, PlanePlace};
use crate::id::CraftId;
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

    pub fn place_time(&self, at: BurnPlace) -> Option<Instant> {
        match at {
            BurnPlace::Periapsis => maneuver::next_apsis(self.track, self.from, Apsis::Periapsis),
            BurnPlace::Apoapsis => maneuver::next_apsis(self.track, self.from, Apsis::Apoapsis),
            BurnPlace::Time => Some(self.at_time),
        }
    }

    pub fn plane_time(&self, system: &System, at: PlanePlace) -> Option<Instant> {
        let ascending = match at {
            PlanePlace::Time => return Some(self.at_time),
            PlanePlace::AscendingNode => true,
            PlanePlace::DescendingNode => false,
        };
        let pole = pole(system, self.track, self.from)?;
        maneuver::next_plane_crossing(self.track, self.from, pole, Some(ascending)).map(|(time, _)| time)
    }
}

/// `track` as it would be without the impulse at `time`: the legs before it, with the last
/// left to coast on.
pub fn track_before(track: &Track, time: Instant) -> Track {
    let mut before = track.clone();
    before.path.legs.retain(|leg| leg.start < time);
    if let Some(last) = before.path.legs.last_mut() {
        last.end = None;
    }
    before.path.keyframes.retain(|keyframe| keyframe.time < time);
    before.path.end = None;
    before
}

/// The rotation pole of the primary `track` is about at `time`, in simulation axes.
pub fn pole(system: &System, track: &Track, time: Instant) -> Option<DVec3> {
    let primary = system.index_of(track.leg_at(time)?.primary)?;
    Some(Plane::Equator.to_ecliptic(system, primary) * DVec3::Z)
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

/// The impulse `goal` asks for. `None` when it has no solution, and for a transfer with no
/// flight time, whose impulse is a chosen candidate. `approach` is what Match velocity burns at.
pub fn impulse(system: &System, base: &Base, goal: &Goal, approach: Option<Approach>) -> Option<Planned> {
    let track = base.track;
    let orbital = |time: Instant, delta_v: DVec3| Planned { time, delta_v, frame: BurnFrame::Orbital };
    let set_apsis = |apsis: Apsis, at: BurnPlace, altitude_m: f64| {
        let time = base.place_time(at)?;
        let radius = surface_radius(system, track, time)? + altitude_m;
        Some(orbital(time, maneuver::set_apsis(track, time, apsis, radius)?))
    };
    match goal {
        Goal::Escape { way, excess_m_s } => {
            let found = escape(system, base, *way, *excess_m_s)?;
            Some(orbital(found.burn.time, found.burn.delta_v))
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
            let time = base.place_time(*at)?;
            Some(orbital(time, maneuver::circularize(track, time)?))
        }
        Goal::Apoapsis { at, altitude_m } => set_apsis(Apsis::Apoapsis, *at, *altitude_m),
        Goal::Periapsis { at, altitude_m } => set_apsis(Apsis::Periapsis, *at, *altitude_m),
        Goal::Plane { at, angle_deg, opposite_altitude_m } => {
            let time = base.plane_time(system, *at)?;
            let opposite = match opposite_altitude_m {
                Some(altitude_m) => Some(surface_radius(system, track, time)? + altitude_m),
                None => None,
            };
            Some(orbital(time, maneuver::change_plane(track, time, angle_deg.to_radians(), opposite)?))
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
    let family = log.family(craft);
    let mut rewritten = Vec::new();
    let mut seen = BTreeSet::new();
    let mut track: Option<Track> = None;
    loop {
        let next = log
            .in_order()
            .into_iter()
            .filter(|event| event.craft == craft && !seen.contains(&event.id))
            .find(|event| matches!(&event.kind, EventKind::Impulse { goal: Some(_), .. }))
            .cloned();
        let Some(mut event) = next else { break };
        seen.insert(event.id);
        if track.is_none() {
            track = compile_family(system, log, options, &family).tracks.remove(&craft);
        }
        let Some(compiled) = &track else { break };
        let EventKind::Impulse { delta_v, frame, goal: Some(goal), .. } = &mut event.kind else { continue };
        let before = track_before(compiled, event.time);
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
        event.time = planned.time;
        log.overwrite(event.clone());
        rewritten.push(event);
        track = None;
    }
    rewritten
}
