//! Undo and redo for edits to the mission log and to bodies.
//!
//! The history lasts for the session and is not saved. An entry holds the whole value before
//! and after the edit: the mission log, or one body.

use std::collections::VecDeque;

use bevy::prelude::*;
use bevy_egui::{egui, EguiContexts};
use em_mission::MissionLog;
use em_sim::system::{BodyDef, System};

use crate::body::universe::Universe;
use crate::gui::menu::escape::UnsavedChanges;
use crate::gui::planetarium::input::egui_wants_keyboard;
use crate::missions::Missions;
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

    pub fn clear(&mut self) {
        self.done.clear();
        self.undone.clear();
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.done.len()
    }
}

#[derive(Clone)]
pub enum State {
    Missions(MissionLog),
    Body(Box<BodyDef>),
}

pub struct Edit {
    before: State,
    after: State,
}

#[derive(Resource)]
pub struct Undo {
    history: History<Edit>,
    /// The log as of the last look, and the revision it had.
    log: MissionLog,
    log_revision: u64,
    authored: u64,
    /// The egui widget a body edit came from, and that edit's serial. While the widget stays
    /// dragged or focused, further changes join the same edit.
    gesture: Option<(egui::Id, u64)>,
}

impl Default for Undo {
    fn default() -> Self {
        Self {
            history: History::new(UNDO_LIMIT),
            log: MissionLog::new(),
            log_revision: 0,
            authored: 0,
            gesture: None,
        }
    }
}

impl Undo {
    /// Forget everything, as on loading or leaving a universe.
    pub fn clear(&mut self) {
        self.history.clear();
        self.gesture = None;
    }

    /// Record the log's change since the last look, if a player made it. A change from a
    /// load or the demo only moves the baseline.
    pub fn observe_missions(&mut self, missions: &Missions) {
        if missions.log_revision() == self.log_revision {
            return;
        }
        self.log_revision = missions.log_revision();
        let authored = missions.authored() != self.authored;
        self.authored = missions.authored();
        if missions.log() == &self.log {
            return;
        }
        let before = std::mem::replace(&mut self.log, missions.log().clone());
        if authored {
            self.history
                .push(Edit { before: State::Missions(before), after: State::Missions(self.log.clone()) });
        }
    }

    /// `active` is the egui widget being dragged or holding focus this frame.
    pub fn end_gesture_unless(&mut self, active: Option<egui::Id>) {
        if self.gesture.map(|(widget, _)| widget) != active {
            self.gesture = None;
        }
    }

    /// Record a change to one body. Changes from one drag or one stay in a text field are
    /// a single edit.
    pub fn record_body(&mut self, before: BodyDef, after: BodyDef, active: Option<egui::Id>) {
        let after = State::Body(Box::new(after));
        if let Some((widget, serial)) = self.gesture
            && Some(widget) == active
            && self.history.amend(serial, |edit| edit.after = after.clone())
        {
            return;
        }
        let serial = self.history.push(Edit { before: State::Body(Box::new(before)), after });
        self.gesture = active.map(|widget| (widget, serial));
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
        // An open edit is finished first, so that undo takes it back and redo can return it.
        if missions.draft_refused_deploy() {
            missions.cancel_draft();
        } else {
            missions.commit_draft();
        }
        self.observe_missions(missions);

        match self.step(direction)? {
            State::Missions(log) => {
                missions.restore_log(log.clone());
                self.log = log;
                self.log_revision = missions.log_revision();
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

pub fn body_def(system: &System, index: em_sim::id::BodyIndex) -> BodyDef {
    BodyDef {
        info: system.info(index).clone(),
        motive: system.motive(index).clone(),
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

/// Cmd-Z or Ctrl-Z undoes. With Shift, or as Cmd-Y or Ctrl-Y, it redoes. A focused text
/// field keeps the keys for its own undo.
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
    let command = keys.any_pressed([
        KeyCode::SuperLeft,
        KeyCode::SuperRight,
        KeyCode::ControlLeft,
        KeyCode::ControlRight,
    ]);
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

    #[test]
    fn a_loaded_log_is_not_an_edit() {
        let mut missions = Missions::default();
        let mut undo = Undo::default();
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
