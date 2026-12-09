//! Whole missions, compiled against the bundled Sol-Earth-Luna test system.

use em_foundations::time::{Instant, TimeDelta};
use em_mission::plan;
use em_mission::{
    AuthorId, BurnFrame, CraftId, Event, EventId, EventKind, KeyframeKind, MissionLog, Motion,
    Options, OrbitElements, Reason, TrackPath, compile,
};
use em_sim::crossing::BodyPath;
use em_sim::presets::soi_test;
use em_sim::propagate;
use em_sim::system::System;
use glam::DVec3;

const LEO_RADIUS: f64 = 6.771e6;
const AUTHOR: AuthorId = AuthorId::from_u128(1);
const SHIP: CraftId = CraftId::from_u128(10);
const PROBE: CraftId = CraftId::from_u128(11);

fn system() -> System {
    let mut system = System::from_contents(&soi_test()).expect("the test system builds");
    propagate::evaluate_at(&mut system, Instant::J2000);
    system
}

fn earth_mu(system: &System) -> f64 {
    system.gravitational_constant() * system.mass(system.by_name("Earth").unwrap())
}

fn seconds(s: f64) -> Instant {
    Instant::J2000 + TimeDelta::from_seconds(s)
}

fn event(id: u128, craft: CraftId, time: Instant, kind: EventKind) -> Event {
    Event { id: EventId::from_u128(id), author: AUTHOR, craft, time, kind }
}

fn deploy(id: u128, craft: CraftId, time: Instant, mass_kg: f64, radius: f64) -> Event {
    event(id, craft, time, EventKind::Deploy {
        name: "Ship".into(),
        mass_kg,
        propulsion: None,
        primary: "Earth".into(),
        orbit: OrbitElements::circular(radius, 0.0),
    })
}

fn prograde(id: u128, craft: CraftId, time: Instant, delta_v: f64) -> Event {
    event(id, craft, time, EventKind::Impulse {
        delta_v: DVec3::X * delta_v,
        frame: BurnFrame::Orbital,
        exhaust_velocity_m_s: None,
        flown: em_mission::Flown::Instant,
        goal: None,
    name: None,
    })
}

fn log_of(events: impl IntoIterator<Item = Event>) -> MissionLog {
    let mut log = MissionLog::new();
    for event in events {
        assert!(log.insert(event));
    }
    log
}

fn kinds(track: &em_mission::Track) -> Vec<KeyframeKind> {
    track.keyframes.iter().map(|k| k.kind).collect()
}

#[test]
fn ids_are_unique_and_sort_by_creation() {
    let first = EventId::new();
    std::thread::sleep(std::time::Duration::from_millis(3));
    let second = EventId::new();
    assert!(first < second);
    assert_ne!(CraftId::new(), CraftId::new());
}

#[test]
fn a_deployed_craft_exists_from_its_event_onward() {
    let system = system();
    let log = log_of([deploy(1, SHIP, seconds(100.0), 1000.0, LEO_RADIUS)]);
    let compiled = compile(&system, &log, &Options::default());
    assert!(compiled.issues.is_empty(), "{:?}", compiled.issues);

    let track = &compiled.tracks[&SHIP];
    assert!(track.local_state_at(seconds(99.0)).is_none());
    for at in [100.0, 3_000.0, 5.0e6] {
        let (position, velocity) = track.local_state_at(seconds(at)).unwrap();
        assert!((position.length() - LEO_RADIUS).abs() < 1.0, "radius at {at}");
        let circular = (earth_mu(&system) / LEO_RADIUS).sqrt();
        assert!((velocity.length() - circular).abs() < 1e-3, "speed at {at}");
    }
    assert_eq!(kinds(track), [KeyframeKind::Deploy]);
}

#[test]
fn a_prograde_impulse_raises_the_orbit_and_keeps_the_old_one_evaluable() {
    let system = system();
    let burn_time = seconds(2_000.0);
    let log = log_of([
        deploy(1, SHIP, seconds(0.0), 1000.0, LEO_RADIUS),
        prograde(2, SHIP, burn_time, 500.0),
    ]);
    let compiled = compile(&system, &log, &Options::default());
    assert!(compiled.issues.is_empty(), "{:?}", compiled.issues);
    let track = &compiled.tracks[&SHIP];
    assert_eq!(kinds(track), [KeyframeKind::Deploy, KeyframeKind::Impulse]);

    let mu = earth_mu(&system);
    let speed = (mu / LEO_RADIUS).sqrt() + 500.0;
    let expected = 1.0 / (2.0 / LEO_RADIUS - speed * speed / mu);
    let Motion::Coast { arc, .. } = &track.legs[1].motion else { panic!("a coast") };
    assert!((arc.semi_major_axis() - expected).abs() < 1.0, "{}", arc.semi_major_axis());

    // Position is continuous across the impulse.
    let before = track.legs[0].local_state_at(burn_time).unwrap().0;
    let after = track.legs[1].local_state_at(burn_time).unwrap().0;
    assert!((before - after).length() < 1e-3, "gap {:?}", before - after);

    // The first leg answers past its end: the path had the burn not happened.
    assert_eq!(track.legs[0].end, Some(burn_time));
    let would_be = track.legs[0].local_state_at(seconds(4_000.0)).unwrap().0;
    assert!((would_be.length() - LEO_RADIUS).abs() < 1.0);
    let actual = track.local_state_at(seconds(4_000.0)).unwrap().0;
    assert!(actual.length() > LEO_RADIUS + 1.0e5);
}

#[test]
fn logs_merge_to_the_same_tracks_in_either_order() {
    let system = system();
    let mine = log_of([
        deploy(1, SHIP, seconds(0.0), 1000.0, LEO_RADIUS),
        prograde(2, SHIP, seconds(1_000.0), 100.0),
    ]);
    let mut theirs = log_of([
        deploy(3, PROBE, seconds(500.0), 50.0, 8.0e6),
        prograde(4, PROBE, seconds(900.0), -20.0),
    ]);
    // They also retract one of my events before having seen it.
    theirs.remove(EventId::from_u128(2));

    let mut a = mine.clone();
    a.merge(&theirs);
    let mut b = theirs.clone();
    b.merge(&mine);
    assert_eq!(a, b);
    assert_eq!(a.len(), 3);
    assert!(a.get(EventId::from_u128(2)).is_none());

    let restored: MissionLog = serde_json::from_str(&serde_json::to_string(&a).unwrap()).unwrap();
    assert_eq!(restored, a);

    let compiled = compile(&system, &a, &Options::default());
    assert!(compiled.issues.is_empty(), "{:?}", compiled.issues);
    assert_eq!(kinds(&compiled.tracks[&SHIP]), [KeyframeKind::Deploy]);
    assert_eq!(kinds(&compiled.tracks[&PROBE]), [KeyframeKind::Deploy, KeyframeKind::Impulse]);
}

/// No rule every copy would agree on can pick between two events under one id, so the id
/// goes, whichever copy meets the conflict first.
#[test]
fn two_events_under_one_id_remove_the_id_everywhere() {
    let base = deploy(1, SHIP, seconds(0.0), 1000.0, LEO_RADIUS);
    let mine = log_of([base.clone(), prograde(2, SHIP, seconds(100.0), 10.0)]);
    let theirs = log_of([base.clone(), prograde(2, SHIP, seconds(100.0), 99.0)]);
    let bystander = log_of([base, prograde(2, SHIP, seconds(100.0), 10.0)]);

    let mut a = mine.clone();
    a.merge(&theirs);
    a.merge(&bystander);
    let mut b = bystander.clone();
    b.merge(&mine);
    b.merge(&theirs);
    let mut c = theirs.clone();
    c.merge(&bystander);
    c.merge(&mine);
    assert_eq!(a, b);
    assert_eq!(b, c);
    assert_eq!(a.len(), 1);
}

/// A fast hyperbola reaches the edge of Earth's sphere long after six of its own time
/// constants. Counting the search in those alone left it about Earth forever.
#[test]
fn a_fast_escape_leaves_earths_sphere_for_solar_orbit() {
    let system = system();
    let (earth, sol) = (system.by_name("Earth").unwrap(), system.by_name("Sol").unwrap());
    let mu = earth_mu(&system);
    let excess: f64 = 5_000.0;
    let delta_v = (2.0 * mu / LEO_RADIUS + excess * excess).sqrt() - (mu / LEO_RADIUS).sqrt();
    let log = log_of([
        deploy(1, SHIP, seconds(0.0), 1000.0, LEO_RADIUS),
        prograde(2, SHIP, seconds(500.0), delta_v),
    ]);
    let compiled = compile(&system, &log, &Options::default());
    assert!(compiled.issues.is_empty(), "{:?}", compiled.issues);
    let track = &compiled.tracks[&SHIP];
    assert_eq!(kinds(track), [
        KeyframeKind::Deploy, KeyframeKind::Impulse, KeyframeKind::SoiExit(system.id(earth)),
    ]);
    assert_eq!(track.legs.last().unwrap().primary, system.id(sol));

    // The same point in space on both sides of the join.
    let join = track.keyframes[2].time;
    let (before, _) = track.legs[1].local_state_at(join).unwrap();
    let earth_at = propagate::position_at(&system, earth, join).unwrap();
    let (after, _) = track.state_at(&system, join).unwrap();
    assert!((earth_at + before - after).length() < 10.0);
}

#[test]
fn a_burn_into_the_ground_ends_the_craft_there() {
    let system = system();
    let earth = system.by_name("Earth").unwrap();
    let start = seconds(100.0);
    let log = log_of([
        deploy(1, SHIP, seconds(0.0), 10_000.0, system.radius(earth) + 9_000.0),
        event(2, SHIP, start, EventKind::Burn {
            direction: -DVec3::Z,
            frame: BurnFrame::Orbital,
            thrust_n: 1.0e6,
            exhaust_velocity_m_s: 3_000.0,
            duration: TimeDelta::from_seconds(25.0),
        }),
    ]);
    let compiled = compile(&system, &log, &Options::default());
    assert!(compiled.issues.is_empty(), "{:?}", compiled.issues);
    let track = &compiled.tracks[&SHIP];
    assert_eq!(kinds(track), [
        KeyframeKind::Deploy, KeyframeKind::BurnStart, KeyframeKind::Impact(system.id(earth)),
    ]);
    let end = track.end.unwrap();
    assert!(end > start && end < start + TimeDelta::from_seconds(25.0));
    assert!(!track.exists_at(end + TimeDelta::from_seconds(1.0)));
}

/// A month at a tenth of a newton is about 480 revolutions, and is flown.
#[test]
fn a_month_long_burn_is_flown() {
    let system = system();
    let log = log_of([
        deploy(1, SHIP, seconds(0.0), 1_000.0, LEO_RADIUS),
        event(2, SHIP, seconds(100.0), EventKind::Burn {
            direction: DVec3::X,
            frame: BurnFrame::Orbital,
            thrust_n: 0.1,
            exhaust_velocity_m_s: 30_000.0,
            duration: TimeDelta::from_days(30.0),
        }),
    ]);
    let compiled = compile(&system, &log, &Options::default());
    assert!(compiled.issues.is_empty(), "{:?}", compiled.issues);
    let track = &compiled.tracks[&SHIP];
    assert_eq!(kinds(track), [KeyframeKind::Deploy, KeyframeKind::BurnStart, KeyframeKind::BurnEnd]);
    // 0.1 N on a tonne for 30 days is 259 m/s, which lifts a circle at 6771 km by 480 km.
    let Motion::Coast { arc, .. } = &track.legs.last().unwrap().motion else { panic!("a coast") };
    let (low, high) = (arc.periapsis(), arc.apoapsis().unwrap());
    assert!((0.5 * (low + high) - (LEO_RADIUS + 480.0e3)).abs() < 10.0e3, "{low} to {high} m");
    assert!(high - low < 10.0e3, "{low} to {high} m");
}

#[test]
fn an_inertial_impulse_with_an_exhaust_velocity_spends_mass() {
    let system = system();
    let at = seconds(700.0);
    let log = log_of([
        deploy(1, SHIP, seconds(0.0), 1_000.0, LEO_RADIUS),
        event(2, SHIP, at, EventKind::Impulse {
            delta_v: DVec3::new(0.0, 0.0, 300.0),
            frame: BurnFrame::Inertial,
            exhaust_velocity_m_s: Some(3_000.0),
            flown: em_mission::Flown::Instant,
            goal: None,
        name: None,
        }),
    ]);
    let compiled = compile(&system, &log, &Options::default());
    assert!(compiled.issues.is_empty(), "{:?}", compiled.issues);
    let track = &compiled.tracks[&SHIP];
    let change = track.legs[1].local_state_at(at).unwrap().1 - track.legs[0].local_state_at(at).unwrap().1;
    assert!((change - DVec3::new(0.0, 0.0, 300.0)).length() < 1e-6, "{change:?}");
    let expected = 1_000.0 * (-0.1f64).exp();
    assert!((track.mass_at(at).unwrap() - expected).abs() < 1e-9);
}

#[test]
fn a_short_hard_burn_matches_the_rocket_equation() {
    let system = system();
    let start = seconds(1_000.0);
    let (thrust, exhaust, duration, mass) = (1.0e6, 3_000.0, 10.0, 10_000.0);
    let log = log_of([
        deploy(1, SHIP, seconds(0.0), mass, LEO_RADIUS),
        event(2, SHIP, start, EventKind::Burn {
            direction: DVec3::X,
            frame: BurnFrame::Orbital,
            thrust_n: thrust,
            exhaust_velocity_m_s: exhaust,
            duration: TimeDelta::from_seconds(duration),
        }),
    ]);
    let compiled = compile(&system, &log, &Options::default());
    assert!(compiled.issues.is_empty(), "{:?}", compiled.issues);
    let track = &compiled.tracks[&SHIP];
    assert_eq!(kinds(track), [KeyframeKind::Deploy, KeyframeKind::BurnStart, KeyframeKind::BurnEnd]);

    let end = start + TimeDelta::from_seconds(duration);
    let mass_after = mass - thrust / exhaust * duration;
    assert!((track.mass_at(end).unwrap() - mass_after).abs() < 1e-6);
    assert!((track.mass_at(start + TimeDelta::from_seconds(5.0)).unwrap()
        - (mass + mass_after) / 2.0).abs() < 1e-6);

    let delta_v = exhaust * (mass / mass_after).ln();
    let gained = track.legs[2].local_state_at(end).unwrap().1.length()
        - track.legs[0].local_state_at(start).unwrap().1.length();
    assert!((gained - delta_v).abs() < delta_v * 0.01, "gained {gained}, expected {delta_v}");

    // Legs meet at both ends of the burn.
    for (a, b, at) in [(0, 1, start), (1, 2, end)] {
        let gap = track.legs[a].local_state_at(at).unwrap().0 - track.legs[b].local_state_at(at).unwrap().0;
        assert!(gap.length() < 1e-3, "gap {gap:?} at {at:?}");
    }
    // Inside the burn the table interpolates: speed is between its ends.
    let mid = track.local_state_at(start + TimeDelta::from_seconds(5.0)).unwrap().1.length();
    let v0 = track.legs[0].local_state_at(start).unwrap().1.length();
    assert!(mid > v0 + 0.3 * delta_v && mid < v0 + 0.7 * delta_v);
}

#[test]
fn a_burn_cannot_use_more_mass_than_the_craft_has() {
    let system = system();
    let log = log_of([
        deploy(1, SHIP, seconds(0.0), 100.0, LEO_RADIUS),
        event(2, SHIP, seconds(10.0), EventKind::Burn {
            direction: DVec3::X,
            frame: BurnFrame::Orbital,
            thrust_n: 1.0e6,
            exhaust_velocity_m_s: 3_000.0,
            duration: TimeDelta::from_seconds(10.0),
        }),
    ]);
    let compiled = compile(&system, &log, &Options::default());
    assert_eq!(compiled.issues[0].reason, Reason::BurnNotPossible);
    assert_eq!(kinds(&compiled.tracks[&SHIP]), [KeyframeKind::Deploy]);
}

fn separate(id: u128, time: Instant, delta_v: f64) -> Event {
    event(id, SHIP, time, EventKind::Separate {
        child: PROBE,
        name: "Probe".into(),
        mass_kg: 500.0,
        propulsion: None,
        delta_v: DVec3::X * delta_v,
        frame: BurnFrame::Orbital,
    })
}

#[test]
fn separation_conserves_momentum_and_docking_rejoins() {
    let system = system();
    let (split, join) = (seconds(1_000.0), seconds(1_060.0));
    let log = log_of([
        deploy(1, SHIP, seconds(0.0), 2_000.0, LEO_RADIUS),
        separate(2, split, 1.0),
        event(3, PROBE, join, EventKind::Dock { target: SHIP }),
    ]);
    let compiled = compile(&system, &log, &Options::default());
    assert!(compiled.issues.is_empty(), "{:?}", compiled.issues);
    let (ship, probe) = (&compiled.tracks[&SHIP], &compiled.tracks[&PROBE]);

    assert!(!probe.exists_at(seconds(999.0)));
    let before = ship.legs[0].local_state_at(split).unwrap().1;
    let ship_after = ship.legs[1].local_state_at(split).unwrap().1;
    let probe_after = probe.legs[0].local_state_at(split).unwrap().1;
    assert!(((probe_after - ship_after).length() - 1.0).abs() < 1e-9);
    let momentum = 1_500.0 * ship_after + 500.0 * probe_after - 2_000.0 * before;
    assert!(momentum.length() < 1e-3, "{momentum:?}");
    assert_eq!(ship.mass_at(seconds(1_030.0)), Some(1_500.0));

    assert_eq!(kinds(probe), [KeyframeKind::Separated, KeyframeKind::Dock]);
    assert_eq!(probe.end, Some(join));
    assert!(!probe.exists_at(seconds(1_061.0)));
    assert_eq!(kinds(ship), [KeyframeKind::Deploy, KeyframeKind::Separate, KeyframeKind::Docked]);
    assert_eq!(ship.mass_at(seconds(1_061.0)), Some(2_000.0));

    // Docking conserves momentum: the joined craft has what the two had between them.
    let ship_before = ship.legs[1].local_state_at(join).unwrap().1;
    let probe_before = probe.legs[0].local_state_at(join).unwrap().1;
    let joined = ship.legs[2].local_state_at(join).unwrap().1;
    let momentum = 2_000.0 * joined - 1_500.0 * ship_before - 500.0 * probe_before;
    assert!(momentum.length() < 1e-3, "{momentum:?}");
    assert!((joined - ship_before).length() > 0.1, "the host's velocity changed");
}

#[test]
fn docking_out_of_range_is_reported_and_both_craft_carry_on() {
    let system = system();
    let log = log_of([
        deploy(1, SHIP, seconds(0.0), 2_000.0, LEO_RADIUS),
        separate(2, seconds(1_000.0), 20.0),
        event(3, PROBE, seconds(4_000.0), EventKind::Dock { target: SHIP }),
    ]);
    let compiled = compile(&system, &log, &Options::default());
    assert_eq!(compiled.issues.len(), 1);
    assert!(matches!(compiled.issues[0].reason, Reason::DockOutOfRange { .. }));
    assert!(compiled.tracks[&PROBE].exists_at(seconds(5_000.0)));
    assert_eq!(compiled.tracks[&SHIP].mass_at(seconds(5_000.0)), Some(1_500.0));
}

#[test]
fn an_event_inserted_earlier_breaks_the_ones_that_depended_on_it() {
    let system = system();
    let mut log = log_of([
        deploy(1, SHIP, seconds(0.0), 1000.0, LEO_RADIUS),
        prograde(2, SHIP, seconds(2_000.0), 50.0),
    ]);
    assert!(compile(&system, &log, &Options::default()).issues.is_empty());

    log.insert(event(3, SHIP, seconds(1_000.0), EventKind::End));
    let compiled = compile(&system, &log, &Options::default());
    assert_eq!(compiled.issues.len(), 1);
    assert_eq!(compiled.issues[0].event, EventId::from_u128(2));
    assert_eq!(compiled.issues[0].reason, Reason::CraftMissing);
    assert_eq!(kinds(&compiled.tracks[&SHIP]), [KeyframeKind::Deploy, KeyframeKind::End]);
}

#[test]
fn an_orbit_through_the_surface_ends_in_an_impact() {
    let system = system();
    let earth = system.by_name("Earth").unwrap();
    let log = log_of([event(1, SHIP, seconds(0.0), EventKind::Deploy {
        name: "Lawn dart".into(),
        mass_kg: 100.0,
        propulsion: None,
        primary: "Earth".into(),
        orbit: OrbitElements {
            semi_major_axis: 5.0e6,
            eccentricity: 0.5,
            true_anomaly_deg: 180.0,
            ..OrbitElements::circular(0.0, 0.0)
        },
    })]);
    let compiled = compile(&system, &log, &Options::default());
    let track = &compiled.tracks[&SHIP];
    assert_eq!(kinds(track), [KeyframeKind::Deploy, KeyframeKind::Impact(system.id(earth))]);
    let end = track.end.expect("the craft is gone");
    let height = track.local_state_at(end).unwrap().0.length() - system.radius(earth);
    assert!(height.abs() < 100.0, "ended {height} m from the surface");
}

#[test]
fn a_planned_transfer_reaches_lunas_sphere() {
    let system = system();
    let luna = system.by_name("Luna").unwrap();
    let mut log = log_of([deploy(1, SHIP, seconds(0.0), 1000.0, LEO_RADIUS)]);
    let parked = compile(&system, &log, &Options::default());
    let track = &parked.tracks[&SHIP];
    let target = BodyPath::new(&system, luna);

    let depart = seconds(1_500.0);
    let arrive = depart + TimeDelta::from_days(3.0);
    let transfer = plan::transfer(&system, track, depart, &target, arrive).expect("a transfer exists");
    assert!(transfer.departure_delta_v.length() < 20_000.0);

    let best = plan::cheapest(
        &system, track, &target,
        (seconds(0.0), seconds(5_400.0)),
        (TimeDelta::from_days(2.0), TimeDelta::from_days(5.0)),
        (12, 12),
    ).expect("the grid has a transfer");
    assert!(best.departure_delta_v.length() < 4_500.0,
        "best departure costs {} m/s", best.departure_delta_v.length());

    log.insert(event(2, SHIP, best.depart, best.departure_impulse()));
    let compiled = compile(&system, &log, &Options::default());
    assert!(compiled.issues.is_empty(), "{:?}", compiled.issues);
    let track = &compiled.tracks[&SHIP];
    let entry = track.keyframes.iter()
        .find(|k| k.kind == KeyframeKind::SoiEnter(system.id(luna)))
        .unwrap_or_else(|| panic!("never entered Luna's sphere: {:?}", kinds(track)));
    assert!(entry.time > best.depart && entry.time < best.arrive);
    // Aimed at Luna's center, so the flight ends on its surface. Luna's own pull, which the
    // plan leaves out, brings it in a few hours early.
    assert_eq!(track.keyframes.last().unwrap().kind, KeyframeKind::Impact(system.id(luna)));
    assert!((track.end.unwrap() - best.arrive).to_seconds().abs() < 6.0 * 3_600.0);
}

#[test]
fn a_planned_rendezvous_docks() {
    let system = system();
    let station = PROBE;
    let mut log = log_of([
        deploy(1, SHIP, seconds(0.0), 1000.0, LEO_RADIUS),
        event(2, station, seconds(0.0), EventKind::Deploy {
            name: "Station".into(),
            mass_kg: 50_000.0,
            propulsion: None,
            primary: "Earth".into(),
            orbit: OrbitElements { true_anomaly_deg: 11.0, ..OrbitElements::circular(7.2e6, 3.0) },
        }),
    ]);
    let parked = compile(&system, &log, &Options::default());
    let target = TrackPath { system: &system, track: &parked.tracks[&station] };
    let depart = seconds(600.0);
    let arrive = depart + TimeDelta::from_seconds(2_400.0);
    let transfer = plan::transfer(&system, &parked.tracks[&SHIP], depart, &target, arrive).unwrap();
    assert!(transfer.total_delta_v() < 1_000.0, "{} m/s", transfer.total_delta_v());

    log.insert(event(3, SHIP, depart, transfer.departure_impulse()));
    log.insert(event(4, SHIP, arrive, transfer.arrival_impulse()));
    log.insert(event(5, SHIP, arrive + TimeDelta::from_seconds(1.0), EventKind::Dock { target: station }));
    let compiled = compile(&system, &log, &Options::default());
    assert!(compiled.issues.is_empty(), "{:?}", compiled.issues);
    assert_eq!(compiled.tracks[&SHIP].keyframes.last().unwrap().kind, KeyframeKind::Dock);
    assert_eq!(compiled.tracks[&station].mass_at(arrive + TimeDelta::from_seconds(2.0)), Some(51_000.0));
}

/// With two to five orbits to spend, the cheapest way to a station ahead in a higher orbit
/// waits in the transfer orbit. The flight stays clear of Earth and still docks.
#[test]
fn a_planned_rendezvous_can_wait_several_revolutions() {
    let system = system();
    let station = PROBE;
    let mut log = log_of([
        deploy(1, SHIP, seconds(0.0), 1000.0, LEO_RADIUS),
        event(2, station, seconds(0.0), EventKind::Deploy {
            name: "Station".into(),
            mass_kg: 50_000.0,
            propulsion: None,
            primary: "Earth".into(),
            orbit: OrbitElements { true_anomaly_deg: 140.0, ..OrbitElements::circular(7.2e6, 3.0) },
        }),
    ]);
    let parked = compile(&system, &log, &Options::default());
    let target = TrackPath { system: &system, track: &parked.tracks[&station] };
    let transfer = plan::cheapest(
        &system, &parked.tracks[&SHIP], &target,
        (seconds(600.0), seconds(6_000.0)),
        (TimeDelta::from_seconds(10_000.0), TimeDelta::from_seconds(30_000.0)),
        (16, 64),
    ).unwrap();
    let (depart, arrive) = (transfer.depart, transfer.arrive);
    assert!(transfer.revolutions >= 1, "{} revolutions", transfer.revolutions);
    // The 3 degree plane change alone costs about 400 m/s.
    assert!(transfer.total_delta_v() < 800.0, "{} m/s", transfer.total_delta_v());

    log.insert(event(3, SHIP, depart, transfer.departure_impulse()));
    log.insert(event(4, SHIP, arrive, transfer.arrival_impulse()));
    log.insert(event(5, SHIP, arrive + TimeDelta::from_seconds(1.0), EventKind::Dock { target: station }));
    let compiled = compile(&system, &log, &Options::default());
    assert!(compiled.issues.is_empty(), "{:?}", compiled.issues);
    assert_eq!(compiled.tracks[&SHIP].keyframes.last().unwrap().kind, KeyframeKind::Dock);
}

/// After the departure burn of a planned transfer the closest approach is the planned
/// arrival, and its relative velocity as an impulse there leaves the two flying together.
#[test]
fn the_closest_approach_of_a_transfer_is_its_arrival() {
    let system = system();
    let station = PROBE;
    let mut log = log_of([
        deploy(1, SHIP, seconds(0.0), 1000.0, LEO_RADIUS),
        event(2, station, seconds(0.0), EventKind::Deploy {
            name: "Station".into(),
            mass_kg: 50_000.0,
            propulsion: None,
            primary: "Earth".into(),
            orbit: OrbitElements { true_anomaly_deg: 11.0, ..OrbitElements::circular(7.2e6, 3.0) },
        }),
    ]);
    let parked = compile(&system, &log, &Options::default());
    let station_track = parked.tracks[&station].clone();
    let target = TrackPath { system: &system, track: &station_track };

    // Parked, the craft never comes nearer than the gap between the two orbits.
    let parked_approach = plan::closest_approach(&system, &parked.tracks[&SHIP], &target, seconds(0.0)).unwrap();
    assert!(parked_approach.distance > 7.2e6 - LEO_RADIUS - 1.0, "{} m", parked_approach.distance);

    let depart = seconds(600.0);
    let arrive = depart + TimeDelta::from_seconds(2_400.0);
    let transfer = plan::transfer(&system, &parked.tracks[&SHIP], depart, &target, arrive).unwrap();
    log.insert(event(3, SHIP, depart, transfer.departure_impulse()));
    let flown = compile(&system, &log, &Options::default());
    let approach = plan::closest_approach(&system, &flown.tracks[&SHIP], &target, seconds(0.0)).unwrap();
    assert!(approach.distance < 1_000.0, "{} m", approach.distance);
    assert!((approach.time - arrive).to_seconds().abs() < 5.0);
    assert!((approach.relative_velocity + transfer.arrival_velocity).length() < 5.0);

    log.insert(event(4, SHIP, approach.time, EventKind::Impulse {
        delta_v: approach.relative_velocity,
        frame: BurnFrame::Inertial,
        exhaust_velocity_m_s: None,
        flown: em_mission::Flown::Instant,
        goal: None,
    name: None,
    }));
    let matched = compile(&system, &log, &Options::default());
    assert!(matched.issues.is_empty(), "{:?}", matched.issues);
    let later = approach.time + TimeDelta::from_seconds(60.0);
    let ship = matched.tracks[&SHIP].state_at(&system, later).unwrap();
    let there = station_track.state_at(&system, later).unwrap();
    assert!((ship.1 - there.1).length() < 1.0, "{} m/s apart", (ship.1 - there.1).length());
}

/// A station a quarter turn ahead in a higher orbit in the same plane. The half-ellipse
/// that meets it leaves when the phase is right, costs far less than the exact transfer
/// that leaves at once, and flown, passes as near as the candidate says.
#[test]
fn transfer_candidates_wait_for_the_phase() {
    let system = system();
    let station = PROBE;
    let mut log = log_of([
        deploy(1, SHIP, seconds(0.0), 1000.0, LEO_RADIUS),
        event(2, station, seconds(0.0), EventKind::Deploy {
            name: "Station".into(),
            mass_kg: 50_000.0,
            propulsion: None,
            primary: "Earth".into(),
            orbit: OrbitElements { true_anomaly_deg: 90.0, ..OrbitElements::circular(7.2e6, 0.0) },
        }),
    ]);
    let parked = compile(&system, &log, &Options::default());
    let station_track = parked.tracks[&station].clone();
    let target = TrackPath { system: &system, track: &station_track };
    let ship = &parked.tracks[&SHIP];

    let all = plan::candidates(&system, ship, &target, seconds(0.0), plan::Limits::default());
    assert!(all.windows(2).all(|pair| pair[0].depart <= pair[1].depart));
    let exact = all.iter().find(|c| c.approach == 0.0).expect("an exact transfer");
    let window = all.iter().find(|c| c.approach > 0.0).expect("a phase window");
    // A Hohmann transfer between these orbits costs 115 m/s to leave.
    assert!(window.delta_v.length() < 130.0, "{} m/s", window.delta_v.length());
    assert!(exact.delta_v.length() > window.delta_v.length());
    assert!(window.approach < 10_000.0, "{} m", window.approach);
    // Later than one revolution: the old search could not have found it.
    assert!((window.depart - seconds(0.0)).to_seconds() > 5_600.0);

    log.insert(event(3, SHIP, window.depart, window.departure_impulse()));
    let flown = compile(&system, &log, &Options::default());
    assert!(flown.issues.is_empty(), "{:?}", flown.issues);
    let approach = plan::closest_approach(&system, &flown.tracks[&SHIP], &target, seconds(0.0)).unwrap();
    assert!(approach.distance < 10_000.0, "{} m", approach.distance);
    assert!((approach.relative_velocity.length() - window.relative_speed).abs() < 5.0);

    // Limits: too soon for the window leaves the exact transfer, and a distance nothing
    // meets leaves that one too, since it aims at the target.
    let soon = plan::Limits { arrive_within: Some(TimeDelta::from_seconds(5_000.0)), ..Default::default() };
    let hurried = plan::candidates(&system, ship, &target, seconds(0.0), soon);
    assert!(!hurried.is_empty() && hurried.iter().all(|c| c.arrive <= seconds(5_000.0)));
    assert!(hurried.iter().all(|c| c.delta_v.length() > window.delta_v.length()));
    let close = plan::Limits { approach_within: Some(1.0), ..Default::default() };
    let aimed = plan::candidates(&system, ship, &target, seconds(0.0), close);
    assert!(aimed.iter().all(|c| c.approach <= 1.0));
}

fn station_at(id: u128, radius: f64) -> Event {
    event(id, PROBE, seconds(0.0), EventKind::Deploy {
        name: "Station".into(),
        mass_kg: 50_000.0,
        propulsion: None,
        primary: "Earth".into(),
        orbit: OrbitElements { true_anomaly_deg: 90.0, ..OrbitElements::circular(radius, 0.0) },
    })
}

/// The cheapest exact transfer on the grid leaves late and arrives after 3000 s. With that
/// as the limit, a costlier one that arrives in time is listed.
#[test]
fn a_time_limit_picks_among_the_exact_transfers() {
    let system = system();
    let log = log_of([deploy(1, SHIP, seconds(0.0), 1000.0, LEO_RADIUS), station_at(2, 7.2e6)]);
    let parked = compile(&system, &log, &Options::default());
    let target = TrackPath { system: &system, track: &parked.tracks[&PROBE] };
    let limit = plan::Limits { arrive_within: Some(TimeDelta::from_seconds(3_000.0)), ..Default::default() };
    let found = plan::candidates(&system, &parked.tracks[&SHIP], &target, seconds(0.0), limit);
    assert!(found.iter().any(|c| c.approach == 0.0), "{found:?}");
    assert!(found.iter().all(|c| c.arrive <= seconds(3_000.0)));
}

/// From geostationary distance a station in low orbit comes into phase every 5,900 s,
/// far more often than the craft's own revolution of a day.
#[test]
fn transfer_candidates_are_found_for_a_faster_target() {
    let system = system();
    let log = log_of([deploy(1, SHIP, seconds(0.0), 1000.0, 42.164e6), station_at(2, LEO_RADIUS)]);
    let parked = compile(&system, &log, &Options::default());
    let target = TrackPath { system: &system, track: &parked.tracks[&PROBE] };
    let found = plan::candidates(&system, &parked.tracks[&SHIP], &target, seconds(0.0), plan::Limits::default());
    let windows: Vec<_> = found.iter().filter(|c| c.approach > 0.0).collect();
    assert!(windows.len() >= 2, "{found:?}");
    assert!(windows.iter().all(|c| c.approach < 10_000.0), "{windows:?}");
}

/// A target that ends has a closest approach up to its end, whenever that is.
#[test]
fn the_closest_approach_to_a_target_that_ends_is_before_its_end() {
    let system = system();
    for end in (1..=40).map(|i| seconds(137.0 * f64::from(i))) {
        let log = log_of([
            deploy(1, SHIP, seconds(0.0), 1000.0, LEO_RADIUS),
            station_at(2, 7.2e6),
            event(3, PROBE, end, EventKind::End),
        ]);
        let compiled = compile(&system, &log, &Options::default());
        let target = TrackPath { system: &system, track: &compiled.tracks[&PROBE] };
        let approach = plan::closest_approach(&system, &compiled.tracks[&SHIP], &target, seconds(0.0))
            .unwrap_or_else(|| panic!("no approach with the target ending at {end:?}"));
        assert!(approach.time <= end, "{:?} {end:?}", approach.time);
    }
}

#[test]
fn an_event_inside_a_burn_is_refused() {
    let system = system();
    let log = log_of([
        deploy(1, SHIP, seconds(0.0), 10_000.0, LEO_RADIUS),
        event(2, SHIP, seconds(100.0), EventKind::Burn {
            direction: DVec3::X,
            frame: BurnFrame::Orbital,
            thrust_n: 1.0e4,
            exhaust_velocity_m_s: 3_000.0,
            duration: TimeDelta::from_seconds(60.0),
        }),
        prograde(3, SHIP, seconds(130.0), 5.0),
    ]);
    let compiled = compile(&system, &log, &Options::default());
    assert_eq!(compiled.issues.len(), 1);
    assert_eq!(compiled.issues[0].reason, Reason::NotCoasting);
}

/// Each body's primary comes from its motive at the instant asked, so where a machine's own
/// clock stands, or whether the system was ever placed, changes nothing.
#[test]
fn tracks_do_not_depend_on_the_systems_clock() {
    let luna_flight = |system: &System| {
        let luna = system.by_name("Luna").unwrap();
        let mut log = log_of([deploy(1, SHIP, seconds(0.0), 1000.0, LEO_RADIUS)]);
        let parked = compile(system, &log, &Options::default());
        let target = BodyPath::new(system, luna);
        let depart = seconds(1_963.0);
        let transfer = plan::transfer(
            system, &parked.tracks[&SHIP], depart, &target, depart + TimeDelta::from_days(5.0),
        ).unwrap();
        log.insert(event(2, SHIP, depart, transfer.departure_impulse()));
        compile(system, &log, &Options::default()).tracks.remove(&SHIP).unwrap()
    };

    let unplaced = System::from_contents(&soi_test()).unwrap();
    let mut later = System::from_contents(&soi_test()).unwrap();
    propagate::evaluate_at(&mut later, Instant::J2000 + TimeDelta::from_days(4_000.0));

    let reference = luna_flight(&system());
    assert!(reference.keyframes.len() >= 4, "{:?}", kinds(&reference));
    for other in [luna_flight(&unplaced), luna_flight(&later)] {
        assert_eq!(other.keyframes, reference.keyframes);
        let at = seconds(300_000.0);
        assert_eq!(other.local_state_at(at), reference.local_state_at(at));
    }
}

#[test]
fn events_at_one_instant_apply_by_kind_whatever_their_ids() {
    let system = system();
    let at = seconds(50.0);
    let grandchild = CraftId::from_u128(12);
    // Ids run against the order the events have to apply in.
    let log = log_of([
        event(1, grandchild, at, EventKind::End),
        event(2, PROBE, at, EventKind::Separate {
            child: grandchild,
            name: "Cubesat".into(),
            mass_kg: 5.0,
            propulsion: None,
            delta_v: DVec3::Y,
            frame: BurnFrame::Orbital,
        }),
        prograde(3, PROBE, at, 4.0),
        separate(4, at, 1.0),
        prograde(5, SHIP, at, 10.0),
        deploy(6, SHIP, at, 2_000.0, LEO_RADIUS),
    ]);
    let compiled = compile(&system, &log, &Options::default());
    assert!(compiled.issues.is_empty(), "{:?}", compiled.issues);
    assert_eq!(kinds(&compiled.tracks[&SHIP]),
        [KeyframeKind::Deploy, KeyframeKind::Separate, KeyframeKind::Impulse]);
    assert_eq!(kinds(&compiled.tracks[&PROBE]),
        [KeyframeKind::Separated, KeyframeKind::Separate, KeyframeKind::Impulse]);
    assert_eq!(kinds(&compiled.tracks[&grandchild]), [KeyframeKind::Separated, KeyframeKind::End]);
    assert_eq!(compiled.tracks[&PROBE].mass_at(at), Some(495.0));
}

#[test]
fn a_deploy_beyond_the_named_bodys_sphere_is_refused() {
    let system = system();
    let log = log_of([deploy(1, SHIP, seconds(0.0), 1000.0, 5.0e9)]);
    let compiled = compile(&system, &log, &Options::default());
    assert_eq!(compiled.issues[0].reason, Reason::OutsideSphere);
    assert!(compiled.tracks.is_empty());
}

/// Exactly escape speed is a parabola, which has no finite elements. The state is given a
/// little more speed and compiles as a hyperbola.
#[test]
fn a_burn_to_exactly_escape_speed_still_gives_a_track() {
    let system = system();
    let earth = system.by_name("Earth").unwrap();
    let mu = earth_mu(&system);
    let to_escape = (2.0 * mu / LEO_RADIUS).sqrt() - (mu / LEO_RADIUS).sqrt();
    let at = seconds(500.0);
    let log = log_of([
        deploy(1, SHIP, seconds(0.0), 1000.0, LEO_RADIUS),
        prograde(2, SHIP, at, to_escape),
    ]);
    let compiled = compile(&system, &log, &Options::default());
    assert!(compiled.issues.is_empty(), "{:?}", compiled.issues);
    let track = &compiled.tracks[&SHIP];
    let Motion::Coast { arc, .. } = &track.legs[1].motion else { panic!("a coast") };
    assert!(arc.is_open() && arc.semi_major_axis() < 0.0);

    let speed = track.legs[1].local_state_at(at).unwrap().1.length();
    let asked = (2.0 * mu / LEO_RADIUS).sqrt();
    assert!((speed - asked).abs() < 0.2, "nudged by {} m/s", speed - asked);
    assert!(kinds(track).contains(&KeyframeKind::SoiExit(system.id(earth))), "{:?}", kinds(track));
}


/// The app recompiles one family while a maneuver node is dragged. A family's tracks must
/// be the ones the whole log gives.
#[test]
fn a_family_compiles_to_the_tracks_the_whole_log_gives() {
    let system = system();
    let other = CraftId::from_u128(12);
    let log = log_of([
        deploy(1, SHIP, seconds(0.0), 2_000.0, LEO_RADIUS),
        separate(2, seconds(1_000.0), 1.0),
        prograde(3, PROBE, seconds(2_000.0), 50.0),
        deploy(4, other, seconds(0.0), 1_000.0, LEO_RADIUS + 1.0e5),
        prograde(5, other, seconds(500.0), 20.0),
        // Refused: no such craft.
        prograde(6, CraftId::from_u128(13), seconds(10.0), 1.0),
    ]);
    let family = log.family(PROBE);
    assert_eq!(family, [SHIP, PROBE].into());
    assert_eq!(log.family(other), [other].into());

    let whole = compile(&system, &log, &Options::default());
    let part = em_mission::compile_family(&system, &log, &Options::default(), &family);
    assert_eq!(part.tracks.keys().collect::<Vec<_>>(), [&SHIP, &PROBE]);
    assert!(part.issues.is_empty(), "{:?}", part.issues);
    for (craft, track) in &part.tracks {
        let all = &whole.tracks[craft];
        assert_eq!(track.keyframes, all.keyframes);
        for time in [1_500.0, 2_500.0, 9_000.0].map(seconds) {
            assert_eq!(track.local_state_at(time), all.local_state_at(time));
        }
    }
}

/// A periapsis planned below the surface is flown, and the craft ends where it meets the
/// surface.
#[test]
fn a_periapsis_set_below_the_surface_ends_the_craft_at_impact() {
    use em_sim::flight::maneuver::set_opposite_apsis;

    let system = system();
    let earth = system.by_name("Earth").unwrap();
    let mut log = log_of([deploy(1, SHIP, seconds(0.0), 1_000.0, LEO_RADIUS)]);
    let at = seconds(600.0);
    let track = &compile(&system, &log, &Options::default()).tracks[&SHIP];
    let delta_v = set_opposite_apsis(track, at, system.radius(earth) - 2.0e5).unwrap();
    log.insert(event(2, SHIP, at, EventKind::Impulse {
        delta_v,
        frame: BurnFrame::Orbital,
        exhaust_velocity_m_s: None,
        flown: em_mission::Flown::Instant,
        goal: None,
    name: None,
    }));

    let compiled = compile(&system, &log, &Options::default());
    assert!(compiled.issues.is_empty(), "{:?}", compiled.issues);
    let track = &compiled.tracks[&SHIP];
    assert_eq!(kinds(track).last(), Some(&KeyframeKind::Impact(system.id(earth))));
    let end = track.end.expect("the craft is gone");
    let height = track.local_state_at(end).unwrap().0.length() - system.radius(earth);
    assert!(height.abs() < 100.0, "ended {height} m from the surface");
}

/// Deleting what creates a craft leaves its other events with nothing to act on, and the
/// same goes for a craft separated from it.
#[test]
fn events_of_a_craft_nothing_creates_are_orphaned() {
    let mut log = log_of([
        deploy(1, SHIP, seconds(0.0), 2_000.0, LEO_RADIUS),
        separate(2, seconds(1_000.0), 1.0),
        prograde(3, PROBE, seconds(2_000.0), 50.0),
        prograde(4, SHIP, seconds(3_000.0), 5.0),
    ]);
    assert!(log.orphaned().is_empty());
    log.remove(EventId::from_u128(2));
    assert_eq!(log.orphaned(), [EventId::from_u128(3)]);
    log.remove(EventId::from_u128(1));
    assert_eq!(log.orphaned(), [3, 4].map(EventId::from_u128));
}

/// A deploy measured from the equator has to orbit about the primary's pole, and the same
/// elements measured from the ecliptic about the ecliptic's.
#[test]
fn a_deploy_is_oriented_to_the_plane_it_names() {
    let system = system();
    let earth = system.by_name("Earth").unwrap();
    let pole = system.rotation(earth).expect("Earth rotates").pole_axis();
    assert!(pole.dot(glam::DVec3::Z) < 0.99, "Earth has no tilt here");
    let normal = |plane| {
        let log = log_of([event(1, SHIP, seconds(0.0), EventKind::Deploy {
            name: "Ship".into(),
            mass_kg: 100.0,
            propulsion: None,
            primary: "Earth".into(),
            orbit: OrbitElements { plane, ..OrbitElements::circular(7.2e6, 0.0) },
        })]);
        let compiled = compile(&system, &log, &Options::default());
        let (position, velocity) = compiled.tracks[&SHIP].legs[0].local_state_at(seconds(60.0)).unwrap();
        position.cross(velocity).normalize()
    };
    assert!(normal(em_mission::Plane::Equator).dot(pole) > 1.0 - 1e-9);
    assert!(normal(em_mission::Plane::Ecliptic).dot(glam::DVec3::Z) > 1.0 - 1e-9);
}

/// An impulse at 10 s raises the apoapsis, and a second circularizes there, with that goal
/// kept on it. When the first is made stronger, planning again moves the second to the new
/// apoapsis and the craft still ends on a circle. Planning once more changes nothing.
#[test]
fn a_later_impulse_follows_a_change_to_an_earlier_one() {
    use em_mission::replan::{self, Base, track_before};
    use em_mission::{BurnPlace, Goal};

    let system = system();
    let options = Options::default();
    let raise = |delta_v: f64| prograde(2, SHIP, seconds(10.0), delta_v);
    let mut log = log_of([deploy(1, SHIP, seconds(0.0), 1000.0, LEO_RADIUS), raise(300.0)]);
    let goal = Goal::Circularize { at: BurnPlace::Apoapsis };
    let raised = compile(&system, &log, &options);
    let first = {
        let track = &raised.tracks[&SHIP];
        let base = Base { track, from: seconds(10.0), at_time: seconds(10.0) };
        replan::impulse(&system, &base, &goal, None).expect("the raised orbit has an apoapsis")
    };
    log.insert(event(3, SHIP, first.time, EventKind::Impulse {
        delta_v: first.delta_v,
        frame: first.frame,
        exhaust_velocity_m_s: None,
        flown: em_mission::Flown::Instant,
        goal: Some(goal),
        name: None,
    }));
    assert!(replan::replan(&system, &mut log, &options, SHIP).is_empty());

    log.overwrite(raise(600.0));
    let rewritten = replan::replan(&system, &mut log, &options, SHIP);
    assert_eq!(rewritten.len(), 1);
    assert!(rewritten[0].time > first.time, "a higher apoapsis is reached later");
    assert!(replan::replan(&system, &mut log, &options, SHIP).is_empty());

    let flown = compile(&system, &log, &options);
    assert!(flown.issues.is_empty(), "{:?}", flown.issues);
    let track = &flown.tracks[&SHIP];
    let after = rewritten[0].time + TimeDelta::from_seconds(1_000.0);
    let (position, velocity) = track.local_state_at(after).unwrap();
    let circular = (earth_mu(&system) / position.length()).sqrt();
    assert!((velocity.length() - circular).abs() < 1e-3 && position.dot(velocity).abs() / position.length() < 1e-3);
    // The track without the second impulse still has the raised ellipse's apoapsis there.
    let before = track_before(track, rewritten[0].id, rewritten[0].time);
    assert_eq!(before.legs.len(), track.legs.len() - 1);
}

/// A transfer that keeps its flight time is solved again for the orbit an earlier impulse
/// leaves, at the same departure and arrival.
#[test]
fn a_transfer_with_a_flight_time_follows_a_change_to_an_earlier_impulse() {
    use em_mission::Goal;
    use em_mission::replan::{self, track_before};

    let system = system();
    let options = Options::default();
    let raise = |delta_v: f64| prograde(2, SHIP, seconds(10.0), delta_v);
    let mut log = log_of([deploy(1, SHIP, seconds(0.0), 1000.0, LEO_RADIUS), raise(10.0)]);
    let target = BodyPath::new(&system, system.by_name("Luna").unwrap());
    let (depart, flight) = (seconds(3_000.0), 4.0 * 86_400.0);
    let arrive = depart + TimeDelta::from_seconds(flight);
    let first = {
        let raised = compile(&system, &log, &options);
        plan::transfer(&system, &raised.tracks[&SHIP], depart, &target, arrive).expect("a transfer exists")
    };
    log.insert(event(3, SHIP, depart, EventKind::Impulse {
        delta_v: first.departure_delta_v,
        frame: BurnFrame::Inertial,
        exhaust_velocity_m_s: None,
        flown: em_mission::Flown::Instant,
        goal: Some(Goal::Transfer { target: "Luna".into(), flight_seconds: Some(flight), pass: None }),
        name: None,
    }));
    assert!(replan::replan(&system, &mut log, &options, SHIP).is_empty());

    log.overwrite(raise(60.0));
    let rewritten = replan::replan(&system, &mut log, &options, SHIP);
    assert_eq!(rewritten.len(), 1);
    assert_eq!(rewritten[0].time, depart);
    let EventKind::Impulse { delta_v, .. } = rewritten[0].kind else { panic!() };
    assert!((delta_v - first.departure_delta_v).length() > 1.0);
    let flown = compile(&system, &log, &options);
    let before = track_before(&flown.tracks[&SHIP], rewritten[0].id, depart);
    let again = plan::transfer(&system, &before, depart, &target, arrive).unwrap();
    assert!((delta_v - again.departure_delta_v).length() < 1e-9);
    assert!(replan::replan(&system, &mut log, &options, SHIP).is_empty());
}

/// An escape leaves Earth's sphere going about the Sun faster than Earth one way and
/// slower the other, by nearly the speed it has left at the edge.
#[test]
fn an_escape_leaves_faster_or_slower_than_its_primary() {
    use em_mission::replan::{self, Base};
    use em_mission::{EscapeWay, Goal};
    use em_sim::propagate;

    let system = system();
    let options = Options::default();
    let earth = system.by_name("Earth").unwrap();
    let excess: f64 = 2_000.0;
    let mut gained = Vec::new();
    for way in [EscapeWay::Fastest, EscapeWay::Slowest] {
        let mut log = log_of([deploy(1, SHIP, seconds(0.0), 1000.0, LEO_RADIUS)]);
        let goal = Goal::Escape { way, excess_m_s: excess };
        let parked = compile(&system, &log, &options);
        let base = Base { track: &parked.tracks[&SHIP], from: seconds(0.0), at_time: seconds(0.0) };
        let planned = replan::impulse(&system, &base, &goal, None).expect("a parked craft can escape");
        log.insert(event(2, SHIP, planned.time, EventKind::Impulse {
            delta_v: planned.delta_v,
            frame: planned.frame,
            exhaust_velocity_m_s: None,
            flown: em_mission::Flown::Instant,
            goal: Some(goal),
            name: None,
        }));
        assert!(replan::replan(&system, &mut log, &options, SHIP).is_empty());

        let flown = compile(&system, &log, &options);
        let track = &flown.tracks[&SHIP];
        let out = track.legs.iter().find(|leg| leg.primary != track.legs[0].primary).expect("the craft leaves Earth");
        let (_, velocity) = out.local_state_at(out.start).unwrap();
        let (_, earth_velocity) = propagate::local_state_at(&system, earth, out.start).unwrap();
        gained.push(velocity.length() - earth_velocity.length());

        // The plan says when the craft leaves and how fast it is going about the Sun then.
        let found = replan::escape(&system, &base, way, excess).unwrap();
        let exit = found.burn.exit.expect("Earth has a sphere");
        assert!((exit - out.start).to_seconds().abs() < 0.02 * (out.start - planned.time).to_seconds(), "{exit:?} {:?}", out.start);
        assert!((found.velocity_after - velocity).length() < 0.02 * excess, "{:?} {velocity:?}", found.velocity_after);
        // The craft leaves along Earth's motion or against it, as that motion is then.
        let apart = (found.velocity_after - found.primary_velocity).angle_between(found.primary_velocity).to_degrees();
        let off = if way == EscapeWay::Fastest { apart } else { 180.0 - apart };
        assert!(off < 0.5, "{off} degrees");
    }
    // At the sphere's edge the craft still has more than its speed at infinity.
    assert!(gained[0] > 0.98 * excess, "{gained:?}");
    assert!(gained[1] < -0.98 * excess, "{gained:?}");
}

/// On an eccentric orbit, at a date where an instant is exact to a tenth of a microsecond,
/// an escape planned from the clock is left alone when it is planned again from half a
/// revolution before it.
#[test]
fn an_escape_from_an_eccentric_orbit_is_not_rewritten_when_planned_again() {
    use em_mission::replan::{self, Base};
    use em_mission::{EscapeWay, Goal};

    let system = system();
    let options = Options::default();
    let start = 8.5e8;
    let log = log_of([
        deploy(1, SHIP, seconds(start), 1000.0, LEO_RADIUS),
        prograde(2, SHIP, seconds(start + 10.0), 1_500.0),
    ]);
    let goal = Goal::Escape { way: EscapeWay::Fastest, excess_m_s: 700.0 };
    let raised = compile(&system, &log, &options);
    for (id, from) in [(3, start + 20.0), (4, start + 4_321.0)] {
        let base = Base { track: &raised.tracks[&SHIP], from: seconds(from), at_time: seconds(from) };
        let planned = replan::impulse(&system, &base, &goal, None).expect("the ellipse can be left");
        let mut log = log.clone();
        log.insert(event(id, SHIP, planned.time, EventKind::Impulse {
            delta_v: planned.delta_v,
            frame: planned.frame,
            exhaust_velocity_m_s: None,
            flown: em_mission::Flown::Instant,
            goal: Some(goal.clone()),
            name: None,
        }));
        assert!(replan::replan(&system, &mut log, &options, SHIP).is_empty(), "planned from {from}");
    }
}

/// A craft about Luna returns to an orbit about Earth whose periapsis is at the altitude
/// asked for, and the impulse is found again as it is.
#[test]
fn a_return_from_luna_reaches_the_altitude_asked_for_about_earth() {
    use em_mission::replan::{self, Base};
    use em_mission::{Goal, Motion};
    use em_sim::flight::maneuver::Apsis;

    let system = system();
    let options = Options::default();
    let earth = system.by_name("Earth").unwrap();
    for (altitude_m, apsis) in [(80.0e3, Apsis::Periapsis), (35_786.0e3, Apsis::Periapsis)] {
        let mut log = log_of([event(1, SHIP, seconds(0.0), EventKind::Deploy {
            name: "Ship".into(),
            mass_kg: 1000.0,
            propulsion: None,
            primary: "Luna".into(),
            orbit: OrbitElements::circular(1.837e6, 0.0),
        })]);
        let goal = Goal::Return { altitude_m };
        let parked = compile(&system, &log, &options);
        let base = Base { track: &parked.tracks[&SHIP], from: seconds(0.0), at_time: seconds(0.0) };
        let found = replan::return_from(&system, &base, altitude_m).expect("a craft about Luna can return");
        assert!(found.apsis == apsis);
        log.insert(event(2, SHIP, found.time, EventKind::Impulse {
            delta_v: found.delta_v,
            frame: BurnFrame::Orbital,
            exhaust_velocity_m_s: None,
            flown: em_mission::Flown::Instant,
            goal: Some(goal),
            name: None,
        }));
        assert!(replan::replan(&system, &mut log, &options, SHIP).is_empty());

        let flown = compile(&system, &log, &options);
        let track = &flown.tracks[&SHIP];
        let out = track.legs.iter().find(|leg| system.index_of(leg.primary) == Some(earth)).expect("the craft leaves Luna");
        assert!((out.start - found.exit).to_seconds().abs() < 1.0, "{:?} {:?}", out.start, found.exit);
        let (_, velocity) = out.local_state_at(out.start).unwrap();
        assert!((velocity - found.velocity_after).length() < 1e-2, "{velocity:?} {:?}", found.velocity_after);
        let Motion::Coast { arc, .. } = &out.motion else { panic!("the Earth leg is a coast") };
        let wanted = system.radius(earth) + altitude_m;
        let reached = match apsis {
            Apsis::Periapsis => arc.periapsis(),
            Apsis::Apoapsis => arc.apoapsis().expect("a closed orbit"),
        };
        assert!((reached - wanted).abs() < 1.0e3, "{} km off", (reached - wanted) / 1e3);
    }
    // The least escape already drops the periapsis well below Luna, so an altitude just
    // under Luna's has no burn that reaches it.
    let log = log_of([event(1, SHIP, seconds(0.0), EventKind::Deploy {
        name: "Ship".into(),
        mass_kg: 1000.0,
        propulsion: None,
        primary: "Luna".into(),
        orbit: OrbitElements::circular(1.837e6, 0.0),
    })]);
    let parked = compile(&system, &log, &options);
    let base = Base { track: &parked.tracks[&SHIP], from: seconds(0.0), at_time: seconds(0.0) };
    assert!(replan::return_from(&system, &base, 370_000.0e3).is_none());
    // Along Luna's motion the least escape already leaves Earth, so no apoapsis is above.
    assert!(replan::return_from(&system, &base, 800_000.0e3).is_none());
}

/// A burn on the way down an eccentric orbit starts a hyperbola whose periapsis is still
/// ahead. That is a departure, and Capture does not burn there.
#[test]
fn a_capture_passes_over_the_hyperbola_a_burn_starts() {
    use em_mission::Goal;
    use em_mission::replan::{self, Base};

    let system = system();
    // The first burn raises the apoapsis; the second, 0.8 of that orbit's 12,850 s later,
    // is before its periapsis and leaves Earth.
    let log = log_of([
        deploy(1, SHIP, seconds(0.0), 1000.0, LEO_RADIUS),
        prograde(2, SHIP, seconds(0.0), 1_500.0),
        prograde(3, SHIP, seconds(10_300.0), 3_000.0),
    ]);
    let flown = compile(&system, &log, &Options::default());
    let track = &flown.tracks[&SHIP];
    let leaving = track.leg_at(seconds(10_301.0)).unwrap();
    assert!(leaving.period().is_none(), "the second burn leaves Earth");
    let (position, velocity) = leaving.local_state_at(seconds(10_301.0)).unwrap();
    assert!(position.dot(velocity) < 0.0, "and the craft is still on the way down");
    let base = Base { track, from: seconds(0.0), at_time: seconds(0.0) };
    assert!(replan::impulse(&system, &base, &Goal::Capture { apoapsis_altitude_m: None }, None).is_none());
}

fn engined(id: u128, craft: CraftId, time: Instant) -> Event {
    event(id, craft, time, EventKind::Deploy {
        name: "Ship".into(),
        mass_kg: 1000.0,
        propulsion: Some(em_mission::Propulsion { dry_mass_kg: 400.0, exhaust_velocity_m_s: 3000.0, thrust_n: 2000.0 }),
        primary: "Earth".into(),
        orbit: OrbitElements::circular(LEO_RADIUS, 0.0),
    })
}

fn impulse(id: u128, time: Instant, delta_v: f64, finite: bool, goal: Option<em_mission::Goal>) -> Event {
    event(id, SHIP, time, EventKind::Impulse {
        delta_v: DVec3::X * delta_v,
        frame: BurnFrame::Orbital,
        exhaust_velocity_m_s: None,
        flown: if finite { em_mission::Flown::Centered } else { em_mission::Flown::Instant },
        goal,
        name: None,
    })
}

/// A craft with an engine spends propellant on an impulse by the rocket equation, and an
/// impulse that needs more than it holds does not apply.
#[test]
fn an_impulse_spends_the_crafts_propellant_and_stops_at_its_dry_mass() {
    let system = system();
    let options = Options::default();
    let log = log_of([engined(1, SHIP, seconds(0.0)), impulse(2, seconds(600.0), 1000.0, false, None)]);
    let flown = compile(&system, &log, &options);
    assert!(flown.issues.is_empty(), "{:?}", flown.issues);
    let after = flown.tracks[&SHIP].legs.last().unwrap();
    let wanted = 1000.0 * (-1000.0_f64 / 3000.0).exp();
    assert!((after.mass_kg - wanted).abs() < 1e-9, "{} kg", after.mass_kg);

    // 1000 kg to 400 kg is 3000 ln 2.5 = 2749 m/s. The second impulse passes that.
    let log = log_of([
        engined(1, SHIP, seconds(0.0)),
        impulse(2, seconds(600.0), 1000.0, false, None),
        impulse(3, seconds(1200.0), 1800.0, false, None),
    ]);
    let flown = compile(&system, &log, &options);
    assert_eq!(flown.issues.len(), 1, "{:?}", flown.issues);
    assert_eq!(flown.issues[0].event, EventId::from_u128(3));
    assert!((flown.tracks[&SHIP].legs.last().unwrap().mass_kg - wanted).abs() < 1e-9);
}

/// A finite impulse is a burn centered on its time that ends at the mass the instant one
/// leaves, and it raises the orbit a little less.
#[test]
fn a_finite_impulse_is_a_burn_centered_on_its_time() {
    use em_mission::Motion;

    let system = system();
    let options = Options::default();
    let fly = |finite: bool| {
        let log = log_of([engined(1, SHIP, seconds(0.0)), impulse(2, seconds(3000.0), 1000.0, finite, None)]);
        let flown = compile(&system, &log, &options);
        assert!(flown.issues.is_empty(), "{:?}", flown.issues);
        flown.tracks[&SHIP].clone()
    };
    let (instant, burned) = (fly(false), fly(true));
    let burn = burned.legs.iter().find(|leg| matches!(leg.motion, Motion::Burn(_))).expect("a burn leg");
    let spent = 1000.0 * (1.0 - (-1000.0_f64 / 3000.0).exp());
    let length = spent * 3000.0 / 2000.0;
    let (start, end) = (burn.start, burn.end.unwrap());
    assert!(((end - start).to_seconds() - length).abs() < 1e-6, "{:?}", end - start);
    assert!(((seconds(3000.0) - start).to_seconds() - 0.5 * length).abs() < 1e-6);
    let after = burned.legs.last().unwrap();
    assert!((after.mass_kg - (1000.0 - spent)).abs() < 1e-6, "{} kg", after.mass_kg);

    let apoapsis = |track: &em_mission::Track| {
        let Motion::Coast { arc, .. } = &track.legs.last().unwrap().motion else { panic!("a coast") };
        arc.apoapsis().expect("a closed orbit")
    };
    let (sharp, spread) = (apoapsis(&instant), apoapsis(&burned));
    assert!(spread < sharp && spread > 0.9 * sharp, "{spread} m against {sharp}");
}

/// A finite impulse with a goal is planned against the track without its own burn, so it
/// is found again as it is.
#[test]
fn a_finite_impulse_is_planned_again_as_it_is() {
    use em_mission::replan::{self, Base};
    use em_mission::{BurnPlace, Goal};

    let system = system();
    let options = Options::default();
    let mut log = log_of([engined(1, SHIP, seconds(0.0))]);
    let parked = compile(&system, &log, &options);
    let goal = Goal::Apoapsis { at: BurnPlace::Time, altitude_m: 2_000.0e3 };
    let base = Base { track: &parked.tracks[&SHIP], from: seconds(3000.0), at_time: seconds(3000.0) };
    let planned = replan::impulse(&system, &base, &goal, None).unwrap();
    log.insert(event(2, SHIP, planned.time, EventKind::Impulse {
        delta_v: planned.delta_v,
        frame: planned.frame,
        exhaust_velocity_m_s: None,
        flown: em_mission::Flown::Centered,
        goal: Some(goal),
        name: None,
    }));
    assert!(replan::replan(&system, &mut log, &options, SHIP).is_empty());
}

/// A stage carries the stage above it as dry mass. Releasing it leaves the parent its
/// propellant, the child flies on its own engine, and a child heavier than the parent's dry
/// mass would take propellant with it and is refused.
#[test]
fn a_separated_stage_comes_out_of_the_dry_mass() {
    let system = system();
    let options = Options::default();
    let upper = em_mission::Propulsion { dry_mass_kg: 100.0, exhaust_velocity_m_s: 3000.0, thrust_n: 500.0 };
    let release = |mass_kg: f64| {
        event(2, SHIP, seconds(600.0), EventKind::Separate {
            child: PROBE,
            name: "Upper".into(),
            mass_kg,
            propulsion: Some(upper),
            delta_v: DVec3::X,
            frame: BurnFrame::Orbital,
        })
    };
    let child_burn = event(3, PROBE, seconds(1200.0), EventKind::Impulse {
        delta_v: DVec3::X * 3000.0,
        frame: BurnFrame::Orbital,
        exhaust_velocity_m_s: None,
        flown: em_mission::Flown::Instant,
        goal: None,
        name: None,
    });
    // The parent's 600 kg of propellant is still there: 700 kg down to 100 kg dry.
    let parent_burn = impulse(4, seconds(1200.0), 3000.0 * 7.0_f64.ln() - 1.0, false, None);
    let log = log_of([engined(1, SHIP, seconds(0.0)), release(300.0), child_burn.clone(), parent_burn]);
    let flown = compile(&system, &log, &options);
    assert!(flown.issues.is_empty(), "{:?}", flown.issues);
    let child = flown.tracks[&PROBE].legs.last().unwrap().mass_kg;
    assert!((child - 300.0 * (-1.0_f64).exp()).abs() < 1e-9, "{child} kg");
    let parent = flown.tracks[&SHIP].legs.last().unwrap().mass_kg;
    assert!(parent > 100.0 && parent < 100.1, "{parent} kg");

    let log = log_of([engined(1, SHIP, seconds(0.0)), release(450.0)]);
    let flown = compile(&system, &log, &options);
    assert_eq!(flown.issues.len(), 1, "{:?}", flown.issues);
    assert!(!flown.tracks.contains_key(&PROBE));
}

/// A xenon engine spirals a craft from one circle to another: the Spiral goal's change of
/// velocity, flown as a finite burn from the impulse's time, ends near the circle asked for.
#[test]
fn a_spiral_flown_as_a_finite_burn_reaches_the_circle_asked_for() {
    use em_mission::replan::{self, Base};
    use em_mission::{Goal, Motion};

    let system = system();
    let options = Options::default();
    let earth = system.by_name("Earth").unwrap();
    let mut log = log_of([event(1, SHIP, seconds(0.0), EventKind::Deploy {
        name: "Ship".into(),
        mass_kg: 1000.0,
        propulsion: Some(em_mission::Propulsion { dry_mass_kg: 800.0, exhaust_velocity_m_s: 30_000.0, thrust_n: 0.5 }),
        primary: "Earth".into(),
        orbit: OrbitElements::circular(LEO_RADIUS, 0.0),
    })]);
    let parked = compile(&system, &log, &options);
    let altitude_m = LEO_RADIUS - system.radius(earth) + 300.0e3;
    let goal = Goal::Spiral { altitude_m };
    let base = Base { track: &parked.tracks[&SHIP], from: seconds(600.0), at_time: seconds(600.0) };
    let planned = replan::impulse(&system, &base, &goal, None).unwrap();
    assert!(planned.time == seconds(600.0) && planned.delta_v.x > 150.0 && planned.delta_v.x < 170.0);
    log.insert(event(2, SHIP, planned.time, EventKind::Impulse {
        delta_v: planned.delta_v,
        frame: planned.frame,
        exhaust_velocity_m_s: None,
        flown: em_mission::Flown::FromTime,
        goal: Some(goal),
        name: None,
    }));
    assert!(replan::replan(&system, &mut log, &options, SHIP).is_empty());
    let flown = compile(&system, &log, &options);
    assert!(flown.issues.is_empty(), "{:?}", flown.issues);
    let track = &flown.tracks[&SHIP];
    let burn = track.legs.iter().find(|leg| matches!(leg.motion, Motion::Burn(_))).expect("a burn leg");
    // It starts at the impulse's time and runs for dozens of revolutions.
    assert_eq!(burn.start, seconds(600.0));
    let days = (burn.end.unwrap() - burn.start).to_seconds() / 86_400.0;
    assert!((3.0..4.5).contains(&days), "{days} days");
    let Motion::Coast { arc, .. } = &track.legs.last().unwrap().motion else { panic!("a coast") };
    let wanted = LEO_RADIUS + 300.0e3;
    let (low, high) = (arc.periapsis(), arc.apoapsis().unwrap());
    assert!((low - wanted).abs() < 3.0e3 && (high - wanted).abs() < 3.0e3, "{} to {} km off", (low - wanted) / 1e3, (high - wanted) / 1e3);
    // Midway through, the craft is on the burn and between the two circles.
    let (position, _) = burn.local_state_at(burn.start + (burn.end.unwrap() - burn.start) * 0.5).unwrap();
    assert!(position.length() > LEO_RADIUS + 100.0e3 && position.length() < wanted - 100.0e3);
}

#[test]
fn a_burn_of_too_many_steps_is_refused() {
    let system = system();
    let log = log_of([
        deploy(1, SHIP, seconds(0.0), 1_000.0, LEO_RADIUS),
        event(2, SHIP, seconds(100.0), EventKind::Burn {
            direction: DVec3::X,
            frame: BurnFrame::Orbital,
            thrust_n: 0.1,
            exhaust_velocity_m_s: 30_000.0,
            duration: TimeDelta::from_seconds(1.0e8),
        }),
    ]);
    let compiled = compile(&system, &log, &Options::default());
    assert_eq!(compiled.issues[0].reason, Reason::BurnTooLong);
    assert_eq!(kinds(&compiled.tracks[&SHIP]), [KeyframeKind::Deploy]);
}

/// A burn that reaches the edge of Earth's sphere ends there, and the craft coasts on about
/// the Sun.
#[test]
fn a_burn_ends_where_it_leaves_its_primarys_sphere() {
    let system = system();
    let log = log_of([
        deploy(1, SHIP, seconds(0.0), 1_000.0, LEO_RADIUS),
        event(2, SHIP, seconds(100.0), EventKind::Burn {
            direction: DVec3::X,
            frame: BurnFrame::Orbital,
            thrust_n: 2_000.0,
            exhaust_velocity_m_s: 1.0e6,
            duration: TimeDelta::from_days(2.0),
        }),
    ]);
    let compiled = compile(&system, &log, &Options::default());
    assert!(compiled.issues.is_empty(), "{:?}", compiled.issues);
    let track = &compiled.tracks[&SHIP];
    let burn = &track.legs[1];
    let burned = (burn.end.unwrap() - burn.start).to_seconds();
    assert!(burned > 1.0e4 && burned < 1.0e5, "{burned} s");
    let earth = system.id(system.by_name("Earth").unwrap());
    assert_ne!(track.legs.last().unwrap().primary, earth);
    // The mass spent is for the time burned.
    let spent = 1_000.0 - track.legs.last().unwrap().mass_kg;
    assert!((spent - 2.0e-3 * burned).abs() < 1e-6, "{spent} kg");
}

/// A craft that docks is all payload to its host, so releasing it again leaves the host
/// the propellant it had.
#[test]
fn docking_then_separating_leaves_the_hosts_propellant_as_it_was() {
    let system = system();
    let upper = em_mission::Propulsion { dry_mass_kg: 100.0, exhaust_velocity_m_s: 3000.0, thrust_n: 500.0 };
    let release = |id: u128, child: CraftId, time: Instant| {
        event(id, SHIP, time, EventKind::Separate {
            child,
            name: "Upper".into(),
            mass_kg: 300.0,
            propulsion: Some(upper),
            delta_v: DVec3::X,
            frame: BurnFrame::Orbital,
        })
    };
    let again = CraftId::from_u128(12);
    let log = log_of([
        engined(1, SHIP, seconds(0.0)),
        release(2, PROBE, seconds(1_000.0)),
        event(3, PROBE, seconds(1_060.0), EventKind::Dock { target: SHIP }),
        release(4, again, seconds(1_100.0)),
    ]);
    let compiled = compile(&system, &log, &Options::default());
    assert!(compiled.issues.is_empty(), "{:?}", compiled.issues);
    let ship = &compiled.tracks[&SHIP];
    let dry = |time: f64| ship.leg_at(seconds(time)).unwrap().propulsion.unwrap().dry_mass_kg;
    assert_eq!((dry(500.0), dry(1_030.0), dry(1_080.0), dry(2_000.0)), (400.0, 100.0, 400.0, 100.0));
    assert_eq!(ship.mass_at(seconds(2_000.0)), Some(700.0));
    assert_eq!(compiled.tracks[&again].legs[0].propulsion, Some(upper));
}

/// With no engine, a finite impulse is the instant one, exhaust velocity included.
#[test]
fn a_finite_impulse_on_a_craft_with_no_engine_is_the_instant_one() {
    let system = system();
    let fly = |flown| {
        let log = log_of([
            deploy(1, SHIP, seconds(0.0), 1_000.0, LEO_RADIUS),
            event(2, SHIP, seconds(600.0), EventKind::Impulse {
                delta_v: DVec3::X * 1000.0,
                frame: BurnFrame::Orbital,
                exhaust_velocity_m_s: Some(3000.0),
                flown,
                goal: None,
                name: None,
            }),
        ]);
        let compiled = compile(&system, &log, &Options::default());
        assert!(compiled.issues.is_empty(), "{:?}", compiled.issues);
        (kinds(&compiled.tracks[&SHIP]), compiled.tracks[&SHIP].legs.last().unwrap().mass_kg)
    };
    let instant = fly(em_mission::Flown::Instant);
    assert!((instant.1 - 1000.0 * (-1.0_f64 / 3.0).exp()).abs() < 1e-9);
    assert_eq!(fly(em_mission::Flown::Centered), instant);
}

/// An event inside a finite impulse's burn does not apply, and the track without the
/// impulse is the coast its burn started on.
#[test]
fn an_event_inside_a_finite_impulses_burn_is_refused() {
    use em_mission::replan::track_before;

    let system = system();
    let log = log_of([
        engined(1, SHIP, seconds(0.0)),
        impulse(2, seconds(3000.0), 1000.0, true, None),
        impulse(3, seconds(3100.0), 10.0, false, None),
    ]);
    let compiled = compile(&system, &log, &Options::default());
    assert_eq!(compiled.issues.len(), 1, "{:?}", compiled.issues);
    assert_eq!((compiled.issues[0].event, compiled.issues[0].reason.clone()), (EventId::from_u128(2 + 1), Reason::NotCoasting));
    let before = track_before(&compiled.tracks[&SHIP], EventId::from_u128(2), seconds(3000.0));
    assert_eq!(before.legs.len(), 1);
    assert_eq!(kinds(&before), [KeyframeKind::Deploy]);
    assert!(before.legs[0].end.is_none());
}

/// A finite impulse soon after deploy starts its burn at the deploy, and is planned
/// against the coast of no length before it.
#[test]
fn a_centered_burn_starts_no_earlier_than_its_coast() {
    use em_mission::replan::track_before;

    let system = system();
    let log = log_of([engined(1, SHIP, seconds(0.0)), impulse(2, seconds(100.0), 1000.0, true, None)]);
    let compiled = compile(&system, &log, &Options::default());
    assert!(compiled.issues.is_empty(), "{:?}", compiled.issues);
    let track = &compiled.tracks[&SHIP];
    assert_eq!(track.legs[1].start, seconds(0.0));
    let before = track_before(track, EventId::from_u128(2), seconds(100.0));
    assert_eq!(before.legs.len(), 1);
    assert!(before.local_state_at(seconds(100.0)).is_some());
}

/// Another burn that ends at an impulse's time stays in the track the impulse is planned
/// against, with the coast it ends on.
#[test]
fn the_track_before_an_impulse_keeps_a_burn_that_ends_at_its_time() {
    use em_mission::Motion;
    use em_mission::replan::track_before;

    let system = system();
    let log = log_of([
        deploy(1, SHIP, seconds(0.0), 1_000.0, LEO_RADIUS),
        event(2, SHIP, seconds(100.0), EventKind::Burn {
            direction: DVec3::X,
            frame: BurnFrame::Orbital,
            thrust_n: 1_000.0,
            exhaust_velocity_m_s: 3_000.0,
            duration: TimeDelta::from_seconds(600.0),
        }),
        prograde(3, SHIP, seconds(700.0), 10.0),
    ]);
    let compiled = compile(&system, &log, &Options::default());
    assert!(compiled.issues.is_empty(), "{:?}", compiled.issues);
    let before = track_before(&compiled.tracks[&SHIP], EventId::from_u128(3), seconds(700.0));
    assert_eq!(before.legs.len(), 3);
    assert!(matches!(before.legs[2].motion, Motion::Coast { .. }) && before.legs[2].end.is_none());
}

/// Tracks carried on from any instant, with the later events applied again, are the tracks
/// a whole compile gives: through a burn, a separation, a docking, a refused event and a
/// sphere crossing.
#[test]
fn a_compile_carried_on_from_any_instant_matches_a_whole_one() {
    use em_mission::{compile_after, Compiled};

    let system = system();
    let options = Options::default();
    let other = CraftId::from_u128(20);
    let tug = CraftId::from_u128(21);
    // A burn of 425 s for 1000 m/s, centered on 3000 s.
    let centered = |delta_v: f64| event(10, tug, seconds(3_000.0), EventKind::Impulse {
        delta_v: DVec3::X * delta_v,
        frame: BurnFrame::Orbital,
        exhaust_velocity_m_s: None,
        flown: em_mission::Flown::Centered,
        goal: None,
        name: None,
    });
    let events = |escape: f64| {
        log_of([
            deploy(1, SHIP, seconds(0.0), 2_000.0, LEO_RADIUS),
            event(2, SHIP, seconds(100.0), EventKind::Burn {
                direction: DVec3::X,
                frame: BurnFrame::Orbital,
                thrust_n: 1_000.0,
                exhaust_velocity_m_s: 3_000.0,
                duration: TimeDelta::from_seconds(600.0),
            }),
            // Inside the burn, so it does not apply.
            prograde(3, SHIP, seconds(400.0), 5.0),
            separate(4, seconds(1_000.0), 1.0),
            event(5, PROBE, seconds(1_060.0), EventKind::Dock { target: SHIP }),
            prograde(6, SHIP, seconds(5_000.0), escape),
            deploy(7, other, seconds(200.0), 500.0, 7.2e6),
            prograde(8, other, seconds(900.0), 30.0),
            engined(9, tug, seconds(0.0)),
            centered(1_000.0),
            prograde(11, tug, seconds(6_000.0), 5.0),
        ])
    };
    let same = |got: &Compiled, wanted: &Compiled, what: &str| {
        assert_eq!(got.issues, wanted.issues, "{what}");
        assert_eq!(got.tracks.keys().collect::<Vec<_>>(), wanted.tracks.keys().collect::<Vec<_>>(), "{what}");
        for (craft, wanted) in &wanted.tracks {
            let got = &got.tracks[craft];
            assert_eq!(got.end, wanted.end, "{what}");
            assert_eq!(got.legs.len(), wanted.legs.len(), "{what}");
            for (a, b) in got.legs.iter().zip(&wanted.legs) {
                assert!((a.start - b.start).to_seconds().abs() < 1e-3, "{what}: {:?} and {:?}", a.start, b.start);
                assert_eq!((a.end.is_some(), a.primary, a.mass_kg, a.propulsion), (b.end.is_some(), b.primary, b.mass_kg, b.propulsion), "{what}");
                let at = b.start + TimeDelta::from_seconds(10.0);
                let (p, q) = (a.local_state_at(at).unwrap().0, b.local_state_at(at).unwrap().0);
                assert!((p - q).length() < 1.0, "{what}: {} m apart", (p - q).length());
            }
            let marks = |track: &em_mission::Track| track.keyframes.iter().map(|k| (k.kind, k.event)).collect::<Vec<_>>();
            assert_eq!(marks(got), marks(wanted), "{what}");
        }
    };

    let log = events(3_500.0);
    let whole = compile(&system, &log, &options);
    assert_eq!(whole.issues.len(), 1);
    let exit = whole.tracks[&SHIP].keyframes.iter().find(|k| matches!(k.kind, KeyframeKind::SoiExit(_))).expect("it leaves Earth");
    let family: std::collections::BTreeSet<CraftId> = [SHIP, PROBE, other, tug].into();
    let after_exit = (exit.time - seconds(0.0)).to_seconds() + 1_000.0;
    for from in [-10.0, 0.0, 50.0, 100.0, 400.0, 700.0, 1_000.0, 1_030.0, 1_060.0, 2_900.0, 3_000.0, 3_100.0, 5_000.0, 6_000.0, after_exit] {
        let carried = compile_after(&system, &log, &options, &family, &whole, seconds(from));
        same(&carried, &whole, &format!("from {from} s"));
    }

    // A later event changes: the tracks before it carry on into the new log's.
    let changed = events(1_000.0);
    let carried = compile_after(&system, &changed, &options, &log.family(SHIP), &whole, seconds(5_000.0));
    let wanted = compile(&system, &changed, &options);
    assert!(!wanted.tracks[&SHIP].keyframes.iter().any(|k| matches!(k.kind, KeyframeKind::SoiExit(_))));
    for craft in [SHIP, PROBE] {
        let part = |compiled: &Compiled| Compiled {
            tracks: [(craft, compiled.tracks[&craft].clone())].into(),
            issues: compiled.issues.clone(),
        };
        same(&part(&carried), &part(&wanted), "after a change");
    }

    // A centered burn starts before its impulse's time. Changing the impulse, moving it
    // later and deleting it each take the old burn out.
    let part = |compiled: &Compiled| Compiled { tracks: [(tug, compiled.tracks[&tug].clone())].into(), issues: Vec::new() };
    let mut edited = log.clone();
    edited.overwrite(centered(400.0));
    let mut later = log.clone();
    later.overwrite(Event { time: seconds(4_500.0), ..centered(1_000.0) });
    let mut deleted = log.clone();
    deleted.remove(EventId::from_u128(10));
    for (changed, what) in [(edited, "edited"), (later, "moved later"), (deleted, "deleted")] {
        let carried = compile_after(&system, &changed, &options, &log.family(tug), &whole, seconds(3_000.0));
        assert!(carried.issues.is_empty(), "{what}: {:?}", carried.issues);
        same(&part(&carried), &part(&compile(&system, &changed, &options)), what);
    }
}

/// Replanning from a changed impulse on gives what replanning everything gives, with a
/// centered burn first: the impulses after it are planned against its new burn.
#[test]
fn replanning_after_a_change_matches_replanning_everything() {
    use em_mission::replan::{self, Base};
    use em_mission::{BurnPlace, Flown, Goal};

    let system = system();
    let options = Options::default();
    let raise = |altitude_m: f64| Goal::Apoapsis { at: BurnPlace::Time, altitude_m };
    let round = |altitude_m: f64| Goal::Periapsis { at: BurnPlace::Apoapsis, altitude_m };
    let planned = |id: u128, log: &MissionLog, at: f64, goal: Goal, flown: Flown| {
        let flown_so_far = compile(&system, log, &options);
        let base = Base { track: &flown_so_far.tracks[&SHIP], from: seconds(at), at_time: seconds(at) };
        let found = replan::impulse(&system, &base, &goal, None).unwrap();
        event(id, SHIP, found.time, EventKind::Impulse {
            delta_v: found.delta_v,
            frame: found.frame,
            exhaust_velocity_m_s: None,
            flown,
            goal: Some(goal),
            name: None,
        })
    };
    let mut log = log_of([engined(1, SHIP, seconds(0.0))]);
    let first = planned(2, &log, 3_000.0, raise(1_500.0e3), Flown::Centered);
    log.insert(first.clone());
    let second = planned(3, &log, 3_500.0, round(1_000.0e3), Flown::Instant);
    log.insert(second);
    // An instant plan flown as a burn misses a little, so the second settles first.
    replan::replan(&system, &mut log, &options, SHIP);
    assert!(replan::replan(&system, &mut log, &options, SHIP).is_empty());
    let previous = compile(&system, &log, &options);

    let EventKind::Impulse { delta_v, frame, exhaust_velocity_m_s, flown, name, .. } = first.kind.clone() else { panic!() };
    let retargeted = Event {
        kind: EventKind::Impulse { delta_v, frame, exhaust_velocity_m_s, flown, goal: Some(raise(2_500.0e3)), name },
        ..first
    };
    let (mut everything, mut after) = (log.clone(), log.clone());
    everything.overwrite(retargeted.clone());
    after.overwrite(retargeted);
    let wanted = replan::replan(&system, &mut everything, &options, SHIP);
    let got = replan::replan_after(&system, &mut after, &options, SHIP, Some((&previous, seconds(3_000.0))));
    assert_eq!(wanted.len(), 2);
    assert_eq!(got.len(), wanted.len());
    for (a, b) in got.iter().zip(&wanted) {
        let (EventKind::Impulse { delta_v: p, .. }, EventKind::Impulse { delta_v: q, .. }) = (&a.kind, &b.kind) else { panic!() };
        assert_eq!(a.id, b.id);
        assert!((a.time - b.time).to_seconds().abs() < 1e-3 && (*p - *q).length() < 1e-3, "{a:?} and {b:?}");
    }
}

/// An impulse with a goal is planned against the track without it when another impulse
/// sits at the same instant.
#[test]
fn an_impulse_sharing_its_instant_is_planned_again_as_it_is() {
    use em_mission::replan::{self, Base};
    use em_mission::{BurnPlace, Goal};

    let system = system();
    let options = Options::default();
    let mut log = log_of([deploy(1, SHIP, seconds(0.0), 1_000.0, LEO_RADIUS)]);
    let parked = compile(&system, &log, &options);
    let goal = Goal::Apoapsis { at: BurnPlace::Time, altitude_m: 2_000.0e3 };
    let base = Base { track: &parked.tracks[&SHIP], from: seconds(600.0), at_time: seconds(600.0) };
    let found = replan::impulse(&system, &base, &goal, None).unwrap();
    log.insert(event(2, SHIP, found.time, EventKind::Impulse {
        delta_v: found.delta_v,
        frame: found.frame,
        exhaust_velocity_m_s: None,
        flown: em_mission::Flown::Instant,
        goal: Some(goal),
        name: None,
    }));
    log.insert(prograde(3, SHIP, found.time, 50.0));
    assert!(replan::replan(&system, &mut log, &options, SHIP).is_empty());
}

/// A plane goal with a plane to measure from sets the inclination to it, at a node of that
/// plane and away from one, by the smaller of the two turns that do.
#[test]
fn a_plane_goal_sets_the_inclination_to_a_plane() {
    use em_mission::replan::{self, Base};
    use em_mission::{Goal, Plane, PlanePlace};
    use em_sim::flight::maneuver;

    let system = system();
    let options = Options::default();
    let orbit = OrbitElements::circular(LEO_RADIUS, 40.0);
    let log = log_of([event(1, SHIP, seconds(0.0), EventKind::Deploy {
        name: "Ship".into(),
        mass_kg: 1_000.0,
        propulsion: None,
        primary: "Earth".into(),
        orbit,
    })]);
    let track = &compile(&system, &log, &options).tracks[&SHIP];
    let after = |plane: Plane, at: PlanePlace, angle_deg: f64| {
        let base = Base { track, from: seconds(700.0), at_time: seconds(700.0) };
        let goal = Goal::Plane { at, angle_deg, inclination_to: Some(plane), opposite_altitude_m: None };
        let found = replan::impulse(&system, &base, &goal, None).unwrap();
        let shape = maneuver::shape_after(track, found.time, found.delta_v, found.frame).unwrap();
        let pole = replan::pole_of(&system, track, found.time, plane).unwrap();
        let before = maneuver::shape_after(track, found.time, DVec3::ZERO, BurnFrame::Orbital).unwrap();
        (shape.normal.angle_between(pole).to_degrees(), before.normal.angle_between(shape.normal).to_degrees())
    };
    for plane in [Plane::Ecliptic, Plane::Equator] {
        for wanted in [0.0, 10.0, 40.0, 97.0, 180.0] {
            let (got, _) = after(plane, PlanePlace::AscendingNode, wanted);
            assert!((got - wanted).abs() < 1e-6, "{plane:?}: {got} for {wanted}");
        }
        // Away from a node the latitude is the least inclination there is.
        let (got, turn) = after(plane, PlanePlace::Time, 60.0);
        assert!((got - 60.0).abs() < 1e-6 && turn < 45.0, "{got} after a turn of {turn}");
        let (least, _) = after(plane, PlanePlace::Time, 0.0);
        assert!(least > 1.0 && least < 40.0, "{least}");
    }
}

/// Circularizing at an altitude burns where the craft passes it, on the passage nearest
/// the time asked for, and has no answer for an altitude the orbit does not reach.
#[test]
fn circularizing_at_an_altitude_burns_where_the_craft_passes_it() {
    use em_mission::replan::{self, Base};
    use em_mission::{BurnPlace, Goal};
    use em_sim::flight::maneuver;

    let system = system();
    let options = Options::default();
    // Raised to an orbit from about 400 km to about 2100 km.
    let log = log_of([deploy(1, SHIP, seconds(0.0), 1_000.0, LEO_RADIUS), prograde(2, SHIP, seconds(100.0), 400.0)]);
    let track = &compile(&system, &log, &options).tracks[&SHIP];
    let surface = replan::surface_radius(&system, track, seconds(200.0)).unwrap();
    let period = track.legs.last().unwrap().period().unwrap().to_seconds();
    let at = |altitude_m: f64, at_time: f64| {
        let base = Base { track, from: seconds(200.0), at_time: seconds(at_time) };
        let goal = Goal::Circularize { at: BurnPlace::Altitude { altitude_m } };
        replan::impulse(&system, &base, &goal, None)
    };

    let up = at(1.0e6, 200.0).unwrap();
    let (position, velocity) = track.local_state_at(up.time).unwrap();
    assert!((position.length() - surface - 1.0e6).abs() < 1.0);
    assert!(position.dot(velocity) > 0.0);
    let after = maneuver::shape_after(track, up.time, up.delta_v, up.frame).unwrap();
    assert!((after.periapsis_m - surface - 1.0e6).abs() < 1.0);
    assert!((after.apoapsis_m.unwrap() - surface - 1.0e6).abs() < 1.0);

    // Asked for late in the revolution, it is the passage on the way down.
    let down = at(1.0e6, 200.0 + 0.9 * period).unwrap();
    let (position, velocity) = track.local_state_at(down.time).unwrap();
    assert!((position.length() - surface - 1.0e6).abs() < 1.0);
    assert!(position.dot(velocity) < 0.0 && down.time > up.time);

    assert!(at(5.0e6, 200.0).is_none());
    assert!(at(1.0e5, 200.0).is_none());
}
