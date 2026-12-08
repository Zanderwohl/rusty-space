//! What a player asks for. Events hold the request, never the resulting orbit, so an
//! earlier edit changes what a later event produces.

use em_foundations::time::{Instant, TimeDelta};
use glam::DVec3;
use serde::{Deserialize, Serialize};

use crate::id::{AuthorId, CraftId, EventId};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Event {
    pub id: EventId,
    pub author: AuthorId,
    /// The craft acted on. For [`EventKind::Deploy`], the craft created.
    pub craft: CraftId,
    pub time: Instant,
    pub kind: EventKind,
}

/// The axes a burn direction is given in.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum BurnFrame {
    /// `x` prograde, `y` orbit normal, `z` in the orbit plane, perpendicular to prograde and
    /// pointing away from the primary. `z` is radial only on a circular orbit. About the
    /// current primary. During a finite burn the axes follow the craft.
    Orbital,
    /// Simulation axes.
    Inertial,
}

/// A two-body orbit about a named body. Angles in degrees.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct OrbitElements {
    /// Meters. Negative for a hyperbola.
    pub semi_major_axis: f64,
    pub eccentricity: f64,
    pub inclination_deg: f64,
    pub longitude_of_ascending_node_deg: f64,
    pub argument_of_periapsis_deg: f64,
    /// Where on the orbit the craft is at the event's time.
    pub true_anomaly_deg: f64,
}

impl OrbitElements {
    pub fn circular(radius_m: f64, inclination_deg: f64) -> Self {
        Self {
            semi_major_axis: radius_m,
            eccentricity: 0.0,
            inclination_deg,
            longitude_of_ascending_node_deg: 0.0,
            argument_of_periapsis_deg: 0.0,
            true_anomaly_deg: 0.0,
        }
    }
}

impl EventKind {
    /// Order among events at one instant: what creates a craft, then what moves one, then
    /// what ends one. A burn on a craft at the instant it is deployed therefore applies,
    /// whichever id is lower.
    pub fn rank(&self) -> u8 {
        match self {
            EventKind::Deploy { .. } => 0,
            EventKind::Separate { .. } => 1,
            EventKind::Impulse { .. } => 2,
            EventKind::Burn { .. } => 3,
            EventKind::Dock { .. } => 4,
            EventKind::End => 5,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum EventKind {
    /// A craft appears in orbit. Stands in for a launch from the surface.
    Deploy {
        name: String,
        mass_kg: f64,
        /// `BodyInfo::id` of the body orbited.
        primary: String,
        orbit: OrbitElements,
    },
    /// An instantaneous change of velocity.
    Impulse {
        /// Meters a second, in `frame`.
        delta_v: DVec3,
        frame: BurnFrame,
        /// With a value, mass falls by the rocket equation. Without one it is unchanged.
        exhaust_velocity_m_s: Option<f64>,
    },
    /// Constant thrust for a duration.
    Burn {
        /// In `frame`. Normalized on use.
        direction: DVec3,
        frame: BurnFrame,
        thrust_n: f64,
        exhaust_velocity_m_s: f64,
        duration: TimeDelta,
    },
    /// Part of the craft leaves as a new craft: staging, undocking, a deployed probe.
    Separate {
        child: CraftId,
        name: String,
        /// Taken from the parent. Must be less than the parent's mass.
        mass_kg: f64,
        /// Velocity of the child relative to the parent after separation, in `frame`.
        /// Momentum is conserved, so the parent recoils.
        delta_v: DVec3,
        frame: BurnFrame,
    },
    /// This craft joins `target` and stops existing. `target` gains its mass and continues
    /// from the pair's center of mass with their combined momentum.
    Dock { target: CraftId },
    /// The craft stops existing.
    End,
}
