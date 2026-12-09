//! The mission timeline: a strip along the bottom with a ruler, a row per craft and the
//! scrub head. It reads [`Missions`], sets the clock, selects events and moves them in time,
//! and picks the impulse to edit. `docs/missions.md` has the design.
//!
//! The strip is Bevy UI, but its pointer handling is worked out from the window's cursor
//! and the strip's known geometry: every hit target is a position in time, which a node's
//! `Interaction` does not report.

use bevy::input::mouse::{MouseScrollUnit, MouseWheel};
use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use bevy_egui::{EguiContexts, egui};
use em_ui::timeline::View;

use crate::foundations::time::{Instant, TimeDelta};
use crate::gui::planetarium::FocusedBodyState;
use crate::gui::settings::Settings;
use crate::missions::{HoveredKeyframe, Missions, SelectedKeyframe, TrackHover, TrackMenu};
use crate::sim::SimTime;
use crate::sim::world::SimSystem;

mod ruler;
mod strip;

pub use strip::{StripRows, color_row_labels, despawn_strip, layout_strip, rebuild_rows, spawn_strip};

const RULER_HEIGHT: f32 = 24.0;
const ROW_HEIGHT: f32 = 20.0;
const LABEL_WIDTH: f32 = 120.0;
/// Rows past this are cut off; the strip does not scroll yet.
const MAX_ROWS: usize = 8;
const TAB_LEFT: f32 = 4.0;
const FIT_LEFT: f32 = 26.0;
const ADD_LEFT: f32 = 48.0;
const BUTTON_SIZE: f32 = 18.0;

/// How near the cursor has to be to a mark or the head to take it, pixels.
const GRAB_PX: f32 = 6.0;
const PIXELS_PER_WHEEL_LINE: f32 = 40.0;
const DOUBLE_CLICK_SECONDS: f64 = 0.35;
/// A press that moves less than this is a click, pixels.
const DRAG_PX: f32 = 3.0;
/// Seconds for the rows to open or close.
const TOGGLE_SECONDS: f32 = 0.2;
/// How near an edge, as a fraction of the width, the head gets in play before the view
/// pages.
const FOLLOW_MARGIN: f32 = 0.1;

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    Scrub,
    Pan,
    /// The button went down on a mark and has not yet moved far enough to drag it.
    Press { from: Vec2, keyframe: HoveredKeyframe, shift: bool },
    /// The selection is `by` seconds from where it is logged.
    Move { from_x: f32, by: f64 },
    Rectangle { from: Vec2, shift: bool },
}

#[derive(Resource)]
pub struct Timeline {
    pub view: View,
    pub open: bool,
    /// 0 with only the ruler showing, 1 with the rows fully open.
    pub open_fraction: f32,
    /// Whether the view has been fitted to the tracks of this universe.
    framed: bool,
    drag: Option<Drag>,
    last_cursor: Vec2,
    /// When and on which row the last press landed, for double-clicks.
    last_press: Option<(f64, usize)>,
    /// Escape ended a move this frame, so the press is spent.
    canceled_move: bool,
}

impl Default for Timeline {
    fn default() -> Self {
        Self {
            view: View::new(0.0, 60.0),
            open: true,
            open_fraction: 1.0,
            framed: false,
            drag: None,
            last_cursor: Vec2::ZERO,
            last_press: None,
            canceled_move: false,
        }
    }
}

impl Timeline {
    fn height(&self, rows: usize) -> f32 {
        RULER_HEIGHT + 1.0 + rows.min(MAX_ROWS) as f32 * ROW_HEIGHT * self.open_fraction
    }

    /// True while Escape belongs to a move of the selection.
    pub fn takes_escape(&self) -> bool {
        self.canceled_move || matches!(self.drag, Some(Drag::Move { .. }))
    }

    /// Two corners of the rectangle being dragged out, x across the time area and y down
    /// from the strip's top.
    fn rectangle(&self) -> Option<(Vec2, Vec2)> {
        match self.drag {
            Some(Drag::Rectangle { from, .. }) if from.distance(self.last_cursor) > DRAG_PX => {
                Some((from.min(self.last_cursor), from.max(self.last_cursor)))
            }
            _ => None,
        }
    }
}

/// The events of the marks inside a rectangle from [`Timeline::rectangle`].
fn events_inside(rows: &StripRows, view: &View, width: f32, (low, high): (Vec2, Vec2)) -> Vec<em_mission::EventId> {
    let shown = rows.0.len().min(MAX_ROWS);
    let row_of = |y: f32| ((y - RULER_HEIGHT - 1.0) / ROW_HEIGHT).floor().clamp(0.0, shown as f32 - 1.0) as usize;
    if shown == 0 || high.y < RULER_HEIGHT {
        return Vec::new();
    }
    let mut events = Vec::new();
    for row in &rows.0[row_of(low.y)..=row_of(high.y)] {
        let xs: Vec<f32> = row.marks.iter().map(|mark| view.x_of(mark.time, width)).collect();
        // Marks drawn as one are at the first one's place, and are taken together.
        for (first, count) in em_ui::timeline::clusters(&xs, strip::MERGE_PX) {
            if !(low.x..=high.x).contains(&xs[first]) {
                continue;
            }
            for event in row.marks[first..first + count].iter().filter_map(|mark| mark.event) {
                if !events.contains(&event) {
                    events.push(event);
                }
            }
        }
    }
    events
}

fn frame_all(view: &mut View, rows: &StripRows, width: f32) {
    let from = rows.0.iter().map(|row| row.extent.0).fold(f64::MAX, f64::min);
    let to = rows.0.iter().map(|row| row.extent.1).fold(f64::MIN, f64::max);
    if from <= to {
        view.frame(from, to.max(from + 3_600.0), width);
    }
}

pub fn timeline_input(
    mut timeline: ResMut<Timeline>,
    mut sim_time: ResMut<SimTime>,
    mut hover: ResMut<TrackHover>,
    mut selected: ResMut<SelectedKeyframe>,
    mut menu: ResMut<TrackMenu>,
    mut focused: ResMut<FocusedBodyState>,
    rows: Res<StripRows>,
    mut missions: ResMut<Missions>,
    settings: Res<Settings>,
    system: Res<SimSystem>,
    time: Res<Time>,
    buttons: Res<ButtonInput<MouseButton>>,
    keys: Res<ButtonInput<KeyCode>>,
    mut wheel: MessageReader<MouseWheel>,
    window: Query<&Window, With<PrimaryWindow>>,
) {
    let Ok(window) = window.single() else { return };
    let width = (window.width() - LABEL_WIDTH).max(1.0);
    let timeline = &mut *timeline;
    timeline.canceled_move = false;
    // A collapsed strip shows no marks, so nothing on it stays selected.
    if !timeline.open && !missions.selection().is_empty() {
        missions.select([]);
    }

    if missions.tracks().is_empty() {
        timeline.framed = false;
    } else if !timeline.framed && !rows.0.is_empty() {
        frame_all(&mut timeline.view, &rows, width);
        timeline.framed = true;
    }

    let goal = if timeline.open { 1.0 } else { 0.0 };
    let step = time.delta_secs() / TOGGLE_SECONDS;
    timeline.open_fraction += (goal - timeline.open_fraction).clamp(-step, step);

    // An integrator only walks forward from where it is, so the clock cannot be set.
    let can_set_clock = !(settings.simulation.newtonian && system.0.newtonian_count() > 0);
    let now = sim_time.time.to_j2000_seconds();
    let head = timeline.view.x_of(now, width);

    // Cursor in strip coordinates: x across the time area, y down from the strip's top.
    let top = window.height() - timeline.height(rows.0.len());
    let cursor = window.cursor_position().map(|at| Vec2::new(at.x - LABEL_WIDTH, at.y - top));
    let over = cursor.filter(|at| at.y >= 0.0);
    let row_at = |at: Vec2| {
        let row = ((at.y - RULER_HEIGHT - 1.0) / ROW_HEIGHT).floor();
        (row >= 0.0 && (row as usize) < rows.0.len().min(MAX_ROWS)).then_some(row as usize)
    };

    let shift = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
    match over {
        Some(at) => {
            for event in wheel.read() {
                let lines = |amount: f32| match event.unit {
                    MouseScrollUnit::Line => amount,
                    MouseScrollUnit::Pixel => amount / PIXELS_PER_WHEEL_LINE,
                };
                if shift {
                    timeline.view.pan(lines(event.y) * PIXELS_PER_WHEEL_LINE);
                } else {
                    // Over the label column there is no instant under the cursor.
                    let anchor = if at.x >= 0.0 { at.x } else { head.clamp(0.0, width) };
                    timeline.view.zoom(lines(event.y), anchor, width);
                }
                if event.x != 0.0 {
                    timeline.view.pan(-lines(event.x) * PIXELS_PER_WHEEL_LINE);
                }
            }
        }
        None => wheel.clear(),
    }

    let hovered = over
        .filter(|at| at.x >= 0.0 && timeline.drag.is_none())
        .and_then(|at| {
            let row = &rows.0[row_at(at)?];
            let nearest = row.marks.iter().min_by(|a, b| {
                let gap = |mark: &strip::Mark| (timeline.view.x_of(mark.time, width) - at.x).abs();
                gap(a).total_cmp(&gap(b))
            })?;
            ((timeline.view.x_of(nearest.time, width) - at.x).abs() <= GRAB_PX).then_some(HoveredKeyframe {
                craft: row.craft,
                time: Instant::from_seconds_since_j2000(nearest.time),
                name: nearest.name,
                event: nearest.event,
            })
        });
    if hover.0 != hovered {
        hover.0 = hovered;
    }

    // A press while the menu is open belongs to the menu, which can lie over the strip.
    let menu_open = menu.0.is_some();
    if buttons.just_pressed(MouseButton::Left)
        && !menu_open
        && let Some(at) = over
    {
        let on_button = |left: f32| {
            let x = at.x + LABEL_WIDTH;
            (left..left + BUTTON_SIZE).contains(&x) && (3.0..3.0 + BUTTON_SIZE).contains(&at.y)
        };
        let row = row_at(at);
        let double = row.is_some()
            && timeline.last_press.is_some_and(|(when, last_row)| {
                Some(last_row) == row && time.elapsed_secs_f64() - when < DOUBLE_CLICK_SECONDS
            });
        timeline.last_press = row.map(|row| (time.elapsed_secs_f64(), row));

        if on_button(TAB_LEFT) {
            timeline.open = !timeline.open;
        } else if on_button(FIT_LEFT) {
            frame_all(&mut timeline.view, &rows, width);
        } else if on_button(ADD_LEFT) {
            crate::gui::planetarium::windows::deploy::draft_new_craft(
                &mut missions,
                &system.0,
                &focused,
                settings.frames.orientation,
                sim_time.time,
            );
        } else if let (true, Some(row)) = (double, row) {
            let (from, to) = rows.0[row].extent;
            timeline.view.frame(from, to.max(from + 3_600.0), width);
        } else if let (true, Some(row)) = (at.x < 0.0, row) {
            focused.current_body_id = Some(em_mission::install::body_name(rows.0[row].craft));
        } else if at.x >= 0.0 {
            if row.is_none() || (at.x - head).abs() <= GRAB_PX {
                timeline.drag = Some(Drag::Scrub);
            } else if let Some(keyframe) = hover.0 {
                // A press on one of several selected marks keeps them, to drag together.
                match keyframe.event {
                    Some(id) if shift => missions.toggle_selected(id),
                    Some(id) if !missions.selection().contains(&id) => missions.select([id]),
                    None if !shift => missions.select([]),
                    _ => {}
                }
                if !shift {
                    selected.0 = Some(keyframe);
                }
                timeline.drag = Some(Drag::Press { from: at, keyframe, shift });
            } else {
                timeline.drag = Some(Drag::Rectangle { from: at, shift });
            }
        }
    }
    if buttons.just_pressed(MouseButton::Middle)
        && !menu_open
        && over.is_some()
        && timeline.drag.is_none()
    {
        timeline.drag = Some(Drag::Pan);
    }
    if matches!(timeline.drag, Some(Drag::Move { .. })) && keys.just_pressed(KeyCode::Escape) {
        missions.cancel_move();
        timeline.drag = None;
        timeline.canceled_move = true;
    }
    // Undo during a move puts the log back and ends the move.
    if matches!(timeline.drag, Some(Drag::Move { by, .. }) if by != 0.0) && !missions.is_moving() {
        timeline.drag = None;
    }
    let held = match timeline.drag {
        Some(Drag::Pan) => buttons.pressed(MouseButton::Middle),
        _ => buttons.pressed(MouseButton::Left),
    };
    if !held {
        let editable = |missions: &Missions, id| {
            missions.event(id).is_some_and(crate::gui::planetarium::windows::event::has_editor)
        };
        let rectangle = timeline.rectangle();
        match timeline.drag.take() {
            // A click on a mark: the clock goes there, and its event is the one edited.
            Some(Drag::Press { from, keyframe, shift: false })
                if cursor.is_none_or(|at| at.distance(from) <= DRAG_PX) =>
            {
                if can_set_clock {
                    sim_time.time = keyframe.time;
                }
                selected.0 = Some(keyframe);
                missions.select(keyframe.event);
                if let Some(id) = keyframe.event.filter(|id| editable(&missions, *id)) {
                    missions.draft_existing(id);
                }
            }
            Some(Drag::Move { .. }) => {
                missions.finish_move();
                // Moving finished the edit that was open, so open the moved event again.
                let mut ids = missions.selection().iter().copied();
                if let (Some(id), None) = (ids.next(), ids.next())
                    && editable(&missions, id)
                {
                    missions.draft_existing(id);
                }
            }
            Some(Drag::Rectangle { shift, .. }) => {
                let inside = rectangle.map_or(Vec::new(), |corners| events_inside(&rows, &timeline.view, width, corners));
                let all_selected = !inside.is_empty() && inside.iter().all(|id| missions.selection().contains(id));
                let mut wanted = if shift { missions.selection().clone() } else { Default::default() };
                for id in inside {
                    if shift && all_selected {
                        wanted.remove(&id);
                    } else {
                        wanted.insert(id);
                    }
                }
                missions.select(wanted);
            }
            _ => {}
        }
    }

    // On a mark with an event behind it the menu is about that event. Anywhere else on a
    // row it offers events to add at the instant under the cursor.
    if buttons.just_pressed(MouseButton::Right)
        && !menu_open
        && timeline.drag.is_none()
        && let Some(at) = over.filter(|at| at.x >= 0.0)
        && let Some(row) = row_at(at)
        && let Some(screen) = window.cursor_position()
    {
        let row = &rows.0[row];
        // Marks this close draw as one, so the menu lists each.
        let mut events = Vec::new();
        for mark in &row.marks {
            if (timeline.view.x_of(mark.time, width) - at.x).abs() <= GRAB_PX
                && let Some(event) = mark.event
                && !events.contains(&event)
            {
                events.push(event);
            }
        }
        let time = Instant::from_seconds_since_j2000(timeline.view.time_at(at.x, width));
        menu.open(screen, row.craft, time, events);
    }

    if let Some(at) = cursor {
        match timeline.drag {
            Some(Drag::Scrub) if can_set_clock => {
                let x = at.x.clamp(0.0, width);
                sim_time.time = Instant::from_seconds_since_j2000(timeline.view.time_at(x, width));
            }
            Some(Drag::Pan) => {
                let dx = at.x - timeline.last_cursor.x;
                if dx != 0.0 {
                    timeline.view.pan(dx);
                }
            }
            Some(Drag::Press { from, keyframe, .. })
                if (at.x - from.x).abs() > DRAG_PX
                    && missions.can_move_selection()
                    && keyframe.event.is_some_and(|id| missions.selection().contains(&id)) =>
            {
                timeline.drag = Some(Drag::Move { from_x: from.x, by: 0.0 });
            }
            Some(Drag::Move { from_x, by }) => {
                let wanted = timeline.view.time_at(at.x, width) - timeline.view.time_at(from_x, width);
                if wanted != by {
                    missions.move_selection(TimeDelta::from_seconds(wanted));
                    timeline.drag = Some(Drag::Move { from_x, by: wanted });
                }
            }
            _ => {}
        }
        timeline.last_cursor = at;
    }

    if sim_time.playing && timeline.drag.is_none() {
        let forward = !sim_time.gui_speed.is_sign_negative();
        timeline.view.follow(sim_time.time.to_j2000_seconds(), forward, FOLLOW_MARGIN, width);
    }
    timeline.view.advance(time.delta_secs(), width);
}

/// True while the pointer is over the strip. The camera, the body picker and the track
/// hover stand down then. egui does not count a pointer that only hovers a background area
/// as its own, so the wheel and the hover need this; the area below claims presses.
#[derive(Resource, Default)]
pub struct PointerOverStrip(pub bool);

/// Lay an empty egui area over the strip, so that a press there is egui's.
pub fn claim_pointer_over_strip(
    mut contexts: EguiContexts,
    timeline: Res<Timeline>,
    rows: Res<StripRows>,
    mut over: ResMut<PointerOverStrip>,
) {
    let Ok(ctx) = contexts.ctx_mut() else { return };
    let screen = ctx.viewport_rect();
    let height = timeline.height(rows.0.len());
    let is_over = ctx.pointer_latest_pos().is_some_and(|pointer| pointer.y >= screen.bottom() - height);
    if over.0 != is_over {
        over.0 = is_over;
    }
    egui::Area::new("timeline_strip_pointer".into())
        .fixed_pos(egui::pos2(screen.left(), screen.bottom() - height))
        .order(egui::Order::Background)
        .show(ctx, |ui| {
            ui.allocate_exact_size(egui::vec2(screen.width(), height), egui::Sense::click_and_drag());
        });
}

pub fn reset_timeline(
    mut timeline: ResMut<Timeline>,
    mut hover: ResMut<TrackHover>,
    mut selected: ResMut<SelectedKeyframe>,
    mut menu: ResMut<TrackMenu>,
) {
    *timeline = Timeline::default();
    hover.0 = None;
    selected.0 = None;
    menu.0 = None;
}
