//! Craft tracks: the legs a craft flies, where it would have gone, and where it is now.
//!
//! Where a track is drawn follows its [`Frame`]. About its primary, each leg is its path
//! about that body, placed where the body is now, so legs about different bodies do not
//! meet. About one body for the whole track, or in the ecliptic frame, each point is where
//! the craft is at that instant, so legs meet and a leg about a body that moves in the
//! frame is stretched along that body's path. `docs/missions.md` has the rest.

use std::collections::{BTreeMap, BTreeSet};

use bevy::asset::RenderAssetUsages;
use bevy::camera::visibility::NoFrustumCulling;
use bevy::math::DVec3;
use bevy::prelude::*;
use bevy::render::view::ColorGrading;
use bevy_egui::{EguiContexts, egui};
use bevy_mesh::{Indices, PrimitiveTopology, VertexAttributeValues};
use em_foundations::time::{Instant, TimeDelta};
use em_mission::{CraftId, KeyframeKind, Leg, Motion, Track};
use em_sim::id::BodyId;
use em_sim::system::System;
use em_sim::{influence, propagate};

use crate::body::universe::save::ViewSettings;
use crate::camera::{Freecam, PlanetariumCamera};
use crate::gui::planetarium::FocusedBodyState;
use crate::gui::settings::{PathSettings, PositionReference, Settings};
use crate::missions::{Missions, TrackHover};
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
const CRAFT_COLOR: egui::Color32 = egui::Color32::from_rgb(160, 235, 190);
const SELECTED_CRAFT_COLOR: egui::Color32 = egui::Color32::from_rgb(255, 170, 70);

/// The color of what is drawn over the view for a craft, matching its track.
pub(super) fn overlay_color(focused: &FocusedBodyState, craft: CraftId) -> egui::Color32 {
    if focused.is_selected(&em_mission::install::body_name(craft)) { SELECTED_CRAFT_COLOR } else { CRAFT_COLOR }
}

#[derive(Component)]
pub struct TrackLeg {
    craft: CraftId,
    /// The id of the craft's body, which the show/hide panel and the selection go by.
    body: String,
    /// When the leg starts, which also tells it apart from the craft's other legs.
    start: Instant,
    /// The [`leg_turn`] the mesh was baked for.
    turn: i64,
    /// When the craft is on this leg.
    span: (Instant, Option<Instant>),
    origin: Origin,
    would_be: bool,
}

impl TrackLeg {
    /// Whether the craft is on this leg at `now`. A leg with no end is flown from its start
    /// onward, and an instant shared by two legs belongs to the later one.
    fn in_flight(&self, now: Instant) -> bool {
        let (start, end) = self.span;
        start <= now && end.is_none_or(|end| now < end)
    }

    /// Whether `paths` leaves this leg drawn at `now`. The rest of an orbit goes with the
    /// leg it completes, so it is hidden with a finished leg too.
    fn kept(&self, paths: PathSettings, now: Instant) -> bool {
        let past = self.span.1.is_some_and(|end| end <= now);
        (paths.show_past || !past) && (paths.show_complete_orbit || !self.would_be)
    }
}

/// Linear color of a craft's track. Paler than a body's orbit line.
const CRAFT_TRACK_COLOR: LinearRgba = LinearRgba::new(0.42, 0.9, 0.6, 1.0);
/// Linear color of the selected thing's path, craft or body.
pub(super) const SELECTED_PATH_COLOR: LinearRgba = LinearRgba::new(1.0, 0.55, 0.12, 1.0);

/// One material per look a leg can have, in one color.
#[derive(Default)]
struct Looks {
    /// The leg in flight is solid.
    in_flight: Handle<TrajectoryMaterial>,
    /// A flown leg, or one to come, is dashed.
    idle: Handle<TrajectoryMaterial>,
    in_flight_hovered: Handle<TrajectoryMaterial>,
    idle_hovered: Handle<TrajectoryMaterial>,
    /// Where the craft would have gone is dotted.
    would_be: Handle<TrajectoryMaterial>,
}

impl Looks {
    fn all(&self) -> [&Handle<TrajectoryMaterial>; 5] {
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

/// A leg changes look or color by taking another handle.
#[derive(Resource, Default)]
pub struct TrackMeshes {
    plain: Looks,
    selected: Looks,
    /// View scale the meshes were baked at.
    built: Option<f64>,
    /// What each craft's legs were baked from.
    baked: BTreeMap<CraftId, BakedFrom>,
    /// Real seconds since startup when legs were last baked again for a new revolution.
    turned_at: f64,
}

/// A track's print, its frame, and a print of the bodies the frame draws it against.
pub(super) type BakedFrom = (u64, Frame, u64);

/// What `craft`'s legs have to be baked from at `now`. `None` for a craft with no track.
pub(super) fn baked_from(
    system: &System,
    missions: &Missions,
    track: &Track,
    settings: &Settings,
    focused: &FocusedBodyState,
    now: Instant,
) -> Option<BakedFrom> {
    let frame = craft_frame(system, track, settings, focused, now);
    Some((missions.track_print(track.craft)?, frame, bodies_print(system, track, frame)))
}

/// Changes when a body that `frame` draws `track` against moves differently. The track's
/// own print covers only its legs about their primaries. Zero when every leg is drawn
/// about its own primary, where no other body's path matters.
pub(super) fn bodies_print(system: &System, track: &Track, frame: Frame) -> u64 {
    use std::hash::{Hash, Hasher};
    if track.legs.iter().all(|leg| frame.own(leg)) {
        return 0;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for leg in &track.legs {
        // Two instants: an edit can leave a body where it was at one of them.
        for time in [leg.start, leg.start + TimeDelta::from_days(1.0)] {
            for body in [Some(leg.primary), frame.about(leg)].into_iter().flatten() {
                let state = system.index_of(body).and_then(|body| propagate::state_at(system, body, time));
                let (position, velocity) = state.unwrap_or_default();
                position.to_array().map(f64::to_bits).hash(&mut hasher);
                velocity.to_array().map(f64::to_bits).hash(&mut hasher);
            }
        }
    }
    hasher.finish()
}

/// Whether a craft's track is shown, by the rule the show/hide panel gives every body's
/// path: the row for all bodies, a tag the craft's body is in, or the row for the selected
/// body. `body` is the id of the craft's body.
pub(super) fn craft_shown(view: &ViewSettings, focused: &FocusedBodyState, body: &str) -> bool {
    view.show_trajectories
        || view.body_in_any_trajectory_tag(body)
        || (focused.is_selected(body) && view.show_selected_trajectories)
}

impl TrackMeshes {
    fn looks(&self, selected: bool) -> &Looks {
        if selected { &self.selected } else { &self.plain }
    }
}

/// Real seconds between two bakes of legs for a new revolution. At a high time warp the
/// clock enters a new revolution of a low orbit every frame.
const TURN_REBAKE_SECONDS: f64 = 0.1;

pub fn rebuild_track_legs(
    mut commands: Commands,
    missions: Res<Missions>,
    system: Res<SimSystem>,
    sim_time: Res<SimTime>,
    time: Res<Time>,
    settings: Res<Settings>,
    focused: Res<FocusedBodyState>,
    view_settings: Res<ViewSettings>,
    mut state: ResMut<TrackMeshes>,
    mut existing: Query<(Entity, &mut TrackLeg, &Mesh3d)>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<TrajectoryMaterial>>,
) {
    let scale = view_settings.distance_factor();
    let now = sim_time.time;
    let wanted: BTreeMap<CraftId, BakedFrom> = missions
        .tracks()
        .iter()
        .filter_map(|(craft, track)| {
            Some((*craft, baked_from(&system.0, &missions, track, &settings, &focused, now)?))
        })
        .collect();
    let rebake_all = state.built != Some(scale);
    let to_mesh = |drawn: &Drawn| {
        let points: Vec<Vec3> = drawn.points.iter().map(|(_, p)| p.to_render_scaled_f32(scale)).collect();
        tube(&points)
    };

    if !rebake_all && state.baked == wanted {
        // Only the clock moved. A leg drawn one revolution at a time follows it.
        let real_now = time.elapsed_secs_f64();
        if real_now - state.turned_at < TURN_REBAKE_SECONDS {
            return;
        }
        for (_, mut baked, mesh) in &mut existing {
            let Some((_, frame, _)) = wanted.get(&baked.craft) else { continue };
            let leg = missions.tracks().get(&baked.craft).and_then(|track| {
                track.legs.iter().find(|leg| leg.start == baked.start && !baked.would_be)
            });
            let Some(leg) = leg else { continue };
            let turn = leg_turn(leg, *frame, now);
            if turn == baked.turn {
                continue;
            }
            let drawn = flown(&system.0, leg, *frame, turn);
            if drawn.points.len() >= 2 {
                let _ = meshes.insert(&mesh.0, to_mesh(&drawn));
                baked.origin = drawn.origin;
            }
            baked.turn = turn;
            state.turned_at = real_now;
        }
        return;
    }
    state.built = Some(scale);
    // A dragged maneuver node changes one craft's track a frame, so the others keep theirs.
    let stale: BTreeSet<CraftId> = state
        .baked
        .keys()
        .chain(wanted.keys())
        .copied()
        .filter(|craft| rebake_all || state.baked.get(craft) != wanted.get(craft))
        .collect();
    let frame_of = |craft: CraftId| wanted.get(&craft).map(|(_, frame, _)| *frame);

    if state.plain.in_flight == Handle::default() {
        let mut looks = |base_color| {
            let mut material = |brightness, dash_period, dash_fill| {
                materials.add(TrajectoryMaterial {
                    base_color,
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
                })
            };
            Looks {
                in_flight: material(ACTUAL_BRIGHTNESS, 0.0, 1.0),
                idle: material(ACTUAL_BRIGHTNESS, DASH_PERIOD, DASH_FILL),
                in_flight_hovered: material(HOVERED_BRIGHTNESS, 0.0, 1.0),
                idle_hovered: material(HOVERED_BRIGHTNESS, DASH_PERIOD, DASH_FILL),
                would_be: material(WOULD_BE_BRIGHTNESS, DOT_PERIOD, DOT_FILL),
            }
        };
        state.plain = looks(CRAFT_TRACK_COLOR);
        state.selected = looks(SELECTED_PATH_COLOR);
    }

    for (entity, leg, _) in &existing {
        if stale.contains(&leg.craft) {
            commands.entity(entity).despawn();
        }
    }

    for track in missions.tracks().values().filter(|track| stale.contains(&track.craft)) {
        let Some(frame) = frame_of(track.craft) else { continue };
        let body = em_mission::install::body_name(track.craft);
        for (index, leg) in track.legs.iter().enumerate() {
            let turn = leg_turn(leg, frame, now);
            let mut spawn = |drawn: Drawn, would_be: bool| {
                if drawn.points.len() < 2 {
                    return;
                }
                commands.spawn((
                    Mesh3d(meshes.add(to_mesh(&drawn))),
                    // `place_track_legs` picks the look before the leg is shown.
                    MeshMaterial3d(state.plain.idle.clone()),
                    Transform::default(),
                    Visibility::Hidden,
                    // Moved by transform.
                    NoFrustumCulling,
                    TrackLeg {
                        craft: track.craft,
                        body: body.clone(),
                        start: leg.start,
                        turn,
                        span: (leg.start, leg.end),
                        origin: drawn.origin,
                        would_be,
                    },
                ));
            };

            spawn(flown(&system.0, leg, frame, turn), false);
            if let Some((from, to)) = would_be_span(&system.0, track, index, frame) {
                spawn(draw(&system.0, leg, from, to, frame), true);
            }
        }
    }
    state.baked = wanted;
}

pub fn place_track_legs(
    system: Res<SimSystem>,
    sim_time: Res<SimTime>,
    settings: Res<Settings>,
    view_settings: Res<ViewSettings>,
    missions: Res<Missions>,
    hover: Res<TrackHover>,
    state: Res<TrackMeshes>,
    focused: Res<FocusedBodyState>,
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
        let looks = state.looks(focused.is_selected(&leg.body));
        let wanted = if leg.would_be {
            &looks.would_be
        } else {
            let hovered = hovered_leg == Some((leg.craft, leg.start));
            looks.flown(leg.in_flight(now), hovered)
        };
        if material.0 != *wanted {
            material.0 = wanted.clone();
        }
        let shown = craft_shown(&view_settings, &focused, &leg.body) && leg.kept(settings.paths, now);
        let origin = shown
            .then(|| leg.origin.now(&system.0))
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
    for handle in state.plain.all().into_iter().chain(state.selected.all()) {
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
    settings: Res<Settings>,
    focused: Res<FocusedBodyState>,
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
    // The camera's `GlobalTransform` is a frame stale until `PostUpdate`.
    let camera_global = GlobalTransform::from(*camera_transform);

    for track in missions.tracks().values() {
        let Some((position, _)) = track.state_at(&system.0, sim_time.time) else { continue };
        let world = position.to_render_relative(scale, freecam.bevy_pos);
        let Ok(screen) = camera.world_to_viewport(&camera_global, world) else { continue };
        let center = egui::pos2(screen.x, screen.y);
        let color = overlay_color(&focused, track.craft);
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
    }

    let ring = hover.0.and_then(|keyframe| {
        let track = missions.tracks().get(&keyframe.craft)?;
        let frame = craft_frame(&system.0, track, &settings, &focused, sim_time.time);
        let position = drawn_position(&system.0, track, keyframe.time, frame, sim_time.time)?;
        let world = position.to_render_relative(scale, freecam.bevy_pos);
        let screen = camera.world_to_viewport(&camera_global, world).ok()?;
        Some((egui::pos2(screen.x, screen.y), keyframe.name, overlay_color(&focused, keyframe.craft)))
    });
    if let Some((center, name, color)) = ring {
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

/// What a track's points are measured from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Frame {
    /// Each leg's own primary.
    Primary,
    /// One body for every leg.
    Body(BodyId),
    /// Points are positions in the ecliptic frame, measured from no body.
    Ecliptic,
}

impl Frame {
    /// The body `leg` is drawn about. `None` in the ecliptic frame.
    fn about(self, leg: &Leg) -> Option<BodyId> {
        match self {
            Frame::Primary => Some(leg.primary),
            Frame::Body(body) => Some(body),
            Frame::Ecliptic => None,
        }
    }

    /// True when `leg` is drawn as its path about its own primary, where every revolution
    /// of a closed leg is the same curve.
    pub(super) fn own(self, leg: &Leg) -> bool {
        self.about(leg) == Some(leg.primary)
    }
}

/// The frame `reference` gives `track` at `now`. [`PositionReference::Parent`] is the body
/// that the primary of the leg in flight orbits, or that primary when it orbits nothing.
/// Before the first leg that is the first leg's primary, and after the last, the last's.
pub(crate) fn track_frame(system: &System, track: &Track, reference: PositionReference, now: Instant) -> Frame {
    match reference {
        PositionReference::Primary => Frame::Primary,
        PositionReference::Ecliptic => Frame::Ecliptic,
        PositionReference::Parent => {
            let leg = track
                .leg_at(now)
                .or_else(|| track.legs.first().filter(|first| now < first.start))
                .or(track.legs.last());
            let primary = leg.and_then(|leg| system.index_of(leg.primary));
            match primary {
                Some(primary) => Frame::Body(system.id(system.parent(primary).unwrap_or(primary))),
                None => Frame::Primary,
            }
        }
    }
}

/// [`track_frame`] for the reference the settings give this craft: the focused one's when
/// the craft is focused or is the focused craft's target.
pub(crate) fn craft_frame(
    system: &System,
    track: &Track,
    settings: &Settings,
    focused: &FocusedBodyState,
    now: Instant,
) -> Frame {
    let selected = focused.is_selected(&em_mission::install::body_name(track.craft));
    track_frame(system, track, settings.frames.position(selected), now)
}

/// Where the craft at `time` is, measured from what `frame` draws `leg` about.
fn place(system: &System, leg: &Leg, frame: Frame, time: Instant) -> Option<DVec3> {
    let local = leg.local_state_at(time)?.0;
    if frame.own(leg) {
        return Some(local);
    }
    let primary = propagate::state_at(system, system.index_of(leg.primary)?, time)?.0;
    let about = match frame.about(leg) {
        Some(body) => propagate::state_at(system, system.index_of(body)?, time)?.0,
        None => DVec3::ZERO,
    };
    Some(primary - about + local)
}

/// Where the point of a track the craft is at at `time` is drawn. That is where the craft
/// is in space at `time` only in the ecliptic frame.
pub(crate) fn drawn_position(
    system: &System,
    track: &Track,
    time: Instant,
    frame: Frame,
    now: Instant,
) -> Option<DVec3> {
    let leg = track.leg_at(time).or(track.legs.last())?;
    // Where only one revolution of the leg is drawn, the point is the one the craft is at
    // a whole number of periods from `time`.
    let (from, to) = flown_span(system, leg, frame, leg_turn(leg, frame, now));
    let time = match revolution_drawn(leg, frame) {
        Some(period) if !(from..to).contains(&time) => {
            let turns = ((time - from).to_seconds() / period.to_seconds()).floor();
            (time - period * turns).min(to)
        }
        _ => time,
    };
    let about = match frame.about(leg) {
        Some(body) => system.position(system.index_of(body)?),
        None => DVec3::ZERO,
    };
    Some(about + place(system, leg, frame, time)?)
}

/// Where baked points are measured from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Origin {
    /// A body, wherever it is now.
    Body(BodyId),
    /// A place in the ecliptic frame, meters. The points are measured from it and not
    /// from the system's origin so that the mesh keeps its precision far from there.
    Fixed(DVec3),
}

impl Origin {
    pub(super) fn now(self, system: &System) -> Option<DVec3> {
        match self {
            Origin::Body(body) => Some(system.position(system.index_of(body)?)),
            Origin::Fixed(place) => Some(place),
        }
    }
}

/// A stretch of a leg as it is drawn.
pub(super) struct Drawn {
    /// Instants on the leg and positions from `origin`, meters.
    pub points: Vec<(Instant, DVec3)>,
    pub origin: Origin,
}

fn draw(system: &System, leg: &Leg, from: Instant, to: Instant, frame: Frame) -> Drawn {
    let place = |time: Instant| place(system, leg, frame, time);
    let drawn = match frame.about(leg) {
        Some(body) => Drawn { points: sample_timed(from, to, place), origin: Origin::Body(body) },
        None => {
            let anchor = place(from).unwrap_or_default();
            let points = sample_timed(from, to, |time| Some(place(time)? - anchor));
            Drawn { points, origin: Origin::Fixed(anchor) }
        }
    };
    // A body that is integrated has no state at another instant, so the leg cannot be
    // placed against it. It is drawn about its primary instead of not at all.
    if drawn.points.len() < 2 && !frame.own(leg) {
        return draw(system, leg, from, to, Frame::Primary);
    }
    drawn
}

/// The stretch of `leg` the craft flies, as its tube is baked for [`leg_turn`] `turn`.
pub(super) fn flown(system: &System, leg: &Leg, frame: Frame, turn: i64) -> Drawn {
    let (from, to) = flown_span(system, leg, frame, turn);
    draw(system, leg, from, to, frame)
}

/// A closed leg with more revolutions than this is drawn one revolution at a time when it
/// is not drawn about its own primary. The samples a leg gets cannot follow more.
const MAX_DRAWN_REVOLUTIONS: f64 = 16.0;

/// The period of a leg that is drawn one revolution at a time: a closed coast outside its
/// own primary's frame, where each revolution is in a different place, that has no end or
/// more than [`MAX_DRAWN_REVOLUTIONS`].
fn revolution_drawn(leg: &Leg, frame: Frame) -> Option<TimeDelta> {
    if frame.own(leg) || !matches!(leg.motion, Motion::Coast { .. }) {
        return None;
    }
    let period = leg.period().filter(|period| period.to_seconds() > 0.0)?;
    let few = leg.end.is_some_and(|end| (end - leg.start).to_seconds() <= period.to_seconds() * MAX_DRAWN_REVOLUTIONS);
    (!few).then_some(period)
}

/// Which revolution of a leg that is drawn one at a time holds the clock, counted from the
/// leg's start: the first before the leg, and the last after it. Zero for any other leg.
pub(super) fn leg_turn(leg: &Leg, frame: Frame, now: Instant) -> i64 {
    let Some(period) = revolution_drawn(leg, frame) else { return 0 };
    let turns = |time: Instant| (time - leg.start).to_seconds() / period.to_seconds();
    // The last revolution is the one that ends at the leg's end, or before it.
    let last = leg.end.map_or(f64::MAX, |end| (turns(end).ceil() - 1.0).max(0.0));
    turns(now).floor().clamp(0.0, last) as i64
}

/// The stretch of a leg the craft flies. About its own primary every revolution is the
/// same path, so one is drawn. Otherwise all of them are, or revolution `turn` alone for a
/// leg [`revolution_drawn`] names.
fn flown_span(system: &System, leg: &Leg, frame: Frame, turn: i64) -> (Instant, Instant) {
    if let Some(period) = revolution_drawn(leg, frame) {
        let from = leg.start + period * turn as f64;
        return (from, leg.end.map_or(from + period, |end| end.min(from + period)));
    }
    match (&leg.motion, leg.end, leg.period()) {
        (Motion::Burn(table), _, _) => (leg.start, table.end()),
        (_, Some(end), Some(period)) if frame.own(leg) => (leg.start, end.min(leg.start + period)),
        (_, Some(end), _) => (leg.start, end),
        (_, None, Some(period)) => (leg.start, leg.start + period),
        (_, None, None) => (leg.start, open_reach(system, leg, leg.start)),
    }
}

/// Where the craft would have gone past the end of leg `index`, had it stayed on that
/// orbit. `None` after an impact, a dock or the craft's end, and after leaving the
/// primary's sphere on an orbit with no period, which has nothing more inside it.
fn would_be_span(
    system: &System,
    track: &Track,
    index: usize,
    frame: Frame,
) -> Option<(Instant, Instant)> {
    let leg = &track.legs[index];
    let end = leg.end?;
    if !matches!(leg.motion, Motion::Coast { .. }) {
        return None;
    }
    let closed = leg.period().is_some();
    let broken = track.keyframes.iter().filter(|k| k.time == end).all(|k| match k.kind {
        KeyframeKind::Impact(_) | KeyframeKind::End | KeyframeKind::Dock => false,
        KeyframeKind::SoiExit(_) => closed,
        _ => true,
    });
    if !broken {
        return None;
    }
    match leg.period() {
        // The next revolution is somewhere else.
        Some(period) if !frame.own(leg) => Some((end, end + period)),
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

/// `at` from `from` to `to`, closer together where the path bends.
fn sample_timed(
    from: Instant,
    to: Instant,
    at: impl Fn(Instant) -> Option<DVec3>,
) -> Vec<(Instant, DVec3)> {
    let span = to - from;
    if !span.is_finite() || span.to_seconds() <= 0.0 {
        return Vec::new();
    }
    let at = |time: Instant| at(time).filter(|p| p.is_finite());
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
pub(super) fn tube(points: &[Vec3]) -> Mesh {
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

    fn event(craft: CraftId, time: Instant, kind: EventKind) -> Event {
        Event { id: EventId::new(), author: AuthorId::new(), craft, time, kind }
    }

    /// A craft left in a low orbit about Earth.
    fn parked_flight() -> (System, MissionLog, CraftId) {
        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        propagate::evaluate_at(&mut system, Instant::J2000);
        let craft = CraftId::new();
        let mut log = MissionLog::new();
        log.insert(event(craft, seconds(0.0), EventKind::Deploy {
            name: "Ship".into(),
            mass_kg: 1000.0,
            propulsion: None,
            primary: "Earth".into(),
            orbit: OrbitElements::circular(6.771e6, 0.0),
        }));
        (system, log, craft)
    }

    /// A craft parked about Earth, then sent at Luna: two Earth legs and a Luna leg.
    fn lunar_flight() -> (System, Track) {
        let (system, mut log, craft) = parked_flight();
        let event = |time, kind| event(craft, time, kind);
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

    fn drawn(leg: &Leg) -> TrackLeg {
        TrackLeg {
            craft: CraftId::from_u128(1),
            body: String::new(),
            start: leg.start,
            turn: 0,
            span: (leg.start, leg.end),
            origin: Origin::Body(leg.primary),
            would_be: false,
        }
    }

    fn sample(leg: &Leg, from: Instant, to: Instant) -> Vec<DVec3> {
        draw_points(&draw_about_primary(leg, from, to))
    }

    fn draw_about_primary(leg: &Leg, from: Instant, to: Instant) -> Drawn {
        let local = |time: Instant| leg.local_state_at(time).map(|(position, _)| position);
        Drawn { points: sample_timed(from, to, local), origin: Origin::Body(leg.primary) }
    }

    fn draw_points(drawn: &Drawn) -> Vec<DVec3> {
        drawn.points.iter().map(|(_, position)| *position).collect()
    }

    /// Outside its own primary's frame a leg about a moon has to start where the leg
    /// about the planet ends, and in the ecliptic frame each point has to be where the
    /// craft is at that instant.
    #[test]
    fn legs_about_different_bodies_meet_outside_their_own_frames() {
        let (mut system, track) = lunar_flight();
        let [_, coast, approach] = &track.legs[..] else { panic!("{} legs", track.legs.len()) };
        let now = seconds(3_000.0);
        let earth = system.id(system.by_name("Earth").unwrap());
        for frame in [Frame::Ecliptic, Frame::Body(earth)] {
            let ends = |leg: &Leg| {
                let drawn = flown(&system, leg, frame, leg_turn(leg, frame, now));
                let origin = drawn.origin.now(&system).unwrap();
                let (first, last) = (drawn.points[0], *drawn.points.last().unwrap());
                ((first.0, origin + first.1), (last.0, origin + last.1))
            };
            let (_, (_, end_of_coast)) = ends(coast);
            let ((_, start_of_approach), _) = ends(approach);
            // The compiler restarts a leg a second of flight past the crossing.
            assert!((end_of_coast - start_of_approach).length() < 5_000.0,
                "legs are {} m apart in {frame:?}", (end_of_coast - start_of_approach).length());
        }

        let arrival = coast.end.unwrap();
        let drawn = flown(&system, coast, Frame::Ecliptic, 0);
        let end_of_coast = drawn.origin.now(&system).unwrap() + drawn.points.last().unwrap().1;
        propagate::evaluate_at(&mut system, arrival);
        let (craft_then, _) = track.state_at(&system, arrival).unwrap();
        assert!((end_of_coast - craft_then).length() < 1.0);
        let ring = drawn_position(&system, &track, arrival, Frame::Ecliptic, now).unwrap();
        assert!((ring - craft_then).length() < 1.0);
    }

    #[test]
    fn about_the_primary_a_leg_is_drawn_where_its_primary_is_now() {
        let (mut system, track) = lunar_flight();
        let approach = track.legs.last().unwrap();
        // Before the craft is on the leg, and the leg still sits on Luna.
        let now = seconds(10.0);
        propagate::evaluate_at(&mut system, now);
        let drawn = flown(&system, approach, Frame::Primary, 0);
        let origin = drawn.origin.now(&system).unwrap();
        let luna = system.position(system.by_name("Luna").unwrap());
        assert_eq!(origin, luna);
        let at = drawn_position(&system, &track, approach.start, Frame::Primary, now).unwrap();
        assert!((at - (luna + drawn.points[0].1)).length() < 1.0);
    }

    /// A craft near a moon is framed by the planet, and one about the planet by the star.
    #[test]
    fn the_parent_reference_is_the_body_the_current_primary_orbits() {
        let (system, track) = lunar_flight();
        let id = |name: &str| system.id(system.by_name(name).unwrap());
        let approach = track.legs.last().unwrap();
        let near_luna = approach.start + TimeDelta::from_seconds(60.0);
        assert_eq!(track_frame(&system, &track, PositionReference::Parent, near_luna), Frame::Body(id("Earth")));
        let earth_parent = system.parent(system.by_name("Earth").unwrap()).unwrap();
        assert_eq!(
            track_frame(&system, &track, PositionReference::Parent, seconds(10.0)),
            Frame::Body(system.id(earth_parent))
        );
        // About Earth, the Earth legs are their own paths and are drawn for one revolution.
        assert!(Frame::Body(id("Earth")).own(&track.legs[0]) && !Frame::Body(id("Earth")).own(approach));
    }

    /// A closed leg with no end is one revolution about its primary. Elsewhere it is the
    /// revolution the clock is in, and a point of another revolution is drawn on that one.
    #[test]
    fn an_endless_orbit_is_drawn_for_the_revolution_the_clock_is_in() {
        let (system, log, craft) = parked_flight();
        let track = compile(&system, &log, &Options::default()).tracks.remove(&craft).unwrap();
        let [parked] = &track.legs[..] else { panic!("{} legs", track.legs.len()) };
        assert!(parked.end.is_none());
        let period = parked.period().unwrap();
        let now = parked.start + period * 3.5;
        assert_eq!(flown_span(&system, parked, Frame::Primary, 0), (parked.start, parked.start + period));
        assert_eq!(leg_turn(parked, Frame::Primary, now), 0);
        assert_eq!(leg_turn(parked, Frame::Ecliptic, now), 3);
        assert_eq!(leg_turn(parked, Frame::Ecliptic, parked.start - period), 0);
        let (from, to) = flown_span(&system, parked, Frame::Ecliptic, 3);
        assert!(from <= now && now < to && ((to - from) - period).to_seconds().abs() < 1e-6);

        let early = parked.start + period * 0.25;
        let ring = drawn_position(&system, &track, early, Frame::Ecliptic, now).unwrap();
        let drawn = flown(&system, parked, Frame::Ecliptic, 3);
        let origin = drawn.origin.now(&system).unwrap();
        let nearest = drawn.points.iter().map(|(_, p)| (origin + *p - ring).length()).fold(f64::MAX, f64::min);
        let spacing = (drawn.points[1].1 - drawn.points[0].1).length();
        assert!(nearest <= spacing, "the ring is {nearest} m from the tube");
    }

    /// A long parked leg with an end is drawn a revolution at a time too, and stops at the
    /// last one. A short one is drawn whole.
    #[test]
    fn a_leg_of_many_revolutions_is_drawn_one_at_a_time() {
        let (system, log, craft) = parked_flight();
        let track = compile(&system, &log, &Options::default()).tracks.remove(&craft).unwrap();
        let period = track.legs[0].period().unwrap();
        let ending = |revolutions: f64| Leg { end: Some(track.legs[0].start + period * revolutions), ..track.legs[0].clone() };

        let short = ending(3.5);
        assert_eq!(flown_span(&system, &short, Frame::Ecliptic, 0), (short.start, short.end.unwrap()));
        assert_eq!(leg_turn(&short, Frame::Ecliptic, short.start + period * 2.5), 0);

        let long = ending(400.5);
        assert_eq!(leg_turn(&long, Frame::Ecliptic, long.start + period * 120.25), 120);
        let after = long.end.unwrap() + period * 50.0;
        assert_eq!(leg_turn(&long, Frame::Ecliptic, after), 400);
        let (from, to) = flown_span(&system, &long, Frame::Ecliptic, 400);
        assert!(from < to && to == long.end.unwrap());
        assert_eq!(leg_turn(&long, Frame::Primary, after), 0);
    }

    #[test]
    fn a_broken_orbit_shows_the_rest_of_its_revolution() {
        let (system, track) = lunar_flight();
        let parked = &track.legs[0];
        let (from, to) = would_be_span(&system, &track, 0, Frame::Primary).expect("the impulse broke this orbit");
        assert_eq!(from, parked.end.unwrap());
        assert_eq!(to, parked.start + parked.period().unwrap());
        // Ended by reaching Luna's sphere: shown. Ended on Luna's surface: not.
        assert!(would_be_span(&system, &track, 1, Frame::Primary).is_some());
        assert!(would_be_span(&system, &track, 2, Frame::Primary).is_none());
    }

    /// An ellipse that reaches past Earth's sphere is cut where it leaves. The rest of it is
    /// shown. A hyperbola that leaves has nothing more to show.
    #[test]
    fn an_orbit_cut_by_leaving_the_sphere_shows_the_rest_of_itself() {
        let leaving = |apoapsis: Option<f64>| {
            let (system, mut log, craft) = parked_flight();
            let mu = system.gravitational_constant() * system.mass(system.by_name("Earth").unwrap());
            let radius: f64 = 6.771e6;
            let speed = match apoapsis {
                Some(apoapsis) => (2.0 * mu * apoapsis / (radius * (radius + apoapsis))).sqrt(),
                None => 1.2 * (2.0 * mu / radius).sqrt(),
            };
            log.insert(event(craft, seconds(100.0), EventKind::Impulse {
                delta_v: DVec3::X * (speed - (mu / radius).sqrt()),
                frame: em_mission::BurnFrame::Orbital,
                exhaust_velocity_m_s: None,
                flown: em_mission::Flown::Instant,
                goal: None,
                name: None,
            }));
            let track = compile(&system, &log, &Options::default()).tracks.remove(&craft).unwrap();
            assert!(track.legs.len() >= 3 && track.legs[2].primary != track.legs[1].primary, "the craft leaves Earth");
            (system, track)
        };
        let (system, track) = leaving(Some(3.0e9));
        let out = &track.legs[1];
        let (from, to) = would_be_span(&system, &track, 1, Frame::Primary).expect("the ellipse goes on");
        assert_eq!((from, to), (out.end.unwrap(), out.start + out.period().unwrap()));

        let (system, track) = leaving(None);
        assert!(would_be_span(&system, &track, 1, Frame::Primary).is_none());
    }

    #[test]
    fn finished_legs_and_orbit_completions_are_drawn_by_setting() {
        let (_, track) = lunar_flight();
        let parked = drawn(&track.legs[0]);
        let completion = TrackLeg { would_be: true, ..drawn(&track.legs[1]) };
        let (during, after) = (track.legs[0].start, track.legs[0].end.unwrap());
        let all = PathSettings::default();
        assert!(parked.kept(all, after) && completion.kept(all, after));
        let no_past = PathSettings { show_past: false, ..all };
        assert!(parked.kept(no_past, during) && !parked.kept(no_past, after));
        // The second leg is in flight right after the first ends.
        assert!(completion.kept(no_past, after));
        let no_completion = PathSettings { show_complete_orbit: false, ..all };
        assert!(parked.kept(no_completion, after) && !completion.kept(no_completion, after));
    }

    #[test]
    fn exactly_the_leg_holding_the_clock_is_in_flight() {
        let (_, track) = lunar_flight();
        let legs: Vec<TrackLeg> = track.legs.iter().map(drawn).collect();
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
        let open = TrackLeg { span: (last.start, None), ..drawn(last) };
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
        let (_, track) = lunar_flight();
        let coast = &track.legs[1];
        let points = sample(coast, coast.start, coast.end.unwrap());
        assert!(points.len() > BASE_SAMPLES + 1);
        let bends = points.windows(3).map(|w| (w[1] - w[0]).angle_between(w[2] - w[1]));
        let sharpest = bends.fold(0.0, f64::max);
        assert!(sharpest <= MAX_BEND * 1.01, "a bend of {sharpest} rad is left");
    }
}
