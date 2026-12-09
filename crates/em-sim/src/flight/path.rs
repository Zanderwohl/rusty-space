//! A craft's trajectory: legs joined at keyframes.

use em_foundations::time::{Instant, TimeDelta};
use glam::DVec3;

use super::Propulsion;
use crate::burn::BurnTable;
use crate::crossing::Traveler;
use crate::id::BodyId;
use crate::motive::kepler::KeplerMotive;
use crate::motive::{Frontier, Lifetime, Motive, MotiveSelection, TransitionEvent};
use crate::propagate;
use crate::system::System;

#[derive(Clone)]
pub enum Motion {
    /// A conic about the leg's primary. `mu` is the primary's, m^3/s^2.
    Coast { arc: KeplerMotive, mu: f64 },
    Burn(BurnTable),
}

/// One stretch of a track about one primary.
#[derive(Clone)]
pub struct Leg {
    pub start: Instant,
    /// `None` for the last leg of a craft that still exists.
    pub end: Option<Instant>,
    pub primary: BodyId,
    /// At `start`. Changes within the leg only during a burn.
    pub mass_kg: f64,
    /// The craft's engine and dry mass through the leg.
    pub propulsion: Option<Propulsion>,
    pub motion: Motion,
}

impl Leg {
    /// Position and velocity relative to the primary.
    ///
    /// A coast is not clamped to the leg: past `end` this is where the craft would have
    /// gone had the event that ended the leg not happened. A view draws that dimly.
    pub fn local_state_at(&self, time: Instant) -> Option<(DVec3, DVec3)> {
        match &self.motion {
            Motion::Coast { arc, mu } => arc.state_vectors(time, *mu),
            Motion::Burn(table) => Some(table.state_at(time)),
        }
    }

    pub fn mass_at(&self, time: Instant) -> f64 {
        match &self.motion {
            Motion::Coast { .. } => self.mass_kg,
            Motion::Burn(table) => table.mass_at(time),
        }
    }

    /// One revolution, for a closed coast.
    pub fn period(&self) -> Option<TimeDelta> {
        let Motion::Coast { arc, mu } = &self.motion else { return None };
        let period = arc.period(*mu);
        (!arc.is_open() && period.is_finite() && period.to_seconds() > 0.0).then_some(period)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyframeKind {
    Deploy,
    Impulse,
    BurnStart,
    BurnEnd,
    /// Entered this body's sphere of influence.
    SoiEnter(BodyId),
    /// Left this body's sphere of influence.
    SoiExit(BodyId),
    /// Released a child craft.
    Separate,
    /// Created by a separation from another craft.
    Separated,
    /// Joined another craft and ended.
    Dock,
    /// Received another craft.
    Docked,
    Impact(BodyId),
    End,
}

/// A point on a track where something changes. What a timeline draws.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Keyframe {
    pub time: Instant,
    pub kind: KeyframeKind,
    /// The caller's id for the request behind it. `None` for what the search found: sphere
    /// crossings, impacts and burn ends.
    pub event: Option<u128>,
}

#[derive(Clone, Default)]
pub struct Path {
    /// In time order, each starting where the one before ends.
    pub legs: Vec<Leg>,
    pub keyframes: Vec<Keyframe>,
    /// When the craft stops existing. `None` while it still does.
    pub end: Option<Instant>,
}

impl KeyframeKind {
    /// Whether the keyframe is where a new leg starts. Every leg starts at one of these, in
    /// order, so the legs before a keyframe can be counted from the keyframes before it.
    fn starts_leg(self) -> bool {
        !matches!(self, KeyframeKind::Dock | KeyframeKind::End | KeyframeKind::Impact(_))
    }
}

impl Path {
    /// How many legs had started before keyframe `index` was laid down.
    pub fn legs_before(&self, index: usize) -> usize {
        self.keyframes[..index].iter().filter(|keyframe| keyframe.kind.starts_leg()).count()
    }

    pub fn start(&self) -> Option<Instant> {
        self.legs.first().map(|leg| leg.start)
    }

    pub fn exists_at(&self, time: Instant) -> bool {
        self.leg_at(time).is_some()
    }

    /// The leg in force at `time`. `None` before the craft exists or after it ends.
    pub fn leg_at(&self, time: Instant) -> Option<&Leg> {
        if self.end.is_some_and(|end| time > end) {
            return None;
        }
        let after = self.legs.partition_point(|leg| leg.start <= time);
        self.legs.get(after.checked_sub(1)?)
    }

    /// Position and velocity relative to the primary of the leg in force.
    pub fn local_state_at(&self, time: Instant) -> Option<(DVec3, DVec3)> {
        self.leg_at(time)?.local_state_at(time)
    }

    /// Position and velocity in simulation space.
    pub fn state_at(&self, system: &System, time: Instant) -> Option<(DVec3, DVec3)> {
        let leg = self.leg_at(time)?;
        let (position, velocity) = leg.local_state_at(time)?;
        let primary = system.index_of(leg.primary)?;
        let (primary_position, primary_velocity) = propagate::state_at(system, primary, time)?;
        Some((primary_position + position, primary_velocity + velocity))
    }

    pub fn mass_at(&self, time: Instant) -> Option<f64> {
        Some(self.leg_at(time)?.mass_at(time))
    }

    /// Position and velocity relative to the primary just before `time`: whatever starts a
    /// leg at `time` has not applied yet. `None` outside the path's span.
    pub fn local_state_before(&self, time: Instant) -> Option<(DVec3, DVec3)> {
        let first = self.legs.first()?;
        if time < first.start || self.end.is_some_and(|end| time > end) {
            return None;
        }
        let leg = self.legs.iter().rev().find(|leg| leg.start < time).unwrap_or(first);
        leg.local_state_at(time)
    }

    /// The path as a body's motive: a timeline event per leg, and the span as the lifetime.
    /// `None` when the path has no legs or a leg's primary is not in `system`.
    pub fn motive(&self, system: &System) -> Option<Motive> {
        let mut motive = Motive::empty();
        let mut previous_primary = None;
        for leg in &self.legs {
            let primary = system.name(system.index_of(leg.primary)?).to_string();
            let event = match previous_primary {
                None => TransitionEvent::Epoch,
                Some(before) if before != leg.primary => TransitionEvent::SOIChange,
                Some(_) => TransitionEvent::Impulse,
            };
            let selection = match &leg.motion {
                Motion::Coast { arc, mu } => {
                    let mut arc = arc.clone();
                    arc.primary_id = primary;
                    // The primary's own mu, as the path was built with. Left unset, the
                    // arena would add the craft's mass and the body would leave its path.
                    arc.gravitational_parameter = Some(*mu);
                    MotiveSelection::Keplerian(arc)
                }
                Motion::Burn(table) => {
                    MotiveSelection::Sampled { primary_id: primary, table: table.clone() }
                }
            };
            motive.insert_event(leg.start, event, selection);
            previous_primary = Some(leg.primary);
        }
        motive.set_lifetime(Lifetime { from: Some(self.start()?), until: self.end });
        // Every crossing is already on the path; the patch solver must not search again.
        motive.set_frontier(Frontier::Complete);
        Some(motive)
    }
}

/// A path as something the crossing and collision searches can follow.
#[derive(Clone, Copy)]
pub struct TrackPath<'a> {
    pub system: &'a System,
    pub track: &'a Path,
}

impl Traveler for TrackPath<'_> {
    fn state_at(&self, time: Instant) -> Option<(DVec3, DVec3)> {
        self.track.state_at(self.system, time)
    }

    fn local_state_at(&self, time: Instant) -> Option<(DVec3, DVec3)> {
        self.track.local_state_at(time)
    }

    fn period_at(&self, time: Instant) -> Option<TimeDelta> {
        self.track.leg_at(time)?.period()
    }
}
