# Missions

Exotic Matters is a shared timeline of spaceflight. Players design missions and place them at
times. Nothing is synchronized in real time: players exchange events, and every machine
computes trajectories from the same events. Tracks are never exchanged. A player can move the clock to any
instant, add a mission in the past, and see what it changes.

**Status: partly built.** The engine-free layer is `crates/em-mission`, with a Lambert solver
in `em_foundations::kepler::lambert`. The app does not use it yet: there is no timeline UI,
no track rendering, no persistence and no exchange between players.

## Model

- **Bodies** are the fixed ephemeris in `em_sim::System`. Missions never change it. Newtonian
  bodies are not part of the game.
- **Craft** are point masses that attract nothing. They are not in `System`.
- **An event** is a request at a simulation time: deploy, impulse, burn, separate, dock, end.
  It stores what the player asked for, never the resulting orbit.
- **The log** is the set of events plus the ids of removed events. Both only grow, so merging
  two copies is a union and the order copies arrive in does not matter. Changing an event is
  removing it and inserting a replacement. Two different events under one id remove the id.
- **Ids** are UUID version 7: local clock milliseconds plus random bits. No name and no
  central authority is involved.
- **Compiling** the log gives one track per craft. Events apply in order of time. At one
  instant, events that create a craft apply first, then the rest by kind (impulse, burn,
  dock, end) and then by id.
  An event that cannot apply becomes an issue and is skipped. This is how an event inserted
  in the past breaks later ones.
- **A track** is a list of legs. A coast leg is a conic about one body. A burn leg is a table
  integrated at compile time. Both answer for any instant, so scrubbing is a lookup.
- **Keyframes** mark where a track changes: authored events, sphere-of-influence crossings,
  burn ends, impacts. They are what the timeline draws.
- **Would-be paths.** A coast leg still evaluates after its end. That is the path the craft
  would have flown without the event that ended the leg, and a view draws it dimly.

## Same log, same tracks

Machines agree on tracks bit for bit, given the same log, system and `Options`:

- Sines, logarithms and the rest come from `em_foundations::math`, which is the `libm` crate,
  not the platform's math library. New code between an event and a craft's position must use
  it too.
- Each body's primary is read from its motive at the instant asked, never from where the
  system's clock was last set.
- A state within 1e-6 of parabolic in eccentricity is given 1e-5 more speed, because a
  parabola has no finite elements. Every machine applies the same nudge.
- JSON logs need `serde_json`'s `float_roundtrip` feature, or a float can change by one bit
  when parsed.

## Not built

| Piece | Notes |
|---|---|
| Clock | Set any instant, scrub both ways, one control surface. The analytic branch of `advance_simulation` already supports the jump. |
| Timeline | An animation-editor strip: one row per craft, keyframes from `Track::keyframes`, issues marked on their events. In `em-ui`, not egui. |
| Track rendering | Actual legs strong, would-be continuations dim and optional. Legs must be drawn about where the primary is at each sample's time, which `chain_path.rs` does not do. |
| Maneuver editor | Writes events to the log. Never writes the arena. |
| Persistence | An `events` table in the `.em` SQLite file. Tracks are derived and are not saved. |
| Exchange | Send and merge logs between players. |
| Launch from the surface | `Deploy` places a craft in orbit for now. |
| Incremental compile | `compile` redoes every craft. An edit at time T only needs the craft it touches, from T on. |
| Multi-revolution Lambert | The solver covers less than one revolution. |
| Dependent-event repair | A broken event is reported. Nothing yet proposes a fix. |
| Long low-thrust burns | A burn is refused when 20,000 steps cannot cover it at a usable step: about two days in low Earth orbit. |
| Collisions between craft | See below. |

## Collisions between craft (design only)

A collision is derived by the compiler, like an impact with a body. No player authors it. Both
craft end, and debris tracks start whose mass and momentum sum to what the two craft had.
Debris ids and scatter are hashed from the two craft ids, so every machine derives the same
debris.

A pair of craft is tested in stages. Each stage is cheaper than the next and rejects most of
what reaches it. A pair that fails a stage is dropped; a pair that passes all four collides.

| Stage | Test | Rejects |
|---|---|---|
| 1 | Altitude ranges about the same primary overlap | Orbits that never share a radius |
| 2 | Directions from the primary come close at some time | Craft at shared radii on different sides of the body |
| 3 | Keep-out spheres overlap | Passes that are near but not touching. Physics starts here. |
| 4 | Shape overlap: signed distance fields or silhouette cross-sections | Spheres that overlap while the craft miss |

Stage 4 needs craft to have shape. They are point masses today.
