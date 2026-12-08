//! The trajectory the Maneuver window's Draft would give its craft, drawn in blue from the
//! Draft's node on. The Draft is in no log, so its track is compiled apart from the others
//! ([`DraftPreview`]) and drawn here with the same legs a craft's own track gets.

use bevy::camera::visibility::NoFrustumCulling;
use bevy::prelude::*;
use bevy::render::view::ColorGrading;

use crate::body::universe::save::ViewSettings;
use crate::camera::{Freecam, PlanetariumCamera};
use crate::gui::planetarium::FocusedBodyState;
use crate::gui::settings::Settings;
use crate::missions::DraftPreview;
use crate::sim::SimTime;
use crate::sim::world::SimSystem;

use super::mission_tracks::{Frame, Origin, bodies_print, craft_frame, flown, leg_turn, tube};
use super::render_space::ToRender;
use super::trajectory_material::TrajectoryMaterial;

/// Linear color of the Draft's path, and the color of its node in the view.
pub const DRAFT_PATH_COLOR: LinearRgba = LinearRgba::new(0.2, 0.5, 1.0, 1.0);

/// Matches a craft track's leg in flight.
const ANGULAR_RADIUS: f32 = 0.0015;

#[derive(Component)]
pub struct DraftLeg {
    origin: Origin,
}

/// The preview's print, its frame, a print of the bodies the frame draws against, the view
/// scale, and each leg's revolution.
type BakedFrom = (u64, Frame, u64, u64, Vec<i64>);

#[derive(Resource, Default)]
pub struct DraftMeshes {
    material: Handle<TrajectoryMaterial>,
    baked: Option<BakedFrom>,
}

pub fn rebuild_draft_legs(
    mut commands: Commands,
    preview: Res<DraftPreview>,
    system: Res<SimSystem>,
    sim_time: Res<SimTime>,
    settings: Res<Settings>,
    focused: Res<FocusedBodyState>,
    view_settings: Res<ViewSettings>,
    color_grading: Single<&ColorGrading>,
    mut state: ResMut<DraftMeshes>,
    existing: Query<Entity, With<DraftLeg>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<TrajectoryMaterial>>,
) {
    let scale = view_settings.distance_factor();
    let now = sim_time.time;
    let drawn = preview.0.as_ref().map(|draft| {
        let frame = craft_frame(&system.0, &draft.track, &settings, &focused, now);
        let legs: Vec<_> = draft.track.legs.iter().filter(|leg| leg.start >= draft.from).collect();
        let turns: Vec<i64> = legs.iter().map(|leg| leg_turn(leg, frame, now)).collect();
        let from = (draft.print, frame, bodies_print(&system.0, &draft.track, frame), scale.to_bits(), turns.clone());
        (legs, turns, frame, from)
    });
    let wanted = drawn.as_ref().map(|(_, _, _, from)| from.clone());
    if state.baked == wanted {
        return;
    }
    for entity in &existing {
        commands.entity(entity).despawn();
    }
    state.baked = wanted;
    let Some((legs, turns, frame, _)) = drawn else { return };

    let exposure = color_grading.global.exposure;
    let glow_gain = settings.display.glow.brightness_multiplier();
    if state.material == Handle::default() {
        state.material = materials.add(TrajectoryMaterial {
            base_color: DRAFT_PATH_COLOR,
            front: 1.0,
            back: 1.0,
            distance_dim: 1.0,
            // Baked flat, so the shader's range to each vertex is the range to the path.
            base_tube_radius: 0.0,
            min_angular_radius: ANGULAR_RADIUS,
            near_fade_distance: 0.0,
            dash_period: 0.0,
            dash_fill: 1.0,
            exposure,
            glow_gain,
            ..Default::default()
        });
    }
    // Only on a rebuild, which a change to the Draft causes: not a write every frame.
    let stale = materials.get(&state.material).is_some_and(|m| m.exposure != exposure || m.glow_gain != glow_gain);
    if stale && let Some(mut material) = materials.get_mut(&state.material) {
        material.exposure = exposure;
        material.glow_gain = glow_gain;
    }

    for (leg, turn) in legs.into_iter().zip(turns) {
        let drawn = flown(&system.0, leg, frame, turn);
        if drawn.points.len() < 2 {
            continue;
        }
        let points: Vec<Vec3> = drawn.points.iter().map(|(_, p)| p.to_render_scaled_f32(scale)).collect();
        commands.spawn((
            Mesh3d(meshes.add(tube(&points))),
            MeshMaterial3d(state.material.clone()),
            Transform::default(),
            Visibility::Hidden,
            // Moved by transform.
            NoFrustumCulling,
            DraftLeg { origin: drawn.origin },
        ));
    }
}

pub fn place_draft_legs(
    system: Res<SimSystem>,
    view_settings: Res<ViewSettings>,
    camera: Query<&Freecam, With<PlanetariumCamera>>,
    mut legs: Query<(&DraftLeg, &mut Transform, &mut Visibility)>,
) {
    let Ok(freecam) = camera.single() else { return };
    let scale = view_settings.distance_factor();
    for (leg, mut transform, mut visibility) in &mut legs {
        match leg.origin.now(&system.0) {
            Some(origin) => {
                transform.translation = origin.to_render_relative(scale, freecam.bevy_pos);
                *visibility = Visibility::Visible;
            }
            None => *visibility = Visibility::Hidden,
        }
    }
}
