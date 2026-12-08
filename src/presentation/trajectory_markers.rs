//! The markers on the focused body's orbit line: its apsides and the point under the mouse.

use bevy::prelude::*;
use bevy::camera::visibility::NoFrustumCulling;
use bevy::math::{DQuat, DVec3};
use bevy_mesh::VertexAttributeValues;

use crate::body::motive::MotiveSelection;
use crate::sim::world::{BodyRef, SimSystem, Trajectories};
use crate::body::universe::save::ViewSettings;
use crate::camera::{Freecam, PlanetariumCamera};
use crate::gui::planetarium::{FocusedBodyState, HoverState, HoveredTrajectoryMarkerKind};
use crate::gui::planetarium::{format_sim_time_for_mode, MissionClockMode, MissionClockSettings};
use crate::sim::SimTime;
use crate::presentation::render_space::ToRender;
use bevy_egui::{egui, EguiContexts};

use super::trajectory::*;
use super::trajectory_material::TrajectoryMaterial;

#[derive(Component, Clone, Copy, PartialEq, Eq)]
pub enum FocusedTrajectoryMarkerKind {
    Periapsis,
    Apoapsis,
    MouseHit,
}

#[derive(Component)]
pub struct FocusedTrajectoryMarker {
    pub kind: FocusedTrajectoryMarkerKind,
    pub previous_time: Option<crate::foundations::time::Instant>,
    pub next_time: Option<crate::foundations::time::Instant>,
    /// Refined true anomaly in radians (only used for MouseHit markers).
    pub true_anomaly: Option<f64>,
    /// Cached formatted string for previous time (regenerated when time or clock mode changes).
    cached_prev_str: Option<String>,
    /// Cached formatted string for next time (regenerated when time or clock mode changes).
    cached_next_str: Option<String>,
    /// Clock mode used when formatting cached strings.
    cached_clock_mode: Option<MissionClockMode>,
}

pub fn update_focused_trajectory_markers(
    mut commands: Commands,
    focused_body_state: Res<FocusedBodyState>,
    sim_time: Res<SimTime>,
    view_settings: Res<ViewSettings>,
    fcam: Single<&Freecam, With<PlanetariumCamera>>,
    bodies: Query<(Entity, &BodyRef, Option<&TrajectoryMeshLink>)>,
    system: Res<SimSystem>,
    trajectories: Res<Trajectories>,
    trajectory_caches: Query<&TrajectoryCache>,
    mut markers: Query<(Entity, &mut FocusedTrajectoryMarker, &mut Transform)>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<TrajectoryMaterial>>,
) {
    if !view_settings.show_selected_trajectories {
        despawn_all_focused_trajectory_markers(&mut commands, &mut markers);
        return;
    }

    let Some(focused_id) = focused_body_state.current_body_id.as_deref() else {
        despawn_all_focused_trajectory_markers(&mut commands, &mut markers);
        return;
    };

    let Some(focused_index) = system.0.by_name(focused_id) else {
        despawn_all_focused_trajectory_markers(&mut commands, &mut markers);
        return;
    };
    let motive = system.0.motive(focused_index);
    let traj_link = bodies.iter()
        .find(|(_, body_ref, _)| body_ref.0 == system.0.id(focused_index))
        .and_then(|(_, _, link)| link);

    let about_primary = traj_link
        .and_then(|link| trajectory_caches.get(link.0).ok())
        .is_none_or(|cache| cache.about_primary());
    if !about_primary {
        despawn_all_focused_trajectory_markers(&mut commands, &mut markers);
        return;
    }

    let (_, selection) = motive.motive_at(sim_time.time);
    let MotiveSelection::Keplerian(kepler) = selection else {
        despawn_all_focused_trajectory_markers(&mut commands, &mut markers);
        return;
    };

    let Some(primary_index) = system.0.by_name(&kepler.primary_id) else {
        despawn_all_focused_trajectory_markers(&mut commands, &mut markers);
        return;
    };

    let primary_position = system.0.position(primary_index);
    // Arena mu honors the explicit override; recomputing from primary mass would be
    // wrong for barycentric orbits.
    let mu = system.0.mu(focused_index);
    let period_seconds = kepler.period(mu).to_seconds();
    let periapsis_base = kepler.time_at_periapsis_passage(mu);

    let Some(trajectory) = trajectories.0.get(&system.0.id(focused_index)).map(|p| &p.points) else {
        despawn_all_focused_trajectory_markers(&mut commands, &mut markers);
        return;
    };
    let periapsis_local = trajectory
        .iter()
        .min_by(|a, b| {
            a.1.length_squared()
                .partial_cmp(&b.1.length_squared())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|(_, d)| *d);
    let apoapsis_local = if kepler.is_open() {
        None
    } else {
        trajectory
            .iter()
            .max_by(|a, b| {
                a.1.length_squared()
                    .partial_cmp(&b.1.length_squared())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(_, d)| *d)
    };
    let Some(periapsis_local) = periapsis_local else {
        despawn_all_focused_trajectory_markers(&mut commands, &mut markers);
        return;
    };
    let current_perifocal_to_reference = DQuat::from_mat3(&kepler.perifocal_to_reference_matrix(sim_time.time));
    let base_perifocal_to_reference = traj_link
        .and_then(|link| trajectory_caches.get(link.0).ok())
        .and_then(|cache| cache.base_perifocal_to_reference)
        .unwrap_or(current_perifocal_to_reference);
    let base_reference_to_perifocal = base_perifocal_to_reference.inverse();
    let map_local_from_base_to_current = |base_local: DVec3| {
        let perifocal = base_reference_to_perifocal * base_local;
        current_perifocal_to_reference * perifocal
    };

    let periapsis_local_current = map_local_from_base_to_current(periapsis_local);
    let apoapsis_local_current = apoapsis_local.map(map_local_from_base_to_current);

    let periapsis_world = primary_position + periapsis_local_current;
    let apoapsis_world = apoapsis_local_current.map(|apo| primary_position + apo);
    let peri_times = repeating_event_prev_next(periapsis_base, period_seconds, sim_time.time);
    let apo_times = repeating_event_prev_next(
        crate::foundations::time::Instant::from_seconds_since_j2000(
            periapsis_base.to_j2000_seconds() + period_seconds * 0.5,
        ),
        period_seconds,
        sim_time.time,
    );

    let distance_scale = view_settings.distance_factor();
    let peri_bevy = periapsis_world.to_render_relative(distance_scale, fcam.bevy_pos);
    let peri_tube_radius = calculate_tube_radius(peri_bevy.length());
    let peri_marker_radius = 2.0 * peri_tube_radius;

    let apo_bevy = apoapsis_world.map(|pos| pos.to_render_relative(distance_scale, fcam.bevy_pos));
    let apo_marker_radius = apo_bevy
        .as_ref()
        .map(|pos| 2.0 * calculate_tube_radius(pos.length()));

    ensure_trajectory_marker(
        &mut commands,
        &mut markers,
        &mut meshes,
        &mut materials,
        FocusedTrajectoryMarkerKind::Periapsis,
        peri_bevy,
        peri_marker_radius,
        peri_times.0,
        peri_times.1,
        None, // Pe/Ap don't use true_anomaly field
    );

    match (apo_bevy, apo_marker_radius) {
        (Some(position), Some(radius)) => {
            ensure_trajectory_marker(
                &mut commands,
                &mut markers,
                &mut meshes,
                &mut materials,
                FocusedTrajectoryMarkerKind::Apoapsis,
                position,
                radius,
                apo_times.0,
                apo_times.1,
                None, // Pe/Ap don't use true_anomaly field
            );
        }
        _ => {
            despawn_trajectory_marker(&mut commands, &mut markers, FocusedTrajectoryMarkerKind::Apoapsis);
        }
    }
}

/// System to update the MouseHit trajectory marker based on hover state.
/// Spawns/updates marker when trajectory is hit, despawns when not.
pub fn update_mouse_hit_marker(
    mut commands: Commands,
    hover_state: Res<HoverState>,
    focused_body_state: Res<FocusedBodyState>,
    view_settings: Res<ViewSettings>,
    sim_time: Res<SimTime>,
    _fcam: Single<&Freecam, With<PlanetariumCamera>>,
    bodies: Query<(&BodyRef, Option<&TrajectoryMeshLink>)>,
    system: Res<SimSystem>,
    trajectory_caches: Query<&TrajectoryCache>,
    mut markers: Query<(Entity, &mut FocusedTrajectoryMarker, &mut Transform)>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<TrajectoryMaterial>>,
) {
    if !view_settings.show_selected_trajectories {
        despawn_trajectory_marker(&mut commands, &mut markers, FocusedTrajectoryMarkerKind::MouseHit);
        return;
    }

    let Some(hit_data) = hover_state.hovered_trajectory_hit.as_ref() else {
        despawn_trajectory_marker(&mut commands, &mut markers, FocusedTrajectoryMarkerKind::MouseHit);
        return;
    };

    let Some(focused_id) = focused_body_state.current_body_id.as_deref() else {
        despawn_trajectory_marker(&mut commands, &mut markers, FocusedTrajectoryMarkerKind::MouseHit);
        return;
    };

    let Some(focused_index) = system.0.by_name(focused_id) else {
        despawn_trajectory_marker(&mut commands, &mut markers, FocusedTrajectoryMarkerKind::MouseHit);
        return;
    };

    let motive = system.0.motive(focused_index);
    let focused_id_hash = system.0.id(focused_index);
    let traj_link = bodies.iter()
        .find(|(body_ref, _)| body_ref.0 == focused_id_hash)
        .and_then(|(_, link)| link);

    let (_, selection) = motive.motive_at(sim_time.time);
    let MotiveSelection::Keplerian(kepler) = selection else {
        despawn_trajectory_marker(&mut commands, &mut markers, FocusedTrajectoryMarkerKind::MouseHit);
        return;
    };

    // Get trajectory cache via O(1) link lookup instead of O(n) iterator scan
    let Some(traj_link) = traj_link else {
        despawn_trajectory_marker(&mut commands, &mut markers, FocusedTrajectoryMarkerKind::MouseHit);
        return;
    };
    let Ok(cache) = trajectory_caches.get(traj_link.0) else {
        despawn_trajectory_marker(&mut commands, &mut markers, FocusedTrajectoryMarkerKind::MouseHit);
        return;
    };
    if !cache.valid || cache.local_points.is_empty() || !cache.about_primary() {
        despawn_trajectory_marker(&mut commands, &mut markers, FocusedTrajectoryMarkerKind::MouseHit);
        return;
    }

    // Arena mu: G(M+m) with the explicit override honored. Open-coding G*M here made
    // the readout disagree with the propagated position, and an unresolved primary gave
    // mu = 0, which feeds infinities into the period.
    let mu = system.0.mu(focused_index);
    let period_seconds = kepler.period(mu).to_seconds();
    let periapsis_base = kepler.time_at_periapsis_passage(mu);

    // Compute true anomaly using Newton refinement (20 iterations in fourier_expansion)
    let Some(true_anomaly) = refine_true_anomaly_newton(
        kepler,
        mu,
        hit_data.start_time,
        hit_data.end_time,
        hit_data.t,
        periapsis_base,
    ) else {
        despawn_trajectory_marker(&mut commands, &mut markers, FocusedTrajectoryMarkerKind::MouseHit);
        return;
    };

    // Calculate next and previous times for this true anomaly position
    let event_times = compute_anomaly_event_times(
        kepler,
        mu,
        true_anomaly,
        period_seconds,
        periapsis_base,
        sim_time.time,
    );

    // Marker position follows picker-provided hit position.
    let marker_bevy_pos = hit_data.hit_position_bevy;
    let tube_radius = calculate_tube_radius(marker_bevy_pos.length());
    let marker_radius = 2.0 * tube_radius;

    ensure_trajectory_marker(
        &mut commands,
        &mut markers,
        &mut meshes,
        &mut materials,
        FocusedTrajectoryMarkerKind::MouseHit,
        marker_bevy_pos,
        marker_radius,
        event_times.0,
        event_times.1,
        Some(true_anomaly),
    );
}

/// Refine true anomaly using Newton iteration within the segment bounds.
/// Takes segment endpoint times and interpolation parameter, returns refined true anomaly.
fn refine_true_anomaly_newton(
    kepler: &crate::body::motive::kepler_motive::KeplerMotive,
    mu: f64,
    start_time: f64,
    end_time: f64,
    t: f64,
    periapsis_base: crate::foundations::time::Instant,
) -> Option<f64> {
    // Initial guess: linear interpolation of time
    let interpolated_relative_time = start_time + t * (end_time - start_time);
    let absolute_time = crate::foundations::time::Instant::from_seconds_since_j2000(
        periapsis_base.to_j2000_seconds() + interpolated_relative_time
    );
    
    // Use kepler's eccentricity via public method
    let ecc = kepler.eccentricity();
    let mean_anomaly = kepler.mean_anomaly(absolute_time, mu);

    // Solved, not expanded: the series diverges past the Laplace limit, e > 0.6627.
    // `None` at e == 1: mean anomaly is undefined for a parabola, and substituting it
    // for the true anomaly would report a confident angle that means nothing.
    em_foundations::kepler::anomaly::true_from_mean(mean_anomaly, ecc)
}

/// Compute the previous and next times when the body will be at a given true anomaly.
fn compute_anomaly_event_times(
    kepler: &crate::body::motive::kepler_motive::KeplerMotive,
    _mu: f64,
    true_anomaly: f64,
    period_seconds: f64,
    periapsis_base: crate::foundations::time::Instant,
    now: crate::foundations::time::Instant,
) -> (Option<crate::foundations::time::Instant>, Option<crate::foundations::time::Instant>) {
    use std::f64::consts::TAU;
    
    // Convert true anomaly to mean anomaly, then to time offset from periapsis
    let ecc = kepler.eccentricity();
    let eccentric_anomaly = crate::foundations::kepler::eccentric_anomaly::from_true_anomaly(ecc, true_anomaly);
    let mean_anomaly = crate::foundations::kepler::mean_anomaly::kepler(eccentric_anomaly, ecc);
    
    // Normalize mean anomaly to [0, 2π)
    let mean_anomaly = mean_anomaly.rem_euclid(TAU);
    
    // Time offset from periapsis for this mean anomaly
    let time_offset = (mean_anomaly / TAU) * period_seconds;
    
    // Base time for this anomaly event
    let event_base = crate::foundations::time::Instant::from_seconds_since_j2000(
        periapsis_base.to_j2000_seconds() + time_offset
    );
    
    // Find previous and next occurrences
    repeating_event_prev_next(event_base, period_seconds, now)
}

fn ensure_trajectory_marker(
    commands: &mut Commands,
    markers: &mut Query<(Entity, &mut FocusedTrajectoryMarker, &mut Transform)>,
    meshes: &mut ResMut<Assets<Mesh>>,
    materials: &mut ResMut<Assets<TrajectoryMaterial>>,
    kind: FocusedTrajectoryMarkerKind,
    position: Vec3,
    radius: f32,
    previous_time: Option<crate::foundations::time::Instant>,
    next_time: Option<crate::foundations::time::Instant>,
    true_anomaly: Option<f64>,
) {
    let mut existing = None;
    for (entity, marker, _) in markers.iter_mut() {
        if marker.kind == kind {
            existing = Some(entity);
            break;
        }
    }

    if let Some(entity) = existing {
        if let Ok((_, mut marker, mut transform)) = markers.get_mut(entity) {
            // Invalidate cached strings if times changed
            if marker.previous_time != previous_time || marker.next_time != next_time {
                marker.cached_prev_str = None;
                marker.cached_next_str = None;
                marker.cached_clock_mode = None;
            }
            marker.previous_time = previous_time;
            marker.next_time = next_time;
            marker.true_anomaly = true_anomaly;
            transform.translation = position;
            transform.scale = Vec3::splat(radius);
        }
        return;
    }

    let mut mesh = Sphere::new(1.0f32).mesh().ico(2).unwrap();
    if let Some(VertexAttributeValues::Float32x3(positions)) = mesh.attribute(Mesh::ATTRIBUTE_POSITION) {
        mesh.insert_attribute(
            Mesh::ATTRIBUTE_COLOR,
            VertexAttributeValues::Float32x4(vec![[1.0, 1.0, 1.0, 1.0]; positions.len()]),
        );
    }
    let mesh_handle = meshes.add(mesh);
    let material_handle = materials.add(TrajectoryMaterial {
        dynamic_thickness: 0.0,
        ..Default::default()
    });

    commands.spawn((
        Mesh3d(mesh_handle),
        MeshMaterial3d(material_handle),
        Transform {
            translation: position,
            scale: Vec3::splat(radius),
            ..Default::default()
        },
        Visibility::Visible,
        NoFrustumCulling,
        FocusedTrajectoryMarker {
            kind,
            previous_time,
            next_time,
            true_anomaly,
            cached_prev_str: None,
            cached_next_str: None,
            cached_clock_mode: None,
        },
    ));
}

fn despawn_trajectory_marker(
    commands: &mut Commands,
    markers: &mut Query<(Entity, &mut FocusedTrajectoryMarker, &mut Transform)>,
    kind: FocusedTrajectoryMarkerKind,
) {
    for (entity, marker, _) in markers.iter_mut() {
        if marker.kind == kind {
            commands.entity(entity).despawn();
        }
    }
}

fn despawn_all_focused_trajectory_markers(
    commands: &mut Commands,
    markers: &mut Query<(Entity, &mut FocusedTrajectoryMarker, &mut Transform)>,
) {
    for (entity, _, _) in markers.iter_mut() {
        commands.entity(entity).despawn();
    }
}

fn repeating_event_prev_next(
    base: crate::foundations::time::Instant,
    period_seconds: f64,
    now: crate::foundations::time::Instant,
) -> (Option<crate::foundations::time::Instant>, Option<crate::foundations::time::Instant>) {
    if !period_seconds.is_finite() || period_seconds <= f64::EPSILON {
        return (None, None);
    }

    let base_seconds = base.to_j2000_seconds();
    let now_seconds = now.to_j2000_seconds();
    let n = ((now_seconds - base_seconds) / period_seconds).floor();
    let prev = crate::foundations::time::Instant::from_seconds_since_j2000(
        base_seconds + n * period_seconds,
    );
    let next = crate::foundations::time::Instant::from_seconds_since_j2000(
        prev.to_j2000_seconds() + period_seconds,
    );
    (Some(prev), Some(next))
}


pub fn draw_trajectory_marker_labels(
    mut marker_query: Query<(&mut FocusedTrajectoryMarker, &Transform)>,
    cameras: Query<(&Camera, &PlanetariumCamera, &Projection, &Transform)>,
    mut contexts: EguiContexts,
    clock_settings: Res<MissionClockSettings>,
    hover_state: Res<HoverState>,
) {
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::new("trajectory_marker_labels"),
    ));
    
    let current_mode = clock_settings.mode;

    for (camera, _, _, camera_transform) in &cameras {
        let fresh_camera_gt = GlobalTransform::from(*camera_transform);
        for (mut marker, transform) in marker_query.iter_mut() {
            let world_pos = transform.translation + Vec3::Y * (transform.scale.y * 1.6);
            let Ok(screen_pos) = camera.world_to_viewport(&fresh_camera_gt, world_pos) else {
                continue;
            };

            // Update cached strings if clock mode changed or they haven't been computed yet
            let needs_cache_update = marker.cached_clock_mode != Some(current_mode);
            if needs_cache_update {
                marker.cached_next_str = marker.next_time
                    .map(|t| format_sim_time_for_mode(current_mode, t));
                marker.cached_prev_str = marker.previous_time
                    .map(|t| format_sim_time_for_mode(current_mode, t));
                marker.cached_clock_mode = Some(current_mode);
            }

            let label_text = match marker.kind {
                FocusedTrajectoryMarkerKind::MouseHit => {
                    // MouseHit always shows full label with true anomaly + times
                    let anomaly_degrees = marker.true_anomaly
                        .map(|a| a.to_degrees().rem_euclid(360.0))
                        .unwrap_or(0.0);
                    let next_line = marker.cached_next_str.as_deref().unwrap_or("N/A");
                    let prev_line = marker.cached_prev_str.as_deref().unwrap_or("N/A");
                    format!(
                        "ν = {:.1}°\nNext: {}\nPrev: {}",
                        anomaly_degrees, next_line, prev_line
                    )
                }
                FocusedTrajectoryMarkerKind::Periapsis | FocusedTrajectoryMarkerKind::Apoapsis => {
                    let marker_name = match marker.kind {
                        FocusedTrajectoryMarkerKind::Periapsis => "Periapsis",
                        FocusedTrajectoryMarkerKind::Apoapsis => "Apoapsis",
                        _ => unreachable!(),
                    };
                    let marker_summary = match marker.kind {
                        FocusedTrajectoryMarkerKind::Periapsis => "Pe",
                        FocusedTrajectoryMarkerKind::Apoapsis => "Ap",
                        _ => unreachable!(),
                    };
                    let marker_hovered = match marker.kind {
                        FocusedTrajectoryMarkerKind::Periapsis => {
                            hover_state.hovered_marker_kind == Some(HoveredTrajectoryMarkerKind::Periapsis)
                        }
                        FocusedTrajectoryMarkerKind::Apoapsis => {
                            hover_state.hovered_marker_kind == Some(HoveredTrajectoryMarkerKind::Apoapsis)
                        }
                        _ => false,
                    };

                    if marker_hovered {
                        let next_line = marker.cached_next_str.as_deref().unwrap_or("N/A");
                        let prev_line = marker.cached_prev_str.as_deref().unwrap_or("N/A");
                        format!(
                            "{}\nNext: {}\nPrev: {}",
                            marker_name, next_line, prev_line
                        )
                    } else {
                        marker_summary.to_string()
                    }
                }
            };
            
            painter.text(
                egui::pos2(screen_pos.x, screen_pos.y),
                egui::Align2::CENTER_BOTTOM,
                label_text,
                egui::FontId::proportional(12.0),
                egui::Color32::from_rgb(90, 237, 175),
            );
        }
    }
}
