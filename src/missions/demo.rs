//! Missions to look at until there is an editor to author them with: a lunar orbiter
//! planned with the transfer search, and a tug that burns and releases a probe.

use em_foundations::time::{Instant, TimeDelta};
use em_mission::plan;
use em_mission::{
    AuthorId, BurnFrame, CraftId, Event, EventId, EventKind, MissionLog, Motion, Options,
    OrbitElements, compile,
};
use em_sim::crossing::{BodyPath, Traveler};
use em_sim::system::System;
use bevy::math::DVec3;

/// How far from Luna's center the transfer is aimed, meters. Aimed at the center the craft
/// would hit the surface; Luna's pull brings the closest approach in to about 3400 km.
const LUNA_MISS_DISTANCE: f64 = 8.0e6;

/// A moon's path pushed outward from its primary, so a transfer aimed at it passes the
/// moon's far side instead of hitting it. A craft near the top of a transfer ellipse closes
/// on the moon along the moon's own track, so outward is across the approach.
struct Beyond<'a> {
    moon: BodyPath<'a>,
    primary: BodyPath<'a>,
    distance: f64,
}

impl Traveler for Beyond<'_> {
    fn state_at(&self, time: Instant) -> Option<(DVec3, DVec3)> {
        let (position, velocity) = self.moon.state_at(time)?;
        let (primary, _) = self.primary.state_at(time)?;
        Some((position + (position - primary).normalize_or_zero() * self.distance, velocity))
    }
}

pub fn log(system: &System, start: Instant) -> Option<MissionLog> {
    let earth = system.by_name("Earth")?;
    let luna = system.by_name("Luna")?;
    let earth_name = system.name(earth).to_string();
    let author = AuthorId::new();
    let event = |craft, time, kind| Event { id: EventId::new(), author, craft, time, kind };
    let options = Options::default();
    let mut log = MissionLog::new();

    let orbiter = CraftId::new();
    log.insert(event(orbiter, start, EventKind::Deploy {
        name: "Selene".into(),
        mass_kg: 20_000.0,
        primary: earth_name.clone(),
        orbit: OrbitElements::circular(6.671e6, 0.0),
    }));

    let parked = compile(system, &log, &options);
    let target = Beyond {
        moon: BodyPath::new(system, luna),
        primary: BodyPath::new(system, earth),
        distance: LUNA_MISS_DISTANCE,
    };
    let transfer = plan::cheapest(
        system,
        parked.tracks.get(&orbiter)?,
        &target,
        (start + TimeDelta::from_seconds(600.0), start + TimeDelta::from_seconds(6_000.0)),
        (TimeDelta::from_days(2.5), TimeDelta::from_days(5.0)),
        24,
    )?;
    log.insert(event(orbiter, transfer.depart, transfer.departure_impulse()));

    // Circularize at closest approach, if the flight has one above the surface.
    let flown = compile(system, &log, &options);
    let capture = flown.tracks.get(&orbiter).and_then(|track| {
        let leg = track.legs.iter().find(|leg| leg.primary == system.id(luna))?;
        let Motion::Coast { arc, mu } = &leg.motion else { return None };
        let periapsis = arc.time_at_periapsis_passage(*mu);
        if periapsis <= leg.start || leg.end.is_some_and(|end| periapsis >= end) {
            return None;
        }
        let (position, velocity) = leg.local_state_at(periapsis)?;
        let circular = (mu / position.length()).sqrt();
        Some((periapsis, circular - velocity.length()))
    });
    if let Some((time, prograde)) = capture {
        log.insert(event(orbiter, time, EventKind::Impulse {
            delta_v: DVec3::X * prograde,
            frame: BurnFrame::Orbital,
            exhaust_velocity_m_s: None,
        }));
    }

    let tug = CraftId::new();
    log.insert(event(tug, start, EventKind::Deploy {
        name: "Tug".into(),
        mass_kg: 8_000.0,
        primary: earth_name,
        orbit: OrbitElements::circular(7.0e6, 51.6),
    }));
    log.insert(event(tug, start + TimeDelta::from_seconds(1_200.0), EventKind::Burn {
        direction: DVec3::X,
        frame: BurnFrame::Orbital,
        thrust_n: 20_000.0,
        exhaust_velocity_m_s: 3_200.0,
        duration: TimeDelta::from_seconds(600.0),
    }));
    log.insert(event(tug, start + TimeDelta::from_seconds(3.0 * 3_600.0), EventKind::Separate {
        child: CraftId::new(),
        name: "Probe".into(),
        mass_kg: 500.0,
        delta_v: DVec3::X * 400.0,
        frame: BurnFrame::Orbital,
    }));

    Some(log)
}

#[cfg(test)]
mod tests {
    use super::*;
    use em_mission::KeyframeKind;
    use em_sim::presets::soi_test;
    use em_sim::propagate;

    #[test]
    fn the_orbiter_is_captured_and_the_tug_releases_its_probe() {
        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        propagate::evaluate_at(&mut system, Instant::J2000);
        let log = log(&system, Instant::J2000).expect("Earth and Luna are present");
        let compiled = compile(&system, &log, &Options::default());
        assert!(compiled.issues.is_empty(), "{:?}", compiled.issues);
        assert_eq!(compiled.tracks.len(), 3);

        let luna = system.id(system.by_name("Luna").unwrap());
        let orbiter = compiled.tracks.values().find(|t| t.name == "Selene").unwrap();
        let kinds: Vec<_> = orbiter.keyframes.iter().map(|k| k.kind).collect();
        assert_eq!(kinds, [
            KeyframeKind::Deploy,
            KeyframeKind::Impulse,
            KeyframeKind::SoiEnter(luna),
            KeyframeKind::Impulse,
        ]);
        let last = orbiter.legs.last().unwrap();
        assert_eq!(last.primary, luna);
        assert!(last.end.is_none() && last.period().is_some(), "not in a closed orbit about Luna");
    }
}
