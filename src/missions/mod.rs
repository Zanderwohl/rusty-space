//! The mission log and the craft tracks compiled from it. `docs/missions.md` is the model.
//!
//! Craft are not bodies: they live outside [`SimSystem`], so nothing here carries a
//! `BodyRef`. A view reads a craft's state from its track at the clock's instant.

use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};

use bevy::prelude::*;
use em_mission::{Compiled, CraftId, Issue, MissionLog, Options, Track, compile};

use crate::sim::SimTime;
use crate::sim::world::SimSystem;

mod demo;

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
        }
    }
}

impl Missions {
    pub fn log(&self) -> &MissionLog {
        &self.log
    }

    /// The log, for editing. The tracks are recompiled before the next frame draws.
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

    /// Changes whenever the tracks do, so a view can tell when to rebuild from them. Never
    /// repeats, across [`Self::clear`] included.
    pub fn track_revision(&self) -> u64 {
        self.track_revision
    }

    /// Forget the log and its tracks, for leaving a universe.
    pub fn clear(&mut self) {
        *self = Self { track_revision: self.track_revision + 1, ..Default::default() };
    }
}

#[derive(Resource)]
pub struct MissionView {
    /// Draw where each craft would have gone had the event ending a leg not happened.
    pub show_would_be: bool,
}

impl Default for MissionView {
    fn default() -> Self {
        Self { show_would_be: true }
    }
}

/// Fill an empty log with the demo missions once the bodies they need are loaded.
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

pub fn recompile_missions(system: Res<SimSystem>, mut missions: ResMut<Missions>) {
    let from = (missions.log_revision, system.0.generation());
    if missions.compiled_from == Some(from) {
        return;
    }
    let compiled = compile(&system.0, &missions.log, &Options::default());
    missions.compiled_from = Some(from);

    // The arena's generation moves on edits that leave every track alone, some of them
    // every frame: the body editor while it is open, a chain while it is being solved.
    let fingerprint = fingerprint(&compiled);
    if fingerprint == missions.fingerprint && missions.track_revision > 0 {
        return;
    }
    for issue in &compiled.issues {
        warn!("mission event {:?} did not apply: {:?}", issue.event, issue.reason);
    }
    missions.compiled = compiled;
    missions.fingerprint = fingerprint;
    missions.track_revision += 1;
}

/// A hash of everything a view draws from: each leg's span, primary and states at both
/// ends, each keyframe, each issue.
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
