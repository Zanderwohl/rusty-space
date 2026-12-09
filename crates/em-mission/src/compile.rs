//! Turning a [`MissionLog`] into tracks.
//!
//! Events apply in time order across all craft, because separation and docking read a
//! second craft's state. At one instant, every event that creates a craft applies before any
//! that does not, and within each group events apply by kind and then by id. What an event
//! does to a craft is [`em_sim::flight`]; this module decides the order and which craft an
//! event names. Compilation reads nothing but the log, the
//! system and the [`Options`], so machines that share those compute the same tracks.
//!
//! An event that cannot apply is reported as an [`Issue`] and skipped; the rest of the log
//! still compiles. That is what happens to later events when an earlier one is inserted
//! underneath them.

use std::collections::{BTreeMap, BTreeSet};

use em_foundations::kepler::state;
use em_foundations::time::Instant;
use em_sim::flight::{Burn, Flight, Refusal};
use em_sim::system::System;
use glam::DVec3;

pub use em_sim::flight::Options;

use crate::event::{Event, EventKind, Flown, OrbitElements};
use crate::id::{CraftId, EventId};
use crate::log::MissionLog;
use crate::track::Track;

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

pub fn compile(system: &System, log: &MissionLog, options: &Options) -> Compiled {
    replay(system, options, log.in_order())
}

/// [`compile`] for one [`MissionLog::family`] alone. Its tracks and issues are the ones the
/// whole log gives for those craft.
pub fn compile_family(
    system: &System,
    log: &MissionLog,
    options: &Options,
    family: &BTreeSet<CraftId>,
) -> Compiled {
    let events = log.in_order().into_iter().filter(|event| family.contains(&event.craft)).collect();
    replay(system, options, events)
}

/// [`compile_family`] that applies only the events at `from` and later, onto the tracks of
/// `previous` as they stood before `from`. `previous` must come from a log that has the
/// same events before `from` for these craft, and the same `system`. `family` may be
/// several whole families.
///
/// A crossing or an impact on the coast open at `from` is searched for again, so it can
/// differ from a whole compile's by the search's tolerance.
pub fn compile_after(
    system: &System,
    log: &MissionLog,
    options: &Options,
    family: &BTreeSet<CraftId>,
    previous: &Compiled,
    from: Instant,
) -> Compiled {
    let before: BTreeSet<u128> = log
        .events()
        .filter(|event| event.time < from && family.contains(&event.craft))
        .map(|event| event.id.as_u128())
        .collect();
    let builders = family
        .iter()
        .filter_map(|craft| {
            let track = previous.tracks.get(craft)?;
            let flight = Flight::resume(track.path.clone(), from, |id| before.contains(&id))?;
            Some((*craft, Craft { name: track.name.clone(), flight }))
        })
        .collect();
    let issues = previous.issues.iter().filter(|issue| before.contains(&issue.event.as_u128())).cloned().collect();
    let events = log
        .in_order()
        .into_iter()
        .filter(|event| event.time >= from && family.contains(&event.craft))
        .collect();
    replay_onto(system, options, events, builders, issues)
}

fn replay(system: &System, options: &Options, events: Vec<&Event>) -> Compiled {
    replay_onto(system, options, events, BTreeMap::new(), Vec::new())
}

fn replay_onto(
    system: &System,
    options: &Options,
    events: Vec<&Event>,
    mut builders: BTreeMap<CraftId, Craft>,
    mut issues: Vec<Issue>,
) -> Compiled {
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
    let tracks = builders
        .into_iter()
        .map(|(craft, mut built)| {
            built.flight.advance(system, options, None);
            (craft, Track { craft, name: built.name, path: built.flight.into_path() })
        })
        .collect();
    Compiled { tracks, issues }
}

struct Craft {
    name: String,
    flight: Flight,
}

impl From<Refusal> for Reason {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Ended => Reason::CraftMissing,
            Refusal::InvalidOrbit => Reason::InvalidOrbit,
            Refusal::OutsideSphere => Reason::OutsideSphere,
            Refusal::InvalidMass => Reason::InvalidMass,
            Refusal::NotCoasting => Reason::NotCoasting,
            Refusal::BurnNotPossible => Reason::BurnNotPossible,
            Refusal::BurnTooLong => Reason::BurnTooLong,
            Refusal::DegenerateState => Reason::DegenerateState,
            Refusal::DockOutOfRange { distance_m, speed_m_s } => {
                Reason::DockOutOfRange { distance_m, speed_m_s }
            }
        }
    }
}

fn apply(
    system: &System,
    options: &Options,
    builders: &mut BTreeMap<CraftId, Craft>,
    event: &Event,
) -> Result<(), Reason> {
    let time = event.time;
    let id = Some(event.id.as_u128());

    if let EventKind::Deploy { name, mass_kg, propulsion, primary, orbit } = &event.kind {
        if builders.contains_key(&event.craft) {
            return Err(Reason::CraftExists);
        }
        let primary = system
            .by_name(primary)
            .filter(|&body| !crate::install::is_craft(system, body))
            .ok_or_else(|| Reason::UnknownBody(primary.clone()))?;
        let mu = system.gravitational_constant() * system.mass(primary);
        let (position, velocity) = orbit_state(mu, orbit).ok_or(Reason::InvalidOrbit)?;
        let to_ecliptic = orbit.plane.to_ecliptic(system, primary);
        let (position, velocity) = (to_ecliptic * position, to_ecliptic * velocity);
        let mut flight = Flight::deploy(system, primary, position, velocity, *mass_kg, time, id)?;
        if let Some(propulsion) = propulsion {
            flight.equip(*propulsion)?;
        }
        builders.insert(event.craft, Craft { name: name.clone(), flight });
        return Ok(());
    }

    let flight = &mut builders.get_mut(&event.craft).ok_or(Reason::CraftMissing)?.flight;
    match &event.kind {
        EventKind::Deploy { .. } => unreachable!("handled above"),

        EventKind::Impulse { delta_v, frame, exhaust_velocity_m_s, flown, .. } => {
            let exhaust = *exhaust_velocity_m_s;
            match flown {
                Flown::Instant => flight.impulse(system, options, time, *delta_v, *frame, exhaust, id)?,
                Flown::Centered | Flown::FromTime => {
                    let centered = *flown == Flown::Centered;
                    flight.finite_impulse(system, options, time, *delta_v, *frame, exhaust, centered, id)?;
                }
            }
        }

        EventKind::Burn { direction, frame, thrust_n, exhaust_velocity_m_s, duration } => {
            let burn = Burn {
                direction: *direction,
                frame: *frame,
                thrust_n: *thrust_n,
                exhaust_velocity_m_s: *exhaust_velocity_m_s,
                duration: *duration,
            };
            flight.burn(system, options, time, &burn, id)?;
        }

        EventKind::Separate { child, name, mass_kg, propulsion, delta_v, frame } => {
            if builders.contains_key(child) {
                return Err(Reason::CraftExists);
            }
            let flight = &mut builders.get_mut(&event.craft).ok_or(Reason::CraftMissing)?.flight;
            let spawned = flight.separate(system, options, time, *mass_kg, *propulsion, *delta_v, *frame, id)?;
            builders.insert(*child, Craft { name: name.clone(), flight: spawned });
        }

        EventKind::Dock { target } => {
            if *target == event.craft {
                return Err(Reason::CraftMissing);
            }
            // Out of the map so it can be borrowed alongside the host.
            let mut arriving = builders.remove(&event.craft).ok_or(Reason::CraftMissing)?;
            let docked = match builders.get_mut(target) {
                Some(host) => arriving
                    .flight
                    .dock(&mut host.flight, system, options, time, id)
                    .map_err(Reason::from),
                None => Err(Reason::CraftMissing),
            };
            builders.insert(event.craft, arriving);
            docked?;
        }

        EventKind::End => flight.end(system, options, time, id)?,
    }
    Ok(())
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

