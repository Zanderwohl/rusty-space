# Exotic Matters

A Bevy app plus two engine-free libraries.

See [AGENTS.md](AGENTS.md) for how to check your work and for the traps that have already cost
someone a day. This file is the conventions.

## Writing style

Do not use Claudisms. Write in a straightforward style without clever grammar or too much
nesting. Be specific where possible, and avoid metaphor and simile. These rules apply to
conversation, code comments, documentation, prose, and site copy. The following table gives
examples of writing tics that make text hard to understand, as well as examples with
corrections.

| Tic | Example | Better |
| --- | --- | --- |
| Negation-first reveal | It is not a wrong answer. It is a non-answer. | It does not answer the question. |
| Significance designation | It is the leg that answers the actual question. | This leg compares the two configurations on identical hardware, so it isolates the effect we’re testing. |
| Abstraction agency | Median hides it. / The table shows it. | The median stays flat, so the spike appears only in the p99 values. / In Table 2, rows 3–5 run about twice as slow as the rest. |
| Deferred noun | Five of those six rows are one cluster. The sixth is not. | Five of the six rows come from cluster A, but the sixth comes from cluster B. |
| Coy or thesis-shaped header | What "exhausted" means / The one gap that does clear the bar | Definition of "exhausted" / Memory bandwidth gap (above threshold) |
| Aphoristic closer | It is the kind of number that looks like evidence and is not. | This figure comes from a single run with no variance estimate, so it can’t support the conclusion. |
| Straw-man knockdown | "It thinks twice as long" is the obvious reading, and it is wrong. | The output is twice as long, but most of the extra tokens restate the prompt. |
| Fragment cadence | Six legs. One GPU, one server build, one sampler, one question set. | All six legs ran on the same GPU, server build, sampler, and question set. |
| Dressed metaphor | That is information loss wearing the costume of a style fix. | The change was labeled a style fix, but it removes the units column, so readers lose information. |
| Topic-Comment structure | A point, defined by its constraints. | A constraint-defined point. |

## Layout

| crate | what it is | may depend on |
|---|---|---|
| `crates/em-foundations` | orbital mechanics, reference frames, epochs | glam, serde, num-traits, scilib, libm |
| `crates/em-sim` | simulation state and propagation | em-foundations; `bevy_ecs` only behind the `bevy` feature |
| `crates/em-mission` | missions as a log of timed events, replayed through `em_sim::flight` into craft tracks; no engine | em-foundations, em-sim, glam, serde, uuid |
| `crates/em-map` | what a spatial map draws; no engine | glam, em-plot, em-foundations |
| `crates/em-ui` | Bevy-native menu widgets, in a palette the caller picks | bevy |
| `.` (`exotic-matters`) | the app: rendering, egui, persistence | anything |

The app is the workspace **root** package, so `assets/` resolves against `CARGO_MANIFEST_DIR`
as Bevy's default `AssetPlugin` expects.

`auth/` is a separate cargo workspace too, holding the two services that are neither product:
`lc-identity`, the identity broker, and `lc-admin`, the administration console over its
database. `lightcone/docs/16-identity.md` is both of them.

`web/` is **a separate cargo workspace** with its own lockfile, and is not a member of this
one — so `cargo test --workspace` does not reach it and `cargo update` here does not touch it.
That is deliberate: the site shares no code with either product, and a second lockfile is what
makes "the site and the game version independently" a mechanism rather than an intention. It
has its own CI job.

Two invariants worth checking after any structural change:

```bash
cargo tree -p em-foundations | grep -i bevy          # must be empty
cargo tree -p em-sim --no-default-features | grep -i bevy   # must be empty
cargo tree -p em-map | grep -i bevy                          # must be empty
cargo tree -p em-mission | grep -i bevy                      # must be empty
cargo test -p em-sim --no-default-features           # the headless suite
```

## Don't build release

`Cargo.toml` sets `opt-level = 3` for **all dependencies** in the dev profile:

```toml
[profile.dev.package."*"]
opt-level = 3
```

So a debug build already runs Bevy, glam and the rest fully optimized. `em-foundations`,
`em-sim` and `em-mission` are optimized too, because a dragged maneuver node compiles the
mission log every frame. The rest of this workspace's code is unoptimized, and it is a thin
layer over them. A release build
adds `lto = true` and `codegen-units = 1`, which costs many minutes of link time for a
speedup you will not notice while testing a change.

Use `cargo run` (and `cargo run --bin exotic-matters`). Reach for `--release` only when
actually profiling the simulation at high body counts or high time-warp.

## Comments

Comments are a cost. Write the minimum a competent reader with the code in front of them
actually needs.

Delete:

- restatements of the code — `// increment i`, `/// Returns the name.` on `fn name()`
- section banners and decorative rules
- narration of obvious control flow
- commented-out code; git remembers it
- design-document prose. The docs exist; link to them instead of inlining them.

Keep:

- **why**, where the why is not derivable: a constraint, a discarded alternative, a bug this
  shape prevents
- units, ranges and frames the type does not carry
- numerical hazards — cancellation, overflow, saturation, tolerance choices
- invariants a caller must uphold

One line is usually enough. A paragraph needs a reason. Module docs carry shared context so
items do not repeat it. Prefer making the code say it: a named constant, a smaller function,
or a better type removes the comment that would have explained it.

## File size

Cap a module at **1000 lines of code**, tests excluded. Past that, split by responsibility.

Shaders are exempt. A WGSL file can share only binding-free helpers through `#import`, so a
material's shader holds every look that reads its bindings; splitting it would scatter one
material across files that cannot stand alone.

A module may raise its own cap by saying so in its module doc, with the reason:

```rust
//! Line limit: 2000. <why this module is the exception>
```

Read from the file rather than from a list in the tool, so the number and its justification
cannot drift apart. `lc-server/src/server.rs` is the one that has it today: the tick, what an
intent may do, and the single gate every release to a client passes through. A new exception
wants an argument that splitting would put something *further* from what it guards — not that
the file got long.

```bash
python3 tools/api_surface.py crates/<name>      # public surface, and the line counts
```

Run it at the end of any phase of work — the printout is the review artifact.

## Conventions

- **`em-foundations` is radians-only, without exception.** Degrees are a storage and
  display convention that stops at that crate's boundary. Element structs above it store
  degrees; callers convert once, on the way in.
- **Simulation space is right-handed and Z-up**, ecliptic of J2000, +X toward the vernal
  equinox. Bevy renders Y-up. `em_render::render_space` is the only place that
  converts — do not open-code the swizzle.
- **Time is typed.** `Instant` counts seconds since J2000; `JulianDate` counts days from a
  different origin. They convert only through `From`. This exists because mixing them once
  put the whole solar system 28 days out of position.
- **`System` is the single source of truth for body state.** Entities are views holding a
  `BodyRef(BodyId)`; nothing per-body is also an ECS component.

## Orbital data

The bundled system is generated, not hand-maintained. Elements are least-squares fits
against JPL Horizons series, and every body records its own fit residual. The pipeline and
its pitfalls are in `docs/horizons-golden-vectors.md`, with scripts in `docs/scratch/`.
`tests/ephemeris.rs` pins positions and velocities against JPL.

## The website

`web/` is the Lightcone Frontier site: axum, maud, SCSS compiled by `grass` at boot. Two
conventions that are easy to violate by habit:

- **Semantic classes only.** A class names what a thing *is* — `.post-meta`, `.tag-list` — never
  what it looks like. A class used once is a review item; most pages should add none, because
  rendered markdown is bare tags and `_base.scss` styles those.
- **No JavaScript.** Every page is a document a browser renders on arrival. `/play` is the one
  exception and all it does is hand over to the game client. The `#micro-galaxy` decoration
  (`static/scripts/micro-galaxy.js`) is the other: self-contained, and absent without
  JavaScript. Anything that wants real interactivity belongs in the client, which already has
  a WebGPU context.

The browser build of the game is staged by `tools/build-wasm.sh` and delivered from a CDN that
never overwrites anything — a new build is a new directory, so rollback is a pointer change.
Promotion is a row in the site's database, not a deploy.

[lightcone/docs/14-hosting.md](lightcone/docs/14-hosting.md) is why any of it is shaped that
way; [15-runbook.md](lightcone/docs/15-runbook.md) is the commands.

## The other project

`lightcone/` holds the design documents for a separate product — a relativistic sandbox MMO
built on the same shared crates. Players know it as **Lightcone Frontier**, and every
user-facing string says so: the site, the identity broker's pages, window titles, the menu.
Inside the repo it is `lightcone` — crates, binaries, containers, directories, the keychain
service and the config directory. Its code is `crates/lc-*`: `lc-spacetime`, `lc-world`,
`lc-store` and the `lc-client` app. Exotic Matters must never depend on anything from it:

```bash
cargo tree -p exotic-matters --prefix none | grep -E '^lc-'     # must be empty
```

Game-specific crates stay `lc-*`. Shared libraries stay `em-*` and must keep both products
building. Start at [lightcone/README.md](lightcone/README.md).
