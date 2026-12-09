//! Creating a craft and editing where it starts: the Craft window, shown while the draft
//! event in [`Missions`] is a deploy. The track recompiles from the draft as it is edited.

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use em_foundations::time::Instant;
use em_foundations::kepler::state;
use em_mission::{CraftId, Event, EventId, EventKind, OrbitElements, Plane, Propulsion, Reason, install};
use em_sim::system::System;

use super::maneuver::REFUSED_COLOR;
use crate::gui::planetarium::{FocusedBodyState, MissionClockSettings, format_sim_time_for_mode};
use crate::gui::settings::OrientationReference;
use crate::missions::Missions;
use crate::sim::SimTime;
use crate::sim::world::SimSystem;

const NEW_CRAFT_MASS_KG: f64 = 1_000.0;
/// An engine switched on starts as a storable-propellant stage: this share of the craft dry,
/// which with this exhaust velocity gives about 2.9 km/s.
const NEW_DRY_SHARE: f64 = 0.4;
const NEW_EXHAUST_VELOCITY_M_S: f64 = 3_200.0;
const NEW_THRUST_N: f64 = 2_000.0;
/// A new craft starts in a circular orbit this far above the surface, as a fraction of the
/// body's radius, and no lower than [`MIN_NEW_ALTITUDE_M`].
const NEW_ALTITUDE_RADII: f64 = 0.05;
const MIN_NEW_ALTITUDE_M: f64 = 100_000.0;

/// The body a new craft is put about: the focused body, or the body a focused craft is
/// orbiting at `now`, or the first major body.
fn new_craft_primary(
    system: &System,
    missions: &Missions,
    focused: &FocusedBodyState,
    now: Instant,
) -> Option<String> {
    let focused = focused.current_body_id.as_deref();
    let of_craft = missions
        .tracks()
        .values()
        .find(|track| Some(install::body_name(track.craft).as_str()) == focused)
        .and_then(|track| track.leg_at(now).or(track.legs.last()))
        .and_then(|leg| system.index_of(leg.primary));
    let body = of_craft
        .or_else(|| focused.and_then(|id| system.by_name(id)).filter(|&body| !install::is_craft(system, body)))
        .or_else(|| system.indices().find(|&body| system.is_major(body) && !install::is_craft(system, body)))?;
    Some(system.name(body).to_string())
}

/// The same orbit about `primary` with its angles measured from `plane`. `None` when the
/// elements describe no orbit.
fn measured_from(system: &System, primary: &str, orbit: OrbitElements, plane: Plane) -> Option<OrbitElements> {
    let body = system.by_name(primary)?;
    let mu = system.gravitational_constant() * system.mass(body);
    let (position, velocity) = state::to_state(mu, &state::Elements {
        semi_major_axis: orbit.semi_major_axis,
        eccentricity: orbit.eccentricity,
        inclination: orbit.inclination_deg.to_radians(),
        longitude_of_ascending_node: orbit.longitude_of_ascending_node_deg.to_radians(),
        argument_of_periapsis: orbit.argument_of_periapsis_deg.to_radians(),
        true_anomaly: orbit.true_anomaly_deg.to_radians(),
    })?;
    let turn = plane.to_ecliptic(system, body).inverse() * orbit.plane.to_ecliptic(system, body);
    let turned = state::from_state(mu, turn * position, turn * velocity)?;
    // The size and shape are kept as entered: a round trip through a state would drift.
    Some(OrbitElements {
        plane,
        inclination_deg: turned.inclination.to_degrees(),
        longitude_of_ascending_node_deg: turned.longitude_of_ascending_node.to_degrees(),
        argument_of_periapsis_deg: turned.argument_of_periapsis.to_degrees(),
        true_anomaly_deg: turned.true_anomaly.to_degrees(),
        ..orbit
    })
}

/// Start a draft deploy of a new craft at `now`, with its angles measured as `orientation`
/// says. `false` when there is no body to put it about.
pub fn draft_new_craft(
    missions: &mut Missions,
    system: &System,
    focused: &FocusedBodyState,
    orientation: OrientationReference,
    now: Instant,
) -> bool {
    let Some(primary) = new_craft_primary(system, missions, focused, now) else { return false };
    let radius = system.by_name(&primary).map_or(0.0, |body| system.radius(body));
    let altitude = (radius * NEW_ALTITUDE_RADII).max(MIN_NEW_ALTITUDE_M);
    let event = Event {
        id: EventId::new(),
        author: missions.author(),
        craft: CraftId::new(),
        time: now,
        kind: EventKind::Deploy {
            name: new_craft_name(missions),
            mass_kg: NEW_CRAFT_MASS_KG,
            propulsion: None,
            primary,
            orbit: OrbitElements {
                plane: match orientation {
                    OrientationReference::Primary => Plane::Equator,
                    OrientationReference::Parent => Plane::ParentEquator,
                    OrientationReference::Ecliptic => Plane::Ecliptic,
                },
                ..OrbitElements::circular(radius + altitude, 0.0)
            },
        },
    };
    missions.draft_new(event);
    true
}

/// "Craft N" for the lowest N no craft has.
fn new_craft_name(missions: &Missions) -> String {
    (1..)
        .map(|n| format!("Craft {n}"))
        .find(|name| missions.tracks().values().all(|track| track.name != *name))
        .expect("an unbounded range")
}

fn reason_text(reason: &Reason) -> String {
    match reason {
        Reason::CraftExists => "A craft with this id already exists".into(),
        Reason::UnknownBody(body) => format!("No body named {body}"),
        Reason::InvalidOrbit => "Not an orbit".into(),
        Reason::OutsideSphere => "Outside the body's sphere of influence".into(),
        Reason::InvalidMass => "Mass must be positive and under 1e9 kg".into(),
        Reason::DegenerateState => "No orbit from this state".into(),
        _ => "Cannot be deployed".into(),
    }
}

/// Bodies a craft can be deployed about, by id, with `current` always among them.
fn primaries(system: &System, current: &str) -> Vec<String> {
    let mut bodies: Vec<String> = system
        .indices()
        .filter(|&body| system.is_major(body) && !install::is_craft(system, body))
        .map(|body| system.name(body).to_string())
        .collect();
    if !bodies.iter().any(|body| body == current) {
        bodies.insert(0, current.to_string());
    }
    bodies
}

pub fn deploy_window(
    mut contexts: EguiContexts,
    mut missions: ResMut<Missions>,
    system: Res<SimSystem>,
    sim_time: Res<SimTime>,
    clock: Res<MissionClockSettings>,
) {
    let Ok(ctx) = contexts.ctx_mut() else { return };
    let Some(draft) = missions.draft().cloned() else { return };
    let EventKind::Deploy { name, mass_kg, propulsion, primary, orbit } = &draft.kind else { return };
    let mut propulsion = *propulsion;
    let system = &system.0;
    let (mut name, mut mass_kg, mut primary, mut orbit) = (name.clone(), *mass_kg, primary.clone(), *orbit);
    let mut time = draft.time;
    let radius = system.by_name(&primary).map_or(0.0, |body| system.radius(body));
    let display = |id: &str| {
        system.by_name(id).map_or(id.to_string(), |body| system.info(body).display_name().to_string())
    };
    let refused = missions.issues().iter().find(|issue| issue.event == draft.id).map(|issue| reason_text(&issue.reason));

    // Moved past one of the craft's other events, the deploy would leave it with no craft.
    let first_other = missions
        .log()
        .for_craft(draft.craft)
        .find(|event| !missions.is_editing(event.id))
        .map(|event| event.time);
    let can_move_to_now = time != sim_time.time && first_other.is_none_or(|first| sim_time.time <= first);

    let (mut done, mut cancel, mut delete) = (false, false, false);
    egui::Window::new("Craft").default_width(260.0).show(ctx, |ui| {
        if let Some(refused) = &refused {
            ui.colored_label(REFUSED_COLOR, refused);
        }
        egui::Grid::new("deploy").num_columns(2).show(ui, |ui| {
            ui.label("Name");
            ui.text_edit_singleline(&mut name);
            ui.end_row();

            ui.label("Mass");
            ui.add(egui::DragValue::new(&mut mass_kg).speed(10.0).range(1.0..=9.9e8).suffix(" kg"));
            ui.end_row();

            ui.label("Engine");
            let mut has_engine = propulsion.is_some();
            ui.checkbox(&mut has_engine, "");
            ui.end_row();
            match (has_engine, &mut propulsion) {
                (true, None) => {
                    propulsion = Some(Propulsion {
                        dry_mass_kg: NEW_DRY_SHARE * mass_kg,
                        exhaust_velocity_m_s: NEW_EXHAUST_VELOCITY_M_S,
                        thrust_n: NEW_THRUST_N,
                    });
                }
                (false, Some(_)) => propulsion = None,
                _ => {}
            }
            if let Some(propulsion) = &mut propulsion {
                // The dry mass cannot be more than the craft.
                propulsion.dry_mass_kg = propulsion.dry_mass_kg.min(mass_kg);
                ui.label("Dry mass");
                ui.add(egui::DragValue::new(&mut propulsion.dry_mass_kg).speed(10.0).range(0.0..=mass_kg).suffix(" kg"));
                ui.end_row();

                ui.label("Exhaust velocity");
                let exhaust = egui::DragValue::new(&mut propulsion.exhaust_velocity_m_s).speed(10.0).suffix(" m/s");
                ui.add(exhaust.range(1.0..=3.0e8));
                ui.end_row();

                ui.label("Thrust");
                ui.add(egui::DragValue::new(&mut propulsion.thrust_n).speed(10.0).range(1e-3..=1.0e9).suffix(" N"));
                ui.end_row();

                ui.label("ΔV");
                let delta_v = propulsion.exhaust_velocity_m_s * (mass_kg / propulsion.dry_mass_kg).ln();
                ui.label(if delta_v.is_finite() { format!("{delta_v:.0} m/s") } else { "—".to_string() });
                ui.end_row();

                ui.label("Acceleration");
                let (full, empty) = (propulsion.thrust_n / mass_kg, propulsion.thrust_n / propulsion.dry_mass_kg);
                ui.label(match empty.is_finite() {
                    true => format!("{full:.3} to {empty:.3} m/s²"),
                    false => format!("{full:.3} m/s²"),
                });
                ui.end_row();
            }

            ui.label("Primary");
            egui::ComboBox::from_id_salt("deploy_primary").selected_text(display(&primary)).show_ui(ui, |ui| {
                for body in primaries(system, &primary) {
                    let label = display(&body);
                    ui.selectable_value(&mut primary, body, label);
                }
            });
            ui.end_row();

            // Altitudes describe a closed orbit only.
            if orbit.semi_major_axis > 0.0 && orbit.eccentricity < 1.0 {
                let to_km = |r: f64| (r - radius) / 1_000.0;
                let mut periapsis = to_km(orbit.semi_major_axis * (1.0 - orbit.eccentricity));
                let mut apoapsis = to_km(orbit.semi_major_axis * (1.0 + orbit.eccentricity));
                let before = (periapsis, apoapsis);
                let lowest = 1.0 - radius / 1_000.0;
                // Each stops at the other. Swapping them mid-drag or mid-number would put
                // the value being entered into the other field.
                ui.label("Periapsis");
                ui.add(egui::DragValue::new(&mut periapsis).speed(10.0).range(lowest..=before.1).suffix(" km"));
                ui.end_row();
                ui.label("Apoapsis");
                ui.add(egui::DragValue::new(&mut apoapsis).speed(10.0).range(before.0..=f64::MAX).suffix(" km"));
                ui.end_row();
                if (periapsis, apoapsis) != before && periapsis.is_finite() && apoapsis.is_finite() {
                    let low = radius + periapsis.min(apoapsis) * 1_000.0;
                    let high = radius + periapsis.max(apoapsis) * 1_000.0;
                    orbit.semi_major_axis = 0.5 * (low + high);
                    orbit.eccentricity = (high - low) / (high + low);
                }
            } else {
                ui.label("Semi-major axis");
                ui.add(
                    egui::DragValue::new(&mut orbit.semi_major_axis)
                        .speed(1_000.0)
                        .range(f64::MIN..=-1.0)
                        .clamp_existing_to_range(false)
                        .suffix(" m"),
                );
                ui.end_row();
                ui.label("Eccentricity");
                ui.add(
                    egui::DragValue::new(&mut orbit.eccentricity)
                        .speed(0.001)
                        .range(1.000_001..=1.0e3)
                        .clamp_existing_to_range(false),
                );
                ui.end_row();
            }

            ui.label("Plane");
            let mut plane = orbit.plane;
            let parent = system
                .by_name(&primary)
                .and_then(|body| system.parent(body))
                .map(|body| format!("{} equator", system.info(body).display_name()));
            // About a body that orbits nothing the two equators are the same plane, and
            // only one is offered.
            if parent.is_none() && plane == Plane::ParentEquator {
                plane = Plane::Equator;
                orbit.plane = Plane::Equator;
            }
            ui.horizontal(|ui| {
                ui.selectable_value(&mut plane, Plane::Equator, "Equator");
                // A body that orbits nothing has no other equator to offer.
                if let Some(parent) = parent {
                    ui.selectable_value(&mut plane, Plane::ParentEquator, parent);
                }
                ui.selectable_value(&mut plane, Plane::Ecliptic, "Ecliptic");
            });
            ui.end_row();
            if plane != orbit.plane
                && let Some(turned) = measured_from(system, &primary, orbit, plane)
            {
                orbit = turned;
            }

            let angle = |ui: &mut egui::Ui, label: &str, value: &mut f64, range| {
                ui.label(label);
                // A stored angle outside the range is left alone until it is edited.
                ui.add(
                    egui::DragValue::new(value)
                        .speed(0.5)
                        .range(range)
                        .clamp_existing_to_range(false)
                        .suffix("°"),
                );
                ui.end_row();
            };
            angle(ui, "Inclination", &mut orbit.inclination_deg, 0.0..=180.0);
            angle(ui, "Ascending node", &mut orbit.longitude_of_ascending_node_deg, -360.0..=360.0);
            angle(ui, "Periapsis argument", &mut orbit.argument_of_periapsis_deg, -360.0..=360.0);
            angle(ui, "True anomaly", &mut orbit.true_anomaly_deg, -360.0..=360.0);

            ui.label("Time");
            ui.horizontal(|ui| {
                ui.label(format_sim_time_for_mode(clock.mode, time));
                if ui.add_enabled(can_move_to_now, egui::Button::new("Now")).clicked() {
                    time = sim_time.time;
                }
            });
            ui.end_row();
        });
        ui.horizontal(|ui| {
            done = ui.add_enabled(refused.is_none(), egui::Button::new("Done")).clicked();
            cancel = ui.button("Cancel").clicked();
            delete = ui.button("Delete").clicked();
        });
    });

    // A body change keeps the altitudes, not the radii, so the craft is not put inside a
    // larger body or far outside a smaller one's sphere. An open orbit has one altitude.
    if let EventKind::Deploy { primary: before, .. } = &draft.kind
        && *before != primary
    {
        let new_radius = system.by_name(&primary).map_or(radius, |body| system.radius(body));
        let (a, e) = (orbit.semi_major_axis, orbit.eccentricity);
        if a > 0.0 && e < 1.0 {
            let (low, high) = (a * (1.0 - e) - radius + new_radius, a * (1.0 + e) - radius + new_radius);
            orbit.semi_major_axis = 0.5 * (low + high);
            orbit.eccentricity = (high - low) / (high + low);
        } else if a < 0.0 && e > 1.0 {
            orbit.semi_major_axis = (a * (1.0 - e) - radius + new_radius) / (1.0 - e);
        }
    }

    let kind = EventKind::Deploy { name, mass_kg, propulsion, primary, orbit };
    let edited = Event { time, kind, ..draft.clone() };
    if edited != draft
        && edited.is_finite()
        && let Some(event) = missions.edit_draft()
    {
        *event = edited;
    }
    if delete {
        missions.delete_event(draft.id);
    } else if cancel {
        missions.cancel_draft();
    } else if done {
        missions.commit_draft();
    }
}

#[cfg(test)]
mod tests {
    use bevy::ecs::system::RunSystemOnce;
    use em_sim::presets::soi_test;
    use em_sim::propagate;

    use super::*;
    use crate::missions::recompile_missions;

    /// A new craft has to apply as drafted, about the focused body, and deleting its
    /// deploy has to take its other events with it.
    #[test]
    fn a_new_craft_orbits_the_focused_body_and_its_deletion_takes_its_events() {
        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        propagate::evaluate_at(&mut system, Instant::J2000);
        let mut missions = Missions::default();
        let focused = FocusedBodyState { current_body_id: Some("Luna".into()), ..Default::default() };
        assert!(draft_new_craft(&mut missions, &system, &focused, OrientationReference::Primary, Instant::J2000));
        let draft = missions.draft().unwrap().clone();

        let mut world = World::new();
        world.insert_resource(SimSystem(system));
        world.insert_resource(missions);
        world.run_system_once(recompile_missions).unwrap();
        let mut missions = world.resource_mut::<Missions>();
        assert!(missions.issues().is_empty(), "{:?}", missions.issues());
        let track = &missions.tracks()[&draft.craft];
        assert_eq!(track.legs[0].primary, em_sim::id::BodyId::from_name("Luna"));

        missions.commit_draft();
        assert_eq!(missions.log().len(), 1);
        missions.insert_event(draft.craft, Instant::from_seconds_since_j2000(600.0), EventKind::End);
        assert!(missions.draft_existing(draft.id));
        let editing = missions.draft().unwrap().id;
        missions.delete_event(editing);
        assert!(missions.log().is_empty() && missions.draft().is_none());
    }

    fn compiled(system: System, missions: Missions) -> World {
        let mut world = World::new();
        world.insert_resource(SimSystem(system));
        world.insert_resource(missions);
        world.run_system_once(recompile_missions).unwrap();
        world
    }

    /// A deploy with no track has no row to reach it by, so one that does not apply must
    /// stay out of the log, and out of a save.
    #[test]
    fn a_refused_deploy_is_not_logged() {
        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        propagate::evaluate_at(&mut system, Instant::J2000);
        let mut missions = Missions::default();
        let focused = FocusedBodyState { current_body_id: Some("Luna".into()), ..Default::default() };
        assert!(draft_new_craft(&mut missions, &system, &focused, OrientationReference::Primary, Instant::J2000));
        if let EventKind::Deploy { orbit, .. } = &mut missions.edit_draft().unwrap().kind {
            orbit.semi_major_axis = 1.0e12;
        }

        let mut world = compiled(system, missions);
        let mut missions = world.resource_mut::<Missions>();
        assert!(missions.draft_refused_deploy());
        assert!(missions.log_to_save().is_empty() && !missions.has_unsaved());
        missions.mark_saved();
        assert!(missions.draft().is_some(), "a save leaves the refused draft open");
        missions.commit_draft();
        assert!(missions.log().is_empty() && missions.draft().is_none());
    }

    /// A craft being drafted is created by its own draft, so deleting some other craft's
    /// event must leave it.
    #[test]
    fn deleting_another_event_keeps_a_new_craft_draft() {
        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        propagate::evaluate_at(&mut system, Instant::J2000);
        let mut missions = Missions::default();
        let focused = FocusedBodyState { current_body_id: Some("Luna".into()), ..Default::default() };
        assert!(draft_new_craft(&mut missions, &system, &focused, OrientationReference::Primary, Instant::J2000));
        let first = missions.draft().unwrap().clone();
        missions.commit_draft();
        let end = missions.insert_event(first.craft, Instant::from_seconds_since_j2000(600.0), EventKind::End);

        assert!(draft_new_craft(&mut missions, &system, &focused, OrientationReference::Primary, Instant::J2000));
        let second = missions.draft().unwrap().id;
        missions.delete_event(end);
        assert_eq!(missions.draft().map(|draft| draft.id), Some(second));

        assert!(missions.draft_existing(first.id));
        assert!(missions.is_editing(first.id), "the logged id counts as the one being edited");
    }

    /// Changing the plane must change how the orbit is described and not the orbit.
    #[test]
    fn measuring_from_another_plane_keeps_the_orbit() {
        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        propagate::evaluate_at(&mut system, Instant::J2000);
        let earth = system.by_name("Earth").unwrap();
        let mu = system.gravitational_constant() * system.mass(earth);
        let state_of = |orbit: &OrbitElements| {
            let (position, velocity) = state::to_state(mu, &state::Elements {
                semi_major_axis: orbit.semi_major_axis,
                eccentricity: orbit.eccentricity,
                inclination: orbit.inclination_deg.to_radians(),
                longitude_of_ascending_node: orbit.longitude_of_ascending_node_deg.to_radians(),
                argument_of_periapsis: orbit.argument_of_periapsis_deg.to_radians(),
                true_anomaly: orbit.true_anomaly_deg.to_radians(),
            })
            .unwrap();
            let to_ecliptic = orbit.plane.to_ecliptic(&system, earth);
            (to_ecliptic * position, to_ecliptic * velocity)
        };
        let ecliptic = OrbitElements {
            eccentricity: 0.2,
            longitude_of_ascending_node_deg: 40.0,
            argument_of_periapsis_deg: 70.0,
            true_anomaly_deg: 25.0,
            ..OrbitElements::circular(8.0e6, 30.0)
        };
        let equatorial = measured_from(&system, "Earth", ecliptic, Plane::Equator).unwrap();
        assert!((equatorial.inclination_deg - ecliptic.inclination_deg).abs() > 1.0, "Earth has no tilt here");
        let (a, b) = (state_of(&ecliptic), state_of(&equatorial));
        assert!((a.0 - b.0).length() < 1e-3 && (a.1 - b.1).length() < 1e-6);

        // An equatorial orbit turns about the pole.
        let flat = OrbitElements { plane: Plane::Equator, ..OrbitElements::circular(8.0e6, 0.0) };
        let (position, velocity) = state_of(&flat);
        let pole = system.rotation(earth).unwrap().pole_axis();
        assert!(position.cross(velocity).normalize().dot(pole) > 1.0 - 1e-12);
    }
}
