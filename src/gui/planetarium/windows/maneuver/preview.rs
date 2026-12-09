//! Compiling the track the Draft would give its craft, for the view to draw.

use bevy::prelude::*;
use em_mission::{CraftId, Event, EventId, EventKind, Goal, Options, compile_family, replan};

use super::planner::Planned;
use super::{ManeuverPanel, can_add_node};
use crate::missions::{DraftPreview, DraftTrack, Missions, track_print};
use crate::sim::world::SimSystem;

/// What the preview was compiled from: the Draft, and the tracks' revision.
type CompiledFrom = (Option<(CraftId, Planned, Option<Goal>, em_mission::Flown)>, u64);

/// Compile the log with the Draft's impulse added, and every later impulse of the craft
/// worked out again from its goal. A Draft with no change of velocity changes no track and
/// has no preview.
pub fn compile_draft_preview(
    panel: Res<ManeuverPanel>,
    missions: Res<Missions>,
    system: Res<SimSystem>,
    mut preview: ResMut<DraftPreview>,
    mut last: Local<Option<CompiledFrom>>,
) {
    let from = (panel.draft_node.clone(), missions.track_revision());
    if last.as_ref() == Some(&from) {
        return;
    }
    let compiled = panel.draft_node.as_ref().and_then(|(craft, planned, goal, flown)| {
        let track = missions.tracks().get(craft)?;
        if planned.delta_v == bevy::math::DVec3::ZERO || !planned.delta_v.is_finite() || !can_add_node(track, planned.time) {
            return None;
        }
        let mut log = missions.working_log().into_owned();
        log.insert(Event {
            id: EventId::new(),
            author: missions.author(),
            craft: *craft,
            time: planned.time,
            kind: EventKind::Impulse {
                delta_v: planned.delta_v,
                frame: planned.frame,
                exhaust_velocity_m_s: None,
                flown: *flown,
                goal: goal.clone(),
                name: None,
            },
        });
        let options = Options::default();
        // The Draft has just been planned, and planning it again here would move it only
        // by rounding. The impulses after it are what this is for.
        replan::replan(&system.0, &mut log, &options, *craft);
        let track = compile_family(&system.0, &log, &options, &log.family(*craft)).tracks.remove(craft)?;
        Some(DraftTrack { print: track_print(&track), track, from: planned.time })
    });
    if preview.0.is_some() || compiled.is_some() {
        preview.0 = compiled;
    }
    *last = Some(from);
}

#[cfg(test)]
mod tests {
    use bevy::ecs::system::RunSystemOnce;
    use bevy::math::DVec3;
    use em_foundations::time::Instant;
    use em_mission::{BurnFrame, OrbitElements};
    use em_sim::presets::soi_test;
    use em_sim::system::System;

    use super::*;
    use crate::missions::recompile;

    /// A Draft fast enough to leave Earth's sphere gets a track that changes primary, and
    /// the craft's own track stays the circle it was. A Draft with no change of velocity
    /// has no preview.
    #[test]
    fn the_drafts_track_is_compiled_apart_from_the_crafts_own() {
        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        let mut missions = Missions::default();
        let craft = CraftId::new();
        missions.insert_event(craft, Instant::J2000, EventKind::Deploy {
            name: "Ship".into(),
            mass_kg: 1000.0,
            propulsion: None,
            primary: "Earth".into(),
            orbit: OrbitElements::circular(7.0e6, 0.0),
        });
        recompile(&mut system, &mut missions);
        let time = Instant::from_seconds_since_j2000(100.0);
        let escape = Planned { time, delta_v: DVec3::X * 4_000.0, frame: BurnFrame::Orbital };

        let mut world = World::new();
        world.insert_resource(missions);
        world.insert_resource(SimSystem(system));
        world.insert_resource(DraftPreview::default());
        world.insert_resource(ManeuverPanel { draft_node: Some((craft, escape, None, em_mission::Flown::Instant)), ..Default::default() });
        world.run_system_once(compile_draft_preview).unwrap();

        let preview = world.resource::<DraftPreview>().0.as_ref().expect("a preview");
        assert_eq!(preview.from, time);
        let after: Vec<_> = preview.track.legs.iter().filter(|leg| leg.start >= time).collect();
        assert!(after.len() >= 2 && after[0].primary != after[1].primary, "{} legs", after.len());
        assert_eq!(world.resource::<Missions>().tracks()[&craft].legs.len(), 1);

        let still = Planned { delta_v: DVec3::ZERO, ..escape };
        world.resource_mut::<ManeuverPanel>().draft_node = Some((craft, still, None, em_mission::Flown::Instant));
        world.run_system_once(compile_draft_preview).unwrap();
        assert!(world.resource::<DraftPreview>().0.is_none());
    }
}
