//! Editing impulses: a node on the path with a handle each way along the orbital axes, and a
//! window that sets the same numbers and plans a node from a goal.
//!
//! Both edit the draft event in [`Missions`]. The tracks recompile from it every frame it
//! changes, so the path after the node follows the edit.

use bevy::math::{DMat3, DVec3};
use bevy::platform::collections::HashMap;
use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use em_foundations::time::{Instant, TimeDelta};
use em_mission::{
    BurnFrame, BurnPlace, CraftId, EscapeWay, Event, EventId, EventKind, Flown, Goal, Motion, PassSide, Path,
    Plane, PlanePlace, Track, install, plan, replan,
};
use em_sim::system::System;
use em_sim::{burn, influence};

use crate::body::universe::save::ViewSettings;
use crate::camera::{Freecam, PlanetariumCamera};
use crate::gui::planetarium::input::egui_wants_keyboard;
use crate::gui::planetarium::{FocusedBodyState, MissionClockSettings, format_sim_time_for_mode};
use crate::missions::Missions;
use crate::presentation::{ClosestApproach, drawn_position};
use crate::presentation::render_space::ToRender;
use crate::sim::SimTime;
use crate::sim::world::SimSystem;

mod candidates;
mod planner;
mod porkchop;
mod preview;

pub use preview::compile_draft_preview;

use planner::Operation;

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
/// The Draft's node, in the color of its path.
const DRAFT_NODE_COLOR: egui::Color32 = egui::Color32::from_rgb(110, 170, 255);

/// The planner's settings. With no impulse selected they describe the Draft, a node that is
/// in no log until it is saved. With one selected they are the settings it was made from.
#[derive(Resource)]
pub struct ManeuverPanel {
    operation: Operation,
    place: BurnPlace,
    /// Above the primary's surface. Negative is below it, where the craft ends at impact.
    altitude_km: f64,
    plane_place: PlanePlace,
    /// Degrees the plane turns about the craft's position. Positive tilts the direction of
    /// motion toward the orbit normal, which raises the inclination at an ascending node.
    plane_angle_deg: f64,
    /// The plane `plane_angle_deg` is an inclination to. `None` when it is a turn.
    inclination_to: Option<Plane>,
    /// Altitude of the far side of the orbit after a plane change, and whether it is set.
    /// Unset, the orbit keeps its shape.
    opposite_altitude_km: (bool, f64),
    /// Whether an escape leaves slower or faster about the primary's parent than the
    /// primary, and its speed at infinity.
    escape_way: EscapeWay,
    escape_excess_m_s: f64,
    /// Return's altitude above the primary's parent.
    return_altitude_km: f64,
    /// The circle Spiral climbs or descends to, above the primary.
    spiral_altitude_km: f64,
    /// The last Return solved, what it was solved for and the clock's time then. A solve
    /// takes tens of milliseconds, and its burn stays the answer until the clock passes it.
    returning: Option<(planner::ReturnFor, Instant, Option<em_mission::replan::ReturnPlan>)>,
    /// The last flyby solved for the rows under a Transfer, and what it was solved for.
    flyby: Option<(planner::FlybyFor, Option<em_mission::planetary::Flyby>)>,
    /// Capture's apoapsis. Off leaves a circle.
    capture_apoapsis_km: (bool, f64),
    target: Option<String>,
    /// Limits on the transfer candidates, each with whether it is on.
    arrive_within: (bool, f64),
    approach_within: (bool, f64),
    candidates: Vec<plan::Candidate>,
    /// What `candidates` were found for, the clock then, and egui's time then.
    candidates_for: Option<(candidates::SearchedFor, Instant, f64)>,
    candidate_sort: candidates::Sort,
    /// The transfer candidate the Draft uses.
    chosen: Option<plan::Candidate>,
    /// The flight time of the selected impulse's transfer, which has no candidate.
    flight_seconds: Option<f64>,
    /// The side of a planetary target a transfer passes. `None` aims at its center.
    pass_side: Option<PassSide>,
    pass_altitude_km: f64,
    /// The next body selected becomes the target, and the craft stays selected.
    picking: bool,
    /// When an "At time" operation burns. Unset, the Draft burns at the clock.
    at_time: Option<Instant>,
    /// The Draft's impulse under the Custom operation, orbital frame, meters a second.
    custom_delta_v: DVec3,
    /// The impulse's name. `None` until one is typed, and the window then shows a default.
    name: Option<String>,
    /// The Draft as the window last showed it: its craft, impulse and settings. `None`
    /// while an impulse is selected or the window is not shown.
    draft_node: Option<(CraftId, planner::Planned, Option<Goal>, Flown)>,
    /// "Finite burn" is ticked.
    finite: bool,
    /// The selected impulse the settings were read from. `None` for the Draft.
    loaded: Option<EventId>,
    /// The last change to the selected impulse's settings had no solution.
    no_solution: bool,
    /// The Transfer operation's plot.
    porkchop: Option<porkchop::Porkchop>,
    /// The craft the settings are for.
    craft: Option<CraftId>,
    /// The Drafts of the other craft, each as it was left.
    set_aside: HashMap<CraftId, ManeuverPanel>,
}

impl Default for ManeuverPanel {
    fn default() -> Self {
        Self {
            operation: Operation::Custom,
            place: BurnPlace::Apoapsis,
            altitude_km: 500.0,
            plane_place: PlanePlace::AscendingNode,
            plane_angle_deg: 0.0,
            inclination_to: None,
            opposite_altitude_km: (false, 500.0),
            escape_way: EscapeWay::Fastest,
            escape_excess_m_s: 0.0,
            return_altitude_km: 200.0,
            spiral_altitude_km: 1_000.0,
            returning: None,
            flyby: None,
            capture_apoapsis_km: (false, 500.0),
            target: None,
            arrive_within: (false, 3.0),
            approach_within: (false, 100.0),
            candidates: Vec::new(),
            candidates_for: None,
            candidate_sort: candidates::Sort::default(),
            chosen: None,
            flight_seconds: None,
            pass_side: None,
            pass_altitude_km: 200.0,
            picking: false,
            at_time: None,
            custom_delta_v: DVec3::ZERO,
            name: None,
            draft_node: None,
            finite: false,
            loaded: None,
            no_solution: false,
            porkchop: None,
            craft: None,
            set_aside: HashMap::new(),
        }
    }
}

impl ManeuverPanel {
    /// The craft the window shows when `selected` is the one selected. A target picked on
    /// the timeline or in a list is the selection for a frame, and the window stays with
    /// the craft that is picking. An open impulse has the window whatever is picking.
    fn window_craft(&self, selected: CraftId, impulse_open: bool, has_track: impl Fn(&CraftId) -> bool) -> CraftId {
        self.craft.filter(|own| self.picking && !impulse_open && has_track(own)).unwrap_or(selected)
    }

    /// Turn to `craft`, with the Draft it was left with or a fresh one. `has_track` says
    /// which craft still exist.
    fn show_craft(&mut self, craft: CraftId, has_track: impl Fn(&CraftId) -> bool) {
        if self.craft == Some(craft) {
            return;
        }
        let mut set_aside = std::mem::take(&mut self.set_aside);
        let mut left = std::mem::replace(self, set_aside.remove(&craft).unwrap_or_default());
        // With an impulse selected the settings are that impulse's, and the Draft is gone.
        if let (Some(id), None) = (left.craft, left.loaded) {
            (left.picking, left.draft_node) = (false, None);
            // Dropping the plot cancels its tasks.
            left.porkchop = None;
            set_aside.insert(id, left);
        }
        set_aside.retain(|id, _| has_track(id));
        self.craft = Some(craft);
        self.set_aside = set_aside;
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
        kind: EventKind::Impulse { delta_v, frame, exhaust_velocity_m_s: None, flown: em_mission::Flown::Instant, goal: None, name: None },
    }
}

/// An impulse inside a burn or outside the craft's span would not apply.
pub(super) fn can_add_node(path: &Path, time: Instant) -> bool {
    path.leg_at(time).is_some_and(|leg| matches!(leg.motion, Motion::Coast { .. }))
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

/// A change of velocity set by hand. The impulse no longer comes from its planner settings,
/// so they are dropped.
fn set_orbital_delta_v(missions: &mut Missions, wanted: DVec3) {
    // A typed `inf` or `nan` parses as a number.
    if !wanted.is_finite() {
        return;
    }
    if let Some(Event { kind: EventKind::Impulse { delta_v, frame, goal, .. }, .. }) = missions.edit_draft() {
        *delta_v = wanted;
        *frame = BurnFrame::Orbital;
        *goal = None;
    }
}

/// Enter saves the impulse being edited. Delete or Backspace removes it, and with the
/// pointer over the timeline every event selected there.
pub fn maneuver_keys(
    keys: Res<ButtonInput<KeyCode>>,
    mut contexts: EguiContexts,
    mut missions: ResMut<Missions>,
    over_strip: Res<crate::gui::planetarium::PointerOverStrip>,
) {
    let delete = keys.any_just_pressed([KeyCode::Delete, KeyCode::Backspace]);
    let done = keys.just_pressed(KeyCode::Enter);
    if !(delete || done) || egui_wants_keyboard(&mut contexts) {
        return;
    }
    if delete {
        // Through `delete_event`, so removing a deploy takes the craft's events with it.
        if let Some(id) = missions.draft().map(|draft| draft.id) {
            missions.delete_event(id);
        }
        if over_strip.0 {
            missions.delete_selection();
        }
    } else {
        missions.commit_draft();
    }
}

pub fn maneuver_gizmo(
    mut missions: ResMut<Missions>,
    mut panel: ResMut<ManeuverPanel>,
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
    // The selected impulse, or the Draft the window last showed.
    let node = missions.draft().cloned();
    let (craft, node_time) = match (&node, &panel.draft_node) {
        (Some(node), _) => (node.craft, node.time),
        (None, Some((craft, planned, ..))) => (*craft, planned.time),
        (None, None) => return,
    };
    let Some(track) = missions.tracks().get(&craft) else { return };
    // A selected impulse flown as a burn is drawn on the coast its plan was made against.
    let before = node.as_ref().map(|node| replan::track_before(track, node.id, node.time));
    let track = before.as_ref().unwrap_or(track);
    let Some((position, velocity)) = track.local_state_before(node_time) else { return };
    let Some(basis) = burn::orbital_basis(position, velocity) else { return };
    let delta_v = match (&node, &panel.draft_node) {
        (Some(node), _) => orbital_delta_v(&node.kind, basis),
        (None, Some((_, planned, ..))) => Some(match planned.frame {
            BurnFrame::Orbital => planned.delta_v,
            BurnFrame::Inertial => basis.transpose() * planned.delta_v,
        }),
        (None, None) => None,
    };
    let Some(delta_v) = delta_v else { return };
    let node_color = if node.is_some() { NODE_COLOR } else { DRAFT_NODE_COLOR };
    let Some(node_at) = drawn_position(
        &system.0,
        track,
        node_time,
        crate::presentation::craft_frame(&system.0, track, &settings, &focused, sim_time.time),
        sim_time.time,
    ) else { return };
    let slide_seconds = track
        .leg_at(node_time)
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
    let Some(center) = project(node_at) else { return };
    // Far enough along each axis to give a direction on screen at any zoom.
    let range_m = f64::from(node_at.to_render_relative(scale, freecam.bevy_pos).length()) / scale;
    let screen_axis = |axis: DVec3| {
        let tip = project(node_at + axis * range_m * 0.2)?;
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
    let mut wanted_time = node_time;
    if let (true, Some(pointer)) = (middle.dragged(), middle.interact_pointer_pos()) {
        let along = screen_axis(basis.col(0)).unwrap_or(egui::Vec2::X);
        let slid = pull_rate((pointer - center).dot(along)) * slide_seconds * dt;
        wanted_time = node_time + TimeDelta::from_seconds(slid);
        if let Some(earliest) = earliest {
            wanted_time = wanted_time.max(earliest);
        }
    }
    painter.circle_stroke(center, HANDLE_RADIUS_PX, egui::Stroke::new(2.0, node_color));
    painter.text(
        center + egui::vec2(0.0, HANDLE_RADIUS_PX + 4.0),
        egui::Align2::CENTER_TOP,
        format!("{:.1} m/s", wanted.length()),
        egui::FontId::proportional(12.0),
        node_color,
    );

    if wanted == delta_v && wanted_time == node_time {
        return;
    }
    // An impulse moved by hand no longer comes from its settings.
    panel.operation = Operation::Custom;
    if node.is_none() {
        panel.custom_delta_v = wanted;
        panel.at_time = Some(wanted_time);
        panel.chosen = None;
        return;
    }
    if wanted != delta_v {
        set_orbital_delta_v(&mut missions, wanted);
    }
    if wanted_time != node_time
        && let Some(Event { time, kind: EventKind::Impulse { goal, .. }, .. }) = missions.edit_draft()
    {
        *time = wanted_time;
        *goal = None;
    }
}

/// Bodies `craft` about `primary` can aim at: the others orbiting it at `time`, craft
/// included. With `beyond`, also the others orbiting what `primary` orbits, which a
/// transfer reaches by leaving `primary`'s sphere.
fn transfer_targets(
    system: &System,
    craft: CraftId,
    primary: em_sim::id::BodyIndex,
    time: Instant,
    beyond: bool,
) -> Vec<String> {
    let own = install::body_name(craft);
    let parent = influence::primary_at(system, primary, time).filter(|_| beyond);
    influence::children_at(system, primary, time)
        .chain(parent.into_iter().flat_map(|parent| influence::children_at(system, parent, time)))
        // `children_at` also lists a craft before its deploy and after its end.
        .filter(|&body| body != primary && system.motive(body).exists_at(time))
        .map(|body| system.name(body).to_string())
        .filter(|body| *body != own)
        .collect()
}

/// What the focused craft is aimed at: the panel's target while an operation with a target
/// is chosen, and every craft one of its events docks with.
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
                    let beyond = panel.operation == Operation::Transfer;
                    transfer_targets_from(&system.0, track, sim_time.time, beyond).contains(target)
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
    mut select_on_click: ResMut<crate::camera::picking::SelectOnClick>,
    mut last: Local<Option<String>>,
) {
    // Read by the next frame's click.
    select_on_click.0 = panel.picking;
    // A craft that lost its track has no window to pick from.
    let tracked = |body: &Option<String>| {
        body.as_deref().and_then(install::craft_of).is_some_and(|craft| missions.tracks().contains_key(&craft))
    };
    if panel.picking && focused.current_body_id == *last && !tracked(&last) {
        panel.picking = false;
    }
    if focused.current_body_id == *last {
        return;
    }
    if panel.picking {
        let craft = last.as_deref().and_then(install::craft_of);
        let track = craft.and_then(|craft| missions.tracks().get(&craft));
        match (track, focused.current_body_id.clone()) {
            (Some(track), Some(picked)) => {
                let beyond = panel.operation == Operation::Transfer;
                if transfer_targets_from(&system.0, track, sim_time.time, beyond).contains(&picked) {
                    panel.target = Some(picked);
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

/// [`transfer_targets`] for where `track` is at `now`, or at its start when that is later.
fn transfer_targets_from(system: &System, track: &Track, now: Instant, beyond: bool) -> Vec<String> {
    let from = track.start().map_or(now, |start| now.max(start));
    track
        .leg_at(from)
        .and_then(|leg| system.index_of(leg.primary))
        .map(|primary| transfer_targets(system, track.craft, primary, from, beyond))
        .unwrap_or_default()
}

/// What the window asks for. Applied after it is drawn, so drawing can borrow the track.
enum Action {
    Select(EventId),
    SelectDraft,
    DeltaV(DVec3),
    Name(Option<String>),
    Flown(Flown),
    /// The selected impulse, worked out again from changed settings.
    Rewrite(planner::Planned, Option<Goal>),
    /// The Draft joins the log, with its settings and its name.
    Save(planner::Planned, Option<Goal>, Option<String>),
    Done,
    Delete,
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
    approach: Res<ClosestApproach>,
) {
    panel.draft_node = None;
    let Ok(ctx) = contexts.ctx_mut() else { return };
    // A deploy being edited has the Craft window.
    let impulse = missions.draft().filter(|draft| matches!(draft.kind, EventKind::Impulse { .. }));
    let Some(craft) = impulse.map(|draft| draft.craft).or_else(|| focused_craft(&focused, &missions))
    else {
        return;
    };
    let craft = panel.window_craft(craft, impulse.is_some(), |id| missions.tracks().contains_key(id));
    let now = sim_time.time;
    let selected = impulse.map(|draft| draft.id);
    panel.show_craft(craft, |id| missions.tracks().contains_key(id));
    if panel.loaded != selected {
        match impulse {
            Some(event) => panel.load(event),
            None => panel.reset_draft(),
        }
        panel.loaded = selected;
    }

    let mut actions = Vec::new();
    {
        let missions = &*missions;
        let Some(track) = missions.tracks().get(&craft) else { return };
        let node = missions.draft().filter(|draft| matches!(draft.kind, EventKind::Impulse { .. }));
        egui::Window::new("Maneuver").default_width(260.0).show(ctx, |ui| {
            ui.strong(&track.name);

            if ui.selectable_label(node.is_none(), "Draft").clicked() && node.is_some() {
                actions.push(Action::SelectDraft);
            }
            let impulses = missions.impulses(craft);
            let mut number = impulses.len() + 1;
            for (index, event) in impulses.iter().enumerate() {
                let selected = node.is_some_and(|node| node.id == event.id);
                if selected {
                    number = index + 1;
                }
                let name = planner::shown_name(event, index + 1);
                let time = format_sim_time_for_mode(clock.mode, event.time);
                let mut label = egui::RichText::new(format!("{name}  {time}"));
                if !missions.applied(event.id) {
                    label = label.color(REFUSED_COLOR);
                }
                if ui.selectable_label(selected, label).clicked() && !selected {
                    actions.push(Action::Select(event.id));
                }
            }

            ui.separator();
            if node.is_some_and(|node| !missions.applied(node.id)) {
                ui.colored_label(REFUSED_COLOR, "Did not apply");
            }
            let approach = approach.0.filter(|found| found.0 == craft).map(|found| found.1);
            let view =
                planner::View { missions, system: &system.0, track, node, number, now, approach, clock: clock.mode };
            planner::planner(ui, &mut panel, &view, &mut actions);
        });
    }

    let rewrite = |event: &mut Event, planned: planner::Planned, goal: Option<Goal>| {
        event.time = planned.time;
        if let EventKind::Impulse { delta_v, frame, goal: kept, .. } = &mut event.kind {
            (*delta_v, *frame, *kept) = (planned.delta_v, planned.frame, goal);
        }
    };
    for action in actions {
        match action {
            Action::Select(id) => {
                missions.draft_existing(id);
            }
            // Like choosing another impulse, this keeps the changes to the one left.
            Action::SelectDraft | Action::Done => missions.commit_draft(),
            Action::DeltaV(wanted) => set_orbital_delta_v(&mut missions, wanted),
            Action::Rewrite(planned, goal) => {
                if planned.time.is_finite()
                    && let Some(event) = missions.edit_draft()
                {
                    rewrite(event, planned, goal);
                }
            }
            Action::Flown(wanted) => {
                if let Some(Event { kind: EventKind::Impulse { flown, .. }, .. }) = missions.edit_draft() {
                    *flown = wanted;
                }
            }
            Action::Name(wanted) => {
                if let Some(Event { kind: EventKind::Impulse { name, .. }, .. }) = missions.edit_draft() {
                    *name = wanted;
                }
            }
            Action::Save(planned, goal, wanted) => {
                let mut event = new_impulse(&missions, craft, planned.time, planned.delta_v, planned.frame);
                rewrite(&mut event, planned, goal);
                if let EventKind::Impulse { name, flown, .. } = &mut event.kind {
                    *name = wanted;
                    *flown = panel.draft_node.as_ref().map_or(Flown::Instant, |draft| draft.3);
                }
                missions.draft_new(event);
                missions.commit_draft();
                panel.reset_draft();
            }
            Action::Delete => missions.delete_draft(),
        }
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
            propulsion: None,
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
        world.init_resource::<crate::camera::picking::SelectOnClick>();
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
        assert!(world.resource::<crate::camera::picking::SelectOnClick>().0);

        world.resource_mut::<FocusedBodyState>().current_body_id = Some("Luna".into());
        world.run_system(pick).unwrap();
        assert_eq!(world.resource::<FocusedBodyState>().current_body_id.as_deref(), Some(ship_body.as_str()));
        assert!(!world.resource::<ManeuverPanel>().picking);
        assert_eq!(world.resource::<ManeuverPanel>().target.as_deref(), Some("Luna"));

        // Not picking, a selection is a selection.
        world.resource_mut::<FocusedBodyState>().current_body_id = Some("Luna".into());
        world.run_system(pick).unwrap();
        assert_eq!(world.resource::<FocusedBodyState>().current_body_id.as_deref(), Some("Luna"));
        assert!(!world.resource::<crate::camera::picking::SelectOnClick>().0);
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
            propulsion: None,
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
        let base = planner::Base::for_draft(&missions.tracks()[&ship], Instant::J2000);
        let node = planner::plan(&panel, &system, &base, None).expect("the planes cross");
        let after = node.time + TimeDelta::from_seconds(60.0);
        missions.draft_new(new_impulse(&missions, ship, node.time, node.delta_v, node.frame));
        missions.commit_draft();
        recompile(&mut system, &mut missions);
        let off = normal(&missions, ship, after).angle_between(normal(&missions, station, after));
        assert!(off.to_degrees() < 1e-6, "{}", off.to_degrees());
    }

    #[test]
    fn each_craft_has_its_own_draft() {
        let (first, second) = (CraftId::new(), CraftId::new());
        let exists = |_: &CraftId| true;
        let mut panel = ManeuverPanel::default();
        panel.show_craft(first, exists);
        panel.operation = Operation::ChangeApoapsis;
        panel.altitude_km = 900.0;
        panel.name = Some("Raise".into());

        panel.show_craft(second, exists);
        assert!(panel.operation == Operation::Custom);
        assert_eq!(panel.custom_delta_v, DVec3::ZERO);
        assert_eq!((panel.altitude_km, panel.name.as_deref()), (500.0, None));

        panel.show_craft(first, exists);
        assert!(panel.operation == Operation::ChangeApoapsis);
        assert_eq!((panel.altitude_km, panel.name.as_deref()), (900.0, Some("Raise")));

        // While the first craft picks a target, selecting the second leaves the window, and
        // so the picking, with the first.
        panel.picking = true;
        assert!(panel.window_craft(second, false, exists) == first);
        assert!(panel.window_craft(second, true, exists) == second);
        assert!(panel.window_craft(second, false, |id| *id != first) == second);
        panel.picking = false;
        assert!(panel.window_craft(second, false, exists) == second);

        // A craft that is gone leaves no Draft behind.
        panel.show_craft(second, |id| *id != first);
        assert!(panel.set_aside.is_empty());
    }
}
