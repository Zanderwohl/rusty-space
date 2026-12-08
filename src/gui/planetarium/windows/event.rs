//! The menu at an instant of a craft's track, and the window for the keyframe last clicked.
//!
//! An authored event can be removed. A keyframe the rules produced (a sphere crossing, an
//! impact, a burn's end) has no event behind it and is shown read-only.

use bevy::math::DVec3;
use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use em_mission::{BurnFrame, CraftId, Event, EventKind};

use super::maneuver::{can_add_node, new_impulse};
use crate::gui::planetarium::{MissionClockSettings, format_sim_time_for_mode};
use crate::missions::{Missions, SelectedKeyframe, TrackMenu};
use crate::sim::world::SimSystem;

fn is_impulse(event: &Event) -> bool {
    matches!(event.kind, EventKind::Impulse { .. })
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
    mut selected: ResMut<SelectedKeyframe>,
    clock: Res<MissionClockSettings>,
) {
    let Ok(ctx) = contexts.ctx_mut() else { return };
    let Some(at) = &mut menu.0 else { return };
    let (craft, time) = (at.craft, at.time);
    let event = at.event.and_then(|id| missions.event(id)).cloned();
    let track = missions.tracks().get(&craft);
    // The event was removed, or the craft is gone, while the menu was open.
    if track.is_none() || (at.event.is_some() && event.is_none()) {
        menu.0 = None;
        return;
    }
    let can_add = track.is_some_and(|track| can_add_node(track, time));
    let exists = track.is_some_and(|track| track.exists_at(time));

    enum Chosen {
        Edit,
        Delete,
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
                let title = event.as_ref().map_or("", |event| kind_name(&event.kind));
                ui.weak(format!("{title} {}", format_sim_time_for_mode(clock.mode, time)).trim().to_string());
                ui.separator();
                match &event {
                    Some(event) => {
                        if is_impulse(event) && ui.button("Edit").clicked() {
                            chosen = Some(Chosen::Edit);
                        }
                        if ui.button("Delete").clicked() {
                            chosen = Some(Chosen::Delete);
                        }
                    }
                    None => {
                        if ui.add_enabled(can_add, egui::Button::new("Add maneuver")).clicked() {
                            chosen = Some(Chosen::AddImpulse);
                        }
                        if ui.add_enabled(exists, egui::Button::new("End craft")).clicked() {
                            chosen = Some(Chosen::End);
                        }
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

    match (chosen, at.event) {
        (Some(Chosen::Edit), Some(id)) => {
            missions.draft_existing(id);
        }
        (Some(Chosen::Delete), Some(id)) => {
            missions.delete_event(id);
            if selected.0.is_some_and(|keyframe| keyframe.event == Some(id)) {
                selected.0 = None;
            }
        }
        (Some(Chosen::AddImpulse), _) => {
            let node = new_impulse(&missions, craft, time, DVec3::ZERO, BurnFrame::Orbital);
            missions.draft_new(node);
        }
        (Some(Chosen::End), _) => {
            missions.insert_event(craft, time, EventKind::End);
        }
        _ => {}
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
        EventKind::Deploy { name, mass_kg, primary, orbit } => {
            let primary = system
                .by_name(primary)
                .map_or(primary.clone(), |body| system.info(body).display_name().to_string());
            row(ui, "Name", name.clone());
            row(ui, "Mass", format!("{mass_kg:.0} kg"));
            row(ui, "About", primary);
            row(ui, "Semi-major axis", format!("{:.1} km", orbit.semi_major_axis / 1_000.0));
            row(ui, "Eccentricity", format!("{:.4}", orbit.eccentricity));
            row(ui, "Inclination", format!("{:.2}°", orbit.inclination_deg));
        }
        EventKind::Impulse { delta_v, frame, .. } => {
            row(ui, "Δv", format!("{:.1} m/s", delta_v.length()));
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
            row(ui, "Δv", vector(*delta_v, *frame));
        }
        EventKind::Dock { target } => row(ui, "With", craft_name(missions, *target)),
        EventKind::End => {}
    }
}

/// Shows the keyframe last clicked on the timeline. An impulse is shown by the Maneuver
/// window instead, where it can be edited.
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
    if keyframe.event.is_some() && event.is_none() {
        selected.0 = None;
        return;
    }
    if event.as_ref().is_some_and(is_impulse) {
        return;
    }

    let mut open = true;
    let mut delete = false;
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
                    ui.colored_label(egui::Color32::from_rgb(230, 90, 80), "Did not apply");
                    ui.end_row();
                }
                event_rows(ui, &missions, &system.0, event);
            }
        });
        if event.is_some() && ui.button("Delete").clicked() {
            delete = true;
        }
    });
    if let (true, Some(id)) = (delete, keyframe.event) {
        missions.delete_event(id);
        open = false;
    }
    if !open {
        selected.0 = None;
    }
}
