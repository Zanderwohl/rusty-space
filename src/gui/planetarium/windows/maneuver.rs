//! Editing impulses: a node on the path with a handle each way along the orbital axes, and a
//! window that sets the same numbers and plans a node from a goal.
//!
//! Both edit the draft event in [`Missions`]. The tracks recompile from it every frame it
//! changes, so the path after the node follows the edit.

use bevy::math::{DMat3, DVec3};
use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use em_foundations::time::{Instant, TimeDelta};
use em_mission::{BurnFrame, CraftId, Event, EventId, EventKind, Motion, Track, install, plan};
use em_sim::crossing::BodyPath;
use em_sim::flight::maneuver::{self, Apsis};
use em_sim::system::System;
use em_sim::{burn, influence, propagate};

use crate::body::universe::save::ViewSettings;
use crate::camera::{Freecam, PlanetariumCamera};
use crate::gui::planetarium::input::egui_wants_keyboard;
use crate::gui::planetarium::{FocusedBodyState, MissionClockSettings, format_sim_time_for_mode};
use crate::missions::Missions;
use crate::presentation::{distance_text, drawn_position, speed_text};
use crate::presentation::render_space::ToRender;
use crate::sim::SimTime;
use crate::sim::world::SimSystem;

const HANDLE_REACH_PX: f32 = 62.0;
const HANDLE_RADIUS_PX: f32 = 8.0;
/// A handle pulled this far changes its component by [`PULL_RATE_M_S2`]. The rate grows with
/// the square of the pull, so a short pull is fine and a long one is fast.
const PULL_UNIT_PX: f32 = 40.0;
const PULL_RATE_M_S2: f64 = 20.0;
/// The node pulled [`PULL_UNIT_PX`] moves along the path by this fraction of an orbit a
/// second.
const SLIDE_ORBITS_PER_SECOND: f64 = 1.0 / 30.0;
/// The slide rate for a leg with no period.
const OPEN_LEG_SLIDE_SECONDS: f64 = 3_600.0;

/// Prograde, normal, outward: one color an axis, filled toward positive.
const AXIS_COLORS: [egui::Color32; 3] = [
    egui::Color32::from_rgb(140, 220, 90),
    egui::Color32::from_rgb(200, 120, 240),
    egui::Color32::from_rgb(90, 200, 240),
];
const AXIS_NAMES: [&str; 3] = ["Prograde", "Normal", "Radial"];
const NODE_COLOR: egui::Color32 = egui::Color32::from_rgb(255, 170, 70);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Circularize,
    ChangeApoapsis,
    ChangePeriapsis,
    ChangePlane,
    Transfer,
    MatchVelocity,
    MatchPlane,
}

impl Operation {
    const ALL: [Self; 7] = [
        Self::Circularize,
        Self::ChangeApoapsis,
        Self::ChangePeriapsis,
        Self::ChangePlane,
        Self::Transfer,
        Self::MatchVelocity,
        Self::MatchPlane,
    ];

    fn has_target(self) -> bool {
        matches!(self, Self::Transfer | Self::MatchVelocity | Self::MatchPlane)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Circularize => "Circularize",
            Self::ChangeApoapsis => "Change apoapsis",
            Self::ChangePeriapsis => "Change periapsis",
            Self::Transfer => "Transfer to",
            Self::MatchVelocity => "Match velocity with",
            Self::ChangePlane => "Change plane",
            Self::MatchPlane => "Match plane with",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Periapsis,
    Apoapsis,
    Clock,
}

impl Place {
    fn label(self) -> &'static str {
        match self {
            Self::Periapsis => "At periapsis",
            Self::Apoapsis => "At apoapsis",
            Self::Clock => "At the clock",
        }
    }
}

/// Where a plane change burns. The nodes are the crossings of the primary's equator.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PlanePlace {
    AscendingNode,
    DescendingNode,
    Clock,
}

impl PlanePlace {
    fn label(self) -> &'static str {
        match self {
            Self::AscendingNode => "At ascending node",
            Self::DescendingNode => "At descending node",
            Self::Clock => "At the clock",
        }
    }
}

#[derive(Resource)]
pub struct ManeuverPanel {
    operation: Operation,
    place: Place,
    /// Above the primary's surface. Negative is below it, where the craft ends at impact.
    altitude_km: f64,
    plane_place: PlanePlace,
    /// Degrees the plane turns about the craft's position. Positive tilts the direction of
    /// motion toward the orbit normal, which raises the inclination at an ascending node.
    plane_angle_deg: f64,
    /// Altitude of the far side of the orbit after a plane change, and whether it is set.
    /// Unset, the orbit keeps its shape.
    opposite_altitude_km: (bool, f64),
    target: Option<String>,
    /// Limits on the transfer candidates, each with whether it is on.
    arrive_within: (bool, f64),
    approach_within: (bool, f64),
    candidates: Vec<plan::Candidate>,
    /// What `candidates` were found for, the clock then, and egui's time then.
    candidates_for: Option<(SearchedFor, Instant, f64)>,
    /// The next body selected becomes the target, and the craft stays selected.
    picking: bool,
    no_solution: bool,
    /// The craft and draft `no_solution` was about.
    shown: Option<(CraftId, Option<EventId>)>,
}

impl Default for ManeuverPanel {
    fn default() -> Self {
        Self {
            operation: Operation::Circularize,
            place: Place::Apoapsis,
            altitude_km: 500.0,
            plane_place: PlanePlace::AscendingNode,
            plane_angle_deg: 0.0,
            opposite_altitude_km: (false, 500.0),
            target: None,
            arrive_within: (false, 3.0),
            approach_within: (false, 100.0),
            candidates: Vec::new(),
            candidates_for: None,
            picking: false,
            no_solution: false,
            shown: None,
        }
    }
}

/// The craft, its target, a hash of each one's track, and the limits.
type SearchedFor = (CraftId, String, Option<u64>, Option<u64>, plan::Limits);

/// Candidates are found again when the clock has moved this share of the craft's period,
/// and at most this often in seconds of real time.
const SEARCH_AGAIN_PERIODS: f64 = 1.0 / 32.0;
const SEARCH_AGAIN_SECONDS: f64 = 0.5;

impl ManeuverPanel {
    fn limits(&self) -> plan::Limits {
        plan::Limits {
            arrive_within: self.arrive_within.0.then(|| TimeDelta::from_days(self.arrive_within.1)),
            approach_within: self.approach_within.0.then_some(self.approach_within.1 * 1_000.0),
        }
    }

    /// Bring `candidates` up to date with the target, the tracks, the limits and the clock.
    fn find_candidates(&mut self, missions: &Missions, system: &System, track: &Track, now: Instant, real: f64) {
        let Some(target) = self.target.clone() else {
            self.candidates.clear();
            self.candidates_for = None;
            return;
        };
        let target_track = install::craft_of(&target).and_then(|craft| missions.track_print(craft));
        let wanted = (track.craft, target, missions.track_print(track.craft), target_track, self.limits());
        let stale = |moved: f64| {
            let period = track.leg_at(now).and_then(|leg| leg.period()).map(|period| period.to_seconds());
            period.is_none_or(|period| moved.abs() > SEARCH_AGAIN_PERIODS * period)
        };
        if let Some((searched, at, real_then)) = &self.candidates_for
            && *searched == wanted
            && (real - real_then < SEARCH_AGAIN_SECONDS || !stale((now - *at).to_seconds()))
        {
            return;
        }
        self.candidates = system
            .by_name(&wanted.1)
            .map(|body| plan::candidates(system, track, &BodyPath::new(system, body), now, wanted.4))
            .unwrap_or_default();
        self.candidates_for = Some((wanted, now, real));
    }
}

fn focused_craft(focused: &FocusedBodyState, missions: &Missions) -> Option<CraftId> {
    let craft = install::craft_of(focused.current_body_id.as_deref()?)?;
    missions.tracks().contains_key(&craft).then_some(craft)
}

pub(super) fn new_impulse(missions: &Missions, craft: CraftId, time: Instant, delta_v: DVec3, frame: BurnFrame) -> Event {
    Event {
        id: EventId::new(),
        author: missions.author(),
        craft,
        time,
        kind: EventKind::Impulse { delta_v, frame, exhaust_velocity_m_s: None },
    }
}

/// An impulse inside a burn or outside the craft's span would not apply.
pub(super) fn can_add_node(track: &Track, time: Instant) -> bool {
    track.leg_at(time).is_some_and(|leg| matches!(leg.motion, Motion::Coast { .. }))
}

/// The draft impulse's change of velocity in the orbital frame. An impulse given in
/// simulation axes is converted and stays converted.
fn orbital_delta_v(kind: &EventKind, basis: DMat3) -> Option<DVec3> {
    let EventKind::Impulse { delta_v, frame, .. } = kind else { return None };
    Some(match frame {
        BurnFrame::Orbital => *delta_v,
        BurnFrame::Inertial => basis.transpose() * *delta_v,
    })
}

fn set_orbital_delta_v(missions: &mut Missions, wanted: DVec3) {
    // A typed `inf` or `nan` parses as a number.
    if !wanted.is_finite() {
        return;
    }
    if let Some(Event { kind: EventKind::Impulse { delta_v, frame, .. }, .. }) = missions.edit_draft() {
        *delta_v = wanted;
        *frame = BurnFrame::Orbital;
    }
}

pub fn maneuver_keys(
    keys: Res<ButtonInput<KeyCode>>,
    mut contexts: EguiContexts,
    mut missions: ResMut<Missions>,
    focused: Res<FocusedBodyState>,
    sim_time: Res<SimTime>,
) {
    let add = keys.just_pressed(KeyCode::KeyN);
    let delete = keys.just_pressed(KeyCode::Delete);
    let done = keys.just_pressed(KeyCode::Enter);
    if !(add || delete || done) || egui_wants_keyboard(&mut contexts) {
        return;
    }
    if add {
        if let Some(craft) = focused_craft(&focused, &missions)
            && missions.tracks().get(&craft).is_some_and(|track| can_add_node(track, sim_time.time))
        {
            let event = new_impulse(&missions, craft, sim_time.time, DVec3::ZERO, BurnFrame::Orbital);
            missions.draft_new(event);
        }
    } else if missions.draft().is_some() {
        if let (true, Some(id)) = (delete, missions.draft().map(|draft| draft.id)) {
            // Through `delete_event`, so removing a deploy takes the craft's events with it.
            missions.delete_event(id);
        } else {
            missions.commit_draft();
        }
    }
}

pub fn maneuver_gizmo(
    mut missions: ResMut<Missions>,
    system: Res<SimSystem>,
    view_settings: Res<ViewSettings>,
    settings: Res<crate::gui::settings::Settings>,
    focused: Res<FocusedBodyState>,
    sim_time: Res<SimTime>,
    time: Res<Time>,
    mut contexts: EguiContexts,
    cameras: Query<(&Camera, &Transform, &Freecam), With<PlanetariumCamera>>,
) {
    let Ok(ctx) = contexts.ctx_mut() else { return };
    let Ok((camera, camera_transform, freecam)) = cameras.single() else { return };
    let Some(draft) = missions.draft().cloned() else { return };
    let Some(track) = missions.tracks().get(&draft.craft) else { return };
    let Some((position, velocity)) = track.local_state_before(draft.time) else { return };
    let Some(basis) = burn::orbital_basis(position, velocity) else { return };
    let Some(delta_v) = orbital_delta_v(&draft.kind, basis) else { return };
    let Some(node) = drawn_position(
        &system.0,
        track,
        draft.time,
        crate::presentation::craft_frame(&system.0, track, &settings, &focused, sim_time.time),
        sim_time.time,
    ) else { return };
    let slide_seconds = track
        .leg_at(draft.time)
        .and_then(|leg| leg.period())
        .map_or(OPEN_LEG_SLIDE_SECONDS, |period| period.to_seconds() * SLIDE_ORBITS_PER_SECOND);
    let earliest = track.start();

    let scale = view_settings.distance_factor();
    // The camera's `GlobalTransform` is a frame stale until `PostUpdate`.
    let camera_global = GlobalTransform::from(*camera_transform);
    let project = |point: DVec3| {
        let world = point.to_render_relative(scale, freecam.bevy_pos);
        camera.world_to_viewport(&camera_global, world).ok().map(|at| egui::pos2(at.x, at.y))
    };
    let Some(center) = project(node) else { return };
    // Far enough along each axis to give a direction on screen at any zoom.
    let range_m = f64::from(node.to_render_relative(scale, freecam.bevy_pos).length()) / scale;
    let screen_axis = |axis: DVec3| {
        let tip = project(node + axis * range_m * 0.2)?;
        let along = tip - center;
        (along.length() > 2.0).then(|| along.normalized())
    };

    // Under every window, so a window over the node takes the pointer. The painter's layer is
    // an area because egui draws a bare layer after every area of its order.
    let gizmo_id = egui::Id::new("maneuver_gizmo");
    egui::Area::new(gizmo_id)
        .order(egui::Order::Background)
        .interactable(false)
        .fixed_pos(egui::Pos2::ZERO)
        .show(ctx, |_| {});
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Background, gizmo_id));
    let dt = f64::from(time.delta_secs());
    let pull_rate = |pull_px: f32| {
        let units = f64::from(pull_px / PULL_UNIT_PX);
        units * units.abs()
    };
    let grab = |index: usize, at: egui::Pos2, radius: f32| {
        egui::Area::new(egui::Id::new(("maneuver_handle", index)))
            .order(egui::Order::Background)
            // A handle follows its node off the edge of the window.
            .constrain(false)
            .fixed_pos(at - egui::Vec2::splat(radius))
            .show(ctx, |ui| ui.allocate_response(egui::Vec2::splat(2.0 * radius), egui::Sense::drag()))
            .inner
    };

    let mut wanted = delta_v;
    for (axis, color) in AXIS_COLORS.iter().enumerate() {
        let Some(direction) = screen_axis(basis.col(axis)) else { continue };
        for (side, sign) in [1.0_f32, -1.0].into_iter().enumerate() {
            let outward = direction * sign;
            let rest = center + outward * HANDLE_REACH_PX;
            let response = grab(axis * 2 + side, rest, HANDLE_RADIUS_PX);
            let pull = response
                .dragged()
                .then(|| response.interact_pointer_pos())
                .flatten()
                .map_or(0.0, |pointer| (pointer - rest).dot(outward));
            if pull != 0.0 {
                wanted[axis] += f64::from(sign) * pull_rate(pull) * PULL_RATE_M_S2 * dt;
            }
            let at = rest + outward * pull;
            painter.line_segment([center + outward * 10.0, at], egui::Stroke::new(1.5, *color));
            if sign > 0.0 {
                painter.circle_filled(at, HANDLE_RADIUS_PX, *color);
            } else {
                painter.circle_stroke(at, HANDLE_RADIUS_PX - 1.0, egui::Stroke::new(2.0, *color));
            }
            if response.hovered() || response.dragged() {
                painter.text(
                    at + egui::vec2(0.0, -HANDLE_RADIUS_PX - 3.0),
                    egui::Align2::CENTER_BOTTOM,
                    format!("{} {:+.1} m/s", AXIS_NAMES[axis], wanted[axis]),
                    egui::FontId::proportional(12.0),
                    *color,
                );
            }
        }
    }

    let middle = grab(6, center, HANDLE_RADIUS_PX);
    let mut wanted_time = draft.time;
    if let (true, Some(pointer)) = (middle.dragged(), middle.interact_pointer_pos()) {
        let along = screen_axis(basis.col(0)).unwrap_or(egui::Vec2::X);
        let slid = pull_rate((pointer - center).dot(along)) * slide_seconds * dt;
        wanted_time = draft.time + TimeDelta::from_seconds(slid);
        if let Some(earliest) = earliest {
            wanted_time = wanted_time.max(earliest);
        }
    }
    painter.circle_stroke(center, HANDLE_RADIUS_PX, egui::Stroke::new(2.0, NODE_COLOR));
    painter.text(
        center + egui::vec2(0.0, HANDLE_RADIUS_PX + 4.0),
        egui::Align2::CENTER_TOP,
        format!("{:.1} m/s", wanted.length()),
        egui::FontId::proportional(12.0),
        NODE_COLOR,
    );

    if wanted != delta_v {
        set_orbital_delta_v(&mut missions, wanted);
    }
    if wanted_time != draft.time
        && let Some(event) = missions.edit_draft()
    {
        event.time = wanted_time;
    }
}

/// Bodies a transfer by `craft` from about `primary` can aim at: the others orbiting it at
/// `time`, craft included.
fn transfer_targets(
    system: &System,
    craft: CraftId,
    primary: em_sim::id::BodyIndex,
    time: Instant,
) -> Vec<String> {
    let own = install::body_name(craft);
    influence::children_at(system, primary, time)
        // `children_at` also lists a craft before its deploy and after its end.
        .filter(|&body| system.motive(body).exists_at(time))
        .map(|body| system.name(body).to_string())
        .filter(|body| *body != own)
        .collect()
}

/// What the focused craft is aimed at: the transfer target while the Transfer operation is
/// chosen, and every craft one of its events docks with.
pub fn sync_targets(
    panel: Res<ManeuverPanel>,
    missions: Res<Missions>,
    system: Res<SimSystem>,
    sim_time: Res<SimTime>,
    mut focused: ResMut<FocusedBodyState>,
) {
    let mut targets = Vec::new();
    if let Some(craft) = focused_craft(&focused, &missions) {
        // The panel checks its target only for the craft its window shows, which is another
        // craft's while that craft has an impulse draft open.
        let transfer = panel.target.as_ref().filter(|target| {
            panel.operation.has_target()
                && missions.tracks().get(&craft).is_some_and(|track| {
                    transfer_targets_from(&system.0, track, sim_time.time).contains(target)
                })
        });
        targets.extend(transfer.cloned());
        if focused.rendezvous.as_ref() != transfer {
            focused.rendezvous = transfer.cloned();
        }
        let drafted = missions.draft().filter(|draft| draft.craft == craft);
        for event in missions.log().for_craft(craft).chain(drafted) {
            if let EventKind::Dock { target } = event.kind {
                targets.push(install::body_name(target));
            }
        }
        targets.sort();
        targets.dedup();
    } else if focused.rendezvous.is_some() {
        focused.rendezvous = None;
    }
    if focused.targets != targets {
        focused.targets = targets;
    }
}

/// While the panel is picking, the next body selected becomes the target and the selection
/// goes back to the craft. Every way of selecting a body works: the view, the timeline, a
/// body list.
pub fn pick_target_by_selecting(
    mut panel: ResMut<ManeuverPanel>,
    mut focused: ResMut<FocusedBodyState>,
    missions: Res<Missions>,
    system: Res<SimSystem>,
    sim_time: Res<SimTime>,
    mut last: Local<Option<String>>,
) {
    if focused.current_body_id == *last {
        return;
    }
    if panel.picking {
        let craft = last.as_deref().and_then(install::craft_of);
        let track = craft.and_then(|craft| missions.tracks().get(&craft));
        match (track, focused.current_body_id.clone()) {
            (Some(track), Some(picked)) => {
                if transfer_targets_from(&system.0, track, sim_time.time).contains(&picked) {
                    panel.target = Some(picked);
                    panel.no_solution = false;
                    panel.picking = false;
                }
                focused.current_body_id = last.clone();
                return;
            }
            _ => panel.picking = false,
        }
    }
    *last = focused.current_body_id.clone();
}

/// The target of an operation that has one: its name, and a way to pick it by selecting
/// it. There is no list, since a system may hold hundreds of craft.
fn target_picker(ui: &mut egui::Ui, panel: &mut ManeuverPanel, system: &System, targets: &[String]) {
    if panel.target.as_ref().is_some_and(|target| !targets.contains(target)) {
        panel.target = None;
    }
    ui.horizontal(|ui| {
        match panel.target.as_deref().map(|id| system.by_name(id).map_or(id, |body| system.info(body).display_name())) {
            Some(name) => ui.strong(name),
            None => ui.weak("No target"),
        };
        ui.toggle_value(&mut panel.picking, "Pick in view");
    });
}

/// The limits on transfer candidates, then the candidates: when each departs after `now`,
/// what it costs, and how near it comes. Choosing one adds its node.
fn candidate_list(ui: &mut egui::Ui, panel: &mut ManeuverPanel, now: Instant, actions: &mut Vec<Action>) {
    ui.horizontal(|ui| {
        ui.checkbox(&mut panel.arrive_within.0, "Arrive within");
        ui.add_enabled(
            panel.arrive_within.0,
            egui::DragValue::new(&mut panel.arrive_within.1).speed(0.1).range(0.01..=f64::MAX).suffix(" d"),
        );
    });
    ui.horizontal(|ui| {
        ui.checkbox(&mut panel.approach_within.0, "Approach within");
        ui.add_enabled(
            panel.approach_within.0,
            egui::DragValue::new(&mut panel.approach_within.1).speed(1.0).range(0.0..=f64::MAX).suffix(" km"),
        );
    });
    if panel.target.is_none() {
        return;
    }
    if panel.candidates.is_empty() {
        ui.weak("No candidates.");
        return;
    }
    egui::Grid::new("maneuver_candidates").num_columns(3).show(ui, |ui| {
        ui.weak("Departs in");
        ui.weak("Delta-v");
        ui.weak("Approach");
        ui.end_row();
        for candidate in &panel.candidates {
            if ui.button(duration_text((candidate.depart - now).to_seconds())).clicked() {
                actions.push(Action::Candidate(*candidate));
            }
            ui.label(speed_text(candidate.delta_v.length()));
            ui.label(distance_text(candidate.approach));
            ui.end_row();
        }
    });
}

/// A span of seconds in its two largest units.
fn duration_text(seconds: f64) -> String {
    let seconds = seconds.max(0.0) as u64;
    let (days, hours, minutes) = (seconds / 86_400, seconds / 3_600 % 24, seconds / 60 % 60);
    match (days, hours) {
        (0, 0) => format!("{minutes} m {} s", seconds % 60),
        (0, _) => format!("{hours} h {minutes} m"),
        _ => format!("{days} d {hours} h"),
    }
}

/// [`transfer_targets`] for where `track` is at `now`, or at its start when that is later.
fn transfer_targets_from(system: &System, track: &Track, now: Instant) -> Vec<String> {
    let from = track.start().map_or(now, |start| now.max(start));
    track
        .leg_at(from)
        .and_then(|leg| system.index_of(leg.primary))
        .map(|primary| transfer_targets(system, track.craft, primary, from))
        .unwrap_or_default()
}

/// The node an operation asks for, as an event. `None` when it has no solution.
fn plan_node(
    panel: &ManeuverPanel,
    missions: &Missions,
    system: &System,
    track: &Track,
    now: Instant,
) -> Option<Event> {
    let from = track.start().map_or(now, |start| now.max(start));
    track.leg_at(from)?;
    let orbital = |time: Instant, delta_v: DVec3| {
        new_impulse(missions, track.craft, time, delta_v, BurnFrame::Orbital)
    };
    // The burn point stays an apsis, so the target has to be on the far side of it.
    let opposite = |burn_at: Apsis| {
        let time = maneuver::next_apsis(track, from, burn_at)?;
        let at = track.leg_at(time)?;
        let here = at.local_state_at(time)?.0.length();
        let target = system.radius(system.index_of(at.primary)?) + panel.altitude_km * 1_000.0;
        let reachable = match burn_at {
            Apsis::Periapsis => target >= here,
            Apsis::Apoapsis => target > 0.0 && target <= here,
        };
        reachable.then(|| maneuver::set_opposite_apsis(track, time, target)).flatten().map(|dv| orbital(time, dv))
    };
    match panel.operation {
        Operation::Circularize => {
            let time = match panel.place {
                Place::Periapsis => maneuver::next_apsis(track, from, Apsis::Periapsis)?,
                Place::Apoapsis => maneuver::next_apsis(track, from, Apsis::Apoapsis)?,
                Place::Clock => from,
            };
            Some(orbital(time, maneuver::circularize(track, time)?))
        }
        Operation::ChangeApoapsis => opposite(Apsis::Periapsis),
        Operation::ChangePeriapsis => opposite(Apsis::Apoapsis),
        Operation::ChangePlane => {
            let time = plane_change_time(panel, system, track, from)?;
            let surface = system.radius(system.index_of(track.leg_at(time)?.primary)?);
            let opposite = panel.opposite_altitude_km.0.then(|| surface + panel.opposite_altitude_km.1 * 1_000.0);
            let delta_v = maneuver::change_plane(track, time, panel.plane_angle_deg.to_radians(), opposite)?;
            Some(orbital(time, delta_v))
        }
        Operation::MatchPlane => {
            let target = system.by_name(panel.target.as_deref()?)?;
            // The cheaper of the next crossing each way: the slower one, further out.
            [true, false]
                .into_iter()
                .filter_map(|ascending| {
                    let (position, velocity) = propagate::local_state_at(system, target, from)?;
                    let normal = position.cross(velocity).try_normalize()?;
                    let (time, _) = maneuver::next_plane_crossing(track, from, normal, Some(ascending))?;
                    Some((time, maneuver::match_plane(track, time, normal)?))
                })
                .min_by(|a, b| a.1.length().total_cmp(&b.1.length()))
                .map(|(time, delta_v)| orbital(time, delta_v))
        }
        // Made from a candidate instead.
        Operation::Transfer => None,
        Operation::MatchVelocity => {
            let target = system.by_name(panel.target.as_deref()?)?;
            let approach = plan::closest_approach(system, track, &BodyPath::new(system, target), now)?;
            let coasting = can_add_node(track, approach.time);
            coasting.then(|| {
                new_impulse(missions, track.craft, approach.time, approach.relative_velocity, BurnFrame::Inertial)
            })
        }
    }
}

/// When the Change plane operation burns, at or after `from`.
fn plane_change_time(panel: &ManeuverPanel, system: &System, track: &Track, from: Instant) -> Option<Instant> {
    let ascending = match panel.plane_place {
        PlanePlace::Clock => return Some(from),
        PlanePlace::AscendingNode => true,
        PlanePlace::DescendingNode => false,
    };
    let primary = system.index_of(track.leg_at(from)?.primary)?;
    let pole = em_mission::Plane::Equator.to_ecliptic(system, primary) * DVec3::Z;
    maneuver::next_plane_crossing(track, from, pole, Some(ascending)).map(|(time, _)| time)
}

/// What the window asks for. Applied after it is drawn, so drawing can borrow the track.
enum Action {
    Select(EventId),
    Add,
    DeltaV(DVec3),
    Time(Instant),
    Done,
    Delete,
    Plan,
    Candidate(plan::Candidate),
}

pub(super) const REFUSED_COLOR: egui::Color32 = egui::Color32::from_rgb(230, 90, 80);

pub fn maneuver_window(
    mut contexts: EguiContexts,
    mut missions: ResMut<Missions>,
    mut panel: ResMut<ManeuverPanel>,
    system: Res<SimSystem>,
    sim_time: Res<SimTime>,
    focused: Res<FocusedBodyState>,
    clock: Res<MissionClockSettings>,
) {
    let Ok(ctx) = contexts.ctx_mut() else { return };
    // A deploy being edited has the Craft window.
    let impulse = missions.draft().filter(|draft| matches!(draft.kind, EventKind::Impulse { .. }));
    let Some(craft) = impulse.map(|draft| draft.craft).or_else(|| focused_craft(&focused, &missions))
    else {
        return;
    };
    let now = sim_time.time;
    let shown = Some((craft, missions.draft().map(|draft| draft.id)));
    if panel.shown != shown {
        panel.shown = shown;
        panel.no_solution = false;
    }

    let mut actions = Vec::new();
    {
        let missions = &*missions;
        let Some(track) = missions.tracks().get(&craft) else { return };
        let draft = missions.draft().filter(|draft| matches!(draft.kind, EventKind::Impulse { .. }));
        egui::Window::new("Maneuver").default_width(260.0).show(ctx, |ui| {
            ui.strong(&track.name);

            for event in missions.impulses(craft) {
                let selected = draft.is_some_and(|draft| draft.id == event.id);
                let mut label = egui::RichText::new(format_sim_time_for_mode(clock.mode, event.time));
                if !missions.applied(event.id) {
                    label = label.color(REFUSED_COLOR);
                }
                if ui.selectable_label(selected, label).clicked() && !selected {
                    actions.push(Action::Select(event.id));
                }
            }
            if ui.add_enabled(can_add_node(track, now), egui::Button::new("Add node")).clicked() {
                actions.push(Action::Add);
            }

            if let Some(draft) = draft {
                ui.separator();
                if !missions.applied(draft.id) {
                    ui.colored_label(REFUSED_COLOR, "Did not apply");
                }
                node_editor(ui, &mut actions, track, draft, clock.mode);
            }

            ui.separator();
            planner(ui, &mut panel, &missions, &system.0, track, now, &mut actions);
            // A transfer is made by choosing one of its candidates.
            if panel.operation != Operation::Transfer && ui.button("Create node").clicked() {
                actions.push(Action::Plan);
            }
            if panel.no_solution {
                ui.colored_label(REFUSED_COLOR, "No solution");
            }
        });
    }

    for action in actions {
        match action {
            Action::Select(id) => {
                missions.draft_existing(id);
            }
            Action::Add => {
                let event = new_impulse(&missions, craft, now, DVec3::ZERO, BurnFrame::Orbital);
                missions.draft_new(event);
            }
            Action::DeltaV(wanted) => set_orbital_delta_v(&mut missions, wanted),
            Action::Time(time) => {
                if time.is_finite()
                    && let Some(event) = missions.edit_draft()
                {
                    event.time = time;
                }
            }
            Action::Done => missions.commit_draft(),
            Action::Delete => missions.delete_draft(),
            Action::Candidate(candidate) => {
                let event = Event {
                    id: EventId::new(),
                    author: missions.author(),
                    craft,
                    time: candidate.depart,
                    kind: candidate.departure_impulse(),
                };
                missions.draft_new(event);
            }
            Action::Plan => {
                let planned = missions
                    .tracks()
                    .get(&craft)
                    .and_then(|track| plan_node(&panel, &missions, &system.0, track, now));
                panel.no_solution = planned.is_none();
                if let Some(event) = planned {
                    missions.draft_new(event);
                }
            }
        }
    }
}

fn node_editor(
    ui: &mut egui::Ui,
    actions: &mut Vec<Action>,
    track: &Track,
    draft: &Event,
    mode: crate::gui::planetarium::MissionClockMode,
) {
    let basis = track
        .local_state_before(draft.time)
        .and_then(|(position, velocity)| burn::orbital_basis(position, velocity));
    let delta_v = basis.and_then(|basis| orbital_delta_v(&draft.kind, basis));

    egui::Grid::new("maneuver_node").num_columns(2).show(ui, |ui| {
        if let Some(delta_v) = delta_v {
            let mut wanted = delta_v;
            for axis in 0..3 {
                ui.colored_label(AXIS_COLORS[axis], AXIS_NAMES[axis]);
                ui.add(egui::DragValue::new(&mut wanted[axis]).speed(0.1).suffix(" m/s"));
                ui.end_row();
            }
            ui.label("Total");
            ui.label(format!("{:.1} m/s", wanted.length()));
            ui.end_row();
            if wanted != delta_v {
                actions.push(Action::DeltaV(wanted));
            }
        }

        ui.label("Time");
        ui.label(format_sim_time_for_mode(mode, draft.time));
        ui.end_row();
        if let Some(start) = track.start() {
            let mut after_start = (draft.time - start).to_seconds();
            let before = after_start;
            ui.label("After start");
            ui.add(egui::DragValue::new(&mut after_start).speed(1.0).range(0.0..=f64::MAX).suffix(" s"));
            ui.end_row();
            if after_start != before {
                actions.push(Action::Time(start + TimeDelta::from_seconds(after_start)));
            }
        }
    });

    ui.horizontal(|ui| {
        if ui.button("Done").clicked() {
            actions.push(Action::Done);
        }
        if ui.button("Delete").clicked() {
            actions.push(Action::Delete);
        }
    });
}

fn planner(
    ui: &mut egui::Ui,
    panel: &mut ManeuverPanel,
    missions: &Missions,
    system: &System,
    track: &Track,
    now: Instant,
    actions: &mut Vec<Action>,
) {
    let before = (panel.operation, panel.place, panel.altitude_km, panel.target.clone(), panel.plane_place, panel.plane_angle_deg, panel.opposite_altitude_km);
    egui::ComboBox::from_id_salt("maneuver_operation")
        .selected_text(panel.operation.label())
        .show_ui(ui, |ui| {
            for operation in Operation::ALL {
                ui.selectable_value(&mut panel.operation, operation, operation.label());
            }
        });

    match panel.operation {
        Operation::Circularize => {
            egui::ComboBox::from_id_salt("maneuver_place")
                .selected_text(panel.place.label())
                .show_ui(ui, |ui| {
                    for place in [Place::Periapsis, Place::Apoapsis, Place::Clock] {
                        ui.selectable_value(&mut panel.place, place, place.label());
                    }
                });
        }
        Operation::ChangeApoapsis | Operation::ChangePeriapsis => {
            let from = track.start().map_or(now, |start| now.max(start));
            let radius_km = track
                .leg_at(from)
                .and_then(|leg| system.index_of(leg.primary))
                .map_or(0.0, |primary| system.radius(primary) / 1_000.0);
            ui.horizontal(|ui| {
                ui.label("Altitude");
                ui.add(
                    egui::DragValue::new(&mut panel.altitude_km)
                        .speed(10.0)
                        // Down to just above the primary's center.
                        .range(1.0 - radius_km..=f64::MAX)
                        .suffix(" km"),
                );
            });
        }
        Operation::ChangePlane => {
            egui::ComboBox::from_id_salt("maneuver_plane_place")
                .selected_text(panel.plane_place.label())
                .show_ui(ui, |ui| {
                    for place in [PlanePlace::AscendingNode, PlanePlace::DescendingNode, PlanePlace::Clock] {
                        ui.selectable_value(&mut panel.plane_place, place, place.label());
                    }
                });
            ui.horizontal(|ui| {
                ui.label("Angle");
                ui.add(egui::DragValue::new(&mut panel.plane_angle_deg).speed(0.1).range(-180.0..=180.0).suffix("°"));
            });
            // Unset, the field shows the far side's altitude as it is at the burn.
            let from = track.start().map_or(now, |start| now.max(start));
            let time = plane_change_time(panel, system, track, from);
            let current_km = time.and_then(|time| {
                let surface = system.radius(system.index_of(track.leg_at(time)?.primary)?);
                Some((maneuver::opposite_radius(track, time)? - surface) / 1_000.0)
            });
            if let (false, Some(current_km)) = (panel.opposite_altitude_km.0, current_km) {
                panel.opposite_altitude_km.1 = current_km;
            }
            ui.horizontal(|ui| {
                ui.checkbox(&mut panel.opposite_altitude_km.0, "Opposite altitude");
                ui.add_enabled(
                    panel.opposite_altitude_km.0,
                    egui::DragValue::new(&mut panel.opposite_altitude_km.1).speed(10.0).suffix(" km"),
                );
            });
        }
        Operation::MatchPlane => {
            target_picker(ui, panel, system, &transfer_targets_from(system, track, now));
        }
        Operation::Transfer => {
            target_picker(ui, panel, system, &transfer_targets_from(system, track, now));
            let real = ui.input(|input| input.time);
            panel.find_candidates(missions, system, track, now, real);
            candidate_list(ui, panel, now, actions);
        }
        Operation::MatchVelocity => {
            target_picker(ui, panel, system, &transfer_targets_from(system, track, now));
        }
    }
    if before != (panel.operation, panel.place, panel.altitude_km, panel.target.clone(), panel.plane_place, panel.plane_angle_deg, panel.opposite_altitude_km) {
        panel.no_solution = false;
    }
}

#[cfg(test)]
mod tests {
    use bevy::ecs::system::RunSystemOnce;
    use em_mission::OrbitElements;
    use em_sim::presets::soi_test;

    use super::*;
    use crate::missions::recompile;

    fn deploy(missions: &mut Missions, name: &str) -> CraftId {
        let craft = CraftId::new();
        missions.insert_event(craft, Instant::J2000, EventKind::Deploy {
            name: name.into(),
            mass_kg: 1000.0,
            primary: "Earth".into(),
            orbit: OrbitElements::circular(7.0e6, 0.0),
        });
        craft
    }

    #[test]
    fn the_focused_crafts_targets_are_its_transfer_target_and_what_it_docks_with() {
        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        let mut missions = Missions::default();
        let ship = deploy(&mut missions, "Ship");
        let station = deploy(&mut missions, "Station");
        missions.insert_event(ship, Instant::from_seconds_since_j2000(600.0), EventKind::Dock { target: station });
        recompile(&mut system, &mut missions);

        let mut world = World::new();
        world.insert_resource(missions);
        world.insert_resource(SimSystem(system));
        world.insert_resource(SimTime::default());
        world.insert_resource(ManeuverPanel {
            operation: Operation::Transfer,
            target: Some("Luna".into()),
            ..Default::default()
        });
        world.insert_resource(FocusedBodyState {
            current_body_id: Some(install::body_name(ship)),
            ..Default::default()
        });
        world.run_system_once(sync_targets).unwrap();
        let focused = world.resource::<FocusedBodyState>();
        assert!(focused.is_selected("Luna"));
        assert!(focused.is_selected(&install::body_name(station)));
        assert!(!focused.is_selected("Earth"));

        // The station does not target the ship back.
        world.resource_mut::<FocusedBodyState>().current_body_id = Some(install::body_name(station));
        world.run_system_once(sync_targets).unwrap();
        assert_eq!(world.resource::<FocusedBodyState>().targets, ["Luna"]);

        // A target the focused craft cannot transfer to is left out.
        world.resource_mut::<ManeuverPanel>().target = Some(install::body_name(station));
        world.run_system_once(sync_targets).unwrap();
        assert!(world.resource::<FocusedBodyState>().targets.is_empty());

        // A body that is not a craft has no targets.
        world.resource_mut::<FocusedBodyState>().current_body_id = Some("Earth".into());
        world.run_system_once(sync_targets).unwrap();
        assert!(world.resource::<FocusedBodyState>().targets.is_empty());
    }

    #[test]
    fn while_picking_the_next_body_selected_becomes_the_target() {
        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        let mut missions = Missions::default();
        let ship = deploy(&mut missions, "Ship");
        recompile(&mut system, &mut missions);
        let ship_body = install::body_name(ship);

        let mut world = World::new();
        world.insert_resource(missions);
        world.insert_resource(SimSystem(system));
        world.insert_resource(SimTime::default());
        world.insert_resource(ManeuverPanel::default());
        world.insert_resource(FocusedBodyState { current_body_id: Some(ship_body.clone()), ..Default::default() });
        let pick = world.register_system(pick_target_by_selecting);
        world.run_system(pick).unwrap();
        world.resource_mut::<ManeuverPanel>().picking = true;

        // Earth is the craft's primary, which it cannot transfer to, so picking goes on.
        world.resource_mut::<FocusedBodyState>().current_body_id = Some("Earth".into());
        world.run_system(pick).unwrap();
        assert_eq!(world.resource::<FocusedBodyState>().current_body_id.as_deref(), Some(ship_body.as_str()));
        assert!(world.resource::<ManeuverPanel>().picking);
        assert_eq!(world.resource::<ManeuverPanel>().target, None);

        world.resource_mut::<FocusedBodyState>().current_body_id = Some("Luna".into());
        world.run_system(pick).unwrap();
        assert_eq!(world.resource::<FocusedBodyState>().current_body_id.as_deref(), Some(ship_body.as_str()));
        assert!(!world.resource::<ManeuverPanel>().picking);
        assert_eq!(world.resource::<ManeuverPanel>().target.as_deref(), Some("Luna"));

        // Not picking, a selection is a selection.
        world.resource_mut::<FocusedBodyState>().current_body_id = Some("Luna".into());
        world.run_system(pick).unwrap();
        assert_eq!(world.resource::<FocusedBodyState>().current_body_id.as_deref(), Some("Luna"));
    }

    #[test]
    fn a_span_reads_in_its_two_largest_units() {
        assert_eq!(duration_text(75.0), "1 m 15 s");
        assert_eq!(duration_text(3.0 * 3_600.0 + 12.0 * 60.0), "3 h 12 m");
        assert_eq!(duration_text(2.0 * 86_400.0 + 5.0 * 3_600.0), "2 d 5 h");
        assert_eq!(duration_text(-4.0), "0 m 0 s");
    }

    /// A station 3 degrees out of the ship's plane. The planned node, committed, leaves the
    /// ship's orbit normal along the station's.
    #[test]
    fn match_plane_puts_the_craft_in_its_targets_plane() {
        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        let mut missions = Missions::default();
        let ship = deploy(&mut missions, "Ship");
        let station = CraftId::new();
        missions.insert_event(station, Instant::J2000, EventKind::Deploy {
            name: "Station".into(),
            mass_kg: 1000.0,
            primary: "Earth".into(),
            orbit: OrbitElements::circular(7.2e6, 3.0),
        });
        recompile(&mut system, &mut missions);
        let normal = |missions: &Missions, craft: CraftId, time: Instant| {
            let (position, velocity) = missions.tracks()[&craft].local_state_at(time).unwrap();
            position.cross(velocity).normalize()
        };
        let apart = normal(&missions, ship, Instant::J2000).angle_between(normal(&missions, station, Instant::J2000));
        assert!((apart.to_degrees() - 3.0).abs() < 1e-6, "{}", apart.to_degrees());

        let panel = ManeuverPanel {
            operation: Operation::MatchPlane,
            target: Some(install::body_name(station)),
            ..Default::default()
        };
        let node = plan_node(&panel, &missions, &system, &missions.tracks()[&ship], Instant::J2000)
            .expect("the planes cross");
        let after = node.time + TimeDelta::from_seconds(60.0);
        missions.draft_new(node);
        missions.commit_draft();
        recompile(&mut system, &mut missions);
        let off = normal(&missions, ship, after).angle_between(normal(&missions, station, after));
        assert!(off.to_degrees() < 1e-6, "{}", off.to_degrees());
    }
}
