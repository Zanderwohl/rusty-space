//! Missions as a log of timed events, compiled into craft trajectories.
//!
//! A [`MissionLog`] is a set of [`Event`]s: deploy a craft, burn, separate, dock, end.
//! [`compile`] turns the log and a [`System`](em_sim::system::System) into one [`Track`] per
//! craft. A track is evaluable at any instant, so the clock is a cursor and players never
//! have to agree on it. Two players exchange events, not state.
//!
//! Craft are point masses that attract nothing. A track therefore depends only on that
//! craft's own events and the bodies, except where an event names a second craft
//! (separation and docking). [`install::sync`] puts each craft in the system as a body.
//!
//! Nothing here reads where the system's clock stands. Each body's primary is taken from
//! its motive at the instant in question, so every machine gets the same tracks from the
//! same log wherever its own clock is.
//!
//! # Units and frame
//!
//! Meters, meters a second, kilograms, newtons. Simulation space: right-handed, Z-up,
//! ecliptic of J2000. Angles in event structs are degrees, as in `em-sim`.
//!
//! # Limits
//!
//! - Every coast is a two-body conic about one primary, joined at sphere-of-influence
//!   crossings. Newtonian bodies are not supported as primaries.
//! - A finite burn is integrated about the primary it starts in. The primary is checked
//!   again only when the burn ends.
//! - A coast is searched for crossings and impacts for [`Options::search_revolutions`] of
//!   its own orbit and no further.

#![forbid(unsafe_code)]

mod compile;
mod event;
mod id;
pub mod install;
mod log;
pub mod plan;
pub mod planetary;
pub mod replan;
mod track;

pub use em_sim::burn::BurnTable;
pub use compile::{Compiled, Issue, Options, Reason, compile, compile_after, compile_family};
pub use event::{
    BurnFrame, BurnPlace, EscapeWay, Event, EventKind, Flown, Goal, OrbitElements, Pass, PassSide, Plane, PlanePlace, Propulsion,
};
pub use id::{AuthorId, CraftId, EventId};
pub use log::MissionLog;
pub use em_sim::flight::{Keyframe, KeyframeKind, Leg, Motion, Path, TrackPath};
pub use track::Track;
