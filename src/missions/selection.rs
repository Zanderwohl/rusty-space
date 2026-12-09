//! The events selected on the timeline, and moving them in time.
//!
//! A moved event keeps its id until the move ends. While it lasts the moved copies compile
//! in place of the logged events, as a draft does, so a drag leaves no removed id in the
//! log for each frame.
//!
//! An impulse with a goal is worked out again where it is moved to. One placed at an apsis
//! or a node therefore stays at the passage nearest the time asked for, and goes to the
//! next passage when the drag is nearer that one. See `em_mission::replan::Base::for_node`.

use std::collections::{BTreeMap, BTreeSet};

use em_foundations::time::TimeDelta;
use em_mission::{Event, EventId};

use super::Missions;

impl Missions {
    pub fn selection(&self) -> &BTreeSet<EventId> {
        &self.selection
    }

    /// Ids that are no events are dropped.
    pub fn select(&mut self, ids: impl IntoIterator<Item = EventId>) {
        self.selection = ids.into_iter().filter(|id| self.event(*id).is_some()).collect();
    }

    pub fn toggle_selected(&mut self, id: EventId) {
        if !self.selection.remove(&id) && self.event(id).is_some() {
            self.selection.insert(id);
        }
    }

    pub(super) fn reselect(&mut self, from: EventId, to: Option<EventId>) {
        if self.selection.remove(&from)
            && let Some(to) = to
        {
            self.selection.insert(to);
        }
    }

    /// Remove every selected event, each as [`Missions::delete_event`] does. A move in
    /// progress is dropped first.
    pub fn delete_selection(&mut self) {
        self.cancel_move();
        for id in std::mem::take(&mut self.selection) {
            self.delete_event(id);
        }
    }

    pub fn is_moving(&self) -> bool {
        !self.moved.is_empty()
    }

    /// Show the selected events `by` later than they are logged. An edit in progress is
    /// finished first. Each call is measured from the log, not from the call before.
    pub fn move_selection(&mut self, by: TimeDelta) {
        self.commit_draft();
        self.moved = self
            .selection
            .iter()
            .filter_map(|id| self.log.get(*id))
            .map(|event| Event { time: event.time + by, ..event.clone() })
            .filter(|event| event.is_finite())
            .collect();
        self.log_revision += 1;
    }

    /// The moved events join the log where the last compile put them, under new ids.
    pub fn finish_move(&mut self) {
        let moved = std::mem::take(&mut self.moved);
        // An impulse with a goal goes where the goal put it, not where it was dragged to.
        let placed = std::mem::take(&mut self.replanned);
        let ends: BTreeMap<EventId, Event> = moved.into_iter().chain(placed).map(|event| (event.id, event)).collect();
        for event in ends.into_values() {
            let Some(logged) = self.log.get(event.id) else { continue };
            if (logged.time, &logged.kind) == (event.time, &event.kind) {
                continue;
            }
            let id = EventId::new();
            self.log.remove(event.id);
            self.reselect(event.id, Some(id));
            self.log.insert(Event { id, author: self.author, ..event });
            self.changed_by_player();
        }
        self.log_revision += 1;
    }

    pub fn cancel_move(&mut self) {
        if !std::mem::take(&mut self.moved).is_empty() {
            self.replanned.clear();
            self.log_revision += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use bevy::math::DVec3;
    use em_foundations::time::Instant;
    use em_mission::replan::{self, Base};
    use em_mission::{BurnFrame, BurnPlace, CraftId, EventKind, Flown, Goal, OrbitElements};
    use em_sim::presets::soi_test;
    use em_sim::system::System;

    use super::*;
    use crate::missions::recompile;

    const PERIOD: f64 = 6_464.0;

    /// A craft on an ellipse with an impulse placed at periapsis and one with no goal.
    fn planned() -> (System, Missions, EventId, EventId) {
        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        em_sim::propagate::evaluate_at(&mut system, Instant::J2000);
        let mut missions = Missions::default();
        let craft = CraftId::new();
        missions.insert_event(craft, Instant::J2000, EventKind::Deploy {
            name: "Ship".into(),
            mass_kg: 1_000.0,
            propulsion: None,
            primary: "Earth".into(),
            orbit: OrbitElements { eccentricity: 0.1, true_anomaly_deg: 90.0, ..OrbitElements::circular(7.5e6, 0.0) },
        });
        recompile(&mut system, &mut missions);
        let goal = Goal::Apoapsis { at: BurnPlace::Periapsis, altitude_m: 3.0e6 };
        let found = {
            let track = &missions.tracks()[&craft];
            let base = Base { track, from: Instant::J2000, at_time: Instant::J2000 };
            replan::impulse(&system, &base, &goal, None).unwrap()
        };
        let impulse = |delta_v, goal| EventKind::Impulse {
            delta_v,
            frame: BurnFrame::Orbital,
            exhaust_velocity_m_s: None,
            flown: Flown::Instant,
            goal,
            name: None,
        };
        let pinned = missions.insert_event(craft, found.time, impulse(found.delta_v, Some(goal)));
        let later = found.time + TimeDelta::from_seconds(20_000.0);
        let free = missions.insert_event(craft, later, impulse(DVec3::X, None));
        recompile(&mut system, &mut missions);
        assert!(missions.issues().is_empty(), "{:?}", missions.issues());
        (system, missions, pinned, free)
    }

    #[test]
    fn the_selection_follows_an_event_through_an_edit() {
        let (_, mut missions, pinned, free) = planned();
        missions.select([pinned, free, EventId::new()]);
        assert_eq!(missions.selection().len(), 2);
        missions.draft_existing(pinned);
        let drafted = missions.draft().unwrap().id;
        assert!(missions.selection().contains(&drafted) && !missions.selection().contains(&pinned));
        missions.commit_draft();
        assert!(missions.selection().contains(&pinned));
        missions.toggle_selected(free);
        assert_eq!(missions.selection().iter().copied().collect::<Vec<_>>(), [pinned]);
        missions.delete_event(pinned);
        assert!(missions.selection().is_empty());
    }

    /// An impulse at periapsis stays there for a short move and goes to the next periapsis
    /// for a move of most of a revolution. One with no goal moves by what was asked.
    #[test]
    fn a_moved_impulse_placed_at_an_apsis_goes_to_the_nearest_passage() {
        let (mut system, mut missions, pinned, free) = planned();
        let at = |missions: &Missions, id| missions.working_log().get(id).unwrap().time;
        let (pinned_at, free_at) = (at(&missions, pinned), at(&missions, free));
        let log_before = missions.log().clone();
        missions.select([pinned, free]);

        missions.move_selection(TimeDelta::from_seconds(600.0));
        recompile(&mut system, &mut missions);
        assert!((at(&missions, pinned) - pinned_at).to_seconds().abs() < 1e-3);
        assert_eq!(at(&missions, free), free_at + TimeDelta::from_seconds(600.0));
        assert_eq!(*missions.log(), log_before, "a move in progress leaves the log alone");

        missions.move_selection(TimeDelta::from_seconds(0.8 * PERIOD));
        recompile(&mut system, &mut missions);
        let moved = (at(&missions, pinned) - pinned_at).to_seconds();
        assert!((moved - PERIOD).abs() < 5.0, "{moved} s");

        missions.finish_move();
        recompile(&mut system, &mut missions);
        assert!(!missions.is_moving() && missions.issues().is_empty());
        let times: Vec<f64> = missions.selection().iter().map(|id| (missions.log().get(*id).unwrap().time - pinned_at).to_seconds()).collect();
        assert_eq!(times.len(), 2);
        assert!(times.iter().any(|t| (t - PERIOD).abs() < 5.0), "{times:?}");
        assert!(times.iter().any(|t| (t - 20_000.0 - 0.8 * PERIOD).abs() < 1e-6), "{times:?}");
        assert!(missions.log().get(pinned).is_none() && missions.log().get(free).is_none());
    }

    /// Deleting a selected deploy takes the craft's other events with it, selected or not.
    #[test]
    fn deleting_the_selection_removes_each_event() {
        let (mut system, mut missions, pinned, free) = planned();
        missions.select([pinned]);
        missions.delete_selection();
        recompile(&mut system, &mut missions);
        assert!(missions.log().get(pinned).is_none() && missions.log().get(free).is_some());
        assert!(missions.selection().is_empty());

        let deploy = missions.log().events().find(|event| matches!(event.kind, EventKind::Deploy { .. })).unwrap().id;
        missions.select([deploy]);
        missions.delete_selection();
        assert!(missions.log().is_empty());
    }

    #[test]
    fn a_canceled_move_leaves_the_events_where_they_were() {
        let (mut system, mut missions, pinned, free) = planned();
        let log_before = missions.log().clone();
        missions.select([free]);
        missions.move_selection(TimeDelta::from_seconds(900.0));
        recompile(&mut system, &mut missions);
        missions.cancel_move();
        recompile(&mut system, &mut missions);
        assert_eq!(*missions.log(), log_before);
        assert_eq!(missions.working_log().get(free).unwrap().time, log_before.get(free).unwrap().time);
        assert!(missions.log().get(pinned).is_some());
    }
}
