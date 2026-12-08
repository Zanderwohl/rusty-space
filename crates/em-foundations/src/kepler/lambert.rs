//! Lambert's problem: the conic joining two positions in a given time.
//!
//! Universal-variable form. Elliptic and hyperbolic transfers share one equation, so a fast
//! transfer needs no special case. The variable `z` is the square of the change in eccentric
//! anomaly, so a transfer with `n` whole revolutions has `z` between `(2 pi n)^2` and
//! `(2 pi (n + 1))^2`. The flight time diverges at both ends of that interval and has one
//! minimum inside it for `n >= 1`: a longer time has two solutions and a shorter one none.

use glam::DVec3;

/// Which of the two arcs between the positions to fly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    /// The transfer angle below pi.
    Short,
    /// The transfer angle above pi.
    Long,
}

/// Which of the two transfers with the same count of whole revolutions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Branch {
    /// The smaller change in eccentric anomaly.
    Low,
    /// The larger change in eccentric anomaly.
    High,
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

/// The two positions as the universal-variable equations use them.
struct Chord {
    mu: f64,
    r1: f64,
    r2: f64,
    a: f64,
}

impl Chord {
    /// `None` when the positions are collinear with the primary, or an input is unusable.
    fn new(mu: f64, from: DVec3, to: DVec3, time_of_flight: f64, way: Way) -> Option<Self> {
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
        Some(Self { mu, r1, r2, a })
    }

    fn y(&self, z: f64) -> f64 {
        self.y_from(z, stumpff_c(z), stumpff_s(z))
    }

    fn y_from(&self, z: f64, c: f64, s: f64) -> f64 {
        self.r1 + self.r2 + self.a * (z * s - 1.0) / c.sqrt()
    }

    /// Flight time at `z`, times the root of `mu`. `None` where `y` is negative.
    fn time(&self, z: f64) -> Option<f64> {
        let (c, s) = (stumpff_c(z), stumpff_s(z));
        let y = self.y_from(z, c, s);
        (y >= 0.0).then(|| crate::math::powf(y / c, 1.5) * s + self.a * y.sqrt())
    }

    fn velocities(&self, z: f64, from: DVec3, to: DVec3) -> Option<(DVec3, DVec3)> {
        let y = self.y(z);
        if y.is_nan() || y <= 0.0 {
            return None;
        }
        let f = 1.0 - y / self.r1;
        let g = self.a * (y / self.mu).sqrt();
        let g_dot = 1.0 - y / self.r2;
        let departure = (to - f * from) / g;
        let arrival = (g_dot * to - from) / g;
        (departure.is_finite() && arrival.is_finite()).then_some((departure, arrival))
    }
}

/// Velocities at `from` and at `to` on the conic that joins them in `time_of_flight`
/// seconds with less than one revolution, about a primary of gravitational parameter `mu`.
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
    let chord = Chord::new(mu, from, to, time_of_flight, way)?;
    // Increases with `z`. Negative `y` lies below every solution.
    let excess = |z: f64| chord.time(z).map(|time| time - mu.sqrt() * time_of_flight);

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
        // The interval is one step of f64 wide, so further halving changes nothing.
        if mid <= low || mid >= high {
            break;
        }
        match excess(mid) {
            Some(value) if value > 0.0 => high = mid,
            _ => low = mid,
        }
    }
    chord.velocities(0.5 * (low + high), from, to)
}

/// An upper bound on the whole revolutions a transfer of `time_of_flight` seconds can make.
/// No ellipse through both positions has a shorter period than the minimum-energy one.
pub fn most_revolutions(mu: f64, from: DVec3, to: DVec3, time_of_flight: f64) -> u32 {
    let semi_perimeter = 0.5 * (from.length() + to.length() + (to - from).length());
    let smallest = 0.5 * semi_perimeter;
    let period = std::f64::consts::TAU * (smallest * smallest * smallest / mu).sqrt();
    let revolutions = time_of_flight / period;
    if revolutions.is_finite() && revolutions > 0.0 { revolutions as u32 } else { 0 }
}

/// [`solve`] for a transfer that passes `to` `revolutions` times before arriving there.
/// `revolutions` is at least 1.
///
/// `None` also when the time is too short for that many revolutions.
pub fn solve_revolutions(
    mu: f64,
    from: DVec3,
    to: DVec3,
    time_of_flight: f64,
    way: Way,
    revolutions: u32,
    branch: Branch,
) -> Option<(DVec3, DVec3)> {
    let [low, high] = solve_both_branches(mu, from, to, time_of_flight, way, revolutions);
    match branch {
        Branch::Low => low,
        Branch::High => high,
    }
}

/// How far the search for a flight time short enough narrows its interval before it gives
/// up: 34 steps of the golden section leave 1e-7 of it. The time is flat at its minimum, so
/// a shorter time further in differs by far less than that.
const SHORTEST_STEPS: usize = 34;

/// [`solve_revolutions`] for [`Branch::Low`] and [`Branch::High`], in that order. The two
/// share the search for a point between them, which is most of the work when there is no
/// solution.
pub fn solve_both_branches(
    mu: f64,
    from: DVec3,
    to: DVec3,
    time_of_flight: f64,
    way: Way,
    revolutions: u32,
) -> [Option<(DVec3, DVec3)>; 2] {
    let Some(chord) = Chord::new(mu, from, to, time_of_flight, way) else { return [None, None] };
    if revolutions == 0 || revolutions > most_revolutions(mu, from, to, time_of_flight) {
        return [None, None];
    }
    let wanted = mu.sqrt() * time_of_flight;
    // Flight time at `z` less the time asked for. Within about 1e-8 rad of an interval's
    // end `stumpff_c` rounds to zero, and the time is then infinite or, the long way, not a
    // number. Both count as too long.
    let excess = |z: f64| {
        chord.time(z).filter(|time| time.is_finite()).map_or(f64::INFINITY, |time| time - wanted)
    };

    let n = revolutions as f64;
    let (start, end) = (
        (std::f64::consts::TAU * n).powi(2),
        (std::f64::consts::TAU * (n + 1.0)).powi(2),
    );
    let margin = (end - start) * 1e-9;
    let (start, end) = (start + margin, end - margin);

    // The time falls from `start` to one minimum and rises from there to `end`, so any
    // point where it is short enough lies between the two solutions. Golden-section search
    // toward the minimum finds one, or shows there is none. Each step reuses an inner point.
    const SHRINK: f64 = 0.618_033_988_749_894_9;
    let (mut low, mut high) = (start, end);
    let mut left = high - SHRINK * (high - low);
    let mut right = low + SHRINK * (high - low);
    let (mut at_left, mut at_right) = (excess(left), excess(right));
    let mut steps = 0;
    while at_left.min(at_right) > 0.0 {
        if steps == SHORTEST_STEPS {
            return [None, None];
        }
        steps += 1;
        if at_left < at_right {
            (high, right, at_right) = (right, left, at_left);
            left = high - SHRINK * (high - low);
            at_left = excess(left);
        } else {
            (low, left, at_left) = (left, right, at_right);
            right = low + SHRINK * (high - low);
            at_right = excess(right);
        }
    }
    let between = if at_left <= at_right { (left, at_left) } else { (right, at_right) };

    [start, end].map(|far| chord.velocities(root(&excess, (far, excess(far)), between, wanted), from, to))
}

/// Where `excess` crosses zero between `above`, where it is positive, and `below`, where it
/// is not. Each is a point and the value there. `scale` sets the tolerance on the value.
///
/// False position with the Illinois correction, after a few halvings: the function is steep
/// near an interval's end, where a chord through the end point would barely move.
fn root(excess: &impl Fn(f64) -> f64, above: (f64, f64), below: (f64, f64), scale: f64) -> f64 {
    const HALVINGS: usize = 6;
    let ((mut a, mut at_a), (mut b, mut at_b)) = (above, below);
    let mut repeated = 0_i32;
    for step in 0..80 {
        if at_b == 0.0 {
            return b;
        }
        let chord = b - at_b * (a - b) / (at_a - at_b);
        let inside = chord > a.min(b) && chord < a.max(b);
        let next = if step < HALVINGS || !inside { 0.5 * (a + b) } else { chord };
        if next == a || next == b {
            break;
        }
        let value = excess(next);
        if value.abs() <= 1e-14 * scale {
            return next;
        }
        // The end kept twice running has its value halved, or the chord would keep landing
        // on the same side of the root.
        if value > 0.0 {
            (a, at_a) = (next, value);
            if repeated > 0 {
                at_b *= 0.5;
            }
            repeated = 1;
        } else {
            (b, at_b) = (next, value);
            if repeated < 0 {
                at_a *= 0.5;
            }
            repeated = -1;
        }
    }
    if at_a.abs() < at_b.abs() { a } else { b }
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

    /// Each solution arrives on time, and its period puts the count of revolutions where
    /// it was asked for.
    #[test]
    fn a_transfer_of_several_revolutions_arrives_on_time() {
        let (from, to) = (DVec3::new(7.0e6, 1.0e6, 2.0e5), DVec3::new(-2.0e7, 3.0e7, 4.0e6));
        let time = 400_000.0;
        let mut found = Vec::new();
        for way in [Way::Short, Way::Long] {
            for revolutions in 1..=3 {
                for branch in [Branch::Low, Branch::High] {
                    let name = format!("{way:?} {revolutions} {branch:?}");
                    let (v1, v2) = solve_revolutions(MU, from, to, time, way, revolutions, branch)
                        .unwrap_or_else(|| panic!("{name}"));
                    let (arrived, arriving) = coast(from, v1, time);
                    assert!((arrived - to).length() < to.length() * 1e-7,
                        "{name}: missed by {} m", (arrived - to).length());
                    assert!((arriving - v2).length() < v2.length() * 1e-7,
                        "{name}: arrival velocity off by {} m/s", (arriving - v2).length());
                    let a = state::from_state(MU, from, v1).unwrap().semi_major_axis;
                    let periods = time / (std::f64::consts::TAU * (a * a * a / MU).sqrt());
                    assert!(periods > revolutions as f64 && periods < revolutions as f64 + 1.0,
                        "{name}: {periods} periods");
                    found.push(v1);
                }
            }
        }
        for (i, a) in found.iter().enumerate() {
            for b in &found[i + 1..] {
                assert!((*a - *b).length() > 1.0, "two solutions are the same orbit");
            }
        }
    }

    #[test]
    fn too_short_a_time_has_no_transfer_of_several_revolutions() {
        let (from, to) = (DVec3::new(7.0e6, 1.0e6, 2.0e5), DVec3::new(-2.0e7, 3.0e7, 4.0e6));
        // One revolution of the smallest ellipse through both points takes about 8 hours.
        assert_eq!(most_revolutions(MU, from, to, 20_000.0), 0);
        for branch in [Branch::Low, Branch::High] {
            assert!(solve_revolutions(MU, from, to, 20_000.0, Way::Short, 1, branch).is_none());
            assert!(solve_revolutions(MU, from, to, 400_000.0, Way::Short, 0, branch).is_none());
            assert!(solve_revolutions(MU, from, to, 400_000.0, Way::Short, 40, branch).is_none());
        }
        // Between the bound and the real minimum for one revolution, which is about 12 hours.
        let bound = (1..).map(|k| k as f64 * 1_000.0).find(|&t| most_revolutions(MU, from, to, t) == 1).unwrap();
        assert!(solve_revolutions(MU, from, to, bound, Way::Short, 1, Branch::Low).is_none());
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
