//! Craft as bodies in the arena.
//!
//! [`sync`] gives every compiled track a body in the [`System`]: its legs become the body's
//! motive timeline and its span becomes the body's lifetime. Everything that works on a body
//! then works on a craft. The log stays the source; these bodies are derived from it and
//! are rewritten whenever the tracks change, so a save should leave them out.
//!
//! A craft body's mass is the craft's mass at deployment. It does not follow a burn.

use std::collections::BTreeMap;

use em_sim::appearance::Appearance;
use em_sim::body::BodyInfo;
use em_sim::id::{BodyId, BodyIndex};
use em_sim::motive::{Frontier, Lifetime, Motive, MotiveSelection, TransitionEvent};
use em_sim::system::{BodyDef, System};

use crate::id::CraftId;
use crate::track::{Motion, Track};

/// On every craft body, and on nothing else.
pub const CRAFT_TAG: &str = "craft";

const ID_PREFIX: &str = "craft:";

pub fn body_name(craft: CraftId) -> String {
    format!("{ID_PREFIX}{craft}")
}

pub fn body_id(craft: CraftId) -> BodyId {
    BodyId::from_name(&body_name(craft))
}

pub fn is_craft(system: &System, i: BodyIndex) -> bool {
    system.info(i).tags.iter().any(|tag| tag == CRAFT_TAG)
}

/// Make the arena's craft bodies match `tracks`: one per track with a leg, and no others.
///
/// Advances the system's generation even when nothing differs, so call it only when the
/// tracks have changed.
pub fn sync(system: &mut System, tracks: &BTreeMap<CraftId, Track>) {
    let wanted: BTreeMap<BodyId, &Track> = tracks
        .values()
        .filter(|track| !track.legs.is_empty())
        .map(|track| (body_id(track.craft), track))
        .collect();

    let stale: Vec<BodyId> = system
        .indices()
        .filter(|&i| is_craft(system, i) && !wanted.contains_key(&system.id(i)))
        .map(|i| system.id(i))
        .collect();
    for id in stale {
        system.remove(id);
    }

    for (id, track) in wanted {
        let Some(motive) = motive_of(system, track) else { continue };
        let mass = track.legs[0].mass_kg;
        match system.index_of(id) {
            Some(i) => {
                *system.motive_mut(i) = motive;
                let info = system.info_mut(i);
                info.name = Some(track.name.clone());
                info.mass = mass;
            }
            None => {
                let info = BodyInfo {
                    name: Some(track.name.clone()),
                    id: body_name(track.craft),
                    mass,
                    major: false,
                    designation: None,
                    tags: vec![CRAFT_TAG.to_string()],
                };
                // A craft id is a UUID, so a clash with a body means a corrupt arena; the
                // craft is then left out rather than replacing that body.
                let _ = system.insert(BodyDef {
                    info,
                    motive,
                    rotation: None,
                    appearance: Appearance::Empty,
                });
            }
        }
    }
}

/// `None` when a leg's primary is no longer in the arena.
fn motive_of(system: &System, track: &Track) -> Option<Motive> {
    let mut motive = Motive::empty();
    let mut previous_primary = None;
    for leg in &track.legs {
        let primary = system.name(system.index_of(leg.primary)?).to_string();
        let event = match previous_primary {
            None => TransitionEvent::Epoch,
            Some(before) if before != leg.primary => TransitionEvent::SOIChange,
            Some(_) => TransitionEvent::Impulse,
        };
        let selection = match &leg.motion {
            Motion::Coast { arc, mu } => {
                let mut arc = arc.clone();
                arc.primary_id = primary;
                // The primary's own mu, as the compiler used. Left unset, the arena would
                // add the craft's mass and the body would drift off its track.
                arc.gravitational_parameter = Some(*mu);
                MotiveSelection::Keplerian(arc)
            }
            Motion::Burn(table) => {
                MotiveSelection::Sampled { primary_id: primary, table: table.clone() }
            }
        };
        motive.insert_event(leg.start, event, selection);
        previous_primary = Some(leg.primary);
    }
    motive.set_lifetime(Lifetime { from: track.start(), until: track.end });
    // The compiler has already found every crossing; the patch solver must not search again.
    motive.set_frontier(Frontier::Complete);
    Some(motive)
}

#[cfg(test)]
mod tests {
    use em_foundations::time::{Instant, TimeDelta};
    use em_sim::propagate;

    use super::*;
    use crate::event::{BurnFrame, Event, EventKind, OrbitElements};
    use crate::id::{AuthorId, EventId};
    use crate::{MissionLog, Options, compile};

    fn earth_system() -> System {
        let mut system = System::new(6.674_30e-11);
        system
            .insert(BodyDef {
                info: BodyInfo { id: "Earth".into(), mass: 5.972e24, major: true, ..Default::default() },
                motive: Motive::fixed(glam::DVec3::ZERO),
                rotation: None,
                appearance: Appearance::Empty,
            })
            .unwrap();
        system
    }

    fn log(start: Instant) -> (MissionLog, CraftId) {
        let craft = CraftId::from_u128(1);
        let author = AuthorId::from_u128(1);
        let mut log = MissionLog::new();
        log.insert(Event {
            id: EventId::from_u128(1),
            author,
            craft,
            time: start,
            kind: EventKind::Deploy {
                name: "Tug".into(),
                primary: "Earth".into(),
                orbit: OrbitElements::circular(7.0e6, 51.6),
                mass_kg: 4000.0,
            },
        });
        log.insert(Event {
            id: EventId::from_u128(2),
            author,
            craft,
            time: start + TimeDelta::from_seconds(1200.0),
            kind: EventKind::Burn {
                direction: glam::DVec3::X,
                frame: BurnFrame::Orbital,
                thrust_n: 20_000.0,
                exhaust_velocity_m_s: 3000.0,
                duration: TimeDelta::from_seconds(60.0),
            },
        });
        log.insert(Event {
            id: EventId::from_u128(3),
            author,
            craft,
            time: start + TimeDelta::from_seconds(9000.0),
            kind: EventKind::End,
        });
        (log, craft)
    }

    /// The body must be where its track is, through coasts and the burn, and nowhere
    /// outside the craft's span.
    #[test]
    fn a_craft_body_follows_its_track_and_its_lifetime() {
        let mut system = earth_system();
        let start = Instant::from_seconds_since_j2000(1000.0);
        let (log, craft) = log(start);
        let compiled = compile(&system, &log, &Options::default());
        assert!(compiled.issues.is_empty(), "{:?}", compiled.issues);
        let track = compiled.tracks[&craft].clone();
        sync(&mut system, &compiled.tracks);
        let body = system.index_of(body_id(craft)).unwrap();

        for seconds in [0.0, 600.0, 1200.0, 1230.0, 1260.0, 4000.0, 9000.0] {
            let time = start + TimeDelta::from_seconds(seconds);
            let expected = track.state_at(&system, time).unwrap();
            let got = propagate::state_at(&system, body, time).unwrap();
            assert!((expected.0 - got.0).length() < 1e-6, "position at +{seconds}");
            assert!((expected.1 - got.1).length() < 1e-9, "velocity at +{seconds}");
            propagate::evaluate_at(&mut system, time);
            assert!(system.exists(body));
            assert!((system.position(body) - expected.0).length() < 1e-6);
        }
        for seconds in [-1.0, 9001.0] {
            let time = start + TimeDelta::from_seconds(seconds);
            assert!(propagate::state_at(&system, body, time).is_none());
            propagate::evaluate_at(&mut system, time);
            assert!(!system.exists(body));
        }
    }

    /// Craft bodies must not change what the log compiles to, or installing them would
    /// trigger a recompile that never settles.
    #[test]
    fn installed_craft_do_not_change_the_tracks() {
        let mut system = earth_system();
        let start = Instant::from_seconds_since_j2000(0.0);
        let (log, craft) = log(start);
        let before = compile(&system, &log, &Options::default());
        sync(&mut system, &before.tracks);
        let after = compile(&system, &log, &Options::default());
        let time = start + TimeDelta::from_seconds(5000.0);
        assert_eq!(
            before.tracks[&craft].local_state_at(time),
            after.tracks[&craft].local_state_at(time)
        );
        assert_eq!(before.tracks[&craft].keyframes, after.tracks[&craft].keyframes);

        sync(&mut system, &BTreeMap::new());
        assert!(system.index_of(body_id(craft)).is_none());
        assert_eq!(system.len(), 1);
    }
}
