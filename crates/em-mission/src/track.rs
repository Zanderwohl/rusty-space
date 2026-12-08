//! A craft's compiled trajectory: legs joined at keyframes.

use em_foundations::time::{Instant, TimeDelta};
use em_sim::crossing::Traveler;
use em_sim::id::BodyId;
use em_sim::motive::kepler::KeplerMotive;
use em_sim::propagate;
use em_sim::system::System;
use glam::DVec3;

use em_sim::burn::BurnTable;
use crate::id::{CraftId, EventId};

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
    /// The authored event behind it. `None` for what the compiler found: sphere crossings,
    /// impacts and burn ends.
    pub event: Option<EventId>,
}

#[derive(Clone)]
pub struct Track {
    pub craft: CraftId,
    pub name: String,
    /// In time order, each starting where the one before ends.
    pub legs: Vec<Leg>,
    pub keyframes: Vec<Keyframe>,
    /// When the craft stops existing. `None` while it still does.
    pub end: Option<Instant>,
}

impl Track {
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
}

/// A track as something the crossing and collision searches can follow.
#[derive(Clone, Copy)]
pub struct TrackPath<'a> {
    pub system: &'a System,
    pub track: &'a Track,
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
