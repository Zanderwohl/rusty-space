//! Transfers between bodies that orbit the same parent, flown through the compiler.

use em_foundations::time::Instant;
use em_mission::{
    AuthorId, BurnFrame, CraftId, Event, EventId, EventKind, MissionLog, Options, OrbitElements, compile, planetary,
};
use em_sim::presets::solar_system;
use em_sim::propagate;
use em_sim::system::System;

const SHIP: CraftId = CraftId::from_u128(10);

fn system() -> System {
    let mut system = System::from_contents(&solar_system()).expect("the solar system builds");
    propagate::evaluate_at(&mut system, Instant::J2000);
    system
}

fn event(id: u128, time: Instant, kind: EventKind) -> Event {
    Event { id: EventId::from_u128(id), author: AuthorId::from_u128(1), craft: SHIP, time, kind }
}

fn parked() -> MissionLog {
    let mut log = MissionLog::new();
    log.insert(event(1, Instant::J2000, EventKind::Deploy {
        name: "Ship".into(),
        mass_kg: 1000.0,
        propulsion: None,
        primary: "Earth".into(),
        orbit: OrbitElements::circular(6.771e6, 0.0),
    }));
    log
}

/// The cheapest cell of a coarse grid over the window.
fn cheapest(system: &System, track: &em_mission::Track, target: em_sim::id::BodyIndex) -> (Instant, Instant, f64) {
    let window = planetary::window(system, track, target, Instant::J2000).expect("Mars has a window");
    let mut best: Option<(Instant, Instant, f64)> = None;
    for i in 0..48 {
        for j in 0..16 {
            let depart = window.departures.0 + (window.departures.1 - window.departures.0) * (f64::from(i) / 47.0);
            let flight = window.flights.0 + (window.flights.1 - window.flights.0) * (f64::from(j) / 15.0);
            let Some(cost) = planetary::cost(system, track, target, depart, depart + flight) else { continue };
            if best.is_none_or(|best| cost < best.2) {
                best = Some((depart, depart + flight, cost));
            }
        }
    }
    best.expect("some transfer exists")
}

#[test]
fn a_transfer_from_earth_orbit_reaches_mars() {
    let system = system();
    let options = Options::default();
    let mut log = parked();
    let mars = system.by_name("Mars").unwrap();
    let luna = system.by_name("Luna").unwrap();
    let parked = compile(&system, &log, &options);
    let track = &parked.tracks[&SHIP];
    assert!(planetary::reaches(&system, track, mars, Instant::J2000));
    assert!(!planetary::reaches(&system, track, luna, Instant::J2000));

    let (depart, arrive, cost) = cheapest(&system, track, mars);
    // Leaving low Earth orbit for Mars takes about 3.6 km/s, and arriving about 2.5 km/s.
    assert!((5_000.0..8_500.0).contains(&cost), "{cost} m/s");
    let found = planetary::transfer(&system, track, mars, depart, arrive, None).expect("the transfer solves");
    let period = track.legs[0].period().unwrap();
    assert!(found.depart >= depart && found.depart < depart + period);
    assert!((3_000.0..5_000.0).contains(&found.delta_v.length()), "{} m/s", found.delta_v.length());

    // The same burn from a search that starts half a revolution earlier.
    let again = planetary::transfer(&system, track, mars, found.depart - period * 0.5, arrive, None).unwrap();
    assert!((again.depart - found.depart).to_seconds().abs() < 1e-5, "{:?} {:?}", again.depart, found.depart);
    assert!((again.delta_v - found.delta_v).length() < 1e-6, "{}", (again.delta_v - found.delta_v).length());

    log.insert(event(2, found.depart, EventKind::Impulse {
        delta_v: found.delta_v,
        frame: BurnFrame::Inertial,
        exhaust_velocity_m_s: None,
        flown: em_mission::Flown::Instant,
        goal: None,
        name: None,
    }));
    let flown = compile(&system, &log, &options);
    assert!(flown.issues.is_empty(), "{:?}", flown.issues);
    let track = &flown.tracks[&SHIP];
    let primaries: Vec<&str> =
        track.legs.iter().filter_map(|leg| Some(system.name(system.index_of(leg.primary)?))).collect();
    let at_mars = track.legs.iter().find(|leg| system.index_of(leg.primary) == Some(mars));
    let at_mars = at_mars.unwrap_or_else(|| panic!("the craft never enters Mars' sphere: {primaries:?}"));
    let em_mission::Motion::Coast { arc, .. } = &at_mars.motion else { panic!("the Mars leg is a coast") };
    // Aimed at the center. The plan and the compiler agree on the edge of Earth's sphere,
    // so the miss is far inside the planet.
    assert!(arc.periapsis() < 1.0e5, "{} m", arc.periapsis());
    // Within three days of the arrival planned, out of a flight of months: the sphere is
    // entered before its center would be reached.
    assert!((at_mars.start - arrive).to_seconds().abs() < 3.0 * 86_400.0, "{:?} {arrive:?}", at_mars.start);
}

/// A saved transfer to Mars is found again as it is, and follows a change to the orbit it
/// leaves from, keeping its arrival.
#[test]
fn a_planetary_transfer_is_planned_again_from_its_settings() {
    use em_mission::Goal;
    use em_mission::replan;

    let system = system();
    let options = Options::default();
    let mut log = parked();
    let raise = |delta_v: f64| {
        event(2, Instant::J2000 + em_foundations::time::TimeDelta::from_seconds(60.0), EventKind::Impulse {
            delta_v: glam::DVec3::X * delta_v,
            frame: BurnFrame::Orbital,
            exhaust_velocity_m_s: None,
            flown: em_mission::Flown::Instant,
            goal: None,
            name: None,
        })
    };
    log.insert(raise(5.0));
    let mars = system.by_name("Mars").unwrap();
    let parked = compile(&system, &log, &options);
    let (depart, arrive, _) = cheapest(&system, &parked.tracks[&SHIP], mars);
    let found = planetary::transfer(&system, &parked.tracks[&SHIP], mars, depart, arrive, None).unwrap();
    log.insert(event(3, found.depart, EventKind::Impulse {
        delta_v: found.delta_v,
        frame: BurnFrame::Inertial,
        exhaust_velocity_m_s: None,
        flown: em_mission::Flown::Instant,
        goal: Some(Goal::Transfer { target: "Mars".into(), flight_seconds: Some((arrive - found.depart).to_seconds()), pass: None }),
        name: None,
    }));
    assert!(replan::replan(&system, &mut log, &options, SHIP).is_empty());

    log.overwrite(raise(40.0));
    let rewritten = replan::replan(&system, &mut log, &options, SHIP);
    assert_eq!(rewritten.len(), 1);
    let EventKind::Impulse { goal: Some(Goal::Transfer { flight_seconds: Some(flight), .. }), .. } = &rewritten[0].kind
    else {
        panic!("the transfer keeps a flight time")
    };
    let arrives = rewritten[0].time + em_foundations::time::TimeDelta::from_seconds(*flight);
    assert!(rewritten[0].time != found.depart && (arrives - arrive).to_seconds().abs() < 1e-6, "{arrives:?} {arrive:?}");
    assert!(replan::replan(&system, &mut log, &options, SHIP).is_empty());
    let flown = compile(&system, &log, &options);
    let track = &flown.tracks[&SHIP];
    assert!(track.legs.iter().any(|leg| system.index_of(leg.primary) == Some(mars)), "the craft still reaches Mars");
}

#[test]
fn the_cheapest_cells_of_a_grid_are_its_separate_floors() {
    // Five columns of four rows: a floor at (1, 1), a deeper one at (3, 2) that is flat
    // into the edge, and the cheapest cell of all on the edge at (0, 3).
    let mut costs = [
        Some(5.0), Some(5.0), Some(5.0), Some(0.5),
        Some(5.0), Some(2.0), Some(4.0), Some(6.0),
        Some(7.0), Some(6.0), Some(5.0), Some(9.0),
        Some(8.0), Some(3.0), Some(1.0), Some(1.0),
        Some(9.0), Some(9.0), Some(9.0), Some(9.0),
    ];
    assert_eq!(planetary::minima(&costs, 4, 4), vec![(3, 2), (1, 1)]);
    assert_eq!(planetary::minima(&costs, 4, 1), vec![(3, 2)]);
    // Beside a cell with no transfer, the cost may be lower still where there is none.
    costs[2 * 4 + 3] = None;
    assert_eq!(planetary::minima(&costs, 4, 4), vec![(1, 1)]);
    assert!(planetary::minima(&[], 4, 4).is_empty());
}

/// A transfer aimed beside Mars flies by within a kilometer of the altitude asked for and
/// leaves within a meter a second of the velocity planned: slower about the Sun than it
/// arrived when it passed ahead of Mars, faster when it passed behind.
#[test]
fn a_pass_beside_mars_has_the_periapsis_and_exit_velocity_planned() {
    use em_mission::{Motion, Pass, PassSide};

    let system = system();
    let options = Options::default();
    let mars = system.by_name("Mars").unwrap();
    let sol = system.by_name("Sol").unwrap();
    let parked_log = parked();
    let parked = compile(&system, &parked_log, &options);
    let (depart, arrive, _) = cheapest(&system, &parked.tracks[&SHIP], mars);
    let mut exits = Vec::new();
    for side in [PassSide::Before, PassSide::After] {
        let pass = Pass { side, altitude_m: 500.0e3 };
        let (found, flyby) = planetary::fly(&system, &parked.tracks[&SHIP], mars, depart, arrive, Some(pass)).unwrap();
        let flyby = flyby.unwrap();
        let mut log = parked_log.clone();
        log.insert(event(2, found.depart, EventKind::Impulse {
            delta_v: found.delta_v,
            frame: BurnFrame::Inertial,
            exhaust_velocity_m_s: None,
            flown: em_mission::Flown::Instant,
            goal: Some(em_mission::Goal::Transfer {
                target: "Mars".into(),
                flight_seconds: Some((arrive - found.depart).to_seconds()),
                pass: Some(pass),
            }),
            name: None,
        }));
        assert!(em_mission::replan::replan(&system, &mut log, &options, SHIP).is_empty(), "planned again as it is");
        let flown = compile(&system, &log, &options);
        let track = &flown.tracks[&SHIP];
        let at = track.legs.iter().position(|leg| system.index_of(leg.primary) == Some(mars)).expect("reaches Mars");
        let Motion::Coast { arc, .. } = &track.legs[at].motion else { panic!("the Mars leg is a coast") };
        let after = track.legs.get(at + 1).expect("the craft leaves Mars again");
        let wanted = system.radius(mars) + 500.0e3;
        assert!((arc.periapsis() - wanted).abs() < 1.0e3, "{} km", (arc.periapsis() - wanted) / 1e3);
        assert!((track.legs[at].start - flyby.enter).to_seconds().abs() < 60.0);
        assert!((after.start - flyby.exit).to_seconds().abs() < 60.0);

        assert_eq!(system.index_of(after.primary), Some(sol));
        let (_, velocity) = track.state_at(&system, after.start).unwrap();
        let (_, sun) = propagate::state_at(&system, sol, after.start).unwrap();
        let flown_exit = velocity - sun;
        assert!((flown_exit - flyby.exit_velocity).length() < 1.0);
        exits.push((flyby.arrival_velocity.length(), flyby.exit_velocity.length()));
    }
    let (before, after) = (exits[0], exits[1]);
    assert!(before.1 < before.0 && after.1 > after.0, "{before:?} {after:?}");
}

/// From a cell of a coarse grid, the refined transfer is cheaper than the cell and than
/// transfers an hour to either side of it in departure and in flight time.
#[test]
fn a_grid_cell_is_refined_to_a_cheaper_transfer_between_cells() {
    use em_foundations::time::TimeDelta;

    let system = system();
    let parked = compile(&system, &parked(), &Options::default());
    let track = &parked.tracks[&SHIP];
    let mars = system.by_name("Mars").unwrap();
    let window = planetary::window(&system, track, mars, Instant::J2000).unwrap();
    let (depart, arrive, cell) = cheapest(&system, track, mars);
    let spacing = ((window.departures.1 - window.departures.0) * (1.0 / 47.0), (window.flights.1 - window.flights.0) * (1.0 / 15.0));
    let (depart, arrive) = planetary::refine(&system, track, mars, depart, arrive, spacing, Instant::J2000);
    let cost = |depart: Instant, arrive: Instant| planetary::cost(&system, track, mars, depart, arrive).unwrap();
    let refined = cost(depart, arrive);
    assert!(refined < cell - 10.0, "{refined} m/s from {cell}");
    let hour = TimeDelta::from_seconds(3_600.0);
    for (earlier, longer) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0)] {
        let beside = cost(depart + hour * earlier, arrive + hour * (earlier + longer));
        assert!(refined <= beside + 1e-3, "{refined} m/s, {beside} beside it");
    }
}

/// One moon of Jupiter to another: the same solver, with the moon as the primary and
/// Jupiter as the parent.
#[test]
fn a_transfer_from_ganymede_orbit_reaches_callisto() {
    use em_mission::{Motion, Pass, PassSide};

    let system = system();
    let options = Options::default();
    let mut log = MissionLog::new();
    log.insert(event(1, Instant::J2000, EventKind::Deploy {
        name: "Ship".into(),
        mass_kg: 1000.0,
        propulsion: None,
        primary: "Ganymede".into(),
        orbit: OrbitElements::circular(3.0e6, 0.0),
    }));
    let callisto = system.by_name("Callisto").unwrap();
    let parked = compile(&system, &log, &options);
    assert!(parked.issues.is_empty(), "{:?}", parked.issues);
    let track = &parked.tracks[&SHIP];
    assert!(planetary::reaches(&system, track, callisto, Instant::J2000));
    let (depart, arrive, _) = cheapest(&system, track, callisto);
    let window = planetary::window(&system, track, callisto, Instant::J2000).unwrap();
    let spacing = ((window.departures.1 - window.departures.0) * (1.0 / 47.0), (window.flights.1 - window.flights.0) * (1.0 / 15.0));
    let (depart, arrive) = planetary::refine(&system, track, callisto, depart, arrive, spacing, Instant::J2000);
    let pass = Pass { side: PassSide::After, altitude_m: 200.0e3 };
    let (found, flyby) = planetary::fly(&system, track, callisto, depart, arrive, Some(pass)).expect("the transfer solves");
    let flyby = flyby.unwrap();
    log.insert(event(2, found.depart, EventKind::Impulse {
        delta_v: found.delta_v,
        frame: BurnFrame::Inertial,
        exhaust_velocity_m_s: None,
        flown: em_mission::Flown::Instant,
        goal: None,
        name: None,
    }));
    let flown = compile(&system, &log, &options);
    let track = &flown.tracks[&SHIP];
    let primaries: Vec<&str> =
        track.legs.iter().filter_map(|leg| Some(system.name(system.index_of(leg.primary)?))).collect();
    let at = track.legs.iter().find(|leg| system.index_of(leg.primary) == Some(callisto));
    let at = at.unwrap_or_else(|| panic!("the craft never enters Callisto's sphere: {primaries:?}"));
    let Motion::Coast { arc, .. } = &at.motion else { panic!("the Callisto leg is a coast") };
    let wanted = system.radius(callisto) + 200.0e3;
    assert!((arc.periapsis() - wanted).abs() < 1.0e3, "{} km", (arc.periapsis() - wanted) / 1e3);
    assert!((at.start - flyby.enter).to_seconds().abs() < 60.0);
}

/// A craft about Ganymede leaves for an orbit about Jupiter that rises to Callisto's
/// distance: a return whose altitude is above the moon.
#[test]
fn a_return_from_ganymede_rises_to_the_apoapsis_asked_for() {
    use em_mission::Motion;
    use em_mission::replan::{self, Base};
    use em_sim::flight::maneuver::Apsis;

    let system = system();
    let options = Options::default();
    let jupiter = system.by_name("Jupiter").unwrap();
    let mut log = MissionLog::new();
    log.insert(event(1, Instant::J2000, EventKind::Deploy {
        name: "Ship".into(),
        mass_kg: 1000.0,
        propulsion: None,
        primary: "Ganymede".into(),
        orbit: OrbitElements::circular(3.0e6, 0.0),
    }));
    let parked = compile(&system, &log, &options);
    let base = Base { track: &parked.tracks[&SHIP], from: Instant::J2000, at_time: Instant::J2000 };
    let altitude_m = 1.8e9;
    let found = replan::return_from(&system, &base, altitude_m).expect("a craft about Ganymede can leave upward");
    assert!(found.apsis == Apsis::Apoapsis);
    log.insert(event(2, found.time, EventKind::Impulse {
        delta_v: found.delta_v,
        frame: BurnFrame::Orbital,
        exhaust_velocity_m_s: None,
        flown: em_mission::Flown::Instant,
        goal: Some(em_mission::Goal::Return { altitude_m }),
        name: None,
    }));
    assert!(replan::replan(&system, &mut log, &options, SHIP).is_empty());
    let flown = compile(&system, &log, &options);
    let track = &flown.tracks[&SHIP];
    let out = track.legs.iter().find(|leg| system.index_of(leg.primary) == Some(jupiter)).expect("the craft leaves");
    let Motion::Coast { arc, .. } = &out.motion else { panic!("the Jupiter leg is a coast") };
    let wanted = system.radius(jupiter) + altitude_m;
    let reached = arc.apoapsis().expect("a closed orbit");
    assert!((reached - wanted).abs() < 1.0e3, "{} km off", (reached - wanted) / 1e3);
}

/// A craft that arrives at Mars on a hyperbola is captured by a burn at its periapsis,
/// into a circle or into an orbit with the apoapsis asked for.
#[test]
fn a_capture_at_the_arrival_periapsis_leaves_the_craft_in_orbit() {
    use em_mission::replan::{self, Base};
    use em_mission::{Goal, Motion, Pass, PassSide};

    let system = system();
    let options = Options::default();
    let mars = system.by_name("Mars").unwrap();
    let mut log = parked();
    let parked = compile(&system, &log, &options);
    let (depart, arrive, _) = cheapest(&system, &parked.tracks[&SHIP], mars);
    let pass = Pass { side: PassSide::Before, altitude_m: 400.0e3 };
    let found = planetary::transfer(&system, &parked.tracks[&SHIP], mars, depart, arrive, Some(pass)).unwrap();
    log.insert(event(2, found.depart, EventKind::Impulse {
        delta_v: found.delta_v,
        frame: BurnFrame::Inertial,
        exhaust_velocity_m_s: None,
        flown: em_mission::Flown::Instant,
        goal: None,
        name: None,
    }));
    let periapsis = system.radius(mars) + 400.0e3;
    for apoapsis_altitude_m in [None, Some(20_000.0e3)] {
        let mut log = log.clone();
        let goal = Goal::Capture { apoapsis_altitude_m };
        let flyby = compile(&system, &log, &options);
        // As the Draft plans it: from the parking orbit, months before the arrival.
        let base = Base { track: &flyby.tracks[&SHIP], from: Instant::J2000, at_time: Instant::J2000 };
        let planned = replan::impulse(&system, &base, &goal, None).expect("the arrival has a periapsis");
        assert!((planned.time - arrive).to_seconds().abs() < 60.0, "{:?} {arrive:?}", planned.time);
        log.insert(event(3, planned.time, EventKind::Impulse {
            delta_v: planned.delta_v,
            frame: planned.frame,
            exhaust_velocity_m_s: None,
            flown: em_mission::Flown::Instant,
            goal: Some(goal),
            name: None,
        }));
        assert!(replan::replan(&system, &mut log, &options, SHIP).is_empty());
        let captured = compile(&system, &log, &options);
        let last = captured.tracks[&SHIP].legs.last().unwrap();
        assert_eq!(system.index_of(last.primary), Some(mars));
        let Motion::Coast { arc, .. } = &last.motion else { panic!("the last leg is a coast") };
        let wanted = apoapsis_altitude_m.map_or(periapsis, |altitude| system.radius(mars) + altitude);
        assert!((arc.periapsis() - periapsis).abs() < 2.0e3, "{} km off", (arc.periapsis() - periapsis) / 1e3);
        assert!((arc.apoapsis().expect("a closed orbit") - wanted).abs() < 2.0e3);
    }
    // A craft that arrives nowhere has no capture.
    let base = Base { track: &parked.tracks[&SHIP], from: Instant::J2000, at_time: Instant::J2000 };
    assert!(replan::impulse(&system, &base, &Goal::Capture { apoapsis_altitude_m: None }, None).is_none());
}
