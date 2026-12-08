//! Turning a [`MissionLog`] into tracks.
//!
//! Events apply in time order across all craft, because separation and docking read a
//! second craft's state. At one instant, every event that creates a craft applies before any
//! that does not, and within each group events apply by kind and then by id. Between events each craft coasts, and the coast is searched for
//! sphere-of-influence crossings and impacts. Compilation reads nothing but the log, the
//! system and the [`Options`], so machines that share those compute the same tracks.
//!
//! An event that cannot apply is reported as an [`Issue`] and skipped; the rest of the log
//! still compiles. That is what happens to later events when an earlier one is inserted
//! underneath them.

use std::collections::BTreeMap;

use em_foundations::kepler::state;
use em_foundations::time::{Instant, TimeDelta};
use em_sim::crossing::{self, Crossing, Traveler};
use em_sim::id::BodyIndex;
use em_sim::motive::kepler::KeplerMotive;
use em_sim::system::System;
use em_sim::{collision, influence, patch, propagate};
use glam::DVec3;

use em_sim::burn::{self, BurnError, BurnInput, BurnTable};
use crate::event::{BurnFrame, Event, EventKind, OrbitElements};
use crate::id::{CraftId, EventId};
use crate::log::MissionLog;
use crate::track::{Keyframe, KeyframeKind, Leg, Motion, Track};

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Sphere-of-influence joins laid down after one authored event before the search
    /// stops. A craft grazing a boundary can cross it repeatedly.
    pub max_joins: usize,
    /// How far along a coast to search, in revolutions of that coast.
    pub search_revolutions: f64,
    /// Docking needs the two craft within this distance, meters.
    pub dock_range_m: f64,
    /// Docking needs the two craft within this relative speed, meters a second.
    pub dock_speed_m_s: f64,
}

impl Default for Options {
    fn default() -> Self {
        Self { max_joins: 8, search_revolutions: 6.0, dock_range_m: 1_000.0, dock_speed_m_s: 10.0 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Reason {
    /// The craft does not exist at the event's time: not yet created, or already ended.
    CraftMissing,
    /// A deploy or separation names a craft id that is already in use.
    CraftExists,
    /// No body has this id. Another craft does not count as one.
    UnknownBody(String),
    /// The elements describe no orbit: parabolic, or not finite.
    InvalidOrbit,
    /// A deploy places the craft beyond the sphere of influence of the body it names.
    OutsideSphere,
    /// Mass is not positive, a deployed craft is heavy enough to have a sphere of influence,
    /// or a separation takes as much as the parent has.
    InvalidMass,
    /// The event falls inside a finite burn.
    NotCoasting,
    /// The burn needs more mass than the craft has, or has no thrust or duration.
    BurnNotPossible,
    /// The burn is too long to integrate accurately so close to its primary.
    BurnTooLong,
    /// The resulting state has no conic: zero velocity, or straight at the primary.
    DegenerateState,
    DockOutOfRange { distance_m: f64, speed_m_s: f64 },
}

/// An event that could not apply.
#[derive(Clone, Debug, PartialEq)]
pub struct Issue {
    pub event: EventId,
    pub reason: Reason,
}

pub struct Compiled {
    pub tracks: BTreeMap<CraftId, Track>,
    /// In the order the events were tried.
    pub issues: Vec<Issue>,
}

/// A second of flight past a join, so the next search does not find the same crossing.
const JOIN_CLEARANCE: TimeDelta = TimeDelta::from_seconds(1.0);

pub fn compile(system: &System, log: &MissionLog, options: &Options) -> Compiled {
    let mut builders: BTreeMap<CraftId, Builder> = BTreeMap::new();
    let mut issues = Vec::new();

    let events = log.in_order();
    for instant in events.chunk_by(|a, b| a.time == b.time) {
        let creates = |event: &&Event| {
            matches!(event.kind, EventKind::Deploy { .. } | EventKind::Separate { .. })
        };
        // A separation can wait on a craft that another separation at this instant makes,
        // and ids do not say which comes first. Try again while any of them succeeds.
        let mut waiting: Vec<&Event> = instant.iter().copied().filter(creates).collect();
        loop {
            let before = waiting.len();
            let mut missing = Vec::new();
            for event in waiting {
                match apply(system, options, &mut builders, event) {
                    Ok(()) => {}
                    Err(Reason::CraftMissing) => missing.push(event),
                    Err(reason) => issues.push(Issue { event: event.id, reason }),
                }
            }
            waiting = missing;
            if waiting.is_empty() || waiting.len() == before {
                break;
            }
        }
        issues.extend(waiting.iter().map(|e| Issue { event: e.id, reason: Reason::CraftMissing }));

        for event in instant.iter().filter(|event| !creates(event)) {
            if let Err(reason) = apply(system, options, &mut builders, event) {
                issues.push(Issue { event: event.id, reason });
            }
        }
    }
    for builder in builders.values_mut() {
        advance(system, options, builder, None);
    }

    let tracks = builders.into_iter().map(|(craft, builder)| (craft, builder.track)).collect();
    Compiled { tracks, issues }
}

struct Builder {
    track: Track,
    mass_kg: f64,
    /// The open coast has been searched up to here.
    cursor: Instant,
    joins: usize,
}

impl Builder {
    fn new(craft: CraftId, name: &str, mass_kg: f64, at: Instant) -> Self {
        let track = Track { craft, name: name.into(), legs: Vec::new(), keyframes: Vec::new(), end: None };
        Self { track, mass_kg, cursor: at, joins: 0 }
    }

    fn keyframe(&mut self, time: Instant, kind: KeyframeKind, event: Option<EventId>) {
        self.track.keyframes.push(Keyframe { time, kind, event });
    }

    fn close(&mut self, time: Instant) {
        if let Some(last) = self.track.legs.last_mut() {
            last.end = Some(time);
        }
    }

    fn end(&mut self, time: Instant, kind: KeyframeKind, event: Option<EventId>) {
        self.close(time);
        self.track.end = Some(time);
        self.keyframe(time, kind, event);
    }

    /// End the leg in force at `time` and start a coast from this state about `primary`.
    fn push_coast(
        &mut self,
        system: &System,
        primary: BodyIndex,
        position: DVec3,
        velocity: DVec3,
        time: Instant,
    ) -> Result<(), Reason> {
        let mu = system.gravitational_constant() * system.mass(primary);
        let arc = coast_arc(system.name(primary), mu, position, velocity, time)
            .ok_or(Reason::DegenerateState)?;
        self.close(time);
        self.track.legs.push(Leg {
            start: time,
            end: None,
            primary: system.id(primary),
            mass_kg: self.mass_kg,
            motion: Motion::Coast { arc, mu },
        });
        self.cursor = time;
        Ok(())
    }

    /// The open coast at `time`: its primary, and the state relative to it.
    fn coast_state(&self, system: &System, time: Instant) -> Result<Coast, Reason> {
        if self.track.end.is_some() {
            return Err(Reason::CraftMissing);
        }
        let leg = self.track.legs.last().ok_or(Reason::CraftMissing)?;
        if time < leg.start {
            // Events apply in time order, so only a burn still running can start later.
            return Err(Reason::NotCoasting);
        }
        let primary = system.index_of(leg.primary).ok_or(Reason::CraftMissing)?;
        let (position, velocity) = leg.local_state_at(time).ok_or(Reason::DegenerateState)?;
        Ok(Coast { primary, position, velocity })
    }
}

struct Coast {
    primary: BodyIndex,
    position: DVec3,
    velocity: DVec3,
}

impl Coast {
    fn global(&self, system: &System, time: Instant) -> Result<(DVec3, DVec3), Reason> {
        let (position, velocity) =
            propagate::state_at(system, self.primary, time).ok_or(Reason::DegenerateState)?;
        Ok((position + self.position, velocity + self.velocity))
    }

    fn to_inertial(&self, frame: BurnFrame, vector: DVec3) -> Result<DVec3, Reason> {
        burn::to_inertial(frame, vector, self.position, self.velocity).ok_or(Reason::DegenerateState)
    }
}

fn apply(
    system: &System,
    options: &Options,
    builders: &mut BTreeMap<CraftId, Builder>,
    event: &Event,
) -> Result<(), Reason> {
    let time = event.time;
    let id = Some(event.id);

    if let EventKind::Deploy { name, mass_kg, primary, orbit } = &event.kind {
        if builders.contains_key(&event.craft) {
            return Err(Reason::CraftExists);
        }
        // A craft heavy enough for a sphere of influence would, once installed as a body,
        // change what the same log compiles to.
        if !(*mass_kg > 0.0 && *mass_kg < influence::MIN_SPHERE_MASS_KG) {
            return Err(Reason::InvalidMass);
        }
        let primary = system
            .by_name(primary)
            .filter(|&body| !crate::install::is_craft(system, body))
            .ok_or_else(|| Reason::UnknownBody(primary.clone()))?;
        let mu = system.gravitational_constant() * system.mass(primary);
        let (position, velocity) = orbit_state(mu, orbit).ok_or(Reason::InvalidOrbit)?;
        if let Some(soi) = influence::soi_at(system, primary, time)
            && !soi.contains(soi.center + position)
        {
            return Err(Reason::OutsideSphere);
        }
        let mut builder = Builder::new(event.craft, name, *mass_kg, time);
        builder.push_coast(system, primary, position, velocity, time).map_err(|_| Reason::InvalidOrbit)?;
        builder.keyframe(time, KeyframeKind::Deploy, id);
        builders.insert(event.craft, builder);
        return Ok(());
    }

    let builder = builders.get_mut(&event.craft).ok_or(Reason::CraftMissing)?;
    advance(system, options, builder, Some(time));
    let coast = builder.coast_state(system, time)?;

    match &event.kind {
        EventKind::Deploy { .. } => unreachable!("handled above"),

        EventKind::Impulse { delta_v, frame, exhaust_velocity_m_s } => {
            let delta_v = coast.to_inertial(*frame, *delta_v)?;
            let mass_before = builder.mass_kg;
            if let Some(exhaust) = exhaust_velocity_m_s {
                if exhaust.is_nan() || *exhaust <= 0.0 {
                    return Err(Reason::BurnNotPossible);
                }
                builder.mass_kg *= em_foundations::math::exp(-delta_v.length() / exhaust);
            }
            if let Err(reason) =
                builder.push_coast(system, coast.primary, coast.position, coast.velocity + delta_v, time)
            {
                builder.mass_kg = mass_before;
                return Err(reason);
            }
            builder.joins = 0;
            builder.keyframe(time, KeyframeKind::Impulse, id);
        }

        EventKind::Burn { direction, frame, thrust_n, exhaust_velocity_m_s, duration } => {
            let mu = system.gravitational_constant() * system.mass(coast.primary);
            let table = BurnTable::integrate(&BurnInput {
                start: time,
                duration: *duration,
                position: coast.position,
                velocity: coast.velocity,
                mass_kg: builder.mass_kg,
                mu,
                surface_radius: system.radius(coast.primary),
                direction: *direction,
                frame: *frame,
                thrust_n: *thrust_n,
                exhaust_velocity_m_s: *exhaust_velocity_m_s,
            })
            .map_err(|error| match error {
                BurnError::NotPossible => Reason::BurnNotPossible,
                BurnError::TooLong => Reason::BurnTooLong,
            })?;
            let burn_end = table.end();
            let hit_surface = table.hit_surface();
            let (position, velocity) = table.state_at(burn_end);
            let mass_after = table.mass_at(burn_end);

            // A long burn can carry the craft out of the sphere it started in.
            let after = Coast { primary: coast.primary, position, velocity };
            let after = rehome(system, &after, burn_end).unwrap_or(after);
            // Checked before anything changes, so a burn that cannot be followed is skipped whole.
            let after_mu = system.gravitational_constant() * system.mass(after.primary);
            let coastable = coast_arc(
                system.name(after.primary), after_mu, after.position, after.velocity, burn_end,
            ).is_some();
            if !hit_surface && !coastable {
                return Err(Reason::DegenerateState);
            }

            builder.close(time);
            builder.track.legs.push(Leg {
                start: time,
                end: Some(burn_end),
                primary: system.id(coast.primary),
                mass_kg: builder.mass_kg,
                motion: Motion::Burn(table),
            });
            builder.mass_kg = mass_after;
            builder.joins = 0;
            builder.keyframe(time, KeyframeKind::BurnStart, id);

            if hit_surface {
                builder.end(burn_end, KeyframeKind::Impact(system.id(coast.primary)), None);
            } else {
                builder.push_coast(system, after.primary, after.position, after.velocity, burn_end)?;
                builder.keyframe(burn_end, KeyframeKind::BurnEnd, None);
            }
        }

        EventKind::Separate { child, name, mass_kg, delta_v, frame } => {
            if builders.contains_key(child) {
                return Err(Reason::CraftExists);
            }
            let builder = builders.get_mut(&event.craft).ok_or(Reason::CraftMissing)?;
            let parent_mass = builder.mass_kg - mass_kg;
            if !(*mass_kg > 0.0 && parent_mass > 0.0) {
                return Err(Reason::InvalidMass);
            }
            let delta_v = coast.to_inertial(*frame, *delta_v)?;
            // Momentum is conserved about the pair's common velocity.
            let child_velocity = coast.velocity + delta_v * (parent_mass / builder.mass_kg);
            let parent_velocity = coast.velocity - delta_v * (mass_kg / builder.mass_kg);

            let mut spawned = Builder::new(*child, name, *mass_kg, time);
            spawned.push_coast(system, coast.primary, coast.position, child_velocity, time)?;
            spawned.keyframe(time, KeyframeKind::Separated, id);

            let mass_before = builder.mass_kg;
            builder.mass_kg = parent_mass;
            if let Err(reason) =
                builder.push_coast(system, coast.primary, coast.position, parent_velocity, time)
            {
                builder.mass_kg = mass_before;
                return Err(reason);
            }
            builder.joins = 0;
            builder.keyframe(time, KeyframeKind::Separate, id);
            builders.insert(*child, spawned);
        }

        EventKind::Dock { target } => {
            if *target == event.craft {
                return Err(Reason::CraftMissing);
            }
            let (position, velocity) = coast.global(system, time)?;
            let arriving_mass = builder.mass_kg;

            let host = builders.get_mut(target).ok_or(Reason::CraftMissing)?;
            advance(system, options, host, Some(time));
            let host_coast = host.coast_state(system, time)?;
            let (host_position, host_velocity) = host_coast.global(system, time)?;
            let distance_m = (position - host_position).length();
            let speed_m_s = (velocity - host_velocity).length();
            if distance_m > options.dock_range_m || speed_m_s > options.dock_speed_m_s {
                return Err(Reason::DockOutOfRange { distance_m, speed_m_s });
            }

            // The pair continues from its center of mass with its combined momentum.
            let host_share = host.mass_kg / (host.mass_kg + arriving_mass);
            let joined_position =
                host_coast.position + (position - host_position) * (1.0 - host_share);
            let joined_velocity =
                host_coast.velocity + (velocity - host_velocity) * (1.0 - host_share);
            host.mass_kg += arriving_mass;
            if let Err(reason) =
                host.push_coast(system, host_coast.primary, joined_position, joined_velocity, time)
            {
                host.mass_kg -= arriving_mass;
                return Err(reason);
            }
            host.joins = 0;
            host.keyframe(time, KeyframeKind::Docked, id);

            let builder = builders.get_mut(&event.craft).ok_or(Reason::CraftMissing)?;
            builder.end(time, KeyframeKind::Dock, id);
        }

        EventKind::End => builder.end(time, KeyframeKind::End, id),
    }
    Ok(())
}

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
fn coast_arc(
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

fn orbit_state(mu: f64, orbit: &OrbitElements) -> Option<(DVec3, DVec3)> {
    let (position, velocity) = state::to_state(mu, &state::Elements {
        semi_major_axis: orbit.semi_major_axis,
        eccentricity: orbit.eccentricity,
        inclination: orbit.inclination_deg.to_radians(),
        longitude_of_ascending_node: orbit.longitude_of_ascending_node_deg.to_radians(),
        argument_of_periapsis: orbit.argument_of_periapsis_deg.to_radians(),
        true_anomaly: orbit.true_anomaly_deg.to_radians(),
    })?;
    (position.is_finite() && velocity.is_finite()).then_some((position, velocity))
}

/// The same state about whichever body's sphere now contains it, if that is a different one.
fn rehome(system: &System, coast: &Coast, time: Instant) -> Option<Coast> {
    let (position, velocity) = coast.global(system, time).ok()?;
    let primary = influence::containing_at(system, position, time)?;
    if primary == coast.primary {
        return None;
    }
    let (primary_position, primary_velocity) = propagate::state_at(system, primary, time)?;
    Some(Coast { primary, position: position - primary_position, velocity: velocity - primary_velocity })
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
fn advance(system: &System, options: &Options, builder: &mut Builder, until: Option<Instant>) {
    while builder.track.end.is_none() && builder.joins < options.max_joins {
        let Some(leg) = builder.track.legs.last() else { return };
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
                builder.end(impact.time, KeyframeKind::Impact(system.id(primary)), None);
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
