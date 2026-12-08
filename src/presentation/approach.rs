//! The closest approach of the focused craft to its rendezvous target: where on the track it
//! is, how far apart the two are there, and how fast they pass.

use bevy::prelude::*;
use bevy_egui::{egui, EguiContexts};
use em_mission::plan::{self, Approach};
use em_mission::{install, CraftId};
use em_sim::crossing::BodyPath;

use crate::body::universe::save::ViewSettings;
use crate::camera::{Freecam, PlanetariumCamera};
use crate::gui::planetarium::FocusedBodyState;
use crate::gui::settings::Settings;
use crate::missions::Missions;
use crate::presentation::render_space::ToRender;
use crate::sim::world::SimSystem;
use crate::sim::SimTime;

use super::mission_tracks::{craft_frame, craft_shown, drawn_position, overlay_color};

#[derive(Resource, Default)]
pub struct ClosestApproach(pub Option<(CraftId, Approach)>);

/// The search reads the clock and the bodies, which move without the tracks changing, so
/// it also runs again this often. Seconds of real time.
const SEARCH_AGAIN_SECONDS: f64 = 0.25;

/// What the last search was for: the craft, its target, and a hash of each one's track.
type SearchedFor = (CraftId, String, Option<u64>, Option<u64>);

pub fn find_closest_approach(
    focused: Res<FocusedBodyState>,
    missions: Res<Missions>,
    system: Res<SimSystem>,
    sim_time: Res<SimTime>,
    real: Res<Time<Real>>,
    mut found: ResMut<ClosestApproach>,
    mut last: Local<Option<(SearchedFor, f64)>>,
) {
    let wanted = focused.rendezvous.as_ref().and_then(|target| {
        let craft = install::craft_of(focused.current_body_id.as_deref()?)?;
        let target_track = install::craft_of(target).and_then(|target| missions.track_print(target));
        Some((craft, target.clone(), missions.track_print(craft), target_track))
    });
    let Some(wanted) = wanted else {
        if found.0.is_some() {
            found.0 = None;
        }
        *last = None;
        return;
    };
    let now = real.elapsed_secs_f64();
    if last.as_ref().is_some_and(|(searched, at)| *searched == wanted && now - at < SEARCH_AGAIN_SECONDS) {
        return;
    }
    let approach = missions.tracks().get(&wanted.0).and_then(|track| {
        let target = system.0.by_name(&wanted.1)?;
        plan::closest_approach(&system.0, track, &BodyPath::new(&system.0, target), sim_time.time)
    });
    let approach = approach.map(|approach| (wanted.0, approach));
    if found.0 != approach {
        found.0 = approach;
    }
    *last = Some((wanted, now));
}

pub fn distance_text(meters: f64) -> String {
    match meters {
        m if m < 1_000.0 => format!("{m:.0} m"),
        m if m < 1.0e6 => format!("{:.1} km", m / 1_000.0),
        m => format!("{:.0} km", m / 1_000.0),
    }
}

pub fn speed_text(meters_a_second: f64) -> String {
    match meters_a_second {
        v if v < 1_000.0 => format!("{v:.1} m/s"),
        v => format!("{:.2} km/s", v / 1_000.0),
    }
}

/// A cross on the craft's track at the closest approach, with the distance and the relative
/// speed under it, and a second cross on the target's track when the target is a craft.
pub fn draw_closest_approach(
    found: Res<ClosestApproach>,
    missions: Res<Missions>,
    system: Res<SimSystem>,
    sim_time: Res<SimTime>,
    view_settings: Res<ViewSettings>,
    settings: Res<Settings>,
    focused: Res<FocusedBodyState>,
    mut contexts: EguiContexts,
    cameras: Query<(&Camera, &Transform, &Freecam), With<PlanetariumCamera>>,
) {
    let Some((craft, approach)) = found.0 else { return };
    if !craft_shown(&view_settings, &focused, &install::body_name(craft)) {
        return;
    }
    let Ok(ctx) = contexts.ctx_mut() else { return };
    let Ok((camera, camera_transform, freecam)) = cameras.single() else { return };
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::new("closest_approach"),
    ));
    let scale = view_settings.distance_factor();
    // The camera's `GlobalTransform` is a frame stale until `PostUpdate`.
    let camera_global = GlobalTransform::from(*camera_transform);
    let on_screen = |craft: CraftId| {
        let track = missions.tracks().get(&craft)?;
        let frame = craft_frame(&system.0, track, &settings, &focused, sim_time.time);
        let position = drawn_position(&system.0, track, approach.time, frame, sim_time.time)?;
        let world = position.to_render_relative(scale, freecam.bevy_pos);
        let screen = camera.world_to_viewport(&camera_global, world).ok()?;
        Some(egui::pos2(screen.x, screen.y))
    };
    let color = overlay_color(&focused, craft);
    let stroke = egui::Stroke::new(1.5, color);
    let cross = |center: egui::Pos2| {
        const HALF: f32 = 5.0;
        for corner in [egui::vec2(HALF, HALF), egui::vec2(HALF, -HALF)] {
            painter.line_segment([center - corner, center + corner], stroke);
        }
    };

    let target = focused.rendezvous.as_deref().and_then(install::craft_of);
    if let Some(center) = target.and_then(on_screen) {
        cross(center);
    }
    let Some(center) = on_screen(craft) else { return };
    cross(center);
    painter.text(
        center + egui::vec2(0.0, 10.0),
        egui::Align2::CENTER_TOP,
        format!(
            "{}\n{}",
            distance_text(approach.distance),
            speed_text(approach.relative_velocity.length())
        ),
        egui::FontId::proportional(12.0),
        color,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distances_and_speeds_read_in_the_unit_that_fits() {
        assert_eq!(distance_text(420.4), "420 m");
        assert_eq!(distance_text(12_340.0), "12.3 km");
        assert_eq!(distance_text(384_400_000.0), "384400 km");
        assert_eq!(speed_text(3.25), "3.2 m/s");
        assert_eq!(speed_text(7_660.0), "7.66 km/s");
    }
}
