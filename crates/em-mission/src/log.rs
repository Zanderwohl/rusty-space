//! The set of events, and how two copies of it combine.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::event::{Event, EventKind};
use crate::id::{CraftId, EventId};

/// Every event anyone has added, and the ids of those since removed.
///
/// Both halves only grow, so [`merge`](Self::merge) is a union and gives the same log
/// whatever order copies arrive in. A removed id stays removed: to change an event, remove
/// it and insert a replacement under a new id. Two different events under one id cannot be
/// told apart by any rule every copy would agree on, so the id is removed.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct MissionLog {
    events: BTreeMap<EventId, Event>,
    removed: BTreeSet<EventId>,
}

impl MissionLog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add an event. `false` if its id is already present or was removed. A different
    /// event already under that id removes the id.
    pub fn insert(&mut self, event: Event) -> bool {
        if self.removed.contains(&event.id) {
            return false;
        }
        if let Some(existing) = self.events.get(&event.id) {
            if *existing != event {
                self.remove(event.id);
            }
            return false;
        }
        self.events.insert(event.id, event);
        true
    }

    /// Put `event` in place of the one under its id. For a working copy that is compiled
    /// and dropped: copies of a log that disagree about an id cannot merge.
    pub fn overwrite(&mut self, event: Event) {
        if !self.removed.contains(&event.id) {
            self.events.insert(event.id, event);
        }
    }

    /// Remove an event for good. Recorded even if the event has not arrived yet.
    pub fn remove(&mut self, id: EventId) -> bool {
        self.removed.insert(id);
        self.events.remove(&id).is_some()
    }

    pub fn merge(&mut self, other: &MissionLog) {
        self.removed.extend(other.removed.iter().copied());
        for event in other.events.values() {
            self.insert(event.clone());
        }
        let removed = &self.removed;
        self.events.retain(|id, _| !removed.contains(id));
    }

    pub fn get(&self, id: EventId) -> Option<&Event> {
        self.events.get(&id)
    }

    /// In id order.
    pub fn events(&self) -> impl Iterator<Item = &Event> {
        self.events.values()
    }

    pub fn removed(&self) -> impl Iterator<Item = EventId> {
        self.removed.iter().copied()
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Events in the order they apply: by simulation time, then by kind, then by id, so
    /// every copy of the log breaks ties the same way. See [`EventKind::rank`].
    pub fn in_order(&self) -> Vec<&Event> {
        let mut events: Vec<&Event> = self.events.values().collect();
        events.sort_by(|a, b| {
            a.time.cmp(&b.time).then(a.kind.rank().cmp(&b.kind.rank())).then(a.id.cmp(&b.id))
        });
        events
    }

    /// `craft` and every craft tied to it by a separation or a docking, directly or through
    /// others. No event of a craft outside the family can change a track inside it.
    pub fn family(&self, craft: CraftId) -> BTreeSet<CraftId> {
        let ties: Vec<(CraftId, CraftId)> = self
            .events
            .values()
            .filter_map(|event| match &event.kind {
                EventKind::Separate { child, .. } => Some((event.craft, *child)),
                EventKind::Dock { target } => Some((event.craft, *target)),
                _ => None,
            })
            .collect();
        let mut family = BTreeSet::from([craft]);
        loop {
            let before = family.len();
            for (a, b) in &ties {
                if family.contains(a) || family.contains(b) {
                    family.extend([*a, *b]);
                }
            }
            if family.len() == before {
                return family;
            }
        }
    }

    /// Craft with something to create them: a deploy, or a separation from a craft that is
    /// itself created.
    pub fn created(&self) -> BTreeSet<CraftId> {
        let mut created: BTreeSet<CraftId> = self
            .events
            .values()
            .filter(|event| matches!(event.kind, EventKind::Deploy { .. }))
            .map(|event| event.craft)
            .collect();
        loop {
            let before = created.len();
            for event in self.events.values() {
                if let EventKind::Separate { child, .. } = &event.kind
                    && created.contains(&event.craft)
                {
                    created.insert(*child);
                }
            }
            if created.len() == before {
                return created;
            }
        }
    }

    /// Events of craft that nothing creates. They can never apply.
    pub fn orphaned(&self) -> Vec<EventId> {
        let created = self.created();
        self.events.values().filter(|event| !created.contains(&event.craft)).map(|event| event.id).collect()
    }

    pub fn for_craft(&self, craft: CraftId) -> impl Iterator<Item = &Event> {
        self.in_order().into_iter().filter(move |event| event.craft == craft)
    }
}
