//! The mission log and the craft tracks compiled from it. `docs/missions.md` is the model.
//!
//! Each craft is also a body in [`SimSystem`], installed from its track, so selection, focus
//! and labels treat it as any other body. The track keeps what a body does not: keyframes,
//! and legs that are evaluable past their end.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};

use bevy::prelude::*;
use em_foundations::time::Instant;
use em_mission::{
    AuthorId, Compiled, CraftId, Event, EventId, Issue, MissionLog, Options, Track, compile, install,
};
use em_sim::propagate;

use crate::sim::SimTime;
use crate::sim::world::SimSystem;

pub(crate) mod demo;
mod selection;

#[derive(Resource)]
pub struct Missions {
    log: MissionLog,
    log_revision: u64,
    compiled: Compiled,
    /// The log `compiled` was made from, the draft and a move in progress included.
    compiled_log: MissionLog,
    /// Log revision and arena generation the tracks were compiled from.
    compiled_from: Option<(u64, u32)>,
    /// Bumped by an edit to the draft alone, which recompiles only the draft's family.
    draft_revision: u64,
    compiled_draft: u64,
    /// A hash of each track, to tell which changed.
    track_prints: BTreeMap<CraftId, u64>,
    issues_print: u64,
    track_revision: u64,
    demo_tried: bool,
    draft: Option<Draft>,
    /// Logged impulses after the draft, worked out again from their goals for the draft as
    /// it is now. They compile in place of the logged ones while the draft is open.
    replanned: Vec<Event>,
    /// The timeline's selected events, by the ids their marks carry.
    selection: BTreeSet<EventId>,
    /// Selected events at the times a move in progress has them, under their logged ids.
    moved: Vec<Event>,
    /// The selected events that did not apply when the move began.
    refused_before_move: BTreeSet<EventId>,
    author: AuthorId,
    /// Counts the changes a player made to the log, for the unsaved-changes prompt.
    authored: u64,
    /// `authored` at the last save or load.
    saved: u64,
    /// The log is the demo and nothing has changed it, so it is not worth saving.
    demo_untouched: bool,
}

/// An event being edited. It compiles with the log but joins it only on commit, so a drag
/// does not leave a removed id in the log for every frame it lasted.
struct Draft {
    event: Event,
    /// The logged event this one takes the place of.
    replaces: Option<EventId>,
}

impl Default for Missions {
    fn default() -> Self {
        Self {
            log: MissionLog::new(),
            log_revision: 0,
            compiled: Compiled { tracks: BTreeMap::new(), issues: Vec::new() },
            compiled_log: MissionLog::new(),
            compiled_from: None,
            draft_revision: 0,
            compiled_draft: 0,
            track_prints: BTreeMap::new(),
            issues_print: 0,
            track_revision: 0,
            demo_tried: false,
            draft: None,
            replanned: Vec::new(),
            selection: BTreeSet::new(),
            moved: Vec::new(),
            refused_before_move: BTreeSet::new(),
            author: AuthorId::new(),
            authored: 0,
            saved: 0,
            demo_untouched: false,
        }
    }
}

impl Missions {
    pub fn log(&self) -> &MissionLog {
        &self.log
    }

    /// Not a player's edit: the unsaved-changes prompt is left alone. The tracks are
    /// recompiled before the next frame draws.
    pub fn replace_log(&mut self, log: MissionLog) {
        self.replanned.clear();
        self.moved.clear();
        self.selection.retain(|id| log.get(*id).is_some());
        self.log_revision += 1;
        self.draft = None;
        self.demo_untouched = false;
        self.log = log;
    }

    /// Put back a log that undo or redo kept. A player's change, so it counts as unsaved.
    /// `demo_untouched` is what [`Self::demo_untouched`] gave when the log was kept.
    pub fn restore_log(&mut self, log: MissionLog, demo_untouched: bool) {
        self.replace_log(log);
        self.authored += 1;
        self.demo_untouched = demo_untouched;
    }

    pub fn demo_untouched(&self) -> bool {
        self.demo_untouched
    }

    /// Changes whenever the log, the draft's existence or a move in progress does. Never repeats, across
    /// [`Self::clear`] included.
    pub fn log_revision(&self) -> u64 {
        self.log_revision
    }

    /// True when the tracks were compiled from this log and this arena.
    fn compiled_whole(&self, system: &em_sim::system::System) -> bool {
        self.compiled_from == Some((self.log_revision, system.generation()))
    }

    /// Changes whenever a player changes the log.
    pub fn authored(&self) -> u64 {
        self.authored
    }

    /// What a save stores: the log with the draft applied. Empty while the log is still
    /// the demo, whose ids are minted on each machine and would double up in a merge.
    pub fn log_to_save(&self) -> MissionLog {
        match (self.draft_changes_log(), self.demo_untouched) {
            (true, _) => self.working_log().into_owned(),
            (false, true) => MissionLog::new(),
            (false, false) => self.log.clone(),
        }
    }

    /// True when finishing the draft would change the log.
    pub fn draft_changes_log(&self) -> bool {
        let Some(draft) = &self.draft else { return false };
        if !draft.event.is_finite() || self.draft_refused_deploy() {
            return false;
        }
        match draft.replaces.and_then(|id| self.log.get(id)) {
            Some(original) => {
                (original.time, &original.kind) != (draft.event.time, &draft.event.kind)
            }
            // A new node nobody pulled would only split the leg it sits on.
            None => !matches!(
                draft.event.kind,
                em_mission::EventKind::Impulse { delta_v, .. } if delta_v == bevy::math::DVec3::ZERO
            ),
        }
    }

    /// True while the draft is a deploy that did not apply at the last compile. Logged, it
    /// would have no track, so no row on the timeline to reach it by, and its craft's other
    /// events would lose theirs.
    pub fn draft_refused_deploy(&self) -> bool {
        self.draft.as_ref().is_some_and(|draft| {
            matches!(draft.event.kind, em_mission::EventKind::Deploy { .. })
                && !self.applied(draft.event.id)
        })
    }

    /// True when `id` is the draft, or the logged event the draft replaces.
    pub fn is_editing(&self, id: EventId) -> bool {
        self.draft.as_ref().is_some_and(|draft| draft.event.id == id || draft.replaces == Some(id))
    }

    /// Replace the log with a saved one. A save with a log of its own does not get the demo.
    pub fn load(&mut self, log: MissionLog) {
        self.demo_tried = !log.is_empty() || log.removed().next().is_some();
        self.replace_log(log);
        self.saved = self.authored;
    }

    /// True when the player changed the log since the last save or load, or is editing a
    /// node that would change it.
    pub fn has_unsaved(&self) -> bool {
        self.authored != self.saved || self.draft_changes_log()
    }

    /// Finish the edit a save included, and count the log as saved. A deploy that does not
    /// apply was not saved and stays open.
    pub fn mark_saved(&mut self) {
        if !self.draft_refused_deploy() {
            self.commit_draft();
        }
        self.saved = self.authored;
    }

    pub fn tracks(&self) -> &BTreeMap<CraftId, Track> {
        &self.compiled.tracks
    }

    pub fn issues(&self) -> &[Issue] {
        &self.compiled.issues
    }

    /// Changes whenever the tracks do. Never repeats, across [`Self::clear`] included.
    pub fn track_revision(&self) -> u64 {
        self.track_revision
    }

    /// A logged event, or the draft.
    pub fn event(&self, id: EventId) -> Option<&Event> {
        self.draft().filter(|draft| draft.id == id).or_else(|| self.log.get(id))
    }

    /// Add an event to the log. An edit in progress is finished first.
    pub fn insert_event(&mut self, craft: CraftId, time: Instant, kind: em_mission::EventKind) -> EventId {
        self.commit_draft();
        let event = Event { id: EventId::new(), author: self.author, craft, time, kind };
        let id = event.id;
        self.log.insert(event);
        self.log_revision += 1;
        self.changed_by_player();
        id
    }

    /// Remove a logged event. When `id` is the draft's, or the event the draft replaces,
    /// the draft goes too.
    ///
    /// Removing what creates a craft also removes every event left with no craft to act
    /// on. They could never apply again, and with no row on the timeline they could not be
    /// reached to delete.
    pub fn delete_event(&mut self, id: EventId) {
        let drafted = |draft: &Draft| draft.event.id == id || draft.replaces == Some(id);
        self.selection.remove(&id);
        if self.draft.as_ref().is_some_and(drafted) {
            self.delete_draft();
        } else if self.log.remove(id) {
            self.log_revision += 1;
            self.changed_by_player();
        }
        for event in self.log.orphaned() {
            self.log.remove(event);
        }
        // The working log, because a deploy being drafted creates its own craft.
        let created = self.working_log().created();
        if self.draft.as_ref().is_some_and(|draft| !created.contains(&draft.event.craft)) {
            self.draft = None;
            self.log_revision += 1;
        }
        let gone: Vec<EventId> = self.selection.iter().copied().filter(|id| self.event(*id).is_none()).collect();
        for id in gone {
            self.selection.remove(&id);
        }
    }

    /// `craft`'s impulse events in time order, the draft included, whether or not they
    /// applied.
    pub fn impulses(&self, craft: CraftId) -> Vec<Event> {
        self.working_log()
            .for_craft(craft)
            .filter(|event| matches!(event.kind, em_mission::EventKind::Impulse { .. }))
            .cloned()
            .collect()
    }

    pub fn applied(&self, event: EventId) -> bool {
        !self.issues().iter().any(|issue| issue.event == event)
    }

    /// Who events made on this machine are attributed to.
    pub fn author(&self) -> AuthorId {
        self.author
    }

    pub fn draft(&self) -> Option<&Event> {
        self.draft.as_ref().map(|draft| &draft.event)
    }

    /// Start editing a new event. Any draft in progress is committed first.
    pub fn draft_new(&mut self, event: Event) {
        self.commit_draft();
        self.draft = Some(Draft { event, replaces: None });
        self.log_revision += 1;
    }

    /// Start editing a logged event. The draft takes a new id, because a changed event is a
    /// removal and a replacement. `false` when `id` is not in the log.
    pub fn draft_existing(&mut self, id: EventId) -> bool {
        if self.draft.as_ref().is_some_and(|draft| draft.event.id == id) {
            return true;
        }
        self.commit_draft();
        let Some(original) = self.log.get(id) else { return false };
        let event = Event { id: EventId::new(), author: self.author, ..original.clone() };
        self.reselect(id, Some(event.id));
        self.draft = Some(Draft { event, replaces: Some(id) });
        self.log_revision += 1;
        true
    }

    /// The draft's craft, and any tied to it, are recompiled before the next frame draws.
    pub fn edit_draft(&mut self) -> Option<&mut Event> {
        let draft = self.draft.as_mut()?;
        self.draft_revision += 1;
        Some(&mut draft.event)
    }

    /// Changes when this craft's track does. `None` for a craft with no track.
    pub fn track_print(&self, craft: CraftId) -> Option<u64> {
        self.track_prints.get(&craft).copied()
    }

    /// The draft joins the log if it changes it. An untouched copy of a logged event, one
    /// with a number that is not finite, or a deploy that does not apply is dropped.
    pub fn commit_draft(&mut self) {
        self.replanned.clear();
        let changes = self.draft_changes_log();
        let Some(draft) = self.draft.take() else { return };
        if changes {
            if let Some(replaced) = draft.replaces {
                self.log.remove(replaced);
            }
            self.log.insert(draft.event);
            self.changed_by_player();
        } else {
            self.reselect(draft.event.id, draft.replaces);
        }
        self.log_revision += 1;
    }

    /// Drop the draft and leave the log as it was.
    pub fn cancel_draft(&mut self) {
        self.replanned.clear();
        if let Some(draft) = self.draft.take() {
            self.reselect(draft.event.id, draft.replaces);
            self.log_revision += 1;
        }
    }

    /// Drop the draft, and remove the logged event it was editing.
    pub fn delete_draft(&mut self) {
        self.replanned.clear();
        let Some(draft) = self.draft.take() else { return };
        self.selection.remove(&draft.event.id);
        if let Some(replaced) = draft.replaces {
            self.log.remove(replaced);
            self.changed_by_player();
        }
        self.log_revision += 1;
    }

    fn changed_by_player(&mut self) {
        self.authored += 1;
        self.demo_untouched = false;
    }

    /// The log with the draft applied: what the tracks are compiled from.
    pub fn working_log(&self) -> std::borrow::Cow<'_, MissionLog> {
        if self.draft.is_none() && self.moved.is_empty() {
            return std::borrow::Cow::Borrowed(&self.log);
        }
        let mut log = self.log.clone();
        if let Some(draft) = &self.draft {
            if let Some(replaced) = draft.replaces {
                log.remove(replaced);
            }
            log.insert(draft.event.clone());
        }
        for event in self.moved.iter().chain(&self.replanned) {
            if log.get(event.id).is_some() {
                log.overwrite(event.clone());
            }
        }
        std::borrow::Cow::Owned(log)
    }

    /// Work out again the impulses with goals that a change to the log comes before, on
    /// the craft the change can reach. `fresh` does every impulse of every craft. With a
    /// draft open or a move in progress the results stay out of the log until it is
    /// finished: a drag would otherwise replace them every frame.
    fn replan(&mut self, system: &em_sim::system::System, fresh: bool) {
        self.replanned.clear();
        let mut working = self.working_log().into_owned();
        let options = Options::default();
        let mut rewritten: Vec<Event> = Vec::new();
        if fresh {
            for craft in working.created() {
                rewritten.extend(em_mission::replan::replan(system, &mut working, &options, craft));
            }
        } else if let Some((_, affected)) = changed_since(&self.compiled_log, &working) {
            for craft in &affected {
                // Measured again, because a rewrite can land earlier than the change did.
                let Some((from, _)) = changed_since(&self.compiled_log, &working) else { break };
                let previous = Some((&self.compiled, from));
                rewritten.extend(em_mission::replan::replan_after(system, &mut working, &options, *craft, previous));
            }
            // A craft whose goal names a changed craft is tied to it by no event. It is
            // planned against that craft's body, which still has the track from before.
            let names: BTreeSet<String> = affected.iter().map(|craft| install::body_name(*craft)).collect();
            let aims_at_changed = |event: &Event| match &event.kind {
                em_mission::EventKind::Impulse { goal: Some(goal), .. } => match goal {
                    em_mission::Goal::Transfer { target, .. }
                    | em_mission::Goal::MatchVelocity { target }
                    | em_mission::Goal::MatchPlane { target } => names.contains(target),
                    _ => false,
                },
                _ => false,
            };
            let chasers: BTreeSet<CraftId> = working
                .events()
                .filter(|event| !affected.contains(&event.craft) && aims_at_changed(event))
                .map(|event| event.craft)
                .collect();
            for craft in chasers {
                rewritten.extend(em_mission::replan::replan(system, &mut working, &options, craft));
            }
        }
        if rewritten.is_empty() {
            return;
        }
        match &mut self.draft {
            Some(draft) => {
                for event in rewritten {
                    if event.id == draft.event.id {
                        draft.event = event;
                    } else {
                        self.replanned.push(event);
                    }
                }
            }
            None if !self.moved.is_empty() => self.replanned = rewritten,
            None => {
                for event in rewritten {
                    let id = EventId::new();
                    self.log.remove(event.id);
                    self.reselect(event.id, Some(id));
                    self.log.insert(Event { id, ..event });
                }
                self.log_revision += 1;
            }
        }
    }

    pub fn clear(&mut self) {
        *self = Self {
            track_revision: self.track_revision + 1,
            log_revision: self.log_revision + 1,
            author: self.author,
            authored: self.authored,
            saved: self.authored,
            ..Default::default()
        };
    }
}

/// A keyframe the pointer is on in the timeline, for the 3D view to pick out.
#[derive(Clone, Copy, PartialEq)]
pub struct HoveredKeyframe {
    pub craft: CraftId,
    pub time: Instant,
    pub name: &'static str,
    /// The authored event behind it. `None` for what the rules produced: a sphere
    /// crossing, an impact, a burn's end.
    pub event: Option<EventId>,
}

/// The keyframe last clicked on the timeline.
#[derive(Resource, Default)]
pub struct SelectedKeyframe(pub Option<HoveredKeyframe>);

/// A menu open at an instant of a craft's track.
pub struct TrackMenuAt {
    /// Window pixels.
    pub screen: Vec2,
    pub craft: CraftId,
    pub time: Instant,
    /// The authored events the menu is about: every one under the pointer, since marks
    /// close together draw as one. Empty offers events to add at `time`.
    pub events: Vec<EventId>,
    /// Frames left in which a press outside does not close it: the press that opened it
    /// can reach egui a frame late.
    pub fresh: u8,
}

#[derive(Resource, Default)]
pub struct TrackMenu(pub Option<TrackMenuAt>);

impl TrackMenu {
    pub fn open(&mut self, screen: Vec2, craft: CraftId, time: Instant, events: Vec<EventId>) {
        self.0 = Some(TrackMenuAt { screen, craft, time, events, fresh: 2 });
    }
}

#[derive(Resource, Default)]
pub struct TrackHover(pub Option<HoveredKeyframe>);

pub fn load_demo_missions(
    system: Res<SimSystem>,
    sim_time: Res<SimTime>,
    mut missions: ResMut<Missions>,
) {
    if missions.demo_tried || system.0.is_empty() {
        return;
    }
    missions.demo_tried = true;
    if let Some(log) = demo::log(&system.0, sim_time.time) {
        missions.replace_log(log);
        missions.demo_untouched = true;
    }
}

/// On a body entity that is a craft: it has events and a row on the timeline.
#[derive(Component, Clone, Copy, PartialEq, Eq, Debug)]
pub struct Mission(pub CraftId);

pub fn mark_craft_entities(
    mut commands: Commands,
    missions: Res<Missions>,
    tracked: Res<crate::sim::world::BodyEntities>,
    marked: Query<(Entity, &Mission)>,
    mut seen: Local<Option<u64>>,
) {
    if *seen == Some(missions.track_revision) && !tracked.is_changed() {
        return;
    }
    *seen = Some(missions.track_revision);
    for (entity, _) in &marked {
        commands.entity(entity).try_remove::<Mission>();
    }
    for craft in missions.tracks().keys() {
        if let Some(&entity) = tracked.map.get(&install::body_id(*craft)) {
            commands.entity(entity).try_insert(Mission(*craft));
        }
    }
}

/// The track the Maneuver window's Draft would give its craft, with the later impulses
/// worked out again. The Draft is in no log, so no other track or body follows it.
#[derive(Resource, Default)]
pub struct DraftPreview(pub Option<DraftTrack>);

pub struct DraftTrack {
    pub track: Track,
    /// The Draft's time. The track before it is the craft's own.
    pub from: Instant,
    /// Changes when the track does.
    pub print: u64,
}

pub fn recompile_missions(mut system: ResMut<SimSystem>, mut missions: ResMut<Missions>) {
    // Checked first, so that `SimSystem` is not marked changed on a frame with nothing to do.
    if missions.compiled_whole(&system.0) && missions.compiled_draft == missions.draft_revision {
        return;
    }
    recompile(&mut system.0, &mut missions);
}

/// The earliest time at which `new` differs from `old`, and the craft whose tracks that
/// can change: the families, in either log, of every craft with an event that differs.
/// `None` when the logs hold the same events.
fn changed_since(old: &MissionLog, new: &MissionLog) -> Option<(Instant, BTreeSet<CraftId>)> {
    let differing = |from: &MissionLog, to: &MissionLog| {
        from.events().filter(|event| to.get(event.id) != Some(*event)).map(|event| (event.time, event.craft)).collect()
    };
    let mut events: Vec<(Instant, CraftId)> = differing(old, new);
    events.extend::<Vec<_>>(differing(new, old));
    let from = events.iter().map(|(time, _)| *time).min()?;
    let mut affected = BTreeSet::new();
    for (_, craft) in &events {
        affected.extend(old.family(*craft));
    }
    for craft in affected.clone() {
        affected.extend(new.family(craft));
    }
    Some((from, affected))
}

pub fn recompile(system: &mut em_sim::system::System, missions: &mut Missions) {
    let whole = !missions.compiled_whole(system);
    if !whole && missions.compiled_draft == missions.draft_revision {
        return;
    }
    // Tracks from other bodies, or none yet, are nothing to carry on from.
    let fresh = missions.compiled_from.is_none_or(|(_, generation)| generation != system.generation());
    missions.replan(system, fresh);
    let from = (missions.log_revision, system.generation());
    missions.compiled_from = Some(from);
    missions.compiled_draft = missions.draft_revision;

    let working = missions.working_log().into_owned();
    let options = Options::default();
    let recompiled: Vec<CraftId> = match (fresh, changed_since(&missions.compiled_log, &working)) {
        (true, _) => {
            missions.compiled = compile(&*system, &working, &options);
            missions.track_prints.retain(|craft, _| missions.compiled.tracks.contains_key(craft));
            missions.compiled.tracks.keys().copied().collect()
        }
        // Only the craft a changed event can reach, and only from the first such event on.
        (false, Some((from, affected))) => {
            let part = em_mission::compile_after(&*system, &working, &options, &affected, &missions.compiled, from);
            let before = &missions.compiled_log;
            let compiled = &mut missions.compiled;
            compiled.tracks.retain(|craft, _| !affected.contains(craft));
            compiled.issues.retain(|issue| {
                let event = working.get(issue.event).or(before.get(issue.event));
                event.is_some_and(|event| !affected.contains(&event.craft))
            });
            compiled.tracks.extend(part.tracks);
            compiled.issues.extend(part.issues);
            // The order a whole compile gives, so the same issues hash the same.
            let order: BTreeMap<EventId, usize> =
                working.in_order().into_iter().enumerate().map(|(at, event)| (event.id, at)).collect();
            compiled.issues.sort_by_key(|issue| order.get(&issue.event).copied());
            affected.into_iter().collect()
        }
        (false, None) => Vec::new(),
    };
    missions.compiled_log = working;

    let mut changed = std::collections::BTreeSet::new();
    for craft in recompiled {
        let print = missions.compiled.tracks.get(&craft).map(track_print);
        let before = match print {
            Some(print) => missions.track_prints.insert(craft, print),
            None => missions.track_prints.remove(&craft),
        };
        if before != print {
            changed.insert(craft);
        }
    }
    let issues_print = issues_print(&missions.compiled.issues);
    let first = missions.track_revision == 0;
    let same = changed.is_empty() && issues_print == missions.issues_print && !first;
    // A loaded universe replaces the arena, and the craft with it.
    let arena_replaced = missions.compiled.tracks.values().any(|track| !track.legs.is_empty())
        && !system.indices().any(|i| install::is_craft(&*system, i));
    if same && !arena_replaced {
        return;
    }
    if issues_print != missions.issues_print || first {
        for issue in &missions.compiled.issues {
            warn!("mission event {:?} did not apply: {:?}", issue.event, issue.reason);
        }
    }
    missions.issues_print = issues_print;

    // The generation also moves on edits that change no track, every frame while the body
    // editor is open or a chain is being solved, so tracks that did not change are left.
    install::sync_changed(&mut *system, &missions.compiled.tracks, |craft| {
        arena_replaced || changed.contains(&craft)
    });
    // Places the new bodies this frame, and brings the derived columns in line with them.
    let time = system.time();
    propagate::evaluate_at(&mut *system, time);
    // Installing moved the generation; without this the next frame would compile again.
    missions.compiled_from = Some((missions.log_revision, system.generation()));
    if !same {
        missions.track_revision += 1;
    }
}

/// Covers everything a view draws from one track.
pub(crate) fn track_print(track: &Track) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let state = |hasher: &mut std::collections::hash_map::DefaultHasher, leg: &em_mission::Leg, time| {
        if let Some((position, velocity)) = leg.local_state_at(time) {
            for value in position.to_array().into_iter().chain(velocity.to_array()) {
                value.to_bits().hash(hasher);
            }
        }
    };
    track.name.hash(&mut hasher);
    track.end.hash(&mut hasher);
    for leg in &track.legs {
        (leg.start, leg.end, leg.primary).hash(&mut hasher);
        leg.mass_kg.to_bits().hash(&mut hasher);
        state(&mut hasher, leg, leg.start);
        if let Some(end) = leg.end {
            state(&mut hasher, leg, end);
        }
    }
    for keyframe in &track.keyframes {
        (keyframe.time, keyframe.event).hash(&mut hasher);
        format!("{:?}", keyframe.kind).hash(&mut hasher);
    }
    hasher.finish()
}

fn issues_print(issues: &[Issue]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for issue in issues {
        issue.event.hash(&mut hasher);
        format!("{:?}", issue.reason).hash(&mut hasher);
    }
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use bevy::math::DVec3;
    use em_mission::{BurnFrame, EventKind};

    use super::*;

    fn impulse(missions: &Missions, speed: f64) -> Event {
        Event {
            id: EventId::new(),
            author: missions.author(),
            craft: CraftId::from_u128(1),
            time: Instant::J2000,
            kind: EventKind::Impulse {
                delta_v: DVec3::X * speed,
                frame: BurnFrame::Orbital,
                exhaust_velocity_m_s: None,
                flown: em_mission::Flown::Instant,
                goal: None,
            name: None,
            },
        }
    }

    /// An edit is a removal and a replacement, but looking at an event must not be one.
    #[test]
    fn a_draft_joins_the_log_on_commit_and_replaces_only_when_changed() {
        let mut missions = Missions::default();
        let first = impulse(&missions, 10.0);
        missions.draft_new(first.clone());
        assert!(missions.log().is_empty());
        assert_eq!(missions.working_log().len(), 1);
        missions.commit_draft();
        assert_eq!(missions.log().get(first.id), Some(&first));

        assert!(missions.draft_existing(first.id));
        assert_ne!(missions.draft().unwrap().id, first.id);
        assert_eq!(missions.working_log().len(), 1);
        missions.commit_draft();
        assert!(missions.log().get(first.id).is_some());

        assert!(missions.draft_existing(first.id));
        let edited = missions.draft().unwrap().id;
        missions.edit_draft().unwrap().time = Instant::from_seconds_since_j2000(60.0);
        missions.commit_draft();
        assert!(missions.log().get(first.id).is_none());
        assert_eq!(missions.log().get(edited).unwrap().time, Instant::from_seconds_since_j2000(60.0));

        assert!(missions.draft_existing(edited));
        missions.delete_draft();
        assert!(missions.log().is_empty() && missions.draft().is_none());
    }

    /// The demo's tug releases a probe. A change to an unrelated craft reaches neither, and
    /// deleting the release reaches both: the probe is in the tug's family in the old log.
    #[test]
    fn a_change_reaches_the_families_of_both_logs() {
        use em_sim::presets::soi_test;
        use em_sim::system::System;

        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        propagate::evaluate_at(&mut system, Instant::J2000);
        let old = demo::log(&system, Instant::J2000).expect("Earth and Luna are present");
        assert!(changed_since(&old, &old).is_none());
        let named = |name: &str| {
            let deploy = old.events().find(|event| matches!(&event.kind, EventKind::Deploy { name: n, .. } if n == name));
            deploy.unwrap().craft
        };
        let (tug, xenon) = (named("Tug"), named("Xenon"));
        let release = old.events().find(|event| matches!(event.kind, EventKind::Separate { .. })).unwrap().clone();
        let EventKind::Separate { child: probe, .. } = release.kind else { panic!() };

        let mut new = old.clone();
        let spiral = old.events().find(|event| event.craft == xenon && matches!(event.kind, EventKind::Impulse { .. })).unwrap();
        new.remove(spiral.id);
        assert_eq!(changed_since(&old, &new), Some((spiral.time, BTreeSet::from([xenon]))));

        let mut new = old.clone();
        new.remove(release.id);
        assert_eq!(changed_since(&old, &new), Some((release.time, BTreeSet::from([tug, probe]))));

        let mut new = old.clone();
        let deploy = old.events().find(|event| event.craft == tug && matches!(event.kind, EventKind::Deploy { .. })).unwrap();
        new.remove(deploy.id);
        assert_eq!(changed_since(&old, &new), Some((deploy.time, BTreeSet::from([tug, probe]))));
    }

    /// After edits, moves and a delete, the tracks kept up to date from each change are the
    /// tracks a compile of the final log gives.
    #[test]
    fn tracks_kept_up_through_edits_match_a_compile_of_the_log() {
        use em_foundations::time::TimeDelta;
        use em_sim::presets::soi_test;
        use em_sim::system::System;

        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        propagate::evaluate_at(&mut system, Instant::J2000);
        let mut missions = Missions::default();
        missions.replace_log(demo::log(&system, Instant::J2000).expect("Earth and Luna are present"));
        recompile(&mut system, &mut missions);
        let impulse_of = |missions: &Missions, name: &str, nth: usize| {
            let craft = missions.tracks().values().find(|track| track.name == name).unwrap().craft;
            missions.impulses(craft)[nth].id
        };

        // Pull the lunar departure, then move the capture, then delete the spiral.
        let depart = impulse_of(&missions, "Selene", 0);
        missions.draft_existing(depart);
        for extra in [1.0, 2.0, 3.0] {
            let Some(Event { kind: EventKind::Impulse { delta_v, .. }, .. }) = missions.edit_draft() else { panic!() };
            *delta_v += DVec3::X * extra;
            recompile(&mut system, &mut missions);
        }
        missions.commit_draft();
        recompile(&mut system, &mut missions);
        let capture = impulse_of(&missions, "Selene", 1);
        missions.select([capture]);
        for seconds in [60.0, 600.0] {
            missions.move_selection(TimeDelta::from_seconds(seconds));
            recompile(&mut system, &mut missions);
        }
        missions.finish_move();
        recompile(&mut system, &mut missions);
        missions.select([impulse_of(&missions, "Xenon", 0)]);
        missions.delete_selection();
        recompile(&mut system, &mut missions);

        let mut fresh_system = System::from_contents(&soi_test()).expect("the test system builds");
        propagate::evaluate_at(&mut fresh_system, Instant::J2000);
        let wanted = compile(&fresh_system, missions.log(), &Options::default());
        assert_eq!(missions.issues(), &wanted.issues[..]);
        assert_eq!(missions.tracks().keys().collect::<Vec<_>>(), wanted.tracks.keys().collect::<Vec<_>>());
        for (craft, wanted) in &wanted.tracks {
            let got = &missions.tracks()[craft];
            let marks = |track: &Track| track.keyframes.iter().map(|k| (k.kind, k.event)).collect::<Vec<_>>();
            assert_eq!(marks(got), marks(wanted), "{}", wanted.name);
            assert_eq!(got.legs.len(), wanted.legs.len());
            for (a, b) in got.keyframes.iter().zip(&wanted.keyframes) {
                assert!((a.time - b.time).to_seconds().abs() < 1e-3, "{}: {:?} and {:?}", wanted.name, a.time, b.time);
            }
            let at = wanted.legs.last().unwrap().start + TimeDelta::from_seconds(100.0);
            let (p, q) = (got.local_state_at(at).unwrap().0, wanted.local_state_at(at).unwrap().0);
            assert!((p - q).length() < 1.0, "{}: {} m apart", wanted.name, (p - q).length());
        }
    }

    /// A dragged node edits the draft every frame. Only its craft may be recompiled and
    /// rebaked, and the result must match a compile of the whole log.
    #[test]
    fn a_draft_edit_changes_only_its_own_crafts_track() {
        use bevy::ecs::system::RunSystemOnce;
        use em_sim::presets::soi_test;
        use em_sim::system::System;

        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        propagate::evaluate_at(&mut system, Instant::J2000);
        let mut missions = Missions::default();
        missions.replace_log(demo::log(&system, Instant::J2000).expect("Earth and Luna are present"));
        let mut world = World::new();
        world.insert_resource(SimSystem(system));
        world.insert_resource(missions);
        world.run_system_once(recompile_missions).unwrap();

        let (craft, start, prints) = {
            let missions = world.resource::<Missions>();
            let track = missions.tracks().values().find(|track| track.name == "Selene").unwrap();
            let prints: BTreeMap<CraftId, u64> =
                missions.tracks().keys().map(|c| (*c, missions.track_print(*c).unwrap())).collect();
            (track.craft, track.start().unwrap(), prints)
        };
        let mut missions = world.resource_mut::<Missions>();
        let node = Event {
            craft,
            time: start + em_foundations::time::TimeDelta::from_seconds(120.0),
            ..impulse(&missions, 0.0)
        };
        missions.draft_new(node);
        world.run_system_once(recompile_missions).unwrap();
        let revision = world.resource::<Missions>().track_revision();

        let mut missions = world.resource_mut::<Missions>();
        let Some(Event { kind: EventKind::Impulse { delta_v, .. }, .. }) = missions.edit_draft() else {
            panic!("the draft is an impulse");
        };
        *delta_v = DVec3::X * 25.0;
        world.run_system_once(recompile_missions).unwrap();

        let missions = world.resource::<Missions>();
        assert_eq!(missions.track_revision(), revision + 1);
        for (other, print) in &prints {
            assert_eq!(missions.track_print(*other) == Some(*print), *other != craft);
        }
        let whole = compile(&world.resource::<SimSystem>().0, &missions.working_log(), &Options::default());
        assert_eq!(missions.issues(), whole.issues);
        for (craft, track) in missions.tracks() {
            assert_eq!(track.keyframes, whole.tracks[craft].keyframes);
        }
    }

    /// The prompt must not fire for an edit that changes nothing, and the demo must stay
    /// out of a save until the player changes the log.
    #[test]
    fn only_a_real_change_is_unsaved_and_the_untouched_demo_is_not_saved() {
        let mut missions = Missions::default();
        let logged = impulse(&missions, 10.0);
        let mut demo = MissionLog::new();
        demo.insert(logged.clone());
        missions.replace_log(demo);
        missions.demo_untouched = true;
        assert!(missions.log_to_save().is_empty() && !missions.has_unsaved());

        // A node nobody pulled, and a look at a logged event.
        missions.draft_new(impulse(&missions, 0.0));
        assert!(!missions.has_unsaved());
        missions.commit_draft();
        missions.draft_existing(logged.id);
        missions.commit_draft();
        missions.draft_new(impulse(&missions, 0.0));
        missions.delete_draft();
        assert!(!missions.has_unsaved() && missions.log_to_save().is_empty());

        // A typed infinity is dropped, not logged.
        missions.draft_new(impulse(&missions, f64::INFINITY));
        missions.commit_draft();
        assert_eq!(missions.log().len(), 1);

        missions.draft_new(impulse(&missions, 5.0));
        assert!(missions.has_unsaved());
        assert_eq!(missions.log_to_save().len(), 2);
        missions.mark_saved();
        assert!(!missions.has_unsaved() && missions.draft().is_none());
        assert_eq!(missions.log_to_save(), *missions.log());
        assert_eq!(missions.log().len(), 2);
    }

    /// Deleting a craft's deploy takes its other events and an open edit with it, so
    /// nothing unreachable is left in the log.
    #[test]
    fn deleting_what_creates_a_craft_removes_its_events_and_its_draft() {
        let mut missions = Missions::default();
        let craft = CraftId::from_u128(1);
        let deploy = missions.insert_event(craft, Instant::J2000, EventKind::Deploy {
            name: "Ship".into(),
            mass_kg: 1_000.0,
            propulsion: None,
            primary: "Earth".into(),
            orbit: em_mission::OrbitElements::circular(7.0e6, 0.0),
        });
        let first = impulse(&missions, 10.0);
        missions.draft_new(first.clone());
        missions.commit_draft();
        missions.draft_existing(first.id);
        missions.edit_draft().unwrap().time = Instant::from_seconds_since_j2000(60.0);

        missions.delete_event(deploy);
        assert!(missions.draft().is_none());
        assert!(missions.log().is_empty());
        missions.commit_draft();
        assert!(missions.log().is_empty());
    }

    /// A logged impulse circularizes at the apoapsis an earlier one raises. While the
    /// earlier one is being edited the later one follows in the tracks and the log keeps
    /// it as it was; when the edit is finished the log takes the new one, once.
    #[test]
    fn a_later_impulse_follows_an_edit_and_joins_the_log_when_it_ends() {
        use em_mission::replan::{self, Base};
        use em_mission::{BurnPlace, Goal};

        let mut system = em_sim::system::System::from_contents(&em_sim::presets::soi_test()).unwrap();
        let mut missions = Missions::default();
        let craft = CraftId::new();
        missions.insert_event(craft, Instant::J2000, em_mission::EventKind::Deploy {
            name: "Ship".into(),
            mass_kg: 1000.0,
            propulsion: None,
            primary: "Earth".into(),
            orbit: em_mission::OrbitElements::circular(7.0e6, 0.0),
        });
        let impulse = |delta_v: DVec3, goal| em_mission::EventKind::Impulse {
            delta_v,
            frame: em_mission::BurnFrame::Orbital,
            exhaust_velocity_m_s: None,
            flown: em_mission::Flown::Instant,
            goal,
            name: None,
        };
        let at = Instant::from_seconds_since_j2000(10.0);
        let raise = missions.insert_event(craft, at, impulse(DVec3::X * 300.0, None));
        recompile(&mut system, &mut missions);
        let goal = Goal::Circularize { at: BurnPlace::Apoapsis };
        let first = {
            let base = Base { track: &missions.tracks()[&craft], from: at, at_time: at };
            replan::impulse(&system, &base, &goal, None).unwrap()
        };
        let circle = missions.insert_event(craft, first.time, impulse(first.delta_v, Some(goal)));
        recompile(&mut system, &mut missions);
        assert!(missions.log().get(circle).is_some(), "planning it again changed nothing");

        assert!(missions.draft_existing(raise));
        if let Some(Event { kind: em_mission::EventKind::Impulse { delta_v, .. }, .. }) = missions.edit_draft() {
            *delta_v = DVec3::X * 600.0;
        }
        recompile(&mut system, &mut missions);
        let later = missions.impulses(craft).into_iter().find(|event| event.id == circle).unwrap();
        assert!(later.time > first.time);
        assert_eq!(missions.log().get(circle).unwrap().time, first.time);

        missions.commit_draft();
        recompile(&mut system, &mut missions);
        assert!(missions.log().get(circle).is_none());
        let logged: Vec<Event> = missions.impulses(craft);
        assert_eq!(logged.len(), 2);
        assert!((logged[1].time - later.time).to_seconds().abs() < 1e-6);
        let revision = missions.log_revision();
        recompile(&mut system, &mut missions);
        assert_eq!(missions.log_revision(), revision);
    }
}
