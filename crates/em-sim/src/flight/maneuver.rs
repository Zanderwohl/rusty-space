//! Impulses that reshape an orbit, worked out from a path.
//!
//! Each gives a change of velocity in the orbital frame of
//! [`BurnFrame::Orbital`](crate::burn::BurnFrame): `x` prograde, `y` orbit normal, `z` in
//! the plane and outward. Nothing here changes the path; the caller applies the impulse.

use em_foundations::time::Instant;
use glam::DVec3;

use super::path::{Leg, Motion, Path};
use crate::burn;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Apsis {
    Periapsis,
    Apoapsis,
}

/// The first passage through `apsis` after `from` that the craft flies. A leg that ends
/// before reaching the apsis is passed over for the legs after it. `None` when no coast
/// from `from` on reaches one.
pub fn next_apsis(path: &Path, from: Instant, apsis: Apsis) -> Option<Instant> {
    path.leg_at(from)?;
    path.legs
        .iter()
        .filter(|leg| leg.end.is_none_or(|end| end > from))
        .find_map(|leg| apsis_on(leg, from.max(leg.start), apsis))
}

/// The passage after `from` on this leg, if the leg lasts that long.
fn apsis_on(leg: &Leg, from: Instant, apsis: Apsis) -> Option<Instant> {
    let Motion::Coast { arc, mu } = &leg.motion else { return None };
    let periapsis = arc.time_at_periapsis_passage(*mu);
    let time = if arc.is_open() {
        (apsis == Apsis::Periapsis && periapsis > from).then_some(periapsis)?
    } else {
        let period = arc.period(*mu);
        let first = match apsis {
            Apsis::Periapsis => periapsis,
            Apsis::Apoapsis => periapsis + period * 0.5,
        };
        let revolutions = ((from - first).to_seconds() / period.to_seconds()).floor() + 1.0;
        first + period * revolutions
    };
    (time.is_finite() && leg.end.is_none_or(|end| time < end)).then_some(time)
}

/// The impulse at `at` that leaves the craft on a circle at its present radius.
pub fn circularize(path: &Path, at: Instant) -> Option<DVec3> {
    let (position, velocity, mu) = coast_state(path, at)?;
    let speed = (mu / position.length()).sqrt();
    orbital(position, velocity, along_track(position, velocity)? * speed)
}

/// The impulse at `at` that makes this point an apsis and puts the opposite one at
/// `radius_m` from the primary's center.
pub fn set_opposite_apsis(path: &Path, at: Instant, radius_m: f64) -> Option<DVec3> {
    let (position, velocity, mu) = coast_state(path, at)?;
    let here = position.length();
    if !(radius_m > 0.0 && radius_m.is_finite()) {
        return None;
    }
    // Vis-viva with a = (here + radius) / 2.
    let speed = (2.0 * mu * radius_m / (here * (here + radius_m))).sqrt();
    orbital(position, velocity, along_track(position, velocity)? * speed)
}

/// Position and velocity relative to the primary at `at`, and the primary's mu.
///
/// After everything already at `at` has applied, because an impulse added there applies
/// after it too.
fn coast_state(path: &Path, at: Instant) -> Option<(DVec3, DVec3, f64)> {
    let leg = path.leg_at(at)?;
    let Motion::Coast { mu, .. } = &leg.motion else { return None };
    let (position, velocity) = leg.local_state_at(at)?;
    Some((position, velocity, *mu))
}

/// The unit direction of motion with the radial part removed.
fn along_track(position: DVec3, velocity: DVec3) -> Option<DVec3> {
    let normal = position.cross(velocity).try_normalize()?;
    normal.cross(position).try_normalize()
}

fn orbital(position: DVec3, velocity: DVec3, wanted: DVec3) -> Option<DVec3> {
    Some(burn::orbital_basis(position, velocity)?.transpose() * (wanted - velocity))
}

#[cfg(test)]
mod tests {
    use em_foundations::time::TimeDelta;

    use super::*;
    use crate::appearance::Appearance;
    use crate::body::BodyInfo;
    use crate::burn::BurnFrame;
    use crate::flight::{Flight, Options};
    use crate::motive::Motive;
    use crate::system::{BodyDef, System};

    const MU: f64 = 6.674_30e-11 * 5.972e24;

    fn system() -> System {
        let mut system = System::new(6.674_30e-11);
        system
            .insert(BodyDef {
                info: BodyInfo { id: "Earth".into(), mass: 5.972e24, major: true, ..Default::default() },
                motive: Motive::fixed(DVec3::ZERO),
                rotation: None,
                appearance: Appearance::Empty,
            })
            .unwrap();
        system
    }

    /// Periapsis 7000 km, apoapsis 21000 km, deployed at periapsis.
    fn ellipse(system: &System) -> Flight {
        let (rp, ra) = (7.0e6, 21.0e6);
        let speed = (2.0 * MU * ra / (rp * (rp + ra))).sqrt();
        let earth = system.by_name("Earth").unwrap();
        Flight::deploy(system, earth, DVec3::X * rp, DVec3::Y * speed, 1000.0, Instant::J2000, None)
            .unwrap()
    }

    fn last_arc(flight: &Flight) -> (f64, f64) {
        let Motion::Coast { arc, .. } = &flight.path().legs.last().unwrap().motion else {
            panic!("the last leg is a burn")
        };
        (arc.periapsis(), arc.apoapsis().unwrap())
    }

    #[test]
    fn circularizing_at_apoapsis_leaves_a_circle_there() {
        let system = system();
        let options = Options::default();
        let mut flight = ellipse(&system);
        let at = next_apsis(flight.path(), Instant::J2000, Apsis::Apoapsis).unwrap();
        let delta_v = circularize(flight.path(), at).unwrap();
        assert!(delta_v.x > 0.0 && delta_v.y.abs() < 1e-6 && delta_v.z.abs() < 1e-3, "{delta_v:?}");
        flight.impulse(&system, &options, at, delta_v, BurnFrame::Orbital, None, None).unwrap();
        let (periapsis, apoapsis) = last_arc(&flight);
        assert!((periapsis - 21.0e6).abs() < 1.0 && (apoapsis - 21.0e6).abs() < 1.0);
    }

    #[test]
    fn the_opposite_apsis_lands_where_asked() {
        let system = system();
        let options = Options::default();
        let mut flight = ellipse(&system);
        let after = Instant::J2000 + TimeDelta::from_seconds(60.0);
        let at = next_apsis(flight.path(), after, Apsis::Periapsis).unwrap();
        let delta_v = set_opposite_apsis(flight.path(), at, 42.0e6).unwrap();
        flight.impulse(&system, &options, at, delta_v, BurnFrame::Orbital, None, None).unwrap();
        let (periapsis, apoapsis) = last_arc(&flight);
        assert!((periapsis - 7.0e6).abs() < 1.0, "{periapsis}");
        assert!((apoapsis - 42.0e6).abs() < 1.0, "{apoapsis}");
    }

    /// A second node planned from the same instant must see the orbit the first one left.
    #[test]
    fn planning_reads_the_state_after_an_impulse_already_there() {
        let system = system();
        let options = Options::default();
        let mut flight = ellipse(&system);
        let at = next_apsis(flight.path(), Instant::J2000, Apsis::Apoapsis).unwrap();
        let delta_v = circularize(flight.path(), at).unwrap();
        flight.impulse(&system, &options, at, delta_v, BurnFrame::Orbital, None, None).unwrap();
        let again = circularize(flight.path(), at).unwrap();
        assert!(again.length() < 1e-6, "{again:?}");
        // The leg that ended at the node is passed over for the circle after it.
        assert!(next_apsis(flight.path(), Instant::J2000, Apsis::Apoapsis).is_some());
    }

    #[test]
    fn apsides_come_in_order_and_after_the_instant_asked() {
        let system = system();
        let flight = ellipse(&system);
        let path = flight.path();
        let apoapsis = next_apsis(path, Instant::J2000, Apsis::Apoapsis).unwrap();
        let periapsis = next_apsis(path, Instant::J2000, Apsis::Periapsis).unwrap();
        assert!(Instant::J2000 < apoapsis && apoapsis < periapsis);
        assert!(next_apsis(path, Instant::J2000 - TimeDelta::from_seconds(1.0), Apsis::Apoapsis).is_none());
        let later = next_apsis(path, apoapsis, Apsis::Apoapsis).unwrap();
        assert!(((later - apoapsis).to_seconds() - (periapsis - Instant::J2000).to_seconds()).abs() < 1e-3);
    }
}
