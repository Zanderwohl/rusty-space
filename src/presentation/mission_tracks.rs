//! Craft tracks: the legs a craft flies, where it would have gone, and where it is now.
//!
//! A track is drawn in the frame of its reference body: the nearest body every leg's
//! primary is or descends from. A leg about another body is placed where that body is,
//! relative to the reference, at the instant of the leg nearest the clock. A leg in flight
//! is then about its primary now, a leg to come joins the leg before it, and a leg already
//! flown joins the leg after it. `docs/missions.md` has the rest.

use std::collections::{BTreeMap, BTreeSet};

use bevy::asset::RenderAssetUsages;
use bevy::camera::visibility::NoFrustumCulling;
use bevy::prelude::*;
use bevy::render::view::ColorGrading;
use bevy_egui::{EguiContexts, egui};
use bevy_mesh::{Indices, PrimitiveTopology, VertexAttributeValues};
use em_foundations::time::{Instant, TimeDelta};
use em_mission::{CraftId, KeyframeKind, Leg, Motion, Track};
use em_sim::id::{BodyId, BodyIndex};
use em_sim::system::System;
use em_sim::{influence, propagate};
use bevy::math::DVec3;

use crate::body::universe::save::ViewSettings;
use crate::camera::{Freecam, PlanetariumCamera};
use crate::gui::settings::Settings;
use crate::missions::{MissionView, Missions, TrackHover};
use crate::sim::SimTime;
use crate::sim::world::SimSystem;

use super::render_space::ToRender;
use super::trajectory_material::TrajectoryMaterial;

const TUBE_SIDES: usize = 3;

/// Evenly spaced in time, before refinement.
const BASE_SAMPLES: usize = 96;

/// Radians. A sharper bend between neighboring samples gets a sample added either side:
/// even spacing in time is sparse near a periapsis.
const MAX_BEND: f64 = 0.08;
/// Each pass halves the spacing.
const MAX_REFINE_PASSES: usize = 16;
const MAX_SAMPLES: usize = 4096;

const ACTUAL_BRIGHTNESS: f32 = 1.0;
const WOULD_BE_BRIGHTNESS: f32 = 0.2;
const HOVERED_BRIGHTNESS: f32 = 2.5;

/// Tube radius as a fraction of range from the camera, so the width on screen is fixed.
const ANGULAR_RADIUS: f32 = 0.0015;

/// One dash and its gap as a fraction of range, at its longest; see `dash_alpha` in
/// `trajectory.wgsl`.
const DASH_PERIOD: f32 = 0.05;
const DASH_FILL: f32 = 0.6;
/// A dot is about as long as the tube is wide when the period is at its longest.
const DOT_PERIOD: f32 = 0.014;
const DOT_FILL: f32 = 0.25;

/// A path's length over its coarse step, at most; see [`coarse_step`].
const COARSE_STEPS: f64 = 4096.0;

/// How far an open arc about a body with no sphere is drawn, in starting radii.
const OPEN_ARC_REACH: f64 = 4.0;

/// Labels and rings drawn over the view for a craft.
pub(super) const CRAFT_COLOR: egui::Color32 = egui::Color32::from_rgb(255, 170, 70);

#[derive(Component)]
pub struct TrackLeg {
    craft: CraftId,
    /// When the leg starts, which also tells it apart from the craft's other legs.
    start: Instant,
    primary: BodyId,
    reference: BodyId,
    /// The primary is placed where it is at the clock's instant clamped to this span.
    anchor: (Instant, Option<Instant>),
    would_be: bool,
}

impl TrackLeg {
    /// Whether the craft is on this leg at `now`. A leg with no end is flown from its start
    /// onward, and an instant shared by two legs belongs to the later one.
    fn in_flight(&self, now: Instant) -> bool {
        let (start, end) = self.anchor;
        start <= now && end.is_none_or(|end| now < end)
    }
}

/// One material per look a leg can have. A leg changes look by taking another handle.
#[derive(Resource, Default)]
pub struct TrackMeshes {
    /// Solid: the leg in flight.
    in_flight: Handle<TrajectoryMaterial>,
    /// Dashed: a flown leg, or one to come.
    idle: Handle<TrajectoryMaterial>,
    in_flight_hovered: Handle<TrajectoryMaterial>,
    idle_hovered: Handle<TrajectoryMaterial>,
    /// Dotted.
    would_be: Handle<TrajectoryMaterial>,
    /// Track revision and view scale the meshes were baked at.
    built: Option<(u64, f64)>,
    /// `Missions::track_print` of each craft whose legs are baked.
    baked: BTreeMap<CraftId, u64>,
}

impl TrackMeshes {
    fn materials(&self) -> [&Handle<TrajectoryMaterial>; 5] {
        [&self.in_flight, &self.idle, &self.in_flight_hovered, &self.idle_hovered, &self.would_be]
    }

    fn flown(&self, in_flight: bool, hovered: bool) -> &Handle<TrajectoryMaterial> {
        match (in_flight, hovered) {
            (true, false) => &self.in_flight,
            (false, false) => &self.idle,
            (true, true) => &self.in_flight_hovered,
            (false, true) => &self.idle_hovered,
        }
    }
}

pub fn rebuild_track_legs(
    mut commands: Commands,
    missions: Res<Missions>,
    system: Res<SimSystem>,
    view_settings: Res<ViewSettings>,
    mut state: ResMut<TrackMeshes>,
    existing: Query<(Entity, &TrackLeg)>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<TrajectoryMaterial>>,
) {
    let scale = view_settings.distance_factor();
    let key = (missions.track_revision(), scale);
    if state.built == Some(key) {
        return;
    }
    let rescaled = state.built.is_none_or(|(_, baked_at)| baked_at != scale);
    state.built = Some(key);
    // A dragged maneuver node changes one craft's track a frame, so the others keep theirs.
    let stale = |craft: CraftId| rescaled || state.baked.get(&craft).copied() != missions.track_print(craft);
    let stale: BTreeSet<CraftId> = state
        .baked
        .keys()
        .chain(missions.tracks().keys())
        .copied()
        .filter(|craft| stale(*craft))
        .collect();
    state.baked = missions
        .tracks()
        .keys()
        .filter_map(|craft| Some((*craft, missions.track_print(*craft)?)))
        .collect();

    if state.in_flight == Handle::default() {
        let material = |brightness, dash_period, dash_fill| TrajectoryMaterial {
            base_color: LinearRgba::new(1.0, 0.55, 0.12, 1.0),
            front: brightness,
            back: brightness,
            distance_dim: 1.0,
            // Baked flat, so the shader's range to each vertex is the range to the path.
            base_tube_radius: 0.0,
            min_angular_radius: ANGULAR_RADIUS,
            near_fade_distance: 0.0,
            dash_period,
            dash_fill,
            ..Default::default()
        };
        state.in_flight = materials.add(material(ACTUAL_BRIGHTNESS, 0.0, 1.0));
        state.idle = materials.add(material(ACTUAL_BRIGHTNESS, DASH_PERIOD, DASH_FILL));
        state.in_flight_hovered = materials.add(material(HOVERED_BRIGHTNESS, 0.0, 1.0));
        state.idle_hovered = materials.add(material(HOVERED_BRIGHTNESS, DASH_PERIOD, DASH_FILL));
        state.would_be = materials.add(material(WOULD_BE_BRIGHTNESS, DOT_PERIOD, DOT_FILL));
    }

    for (entity, leg) in &existing {
        if stale.contains(&leg.craft) {
            commands.entity(entity).despawn();
        }
    }

    for track in missions.tracks().values().filter(|track| stale.contains(&track.craft)) {
        let Some(reference) = reference_body(&system.0, track) else { continue };
        for (index, leg) in track.legs.iter().enumerate() {
            let mut spawn = |points: Vec<DVec3>, would_be: bool| {
                if points.len() < 2 {
                    return;
                }
                let points: Vec<Vec3> =
                    points.iter().map(|p| p.to_render_scaled_f32(scale)).collect();
                commands.spawn((
                    Mesh3d(meshes.add(tube(&points))),
                    // `place_track_legs` picks among the flown looks before the leg is shown.
                    MeshMaterial3d(if would_be { state.would_be.clone() } else { state.idle.clone() }),
                    Transform::default(),
                    Visibility::Hidden,
                    // Baked about the primary and moved by transform.
                    NoFrustumCulling,
                    TrackLeg {
                        craft: track.craft,
                        start: leg.start,
                        primary: leg.primary,
                        reference,
                        anchor: (leg.start, leg.end),
                        would_be,
                    },
                ));
            };

            let (from, to) = flown_span(&system.0, leg);
            spawn(sample(leg, from, to), false);
            if let Some((from, to)) = would_be_span(&system.0, track, index) {
                spawn(sample(leg, from, to), true);
            }
        }
    }
}

pub fn place_track_legs(
    system: Res<SimSystem>,
    sim_time: Res<SimTime>,
    view: Res<MissionView>,
    view_settings: Res<ViewSettings>,
    missions: Res<Missions>,
    hover: Res<TrackHover>,
    state: Res<TrackMeshes>,
    camera: Query<&Freecam, With<PlanetariumCamera>>,
    mut legs: Query<(&TrackLeg, &mut Transform, &mut Visibility, &mut MeshMaterial3d<TrajectoryMaterial>)>,
) {
    let Ok(freecam) = camera.single() else { return };
    let scale = view_settings.distance_factor();
    let now = sim_time.time;

    // The leg in force at the hovered keyframe, or the one it ends.
    let hovered_leg = hover.0.and_then(|keyframe| {
        let track = missions.tracks().get(&keyframe.craft)?;
        let leg = track.leg_at(keyframe.time).or(track.legs.last())?;
        Some((keyframe.craft, leg.start))
    });

    for (leg, mut transform, mut visibility, mut material) in legs.iter_mut() {
        if !leg.would_be {
            let hovered = hovered_leg == Some((leg.craft, leg.start));
            let wanted = state.flown(leg.in_flight(now), hovered);
            if material.0 != *wanted {
                material.0 = wanted.clone();
            }
        }
        let origin = (!leg.would_be || view.show_would_be)
            .then(|| leg_origin(&system.0, leg, now))
            .flatten();
        let Some(origin) = origin else {
            *visibility = Visibility::Hidden;
            continue;
        };
        transform.translation = origin.to_render_relative(scale, freecam.bevy_pos);
        *visibility = Visibility::Visible;
    }
}

pub fn sync_track_materials(
    settings: Res<Settings>,
    color_grading: Single<&ColorGrading>,
    state: Res<TrackMeshes>,
    mut materials: ResMut<Assets<TrajectoryMaterial>>,
) {
    let exposure = color_grading.global.exposure;
    let glow_gain = settings.display.glow.brightness_multiplier();
    for handle in state.materials() {
        let stale = materials
            .get(handle)
            .is_some_and(|m| m.exposure != exposure || m.glow_gain != glow_gain);
        if stale && let Some(mut material) = materials.get_mut(handle) {
            material.exposure = exposure;
            material.glow_gain = glow_gain;
        }
    }
}

pub fn draw_craft_markers(
    missions: Res<Missions>,
    system: Res<SimSystem>,
    sim_time: Res<SimTime>,
    view_settings: Res<ViewSettings>,
    hover: Res<TrackHover>,
    mut contexts: EguiContexts,
    cameras: Query<(&Camera, &Transform, &Freecam), With<PlanetariumCamera>>,
) {
    let Ok(ctx) = contexts.ctx_mut() else { return };
    let Ok((camera, camera_transform, freecam)) = cameras.single() else { return };
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::new("craft_markers"),
    ));
    let scale = view_settings.distance_factor();
    let color = CRAFT_COLOR;
    // The camera's `GlobalTransform` is a frame stale until `PostUpdate`.
    let camera_global = GlobalTransform::from(*camera_transform);

    for track in missions.tracks().values() {
        let Some((position, _)) = track.state_at(&system.0, sim_time.time) else { continue };
        let world = position.to_render_relative(scale, freecam.bevy_pos);
        let Ok(screen) = camera.world_to_viewport(&camera_global, world) else { continue };
        let center = egui::pos2(screen.x, screen.y);
        const HALF: f32 = 5.0;
        painter.add(egui::Shape::closed_line(
            vec![
                center + egui::vec2(0.0, -HALF),
                center + egui::vec2(HALF, 0.0),
                center + egui::vec2(0.0, HALF),
                center + egui::vec2(-HALF, 0.0),
            ],
            egui::Stroke::new(1.5, color),
        ));
        painter.text(
            center + egui::vec2(0.0, -HALF - 3.0),
            egui::Align2::CENTER_BOTTOM,
            &track.name,
            egui::FontId::proportional(13.0),
            color,
        );
    }

    let ring = hover.0.and_then(|keyframe| {
        let track = missions.tracks().get(&keyframe.craft)?;
        let position = drawn_position(&system.0, track, keyframe.time, sim_time.time)?;
        let world = position.to_render_relative(scale, freecam.bevy_pos);
        let screen = camera.world_to_viewport(&camera_global, world).ok()?;
        Some((egui::pos2(screen.x, screen.y), keyframe.name))
    });
    if let Some((center, name)) = ring {
        painter.circle_stroke(center, 9.0, egui::Stroke::new(1.5, color));
        painter.text(
            center + egui::vec2(0.0, 12.0),
            egui::Align2::CENTER_TOP,
            name,
            egui::FontId::proportional(12.0),
            color,
        );
    }
}

/// Where a point of a track at `time` is drawn with the clock at `now`: on its leg's tube,
/// which is not where the craft was in space unless `time` is `now`.
pub(crate) fn drawn_position(system: &System, track: &Track, time: Instant, now: Instant) -> Option<DVec3> {
    let leg = track.leg_at(time).or(track.legs.last())?;
    let placed = TrackLeg {
        craft: track.craft,
        start: leg.start,
        primary: leg.primary,
        reference: reference_body(system, track)?,
        anchor: (leg.start, leg.end),
        would_be: false,
    };
    Some(leg_origin(system, &placed, now)? + leg.local_state_at(time)?.0)
}

fn leg_origin(system: &System, leg: &TrackLeg, now: Instant) -> Option<DVec3> {
    let reference = system.index_of(leg.reference)?;
    let reference_now = system.position(reference);
    if leg.primary == leg.reference {
        return Some(reference_now);
    }
    let primary = system.index_of(leg.primary)?;
    let (start, end) = leg.anchor;
    let anchor = end.map_or(now, |end| now.min(end)).max(start);
    let (primary_then, _) = propagate::state_at(system, primary, anchor)?;
    let (reference_then, _) = propagate::state_at(system, reference, anchor)?;
    Some(reference_now + primary_then - reference_then)
}

/// The nearest body every leg's primary is, or descends from.
fn reference_body(system: &System, track: &Track) -> Option<BodyId> {
    let lineage = |id: BodyId| -> Option<Vec<BodyIndex>> {
        let mut chain = vec![system.index_of(id)?];
        while let Some(parent) = system.parent(*chain.last()?) {
            chain.push(parent);
        }
        chain.reverse();
        Some(chain)
    };
    let mut shared = lineage(track.legs.first()?.primary)?;
    for leg in &track.legs[1..] {
        let other = lineage(leg.primary)?;
        let agree = shared.iter().zip(&other).take_while(|(a, b)| a == b).count();
        shared.truncate(agree);
    }
    shared.last().map(|&index| system.id(index))
}

/// The stretch of a leg the craft flies, cut to one revolution.
fn flown_span(system: &System, leg: &Leg) -> (Instant, Instant) {
    let to = match (&leg.motion, leg.end, leg.period()) {
        (Motion::Burn(table), _, _) => table.end(),
        (_, Some(end), Some(period)) => end.min(leg.start + period),
        (_, Some(end), None) => end,
        (_, None, Some(period)) => leg.start + period,
        (_, None, None) => open_reach(system, leg, leg.start),
    };
    (leg.start, to)
}

/// Where the craft would have gone past the end of leg `index`. `None` unless something
/// changed its course: a sphere exit, an impact or the craft's end does not.
fn would_be_span(system: &System, track: &Track, index: usize) -> Option<(Instant, Instant)> {
    let leg = &track.legs[index];
    let end = leg.end?;
    if !matches!(leg.motion, Motion::Coast { .. }) {
        return None;
    }
    let broken = track.keyframes.iter().filter(|k| k.time == end).all(|k| {
        !matches!(
            k.kind,
            KeyframeKind::SoiExit(_) | KeyframeKind::Impact(_) | KeyframeKind::End | KeyframeKind::Dock
        )
    });
    if !broken {
        return None;
    }
    match leg.period() {
        Some(period) => {
            let flown = end - leg.start;
            (flown < period * 0.99).then(|| (end, leg.start + period))
        }
        None => Some((end, open_reach(system, leg, end))),
    }
}

/// When an open coast followed from `from` leaves its primary's sphere, or reaches
/// [`OPEN_ARC_REACH`] if the primary has none.
fn open_reach(system: &System, leg: &Leg, from: Instant) -> Instant {
    let radius_at = |time| leg.local_state_at(time).map(|(position, _)| position.length());
    let limit = system
        .index_of(leg.primary)
        .and_then(|primary| influence::soi_at(system, primary, from))
        .map(|soi| soi.bounding_radius())
        .or_else(|| radius_at(from).map(|radius| radius * OPEN_ARC_REACH));
    let Some(limit) = limit else { return from };

    let inside = |span: f64| {
        radius_at(from + TimeDelta::from_seconds(span)).is_some_and(|radius| radius < limit)
    };
    let (mut near, mut far) = (0.0, 60.0);
    for _ in 0..48 {
        if !inside(far) {
            break;
        }
        (near, far) = (far, far * 2.0);
    }
    for _ in 0..16 {
        let middle = 0.5 * (near + far);
        if inside(middle) { near = middle } else { far = middle }
    }
    from + TimeDelta::from_seconds(far)
}

/// Positions about the leg's primary from `from` to `to`, meters.
fn sample(leg: &Leg, from: Instant, to: Instant) -> Vec<DVec3> {
    sample_timed(leg, from, to).into_iter().map(|(_, position)| position).collect()
}

/// The stretch of `leg` its tube is baked from, as instants and positions about its
/// primary.
pub(super) fn flown_samples(system: &System, leg: &Leg) -> Vec<(Instant, DVec3)> {
    let (from, to) = flown_span(system, leg);
    sample_timed(leg, from, to)
}

fn sample_timed(leg: &Leg, from: Instant, to: Instant) -> Vec<(Instant, DVec3)> {
    let span = to - from;
    if !span.is_finite() || span.to_seconds() <= 0.0 {
        return Vec::new();
    }
    let at = |time: Instant| leg.local_state_at(time).map(|(p, _)| p).filter(|p| p.is_finite());
    let mut points: Vec<(Instant, DVec3)> = (0..=BASE_SAMPLES)
        .filter_map(|i| {
            let time = from + span * (i as f64 / BASE_SAMPLES as f64);
            Some((time, at(time)?))
        })
        .collect();

    for _ in 0..MAX_REFINE_PASSES {
        if points.len() < 3 || points.len() > MAX_SAMPLES {
            break;
        }
        let mut split = vec![false; points.len() - 1];
        for i in 1..points.len() - 1 {
            let before = points[i].1 - points[i - 1].1;
            let after = points[i + 1].1 - points[i].1;
            if before.angle_between(after) > MAX_BEND {
                split[i - 1] = true;
                split[i] = true;
            }
        }
        if !split.contains(&true) {
            break;
        }
        let mut refined = Vec::with_capacity(points.len() * 2);
        for (i, point) in points.iter().enumerate() {
            refined.push(*point);
            if split.get(i) == Some(&true) {
                let time = point.0 + (points[i + 1].0 - point.0) * 0.5;
                if let Some(position) = at(time) {
                    refined.push((time, position));
                }
            }
        }
        points = refined;
    }
    points
}

/// Distance along the polyline to each point, in the units of the points.
fn path_distances(points: &[Vec3]) -> Vec<f64> {
    let mut along = 0.0;
    let mut previous = points.first().copied().unwrap_or_default();
    points
        .iter()
        .map(|&point| {
            along += f64::from(point.distance(previous));
            previous = point;
            along
        })
        .collect()
}

/// The power of two that distance along a path of `length` is split at.
///
/// One f32 cannot carry the distance. Its spacing at the far end of a path of length L is
/// about L * 1.2e-7 and the shortest dot period is 0.007 of range, so the pattern is noise
/// once range is under about L * 3e-4: 40,000 km from a leg 1 au long. A segment therefore
/// carries a whole number of steps and a remainder (see [`split_distance`]). Periods are
/// powers of two as well, so one no longer than the step divides it and the shader takes
/// the phase from the remainder alone. A longer period is at least L / 4096, which is 4096
/// spacings of the sum.
///
/// The remainder is at most a step plus a segment, and a leg has at least [`BASE_SAMPLES`]
/// segments, so its spacing is at most about L * 1.3e-9. Dots are noise under a range of
/// about L * 3e-6, 500 km from a leg 1 au long. The f32 vertex positions, spaced up to
/// 18 km at 1 au from the primary, break the tube at a longer range than that.
fn coarse_step(length: f64) -> f64 {
    if length > 0.0 && length.is_finite() { (length / COARSE_STEPS).log2().ceil().exp2() } else { 1.0 }
}

/// Distance `at`, on a segment that starts at distance `from`, as the whole steps before
/// the segment and the rest. Both ends of a segment get the same whole steps, so the rest
/// interpolates along it and is never larger than a step plus the segment's length.
fn split_distance(from: f64, at: f64, step: f64) -> (f32, f32) {
    let coarse = (from / step).floor() * step;
    (coarse as f32, (at - coarse) as f32)
}

/// A tube in the layout `trajectory.wgsl` expects, baked with no thickness: the shader
/// pushes each vertex out along its normal. Vertex color is distance along the path for
/// dashed materials: whole steps in red, the rest in green, the step in blue. These
/// materials set `distance_dim`, so red is not read as an amplitude. Each segment has its
/// own two rings, because the two segments at a point can differ in whole steps.
fn tube(points: &[Vec3]) -> Mesh {
    let segments = points.len().saturating_sub(1);
    let mut positions: Vec<[f32; 3]> = Vec::with_capacity(segments * 2 * TUBE_SIDES);
    let mut normals: Vec<[f32; 3]> = Vec::with_capacity(segments * 2 * TUBE_SIDES);
    let mut colors: Vec<[f32; 4]> = Vec::with_capacity(segments * 2 * TUBE_SIDES);
    let mut indices: Vec<u32> = Vec::with_capacity(segments * TUBE_SIDES * 6);

    // Carried from point to point so the cross-section does not twist.
    let mut side_a = Vec3::ZERO;
    let frames: Vec<(Vec3, Vec3)> = (0..points.len())
        .map(|ring| {
            let tangent = (points[(ring + 1).min(points.len() - 1)] - points[ring.saturating_sub(1)])
                .normalize_or_zero();
            side_a = (side_a - tangent * side_a.dot(tangent)).normalize_or_zero();
            if side_a == Vec3::ZERO {
                let across = if tangent.x.abs() < 0.9 { Vec3::X } else { Vec3::Y };
                side_a = tangent.cross(across).normalize_or_zero();
            }
            (side_a, tangent.cross(side_a).normalize_or_zero())
        })
        .collect();

    let along = path_distances(points);
    let step = coarse_step(along.last().copied().unwrap_or(0.0));
    for segment in 0..segments {
        for ring in [segment, segment + 1] {
            let (coarse, rest) = split_distance(along[segment], along[ring], step);
            let (side_a, side_b) = frames[ring];
            for side in 0..TUBE_SIDES {
                let (sin, cos) = (std::f32::consts::TAU * side as f32 / TUBE_SIDES as f32).sin_cos();
                positions.push(points[ring].into());
                normals.push((side_a * cos + side_b * sin).into());
                colors.push([coarse, rest, step as f32, 1.0]);
            }
        }
        let base = (segment * 2 * TUBE_SIDES) as u32;
        let next = base + TUBE_SIDES as u32;
        for side in 0..TUBE_SIDES as u32 {
            let side_next = (side + 1) % TUBE_SIDES as u32;
            indices.extend_from_slice(&[
                base + side, base + side_next, next + side,
                base + side_next, next + side_next, next + side,
            ]);
        }
    }

    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, VertexAttributeValues::Float32x4(colors));
    mesh.insert_indices(Indices::U32(indices));
    mesh
}

#[cfg(test)]
mod tests {
    use super::*;
    use em_mission::{
        AuthorId, CraftId, Event, EventId, EventKind, MissionLog, Options, OrbitElements, compile, plan,
    };
    use em_sim::crossing::BodyPath;
    use em_sim::presets::soi_test;

    fn seconds(s: f64) -> Instant {
        Instant::J2000 + TimeDelta::from_seconds(s)
    }

    /// A craft parked about Earth, then sent at Luna: two Earth legs and a Luna leg.
    fn lunar_flight() -> (System, Track) {
        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        propagate::evaluate_at(&mut system, Instant::J2000);
        let craft = CraftId::new();
        let event = |time, kind| Event { id: EventId::new(), author: AuthorId::new(), craft, time, kind };
        let mut log = MissionLog::new();
        log.insert(event(seconds(0.0), EventKind::Deploy {
            name: "Ship".into(),
            mass_kg: 1000.0,
            primary: "Earth".into(),
            orbit: OrbitElements::circular(6.771e6, 0.0),
        }));
        let parked = compile(&system, &log, &Options::default());
        let luna = system.by_name("Luna").unwrap();
        let transfer = plan::transfer(
            &system,
            &parked.tracks[&craft],
            seconds(1_500.0),
            &BodyPath::new(&system, luna),
            seconds(1_500.0) + TimeDelta::from_days(3.0),
        )
        .expect("a transfer exists");
        log.insert(event(transfer.depart, transfer.departure_impulse()));
        let track = compile(&system, &log, &Options::default()).tracks.remove(&craft).unwrap();
        (system, track)
    }

    fn drawn(reference: BodyId, leg: &Leg) -> TrackLeg {
        TrackLeg {
            craft: CraftId::from_u128(1),
            start: leg.start,
            primary: leg.primary,
            reference,
            anchor: (leg.start, leg.end),
            would_be: false,
        }
    }

    #[test]
    fn a_leg_about_a_moon_joins_the_leg_before_it_until_the_craft_arrives() {
        let (system, track) = lunar_flight();
        let earth = system.id(system.by_name("Earth").unwrap());
        let luna = system.id(system.by_name("Luna").unwrap());
        assert_eq!(reference_body(&system, &track), Some(earth));

        let [_, coast, approach] = &track.legs[..] else { panic!("{} legs", track.legs.len()) };
        assert_eq!((coast.primary, approach.primary), (earth, luna));

        let now = seconds(3_000.0);
        let end_of_coast = leg_origin(&system, &drawn(earth, coast), now).unwrap()
            + sample(coast, coast.start, coast.end.unwrap()).last().copied().unwrap();
        let (from, to) = flown_span(&system, approach);
        let start_of_approach = leg_origin(&system, &drawn(earth, approach), now).unwrap()
            + sample(approach, from, to)[0];
        // The compiler restarts a leg a second of flight past the crossing.
        assert!((end_of_coast - start_of_approach).length() < 5_000.0,
            "legs are {} m apart", (end_of_coast - start_of_approach).length());
    }

    #[test]
    fn a_leg_in_flight_is_drawn_about_its_primary_now() {
        let (mut system, track) = lunar_flight();
        let earth = system.id(system.by_name("Earth").unwrap());
        let approach = track.legs.last().unwrap();
        let now = approach.start + TimeDelta::from_seconds(600.0);
        propagate::evaluate_at(&mut system, now);
        let origin = leg_origin(&system, &drawn(earth, approach), now).unwrap();
        let luna = system.position(system.by_name("Luna").unwrap());
        assert!((origin - luna).length() < 1.0);
    }

    #[test]
    fn a_broken_orbit_shows_the_rest_of_its_revolution() {
        let (system, track) = lunar_flight();
        let parked = &track.legs[0];
        let (from, to) = would_be_span(&system, &track, 0).expect("the impulse broke this orbit");
        assert_eq!(from, parked.end.unwrap());
        assert_eq!(to, parked.start + parked.period().unwrap());
        // Ended by reaching Luna's sphere: shown. Ended on Luna's surface: not.
        assert!(would_be_span(&system, &track, 1).is_some());
        assert!(would_be_span(&system, &track, 2).is_none());
    }

    #[test]
    fn exactly_the_leg_holding_the_clock_is_in_flight() {
        let (system, track) = lunar_flight();
        let earth = system.id(system.by_name("Earth").unwrap());
        let legs: Vec<TrackLeg> = track.legs.iter().map(|leg| drawn(earth, leg)).collect();
        let flying = |now| -> Vec<Instant> {
            legs.iter().filter(|leg| leg.in_flight(now)).map(|leg| leg.start).collect()
        };

        let coast = &track.legs[1];
        assert_eq!(flying(coast.start + TimeDelta::from_seconds(60.0)), [coast.start]);
        // An instant shared by two legs belongs to the later one, as in `Track::leg_at`.
        assert_eq!(flying(coast.start), [coast.start]);
        assert_eq!(flying(coast.end.unwrap()), [track.legs[2].start]);
        assert!(flying(track.legs[0].start - TimeDelta::from_seconds(1.0)).is_empty());
        for now in [seconds(10.0), seconds(1_500.0), seconds(90_000.0)] {
            assert_eq!(flying(now), [track.leg_at(now).unwrap().start]);
        }

        let last = track.legs.last().unwrap();
        let past_the_end = last.end.unwrap() + TimeDelta::from_days(1.0);
        assert!(flying(past_the_end).is_empty());
        let open = TrackLeg { anchor: (last.start, None), ..drawn(earth, last) };
        assert!(open.in_flight(past_the_end));
        assert!(!open.in_flight(last.start - TimeDelta::from_seconds(1.0)));
    }

    fn tube_colors(points: &[Vec3]) -> Vec<[f32; 4]> {
        match tube(points).attribute(Mesh::ATTRIBUTE_COLOR) {
            Some(VertexAttributeValues::Float32x4(colors)) => colors.clone(),
            _ => panic!("the tube has no vertex color"),
        }
    }

    #[test]
    fn a_tube_carries_distance_along_its_path_in_vertex_color() {
        let (_, track) = lunar_flight();
        let coast = &track.legs[1];
        let points: Vec<Vec3> = sample(coast, coast.start, coast.end.unwrap())
            .iter()
            .map(|p| (*p * 1e-6).as_vec3())
            .collect();
        let length: f64 = points.windows(2).map(|w| f64::from(w[0].distance(w[1]))).sum();

        let along = path_distances(&points);
        assert_eq!(along.len(), points.len());
        assert_eq!(along[0], 0.0);
        assert!(along.windows(2).all(|w| w[1] > w[0]));
        let end = *along.last().unwrap();
        assert!((end - length).abs() < length * 1e-9, "{end} against {length}");

        let step = coarse_step(end);
        assert_eq!(step.log2().fract(), 0.0);
        assert!(end / step <= COARSE_STEPS && end / step > COARSE_STEPS / 2.0);

        let colors = tube_colors(&points);
        assert_eq!(colors.len(), (points.len() - 1) * 2 * TUBE_SIDES);
        for (segment, vertices) in colors.chunks(2 * TUBE_SIDES).enumerate() {
            let (first, second) = vertices.split_at(TUBE_SIDES);
            for (ring, vertices) in [(segment, first), (segment + 1, second)] {
                for [coarse, rest, baked_step, t] in vertices.iter().copied() {
                    assert_eq!((f64::from(baked_step), t), (step, 1.0));
                    assert_eq!(coarse, first[0][0]);
                    assert_eq!((f64::from(coarse) / step).fract(), 0.0);
                    let sum = f64::from(coarse) + f64::from(rest);
                    assert!((sum - along[ring]).abs() < end * 1e-7, "{sum} against {}", along[ring]);
                }
            }
            assert!(second[0][1] > first[0][1] && first[0][1] >= 0.0);
        }
    }

    /// The shader's phase for a period no longer than the step: `fract(rest / period)`.
    #[test]
    fn the_rest_gives_the_phase_of_a_short_period_at_the_far_end_of_a_long_path() {
        // A period 2^-26 of the length, on segments 2^-10 of it.
        let points: Vec<Vec3> = (0..=1000).map(|i| Vec3::new(i as f32 * 4.5e9, 0.0, 0.0)).collect();
        let along = path_distances(&points);
        let length = *along.last().unwrap();
        let step = coarse_step(length);
        let period = 65_536.0_f64;
        assert!(period <= step);
        // One f32 for the whole distance is spaced wider than the period out here.
        assert!(f64::from(f32::EPSILON) * length > period);

        let colors = tube_colors(&points);
        let far_end = &colors[colors.len() - TUBE_SIDES..];
        let rest = far_end[0][1];
        let from_rest = (rest / period as f32).fract();
        let exact = ((length / period).fract()) as f32;
        let apart = (from_rest - exact).abs();
        assert!(apart.min(1.0 - apart) < 0.02, "{from_rest} against {exact}");
    }

    #[test]
    fn samples_crowd_where_the_path_bends() {
        let (system, track) = lunar_flight();
        let coast = &track.legs[1];
        let points = sample(coast, coast.start, coast.end.unwrap());
        assert!(points.len() > BASE_SAMPLES + 1);
        let bends = points.windows(3).map(|w| (w[1] - w[0]).angle_between(w[2] - w[1]));
        let sharpest = bends.fold(0.0, f64::max);
        assert!(sharpest <= MAX_BEND * 1.01, "a bend of {sharpest} rad is left");
        let _ = system;
    }
}
