//! The Transfer operation's plot: what every transfer costs, by when it departs and how long
//! it flies. The candidates are marked on it, and the Draft's transfer can be picked from
//! them or dragged anywhere.

use std::sync::Arc;

use bevy::tasks::futures::check_ready;
use bevy::tasks::{AsyncComputeTaskPool, Task};
use bevy_egui::egui;
use em_foundations::time::{Instant, TimeDelta};
use em_mission::{CraftId, Pass, Track, install, plan, planetary};
use em_plot::{ColorMap, Grid};
use em_sim::crossing::BodyPath;
use em_sim::system::System;

use super::ManeuverPanel;
use super::candidates::duration_text;
use crate::missions::Missions;

const COLUMNS: usize = 96;
const ROWS: usize = 48;
/// The plot is made again when the clock has passed this share of its departures.
const PASSED_SHARE: f64 = 0.25;
/// For the same craft and target it is made again at most this often, in seconds of real
/// time. A fast clock would otherwise start it over before it is drawn.
const REMAKE_SECONDS: f64 = 1.0;
/// Room past the last candidate's departure, as a share of the span up to it.
const DEPARTURE_MARGIN: f64 = 0.15;
const PLOT_HEIGHT: f32 = 150.0;
/// A press this near the chosen transfer's mark takes hold of it.
const GRAB_PX: f32 = 12.0;

const NO_TRANSFER: em_plot::primitives::Rgba = em_plot::primitives::Rgba::opaque(0.10, 0.10, 0.11);
const CANDIDATE_COLOR: egui::Color32 = egui::Color32::from_rgb(250, 215, 60);
const CHOSEN_COLOR: egui::Color32 = egui::Color32::from_rgb(235, 60, 50);

/// The craft, its target, and a hash of each one's track.
type PlottedFor = (CraftId, String, Option<u64>, Option<u64>);

/// The cost of the transfers on a grid of departure times and flight times. Each column, one
/// departure time, is worked out in a task of its own.
pub(super) struct Field {
    plotted_for: PlottedFor,
    departures: (Instant, Instant),
    /// Seconds.
    flights: (f64, f64),
    /// Meters a second for the departure burn and the arrival's relative speed together.
    /// Column by departure, each from the shortest flight up.
    costs: Vec<Option<f64>>,
    /// Which columns are worked out.
    arrived: [bool; COLUMNS],
    pending: Vec<Task<(usize, Vec<Option<f64>>)>>,
}

impl Field {
    /// Ranges that hold every candidate: the departures from `from` to past the last one,
    /// and at least a revolution; the flights from half the shortest to half again the
    /// longest. `None` with no candidates, which is when the target cannot be reached.
    fn spanning(plotted_for: PlottedFor, track: &Track, from: Instant, candidates: &[plan::Candidate]) -> Option<Self> {
        let flight = |candidate: &plan::Candidate| (candidate.arrive - candidate.depart).to_seconds();
        let shortest = candidates.iter().map(flight).min_by(f64::total_cmp)?;
        let longest = candidates.iter().map(flight).max_by(f64::total_cmp)?;
        let last = candidates.iter().map(|candidate| (candidate.depart - from).to_seconds()).max_by(f64::total_cmp)?;
        let revolution = track.leg_at(from).and_then(|leg| leg.period()).map_or(shortest, |period| period.to_seconds());
        let span = revolution.max(last * (1.0 + DEPARTURE_MARGIN));
        (span > 0.0 && shortest > 0.0).then(|| Self {
            plotted_for,
            departures: (from, from + TimeDelta::from_seconds(span)),
            flights: (0.5 * shortest, 1.5 * longest),
            costs: vec![None; COLUMNS * ROWS],
            arrived: [false; COLUMNS],
            pending: Vec::new(),
        })
    }

    /// The ranges a transfer to another body about the primary's parent is searched over.
    fn over(plotted_for: PlottedFor, window: planetary::Window) -> Self {
        Self {
            plotted_for,
            departures: window.departures,
            flights: (window.flights.0.to_seconds(), window.flights.1.to_seconds()),
            costs: vec![None; COLUMNS * ROWS],
            arrived: [false; COLUMNS],
            pending: Vec::new(),
        }
    }

    fn span_seconds(&self) -> f64 {
        (self.departures.1 - self.departures.0).to_seconds()
    }

    fn holds(&self, candidate: &plan::Candidate) -> bool {
        let flight = (candidate.arrive - candidate.depart).to_seconds();
        (self.departures.0..=self.departures.1).contains(&candidate.depart)
            && (self.flights.0..=self.flights.1).contains(&flight)
    }

    fn arrived(&self) -> usize {
        self.arrived.iter().filter(|arrived| **arrived).count()
    }

    fn cell(&self, column: usize, row: usize) -> (Instant, f64) {
        let fraction = |i: usize, of: usize| i as f64 / (of - 1) as f64;
        (
            self.departures.0 + TimeDelta::from_seconds(self.span_seconds() * fraction(column, COLUMNS)),
            self.flights.0 + (self.flights.1 - self.flights.0) * fraction(row, ROWS),
        )
    }

    /// Start a task for each column. Every 32nd column goes first, then every 16th and so
    /// on, so the whole span is covered coarsely before it is covered finely.
    fn start(&mut self, system: &System, track: &Track) {
        let shared = Arc::new((system.clone(), track.clone(), self.plotted_for.1.clone()));
        let primary = track.leg_at(self.departures.0).map(|leg| leg.primary);
        let mut queued = [false; COLUMNS];
        let mut stride = 32;
        while stride > 0 {
            for column in (0..COLUMNS).step_by(stride).filter(|column| !std::mem::replace(&mut queued[*column], true)) {
                let shared = shared.clone();
                let flights: Vec<f64> = (0..ROWS).map(|row| self.cell(column, row).1).collect();
                let depart = self.cell(column, 0).0;
                self.pending.push(AsyncComputeTaskPool::get().spawn(async move {
                    let (system, track, target) = &*shared;
                    (column, column_costs(system, track, target, primary, depart, &flights))
                }));
            }
            stride /= 2;
        }
    }

    /// Take the columns that have finished. Returns whether any did.
    fn collect(&mut self) -> bool {
        let before = self.pending.len();
        let (costs, arrived) = (&mut self.costs, &mut self.arrived);
        self.pending.retain_mut(|task| match check_ready(task) {
            Some((column, column_costs)) => {
                costs[column * ROWS..(column + 1) * ROWS].copy_from_slice(&column_costs);
                arrived[column] = true;
                false
            }
            None => true,
        });
        self.pending.len() != before
    }

    fn grid(&self) -> Grid<'_> {
        Grid { columns: COLUMNS, rows: ROWS, values: &self.costs }
    }

    /// The costs to draw: a column not worked out yet shows the nearest one that is.
    fn shown(&self) -> Vec<Option<f64>> {
        let mut shown = self.costs.clone();
        for column in (0..COLUMNS).filter(|column| !self.arrived[*column]) {
            let nearest = (0..COLUMNS).filter(|other| self.arrived[*other]).min_by_key(|other| other.abs_diff(column));
            if let Some(nearest) = nearest {
                shown.copy_within(nearest * ROWS..(nearest + 1) * ROWS, column * ROWS);
            }
        }
        shown
    }
}

/// What the transfers leaving at `depart` cost, one for each flight time. `primary` is the
/// body the plot's craft orbits where the plot starts.
fn column_costs(
    system: &System,
    track: &Track,
    target: &str,
    primary: Option<em_sim::id::BodyId>,
    depart: Instant,
    flights: &[f64],
) -> Vec<Option<f64>> {
    let body = system.by_name(target);
    let target = body.map(|body| BodyPath::new(system, body));
    // A departure after the craft has left this primary is about another body.
    let here = track.leg_at(depart).map(|leg| leg.primary) == primary;
    let beyond = body.is_some_and(|body| planetary::reaches(system, track, body, depart));
    flights
        .iter()
        .map(|flight| {
            let target = target.as_ref().filter(|_| here)?;
            let arrive = depart + TimeDelta::from_seconds(*flight);
            if beyond {
                return planetary::cost(system, track, body?, depart, arrive);
            }
            Some(plan::transfer(system, track, depart, target, arrive)?.total_delta_v())
        })
        .collect()
}

/// The plot's field and the image drawn from it.
pub(super) struct Porkchop {
    field: Field,
    /// The image, and how many columns it was made from.
    texture: Option<(egui::TextureHandle, usize)>,
    /// The chosen transfer's mark is held and follows the pointer.
    dragging: bool,
    /// egui's time when the field was made.
    made_at: f64,
    /// A planetary field's cheapest cells, each moved to the departure and arrival between
    /// cells where the cost is lowest. `None` until the field is whole.
    refined: Option<Vec<(Instant, Instant)>>,
    /// Those transfers solved for a pass.
    solved: Option<(Option<Pass>, Vec<plan::Candidate>)>,
}

/// The cheapest cells of a planetary field that become candidates, at most.
const PLOT_CANDIDATES: usize = 6;

/// Where the plot is on screen and what its sides stand for.
struct Axes<'a> {
    rect: egui::Rect,
    field: &'a Field,
}

impl Axes<'_> {
    fn point(&self, depart: Instant, flight: f64) -> egui::Pos2 {
        let field = self.field;
        let across = (depart - field.departures.0).to_seconds() / field.span_seconds();
        let up = (flight - field.flights.0) / (field.flights.1 - field.flights.0);
        egui::pos2(
            self.rect.left() + across as f32 * self.rect.width(),
            self.rect.bottom() - up as f32 * self.rect.height(),
        )
    }

    fn of(&self, candidate: &plan::Candidate) -> egui::Pos2 {
        self.point(candidate.depart, (candidate.arrive - candidate.depart).to_seconds())
    }

    /// The departure and the flight time under `point`, kept inside the plot.
    fn value(&self, point: egui::Pos2) -> (Instant, f64) {
        let field = self.field;
        let across = f64::from(((point.x - self.rect.left()) / self.rect.width()).clamp(0.0, 1.0));
        let up = f64::from(((self.rect.bottom() - point.y) / self.rect.height()).clamp(0.0, 1.0));
        (
            field.departures.0 + TimeDelta::from_seconds(field.span_seconds() * across),
            field.flights.0 + (field.flights.1 - field.flights.0) * up,
        )
    }
}

/// The candidate whose mark is nearest `point`.
fn nearest(axes: &Axes, candidates: &[plan::Candidate], point: egui::Pos2) -> Option<plan::Candidate> {
    candidates
        .iter()
        .copied()
        .min_by(|a, b| axes.of(a).distance_sq(point).total_cmp(&axes.of(b).distance_sq(point)))
}

/// The transfer that departs at `depart` and meets the target `flight` seconds on.
fn exact(
    system: &System,
    track: &Track,
    target: &str,
    depart: Instant,
    flight: f64,
    pass: Option<Pass>,
) -> Option<plan::Candidate> {
    let body = system.by_name(target)?;
    if planetary::reaches(system, track, body, depart) {
        return planetary::transfer(system, track, body, depart, depart + TimeDelta::from_seconds(flight), pass);
    }
    let target = BodyPath::new(system, body);
    let transfer = plan::transfer(system, track, depart, &target, depart + TimeDelta::from_seconds(flight))?;
    Some(plan::Candidate {
        depart: transfer.depart,
        arrive: transfer.arrive,
        delta_v: transfer.departure_delta_v,
        approach: 0.0,
        relative_speed: transfer.arrival_velocity.length(),
        timed: true,
    })
}

fn cross(painter: &egui::Painter, center: egui::Pos2, arm: f32, color: egui::Color32) {
    for (width, color) in [(3.5, egui::Color32::BLACK), (1.5, color)] {
        for along in [egui::vec2(arm, arm), egui::vec2(arm, -arm)] {
            painter.line_segment([center - along, center + along], egui::Stroke::new(width, color));
        }
    }
}

impl ManeuverPanel {
    /// Bring the plot's field up to date with the candidates and take its finished columns.
    fn advance_porkchop(&mut self, missions: &Missions, system: &System, track: &Track, now: Instant, real: f64) {
        let Some(target) = self.target.clone() else {
            self.porkchop = None;
            return;
        };
        let target_track = install::craft_of(&target).and_then(|craft| missions.track_print(craft));
        let wanted: PlottedFor = (track.craft, target, missions.track_print(track.craft), target_track);
        let from = track.start().map_or(now, |start| now.max(start));
        let body = system.by_name(&wanted.1);
        let beyond = body.is_some_and(|body| planetary::reaches(system, track, body, from));
        let ahead: Vec<plan::Candidate> =
            self.candidates.iter().copied().filter(|candidate| candidate.depart >= now).collect();
        let kept = self.porkchop.as_ref().is_some_and(|porkchop| {
            let field = &porkchop.field;
            field.plotted_for == wanted
                && (now - field.departures.0).to_seconds() <= PASSED_SHARE * field.span_seconds()
                // A planetary field is the search itself, and its candidates lie in it.
                && (beyond || ahead.iter().all(|candidate| field.holds(candidate)))
        });
        // A held mark keeps the plot under it.
        let held = self.porkchop.as_ref().is_some_and(|porkchop| {
            porkchop.dragging || (porkchop.field.plotted_for == wanted && real - porkchop.made_at < REMAKE_SECONDS)
        });
        if !kept && !held {
            let field = match body.filter(|_| beyond) {
                Some(body) => planetary::window(system, track, body, now).map(|window| Field::over(wanted, window)),
                None => Field::spanning(wanted, track, from, &ahead),
            };
            self.porkchop = field.map(|mut field| {
                field.start(system, track);
                Porkchop { field, texture: None, dragging: false, made_at: real, refined: None, solved: None }
            });
        }
        let (limits, pass) = (self.limits(), self.pass());
        let Some(porkchop) = &mut self.porkchop else { return };
        porkchop.field.collect();
        let field = &porkchop.field;
        if let (true, Some(body)) = (beyond && field.arrived() == COLUMNS, body) {
            // Each floor of the field, moved off its cell to where the cost is lowest. The
            // pass and the limits do not move it, so it is worked out once for the field.
            let refined = porkchop.refined.get_or_insert_with(|| {
                let spacing = (field.cell(1, 0).0 - field.cell(0, 0).0, field.cell(0, 1).1 - field.cell(0, 0).1);
                let spacing = (spacing.0, TimeDelta::from_seconds(spacing.1));
                planetary::minima(&field.costs, ROWS, PLOT_CANDIDATES)
                    .into_iter()
                    .map(|(column, row)| {
                        let (depart, flight) = field.cell(column, row);
                        let arrive = depart + TimeDelta::from_seconds(flight);
                        planetary::refine(system, track, body, depart.max(from), arrive, spacing, from)
                    })
                    .collect()
            });
            // Then solved with the edge of the primary's sphere in it, again for each pass.
            if porkchop.solved.as_ref().is_none_or(|(solved_for, _)| *solved_for != pass) {
                let solved = refined
                    .iter()
                    .filter_map(|(depart, arrive)| planetary::transfer(system, track, body, *depart, *arrive, pass))
                    .collect();
                porkchop.solved = Some((pass, solved));
            }
            let mut candidates: Vec<plan::Candidate> = porkchop
                .solved
                .iter()
                .flat_map(|(_, solved)| solved.iter().copied())
                .filter(|found| limits.arrive_within.is_none_or(|limit| found.arrive <= from + limit))
                .collect();
            candidates.sort_by(|a, b| a.depart.cmp(&b.depart));
            if self.candidates != candidates {
                self.candidates = candidates;
            }
        }
    }
}

/// Draw the plot. Returns the transfer picked or dragged to this frame.
pub(super) fn porkchop(
    ui: &mut egui::Ui,
    panel: &mut ManeuverPanel,
    missions: &Missions,
    system: &System,
    track: &Track,
    now: Instant,
) -> Option<plan::Candidate> {
    let real = ui.input(|input| input.time);
    panel.advance_porkchop(missions, system, track, now, real);
    let chosen = panel.chosen;
    let ahead: Vec<plan::Candidate> =
        panel.candidates.iter().copied().filter(|candidate| candidate.depart >= now).collect();
    let pass = panel.pass();
    let porkchop = panel.porkchop.as_mut()?;
    let field = &porkchop.field;

    if porkchop.texture.as_ref().is_none_or(|(_, columns)| *columns != field.arrived()) {
        let shown = field.shown();
        // By rank: a few very costly cells would otherwise take most of the colors.
        let ranks = Grid { columns: COLUMNS, rows: ROWS, values: &shown }.ranks();
        let ranks = Grid { columns: COLUMNS, rows: ROWS, values: &ranks };
        let pixels = ranks.rgba8(ColorMap::Viridis, (0.0, 1.0), NO_TRANSFER);
        let image = egui::ColorImage::from_rgba_unmultiplied([COLUMNS, ROWS], pixels.as_flattened());
        match &mut porkchop.texture {
            Some((texture, columns)) => {
                texture.set(image, egui::TextureOptions::LINEAR);
                *columns = field.arrived();
            }
            None => {
                let texture = ui.ctx().load_texture("maneuver_porkchop", image, egui::TextureOptions::LINEAR);
                porkchop.texture = Some((texture, field.arrived()));
            }
        }
    }

    let size = egui::vec2(ui.available_width(), PLOT_HEIGHT);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
    let axes = Axes { rect, field };
    let painter = ui.painter_at(rect);
    if let Some((texture, _)) = &porkchop.texture {
        // The first and last cells are centered on the plot's sides.
        let inset = egui::vec2(0.5 / COLUMNS as f32, 0.5 / ROWS as f32);
        let uv = egui::Rect::from_min_max(inset.to_pos2(), egui::pos2(1.0, 1.0) - inset);
        painter.image(texture.id(), rect, uv, egui::Color32::WHITE);
    }
    let passed = axes.point(now, field.flights.0).x.clamp(rect.left(), rect.right());
    painter.rect_filled(
        egui::Rect::from_min_max(rect.min, egui::pos2(passed, rect.bottom())),
        0.0,
        egui::Color32::from_black_alpha(170),
    );
    for candidate in &ahead {
        cross(&painter, axes.of(candidate), 3.0, CANDIDATE_COLOR);
    }
    if let Some(chosen) = &chosen {
        cross(&painter, axes.of(chosen), 5.0, CHOSEN_COLOR);
    }

    let pointer = response.interact_pointer_pos();
    if response.drag_started() {
        let pressed = ui.input(|input| input.pointer.press_origin());
        porkchop.dragging = matches!((pressed, &chosen), (Some(pressed), Some(chosen)) if pressed.distance(axes.of(chosen)) <= GRAB_PX);
    }
    let mut picked = None;
    if let (true, Some(pointer), Some(target)) = (porkchop.dragging && response.dragged(), pointer, &panel.target) {
        let (depart, flight) = axes.value(pointer);
        picked = exact(system, track, target, depart.max(now), flight, pass);
    }
    // Also when the window was closed with the mark held.
    if !response.dragged() {
        porkchop.dragging = false;
    }
    if let (true, Some(pointer)) = (response.clicked(), pointer) {
        picked = nearest(&axes, &ahead, pointer);
    }

    if let Some(pointer) = response.hover_pos().filter(|_| !porkchop.dragging) {
        let (depart, flight) = axes.value(pointer);
        let across = (depart - field.departures.0).to_seconds() / field.span_seconds();
        let up = (flight - field.flights.0) / (field.flights.1 - field.flights.0);
        let column = (across * (COLUMNS - 1) as f64).round() as usize;
        let cost = field.grid().get(column, (up * (ROWS - 1) as f64).round() as usize);
        // A column not back yet has no cost to read, which is not the same as no transfer.
        let known = field.arrived.get(column).is_some_and(|arrived| *arrived);
        response.on_hover_ui_at_pointer(|ui| {
            egui::Grid::new("maneuver_porkchop_cell").num_columns(2).show(ui, |ui| {
                ui.label("Departs in");
                ui.label(duration_text((depart - now).to_seconds()));
                ui.end_row();
                ui.label("Flight");
                ui.label(duration_text(flight));
                ui.end_row();
                if known {
                    ui.label("Total ΔV");
                    ui.label(cost.map_or("None".to_string(), |cost| format!("{cost:.1} m/s")));
                    ui.end_row();
                }
            });
        });
    }
    ui.horizontal(|ui| {
        ui.weak(format!(
            "Departs in {} to {}",
            duration_text((field.departures.0 - now).to_seconds()),
            duration_text((field.departures.1 - now).to_seconds()),
        ));
    });
    ui.weak(format!("Flight {} to {}", duration_text(field.flights.0), duration_text(field.flights.1)));
    picked
}

#[cfg(test)]
mod tests {
    use bevy::math::DVec3;
    use em_mission::{EventKind, OrbitElements};
    use em_sim::presets::soi_test;

    use super::*;
    use crate::missions::recompile;

    fn parked() -> (System, Missions, CraftId) {
        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        let mut missions = Missions::default();
        let ship = CraftId::new();
        missions.insert_event(ship, Instant::J2000, EventKind::Deploy {
            name: "Ship".into(),
            mass_kg: 1000.0,
            propulsion: None,
            primary: "Earth".into(),
            orbit: OrbitElements::circular(7.0e6, 0.0),
        });
        recompile(&mut system, &mut missions);
        (system, missions, ship)
    }

    fn field_for(system: &System, missions: &Missions, ship: CraftId) -> (Field, Vec<plan::Candidate>) {
        let track = &missions.tracks()[&ship];
        let luna = BodyPath::new(system, system.by_name("Luna").unwrap());
        let found = plan::candidates(system, track, &luna, Instant::J2000, plan::Limits::default());
        let field = Field::spanning((ship, "Luna".into(), None, None), track, Instant::J2000, &found).unwrap();
        (field, found)
    }

    #[test]
    fn the_field_holds_every_candidate_and_its_columns_come_back_from_tasks() {
        let (system, missions, ship) = parked();
        let track = &missions.tracks()[&ship];
        let (mut field, found) = field_for(&system, &missions, ship);
        assert!(!found.is_empty() && found.iter().all(|candidate| field.holds(candidate)), "{found:?}");

        AsyncComputeTaskPool::get_or_init(bevy::tasks::TaskPool::default);
        field.start(&system, track);
        assert_eq!(field.pending.len(), COLUMNS);
        while !field.pending.is_empty() {
            field.collect();
            std::thread::yield_now();
        }
        assert_eq!(field.arrived(), COLUMNS);
        assert_eq!(field.shown(), field.costs);

        // The same numbers as the planner's own grid.
        let luna = BodyPath::new(&system, system.by_name("Luna").unwrap());
        let whole = plan::grid(
            &system,
            track,
            &luna,
            field.departures,
            (TimeDelta::from_seconds(field.flights.0), TimeDelta::from_seconds(field.flights.1)),
            (COLUMNS, ROWS),
        );
        let costs: Vec<Option<f64>> = whole.iter().map(|cell| cell.map(|transfer| transfer.total_delta_v())).collect();
        let differing = field
            .costs
            .iter()
            .zip(&costs)
            .filter(|(a, b)| match (a, b) {
                (Some(a), Some(b)) => (a - b).abs() > 1e-6 * b,
                (None, None) => false,
                _ => true,
            })
            .count();
        assert_eq!(differing, 0);
        assert!(field.grid().range().is_some());
    }

    /// From Earth orbit, Mars is reached by leaving Earth's sphere. The plot covers a
    /// synodic period, and its cheapest cells become the candidates.
    #[test]
    fn a_planetary_target_takes_its_candidates_from_the_plot() {
        let mut system = System::from_contents(&em_sim::presets::solar_system()).expect("the solar system builds");
        let mut missions = Missions::default();
        let ship = CraftId::new();
        missions.insert_event(ship, Instant::J2000, EventKind::Deploy {
            name: "Ship".into(),
            mass_kg: 1000.0,
            propulsion: None,
            primary: "Earth".into(),
            orbit: OrbitElements::circular(7.0e6, 0.0),
        });
        recompile(&mut system, &mut missions);
        let track = &missions.tracks()[&ship];
        AsyncComputeTaskPool::get_or_init(bevy::tasks::TaskPool::default);

        let mut panel = ManeuverPanel {
            operation: super::super::planner::Operation::Transfer,
            target: Some("Mars".into()),
            ..Default::default()
        };
        while !panel.porkchop.as_ref().is_some_and(|porkchop| porkchop.solved.is_some()) {
            panel.advance_porkchop(&missions, &system, track, Instant::J2000, 0.0);
            std::thread::yield_now();
        }
        let field = &panel.porkchop.as_ref().unwrap().field;
        let days = field.span_seconds() / 86_400.0;
        assert!((700.0..860.0).contains(&days), "Earth and Mars line up again every 780 days, not {days}");
        assert!(!panel.candidates.is_empty());
        for candidate in &panel.candidates {
            assert!(field.holds(candidate) && candidate.timed, "{candidate:?}");
            assert!((3_000.0..8_000.0).contains(&candidate.delta_v.length()), "{candidate:?}");
        }
        // Dragged anywhere on the plot, the transfer is solved the same way.
        let (depart, flight) = field.cell(COLUMNS / 3, ROWS / 2);
        let dragged = exact(&system, track, "Mars", depart, flight, None).expect("a transfer exists there");
        assert!(dragged.depart >= depart && dragged.arrive == depart + TimeDelta::from_seconds(flight));
        panel.chosen = Some(dragged);
        let Some(em_mission::Goal::Transfer { flight_seconds: Some(kept), .. }) = panel.goal() else {
            panic!("the transfer keeps its flight time")
        };
        assert!((kept - (dragged.arrive - dragged.depart).to_seconds()).abs() < 1e-6);

        // Passing beside Mars is part of the goal, and comes back when the impulse is loaded.
        (panel.pass_side, panel.pass_altitude_km) = (Some(em_mission::PassSide::After), 350.0);
        let beside = exact(&system, track, "Mars", depart, flight, panel.pass()).expect("a transfer exists there");
        assert!(beside.arrive == dragged.arrive && (beside.delta_v - dragged.delta_v).length() > 1e-3);
        let goal = panel.goal();
        let Some(em_mission::Goal::Transfer { pass: Some(pass), .. }) = &goal else { panic!("the goal has the pass") };
        assert!(pass.side == em_mission::PassSide::After && pass.altitude_m == 350.0e3);
        let mut loaded = ManeuverPanel::default();
        loaded.load(&em_mission::Event {
            id: em_mission::EventId::new(),
            author: em_mission::AuthorId::from_u128(1),
            craft: ship,
            time: beside.depart,
            kind: EventKind::Impulse {
                delta_v: beside.delta_v,
                frame: em_mission::BurnFrame::Inertial,
                exhaust_velocity_m_s: None,
                flown: em_mission::Flown::Instant,
                goal: goal.clone(),
                name: None,
            },
        });
        assert!(loaded.goal() == goal);
    }

    #[test]
    fn a_column_not_worked_out_shows_the_nearest_one_that_is() {
        let (system, missions, ship) = parked();
        let (mut field, _) = field_for(&system, &missions, ship);
        assert!(field.shown().iter().all(Option::is_none));
        for (column, cost) in [(0, 1.0), (32, 2.0)] {
            field.costs[column * ROWS..(column + 1) * ROWS].fill(Some(cost));
            field.arrived[column] = true;
        }
        let shown = field.shown();
        assert_eq!((shown[10 * ROWS], shown[20 * ROWS], shown[95 * ROWS]), (Some(1.0), Some(2.0), Some(2.0)));
    }

    #[test]
    fn a_point_on_the_plot_reads_back_as_its_departure_and_flight() {
        let (system, missions, ship) = parked();
        let (field, found) = field_for(&system, &missions, ship);
        let rect = egui::Rect::from_min_size(egui::pos2(20.0, 40.0), egui::vec2(300.0, 150.0));
        let axes = Axes { rect, field: &field };
        for candidate in &found {
            let (depart, flight) = axes.value(axes.of(candidate));
            let scale = field.span_seconds().max(field.flights.1);
            assert!((depart - candidate.depart).to_seconds().abs() < 1e-4 * scale);
            assert!((flight - (candidate.arrive - candidate.depart).to_seconds()).abs() < 1e-4 * scale);
            assert_eq!(nearest(&axes, &found, axes.of(candidate)), Some(*candidate));
        }
        // Outside the plot reads as its nearest side.
        assert_eq!(axes.value(egui::pos2(0.0, 1_000.0)), (field.departures.0, field.flights.0));
    }

    #[test]
    fn a_dragged_transfer_meets_the_target_and_keeps_its_flight_time() {
        let (system, missions, ship) = parked();
        let track = &missions.tracks()[&ship];
        let depart = Instant::from_seconds_since_j2000(1_500.0);
        let found = exact(&system, track, "Luna", depart, 3.0 * 86_400.0, None).expect("a transfer exists");
        assert_eq!((found.depart, found.approach), (depart, 0.0));
        assert!(found.delta_v != DVec3::ZERO);
        let panel = ManeuverPanel {
            operation: super::super::planner::Operation::Transfer,
            target: Some("Luna".into()),
            chosen: Some(found),
            ..Default::default()
        };
        assert_eq!(
            panel.goal(),
            Some(em_mission::Goal::Transfer { target: "Luna".into(), flight_seconds: Some(3.0 * 86_400.0), pass: None })
        );
    }
}
