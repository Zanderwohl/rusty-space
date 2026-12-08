//! Creating a craft and editing where it starts: the Craft window, shown while the draft
//! event in [`Missions`] is a deploy. The track recompiles from the draft as it is edited.

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use em_foundations::time::Instant;
use em_mission::{CraftId, Event, EventId, EventKind, OrbitElements, Reason, install};
use em_sim::system::System;

use super::maneuver::REFUSED_COLOR;
use crate::gui::planetarium::{FocusedBodyState, MissionClockSettings, format_sim_time_for_mode};
use crate::missions::Missions;
use crate::sim::SimTime;
use crate::sim::world::SimSystem;

const NEW_CRAFT_MASS_KG: f64 = 1_000.0;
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

/// Start a draft deploy of a new craft at `now`. `false` when there is no body to put it
/// about.
pub fn draft_new_craft(
    missions: &mut Missions,
    system: &System,
    focused: &FocusedBodyState,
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
            name: format!("Craft {}", missions.tracks().len() + 1),
            mass_kg: NEW_CRAFT_MASS_KG,
            primary,
            orbit: OrbitElements::circular(radius + altitude, 0.0),
        },
    };
    missions.draft_new(event);
    true
}

fn reason_text(reason: &Reason) -> String {
    match reason {
        Reason::CraftExists => "A craft with this id already exists".into(),
        Reason::UnknownBody(body) => format!("No body named {body}"),
        Reason::InvalidOrbit => "Not an orbit".into(),
        Reason::OutsideSphere => "Outside the body's sphere of influence".into(),
        Reason::InvalidMass => "Mass must be positive and under 1e9 kg".into(),
        other => format!("{other:?}"),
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
    let EventKind::Deploy { name, mass_kg, primary, orbit } = &draft.kind else { return };
    let system = &system.0;
    let (mut name, mut mass_kg, mut primary, mut orbit) = (name.clone(), *mass_kg, primary.clone(), *orbit);
    let mut time = draft.time;
    let radius = system.by_name(&primary).map_or(0.0, |body| system.radius(body));
    let display = |id: &str| {
        system.by_name(id).map_or(id.to_string(), |body| system.info(body).display_name().to_string())
    };
    let refused = missions.issues().iter().find(|issue| issue.event == draft.id).map(|issue| reason_text(&issue.reason));

    let (mut done, mut delete) = (false, false);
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
                ui.label("Periapsis");
                ui.add(egui::DragValue::new(&mut periapsis).speed(10.0).range(lowest..=f64::MAX).suffix(" km"));
                ui.end_row();
                ui.label("Apoapsis");
                ui.add(egui::DragValue::new(&mut apoapsis).speed(10.0).range(lowest..=f64::MAX).suffix(" km"));
                ui.end_row();
                if (periapsis, apoapsis) != before && periapsis.is_finite() && apoapsis.is_finite() {
                    // Whichever was moved past the other becomes the other.
                    let low = radius + periapsis.min(apoapsis) * 1_000.0;
                    let high = radius + periapsis.max(apoapsis) * 1_000.0;
                    orbit.semi_major_axis = 0.5 * (low + high);
                    orbit.eccentricity = (high - low) / (high + low);
                }
            } else {
                ui.label("Semi-major axis");
                ui.add(egui::DragValue::new(&mut orbit.semi_major_axis).speed(1_000.0).suffix(" m"));
                ui.end_row();
                ui.label("Eccentricity");
                ui.add(egui::DragValue::new(&mut orbit.eccentricity).speed(0.001));
                ui.end_row();
            }

            let angle = |ui: &mut egui::Ui, label: &str, value: &mut f64, range| {
                ui.label(label);
                ui.add(egui::DragValue::new(value).speed(0.5).range(range).suffix("°"));
                ui.end_row();
            };
            angle(ui, "Inclination", &mut orbit.inclination_deg, 0.0..=180.0);
            angle(ui, "Ascending node", &mut orbit.longitude_of_ascending_node_deg, -360.0..=360.0);
            angle(ui, "Periapsis argument", &mut orbit.argument_of_periapsis_deg, -360.0..=360.0);
            angle(ui, "True anomaly", &mut orbit.true_anomaly_deg, -360.0..=360.0);

            ui.label("Time");
            ui.horizontal(|ui| {
                ui.label(format_sim_time_for_mode(clock.mode, time));
                if ui.add_enabled(time != sim_time.time, egui::Button::new("Now")).clicked() {
                    time = sim_time.time;
                }
            });
            ui.end_row();
        });
        ui.horizontal(|ui| {
            done = ui.button("Done").clicked();
            delete = ui.button("Delete").clicked();
        });
    });

    // A body change keeps the altitudes, not the radii, so the craft is not put inside a
    // larger body or far outside a smaller one's sphere.
    if let EventKind::Deploy { primary: before, .. } = &draft.kind
        && *before != primary
    {
        let new_radius = system.by_name(&primary).map_or(radius, |body| system.radius(body));
        let (a, e) = (orbit.semi_major_axis, orbit.eccentricity);
        if a > 0.0 && e < 1.0 {
            let (low, high) = (a * (1.0 - e) - radius + new_radius, a * (1.0 + e) - radius + new_radius);
            orbit.semi_major_axis = 0.5 * (low + high);
            orbit.eccentricity = (high - low) / (high + low);
        }
    }

    let kind = EventKind::Deploy { name, mass_kg, primary, orbit };
    let edited = Event { time, kind, ..draft.clone() };
    if edited != draft
        && edited.is_finite()
        && let Some(event) = missions.edit_draft()
    {
        *event = edited;
    }
    if delete {
        missions.delete_event(draft.id);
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
        assert!(draft_new_craft(&mut missions, &system, &focused, Instant::J2000));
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
}
