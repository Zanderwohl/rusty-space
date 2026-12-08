//! The mission log and the craft tracks compiled from it. `docs/missions.md` is the model.
//!
//! Each craft is also a body in [`SimSystem`], installed from its track, so selection, focus
//! and labels treat it as any other body. The track keeps what a body does not: keyframes,
//! and legs that are evaluable past their end.

use std::collections::BTreeMap;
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

#[derive(Resource)]
pub struct Missions {
    log: MissionLog,
    log_revision: u64,
    compiled: Compiled,
    /// Log revision and arena generation the tracks were compiled from.
    compiled_from: Option<(u64, u32)>,
    fingerprint: u64,
    track_revision: u64,
    demo_tried: bool,
    draft: Option<Draft>,
    author: AuthorId,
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
            compiled_from: None,
            fingerprint: 0,
            track_revision: 0,
            demo_tried: false,
            draft: None,
            author: AuthorId::new(),
        }
    }
}

impl Missions {
    pub fn log(&self) -> &MissionLog {
        &self.log
    }

    /// The tracks are recompiled before the next frame draws.
    pub fn edit(&mut self) -> &mut MissionLog {
        self.log_revision += 1;
        &mut self.log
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

    /// The impulse event behind `craft`'s keyframe at `time`, if there is one.
    pub fn impulse_at(&self, craft: CraftId, time: Instant) -> Option<EventId> {
        self.tracks().get(&craft)?.keyframes.iter().find_map(|keyframe| {
            (keyframe.time == time && keyframe.kind == em_mission::KeyframeKind::Impulse)
                .then(|| keyframe.event.map(EventId::from_u128))
                .flatten()
        })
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
        let event = Event { id: EventId::new(), ..original.clone() };
        self.draft = Some(Draft { event, replaces: Some(id) });
        self.log_revision += 1;
        true
    }

    /// The tracks are recompiled before the next frame draws.
    pub fn edit_draft(&mut self) -> Option<&mut Event> {
        self.log_revision += 1;
        self.draft.as_mut().map(|draft| &mut draft.event)
    }

    pub fn commit_draft(&mut self) {
        let Some(draft) = self.draft.take() else { return };
        // An untouched copy of a logged event changes nothing worth a removal.
        let unchanged = draft.replaces.and_then(|id| self.log.get(id)).is_some_and(|original| {
            (original.time, &original.kind) == (draft.event.time, &draft.event.kind)
        });
        if !unchanged {
            if let Some(replaced) = draft.replaces {
                self.log.remove(replaced);
            }
            self.log.insert(draft.event);
        }
        self.log_revision += 1;
    }

    /// Drop the draft, and remove the logged event it was editing.
    pub fn delete_draft(&mut self) {
        let Some(draft) = self.draft.take() else { return };
        if let Some(replaced) = draft.replaces {
            self.log.remove(replaced);
        }
        self.log_revision += 1;
    }

    /// The log with the draft applied: what the tracks are compiled from.
    fn working_log(&self) -> std::borrow::Cow<'_, MissionLog> {
        let Some(draft) = &self.draft else { return std::borrow::Cow::Borrowed(&self.log) };
        let mut log = self.log.clone();
        if let Some(replaced) = draft.replaces {
            log.remove(replaced);
        }
        log.insert(draft.event.clone());
        std::borrow::Cow::Owned(log)
    }

    pub fn clear(&mut self) {
        *self = Self { track_revision: self.track_revision + 1, ..Default::default() };
    }
}

#[derive(Resource)]
pub struct MissionView {
    pub show_would_be: bool,
}

/// A keyframe the pointer is on in the timeline, for the 3D view to pick out.
#[derive(Clone, Copy, PartialEq)]
pub struct HoveredKeyframe {
    pub craft: CraftId,
    pub time: Instant,
    pub name: &'static str,
}

#[derive(Resource, Default)]
pub struct TrackHover(pub Option<HoveredKeyframe>);

impl Default for MissionView {
    fn default() -> Self {
        Self { show_would_be: true }
    }
}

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
        *missions.edit() = log;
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

pub fn recompile_missions(mut system: ResMut<SimSystem>, mut missions: ResMut<Missions>) {
    let from = (missions.log_revision, system.0.generation());
    if missions.compiled_from == Some(from) {
        return;
    }
    let compiled = compile(&system.0, &missions.working_log(), &Options::default());
    missions.compiled_from = Some(from);

    // The generation also moves on edits that change no track, every frame while the body
    // editor is open or a chain is being solved.
    let fingerprint = fingerprint(&compiled);
    let same_tracks = fingerprint == missions.fingerprint && missions.track_revision > 0;
    // A loaded universe replaces the arena, and the craft with it.
    let arena_replaced = compiled.tracks.values().any(|track| !track.legs.is_empty())
        && !system.0.indices().any(|i| install::is_craft(&system.0, i));
    if same_tracks && !arena_replaced {
        return;
    }

    install::sync(&mut system.0, &compiled.tracks);
    // Places the new bodies this frame, and brings the derived columns in line with them.
    let time = system.0.time();
    propagate::evaluate_at(&mut system.0, time);
    // Installing moved the generation; without this the next frame would compile again.
    missions.compiled_from = Some((missions.log_revision, system.0.generation()));
    for issue in &compiled.issues {
        warn!("mission event {:?} did not apply: {:?}", issue.event, issue.reason);
    }
    missions.compiled = compiled;
    missions.fingerprint = fingerprint;
    if !same_tracks {
        missions.track_revision += 1;
    }
}

/// Covers everything a view draws from.
fn fingerprint(compiled: &Compiled) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let state = |hasher: &mut std::collections::hash_map::DefaultHasher, leg: &em_mission::Leg, time| {
        if let Some((position, velocity)) = leg.local_state_at(time) {
            for value in position.to_array().into_iter().chain(velocity.to_array()) {
                value.to_bits().hash(hasher);
            }
        }
    };
    for (craft, track) in &compiled.tracks {
        craft.hash(&mut hasher);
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
    }
    for issue in &compiled.issues {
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
}
