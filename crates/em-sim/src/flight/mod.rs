//! Flying a craft: deploy, impulse, finite burn, separation, docking and end.
//!
//! A [`Flight`] builds one craft's [`Path`] as requests are applied to it in time order.
//! Between requests the craft coasts, and the coast is searched for sphere-of-influence
//! crossings and impacts. Nothing here reads the system's clock, so the same requests give
//! the same path wherever the clock stands.
//!
//! A craft is a point mass that attracts nothing. Meters, meters a second, kilograms,
//! newtons; simulation space.

pub mod maneuver;
mod path;
mod search;

use em_foundations::time::{Instant, TimeDelta};
use glam::DVec3;
use serde::{Deserialize, Serialize};

pub use path::{Keyframe, KeyframeKind, Leg, Motion, Path, TrackPath};

use crate::burn::{self, BurnError, BurnFrame, BurnInput, BurnTable};
use crate::id::BodyIndex;
use crate::system::System;
use crate::{influence, propagate};

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Sphere-of-influence joins laid down after one request before the search stops. A
    /// craft grazing a boundary can cross it repeatedly.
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

/// Why a request did not apply. The flight is unchanged.
#[derive(Clone, Debug, PartialEq)]
pub enum Refusal {
    /// The craft has ended.
    Ended,
    /// The elements describe no orbit: parabolic, or not finite.
    InvalidOrbit,
    /// A deploy places the craft beyond the sphere of influence of its primary.
    OutsideSphere,
    /// Mass is not positive, a deployed craft is heavy enough to have a sphere of influence,
    /// a dry mass is more than the craft, or a separation takes as much as the parent has
    /// or more than its dry mass.
    InvalidMass,
    /// The request falls inside a finite burn.
    NotCoasting,
    /// The burn needs more mass than the craft has, or has no thrust or duration.
    BurnNotPossible,
    /// The burn is too long to integrate accurately so close to its primary.
    BurnTooLong,
    /// The resulting state has no conic: zero velocity, or straight at the primary.
    DegenerateState,
    DockOutOfRange { distance_m: f64, speed_m_s: f64 },
}

/// A finite burn request.
#[derive(Clone, Copy, Debug)]
pub struct Burn {
    /// In `frame`. Normalized on use.
    pub direction: DVec3,
    pub frame: BurnFrame,
    pub thrust_n: f64,
    pub exhaust_velocity_m_s: f64,
    pub duration: TimeDelta,
}

/// What a craft burns with, and the mass it cannot burn.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct Propulsion {
    /// The craft with its tanks empty, kilograms. The rest of its mass is propellant.
    pub dry_mass_kg: f64,
    pub exhaust_velocity_m_s: f64,
    pub thrust_n: f64,
}

impl Propulsion {
    pub fn is_finite(&self) -> bool {
        self.dry_mass_kg.is_finite() && self.exhaust_velocity_m_s.is_finite() && self.thrust_n.is_finite()
    }

    /// How long a burn at full thrust takes to change the velocity of a craft of `mass_kg` by
    /// `delta_v_m_s`, by the rocket equation.
    pub fn burn_seconds(&self, mass_kg: f64, delta_v_m_s: f64) -> f64 {
        self.propellant_kg(mass_kg, delta_v_m_s) * self.exhaust_velocity_m_s / self.thrust_n
    }

    /// The propellant that change of velocity takes.
    pub fn propellant_kg(&self, mass_kg: f64, delta_v_m_s: f64) -> f64 {
        mass_kg * (1.0 - em_foundations::math::exp(-delta_v_m_s / self.exhaust_velocity_m_s))
    }
}

/// An impulse that would burn for less than this is applied in an instant: a burn of no
/// length has no table.
const SHORTEST_BURN_SECONDS: f64 = 1e-3;
/// A burn sized to empty the tanks lands on the dry mass to rounding.
pub(crate) const DRY_MASS_SLACK: f64 = 1e-12;

pub struct Flight {
    path: Path,
    mass_kg: f64,
    propulsion: Option<Propulsion>,
    /// The open coast has been searched up to here.
    cursor: Instant,
    joins: usize,
}

struct Coast {
    primary: BodyIndex,
    position: DVec3,
    velocity: DVec3,
}

impl Coast {
    fn global(&self, system: &System, time: Instant) -> Result<(DVec3, DVec3), Refusal> {
        let (position, velocity) =
            propagate::state_at(system, self.primary, time).ok_or(Refusal::DegenerateState)?;
        Ok((position + self.position, velocity + self.velocity))
    }

    fn to_inertial(&self, frame: BurnFrame, vector: DVec3) -> Result<DVec3, Refusal> {
        burn::to_inertial(frame, vector, self.position, self.velocity).ok_or(Refusal::DegenerateState)
    }

    /// The same state about whichever body's sphere now contains it, if that is another one.
    fn rehome(&self, system: &System, time: Instant) -> Option<Coast> {
        let (position, velocity) = self.global(system, time).ok()?;
        let primary = influence::containing_at(system, position, time)?;
        if primary == self.primary {
            return None;
        }
        let (primary_position, primary_velocity) = propagate::state_at(system, primary, time)?;
        Some(Coast {
            primary,
            position: position - primary_position,
            velocity: velocity - primary_velocity,
        })
    }
}

impl Flight {
    /// A craft appears with this state relative to `primary`.
    pub fn deploy(
        system: &System,
        primary: BodyIndex,
        position: DVec3,
        velocity: DVec3,
        mass_kg: f64,
        time: Instant,
        event: Option<u128>,
    ) -> Result<Self, Refusal> {
        // A craft heavy enough for a sphere of influence would, once it is a body in the
        // system, change what the same requests produce.
        if !(mass_kg > 0.0 && mass_kg < influence::MIN_SPHERE_MASS_KG) {
            return Err(Refusal::InvalidMass);
        }
        if let Some(soi) = influence::soi_at(system, primary, time)
            && !soi.contains(soi.center + position)
        {
            return Err(Refusal::OutsideSphere);
        }
        let mut flight = Self::new(mass_kg, time);
        flight.push_coast(system, primary, position, velocity, time).map_err(|_| Refusal::InvalidOrbit)?;
        flight.keyframe(time, KeyframeKind::Deploy, event);
        Ok(flight)
    }

    /// Give the craft its engine and its dry mass. Without this an impulse spends nothing
    /// unless it names an exhaust velocity.
    pub fn equip(&mut self, propulsion: Propulsion) -> Result<(), Refusal> {
        let Propulsion { dry_mass_kg, exhaust_velocity_m_s, thrust_n } = propulsion;
        if !(dry_mass_kg >= 0.0 && dry_mass_kg <= self.mass_kg) {
            return Err(Refusal::InvalidMass);
        }
        let positive = |value: f64| value > 0.0 && value.is_finite();
        if !(positive(exhaust_velocity_m_s) && positive(thrust_n)) {
            return Err(Refusal::BurnNotPossible);
        }
        self.propulsion = Some(propulsion);
        // A deployed craft is already on its first coast.
        if let Some(leg) = self.path.legs.last_mut() {
            leg.propulsion = self.propulsion;
        }
        Ok(())
    }

    pub fn propulsion(&self) -> Option<Propulsion> {
        self.propulsion
    }

    /// A flight that carries on from `path` as it stood before `from`, for applying again
    /// only the requests at `from` and later. What a request before `from` caused stays,
    /// whenever it happened: a burn runs to its end. The coast open at `from` is searched
    /// again from its start, so crossings and impacts come out as they did.
    ///
    /// `None` when the craft did not exist before `from`.
    pub fn resume(mut path: Path, from: Instant) -> Option<Self> {
        let ended = |path: Path| {
            let last = path.legs.last()?;
            Some(Self { mass_kg: last.mass_kg, propulsion: last.propulsion, cursor: last.start, joins: 0, path })
        };
        if path.end.is_some_and(|end| end < from) {
            return ended(path);
        }
        let mut kept = path.legs.iter().take_while(|leg| leg.start < from).count();
        let burn_end = match &path.legs.get(kept.checked_sub(1)?)?.motion {
            Motion::Burn(table) => Some(table.end()),
            Motion::Coast { .. } => None,
        };
        if burn_end.is_some() {
            // No coast after the burn: it ended the craft at the surface.
            if path.legs.len() == kept {
                return ended(path);
            }
            kept += 1;
        }
        path.legs.truncate(kept);
        path.end = None;
        path.keyframes.retain(|keyframe| {
            keyframe.time < from || (keyframe.kind == KeyframeKind::BurnEnd && Some(keyframe.time) == burn_end)
        });
        let crossing = |keyframe: &&Keyframe| {
            matches!(keyframe.kind, KeyframeKind::SoiEnter(_) | KeyframeKind::SoiExit(_))
        };
        let joins = path.keyframes.iter().rev().take_while(crossing).count();
        let last = path.legs.last_mut()?;
        last.end = None;
        // A coast that began at a crossing is searched from just past it, as it first was.
        let clearance = if joins > 0 { search::JOIN_CLEARANCE } else { TimeDelta::ZERO };
        Some(Self { mass_kg: last.mass_kg, propulsion: last.propulsion, cursor: last.start + clearance, joins, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn into_path(self) -> Path {
        self.path
    }

    /// After every request applied so far.
    pub fn mass_kg(&self) -> f64 {
        self.mass_kg
    }

    /// Follow the open coast to `until`, or as far as the search looks, laying down joins
    /// and ending the path on an impact.
    pub fn advance(&mut self, system: &System, options: &Options, until: Option<Instant>) {
        search::advance(system, options, self, until);
    }

    /// [`impulse`](Self::impulse) flown as a burn at the engine's thrust, for as long as the
    /// rocket equation gives. Its direction is `delta_v`'s in `frame` throughout: an
    /// orbital direction turns with the orbit.
    ///
    /// `centered` puts half the burn before `time`, where the coast it is on started early
    /// enough, which loses least to the burn's length. Otherwise it starts at `time`.
    ///
    /// A craft with no engine, and a burn too short to tabulate, get the impulse.
    pub fn finite_impulse(
        &mut self,
        system: &System,
        options: &Options,
        time: Instant,
        delta_v: DVec3,
        frame: BurnFrame,
        exhaust_velocity_m_s: Option<f64>,
        centered: bool,
        event: Option<u128>,
    ) -> Result<(), Refusal> {
        let seconds = self.propulsion.map(|propulsion| propulsion.burn_seconds(self.mass_kg, delta_v.length()));
        let (Some(propulsion), Some(seconds)) = (self.propulsion, seconds.filter(|s| *s >= SHORTEST_BURN_SECONDS))
        else {
            return self.impulse(system, options, time, delta_v, frame, exhaust_velocity_m_s, event);
        };
        // Lays down any crossing before `time`, so the last leg is the one burned on.
        self.coast_at(system, options, time)?;
        let leg_start = self.path.legs.last().ok_or(Refusal::Ended)?.start;
        let start = match centered {
            true => (time - TimeDelta::from_seconds(0.5 * seconds)).max(leg_start),
            false => time,
        };
        let burn = Burn {
            direction: delta_v,
            frame,
            thrust_n: propulsion.thrust_n,
            exhaust_velocity_m_s: propulsion.exhaust_velocity_m_s,
            duration: TimeDelta::from_seconds(seconds),
        };
        self.burn(system, options, start, &burn, event)
    }

    /// An instantaneous change of velocity. With an exhaust velocity, its own or the
    /// craft's, it spends mass by the rocket equation, and is refused when that takes the
    /// craft below its dry mass.
    pub fn impulse(
        &mut self,
        system: &System,
        options: &Options,
        time: Instant,
        delta_v: DVec3,
        frame: BurnFrame,
        exhaust_velocity_m_s: Option<f64>,
        event: Option<u128>,
    ) -> Result<(), Refusal> {
        let coast = self.coast_at(system, options, time)?;
        // Before the mass changes: a direction with no meaning here refuses the impulse whole.
        let inertial = coast.to_inertial(frame, delta_v)?;
        let mass_before = self.mass_kg;
        let exhaust = exhaust_velocity_m_s.or(self.propulsion.map(|propulsion| propulsion.exhaust_velocity_m_s));
        if let Some(exhaust) = exhaust {
            if exhaust.is_nan() || exhaust <= 0.0 {
                return Err(Refusal::BurnNotPossible);
            }
            let after = self.mass_kg * em_foundations::math::exp(-delta_v.length() / exhaust);
            if self.propulsion.is_some_and(|propulsion| after < propulsion.dry_mass_kg * (1.0 - DRY_MASS_SLACK)) {
                return Err(Refusal::BurnNotPossible);
            }
            self.mass_kg = after;
        }
        if let Err(refusal) =
            self.push_coast(system, coast.primary, coast.position, coast.velocity + inertial, time)
        {
            self.mass_kg = mass_before;
            return Err(refusal);
        }
        self.joins = 0;
        self.keyframe(time, KeyframeKind::Impulse, event);
        Ok(())
    }

    /// A finite burn, integrated about the primary it starts in. It is cut short at the
    /// surface and at the edge of that primary's sphere of influence, taken at its widest.
    /// The primary is checked again only when the burn ends, so a burn that passes through
    /// a moon's sphere does not feel the moon.
    pub fn burn(
        &mut self,
        system: &System,
        options: &Options,
        time: Instant,
        burn: &Burn,
        event: Option<u128>,
    ) -> Result<(), Refusal> {
        let coast = self.coast_at(system, options, time)?;
        let mu = system.gravitational_constant() * system.mass(coast.primary);
        let table = BurnTable::integrate(&BurnInput {
            start: time,
            duration: burn.duration,
            position: coast.position,
            velocity: coast.velocity,
            mass_kg: self.mass_kg,
            dry_mass_kg: self.propulsion.map_or(0.0, |propulsion| propulsion.dry_mass_kg),
            mu,
            surface_radius: system.radius(coast.primary),
            sphere_radius: influence::soi_at(system, coast.primary, time)
                .filter(|soi| !matches!(soi.model, influence::SoiModel::None))
                .map_or(f64::INFINITY, |soi| soi.bounding_radius()),
            direction: burn.direction,
            frame: burn.frame,
            thrust_n: burn.thrust_n,
            exhaust_velocity_m_s: burn.exhaust_velocity_m_s,
        })
        .map_err(|error| match error {
            BurnError::NotPossible => Refusal::BurnNotPossible,
            BurnError::TooLong => Refusal::BurnTooLong,
        })?;
        let burn_end = table.end();
        let hit_surface = table.hit_surface();
        let (position, velocity) = table.state_at(burn_end);
        let mass_after = table.mass_at(burn_end);

        // The sphere is narrower toward its primary than the radius the burn stops at.
        let after = Coast { primary: coast.primary, position, velocity };
        let after = after.rehome(system, burn_end).unwrap_or(after);
        // Checked before anything changes, so a burn that cannot be followed is skipped whole.
        let after_mu = system.gravitational_constant() * system.mass(after.primary);
        let coastable = search::coast_arc(
            system.name(after.primary), after_mu, after.position, after.velocity, burn_end,
        )
        .is_some();
        if !hit_surface && !coastable {
            return Err(Refusal::DegenerateState);
        }

        self.close(time);
        self.path.legs.push(Leg {
            start: time,
            end: Some(burn_end),
            primary: system.id(coast.primary),
            mass_kg: self.mass_kg,
            propulsion: self.propulsion,
            motion: Motion::Burn(table),
        });
        self.mass_kg = mass_after;
        self.joins = 0;
        self.keyframe(time, KeyframeKind::BurnStart, event);

        if hit_surface {
            self.finish(burn_end, KeyframeKind::Impact(system.id(coast.primary)), None);
        } else {
            self.push_coast(system, after.primary, after.position, after.velocity, burn_end)?;
            self.keyframe(burn_end, KeyframeKind::BurnEnd, None);
        }
        Ok(())
    }

    /// Part of the craft leaves as a new craft of `mass_kg`, with `delta_v` between the
    /// two. Momentum is conserved about the pair's common velocity.
    ///
    /// What leaves comes out of the parent's dry mass, and the parent keeps its propellant:
    /// a stage carries the stages above it as dry mass. `propulsion` is the child's own.
    pub fn separate(
        &mut self,
        system: &System,
        options: &Options,
        time: Instant,
        mass_kg: f64,
        propulsion: Option<Propulsion>,
        delta_v: DVec3,
        frame: BurnFrame,
        event: Option<u128>,
    ) -> Result<Flight, Refusal> {
        let coast = self.coast_at(system, options, time)?;
        let parent_mass = self.mass_kg - mass_kg;
        let from_dry = self.propulsion.is_none_or(|parent| mass_kg <= parent.dry_mass_kg);
        if !(mass_kg > 0.0 && parent_mass > 0.0 && from_dry) {
            return Err(Refusal::InvalidMass);
        }
        let delta_v = coast.to_inertial(frame, delta_v)?;
        let child_velocity = coast.velocity + delta_v * (parent_mass / self.mass_kg);
        let parent_velocity = coast.velocity - delta_v * (mass_kg / self.mass_kg);

        let mut child = Flight::new(mass_kg, time);
        if let Some(propulsion) = propulsion {
            child.equip(propulsion)?;
        }
        child.push_coast(system, coast.primary, coast.position, child_velocity, time)?;
        child.keyframe(time, KeyframeKind::Separated, event);

        let before = (self.mass_kg, self.propulsion);
        self.mass_kg = parent_mass;
        if let Some(propulsion) = &mut self.propulsion {
            propulsion.dry_mass_kg -= mass_kg;
        }
        if let Err(refusal) =
            self.push_coast(system, coast.primary, coast.position, parent_velocity, time)
        {
            (self.mass_kg, self.propulsion) = before;
            return Err(refusal);
        }
        self.joins = 0;
        self.keyframe(time, KeyframeKind::Separate, event);
        Ok(child)
    }

    /// This craft joins `host` and ends. The pair continues from its center of mass with
    /// its combined momentum.
    pub fn dock(
        &mut self,
        host: &mut Flight,
        system: &System,
        options: &Options,
        time: Instant,
        event: Option<u128>,
    ) -> Result<(), Refusal> {
        let coast = self.coast_at(system, options, time)?;
        let (position, velocity) = coast.global(system, time)?;
        let arriving_mass = self.mass_kg;

        let host_coast = host.coast_at(system, options, time)?;
        let (host_position, host_velocity) = host_coast.global(system, time)?;
        let distance_m = (position - host_position).length();
        let speed_m_s = (velocity - host_velocity).length();
        if distance_m > options.dock_range_m || speed_m_s > options.dock_speed_m_s {
            return Err(Refusal::DockOutOfRange { distance_m, speed_m_s });
        }

        let host_share = host.mass_kg / (host.mass_kg + arriving_mass);
        let joined_position = host_coast.position + (position - host_position) * (1.0 - host_share);
        let joined_velocity = host_coast.velocity + (velocity - host_velocity) * (1.0 - host_share);
        let before = (host.mass_kg, host.propulsion);
        host.mass_kg += arriving_mass;
        // All of it, propellant included, is the host's payload: the reverse of separating.
        if let Some(propulsion) = &mut host.propulsion {
            propulsion.dry_mass_kg += arriving_mass;
        }
        if let Err(refusal) =
            host.push_coast(system, host_coast.primary, joined_position, joined_velocity, time)
        {
            (host.mass_kg, host.propulsion) = before;
            return Err(refusal);
        }
        host.joins = 0;
        host.keyframe(time, KeyframeKind::Docked, event);
        self.finish(time, KeyframeKind::Dock, event);
        Ok(())
    }

    pub fn end(
        &mut self,
        system: &System,
        options: &Options,
        time: Instant,
        event: Option<u128>,
    ) -> Result<(), Refusal> {
        self.coast_at(system, options, time)?;
        self.finish(time, KeyframeKind::End, event);
        Ok(())
    }

    fn new(mass_kg: f64, at: Instant) -> Self {
        Self { path: Path::default(), mass_kg, propulsion: None, cursor: at, joins: 0 }
    }

    fn keyframe(&mut self, time: Instant, kind: KeyframeKind, event: Option<u128>) {
        self.path.keyframes.push(Keyframe { time, kind, event });
    }

    fn close(&mut self, time: Instant) {
        if let Some(last) = self.path.legs.last_mut() {
            last.end = Some(time);
        }
    }

    fn finish(&mut self, time: Instant, kind: KeyframeKind, event: Option<u128>) {
        self.close(time);
        self.path.end = Some(time);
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
    ) -> Result<(), Refusal> {
        let mu = system.gravitational_constant() * system.mass(primary);
        let arc = search::coast_arc(system.name(primary), mu, position, velocity, time)
            .ok_or(Refusal::DegenerateState)?;
        self.close(time);
        self.path.legs.push(Leg {
            start: time,
            end: None,
            primary: system.id(primary),
            mass_kg: self.mass_kg,
            propulsion: self.propulsion,
            motion: Motion::Coast { arc, mu },
        });
        self.cursor = time;
        Ok(())
    }

    /// Follow the coast to `time`, then give its primary and the state relative to it.
    fn coast_at(&mut self, system: &System, options: &Options, time: Instant) -> Result<Coast, Refusal> {
        self.advance(system, options, Some(time));
        if self.path.end.is_some() {
            return Err(Refusal::Ended);
        }
        let leg = self.path.legs.last().ok_or(Refusal::Ended)?;
        if time < leg.start {
            // Requests apply in time order, so only a burn still running can start later.
            return Err(Refusal::NotCoasting);
        }
        let primary = system.index_of(leg.primary).ok_or(Refusal::Ended)?;
        let (position, velocity) = leg.local_state_at(time).ok_or(Refusal::DegenerateState)?;
        Ok(Coast { primary, position, velocity })
    }
}
