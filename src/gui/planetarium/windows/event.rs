//! The menu at an instant of a craft's track, and the window for the keyframe last clicked.
//!
//! An authored event can be removed. A keyframe the rules produced (a sphere crossing, an
//! impact, a burn's end) has no event behind it and is shown read-only.

use bevy::math::DVec3;
use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use em_mission::{BurnFrame, CraftId, Event, EventId, EventKind};

use super::maneuver::{REFUSED_COLOR, can_add_node, new_impulse};
use crate::gui::planetarium::{MissionClockSettings, format_sim_time_for_mode};
use crate::missions::{Missions, SelectedKeyframe, TrackMenu};
use crate::sim::world::SimSystem;

/// Kinds with an editor: the Maneuver window for an impulse, the Craft window for a deploy.
pub(crate) fn has_editor(event: &Event) -> bool {
    matches!(event.kind, EventKind::Impulse { .. } | EventKind::Deploy { .. })
}

fn kind_name(kind: &EventKind) -> &'static str {
    match kind {
        EventKind::Deploy { .. } => "Deploy",
        EventKind::Impulse { .. } => "Impulse",
        EventKind::Burn { .. } => "Burn",
        EventKind::Separate { .. } => "Separation",
        EventKind::Dock { .. } => "Dock",
        EventKind::End => "End",
    }
}

pub fn track_menu(
    mut contexts: EguiContexts,
    mut menu: ResMut<TrackMenu>,
    mut missions: ResMut<Missions>,
    clock: Res<MissionClockSettings>,
) {
    let Ok(ctx) = contexts.ctx_mut() else { return };
    let Some(at) = &mut menu.0 else { return };
    let (craft, time) = (at.craft, at.time);
    let about_events = !at.events.is_empty();
    // An event can be removed, or replaced under a new id, while the menu is open.
    let events: Vec<Event> = at.events.iter().filter_map(|id| missions.event(*id)).cloned().collect();
    let track = missions.tracks().get(&craft);
    if track.is_none() || (about_events && events.is_empty()) {
        menu.0 = None;
        return;
    }
    let can_add = track.is_some_and(|track| can_add_node(track, time));
    let exists = track.is_some_and(|track| track.exists_at(time));

    enum Chosen {
        Edit(EventId),
        Delete(EventId),
        AddImpulse,
        End,
    }
    let mut chosen = None;
    let shown = egui::Area::new(egui::Id::new("track_menu"))
        .order(egui::Order::Foreground)
        .fixed_pos(egui::pos2(at.screen.x, at.screen.y))
        .constrain(true)
        .show(ctx, |ui| {
            egui::Frame::menu(ui.style()).show(ui, |ui| {
                ui.set_min_width(140.0);
                for (index, event) in events.iter().enumerate() {
                    if index > 0 {
                        ui.separator();
                    }
                    let when = format_sim_time_for_mode(clock.mode, event.time);
                    ui.weak(format!("{} {when}", kind_name(&event.kind)));
                    ui.push_id(index, |ui| {
                        if has_editor(event) && ui.button("Edit").clicked() {
                            chosen = Some(Chosen::Edit(event.id));
                        }
                        if ui.button("Delete").clicked() {
                            chosen = Some(Chosen::Delete(event.id));
                        }
                    });
                }
                if events.is_empty() {
                    ui.weak(format_sim_time_for_mode(clock.mode, time));
                    ui.separator();
                    if ui.add_enabled(can_add, egui::Button::new("Add maneuver")).clicked() {
                        chosen = Some(Chosen::AddImpulse);
                    }
                    if ui.add_enabled(exists, egui::Button::new("End craft")).clicked() {
                        chosen = Some(Chosen::End);
                    }
                }
            });
        });

    let pressed_outside = ctx.input(|input| {
        input.pointer.any_pressed()
            && input.pointer.interact_pos().is_some_and(|pointer| !shown.response.rect.contains(pointer))
    });
    let escaped = ctx.input(|input| input.key_pressed(egui::Key::Escape));
    let close = chosen.is_some() || escaped || (pressed_outside && at.fresh == 0);
    at.fresh = at.fresh.saturating_sub(1);

    match chosen {
        Some(Chosen::Edit(id)) => {
            missions.draft_existing(id);
        }
        Some(Chosen::Delete(id)) => missions.delete_event(id),
        Some(Chosen::AddImpulse) => {
            let node = new_impulse(&missions, craft, time, DVec3::ZERO, BurnFrame::Orbital);
            missions.draft_new(node);
        }
        Some(Chosen::End) => {
            missions.insert_event(craft, time, EventKind::End);
        }
        None => {}
    }
    if close {
        menu.0 = None;
    }
}

fn craft_name(missions: &Missions, craft: CraftId) -> String {
    missions.tracks().get(&craft).map_or_else(|| craft.to_string(), |track| track.name.clone())
}

fn row(ui: &mut egui::Ui, label: &str, value: String) {
    ui.label(label);
    ui.label(value);
    ui.end_row();
}

fn vector(v: DVec3, frame: BurnFrame) -> String {
    let frame = match frame {
        BurnFrame::Orbital => "orbital",
        BurnFrame::Inertial => "inertial",
    };
    format!("{:.1}, {:.1}, {:.1} ({frame})", v.x, v.y, v.z)
}

fn event_rows(ui: &mut egui::Ui, missions: &Missions, system: &em_sim::system::System, event: &Event) {
    match &event.kind {
        EventKind::Deploy { name, mass_kg, propulsion, primary, orbit } => {
            let primary = system
                .by_name(primary)
                .map_or(primary.clone(), |body| system.info(body).display_name().to_string());
            row(ui, "Name", name.clone());
            row(ui, "Mass", format!("{mass_kg:.0} kg"));
            if let Some(propulsion) = propulsion {
                row(ui, "Dry mass", format!("{:.0} kg", propulsion.dry_mass_kg));
                row(ui, "Exhaust velocity", format!("{:.0} m/s", propulsion.exhaust_velocity_m_s));
                row(ui, "Thrust", format!("{:.1} N", propulsion.thrust_n));
            }
            row(ui, "Primary", primary);
            row(ui, "Semi-major axis", format!("{:.1} km", orbit.semi_major_axis / 1_000.0));
            row(ui, "Eccentricity", format!("{:.4}", orbit.eccentricity));
            let plane = match orbit.plane {
                em_mission::Plane::Ecliptic => "Ecliptic",
                em_mission::Plane::Equator => "Equator",
                em_mission::Plane::ParentEquator => "Equator of the primary's primary",
            };
            row(ui, "Plane", plane.to_string());
            row(ui, "Inclination", format!("{:.2}°", orbit.inclination_deg));
        }
        EventKind::Impulse { delta_v, frame, .. } => {
            row(ui, "ΔV", format!("{:.1} m/s", delta_v.length()));
            row(ui, "Components", vector(*delta_v, *frame));
        }
        EventKind::Burn { direction, frame, thrust_n, exhaust_velocity_m_s, duration } => {
            row(ui, "Thrust", format!("{thrust_n:.0} N"));
            row(ui, "Exhaust velocity", format!("{exhaust_velocity_m_s:.0} m/s"));
            row(ui, "Duration", format!("{:.1} s", duration.to_seconds()));
            row(ui, "Direction", vector(*direction, *frame));
        }
        EventKind::Separate { name, mass_kg, delta_v, frame, .. } => {
            row(ui, "Releases", name.clone());
            row(ui, "Mass", format!("{mass_kg:.0} kg"));
            row(ui, "ΔV", vector(*delta_v, *frame));
        }
        EventKind::Dock { target } => row(ui, "With", craft_name(missions, *target)),
        EventKind::End => {}
    }
}

/// Shows the keyframe last clicked on the timeline. An event with an editor is shown
/// there instead, while it is being edited.
pub fn event_window(
    mut contexts: EguiContexts,
    mut selected: ResMut<SelectedKeyframe>,
    mut missions: ResMut<Missions>,
    system: Res<SimSystem>,
    clock: Res<MissionClockSettings>,
) {
    let Ok(ctx) = contexts.ctx_mut() else { return };
    let Some(keyframe) = selected.0 else { return };
    let event = keyframe.event.and_then(|id| missions.event(id)).cloned();
    // What was clicked may be gone: its event removed, its craft deleted, or, for a
    // keyframe the rules produced, the edit that caused it undone.
    let still_there = missions.tracks().get(&keyframe.craft).is_some_and(|track| match keyframe.event {
        Some(_) => event.is_some(),
        None => track.keyframes.iter().any(|k| k.time == keyframe.time && k.event.is_none()),
    });
    if !still_there {
        selected.0 = None;
        return;
    }
    let editing = keyframe.event.is_some_and(|id| missions.is_editing(id));
    if editing && event.as_ref().is_some_and(has_editor) {
        return;
    }

    let mut open = true;
    let (mut edit, mut delete) = (false, false);
    egui::Window::new("Event").open(&mut open).default_width(240.0).show(ctx, |ui| {
        ui.strong(keyframe.name);
        egui::Grid::new("event_details").num_columns(2).show(ui, |ui| {
            row(ui, "Craft", craft_name(&missions, keyframe.craft));
            row(ui, "Time", format_sim_time_for_mode(clock.mode, keyframe.time));
            if let Some(event) = &event {
                // A keyframe on one craft can come from an event on another: the craft a
                // separation released, or the one a docking joined.
                if event.craft != keyframe.craft {
                    row(ui, "From", craft_name(&missions, event.craft));
                }
                if !missions.applied(event.id) {
                    ui.colored_label(REFUSED_COLOR, "Did not apply");
                    ui.end_row();
                }
                event_rows(ui, &missions, &system.0, event);
            }
        });
        if event.is_some() {
            ui.horizontal(|ui| {
                edit = event.as_ref().is_some_and(has_editor) && ui.button("Edit").clicked();
                delete = ui.button("Delete").clicked();
            });
        }
    });
    if let (true, Some(id)) = (delete, keyframe.event) {
        missions.delete_event(id);
        open = false;
    } else if let (true, Some(id)) = (edit, keyframe.event) {
        missions.draft_existing(id);
        open = false;
    }
    if !open {
        selected.0 = None;
    }
}
