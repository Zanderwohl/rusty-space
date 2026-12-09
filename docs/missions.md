# Missions

Exotic Matters is a shared timeline of spaceflight. Players design missions and place them at
times. Nothing is synchronized in real time: players exchange events, and every machine
computes trajectories from the same events. Tracks are never exchanged. A player can move the clock to any
instant, add a mission in the past, and see what it changes.

**Status: partly built.** The engine-free layers are `em_sim::flight` and `crates/em-mission`,
with a Lambert solver in `em_foundations::kepler::lambert`. The app compiles a log held in
`missions::Missions` and draws the tracks and a timeline strip, and has a maneuver editor for
impulses. The log is saved in the `.em` file. A file with no log gets the hard-coded one in
`src/missions/demo.rs`. There is no exchange between players.

## Model

- **Bodies** are everything in `em_sim::System`. The planets and moons are a fixed
  ephemeris that missions never change. Newtonian bodies are not part of the game.
- **Craft** are bodies too. `em_mission::install::sync` writes each compiled track into
  the `System` as a body tagged `craft`: its legs become the body's motive timeline and
  its span becomes the body's lifetime. A craft is not flagged major, so it pulls on
  nothing, and it captures nothing, because a body under 1e9 kg has no sphere of
  influence; a deploy at or above that mass is refused. Craft bodies are derived from the log, are rewritten
  when the tracks change, and are left out of saves.
- **Lifetimes.** `em_sim::motive::Lifetime` is the span a body exists over. Outside it
  `propagate::state_at` returns `None` and `System::exists` is false; the state columns
  then hold whatever was last written, so a reader of them checks `exists` first. Any
  body can have a lifetime, and the SQLite save stores it.
- **Flight mechanics** are `em_sim::flight`. A `Flight` builds one craft's `Path` (legs,
  keyframes, end) from requests applied in time order: deploy, impulse, burn, separate,
  dock, end. It follows each coast to its sphere-of-influence crossings and impacts.
  `em-mission` holds what a player authors and exchanges: the log, the ids, the order
  events apply in, and which craft each event names. Its `Track` is a `Path` with the
  craft's id and name.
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
  integrated at compile time (`em_sim::burn`); in the arena it is the `Sampled` motion
  kind. Both answer for any instant, so scrubbing is a lookup.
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

## In the app

**Clock.** With no Newtonian bodies the arena is evaluated at whatever instant the clock
holds, so the clock runs at any speed in either direction. The mission clock has a play
button for each direction. Dragging the readout scrubs, and double-clicking it takes a typed
instant. With Newtonian bodies the clock only runs forward: the reverse button, the scrub and
the typed instant are off.

**Tracks.** `missions::Missions` holds the log and recompiles whenever the log, the draft, a
move in progress or the arena's generation changes. It keeps the log its tracks were made
from. A recompile compares that log with the new one and finds the earliest time at which
an event differs, and the craft that event can reach: the family of each craft with a
differing event, which is that craft and every craft tied to it by a separation or a
docking (`MissionLog::family`), taken in both logs. Only those craft are compiled, and only
from that time: each track is carried on from where it stood just before it, and the events
at that time and later are applied again (`em_mission::compile_after`,
`em_sim::flight::Flight::resume`). What an earlier event caused stays whenever it
happened, so a burn that started earlier runs to its end. The cut is by the event behind
each keyframe, not by time: an impulse flown as a centered burn has its burn start before
its own time, and that burn goes with it. The coast
open at that time is searched again from its start for crossings and impacts. A change of
generation means the bodies may have changed, so every craft is compiled from its start.
`Missions` keeps a hash of each track, and only a
craft whose hash changed has its body rewritten and its tubes rebaked. The timeline strip
still rebuilds every row when any track changes.

Compiling the three-craft demo log takes 130 ms unoptimized and 29 ms at `opt-level = 3`, so
the dev profile optimizes `em-foundations`, `em-sim` and `em-mission`.
`presentation/mission_tracks.rs` bakes one tube per leg, and a second tube for where the
craft would have gone when an impulse, a burn or a sphere entry cut the leg short. The leg
the craft is on at the clock's instant is solid. Every other leg, flown or to come, is
dashed. Would-be paths are dim and dotted. Settings, Frames has two checkboxes for a
craft's track (`Settings::paths`): "Show past trajectory" draws the legs the craft has
finished, and "Show complete orbit" draws the would-be paths. A finished leg is hidden
whole; the part of the leg in flight that is behind the craft stays.

Each tube carries distance along its path in vertex color, and `trajectory.wgsl` cuts the
pattern from it. The distance is split into whole steps of a power of two and a remainder,
because one f32 is too coarse for a long leg seen from close in. A leg changes between
solid and dashed by taking another material, so nothing is rebaked and no uniform is written as the clock moves. A dash or dot holds
roughly one size on screen: its period is a fixed fraction of the range to the camera,
rounded down to a power of two, so it varies by up to a factor of two. Marks stay fixed to
the path until the range crosses a power of two, where neighboring marks merge or split.

**Craft as bodies.** After a recompile that changes the tracks, the app installs the craft
and evaluates the arena. Each craft then has a `BodyRef` entity like any body, with a
`missions::Mission` component naming its craft. It is hidden outside its lifetime, can be
picked in the 3D view (ahead of a body under the same cursor), selected, and followed with
the go-to and focus keys. The body editor shows a craft's motion read-only, and the
encounter solver skips craft because their joins are already on the timeline. A craft body's
mass is its mass at deployment; it does not follow a burn. The track renderer still draws
craft paths, since a track keeps what a body does not: keyframes and legs evaluable past
their end.

**Frames.** Settings has a Frames tab: a position reference for the focused craft or body,
one for everything else, an orientation reference, and presets that set all three.

The position reference says what a path is drawn about. It applies to craft tracks
(`presentation/mission_tracks.rs`) and to the orbit lines of bodies
(`presentation/line_frame.rs`).

- *Primary.* Each leg is its path about its primary, placed where that body is now. A closed
  leg is drawn for one revolution. Legs about different bodies do not meet, because each
  sits on its own primary.
- *Primary's primary.* One body for the whole track: the body that the primary of the leg in
  flight orbits. Each point is where the craft is about that body at that instant, placed
  where the body is now. A craft near a moon is drawn about the planet, and legs meet. The
  body changes when the craft's primary does, and the track is baked again. A body's orbit
  line is drawn about the body its primary orbits.
- *Ecliptic.* Each point is where the craft or body is in the ecliptic frame at that
  instant.

Outside its own primary's frame a closed leg of up to 16 revolutions is drawn for its whole
span. A longer one, or one with no end, is drawn one revolution at a time: the one the clock
is in, the first before the leg and the last after it. Only that leg's mesh is baked again
when the clock enters the next revolution, and at most every 0.1 s of real time, so at a
high time warp the revolution drawn can trail the clock. A keyframe on another revolution is
marked at the same point of the one drawn. A track drawn against other bodies is baked again
when one of them moves differently. A leg that cannot be placed against the frame's body,
because that body is integrated and has no state at another instant, is drawn about its
primary.

A body's closed orbit is drawn for the cycle the clock is in, from propagated positions so
that precession is included, with the same 0.1 s limit. Its apsis markers and the pointer's
hit on the line are off, because both are worked out for the orbit about the primary. The
maneuver gizmo's axes are directions about the primary, so its prograde arrow is not
tangent to a track drawn in another frame.

The orientation reference says which plane a new craft's elements are measured from: the
primary's equator, the equator of the body the primary orbits, or the ecliptic. The plane is
stored in the deploy (`OrbitElements::plane`), so the setting changes no craft that exists;
the Craft window changes a craft's plane and keeps its orbit. An equator's frame is fixed to
the stars: +Z along the body's pole and +X at the equator's ascending node on the ecliptic.
It does not turn with the body. A body with no rotation has the ecliptic as its equator. A
deploy saved before the plane existed reads as ecliptic.

**Show and hide.** The panel on the left edge (`gui/planetarium/windows/show_hide_panel.rs`)
decides which names and paths are drawn, for craft as for bodies. Its rows, from the top, are
Selected, Craft, Primary, All, and one per tag in the universe. A craft's track and name are
shown when All is on, when a tag holding its body is on, or when it is selected and Selected is
on. The name is the label of the craft's body, drawn as every body's is. A craft's track, its
diamond and the rings on its track are pale green, and orange while it is selected; a selected
body's orbit line is orange too. The focused craft's targets count as selected with it: the
Maneuver window's target while an operation with a target is chosen, and every craft one of
its events docks with (`sync_targets` in `windows/maneuver.rs`). The window's target counts only
when the focused craft could transfer to it. They get the Selected row, the orange color and the
focused frame. A target can be any other craft about the same primary that exists at that
time, or one of the primary's moons. Craft and Primary are tags the panel keeps: Craft holds
every craft's body, and Primary holds the selected body's primary and every body above that one.
Both start with names and paths on, and their members are not saved. A track that is hidden
cannot be hovered.

**Timeline.** A Bevy UI strip along the bottom (`gui/planetarium/timeline`), with the view
math in `em_ui::timeline`. The ruler follows the mission clock's mode; in UTC its ticks fall
on midnights and, zoomed out, on the first of a month or year. Each craft has a row: a bar
per leg tinted by primary, a thicker amber bar for a burn, and a mark per keyframe. Authored
events are amber, what the compiler found is green, impacts and events that did not apply
are red. Marks closer than 10 px draw as one with a count. A separated craft sits under its
parent.

| Input | Effect |
|---|---|
| Wheel | Zoom about the instant under the cursor. The view stores `log10(seconds per pixel)` and eases toward a target, so a notch is the same factor at every scale. Range 0.01 s to 10 years a pixel. |
| Shift-wheel, or middle-drag | Pan. |
| Drag the ruler or the head | Scrub the clock. |
| Click a mark | Set the clock to it and select its event alone. An impulse opens in the maneuver editor and a deploy in the Craft window. Anything else is shown in the Event window. |
| Shift-click a mark | Add its event to the selection, or take it out. |
| Drag from an empty part of a row | A rectangle. On release the events of the marks inside are the selection. With shift they are added, or taken out when every one was already selected. A click there with no drag clears the selection. |
| Drag a selected mark | Move every selected event in time by the same amount. Escape puts them back. |
| Delete or Backspace | Remove the event being edited and, with the pointer over the timeline, every selected event. |
| Right-click a mark with an event behind it | A menu with Delete, and Edit for an impulse. |
| Right-click elsewhere on a row | A menu that adds a maneuver or ends the craft at the instant under the cursor. |
| Hover a mark | Its leg brightens in the 3D view and a ring marks the point on it. |
| Double-click a row | Fit that craft. |
| Click a row's name | Select the craft. The name of the selected craft is orange. |
| `<>` button | Fit every craft. |
| `+` button | New craft at the clock. |
| `v` button | Collapse to the ruler. |

**Selection and moving.** `Missions` holds the selected events by id (`missions/selection.rs`)
and gives a selected mark a white outline. Only a mark with an authored event behind it can
be selected. A cluster drawn as one mark is outlined when any event in it is selected. The
selection follows an event through the id changes an edit makes.

While selected events are dragged, copies of them at the dragged times compile in place of
the logged events, under the same ids, and the tracks are compiled from the earliest moved
event on each frame the pointer moves. The log changes once, on release: each event that ended somewhere else is
removed and added again under a new id. An edit open when the drag starts is finished
first. On release, when one event is selected, it is opened in its editor. A move that
stops a moved event applying, such as an impulse dragged into a burn or before its craft's
deploy, is put back on release. A new node nobody has pulled cannot be dragged, because
finishing its draft would drop it. Collapsing the strip clears the selection. A finished move is one undo
step however many events it moved, and so is a delete of the selection. After an undo the
selection keeps the events that are still in the log under the same id, so undoing a move
leaves nothing selected.

Every impulse with a goal is worked out again at the time it is dragged to, as replanning
does. The search for an apsis or a plane crossing starts half a revolution before that
time, so an impulse placed at a periapsis, an apoapsis or a node stays at its passage until
the drag is nearer the next one, and then goes there. Return, Escape and Capture find their
own time the same way. An impulse placed "at time" moves freely and its ΔV is worked out for
the new time. A transfer keeps its flight time, so its arrival moves with it and it may no
longer be the cheapest. An impulse with no goal, and every other kind of event, moves with
its numbers unchanged. Impulses with goals that come after a moved event follow it.

**Causes and effects.** A keyframe with an authored event behind it is a cause: a deploy, an
impulse, a burn's start, a separation, a docking, an end. It can be deleted, from the menu or
the Event window. Deleting what creates a craft, a deploy or a separation, also removes every
event left with no craft to act on, and drops an edit in progress on such a craft. Marks
closer than the grab distance draw as one, so the menu lists each event under the pointer. The keyframe a separation leaves on the released craft, and the one a
docking leaves on the host, lead to the same event. A sphere crossing, an impact and a
burn's end are effects of the rules. They have no event, so they can be selected and read
but not removed.

**Track hover.** `presentation/track_hover.rs` finds the flown leg nearest the pointer in
the 3D view, within 7 px on screen. It shows the craft's name with the last time the craft
passed that point and the next time it will. Drawn about its primary, a closed coast
passes a point once a period for as long as the leg lasts. In the ecliptic frame it passes a
drawn point once. A right-click there, with the mouse moved no more than 4 px
since the press, opens the same add menu at the next pass, or at the last one if there is no next.
A right drag still turns the camera.

In play the view pages when the head comes within a tenth of the width of the edge it is
moving toward.

**Maneuver editor.** `gui/planetarium/windows/maneuver.rs` edits impulses in two ways, both
writing one draft event held in `Missions`. The draft compiles with the log, so the path
after the node follows the edit, and it joins the log when the edit is finished. A changed
event is logged as a removal and a replacement under a new id; the draft keeps a drag from
adding one of each per frame.

- **Node.** The impulse being edited is drawn on its path with a handle each way along
  prograde, normal and radial. Pulling a handle changes that component at a rate that grows
  with the square of the pull, and pulling the node itself slides it along the path. The
  axes are those of `BurnFrame::Orbital` just before the impulse. The handles are under the
  egui windows, so a window over the node takes the pointer.
- **Window.** With a craft selected, the Maneuver window lists "Draft" and then the craft's
  impulses. The Draft is a node being planned: it is in no log and no track until "Save" adds
  it, after which the window starts a fresh Draft. "Clear" resets the Draft. Each craft has its
  own Draft and planner settings, kept for the session while another craft is selected; a craft
  with none starts at Custom with no change of velocity. With an impulse selected, edits go to
  the tracks as they are made, "Save" finishes them and returns to the Draft, and "Delete"
  removes the impulse. Choosing another row keeps the edits to the one left. The planner code is
  `windows/maneuver/planner.rs`.
- **Operations.** A dropdown sets how the impulse is chosen. "Custom", the first and the
  default, sets it by hand. The others work it out with `em_sim::flight::maneuver`: circularize,
  set the apoapsis or periapsis altitude, change the plane, escape the primary, return from a
  moon, transfer to another body about the same primary or about the primary's parent, capture
  at an arrival, match velocity with a body, or match its plane. Each has a paragraph below. Under every
  operation the window shows the impulse's prograde, normal and radial components, its total,
  its time and how long until then, and what the operation changes: both apsides after an apsis
  change (`shape_after`), the inclination to the primary's equator after a plane change, with
  the apsides when "Opposite altitude" is set, the angle turned for Match plane, and the
  distance at the closest approach for Match velocity. Custom shows apsides and inclination.
  Editing a component by hand switches the operation to Custom and keeps the numbers. The
  Draft's impulse is worked out again every frame, so it follows the clock; with no solution the
  window says so and "Save" is disabled.
- **Settings kept on the impulse.** A saved impulse carries the operation and settings it was
  made from, as `em_mission::Goal` on `EventKind::Impulse`, and selecting it shows them again.
  Replay ignores the record. Changing a setting of a selected impulse works the impulse out
  again against the track as it would be without it, and "at periapsis", "at apoapsis" and the
  node places mean the passage nearest the impulse, wherever the clock is. Moving the node or
  its handles in the view makes the impulse Custom and drops the record. Candidates are
  searched for the Draft only. A selected transfer shows its target and keeps its departure
  and arrival; one that kept its flight time is solved again when its "Arrive" side or
  altitude changes.
- **Later impulses follow.** Whenever the log or the draft changes, each impulse with kept
  settings is worked out again, earliest first, against the track the ones before it leave
  (`em_mission::replan`, called from `Missions::replan` before the compile). So raising an
  apoapsis moves a later "circularize at apoapsis" to the new apoapsis. Only the
  impulses at or after the first changed event are done, on the craft that event can reach
  (`replan_after`). While an impulse is being edited or events are being moved, the later
  ones change in the tracks and stay as they
  were in the log, which takes them when the edit is finished: a drag would otherwise replace
  them every frame. A transfer that meets its target exactly keeps its flight time and is solved
  again for the same departure and arrival; a half-ellipse candidate is kept as it was chosen.
  An impulse whose settings have no solution any more is left as it is. Match velocity looks for
  its closest approach from the start of the leg it is on. A craft with a goal that names a changed
  craft is replanned whole, against that craft's body as the last compile left it, so it
  follows one change behind.
- **The Draft in the view.** The Draft's node is drawn on the craft's track in blue with the
  same handles as a selected impulse; pulling one makes the Draft Custom and pins its time. When
  the Draft changes the velocity, the track it would give is drawn in blue from the node on,
  through any change of primary, with the craft's later impulses worked out again. That track is
  compiled apart from the others (`compile_draft_preview`, `presentation/draft_track.rs`): no
  body, timeline row or other craft follows it.
- **Names.** An impulse has an optional name, `name` on `EventKind::Impulse`, edited in the
  "Name" box above its time and shown in the list before its time. Until one is typed the
  box and the list show a default that is not stored: "Maneuver" and the impulse's number
  among the craft's for Custom, and the operation's name for the others, such as "Change
  Apoapsis". A typed name is stored when the impulse is saved, and an emptied box goes back
  to the default.
- **Targets.** The three operations with a target show its name and "Pick in view", which makes
  the next body selected the target and keeps the craft selected, whether it is selected in the
  view or on the timeline. While picking, one click in the view selects a body
  (`camera::picking::SelectOnClick`); otherwise it takes two. A body the craft cannot transfer
  to is ignored and picking goes on. There is no list of targets, because a system may hold
  hundreds of craft. A body picked on the timeline or in a list is the selection for one frame
  before the craft is selected again.
- **Escape.** "Escape" burns along the craft's motion to leave the primary with "Excess
  velocity" left at infinity; 0 is the least burn that leaves. "Max velocity" picks the time in
  the next revolution whose escape is moving along the primary's own motion about its parent
  when it reaches the edge of the primary's sphere, so the craft is faster about the parent than
  the primary is and its far side rises. "Min velocity" leaves the other way and lowers it. The
  primary's velocity and the size of its sphere are read at the time the craft reaches the edge,
  which the conic gives in closed form. The window shows that time after the burn as "Escape
  time", the craft's speed about the parent then as "Velocity after", and the primary's own as
  "Primary" (`em_mission::replan::escape`). An orbit out of the plane the primary moves in comes
  as near that direction as its plane allows. About a body with no parent, and on an orbit that
  is leaving already, there is no solution. The math is `em_sim::flight::maneuver::escape`.
- **Transfer to another planet.** A Transfer can also aim at a body that orbits what the
  craft's primary orbits: Mars from Earth orbit, or one moon from another. The flight is two
  conics. The burn in the parking orbit puts the craft on a hyperbola about the primary, and
  from the edge of the primary's sphere the craft flies a conic about the parent that reaches
  the target's center at the arrival time (`em_mission::planetary::transfer`). The solver
  follows the hyperbola to the edge of the sphere and corrects the velocity at infinity until
  the craft's velocity there is the one the second conic needs, to within 1e-8 m/s, so the
  compiled track enters the target's sphere. A solve that runs out of passes more than
  1e-6 m/s short has no solution. The burn includes the plane change the hyperbola
  needs, and is placed in the revolution after the departure asked for where it is least
  (`em_sim::flight::maneuver::depart`). The plot is the search for these targets. It covers
  one synodic period of departures, at most four revolutions of the slower body, and flights
  from half to one and a half times the half-ellipse between the two orbits. Its cells cost
  the burn plus the speed relative to the target on arrival, with the primary's sphere taken
  as a point. When the plot is complete, up to six of its cells that are cheaper than every
  neighbor become the candidates. A cell on the plot's edge, or beside a cell with no
  transfer, does not become a candidate, because the cost may keep falling past it. This is
  worked out once for a plot; the side and the limits do not change it. Each is first moved
  off its cell to where the same cost is lowest (`em_mission::planetary::refine`): ten
  steps, each fitting the cost's slope and curvature in departure and flight time together
  from six samples around the point, and moving to the fit's lowest point when the cost
  there is lower. The result is then solved in full.
  "Approach within" does not apply, and there is no burn at the target. A craft on an orbit
  with no period has no such transfer. An impulse planned this way keeps its arrival time
  when an earlier change moves the burn.
- **Where a transfer passes the planet.** For a target with mass reached this way, "Arrive"
  is "Before", "Center" or "After", with an altitude for "Before" and "After"
  (`em_mission::Pass`, kept in `Goal::Transfer`). "Center" aims the conic about the parent at
  the target's center. "Before" passes ahead of the target along its motion about the
  parent. The target pulls the craft back, so the craft leaves slower about the parent than
  it arrived. "After" passes behind and leaves faster. The two go around the target in
  opposite directions, so a capture burn at periapsis leaves orbits of opposite sense. With
  a side, the arrival time is the time of closest approach, at the altitude given. The
  solver builds the hyperbola about the target that has that periapsis and the velocity the
  craft arrives with, and ends the conic about the parent where that hyperbola enters the
  target's sphere (`em_mission::planetary::fly`). In the Earth to Mars test the compiled
  track's periapsis is within 1 km of the altitude asked for and its velocity on leaving
  Mars' sphere within 1 m/s of the plan. The window shows the speed at periapsis relative
  to the target as "Periapsis speed", the craft's speed about the parent when it enters the
  target's sphere as "Velocity before" and when it leaves as "Velocity after", and the
  target's own as "Target". Changing the side or the altitude solves the chosen transfer
  again with the same arrival time, for the Draft and for a selected impulse that kept its
  flight time. The plot's costs do not change with the side. An arrival straight along the
  target's motion has no before or after, and has no solution with a side. In the candidate
  table a transfer with a side lists the periapsis distance from the target's center under
  "Miss" and the speed there under "Rel V".
- **Ship parameters.** The Craft window, which places a new craft, has "Engine". With it on,
  the craft has "Dry mass", "Exhaust velocity" and "Thrust" (`em_mission::Propulsion` on
  `EventKind::Deploy`), and the window shows the ΔV the propellant gives and the acceleration
  full and empty. "Mass" is the craft with its propellant. An impulse then spends propellant
  by the rocket equation, and one that would take the craft below its dry mass does not
  apply. A craft with no engine flies impulses for free, as before.
- **Finite burns.** An impulse is instantaneous unless "Finite burn" is ticked in the
  Maneuver window, which a craft with an engine offers. `flown` on `EventKind::Impulse` is
  `Instant`, `Centered` or `FromTime`. A `Centered` impulse is flown as a burn at the
  craft's thrust for the time the rocket equation gives, so the acceleration rises as
  propellant goes. Half the burn is before the impulse's time where the coast it is on
  started early enough, and it starts with that coast otherwise. Its direction is the
  impulse's in the impulse's frame throughout, so a prograde burn turns with the orbit.
  Every planner works the impulse out as instantaneous, and replanning reads the track
  without the impulse's own burn (`replan::track_before`, which finds that burn by the
  event's id), so a ticked impulse keeps its numbers and the track shows what a burn of
  that length does. An event of the same craft inside the burn's span does not apply
  (`NotCoasting`). A 1 km/s prograde burn of 425 s in low Earth orbit reaches an apoapsis a
  little under the instantaneous one. The window shows "Propellant", used and held, and
  "Burn time" for an impulse of a craft with an engine, read from the leg the impulse is
  on (`Leg::propulsion`), so a separated stage with its own engine has them too.
- **Spiral.** "Spiral" takes a time and an altitude and gives the prograde ΔV a slow climb
  to a circle there costs: the difference of the two circular speeds (`maneuver::spiral`,
  `Goal::Spiral`). It needs a craft with an engine and is flown `FromTime`: a burn that
  starts at the impulse's time. The estimate holds when thrust is small beside gravity:
  0.5 N on a tonne from 400 km ends within 3 km of a circle 300 km higher after about 3.7
  days. A stronger engine leaves an ellipse. The template's "Xenon" craft climbs from
  500 km to 2000 km in about ten days.
- **Long burns.** A burn longer than 20,000 seconds steps at 1/300 of a revolution of the
  orbit it is on, and no more than an eighth of the burn or 1% of the time its mass would
  last. It keeps 64 samples a revolution (`em_sim::burn`). A burn that would take more
  than 4,000,000 such steps, judged from its first step, is refused before it is
  integrated: about 2 years in low Earth orbit. The last 16 long burns are kept, up to a million samples
  between them and refusals included, so compiling a mission again while a node is dragged
  does not integrate them again, and a cloned track shares its tables.
- **Burns and spheres.** A burn is integrated about the primary it starts in. It ends at
  the surface, and at the edge of that primary's sphere of influence taken at its widest,
  where the craft coasts on about the next primary. Thrust asked for past that point is
  not flown. A burn that passes through a moon's sphere does not feel the moon.
- **Staging.** A separated craft comes out of its parent's dry mass, and the parent keeps
  its propellant: a stage carries the stages above it as dry mass. `Separate` takes the
  child's own `propulsion`. A child heavier than the parent's dry mass does not apply. A
  craft that docks is all payload to its host: its whole mass, propellant included, joins
  the host's dry mass, so separating it again leaves the host's propellant as it was. A
  host with no engine still has none after a craft with one docks.
- **Return.** "Return" leaves a moon for an orbit about its parent with an apsis at
  "Altitude" above the parent (`Goal::Return`, `em_mission::replan::return_from`). An
  altitude below the moon is the periapsis, and the craft leaves against the moon's motion.
  An altitude above is the apoapsis, and the craft leaves along it. The burn is an Escape
  burn, along the craft's motion, whose velocity at infinity is searched until the orbit
  about the parent has that apsis. That orbit is read where the craft leaves the moon's
  sphere, as the compiler reads it. From low orbit about Luna, the compiled track's
  periapsis is within 1 km of an altitude of 80 km about Earth. Some altitudes have no
  solution. The least burn that leaves Luna against its motion already puts the periapsis
  well below Luna, so nothing between is reached. Along Luna's motion that burn already
  leaves Earth, so no apoapsis above Luna is reached; from Ganymede one is. The plane is the
  parking orbit's. A solve takes about 25 ms, so the window keeps the Draft's answer until
  the track, the altitude or the clock passing the burn makes it stale, and tries an altitude
  with no solution again when the clock has moved 1/32 of the craft's period. Dragging the
  altitude still solves each frame. The window shows
  "Escape time", "Velocity after", "Primary", and the speed at the apsis.
- **Moon to moon.** A Transfer between two moons of one planet is the planetary transfer
  with the moon as the primary. Their spheres are large for the distance flown, so placing
  the flyby's entry takes about 19 rounds between Ganymede and Callisto where Earth to Mars
  takes 3; the solver allows 40.
- **Capture.** "Capture" burns at the periapsis of the next open orbit the craft arrives on,
  into a circle there, or with "Apoapsis" into an orbit that rises to that altitude
  (`Goal::Capture`, `em_sim::flight::maneuver::next_arrival_periapsis`). The Draft finds
  that periapsis from the clock on, through any legs before it, so it can be planned from
  the parking orbit right after a Transfer with "Before" or "After". An arrival is an
  open leg about another body than the leg before it. An open leg that a burn starts is a
  departure, and Capture passes over it even when its periapsis is still ahead, as it is
  after a burn on the way down an eccentric orbit. An arrival that hits the body has no
  periapsis to burn at.
- **Where a node burns.** Circularize and the two apsis changes burn at the next periapsis,
  the next apoapsis, or "At time"; Circularize also at an altitude. For the Draft, "At time" is the clock's time until a
  time is set, as a Julian day or as seconds after the craft's start; "Now" goes back to
  the clock. For a selected impulse it is the impulse's time, and "Now" moves it to the
  clock. A time before the craft's start is moved to the start. Circularizing leaves a
  circle at the altitude the craft has at the burn, which the window shows beside the
  place. Circularize can also burn "At altitude": where the craft next passes that
  altitude above the primary, going up or down, whichever passage is nearer the impulse's
  time (`next_radius_crossing`). An altitude the orbit never passes has no solution, and
  one it only touches at an apsis counts as not passed: use the apsis. An apsis change away from an apsis burns along the direction of motion
  (`set_apsis`), which keeps the flight path angle `gamma`. So an apoapsis has to be at or
  above the craft, and a periapsis below `r cos(gamma)`; anything else has no solution.
- **Plane changes.** "Change plane" turns the orbit's plane about the craft's position, at
  the next ascending or descending node or at the clock's time ("At time"). The angle is
  one of three kinds. "Turn by" is relative: a positive angle tilts the direction of motion
  toward the orbit normal, which raises the inclination at an ascending node, and the nodes
  are on the primary's equator. "Inclination to equator" and "Inclination to ecliptic" are
  absolute: the orbit ends with that inclination to that plane (`set_inclination`), by the
  smaller of the two turns that give it, and the nodes are on that plane. At a node every
  inclination from 0° to 180° exists. Away from one the craft's latitude above the plane is
  the least there is, and an angle outside the range gives the nearest inside it. Choosing
  a kind sets the angle to the one that leaves the orbit as it is. The values show the
  turn, the inclination to the ecliptic and the inclination to the equator after the burn. "Opposite altitude" is the altitude of the
  far side of the orbit after the burn. Unset, it shows that altitude as it is and the orbit
  keeps its shape; set, the burn point becomes an apsis. A plane change that keeps the shape works at any time,
  because it turns the velocity about the craft's position and leaves the speed and the
  climb rate alone. The time decides what the angle does: the new plane always holds the
  burn point, so the angle changes the inclination in full at an equatorial node and only
  moves the node a quarter turn from one. "Match plane with" burns where the
  craft next crosses the target's orbital plane, at whichever of the two crossings costs
  less, and keeps the orbit's shape. For a target going around the other way the craft
  keeps its own direction. The math is `change_plane`, `match_plane` and
  `next_plane_crossing` in `em_sim::flight::maneuver`.
- **Transfer candidates.** "Transfer to" lists candidates (`em_mission::plan::candidates`)
  in a table: time to the maneuver, ΔV, "Miss" (the distance at the closest approach),
  "Rel V" (the relative speed there), total, and a "Use" button that makes that candidate
  the Draft's impulse. A candidate whose departure the clock has passed is not listed. Total
  is the ΔV plus the relative speed. Each numeric column has one unit and
  one decimal, right-aligned in a fixed-width font so the decimal points line up. A dropdown
  above the table orders it by any of the five columns, time first by default. The window
  code is `windows/maneuver/candidates.rs`. Two
  kinds are found. A half-ellipse makes the departure point one apsis and the target's
  distance the other; it meets the target only at the right phase, which recurs once a
  synodic period, so each departure time where its miss is least is a candidate. The search
  covers two synodic periods, or 8 revolutions of the craft for a target with no period,
  and at most 400 revolutions. The other kind is the cheapest Lambert transfer leaving
  within one revolution: both ways round and every count of whole revolutions the time
  allows, up to 8, leaving out any that passes below the primary's surface. Its waiting
  revolutions are not checked against the primary's sphere or a moon's. It meets the target
  exactly, so its approach is 0, and it costs more when the phase is wrong. "Arrive within"
  limits the search to that many days, and "Approach within" keeps the candidates that come
  that near; with it off, a half-ellipse counts when it misses by under 5% of the target's
  distance from the primary. At most 8 candidates are listed; beyond that the costliest
  half-ellipses are dropped. With none, the window says "No candidates.". The
  planner reads the state after any event already at the instant it picks, and looks for an
  apsis on later legs when the current one has none left. An altitude may be negative: the
  craft then ends where it meets the surface.
- **Transfer plot.** Under the candidates, the Draft has a plot of every exact transfer:
  departure time across, flight time up, colored by the departure burn plus the relative speed
  at arrival. The color is the cell's rank among the plot's costs, cheapest dark and costliest
  yellow, so each color covers the same count of cells. Gray has no transfer. It spans every
  candidate, and at least one revolution of departures and half to one and a half times the
  candidates' flight times. The candidates are yellow crosses and the Draft's transfer a red
  one. A click takes the nearest candidate. Dragging the red cross solves the transfer under the
  pointer (`plan::transfer`) each frame. The part the clock has passed is darkened, and the plot
  is made again when a quarter of it has passed. Each of its 96 columns of 48 cells is worked
  out in a task on the compute pool, coarse columns first, and a column not back yet shows the
  nearest one that is. The image comes from `em_plot::Grid`; the code is
  `windows/maneuver/porkchop.rs`.
- **Closest approach.** While an operation with a target is chosen, a cross on the craft's
  track marks where it comes nearest the target, with the distance and the relative speed
  under it. A target that is a craft has a second cross on its own track at the same time.
  The search (`em_mission::plan::closest_approach`) runs from the craft's last impulse, or
  from the clock when that is later, to the end of its track. An endless last leg is
  searched for two revolutions of the craft or the target, whichever is longer. "Match
  velocity with" adds an impulse at that point equal to the relative velocity. The marker is
  `presentation/approach.rs`.
- **Refused impulses.** The list is read from the log, so an impulse that did not apply is
  listed in red and can be selected, moved or deleted. A node is added only on a coast leg,
  and the Draft cannot be saved with no change of velocity.

| Input | Effect |
|---|---|
| Click an impulse mark on the timeline | Edit that impulse. |
| `Enter` | Save the selected impulse. |
| `Delete` | Remove the impulse. |

**Persistence.** Migration 9 adds two tables to the `.em` SQLite file. `mission_events`
holds one row per event: its id and the `em_mission::Event` as JSON. `mission_removed` holds
the removed ids, which a later merge with another copy needs. The app's `serde_json` has
`float_roundtrip` on, so a saved event reads back bit for bit. Tracks and craft bodies are
derived and are not saved. A save includes the node being edited, and finishes the edit once
the file is written. A change to the log, or an edited node, sets the unsaved-changes prompt.

An event with a NaN or infinite number has no JSON form. The editor ignores such input, and
a save of a log that holds one is refused before the old file is replaced. On load, a row
that cannot be read is skipped with a warning and the rest of the file opens.

A loaded file with any event or removed id keeps its own log and does not get the demo. The
demo is not saved until the player changes the log, because its ids are minted on each
machine and two saved copies would show every demo craft twice in a merge. The TOML format
does not store the log.

**Craft window.** `gui/planetarium/windows/deploy.rs` creates a craft and edits where it
starts. The `+` button on the strip drafts a deploy at the clock: about the focused body, or
about the body a focused craft is orbiting, in a circular orbit 5% of the body's radius above
the surface and no lower than 100 km, with its angles measured from the plane the
orientation reference names. The window sets the plane and the name, mass, body, periapsis and
apoapsis altitudes and the orbit's angles, and Now moves the deploy to the clock unless that
is later than one of the craft's other events. It edits the same draft the maneuver editor
uses, so the track follows the edit. A deploy that does not apply shows the reason and is
never logged: Done is disabled, a save leaves it out and leaves it open, and anything else
that finishes the draft drops it. Cancel drops the draft and leaves the log as it was.
Changing the body keeps the altitudes. Clicking a Deploy mark, or Edit in its menu or in the
Event window, opens it again. Deleting a deploy removes the craft's other events with it.

### Undo

Cmd-Z undoes the last edit and Shift-Cmd-Z or Cmd-Y redoes it. Off macOS the keys use Ctrl.
macOS does not take Ctrl, because Left Ctrl is the free camera's descend key. The keys do
nothing while an egui widget has keyboard focus, and a focused text field uses them for its
own undo. The code is `src/gui/planetarium/undo.rs`.

The history covers two kinds of edit:

- **Mission log.** Each change to the log is one edit: a committed draft, an inserted event,
  a deleted event. The entry holds the whole log before and after. An open draft is committed
  before the step is taken, so undo takes it back and redo returns it. A deploy that does not
  apply cannot be committed, so it is canceled instead. Redo does nothing while a draft that
  would change the log is open, because committing it would be a new edit and end redo. An
  entry also holds whether the log was the untouched demo, so undoing back to the demo does
  not make it worth saving.
- **Bodies.** Each change made in the Editor window is one edit holding the body before and
  after: its info, motive, rotation and appearance. All the changes from one drag, or from one
  stay in a text field, are a single edit, and no edit when they end where they began. Craft
  are excluded, because their values come from mission events. The solver's joins and its
  progress are left out of the snapshot, so an undone body is solved again.

The history keeps the newest 100 edits in a ring buffer, lasts for the session and is not
saved. Leaving the universe clears it. Undoing a mission edit restores a log in which the
edit's removed ids are not removed, which breaks the grow-only rule within one session. This
has to be revisited before logs are exchanged between players.

The app has no way to add or delete a body yet. When it does, those need their own entries.

## Not built

| Piece | Notes |
|---|---|
| Timeline editing | Copying or nudging a selection from the keyboard, and scrolling past eight rows. A rectangle reaches only the rows shown. The add menu offers a maneuver and an end only, because the other events have no editor. |
| Maneuver editor, the rest | A `Burn` event of a set duration, separation and docking have no editor. No planner accounts for a burn's length. A planned transfer adds the departure impulse only; Capture or Match velocity is a second node. A planetary transfer has no inclination or periapsis-direction target at arrival, and Return keeps the parking orbit's plane. Nodes cannot be picked in the 3D view. |
| Exchange | Send and merge logs between players. |
| Launch from the surface | `Deploy` places a craft in orbit for now. |
| Incremental compile | A draft edit redoes its family from the family's first event. It only needs the events from the edit's time on. |
| Dependent-event repair | A broken event is reported. Nothing yet proposes a fix. |
| Low-thrust planning | Spiral gives only a circle-to-circle ΔV. No plane change, no eccentricity control, no coast arcs in shadow, and no transfer or capture planned with thrust on. |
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
