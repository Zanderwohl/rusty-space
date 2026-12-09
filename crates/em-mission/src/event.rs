//! What a player asks for. Events hold the request, never the resulting orbit, so an
//! earlier edit changes what a later event produces.

use em_foundations::time::{Instant, TimeDelta};
use glam::{DMat3, DQuat, DVec3};
use serde::{Deserialize, Serialize};

pub use em_sim::burn::BurnFrame;
pub use em_sim::flight::Propulsion;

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

/// The plane an orbit's angles are measured from.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Plane {
    /// The ecliptic of J2000, with +X toward the vernal equinox.
    #[default]
    Ecliptic,
    /// The primary's equator, with +X at its ascending node on the ecliptic. The ecliptic
    /// for a body with no rotation.
    Equator,
    /// The equator of the body the primary orbits, by the same rule: about a moon, the
    /// planet's. The primary's own equator when it orbits nothing.
    ParentEquator,
}

impl Plane {
    /// Rotates a vector in this plane's frame about `primary` into the ecliptic frame.
    pub fn to_ecliptic(self, system: &em_sim::system::System, primary: em_sim::id::BodyIndex) -> DQuat {
        let of = match self {
            Plane::Ecliptic => None,
            Plane::Equator => Some(primary),
            Plane::ParentEquator => Some(system.parent(primary).unwrap_or(primary)),
        };
        let pole = of.and_then(|body| system.rotation(body)).map(|rotation| rotation.pole_axis());
        let Some(pole) = pole.and_then(|pole| pole.try_normalize()) else { return DQuat::IDENTITY };
        // A pole along the ecliptic's has no node, and the frames are the same.
        let Some(node) = DVec3::Z.cross(pole).try_normalize() else { return DQuat::IDENTITY };
        DQuat::from_mat3(&DMat3::from_cols(node, pole.cross(node), pole))
    }
}

/// A two-body orbit about a named body. Angles in degrees.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct OrbitElements {
    #[serde(default)]
    pub plane: Plane,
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
            plane: Plane::Ecliptic,
            semi_major_axis: radius_m,
            eccentricity: 0.0,
            inclination_deg,
            longitude_of_ascending_node_deg: 0.0,
            argument_of_periapsis_deg: 0.0,
            true_anomaly_deg: 0.0,
        }
    }
}

impl Event {
    /// False when the time or any number in the request is NaN or infinite. Such an event
    /// has no JSON form: the number is written as `null` and the event cannot be read back.
    pub fn is_finite(&self) -> bool {
        let numbers = match &self.kind {
            EventKind::Deploy { mass_kg, propulsion, orbit, .. } => {
                mass_kg.is_finite()
                    && propulsion.is_none_or(|p| p.is_finite())
                    && [
                        orbit.semi_major_axis,
                        orbit.eccentricity,
                        orbit.inclination_deg,
                        orbit.longitude_of_ascending_node_deg,
                        orbit.argument_of_periapsis_deg,
                        orbit.true_anomaly_deg,
                    ]
                    .iter()
                    .all(|value| value.is_finite())
            }
            EventKind::Impulse { delta_v, exhaust_velocity_m_s, .. } => {
                delta_v.is_finite() && exhaust_velocity_m_s.is_none_or(f64::is_finite)
            }
            EventKind::Burn { direction, thrust_n, exhaust_velocity_m_s, duration, .. } => {
                direction.is_finite()
                    && thrust_n.is_finite()
                    && exhaust_velocity_m_s.is_finite()
                    && duration.is_finite()
            }
            EventKind::Separate { mass_kg, propulsion, delta_v, .. } => {
                mass_kg.is_finite() && delta_v.is_finite() && propulsion.is_none_or(|p| p.is_finite())
            }
            EventKind::Dock { .. } | EventKind::End => true,
        };
        self.time.is_finite() && numbers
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

/// How an impulse's change of velocity is flown.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Flown {
    #[default]
    Instant,
    /// A burn at the craft's thrust with half of it before the event's time, where the
    /// coast it is on started early enough. For a burn short beside the orbit.
    Centered,
    /// A burn at the craft's thrust that starts at the event's time. For a spiral.
    FromTime,
}

impl Flown {
    fn is_instant(&self) -> bool {
        *self == Flown::Instant
    }
}

/// The planner settings an impulse was made from, kept so an editor can show them again.
/// They are a record: changing the events before the impulse does not work it out again.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum Goal {
    Circularize { at: BurnPlace },
    /// Altitudes are meters above the primary's surface.
    Apoapsis { at: BurnPlace, altitude_m: f64 },
    Periapsis { at: BurnPlace, altitude_m: f64 },
    /// Turn the plane about the craft's position: by `angle_deg`, or with `inclination_to`
    /// until the orbit's inclination to that plane is `angle_deg`. The nodes of `at` are on
    /// that plane, or on the primary's equator without one. With `opposite_altitude_m` the
    /// burn point also becomes an apsis with the far side at that altitude.
    Plane {
        at: PlanePlace,
        angle_deg: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inclination_to: Option<Plane>,
        opposite_altitude_m: Option<f64>,
    },
    /// Leave the primary with `excess_m_s` at infinity, burning where the craft's motion at
    /// the edge of the primary's sphere is most nearly along `way`.
    Escape { way: EscapeWay, excess_m_s: f64 },
    /// Burn along the craft's motion by the change of velocity a slow spiral to a circle at
    /// this altitude takes. It gives that circle only when flown [`Flown::FromTime`] by an
    /// engine weak beside gravity.
    Spiral { altitude_m: f64 },
    /// Leave the primary, a moon, for an orbit about its parent with an apsis `altitude_m`
    /// above the parent: the periapsis when that is below the moon, the apoapsis when above.
    Return { altitude_m: f64 },
    /// Burn at the periapsis of the next open orbit the craft arrives on, into an orbit with
    /// its apoapsis at this altitude, or a circle.
    Capture {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        apoapsis_altitude_m: Option<f64>,
    },
    /// The targets are body names. With `flight_seconds` the impulse is the [`plan::transfer`]
    /// that meets the target that long after it burns. Without, it is a candidate that was
    /// chosen once and is kept. `pass` is for a target [`planetary`] reaches; without it the
    /// transfer is aimed at the target's center.
    ///
    /// [`plan::transfer`]: crate::plan::transfer
    /// [`planetary`]: crate::planetary
    Transfer {
        target: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        flight_seconds: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pass: Option<Pass>,
    },
    MatchVelocity { target: String },
    MatchPlane { target: String },
}

/// Where a transfer flies by its target: on which side, and how far above the surface at
/// the closest point.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct Pass {
    pub side: PassSide,
    pub altitude_m: f64,
}

/// The side of the target a flyby passes, along the target's motion about its parent.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PassSide {
    /// Ahead of the target, crossing its path before it. The target pulls the craft back,
    /// so the craft leaves slower about the parent.
    Before,
    /// Behind the target, which pulls the craft along: it leaves faster about the parent.
    After,
}

/// Which way an escape leaves, compared with the primary's own motion about its parent.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum EscapeWay {
    /// Against the primary's motion, so the craft is slower about the parent than it is.
    Slowest,
    /// Along the primary's motion, so the craft is faster.
    Fastest,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub enum BurnPlace {
    Periapsis,
    Apoapsis,
    /// At a time that was given.
    Time,
    /// Where the craft passes this far above the primary's surface, going up or down.
    Altitude { altitude_m: f64 },
}

/// The nodes are the crossings of the primary's equator.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanePlace {
    AscendingNode,
    DescendingNode,
    Time,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum EventKind {
    /// A craft appears in orbit. Stands in for a launch from the surface.
    Deploy {
        name: String,
        /// With its propellant.
        mass_kg: f64,
        /// The craft's engine and dry mass. Without, impulses are free.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        propulsion: Option<Propulsion>,
        /// `BodyInfo::id` of the body orbited.
        primary: String,
        orbit: OrbitElements,
    },
    /// An instantaneous change of velocity.
    Impulse {
        /// Meters a second, in `frame`.
        delta_v: DVec3,
        frame: BurnFrame,
        /// With a value, mass falls by the rocket equation. Without one the craft's own
        /// engine gives it, and a craft with no engine keeps its mass.
        exhaust_velocity_m_s: Option<f64>,
        /// A planner works the impulse out as instantaneous whichever this is.
        #[serde(default, skip_serializing_if = "Flown::is_instant")]
        flown: Flown,
        /// What a planner was asked for when it chose this impulse. Replay ignores it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        goal: Option<Goal>,
        /// A name given by hand. Without one an editor shows a default it does not store.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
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
        /// Taken from the parent. Must be less than the parent's mass, and when the parent
        /// has an engine, no more than its dry mass: a stage carries what it will release
        /// as dry mass, and none of its propellant leaves with the child.
        mass_kg: f64,
        /// The child's own engine and dry mass, for a stage that flies on.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        propulsion: Option<Propulsion>,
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
