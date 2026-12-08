//! Impulses that reshape an orbit, worked out from a path.
//!
//! Each gives a change of velocity in the orbital frame of
//! [`BurnFrame::Orbital`](crate::burn::BurnFrame): `x` prograde, `y` orbit normal, `z` in
//! the plane and outward. Nothing here changes the path; the caller applies the impulse.

use em_foundations::time::{Instant, TimeDelta};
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

/// The impulse at `at`, along the direction of motion, that puts `apsis` at `radius_m` from
/// the primary's center. It works anywhere on the orbit, within limits: an apoapsis cannot
/// be below the craft, and a periapsis has to be below `r cos(gamma)`, with `gamma` the
/// flight path angle, because a burn along the velocity leaves that angle as it is.
pub fn set_apsis(path: &Path, at: Instant, apsis: Apsis, radius_m: f64) -> Option<DVec3> {
    let (position, velocity, mu) = coast_state(path, at)?;
    let here = position.length();
    let level = position.cross(velocity).length() / velocity.length();
    if !(radius_m > 0.0 && radius_m.is_finite()) {
        return None;
    }
    // At an apsis `level` equals `here`, and asking for the radius the craft is at then
    // means a circle. The general expression below is 0 / 0 there.
    let at_apsis = (here - level) <= 1e-12 * here;
    if at_apsis && (radius_m - here).abs() <= 1e-12 * here {
        return orbital(position, velocity, velocity.normalize() * (mu / here).sqrt());
    }
    let reachable = match apsis {
        Apsis::Apoapsis => radius_m >= here,
        Apsis::Periapsis => radius_m < level || (at_apsis && radius_m <= here),
    };
    // Energy and angular momentum at the apsis and at the craft, solved for the speed here.
    let speed_squared = 2.0 * mu * (1.0 / here - 1.0 / radius_m) / (1.0 - (level / radius_m).powi(2));
    (reachable && speed_squared > 0.0 && speed_squared.is_finite())
        .then(|| orbital(position, velocity, velocity.normalize() * speed_squared.sqrt()))
        .flatten()
}

/// The orbit a craft is on after an impulse: both apsides from the primary's center, and
/// the unit normal of the plane. `apoapsis_m` is `None` for an orbit that escapes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    pub periapsis_m: f64,
    pub apoapsis_m: Option<f64>,
    pub normal: DVec3,
}

/// The orbit `path` would be on after an impulse of `delta_v` at `at`.
pub fn shape_after(path: &Path, at: Instant, delta_v: DVec3, frame: burn::BurnFrame) -> Option<Shape> {
    let (position, before, mu) = coast_state(path, at)?;
    let velocity = before
        + match frame {
            burn::BurnFrame::Orbital => burn::orbital_basis(position, before)? * delta_v,
            burn::BurnFrame::Inertial => delta_v,
        };
    let radius = position.length();
    let momentum = position.cross(velocity);
    let eccentricity =
        (((velocity.length_squared() - mu / radius) * position - position.dot(velocity) * velocity) / mu).length();
    let parameter = momentum.length_squared() / mu;
    Some(Shape {
        periapsis_m: parameter / (1.0 + eccentricity),
        apoapsis_m: (eccentricity < 1.0).then(|| parameter / (1.0 - eccentricity)),
        normal: momentum.try_normalize()?,
    })
}

/// How far from the primary the orbit at `at` is on the far side of it, half a turn of true
/// anomaly on. `None` for an open orbit that has no far side.
pub fn opposite_radius(path: &Path, at: Instant) -> Option<f64> {
    let (position, velocity, mu) = coast_state(path, at)?;
    let radius = position.length();
    let eccentricity =
        ((velocity.length_squared() - mu / radius) * position - position.dot(velocity) * velocity) / mu;
    // r = p / (1 + e cos(nu)), and half a turn on the cosine changes sign.
    let toward = 1.0 - eccentricity.dot(position) / radius;
    (toward > 0.0).then(|| position.cross(velocity).length_squared() / (mu * toward))
}

/// The impulse that turns the orbit's plane about the craft's position by `angle` radians.
/// A positive angle tilts the direction of motion toward the orbit normal.
///
/// With `opposite_radius_m` the craft's position also becomes an apsis, and the far side of
/// the orbit is that far from the primary. Without it the orbit keeps its shape.
pub fn change_plane(path: &Path, at: Instant, angle: f64, opposite_radius_m: Option<f64>) -> Option<DVec3> {
    let (position, velocity, mu) = coast_state(path, at)?;
    let normal = position.cross(velocity).try_normalize()?;
    let (sin, cos) = angle.sin_cos();
    let heading = along_track(position, velocity)? * cos + normal * sin;
    orbital(position, velocity, turned(position, velocity, mu, heading, opposite_radius_m)?)
}

/// The impulse that puts the orbit in the plane with unit `normal`, keeping its shape. The
/// craft has to be in that plane at `at`: see [`next_plane_crossing`].
pub fn match_plane(path: &Path, at: Instant, normal: DVec3) -> Option<DVec3> {
    let (position, velocity, mu) = coast_state(path, at)?;
    let heading = normal.cross(position).try_normalize()?;
    orbital(position, velocity, turned(position, velocity, mu, heading, None)?)
}

/// The velocity with its horizontal part along `heading`.
fn turned(
    position: DVec3,
    velocity: DVec3,
    mu: f64,
    heading: DVec3,
    opposite_radius_m: Option<f64>,
) -> Option<DVec3> {
    let here = position.length();
    let outward = position / here;
    match opposite_radius_m {
        None => {
            let radial = velocity.dot(outward);
            Some(outward * radial + heading * (velocity - outward * radial).length())
        }
        Some(radius) if radius > 0.0 && radius.is_finite() => {
            Some(heading * (2.0 * mu * radius / (here * (here + radius))).sqrt())
        }
        Some(_) => None,
    }
}

/// When `path` next passes through the plane through its primary with unit `normal`, on the
/// leg it is on at `from`, and whether it is going toward the side `normal` points to.
/// `ascending` asks for one direction only.
///
/// One revolution is searched, or an open leg to its end.
pub fn next_plane_crossing(
    path: &Path,
    from: Instant,
    normal: DVec3,
    ascending: Option<bool>,
) -> Option<(Instant, bool)> {
    const SAMPLES: usize = 256;
    let leg = path.leg_at(from)?;
    let span = match (leg.period(), leg.end) {
        (Some(period), Some(end)) => period.to_seconds().min((end - from).to_seconds()),
        (Some(period), None) => period.to_seconds(),
        (None, Some(end)) => (end - from).to_seconds(),
        (None, None) => return None,
    };
    let height = |seconds: f64| {
        let time = from + TimeDelta::from_seconds(seconds);
        leg.local_state_at(time).map(|(position, _)| position.dot(normal))
    };
    let step = span / SAMPLES as f64;
    let mut before = height(0.0)?;
    for i in 1..=SAMPLES {
        let after = height(i as f64 * step)?;
        let rising = before < 0.0 && after >= 0.0;
        let falling = before > 0.0 && after <= 0.0;
        if (rising || falling) && ascending.is_none_or(|wanted| wanted == rising) {
            let (mut low, mut high) = ((i - 1) as f64 * step, i as f64 * step);
            for _ in 0..60 {
                let mid = 0.5 * (low + high);
                if (height(mid)? < 0.0) == (before < 0.0) {
                    low = mid;
                } else {
                    high = mid;
                }
            }
            let time = from + TimeDelta::from_seconds(0.5 * (low + high));
            return Some((time, rising));
        }
        before = after;
    }
    None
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

    /// Away from an apsis, a burn along the velocity moves the asked apsis to the asked
    /// radius, and the preview agrees with the orbit flown.
    #[test]
    fn an_apsis_can_be_set_from_anywhere_on_the_orbit() {
        let system = system();
        let options = Options::default();
        for (apsis, radius) in [(Apsis::Apoapsis, 40.0e6), (Apsis::Periapsis, 6.6e6)] {
            for seconds in [900.0, 9_000.0] {
                let mut flight = ellipse(&system);
                let at = Instant::J2000 + TimeDelta::from_seconds(seconds);
                let delta_v = set_apsis(flight.path(), at, apsis, radius).unwrap();
                assert!(delta_v.y.abs() < 1e-6, "{delta_v:?}");
                let shape = shape_after(flight.path(), at, delta_v, BurnFrame::Orbital).unwrap();
                flight.impulse(&system, &options, at, delta_v, BurnFrame::Orbital, None, None).unwrap();
                let (periapsis, apoapsis) = last_arc(&flight);
                let set = if apsis == Apsis::Apoapsis { apoapsis } else { periapsis };
                assert!((set - radius).abs() < 1.0, "{apsis:?} {seconds} {set}");
                assert!((shape.periapsis_m - periapsis).abs() < 1.0, "{shape:?} {periapsis}");
                assert!((shape.apoapsis_m.unwrap() - apoapsis).abs() < 1.0, "{shape:?} {apoapsis}");
            }
        }
    }

    #[test]
    fn an_apsis_out_of_reach_has_no_solution() {
        let system = system();
        let flight = ellipse(&system);
        // About 12000 km out and climbing.
        let at = Instant::J2000 + TimeDelta::from_seconds(3_000.0);
        let (position, velocity) = flight.path().local_state_at(at).unwrap();
        let here = position.length();
        let level = position.cross(velocity).length() / velocity.length();
        assert!(level < here * 0.99);
        assert!(set_apsis(flight.path(), at, Apsis::Apoapsis, here * 0.9).is_none());
        assert!(set_apsis(flight.path(), at, Apsis::Periapsis, 0.5 * (level + here)).is_none());
        assert!(set_apsis(flight.path(), at, Apsis::Periapsis, level * 0.9).is_some());
        // At periapsis, the craft's own radius asks for a circle.
        let circle = set_apsis(flight.path(), Instant::J2000, Apsis::Apoapsis, 7.0e6).unwrap();
        let shape = shape_after(flight.path(), Instant::J2000, circle, BurnFrame::Orbital).unwrap();
        assert!((shape.apoapsis_m.unwrap() - 7.0e6).abs() < 1.0, "{shape:?}");
    }

    fn last_normal(flight: &Flight, at: Instant) -> DVec3 {
        let (position, velocity) = flight.path().legs.last().unwrap().local_state_at(at).unwrap();
        position.cross(velocity).normalize()
    }

    /// The ellipse lies in the XY plane. Turning it 10 degrees at periapsis tilts its normal
    /// by 10 degrees and leaves both apsides where they were.
    #[test]
    fn a_plane_change_turns_the_plane_and_keeps_the_shape() {
        let system = system();
        let options = Options::default();
        let mut flight = ellipse(&system);
        let at = Instant::J2000 + TimeDelta::from_seconds(900.0);
        assert!((opposite_radius(flight.path(), Instant::J2000).unwrap() - 21.0e6).abs() < 1.0);
        let delta_v = change_plane(flight.path(), at, 10.0_f64.to_radians(), None).unwrap();
        flight.impulse(&system, &options, at, delta_v, BurnFrame::Orbital, None, None).unwrap();
        let tilt = last_normal(&flight, at).angle_between(DVec3::Z).to_degrees();
        assert!((tilt - 10.0).abs() < 1e-6, "{tilt}");
        let (periapsis, apoapsis) = last_arc(&flight);
        assert!((periapsis - 7.0e6).abs() < 1.0 && (apoapsis - 21.0e6).abs() < 1.0, "{periapsis} {apoapsis}");
    }

    #[test]
    fn a_plane_change_can_set_the_far_side_of_the_orbit() {
        let system = system();
        let options = Options::default();
        let mut flight = ellipse(&system);
        let at = Instant::J2000;
        let delta_v = change_plane(flight.path(), at, -4.0_f64.to_radians(), Some(30.0e6)).unwrap();
        flight.impulse(&system, &options, at, delta_v, BurnFrame::Orbital, None, None).unwrap();
        let tilt = last_normal(&flight, at).angle_between(DVec3::Z).to_degrees();
        assert!((tilt - 4.0).abs() < 1e-6, "{tilt}");
        let (periapsis, apoapsis) = last_arc(&flight);
        assert!((periapsis - 7.0e6).abs() < 1.0 && (apoapsis - 30.0e6).abs() < 1.0, "{periapsis} {apoapsis}");
    }

    /// A plane tilted 20 degrees about the Y axis. The ellipse meets it on the Y axis, going
    /// up at one crossing and down at the other, and a burn at either puts it in the plane.
    #[test]
    fn matching_a_plane_at_a_crossing_puts_the_orbit_in_it() {
        let system = system();
        let options = Options::default();
        let tilt = 20.0_f64.to_radians();
        let normal = DVec3::new(tilt.sin(), 0.0, tilt.cos());
        for ascending in [true, false] {
            let mut flight = ellipse(&system);
            let (at, rising) =
                next_plane_crossing(flight.path(), Instant::J2000, normal, Some(ascending)).unwrap();
            assert_eq!(rising, ascending);
            let (position, _) = flight.path().local_state_at(at).unwrap();
            assert!(position.dot(normal).abs() < 1e-3 && position.x.abs() < 1.0, "{position:?}");
            let delta_v = match_plane(flight.path(), at, normal).unwrap();
            flight.impulse(&system, &options, at, delta_v, BurnFrame::Orbital, None, None).unwrap();
            let off = last_normal(&flight, at).angle_between(normal).to_degrees();
            assert!(off < 1e-6, "{off}");
            let (periapsis, apoapsis) = last_arc(&flight);
            assert!((periapsis - 7.0e6).abs() < 1.0 && (apoapsis - 21.0e6).abs() < 1.0);
        }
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
