//! Trajectory rendering system using custom material and tube meshes.
//!
//! Replaces the old gizmo-based rendering with depth-correct tube geometry
//! that participates in Bloom for emissive segments.

use bevy::prelude::*;
use bevy::camera::visibility::NoFrustumCulling;
use bevy::math::{DQuat, DVec3};
use bevy::render::view::ColorGrading;

use crate::body::motive::MotiveSelection;
use crate::sim::world::{BodyRef, SimSystem, Trajectories};
use crate::body::universe::save::ViewSettings;
use crate::camera::{Freecam, PlanetariumCamera};
use crate::gui::planetarium::{FocusedBodyState, HoverState};
use crate::gui::settings::Settings;
use crate::sim::SimTime;
use crate::presentation::render_space::{ToRender, ToRenderRotation};

use super::line_frame::{self, LineFrame};
use super::tube_mesh::generate_tube_mesh;
use super::trajectory_material::{TrajectoryMaterial, TRAJECTORY_BASE_TUBE_RADIUS};

/// Marker component for trajectory mesh entities.
#[derive(Component)]
pub struct TrajectoryMesh {
    /// The body entity this trajectory belongs to
    pub body_entity: Entity,
}

/// Cached trajectory data to avoid recomputing from TimeMap every frame.
/// Only rebuilt when orbital parameters change.
#[derive(Component, Default)]
pub struct TrajectoryCache {
    /// Base points as local displacements (DVec3 in simulation space).
    /// Does NOT include the transient point or closing duplicate.
    pub local_points: Vec<(f64, DVec3)>,
    /// Whether this is a closed orbit (needs closing duplicate appended).
    pub closed: bool,
    /// Period interval size for brightness calculation (only for closed orbits)
    pub interval_size: Option<f64>,
    /// Period interval start for cycle fraction calculation
    pub interval_start: Option<f64>,
    /// The body's primary ID for looking up primary position offset
    pub primary_id: Option<String>,
    /// Whether the cache is valid (set to false when trajectory needs rebuild)
    pub valid: bool,
    /// Whether this orbit has precession (apsidal or nodal).
    /// Precessing orbits need periodic trajectory recalculation.
    pub is_precessing: bool,
    /// Rotation from perifocal to reference frame captured when `local_points`
    /// were last rebuilt.
    pub base_perifocal_to_reference: Option<DQuat>,
    /// Simulation time (J2000 seconds) when trajectory was last rebuilt.
    /// Used to trigger periodic rebuilds for precessing orbits.
    pub last_rebuild_time: f64,
    /// Whether the mesh needs to be regenerated. The geometry is in mesh-local perifocal
    /// space and does not depend on the clock or the camera, so this is set only when the
    /// sampled points themselves change.
    pub mesh_dirty: bool,
    /// World scale the geometry was baked at.
    pub last_distance_scale: Option<f64>,
    /// The frame the geometry was baked in and, outside the primary's, which cycle.
    pub baked_as: Option<(LineFrame, i64)>,
    /// Where the geometry is measured from when that is a fixed place in the ecliptic
    /// frame, meters.
    pub fixed_origin: Option<DVec3>,
    /// Real seconds since startup at the last bake outside the primary's frame.
    pub baked_at: f64,
}

impl TrajectoryCache {
    /// True when the line is the orbit about its primary. The apsis markers and the
    /// pointer's hit on the line are worked out for that curve only.
    pub fn about_primary(&self) -> bool {
        self.baked_as.is_none_or(|(frame, _)| frame == LineFrame::Own)
    }
}

pub fn build_working_trajectory_points(
    cache: &TrajectoryCache,
    _current_local_position: Option<DVec3>,
    _body_radius: f64,
    _sim_time_seconds: f64,
    include_closing_duplicate: bool,
) -> Vec<(f64, DVec3)> {
    let mut points: Vec<(f64, DVec3)> = cache.local_points.clone();

    if include_closing_duplicate && cache.closed && !points.is_empty() {
        let first = points[0];
        let close_time = points.last().map(|(t, _)| t + 0.001).unwrap_or(0.0);
        points.push((close_time, first.1));
    }

    points
}

/// Number of sides for the tube cross-section (6-8 is visually sufficient)
const TUBE_SIDES: u32 = 3;

/// Minimum tube radius (when very close to camera) - keeps it as a thin line
const MIN_TUBE_RADIUS: f32 = 0.000005;

/// Maximum tube radius (when very far from camera) - prevents massive tubes
const MAX_TUBE_RADIUS: f32 = 1000.0;

/// Reference distance for radius scaling (radius = base at this distance)
const REFERENCE_DISTANCE: f32 = 10.0;

/// Power for distance-to-radius scaling. Higher = more constant screen-space size.
/// 1.0 would be perfectly constant angular size; 0.5 is sqrt.
const RADIUS_SCALE_POWER: f32 = 0.75;

/// Minimum angular size (radius / distance) to prevent sub-pixel aliasing at extreme range.
/// ~0.001 rad ≈ 1-2 pixels on typical displays.
const MIN_ANGULAR_SIZE: f32 = 0.0005;

// Distance-based dimming now lives entirely in `trajectory.wgsl` (DISTANCE_DIM_*), so
// that a camera move no longer invalidates any geometry.

/// Give `mesh3d` this geometry, creating the asset on first use.
///
/// Entities here spawn with `Mesh3d::default()`, which names no asset, and get one only
/// when there is geometry. Bevy's mesh allocator logs "Use-after-free: attempted to copy
/// element data for an unallocated key" for every extracted mesh with no vertices, so an
/// empty placeholder asset must never reach `Assets<Mesh>`.
pub fn set_mesh(meshes: &mut Assets<Mesh>, mesh3d: &mut Mesh3d, mesh: Mesh) {
    debug_assert!(mesh.count_vertices() > 0);
    if let Some(mut asset) = meshes.get_mut(&mesh3d.0) {
        *asset = mesh;
        return;
    }
    mesh3d.0 = meshes.add(mesh);
}

/// Calculate tube radius based on distance from camera.
/// Uses a power curve for general scaling, with a minimum angular size floor
/// to prevent sub-pixel aliasing at extreme distances.
pub fn calculate_tube_radius(distance_from_camera: f32) -> f32 {
    if distance_from_camera <= 0.0 {
        return MIN_TUBE_RADIUS;
    }
    
    // Power curve: closer to 1.0 = more constant screen-space appearance
    let scale_factor = (distance_from_camera / REFERENCE_DISTANCE).powf(RADIUS_SCALE_POWER);
    let radius = TRAJECTORY_BASE_TUBE_RADIUS * scale_factor;
    
    // Floor: ensure minimum angular size to avoid sub-pixel flicker at extreme distance
    let angular_floor = MIN_ANGULAR_SIZE * distance_from_camera;
    
    radius.max(angular_floor).clamp(MIN_TUBE_RADIUS, MAX_TUBE_RADIUS)
}

/// Spawns a trajectory mesh entity as a child of the given body entity.
/// Called when bodies are spawned.
pub fn spawn_trajectory_mesh(
    commands: &mut Commands,
    body_entity: Entity,
    materials: &mut ResMut<Assets<TrajectoryMaterial>>,
) -> Entity {
    // Trajectory tubes dim with range; markers do not.
    let material_handle = materials.add(TrajectoryMaterial {
        distance_dim: 1.0,
        ..Default::default()
    });
    
    commands.spawn((
        Mesh3d::default(),
        MeshMaterial3d(material_handle),
        Transform::default(),
        Visibility::Hidden,
        NoFrustumCulling,
        TrajectoryMesh { body_entity },
        TrajectoryCache::default(),
    )).id()
}

/// System to rebuild trajectory caches when orbital parameters change.
/// Only rebuilds when the trajectory data actually changes, not on every BodyState mutation.
pub fn rebuild_trajectory_caches(
    bodies: Query<&BodyRef>,
    system: Res<SimSystem>,
    trajectories: Res<Trajectories>,
    mut trajectory_meshes: Query<(&TrajectoryMesh, &mut TrajectoryCache)>,
    sim_time: Res<SimTime>,
) {
    for (traj_mesh, mut cache) in trajectory_meshes.iter_mut() {
        // Find the body this trajectory belongs to using direct entity lookup (O(1))
        let Ok(body_ref) = bodies.get(traj_mesh.body_entity) else {
            continue;
        };
        let Some(body_index) = system.0.index_of(body_ref.0) else { continue };
        let motive = system.0.motive(body_index);

        let Some(trajectory) = trajectories.0.get(&body_ref.0).map(|p| &p.points) else {
            if cache.valid {
                cache.valid = false;
                cache.local_points.clear();
            }
            continue;
        };
        
        // Skip rebuild if cache is already valid and trajectory hasn't changed.
        // We detect actual trajectory changes by comparing:
        // 1. Point count (changes if resolution changes)
        // 2. First point's position (changes when trajectory is recalculated, e.g. for precession)
        let traj_len = trajectory.len();
        let first_point_matches = if let (Some(cached_first), Some((_, traj_first))) = 
            (cache.local_points.first(), trajectory.iter().next()) 
        {
            // Compare with small epsilon for floating point
            (cached_first.1 - *traj_first).length_squared() < 1e-10
        } else {
            false
        };
        
        if cache.valid 
            && cache.local_points.len() == traj_len 
            && first_point_matches
        {
            // Cache is up to date, skip rebuild
            continue;
        }
        
        // Get primary_id, precession flag, and current perifocal->reference rotation.
        let (primary_id, is_precessing, base_perifocal_to_reference) = match motive.motive_at(sim_time.time) {
            (_, MotiveSelection::Keplerian(k)) => {
                let precessing = matches!(
                    k.rotation,
                    crate::body::motive::kepler_motive::KeplerRotation::PrecessingEulerAngles(_)
                );
                let rot = DQuat::from_mat3(&k.perifocal_to_reference_matrix(sim_time.time));
                (Some(k.primary_id.clone()), precessing, Some(rot))
            },
            _ => (None, false, None),
        };
        
        // Collect points from TimeMap (local displacements)
        cache.local_points = trajectory.iter().map(|(t, d)| (t.to_seconds(), *d)).collect();
        
        // Set periodicity info
        if let Some(periodicity) = trajectory.periodicity() {
            cache.closed = true;
            cache.interval_size = Some(periodicity.interval_size.to_seconds());
            cache.interval_start = Some(periodicity.interval_start.to_j2000_seconds());
        } else {
            cache.closed = false;
            cache.interval_size = None;
            cache.interval_start = None;
        }
        
        cache.primary_id = primary_id.clone();
        cache.is_precessing = is_precessing;
        cache.base_perifocal_to_reference = base_perifocal_to_reference;
        cache.last_rebuild_time = sim_time.time.to_j2000_seconds();
        cache.valid = true;
        cache.mesh_dirty = true; // Trigger mesh rebuild
        
    }
}

/// Precession is now handled by per-frame transform rotation in
/// `build_trajectory_meshes`, so no periodic trajectory recalculation is needed.
pub fn refresh_precessing_trajectories() {}

/// Main system to build trajectory meshes each frame.
/// Reads cached points, applies transforms, computes brightness, generates tube geometry.
/// Skips mesh regeneration when the cache is unchanged.
pub fn build_trajectory_meshes(
    bodies: Query<&BodyRef>,
    system: Res<SimSystem>,
    mut trajectory_meshes: Query<(
        &TrajectoryMesh,
        &mut TrajectoryCache,
        &mut Visibility,
        &mut Mesh3d,
        &MeshMaterial3d<TrajectoryMaterial>,
        &mut Transform,
    )>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<TrajectoryMaterial>>,
    view_settings: Res<ViewSettings>,
    settings: Res<Settings>,
    focused_body_state: Res<FocusedBodyState>,
    hover_state: Res<HoverState>,
    fcam: Single<&Freecam, With<PlanetariumCamera>>,
    sim_time: Res<SimTime>,
    time: Res<Time>,
) {
    let distance_scale = view_settings.distance_factor();
    let camera_pos = fcam.bevy_pos;
    // The mesh bakes only what is genuinely static about an orbit: its shape in
    // mesh-local perifocal space and each vertex's phase along it. Everything that moves
    // — the primary's position and the precession (transform), the body's phase and the
    // brightness range (uniforms), distance dimming (vertex shader) — is applied without
    // touching a vertex, so the clock advancing and the camera moving both cost nothing.

    for (traj_mesh, mut cache, mut visibility, mut mesh3d, material_handle, mut transform) in
        trajectory_meshes.iter_mut()
    {
        // Find the body this trajectory belongs to using direct entity lookup (O(1))
        let Ok(body_ref) = bodies.get(traj_mesh.body_entity) else {
            if *visibility != Visibility::Hidden {
                *visibility = Visibility::Hidden;
            }
            continue;
        };
        let Some(body_index) = system.0.index_of(body_ref.0) else {
            if *visibility != Visibility::Hidden { *visibility = Visibility::Hidden; }
            continue;
        };
        let info = system.0.info(body_index);
        let motive = system.0.motive(body_index);

        // Check visibility conditions
        let selected_match = focused_body_state.is_selected(&info.id);
        let should_show = cache.valid
            && !cache.local_points.is_empty()
            && (
                view_settings.show_trajectories
                    || view_settings.body_in_any_trajectory_tag(&info.id)
                    || (selected_match && view_settings.show_selected_trajectories)
                    || hover_state.is_body_hovered(&info.id)
            );

        if !should_show {
            if *visibility != Visibility::Hidden {
                *visibility = Visibility::Hidden;
            }
            continue;
        }

        if *visibility == Visibility::Hidden {
            *visibility = Visibility::Visible;
        }

        let color = if selected_match {
            super::mission_tracks::SELECTED_PATH_COLOR
        } else {
            TrajectoryMaterial::default().base_color
        };
        // Guarded: an unchanged uniform must not be uploaded again.
        if materials.get(&material_handle.0).is_some_and(|m| m.base_color != color)
            && let Some(mut material) = materials.get_mut(&material_handle.0)
        {
            material.base_color = color;
        }

        // A named primary that does not resolve leaves the ellipse unplaceable. Anchoring
        // it at the origin drew a correctly shaped orbit around the Sun, which reads as
        // real; hide it instead.
        let primary = match &cache.primary_id {
            Some(pid) => match system.0.by_name(pid) {
                Some(i) => Some(i),
                None => {
                    *visibility = Visibility::Hidden;
                    continue;
                }
            },
            None => None,
        };
        let current_time = sim_time.time.to_j2000_seconds();
        // Only a closed orbit has a cycle to draw in another frame.
        let frame = match (primary, cache.interval_start, cache.interval_size) {
            (Some(primary), Some(start), Some(size)) if size > 0.0 => {
                let frame = line_frame::line_frame(&system.0, &settings, &focused_body_state, body_index, primary);
                let cycle = line_frame::cycle(current_time, start, size);
                (frame != LineFrame::Own).then_some((frame, primary, start + size * cycle as f64, cycle))
            }
            _ => None,
        };
        let baked_as = frame.map_or((LineFrame::Own, 0), |(frame, _, _, cycle)| (frame, cycle));
        let real_now = time.elapsed_secs_f64();
        // A new cycle alone waits its turn; anything else about the bake does not.
        let only_cycle = baked_as.0 != LineFrame::Own
            && cache.baked_as.is_some_and(|(frame, _)| frame == baked_as.0)
            && real_now - cache.baked_at < line_frame::CYCLE_REBAKE_SECONDS;
        if cache.baked_as != Some(baked_as) && !only_cycle {
            cache.mesh_dirty = true;
        }
        let scale_changed = cache.last_distance_scale != Some(distance_scale);

        if let Some((frame, _, cycle_start, _)) = frame {
            if cache.mesh_dirty || scale_changed {
                let size = cache.interval_size.unwrap_or(1.0);
                let offsets = cache.local_points.iter().map(|(into_cycle, _)| *into_cycle);
                let baked = line_frame::cycle_points(&system.0, body_index, frame, offsets, cycle_start)
                    .filter(|(points, _)| points.len() >= 2);
                let Some((points, fixed_origin)) = baked else {
                    *visibility = Visibility::Hidden;
                    continue;
                };
                let vertices: Vec<(Vec3, f32, f32, f32)> = points
                    .iter()
                    .zip(&cache.local_points)
                    .map(|(point, (into_cycle, _))| {
                        let phase = (into_cycle / size) as f32;
                        (point.to_render_scaled_f32(distance_scale), phase, 1.0, TRAJECTORY_BASE_TUBE_RADIUS)
                    })
                    .collect();
                if let Some(mut mesh_asset) = meshes.get_mut(&mesh3d.0) {
                    *mesh_asset = generate_tube_mesh(&vertices, TUBE_SIDES, None);
                }
                cache.fixed_origin = fixed_origin;
                cache.baked_as = Some(baked_as);
                cache.baked_at = real_now;
                cache.mesh_dirty = false;
                cache.last_distance_scale = Some(distance_scale);
            }
            let origin = match frame {
                LineFrame::Body(body) => system.0.position(body),
                _ => cache.fixed_origin.unwrap_or_default(),
            };
            transform.translation = origin.to_render_relative(distance_scale, camera_pos);
            transform.rotation = Quat::IDENTITY;
            let phase_now = orbit_phase(current_time, cache.interval_start, cache.interval_size).unwrap_or(0.0);
            let phase_changed = materials
                .get(&material_handle.0)
                .is_some_and(|m| (m.phase_now - phase_now).abs() > 1e-7 || m.phase_wrap != 1.0);
            if phase_changed && let Some(mut material) = materials.get_mut(&material_handle.0) {
                material.phase_now = phase_now;
                material.phase_wrap = 1.0;
            }
            continue;
        }

        // About the primary the mesh is in perifocal space: the translation puts it at the
        // primary and the rotation applies the orbit's current orientation.
        let primary_world_pos = primary.map_or(DVec3::ZERO, |primary| system.0.position(primary));
        transform.translation = primary_world_pos.to_render_relative(distance_scale, camera_pos);

        let current_perifocal_to_reference = match motive.motive_at(sim_time.time) {
            (_, MotiveSelection::Keplerian(k)) => Some(DQuat::from_mat3(&k.perifocal_to_reference_matrix(sim_time.time))),
            _ => None,
        };
        let base_perifocal_to_reference = cache.base_perifocal_to_reference.unwrap_or(DQuat::IDENTITY);
        transform.rotation = current_perifocal_to_reference
            .unwrap_or(base_perifocal_to_reference)
            .to_render_rotation();

        // Where the body is along its own sampled cycle, 0..1. This is the only thing the
        // passage of time changes about a trajectory, and it is one float in a uniform —
        // the geometry below is untouched by it.
        let (phase_now, phase_wrap) = match orbit_phase(current_time, cache.interval_start, cache.interval_size) {
            Some(phase) => (phase, 1.0),
            None => (0.0, 0.0),
        };
        // Guarded, like every other material write here: an unchanged uniform must not be
        // re-uploaded.
        let phase_changed = materials
            .get(&material_handle.0)
            .map(|m| (m.phase_now - phase_now).abs() > 1e-7 || m.phase_wrap != phase_wrap)
            .unwrap_or(false);
        if phase_changed && let Some(mut material) = materials.get_mut(&material_handle.0) {
            material.phase_now = phase_now;
            material.phase_wrap = phase_wrap;
        }

        // The geometry lives in mesh-local perifocal space, which the transform and the
        // uniforms above account for entirely. So it survives both the clock advancing and
        // the camera moving, and is rebuilt only when the sampled points or the world
        // scale actually change.
        if !cache.mesh_dirty && !scale_changed {
            continue;
        }

        let point_count = cache.local_points.len();
        if point_count < 2 {
            *visibility = Visibility::Hidden;
            continue;
        }

        let base_reference_to_perifocal = base_perifocal_to_reference.inverse();
        let vertices: Vec<(Vec3, f32, f32, f32)> = cache
            .local_points
            .iter()
            .enumerate()
            .map(|(idx, (point_time, pos))| {
                let mesh_local = (base_reference_to_perifocal * *pos).to_render_scaled_f32(distance_scale);
                // A closed orbit bakes its static phase and lets the shader wrap it against
                // the body's; an open one has no cycle to wrap, so it bakes `t` directly.
                let alpha = match cache.interval_size {
                    Some(size) if phase_wrap > 0.5 && size != 0.0 => (point_time / size) as f32,
                    _ => idx as f32 / (point_count - 1) as f32,
                };
                // Amplitude is the shader's job now; the tube stays at its canonical radius
                // and the vertex shader displaces it along the normals.
                (mesh_local, alpha, 1.0, TRAJECTORY_BASE_TUBE_RADIUS)
            })
            .collect();

        // The samples are in perifocal space, so the orbit's plane normal is the render
        // image of simulation +Z.
        let tube = generate_tube_mesh(&vertices, TUBE_SIDES, Some(DVec3::Z.to_render()));
        set_mesh(&mut meshes, &mut mesh3d, tube);

        cache.mesh_dirty = false;
        cache.baked_as = Some(baked_as);
        cache.last_distance_scale = Some(distance_scale);
    }
}

/// Push the live trajectory brightness settings (front/back percentages and camera
/// exposure) into the tube materials' shader uniforms. This keeps brightness tweaks
/// instant without rebuilding any meshes. Only entities with a [`TrajectoryMesh`]
/// are touched, so markers (which use the identity range) are left alone. The
/// material asset is only mutated when a value actually changed, to avoid
/// re-uploading the uniform buffer every frame.
pub fn update_trajectory_material_brightness(
    settings: Res<Settings>,
    color_grading: Single<&ColorGrading>,
    tubes: Query<&MeshMaterial3d<TrajectoryMaterial>, With<TrajectoryMesh>>,
    mut materials: ResMut<Assets<TrajectoryMaterial>>,
) {
    let front = (settings.display.trajectory_brightness_front / 100.0).max(0.0);
    let back = (settings.display.trajectory_brightness_back / 100.0).max(0.0);
    let exposure = color_grading.global.exposure;
    let glow_gain = settings.display.glow.brightness_multiplier();

    for handle in tubes.iter() {
        // Read first; only take a mutable handle (which flags the asset for
        // re-upload) if something is actually out of date.
        let needs_update = materials
            .get(&handle.0)
            .map(|m| {
                m.front != front
                    || m.back != back
                    || m.exposure != exposure
                    || m.glow_gain != glow_gain
            })
            .unwrap_or(false);
        if needs_update
            && let Some(mut material) = materials.get_mut(&handle.0) {
                material.front = front;
                material.back = back;
                material.exposure = exposure;
                material.glow_gain = glow_gain;
            }
    }
}

/// Compute the along-length lerp factor `t` (0..1) for a point based on forward
/// distance along the cached polyline. `t = 0` maps to the trajectory's front
/// brightness, `t = 1` to its back brightness (the lerp itself happens in the shader).
/// Where the body sits along its own sampled cycle, as a fraction in `0..1`, or `None` for
/// a trajectory with no cycle to be a fraction of.
///
/// This is the whole of what the clock contributes to a trajectory's appearance. The
/// shader pairs it with each vertex's baked phase as `fract(phase - phase_now)`, which is
/// the offset *forward* along the orbit from the body to that vertex — so `t` is 0 at the
/// body and approaches 1 coming back round to it.
fn orbit_phase(current_time: f64, interval_start: Option<f64>, interval_size: Option<f64>) -> Option<f32> {
    let (start, size) = (interval_start?, interval_size?);
    if size == 0.0 || !size.is_finite() {
        return None;
    }
    Some(((current_time - start) / size).rem_euclid(1.0) as f32)
}

/// System to spawn trajectory mesh entities for bodies that don't have one.
/// Runs each frame to catch newly spawned bodies.
pub fn spawn_trajectory_meshes_for_bodies(
    mut commands: Commands,
    bodies: Query<Entity, (With<BodyRef>, Without<TrajectoryMeshLink>)>,
    mut materials: ResMut<Assets<TrajectoryMaterial>>,
) {
    for body_entity in bodies.iter() {
        let traj_entity = spawn_trajectory_mesh(&mut commands, body_entity, &mut materials);
        // Link the body to its trajectory mesh
        commands.entity(body_entity).insert(TrajectoryMeshLink(traj_entity));
    }
}

/// Component linking a body to its trajectory mesh entity.
#[derive(Component)]
pub struct TrajectoryMeshLink(pub Entity);

/// System to clean up trajectory meshes when their parent bodies are despawned.
/// Uses RemovedComponents to only run when bodies are actually removed.
pub fn cleanup_orphaned_trajectory_meshes(
    mut commands: Commands,
    mut removed_bodies: RemovedComponents<BodyRef>,
    trajectory_meshes: Query<(Entity, &TrajectoryMesh)>,
) {
    // Early exit if no bodies were removed
    if removed_bodies.is_empty() {
        return;
    }
    
    // Collect removed body entities
    let removed: std::collections::HashSet<Entity> = removed_bodies.read().collect();
    
    // Despawn trajectory meshes for removed bodies
    for (traj_entity, traj_mesh) in trajectory_meshes.iter() {
        if removed.contains(&traj_mesh.body_entity) {
            commands.entity(traj_entity).despawn();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{generate_tube_mesh, orbit_phase, TUBE_SIDES};
    use crate::presentation::tube_mesh::ring_basis;
    use bevy::prelude::*;
    use bevy_mesh::VertexAttributeValues;

    /// The shader's half of the phase pair: `t` for a vertex baked at `phase`.
    fn wrapped_t(phase: f32, phase_now: f32) -> f32 {
        (phase - phase_now).rem_euclid(1.0)
    }

    fn angle_between(a: Vec3, b: Vec3) -> f32 {
        a.normalize().dot(b.normalize()).clamp(-1.0, 1.0).acos()
    }

    /// Tangents around one revolution of an orbit lying in the XZ plane, which is where
    /// perifocal space puts it once converted to render space.
    fn tangent_at(step: usize, steps: usize) -> Vec3 {
        let a = step as f32 / steps as f32 * std::f32::consts::TAU;
        Vec3::new(a.cos(), 0.0, a.sin())
    }

    /// The ring frame turns with the curve and nothing else. Anchored to the orbital
    /// plane it tracks the sampling step; left to pick its own axis it jumps 90 degrees
    /// between adjacent rings where the choice of axis flips, which is the pinch.
    #[test]
    fn the_ring_frame_follows_the_curve_instead_of_jumping() {
        let steps = 720;
        let step_angle = std::f32::consts::TAU / steps as f32;
        let (mut worst_anchored, mut worst_free) = (0.0f32, 0.0f32);
        for i in 0..steps {
            let (a, _) = ring_basis(tangent_at(i, steps), Some(Vec3::Y));
            let (b, _) = ring_basis(tangent_at(i + 1, steps), Some(Vec3::Y));
            worst_anchored = worst_anchored.max(angle_between(a, b));
            let (c, _) = ring_basis(tangent_at(i, steps), None);
            let (d, _) = ring_basis(tangent_at(i + 1, steps), None);
            worst_free = worst_free.max(angle_between(c, d));
        }
        assert!(worst_anchored <= step_angle * 1.01,
            "anchored frame turned {worst_anchored} between rings a step of {step_angle} apart");
        assert!(worst_free > 1.0,
            "the unanchored frame is supposed to be the bad case, but only turned {worst_free}");
    }

    /// The anchored frame is orthonormal and square to the tangent, with one axis in the
    /// orbital plane and one along its normal.
    #[test]
    fn the_ring_frame_is_orthonormal_and_square_to_the_curve() {
        for i in 0..64 {
            let tangent = tangent_at(i, 64);
            let (perp1, perp2) = ring_basis(tangent, Some(Vec3::Y));
            assert!((perp1.length() - 1.0).abs() < 1e-5);
            assert!((perp2.length() - 1.0).abs() < 1e-5);
            assert!(perp1.dot(tangent).abs() < 1e-5, "perp1 square to the tangent");
            assert!(perp1.dot(perp2).abs() < 1e-5, "perps square to each other");
            assert!(perp1.y.abs() < 1e-5, "perp1 stays in the orbital plane");
            assert!(perp2.x.abs() < 1e-5 && perp2.z.abs() < 1e-5, "perp2 stays along the normal");
            // Same handedness as the fallback, so winding and outward normals are unchanged.
            assert!((perp2 - tangent.cross(perp1)).length() < 1e-5);
        }
    }

    /// An ellipse sampled at both ends of its period closes on itself, and so must the
    /// tube: every ring meets its neighbor, including the last meeting the first.
    #[test]
    fn a_closed_orbits_tube_meets_itself() {
        // A sampled ellipse in the plane perifocal space puts the orbit in, with the
        // duplicated end sample `em_sim::trajectory::sample` produces.
        let resolution = 120;
        let points: Vec<(Vec3, f32, f32, f32)> = (0..=resolution)
            .map(|i| {
                let a = i as f32 / resolution as f32 * std::f32::consts::TAU;
                (Vec3::new(3.0 * a.cos(), 0.0, 2.0 * a.sin()), 0.0, 1.0, 0.05)
            })
            .collect();

        let mesh = generate_tube_mesh(&points, TUBE_SIDES, Some(Vec3::Y));
        let Some(VertexAttributeValues::Float32x3(normals)) = mesh.attribute(Mesh::ATTRIBUTE_NORMAL)
        else { panic!("tube mesh must carry normals") };

        // Vertex 0 of each ring sits at angle 0, so its outward normal is that ring's perp1.
        let sides = TUBE_SIDES as usize;
        let perp1_of = |ring: usize| Vec3::from_array(normals[ring * sides]);

        let mut worst = 0.0f32;
        for ring in 0..resolution {
            worst = worst.max(angle_between(perp1_of(ring), perp1_of(ring + 1)));
        }
        // Neighboring rings on a 120-sample ellipse are ~3 degrees apart; anything
        // approaching a right angle is the frame flipping rather than the curve turning.
        assert!(worst < 0.2, "worst turn between neighboring rings was {worst} rad");

        // The duplicated end sample lands on the first, so their frames must agree exactly.
        let seam = angle_between(perp1_of(0), perp1_of(resolution));
        assert!(seam < 1e-4, "the tube creases at periapsis by {seam} rad");
    }

    /// Phase advances linearly through the cycle and wraps, and lands back on 0 exactly one
    /// period on. Anchoring on the periapsis epoch rather than the clock is what lets the
    /// geometry outlive the frame.
    #[test]
    fn phase_walks_the_cycle_and_wraps() {
        let (start, size) = (1_000.0, 400.0);
        for (t, expected) in [(1_000.0, 0.0), (1_100.0, 0.25), (1_300.0, 0.75), (1_400.0, 0.0), (1_700.0, 0.75)] {
            let got = orbit_phase(t, Some(start), Some(size)).unwrap();
            assert!((got - expected).abs() < 1e-6, "at {t}: {got} != {expected}");
        }
        // Before the epoch wraps forward rather than going negative.
        assert!((orbit_phase(900.0, Some(start), Some(size)).unwrap() - 0.75).abs() < 1e-6);
    }

    /// An open trajectory has no cycle, and a degenerate period is not one either.
    #[test]
    fn a_trajectory_without_a_cycle_has_no_phase() {
        assert!(orbit_phase(0.0, None, Some(400.0)).is_none());
        assert!(orbit_phase(0.0, Some(0.0), None).is_none());
        assert!(orbit_phase(0.0, Some(0.0), Some(0.0)).is_none());
        assert!(orbit_phase(0.0, Some(0.0), Some(f64::INFINITY)).is_none());
    }

    /// `t` is 0 at the body and rises to just under 1 immediately behind it, so the
    /// front-to-back gradient has its seam exactly where the body is — which is what the
    /// pair of transient vertices used to buy on the CPU.
    #[test]
    fn brightness_seam_sits_on_the_body() {
        let phase_now = orbit_phase(1_100.0, Some(1_000.0), Some(400.0)).unwrap();
        assert!(wrapped_t(phase_now, phase_now).abs() < 1e-6, "t is 0 at the body");

        let just_ahead = wrapped_t(phase_now + 0.001, phase_now);
        let just_behind = wrapped_t(phase_now - 0.001, phase_now);
        assert!(just_ahead < 0.01, "just ahead of the body is the bright end: {just_ahead}");
        assert!(just_behind > 0.99, "just behind it is the dim end: {just_behind}");
    }

    /// A vertex baked at phase 1.0 (the sample closing the loop) and one at 0.0 land on the
    /// same `t`, so the closed orbit has no seam of its own.
    #[test]
    fn the_closing_sample_matches_the_opening_one() {
        for phase_now in [0.0, 0.3, 0.75, 0.999] {
            assert!((wrapped_t(1.0, phase_now) - wrapped_t(0.0, phase_now)).abs() < 1e-6);
        }
    }
}
