//! Lambert's problem: the conic joining two positions in a given time.
//!
//! Universal-variable form, for less than one revolution. Elliptic and hyperbolic transfers
//! share one equation, so a fast transfer needs no special case.

use glam::DVec3;

/// Which of the two arcs between the positions to fly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    /// The transfer angle below pi.
    Short,
    /// The transfer angle above pi.
    Long,
}

const SERIES_BELOW: f64 = 1e-2;

/// Stumpff function C(z).
fn stumpff_c(z: f64) -> f64 {
    // The closed forms cancel near zero. Four series terms are exact to f64 below this.
    if z.abs() < SERIES_BELOW {
        0.5 - z / 24.0 + z * z / 720.0 - z * z * z / 40_320.0
    } else if z > 0.0 {
        (1.0 - crate::math::cos(z.sqrt())) / z
    } else {
        (crate::math::cosh((-z).sqrt()) - 1.0) / -z
    }
}

/// Stumpff function S(z).
fn stumpff_s(z: f64) -> f64 {
    if z.abs() < SERIES_BELOW {
        1.0 / 6.0 - z / 120.0 + z * z / 5_040.0 - z * z * z / 362_880.0
    } else if z > 0.0 {
        let s = z.sqrt();
        (s - crate::math::sin(s)) / (s * s * s)
    } else {
        let s = (-z).sqrt();
        (crate::math::sinh(s) - s) / (s * s * s)
    }
}

/// Velocities at `from` and at `to` on the conic that joins them in `time_of_flight`
/// seconds, about a primary of gravitational parameter `mu`.
///
/// Positions are relative to the primary. `None` when the positions are collinear with the
/// primary (the plane is undefined), or the time is not positive.
pub fn solve(
    mu: f64,
    from: DVec3,
    to: DVec3,
    time_of_flight: f64,
    way: Way,
) -> Option<(DVec3, DVec3)> {
    let (r1, r2) = (from.length(), to.length());
    if !(time_of_flight > 0.0 && mu > 0.0 && r1 > 0.0 && r2 > 0.0) {
        return None;
    }
    let cos_angle = (from.dot(to) / (r1 * r2)).clamp(-1.0, 1.0);
    // `sin * sqrt(r1 r2 / (1 - cos))` with the sine divided through: that form cancels at
    // small angles, which is where a close rendezvous is.
    let a = match way {
        Way::Short => (r1 * r2 * (1.0 + cos_angle)).sqrt(),
        Way::Long => -(r1 * r2 * (1.0 + cos_angle)).sqrt(),
    };
    let same_direction = 1.0 - cos_angle < 1e-14;
    if !a.is_finite() || a.abs() < 1e-9 * (r1 + r2) || same_direction {
        return None;
    }

    let y = |z: f64| r1 + r2 + a * (z * stumpff_s(z) - 1.0) / stumpff_c(z).sqrt();
    // Flight time at `z`, less the time asked for. Increases with `z`. `None` where `y` is
    // negative, which lies below every solution.
    let excess = |z: f64| {
        let y = y(z);
        (y >= 0.0).then(|| {
            crate::math::powf(y / stumpff_c(z), 1.5) * stumpff_s(z) + a * y.sqrt()
                - mu.sqrt() * time_of_flight
        })
    };

    // One revolution ends at z = 4 pi^2, where the flight time diverges.
    let mut high = 4.0 * std::f64::consts::PI * std::f64::consts::PI * (1.0 - 1e-9);
    let mut low = -4.0 * std::f64::consts::PI * std::f64::consts::PI;
    for _ in 0..40 {
        match excess(low) {
            Some(value) if value > 0.0 => low *= 2.0,
            _ => break,
        }
    }
    for _ in 0..200 {
        let mid = 0.5 * (low + high);
        match excess(mid) {
            Some(value) if value > 0.0 => high = mid,
            _ => low = mid,
        }
    }
    let z = 0.5 * (low + high);
    let y = y(z);
    if y.is_nan() || y <= 0.0 {
        return None;
    }

    let f = 1.0 - y / r1;
    let g = a * (y / mu).sqrt();
    let g_dot = 1.0 - y / r2;
    let departure = (to - f * from) / g;
    let arrival = (g_dot * to - from) / g;
    (departure.is_finite() && arrival.is_finite()).then_some((departure, arrival))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kepler::state;

    const MU: f64 = 3.986004418e14;

    /// A quarter of a circular orbit is flown at circular speed.
    #[test]
    fn a_quarter_circle_needs_circular_speed() {
        let r = 7.0e6;
        let period = std::f64::consts::TAU * (r * r * r / MU).sqrt();
        let (v1, v2) =
            solve(MU, DVec3::X * r, DVec3::Y * r, period / 4.0, Way::Short).unwrap();
        let circular = (MU / r).sqrt();
        assert!((v1 - DVec3::Y * circular).length() < 1e-6, "{v1:?}");
        assert!((v2 + DVec3::X * circular).length() < 1e-6, "{v2:?}");
    }

    /// Where a body at `position` with `velocity` is after `seconds`, by Kepler's equation.
    fn coast(position: DVec3, velocity: DVec3, seconds: f64) -> (DVec3, DVec3) {
        use crate::kepler::anomaly;
        let mut elements = state::from_state(MU, position, velocity).unwrap();
        let (a, e) = (elements.semi_major_axis, elements.eccentricity);
        let rate = (MU / (a * a * a).abs()).sqrt();
        let mean = if e < 1.0 {
            anomaly::mean_from_eccentric(anomaly::eccentric_from_true(elements.true_anomaly, e), e)
        } else {
            let hyperbolic = anomaly::hyperbolic_from_true(elements.true_anomaly, e).unwrap();
            anomaly::mean_from_hyperbolic(hyperbolic, e)
        };
        elements.true_anomaly = anomaly::true_from_mean(mean + rate * seconds, e).unwrap();
        state::to_state(MU, &elements).unwrap()
    }

    /// The definition of the problem: leave `from` at the departure velocity, coast for the
    /// flight time, and be at `to` with the arrival velocity. Elliptic and hyperbolic
    /// transfers, both ways round, in and out of the plane.
    #[test]
    fn the_departure_velocity_arrives_at_the_target_on_time() {
        let leo = DVec3::new(7.0e6, 1.0e6, 2.0e5);
        let cases = [
            ("short ellipse", leo, DVec3::new(-2.0e7, 3.0e7, 4.0e6), 9_000.0, Way::Short),
            ("long ellipse", leo, DVec3::new(-2.0e7, 3.0e7, 4.0e6), 40_000.0, Way::Long),
            ("fast hyperbola", leo, DVec3::new(-2.0e7, 3.0e7, 4.0e6), 900.0, Way::Short),
            ("slow, near apoapsis", leo, DVec3::new(-4.0e7, 1.0e6, -3.0e6), 30_000.0, Way::Short),
            ("out of plane", leo, DVec3::new(1.0e6, 2.0e6, 4.2e7), 20_000.0, Way::Short),
            ("small angle", leo, DVec3::new(7.2e6, 1.5e6, 2.1e5), 80.0, Way::Short),
            ("nearly opposite", leo, DVec3::new(-1.4e7, -1.9e6, 1.0e6), 12_000.0, Way::Long),
            ("to a higher orbit the long way", leo, DVec3::new(3.0e7, -3.0e7, 0.0), 50_000.0, Way::Long),
        ];
        for (name, from, to, time, way) in cases {
            let (v1, v2) = solve(MU, from, to, time, way).unwrap_or_else(|| panic!("{name}"));
            let (arrived, arriving) = coast(from, v1, time);
            assert!((arrived - to).length() < to.length() * 1e-8,
                "{name}: missed by {} m", (arrived - to).length());
            assert!((arriving - v2).length() < v2.length() * 1e-8,
                "{name}: arrival velocity off by {} m/s", (arriving - v2).length());
        }
    }

    /// The two ways are different orbits between the same points, in opposite directions.
    #[test]
    fn the_two_ways_go_round_opposite_sides() {
        let (from, to) = (DVec3::X * 7.0e6, DVec3::new(0.0, 9.0e6, 1.0e6));
        let (short, _) = solve(MU, from, to, 5_000.0, Way::Short).unwrap();
        let (long, _) = solve(MU, from, to, 5_000.0, Way::Long).unwrap();
        let plane = from.cross(to);
        assert!(from.cross(short).dot(plane) > 0.0);
        assert!(from.cross(long).dot(plane) < 0.0);
    }

    /// Faster than the minimum-energy transfer, a shorter flight needs more speed. Slower
    /// than it, the path is lofted and needs more speed again, so those times are left out.
    #[test]
    fn a_shorter_fast_flight_needs_more_speed() {
        let (from, to) = (DVec3::X * 7.0e6, DVec3::new(-1.0e7, 2.0e7, 0.0));
        let speeds: Vec<f64> = [8_000.0, 3_000.0, 1_000.0, 300.0]
            .iter()
            .map(|&time| solve(MU, from, to, time, Way::Short).unwrap().0.length())
            .collect();
        assert!(speeds.windows(2).all(|pair| pair[0] < pair[1]), "{speeds:?}");
    }

    #[test]
    fn unusable_inputs_have_no_answer() {
        let (from, to) = (DVec3::X * 7.0e6, DVec3::Y * 7.0e6);
        assert!(solve(MU, from, to, 0.0, Way::Short).is_none());
        assert!(solve(MU, from, to, -5.0, Way::Short).is_none());
        assert!(solve(0.0, from, to, 1_000.0, Way::Short).is_none());
        assert!(solve(MU, DVec3::ZERO, to, 1_000.0, Way::Short).is_none());
        assert!(solve(MU, from, from * 2.0, 1_000.0, Way::Short).is_none());
    }

    #[test]
    fn collinear_positions_have_no_answer() {
        assert!(solve(MU, DVec3::X * 7.0e6, DVec3::X * -7.0e6, 3_000.0, Way::Short).is_none());
    }
}
