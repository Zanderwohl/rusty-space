//! Transfer planning: the impulse that takes a craft to a moving target.
//!
//! A plan is a suggestion. It becomes part of a mission only when its impulse is inserted
//! into the log as an [`EventKind::Impulse`].

use em_foundations::kepler::lambert::{self, Way};
use em_foundations::time::{Instant, TimeDelta};
use em_sim::crossing::Traveler;
use em_sim::propagate;
use em_sim::system::System;
use glam::DVec3;

use crate::event::{BurnFrame, EventKind};
use crate::track::Track;

#[derive(Clone, Copy, Debug)]
pub struct Transfer {
    pub depart: Instant,
    pub arrive: Instant,
    /// Change of velocity at departure, simulation axes, meters a second.
    pub departure_delta_v: DVec3,
    /// The craft's velocity relative to the target on arrival. Its negative is the impulse
    /// that matches velocities: a rendezvous burn, or the excess a capture has to remove.
    pub arrival_velocity: DVec3,
}

impl Transfer {
    /// Both impulses together, meters a second.
    pub fn total_delta_v(&self) -> f64 {
        self.departure_delta_v.length() + self.arrival_velocity.length()
    }

    pub fn departure_impulse(&self) -> EventKind {
        EventKind::Impulse {
            delta_v: self.departure_delta_v,
            frame: BurnFrame::Inertial,
            exhaust_velocity_m_s: None,
        }
    }

    pub fn arrival_impulse(&self) -> EventKind {
        EventKind::Impulse {
            delta_v: -self.arrival_velocity,
            frame: BurnFrame::Inertial,
            exhaust_velocity_m_s: None,
        }
    }
}

/// The cheaper of the two single-revolution transfers from `track` at `depart` to where
/// `target` is at `arrive`.
///
/// The transfer is a conic about the craft's primary at `depart`, so the target has to be
/// reachable inside that sphere: a moon from planetary orbit, a planet from solar orbit, or
/// another craft about the same body. A body target is aimed at its center.
pub fn transfer(
    system: &System,
    track: &Track,
    depart: Instant,
    target: &dyn Traveler,
    arrive: Instant,
) -> Option<Transfer> {
    let leg = track.leg_at(depart)?;
    let primary = system.index_of(leg.primary)?;
    let mu = system.gravitational_constant() * system.mass(primary);
    let (position, velocity) = leg.local_state_at(depart)?;

    let (primary_position, primary_velocity) = propagate::state_at(system, primary, arrive)?;
    let (target_position, target_velocity) = target.state_at(arrive)?;
    let target_position = target_position - primary_position;
    let target_velocity = target_velocity - primary_velocity;

    let flight = (arrive - depart).to_seconds();
    [Way::Short, Way::Long]
        .into_iter()
        .filter_map(|way| lambert::solve(mu, position, target_position, flight, way))
        .map(|(departure, arrival)| Transfer {
            depart,
            arrive,
            departure_delta_v: departure - velocity,
            arrival_velocity: arrival - target_velocity,
        })
        .min_by(|a, b| a.total_delta_v().total_cmp(&b.total_delta_v()))
}

/// The cheapest transfer over a grid of departure times and flight times.
///
/// The grid is the data of a porkchop plot; this returns its minimum. `steps` samples each
/// axis, ends included.
pub fn cheapest(
    system: &System,
    track: &Track,
    target: &dyn Traveler,
    departures: (Instant, Instant),
    flight_times: (TimeDelta, TimeDelta),
    steps: usize,
) -> Option<Transfer> {
    grid(system, track, target, departures, flight_times, steps)
        .into_iter()
        .flatten()
        .min_by(|a, b| a.total_delta_v().total_cmp(&b.total_delta_v()))
}

/// Every transfer on the grid, row by departure time, column by flight time. `None` where
/// no transfer exists.
pub fn grid(
    system: &System,
    track: &Track,
    target: &dyn Traveler,
    departures: (Instant, Instant),
    flight_times: (TimeDelta, TimeDelta),
    steps: usize,
) -> Vec<Option<Transfer>> {
    let steps = steps.max(2);
    let fraction = |i: usize| i as f64 / (steps - 1) as f64;
    let mut cells = Vec::with_capacity(steps * steps);
    for i in 0..steps {
        let depart = departures.0 + (departures.1 - departures.0) * fraction(i);
        for j in 0..steps {
            let flight = flight_times.0 + (flight_times.1 - flight_times.0) * fraction(j);
            cells.push(transfer(system, track, depart, target, depart + flight));
        }
    }
    cells
}
