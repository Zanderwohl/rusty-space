//! Orbit lines of bodies drawn about something other than their primary.
//!
//! About its primary a closed orbit is one curve, baked once in perifocal space. About
//! another body, or in the ecliptic frame, each cycle is a different curve, so the line is
//! the cycle the clock is in and is baked again when the clock enters the next one.

use bevy::math::DVec3;
use em_foundations::time::Instant;
use em_sim::id::BodyIndex;
use em_sim::propagate;
use em_sim::system::System;

use crate::gui::planetarium::FocusedBodyState;
use crate::gui::settings::{PositionReference, Settings};

/// What a body's orbit line is measured from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineFrame {
    /// The body's primary.
    #[default]
    Own,
    Body(BodyIndex),
    Ecliptic,
}

/// The frame the settings give the line of `body`, which orbits `primary`. A primary that
/// orbits nothing has no other body to offer, and the line stays about it.
pub fn line_frame(
    system: &System,
    settings: &Settings,
    focused: &FocusedBodyState,
    body: BodyIndex,
    primary: BodyIndex,
) -> LineFrame {
    match settings.frames.position(focused.is_selected(&system.info(body).id)) {
        PositionReference::Primary => LineFrame::Own,
        PositionReference::Parent => system.parent(primary).map_or(LineFrame::Own, LineFrame::Body),
        PositionReference::Ecliptic => LineFrame::Ecliptic,
    }
}

/// Which cycle of a path that repeats every `size` seconds from `start` holds `now`.
/// Seconds since J2000.
pub fn cycle(now: f64, start: f64, size: f64) -> i64 {
    if size > 0.0 { ((now - start) / size).floor() as i64 } else { 0 }
}

/// Real seconds between two bakes that differ only in the cycle. At a high time warp the
/// clock enters a new cycle of a short orbit every frame.
pub const CYCLE_REBAKE_SECONDS: f64 = 0.1;

/// One cycle of `body`'s path in `frame`, at the instants `offsets` seconds after
/// `cycle_start` (seconds since J2000). Returns positions in meters from an origin, and
/// that origin when it is a fixed place in the ecliptic frame and not the frame's body.
/// `None` when a body has no state at one of the instants.
///
/// The positions are propagated, not taken from the orbit's cached samples: those are
/// about the primary at the orbit's epoch and miss the precession since.
pub fn cycle_points(
    system: &System,
    body: BodyIndex,
    frame: LineFrame,
    offsets: impl Iterator<Item = f64>,
    cycle_start: f64,
) -> Option<(Vec<DVec3>, Option<DVec3>)> {
    let mut points = Vec::new();
    for offset in offsets {
        let time = Instant::from_seconds_since_j2000(cycle_start + offset);
        let at = propagate::state_at(system, body, time)?.0;
        let frame_at = match frame {
            LineFrame::Body(about) => propagate::state_at(system, about, time)?.0,
            LineFrame::Own => propagate::state_at(system, system.parent(body)?, time)?.0,
            LineFrame::Ecliptic => DVec3::ZERO,
        };
        points.push(at - frame_at);
    }
    if frame != LineFrame::Ecliptic {
        return Some((points, None));
    }
    // Measured from the first point so the mesh keeps its precision far from the origin.
    let anchor = points.first().copied()?;
    for point in &mut points {
        *point -= anchor;
    }
    Some((points, Some(anchor)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use em_sim::presets::soi_test;

    /// About the planet's own primary, a moon's line has to pass through where the moon is.
    #[test]
    fn a_moons_cycle_about_the_star_passes_through_the_moon() {
        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        let now = Instant::from_seconds_since_j2000(86_400.0 * 3.0);
        propagate::evaluate_at(&mut system, now);
        let luna = system.by_name("Luna").unwrap();
        let earth = system.parent(luna).unwrap();
        let sun = system.parent(earth).unwrap();
        let at = [86_400.0 * 3.0].into_iter();
        let (about_sun, fixed) = cycle_points(&system, luna, LineFrame::Body(sun), at.clone(), 0.0).unwrap();
        assert!(fixed.is_none());
        assert!((system.position(sun) + about_sun[0] - system.position(luna)).length() < 1.0);

        let (ecliptic, fixed) = cycle_points(&system, luna, LineFrame::Ecliptic, at.clone(), 0.0).unwrap();
        assert!((fixed.unwrap() + ecliptic[0] - system.position(luna)).length() < 1.0);

        let (about_earth, _) = cycle_points(&system, luna, LineFrame::Own, at, 0.0).unwrap();
        assert!((system.position(earth) + about_earth[0] - system.position(luna)).length() < 1.0);

        assert_eq!(cycle(250.0, 0.0, 100.0), 2);
        assert_eq!(cycle(-50.0, 0.0, 100.0), -1);
    }
}
