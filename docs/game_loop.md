# Exotic Matters game loop

The Exotic Matters game will contain a space program simulator that includes dynamically-designed parts. In order to have a part for your space program, you need a research program and/or procurement process.

Thesis: Unlike Kerbal Space Program, this is a game that involves management, explicit goals, a calendar, and the challenges of procurement. The game currently allows scrubbing back in forth in time almost to an unlimited degree. This feels like savescumming, so there's a different challenge here, and that's fitting mangement timelines together in a tetris-like manner. Tightening up your space program's timeline is the game. So there will be TWO timelines: your planned timeline, and the timeline as it actually plays out, failures and all.

In this way, challenge scenarios will be like a puzzle. Can you come up with a procurement and build timeline that meets the tight schedules? Queue up your program timelines, then let the play out and see how the chips actually fall. Balance risk management with pressure. As it plays out, did your tight build timelines mean testing campaigns were short, leading to a failure? Did you build an extra mission to the schedule in to get the testing done? Did an astronaut die?

Will you land an astroanut on the moon by the end of the decade? Will your probe be ready in time for the Mars transfer window, or will a delay mean a later launch and plutonium half-life means your probe's operating lifetime is shortened? Did your schedule work, or will you have to push two mission objectives onto one mission since one mission had to abort?

Types of parts:
1. Procured. These are shipped with the game, and can be purchased. The contractor has a capability to deliver a certain number per year, at a certain price per part. More complex contracts may come later, but that's the basic idea right now.
2. In-House. These parts are designed in a sub-parts editor. The design is "finalized" for a certain research cost. This represents the research, design, tooling, and training costs for that part pipeline. Then, each part must be built for a certain materials and labor cost, which takes a certain amount of time given the labor hours (which can be boosted to diminishing returns i.e. brooks' law n(n−1)/2 for greater cost where n is number of workers and thus cost and output is effective labor factor).

Essentially, this is the whole management game loop.

The game will be played partially as gantt charts.

For instance, if you wish to create a Mercury project, you might go into the in-house part editor, and create a Capsule archetype part. You choose structural thickness, balancing number of ribs and available materials with strength, choosing fuel type and RCS thrusters, number of tanks in the vehicle, choosing a computer from 3 different vendors, choosing heat shield thickness and material based on what your agency has, etc. You then set up your build pipeline to build 4 in the next year.

Then you need a booster. So you go to the procurement tab and see a list defense contractors with their missile boosters.

Then go to the VAB, and select the parts you've acquired and researched. You might also have a retro pack and separation ring. Put them together and now you have a stack. You can schedule your assemblies based on room available to you, and they're delivered according to their schedules, assuming your parts arrive before your rockets are meant to assemble.

So as the game gets built, most of the things added will be risk factors and time delays. An early version of the game might teleport the rocket to the pad, but a later version takes a full day to roll a rocket out to the pad and back. An early version lets SRBs be reliable, but a later version gives a 1/300 or 1/600 failure rate, increased as costs are cut or timelines are compressed.

Maybe certain contractors will have different engineering cultures, which cause delays or safety issues.

Failure modes are casused by factors that can be mitigated, but not totally eliminated. Examples:
1. An SRB may loose its nozzle skirt and have severely degraded performance
2. One liquid engine may fail or cut out early
3. An electrical bus may short. Did you have enough?
4. A battery may only put out half its specified amps. Did you have redundancies?
5. An engine rated to light n times may light n-1 times. This might incentivise hypergolics

What the final game looks like:
- Capsules, tanks and structures have ribs and skin, with their contents arranged inside
- parts fail according to their structure, shape, and limits, and a primitive simulation
- Collisions at low speeds can break, shear, compress, and crumple structure
- Collisions at high speed use 2d projections of where they meet to find the collision cross-section to destroy parts and create debris - punching holes in things
- Center of mass changes with fuel drain.
- Reaction wheels remember their speed and must be bled off when at high speed
- Tooling means that building an extended stage is cheaper than building a stage with a different diameter
- Omni atennas may be weak. High gain directional antennas have dbi shapes.
- Ground-based arrays are essential for communication. Early programs must place navy ships and stations across the globe.
- Relay satellites may become essential. Phased-array beamformers allow directs without reorientation

The game as built will start as a sandbox, where failure is not really much of a risk at first. Failure means losing funds. But you get a yearly budget. When you meet goals, your budget increases. Later on in development, failures might mean budget cuts, additional pressure, or other consequences.

At first, your budget starts lower, and you get various goals like atmospheric exit, sounding rockets, and so on. Later, the goals become orbit and eventually moon landings.
