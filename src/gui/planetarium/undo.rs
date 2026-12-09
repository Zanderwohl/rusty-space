//! Undo and redo for edits to the mission log and to bodies.
//!
//! The history lasts for the session and is not saved. An entry holds the whole value before
//! and after the edit: the mission log, or one body.

use std::collections::VecDeque;

use bevy::prelude::*;
use bevy_egui::{egui, EguiContexts};
use em_foundations::time::Instant;
use em_mission::MissionLog;
use em_sim::system::{BodyDef, System};

use crate::body::universe::Universe;
use crate::gui::menu::escape::UnsavedChanges;
use crate::gui::planetarium::input::egui_wants_keyboard;
use crate::missions::{recompile, Missions};
use crate::sim::world::SimSystem;
use crate::sim::{BodySelection, CalculateTrajectory};

pub const UNDO_LIMIT: usize = 100;

/// Edits in the order they were made, capped at `limit`. A `VecDeque` because the oldest
/// edit is dropped from the front on every push once the cap is reached.
pub struct History<T> {
    done: VecDeque<(u64, T)>,
    undone: Vec<(u64, T)>,
    next_serial: u64,
    limit: usize,
}

impl<T> History<T> {
    pub fn new(limit: usize) -> Self {
        Self { done: VecDeque::with_capacity(limit), undone: Vec::new(), next_serial: 0, limit }
    }

    /// Returns a serial for [`Self::amend`]. Edits that were undone can no longer be redone.
    pub fn push(&mut self, edit: T) -> u64 {
        self.undone.clear();
        if self.done.len() == self.limit {
            self.done.pop_front();
        }
        let serial = self.next_serial;
        self.next_serial += 1;
        self.done.push_back((serial, edit));
        serial
    }

    /// Change the newest edit in place, if it is still the one `serial` names.
    pub fn amend(&mut self, serial: u64, change: impl FnOnce(&mut T)) -> bool {
        match self.done.back_mut() {
            Some((newest, edit)) if *newest == serial && self.undone.is_empty() => {
                change(edit);
                true
            }
            _ => false,
        }
    }

    pub fn undo(&mut self) -> Option<&T> {
        let entry = self.done.pop_back()?;
        self.undone.push(entry);
        self.undone.last().map(|(_, edit)| edit)
    }

    pub fn redo(&mut self) -> Option<&T> {
        let entry = self.undone.pop()?;
        self.done.push_back(entry);
        self.done.back().map(|(_, edit)| edit)
    }

    /// Drop the newest edit, if it is still the one `serial` names.
    pub fn discard(&mut self, serial: u64) -> bool {
        let newest = self.done.back().is_some_and(|(newest, _)| *newest == serial);
        if newest && self.undone.is_empty() {
            self.done.pop_back();
        }
        newest && self.undone.is_empty()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.done.len()
    }
}

#[derive(Clone)]
pub enum State {
    /// The log, and whether it was the demo with nothing changed.
    Missions(MissionLog, bool),
    Body(Box<BodyDef>),
}

pub struct Edit {
    before: State,
    after: State,
}

#[derive(Resource)]
pub struct Undo {
    history: History<Edit>,
    /// The log as of the last look, and the revision it had. `None` until the first look.
    log: MissionLog,
    demo_untouched: bool,
    log_revision: Option<u64>,
    authored: u64,
    /// While `widget` stays dragged or focused, further changes to `body` join one edit.
    gesture: Option<Gesture>,
}

struct Gesture {
    widget: egui::Id,
    body: String,
    serial: u64,
    before: Box<BodyDef>,
}

impl Default for Undo {
    fn default() -> Self {
        Self {
            history: History::new(UNDO_LIMIT),
            log: MissionLog::new(),
            demo_untouched: false,
            log_revision: None,
            authored: 0,
            gesture: None,
        }
    }
}

impl Undo {
    /// Forget the history and the log it was measured against, as on leaving a universe.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Record the log's change since the last look, if a player made it. A change from a
    /// load or the demo only moves the baseline.
    pub fn observe_missions(&mut self, missions: &Missions) {
        if Some(missions.log_revision()) == self.log_revision {
            return;
        }
        let first = self.log_revision.is_none();
        self.log_revision = Some(missions.log_revision());
        let authored = missions.authored() != self.authored && !first;
        self.authored = missions.authored();
        let demo_before = std::mem::replace(&mut self.demo_untouched, missions.demo_untouched());
        if missions.log() == &self.log {
            return;
        }
        let before = std::mem::replace(&mut self.log, missions.log().clone());
        if authored {
            self.history.push(Edit {
                before: State::Missions(before, demo_before),
                after: State::Missions(self.log.clone(), self.demo_untouched),
            });
        }
    }

    /// `active` is the egui widget being dragged or holding focus this frame.
    pub fn end_gesture_unless(&mut self, active: Option<egui::Id>) {
        if self.gesture.as_ref().map(|gesture| gesture.widget) != active {
            self.gesture = None;
        }
    }

    /// Record a change to one body. Changes from one drag or one stay in a text field are
    /// a single edit, and none at all when they end where they began.
    pub fn record_body(&mut self, before: BodyDef, after: BodyDef, active: Option<egui::Id>) {
        if let Some(gesture) = &self.gesture
            && Some(gesture.widget) == active
            && gesture.body == after.info.id
        {
            let unchanged = *gesture.before == after;
            let serial = gesture.serial;
            let amended = match unchanged {
                true => self.history.discard(serial),
                false => self.history.amend(serial, |edit| edit.after = State::Body(Box::new(after.clone()))),
            };
            if amended {
                if unchanged {
                    self.gesture = None;
                }
                return;
            }
        }
        self.gesture = None;
        if before == after {
            return;
        }
        let body = after.info.id.clone();
        let kept = Box::new(before);
        let serial = self.history.push(Edit {
            before: State::Body(kept.clone()),
            after: State::Body(Box::new(after)),
        });
        self.gesture = active.map(|widget| Gesture { widget, body, serial, before: kept });
    }

    fn step(&mut self, direction: Direction) -> Option<State> {
        self.gesture = None;
        match direction {
            Direction::Undo => self.history.undo().map(|edit| edit.before.clone()),
            Direction::Redo => self.history.redo().map(|edit| edit.after.clone()),
        }
    }

    /// Take one step and write its state back. `None` when there is nothing to step to.
    /// `Some(true)` when a body changed, so trajectories have to be computed again.
    pub fn apply(
        &mut self,
        direction: Direction,
        missions: &mut Missions,
        system: &mut System,
        universe: &mut Universe,
    ) -> Option<bool> {
        // Whether a drafted deploy applies is read from the compile, which may be a frame old.
        recompile(system, missions);
        // Committing a changed draft is a new edit, which would end redo.
        if direction == Direction::Redo && missions.draft_changes_log() {
            return None;
        }
        // An open edit is finished first, so that undo takes it back and redo can return it.
        if missions.draft_refused_deploy() {
            missions.cancel_draft();
        } else {
            missions.commit_draft();
        }
        self.observe_missions(missions);

        match self.step(direction)? {
            State::Missions(log, demo_untouched) => {
                missions.restore_log(log.clone(), demo_untouched);
                self.log = log;
                self.demo_untouched = demo_untouched;
                self.log_revision = Some(missions.log_revision());
                self.authored = missions.authored();
                Some(false)
            }
            State::Body(def) => {
                write_body(system, universe, *def);
                Some(true)
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Direction {
    Undo,
    Redo,
}

/// The body as authored. The solver's joins and its progress are left out: they were worked
/// out against the system as it was, and they change every frame a solve runs.
pub fn body_def(system: &System, index: em_sim::id::BodyIndex) -> BodyDef {
    let mut motive = system.motive(index).clone();
    motive.remove_derived_events_after(Instant::from_seconds_since_j2000(f64::NEG_INFINITY));
    BodyDef {
        info: system.info(index).clone(),
        motive,
        rotation: system.rotation(index).cloned(),
        appearance: system.appearance(index).clone(),
    }
}

fn write_body(system: &mut System, universe: &mut Universe, def: BodyDef) {
    let Some(index) = system.by_name(&def.info.id) else { return };
    // Labels and saves read the name map.
    universe.remove_by_id(&def.info.id);
    universe.insert(def.info.display_name().to_string(), def.info.id.clone());
    *system.info_mut(index) = def.info;
    *system.motive_mut(index) = def.motive;
    system.set_rotation(index, def.rotation);
    *system.appearance_mut(index) = def.appearance;
}

pub fn clear_undo(mut undo: ResMut<Undo>) {
    undo.clear();
}

pub fn record_mission_edits(missions: Res<Missions>, mut undo: ResMut<Undo>) {
    undo.observe_missions(&missions);
}

/// Cmd-Z undoes on macOS, Ctrl-Z elsewhere. With Shift, or with Y, it redoes. Nothing
/// happens while an egui widget has keyboard focus: a text field has its own undo.
pub fn undo_shortcuts(
    keys: Res<ButtonInput<KeyCode>>,
    mut contexts: EguiContexts,
    mut undo: ResMut<Undo>,
    mut missions: ResMut<Missions>,
    mut system: ResMut<SimSystem>,
    mut universe: ResMut<Universe>,
    mut calc: MessageWriter<CalculateTrajectory>,
    mut unsaved: ResMut<UnsavedChanges>,
) {
    // Left Ctrl is the free camera's descend key, so macOS does not take it.
    let command = keys.any_pressed(if cfg!(target_os = "macos") {
        [KeyCode::SuperLeft, KeyCode::SuperRight]
    } else {
        [KeyCode::ControlLeft, KeyCode::ControlRight]
    });
    let shift = keys.any_pressed([KeyCode::ShiftLeft, KeyCode::ShiftRight]);
    let direction = match (keys.just_pressed(KeyCode::KeyZ), keys.just_pressed(KeyCode::KeyY)) {
        (true, _) if shift => Direction::Redo,
        (true, _) => Direction::Undo,
        (false, true) => Direction::Redo,
        (false, false) => return,
    };
    if !command || egui_wants_keyboard(&mut contexts) {
        return;
    }
    if undo.apply(direction, &mut missions, &mut system.0, &mut universe) == Some(true) {
        // A mass or a primary reaches every orbit that hangs off the body.
        calc.write(CalculateTrajectory { selection: BodySelection::All });
        unsaved.0 = true;
    }
}

#[cfg(test)]
mod tests {
    use em_foundations::time::Instant;
    use em_mission::{CraftId, EventKind};
    use em_sim::presets::soi_test;

    use super::*;

    #[test]
    fn the_oldest_edit_is_dropped_at_the_limit() {
        let mut history = History::new(3);
        for edit in 0..5 {
            history.push(edit);
        }
        assert_eq!(history.len(), 3);
        assert_eq!(history.undo(), Some(&4));
        assert_eq!(history.undo(), Some(&3));
        assert_eq!(history.undo(), Some(&2));
        assert_eq!(history.undo(), None);
    }

    #[test]
    fn a_new_edit_ends_redo() {
        let mut history = History::new(10);
        history.push(1);
        history.push(2);
        assert_eq!(history.undo(), Some(&2));
        assert_eq!(history.redo(), Some(&2));
        history.undo();
        history.push(3);
        assert_eq!(history.redo(), None);
        assert_eq!(history.undo(), Some(&3));
        assert_eq!(history.undo(), Some(&1));
    }

    #[test]
    fn only_the_newest_edit_can_be_amended() {
        let mut history = History::new(10);
        let first = history.push(1);
        let second = history.push(2);
        assert!(!history.amend(first, |edit| *edit = 10));
        assert!(history.amend(second, |edit| *edit = 20));
        history.undo();
        assert!(!history.amend(first, |edit| *edit = 10), "an edit that was undone past is closed");
        assert_eq!(history.redo(), Some(&20));
    }

    fn end(missions: &mut Missions, seconds: f64) -> em_mission::EventId {
        missions.insert_event(CraftId::new(), Instant::from_seconds_since_j2000(seconds), EventKind::End)
    }

    #[test]
    fn a_mission_edit_is_undone_and_redone() {
        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        let mut universe = Universe::default();
        let mut missions = Missions::default();
        let mut undo = Undo::default();
        undo.observe_missions(&missions);

        let first = end(&mut missions, 10.0);
        undo.observe_missions(&missions);
        let second = end(&mut missions, 20.0);
        undo.observe_missions(&missions);

        undo.apply(Direction::Undo, &mut missions, &mut system, &mut universe);
        assert!(missions.log().get(first).is_some());
        assert!(missions.log().get(second).is_none());
        assert!(missions.has_unsaved());

        undo.apply(Direction::Redo, &mut missions, &mut system, &mut universe);
        assert!(missions.log().get(second).is_some());

        undo.observe_missions(&missions);
        assert_eq!(undo.history.len(), 2, "undo and redo are not edits themselves");
    }

    /// A move of several events, and a delete of several, are each one step.
    #[test]
    fn a_move_and_a_delete_of_a_selection_are_one_step_each() {
        use em_foundations::time::TimeDelta;

        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        let mut universe = Universe::default();
        let mut missions = Missions::default();
        let mut undo = Undo::default();
        undo.observe_missions(&missions);
        let (first, second) = (end(&mut missions, 10.0), end(&mut missions, 20.0));
        undo.observe_missions(&missions);
        let placed = missions.log().clone();
        let steps = undo.history.len();

        // These events have no craft and never apply. A move is put back only for one that stops applying.
        recompile(&mut system, &mut missions);
        missions.select([first, second]);
        for seconds in [5.0, 30.0, 60.0] {
            missions.move_selection(TimeDelta::from_seconds(seconds));
            recompile(&mut system, &mut missions);
            undo.observe_missions(&missions);
        }
        assert_eq!(undo.history.len(), steps, "a move in progress is no edit");
        missions.finish_move();
        recompile(&mut system, &mut missions);
        undo.observe_missions(&missions);
        assert_eq!(undo.history.len(), steps + 1);
        let moved = missions.log().clone();
        let times: Vec<f64> = moved.in_order().iter().map(|event| event.time.to_j2000_seconds()).collect();
        assert_eq!(times, [70.0, 80.0]);

        missions.delete_selection();
        undo.observe_missions(&missions);
        assert_eq!(undo.history.len(), steps + 2);
        assert!(missions.log().is_empty());

        undo.apply(Direction::Undo, &mut missions, &mut system, &mut universe);
        assert_eq!(*missions.log(), moved);
        undo.apply(Direction::Undo, &mut missions, &mut system, &mut universe);
        assert_eq!(*missions.log(), placed);
        undo.apply(Direction::Redo, &mut missions, &mut system, &mut universe);
        assert_eq!(*missions.log(), moved);
    }

    /// Without the reset, the first edit in the next universe would record the previous
    /// universe's log as what to undo to.
    #[test]
    fn leaving_a_universe_forgets_its_log() {
        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        let mut universe = Universe::default();
        let mut missions = Missions::default();
        let mut undo = Undo::default();
        undo.observe_missions(&missions);
        let old = end(&mut missions, 10.0);
        undo.observe_missions(&missions);

        missions.clear();
        undo.clear();
        missions.load(MissionLog::new());
        undo.observe_missions(&missions);
        assert_eq!(undo.history.len(), 0);

        end(&mut missions, 20.0);
        undo.observe_missions(&missions);
        undo.apply(Direction::Undo, &mut missions, &mut system, &mut universe);
        assert!(missions.log().get(old).is_none());
        assert!(missions.log().is_empty());
    }

    #[test]
    fn redo_waits_while_a_changed_draft_is_open() {
        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        let mut universe = Universe::default();
        let mut missions = Missions::default();
        let mut undo = Undo::default();
        undo.observe_missions(&missions);
        let first = end(&mut missions, 10.0);
        undo.observe_missions(&missions);
        let second = end(&mut missions, 20.0);
        undo.observe_missions(&missions);
        undo.apply(Direction::Undo, &mut missions, &mut system, &mut universe);

        assert!(missions.draft_existing(first));
        missions.edit_draft().expect("a draft is open").time = Instant::from_seconds_since_j2000(15.0);
        assert_eq!(undo.apply(Direction::Redo, &mut missions, &mut system, &mut universe), None);
        assert!(missions.draft().is_some(), "the draft stays open");

        missions.cancel_draft();
        assert_eq!(undo.apply(Direction::Redo, &mut missions, &mut system, &mut universe), Some(false));
        assert!(missions.log().get(second).is_some());
    }

    #[test]
    fn a_change_that_is_typed_back_leaves_no_edit() {
        let system = System::from_contents(&soi_test()).expect("the test system builds");
        let mut undo = Undo::default();
        let index = system.indices().next().expect("the test system has a body");
        let widget = Some(egui::Id::new("name"));
        let original = body_def(&system, index);
        let mut typed = original.clone();
        typed.info.name = Some("x".into());

        undo.record_body(original.clone(), original.clone(), widget);
        assert_eq!(undo.history.len(), 0);
        undo.record_body(original.clone(), typed.clone(), widget);
        assert_eq!(undo.history.len(), 1);
        undo.record_body(typed, original, widget);
        assert_eq!(undo.history.len(), 0);
    }

    #[test]
    fn a_loaded_log_is_not_an_edit() {
        let mut missions = Missions::default();
        let mut undo = Undo::default();
        undo.observe_missions(&missions);
        let mut log = MissionLog::new();
        let mut other = Missions::default();
        let id = end(&mut other, 10.0);
        log.merge(other.log());
        missions.load(log);
        undo.observe_missions(&missions);
        assert_eq!(undo.history.len(), 0);

        missions.delete_event(id);
        undo.observe_missions(&missions);
        assert_eq!(undo.history.len(), 1);
    }

    #[test]
    fn one_drag_on_a_body_is_one_edit() {
        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        let mut universe = Universe::default();
        let mut missions = Missions::default();
        let mut undo = Undo::default();
        let index = system.indices().next().expect("the test system has a body");
        let mass = system.info(index).mass;
        let widget = Some(egui::Id::new("mass"));

        for step in 1..=3 {
            undo.end_gesture_unless(widget);
            let before = body_def(&system, index);
            system.info_mut(index).mass = mass * (1.0 + step as f64);
            undo.record_body(before, body_def(&system, index), widget);
        }
        undo.end_gesture_unless(None);
        let before = body_def(&system, index);
        system.info_mut(index).major = !before.info.major;
        undo.record_body(before, body_def(&system, index), None);
        assert_eq!(undo.history.len(), 2);

        undo.apply(Direction::Undo, &mut missions, &mut system, &mut universe);
        assert_eq!(system.info(index).mass, mass * 4.0);
        assert_eq!(undo.apply(Direction::Undo, &mut missions, &mut system, &mut universe), Some(true));
        assert_eq!(system.info(index).mass, mass);
        undo.apply(Direction::Redo, &mut missions, &mut system, &mut universe);
        assert_eq!(system.info(index).mass, mass * 4.0);
        assert_eq!(undo.apply(Direction::Redo, &mut missions, &mut system, &mut universe), Some(true));
        assert_eq!(undo.apply(Direction::Redo, &mut missions, &mut system, &mut universe), None);
    }
}
