//! The planner in the Maneuver window: an operation, where it burns, and the impulse that
//! does it.
//!
//! With no impulse selected the planner works on the Draft, which is in no log and no track
//! until it is saved, so its impulse is worked out again every frame. With one selected, the
//! impulse is in the tracks, and it is worked out again only when a setting changes, against
//! the track as it would be without it.

use bevy::math::DVec3;
use bevy_egui::egui;
use em_foundations::time::{Instant, TimeDelta};
use em_mission::replan::{self, pole, surface_radius, track_before};
use em_mission::{
    BurnFrame, BurnPlace, EscapeWay, Event, EventKind, Goal, Pass, PassSide, PlanePlace, Propulsion, Track, plan,
    planetary,
};
use em_sim::burn;
use em_sim::flight::maneuver;
use em_sim::system::System;

pub(super) use em_mission::replan::Planned;

use super::candidates::{self, duration_text};
use super::porkchop;
use super::{AXIS_COLORS, AXIS_NAMES, Action, ManeuverPanel, REFUSED_COLOR, can_add_node, transfer_targets_from};
use crate::gui::planetarium::{MissionClockMode, format_sim_time_for_mode};
use crate::missions::Missions;
use crate::presentation::{distance_text, speed_text};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Operation {
    /// The impulse is set by hand.
    Custom,
    Circularize,
    ChangeApoapsis,
    ChangePeriapsis,
    ChangePlane,
    Spiral,
    Escape,
    Return,
    Transfer,
    Capture,
    MatchVelocity,
    MatchPlane,
}

impl Operation {
    const ALL: [Self; 12] = [
        Self::Custom,
        Self::Circularize,
        Self::ChangeApoapsis,
        Self::ChangePeriapsis,
        Self::ChangePlane,
        Self::Spiral,
        Self::Escape,
        Self::Return,
        Self::Transfer,
        Self::Capture,
        Self::MatchVelocity,
        Self::MatchPlane,
    ];

    pub(super) fn has_target(self) -> bool {
        matches!(self, Self::Transfer | Self::MatchVelocity | Self::MatchPlane)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Custom => "Custom",
            Self::Circularize => "Circularize",
            Self::ChangeApoapsis => "Change apoapsis",
            Self::ChangePeriapsis => "Change periapsis",
            Self::Transfer => "Transfer to",
            Self::MatchVelocity => "Match velocity with",
            Self::ChangePlane => "Change plane",
            Self::Escape => "Escape",
            Self::Return => "Return",
            Self::Spiral => "Spiral",
            Self::Capture => "Capture",
            Self::MatchPlane => "Match plane with",
        }
    }

    /// The name an impulse made by this operation shows until one is typed. `number` is the
    /// impulse's place among the craft's.
    fn default_name(self, number: usize) -> String {
        match self {
            Self::Custom => format!("Maneuver {number}"),
            Self::Circularize => "Circularize".into(),
            Self::ChangeApoapsis => "Change Apoapsis".into(),
            Self::ChangePeriapsis => "Change Periapsis".into(),
            Self::ChangePlane => "Change Plane".into(),
            Self::Escape => "Escape".into(),
            Self::Return => "Return".into(),
            Self::Spiral => "Spiral".into(),
            Self::Capture => "Capture".into(),
            Self::Transfer => "Transfer".into(),
            Self::MatchVelocity => "Match Velocity".into(),
            Self::MatchPlane => "Match Plane".into(),
        }
    }
}

/// The name the impulse `event` is listed under: its own, or its operation's default.
pub(super) fn shown_name(event: &Event, number: usize) -> String {
    let EventKind::Impulse { goal, name, .. } = &event.kind else { return String::new() };
    name.clone().unwrap_or_else(|| {
        let operation = match goal {
            None => Operation::Custom,
            Some(Goal::Circularize { .. }) => Operation::Circularize,
            Some(Goal::Apoapsis { .. }) => Operation::ChangeApoapsis,
            Some(Goal::Periapsis { .. }) => Operation::ChangePeriapsis,
            Some(Goal::Plane { .. }) => Operation::ChangePlane,
            Some(Goal::Escape { .. }) => Operation::Escape,
            Some(Goal::Return { .. }) => Operation::Return,
            Some(Goal::Spiral { .. }) => Operation::Spiral,
            Some(Goal::Capture { .. }) => Operation::Capture,
            Some(Goal::Transfer { .. }) => Operation::Transfer,
            Some(Goal::MatchVelocity { .. }) => Operation::MatchVelocity,
            Some(Goal::MatchPlane { .. }) => Operation::MatchPlane,
        };
        operation.default_name(number)
    })
}

fn place_label(place: BurnPlace) -> &'static str {
    match place {
        BurnPlace::Periapsis => "At periapsis",
        BurnPlace::Apoapsis => "At apoapsis",
        BurnPlace::Time => "At time",
    }
}

fn pass_label(side: Option<PassSide>) -> &'static str {
    match side {
        Some(PassSide::Before) => "Before",
        None => "Center",
        Some(PassSide::After) => "After",
    }
}

fn escape_way_label(way: EscapeWay) -> &'static str {
    match way {
        EscapeWay::Slowest => "Min velocity",
        EscapeWay::Fastest => "Max velocity",
    }
}

fn plane_place_label(place: PlanePlace) -> &'static str {
    match place {
        PlanePlace::AscendingNode => "At ascending node",
        PlanePlace::DescendingNode => "At descending node",
        PlanePlace::Time => "At time",
    }
}

impl ManeuverPanel {
    /// The settings as the record kept on the impulse they make. `None` for Custom, and
    /// for an operation still missing its target.
    pub(super) fn goal(&self) -> Option<Goal> {
        let target = || self.target.clone();
        Some(match self.operation {
            Operation::Custom => return None,
            Operation::Circularize => Goal::Circularize { at: self.place },
            Operation::ChangeApoapsis => Goal::Apoapsis { at: self.place, altitude_m: self.altitude_km * 1_000.0 },
            Operation::ChangePeriapsis => Goal::Periapsis { at: self.place, altitude_m: self.altitude_km * 1_000.0 },
            Operation::ChangePlane => Goal::Plane {
                at: self.plane_place,
                angle_deg: self.plane_angle_deg,
                opposite_altitude_m: self.opposite_altitude_km.0.then_some(self.opposite_altitude_km.1 * 1_000.0),
            },
            Operation::Escape => Goal::Escape { way: self.escape_way, excess_m_s: self.escape_excess_m_s },
            Operation::Return => Goal::Return { altitude_m: self.return_altitude_km * 1_000.0 },
            Operation::Spiral => Goal::Spiral { altitude_m: self.spiral_altitude_km * 1_000.0 },
            Operation::Capture => Goal::Capture {
                apoapsis_altitude_m: self.capture_apoapsis_km.0.then_some(self.capture_apoapsis_km.1 * 1_000.0),
            },
            Operation::Transfer => Goal::Transfer {
                target: target()?,
                // Only a transfer that meets the target can be worked out again.
                flight_seconds: match self.chosen {
                    Some(chosen) => chosen.timed.then(|| (chosen.arrive - chosen.depart).to_seconds()),
                    None => self.flight_seconds,
                },
                pass: self.pass(),
            },
            Operation::MatchVelocity => Goal::MatchVelocity { target: target()? },
            Operation::MatchPlane => Goal::MatchPlane { target: target()? },
        })
    }

    pub(super) fn pass(&self) -> Option<Pass> {
        self.pass_side.map(|side| Pass { side, altitude_m: self.pass_altitude_km * 1_000.0 })
    }

    /// The Return burn for the panel's altitude, solved again only when what it was solved
    /// for changes or the clock passes the burn.
    fn return_plan(&mut self, view: &View, base: &Base) -> Option<replan::ReturnPlan> {
        let craft = view.track.craft;
        let wanted: ReturnFor =
            (craft, view.missions.track_print(craft), self.return_altitude_km.to_bits(), view.node.map(|node| node.id));
        let retry = view.track.leg_at(view.now).and_then(|leg| leg.period()).map_or(RETURN_RETRY_OPEN_SECONDS, |period| {
            RETURN_RETRY_PERIODS * period.to_seconds()
        });
        let kept = self.returning.as_ref().filter(|(solved_for, solved_at, found)| {
            // A selected impulse is planned against the track before it, whatever the clock.
            let current = view.node.is_some()
                || match found {
                    // The first burn after the clock, unless the clock went back.
                    Some(found) => found.time >= view.now && view.now >= *solved_at,
                    None => (view.now - *solved_at).to_seconds().abs() < retry,
                };
            *solved_for == wanted && current
        });
        if let Some((_, _, found)) = kept {
            return *found;
        }
        let found = replan::return_from(view.system, &base.goal_base(self), self.return_altitude_km * 1_000.0);
        self.returning = Some((wanted, view.now, found));
        found
    }

    /// Show the settings the impulse `event` was made from.
    pub(super) fn load(&mut self, event: &Event) {
        let EventKind::Impulse { goal, name, finite, .. } = &event.kind else { return };
        self.finite = *finite;
        self.at_time = Some(event.time);
        self.name = name.clone();
        (self.chosen, self.flight_seconds, self.picking, self.no_solution) = (None, None, false, false);
        self.operation = match goal {
            None => Operation::Custom,
            Some(Goal::Circularize { at }) => {
                self.place = *at;
                Operation::Circularize
            }
            Some(Goal::Apoapsis { at, altitude_m }) => {
                (self.place, self.altitude_km) = (*at, altitude_m / 1_000.0);
                Operation::ChangeApoapsis
            }
            Some(Goal::Periapsis { at, altitude_m }) => {
                (self.place, self.altitude_km) = (*at, altitude_m / 1_000.0);
                Operation::ChangePeriapsis
            }
            Some(Goal::Plane { at, angle_deg, opposite_altitude_m }) => {
                (self.plane_place, self.plane_angle_deg) = (*at, *angle_deg);
                self.opposite_altitude_km.0 = opposite_altitude_m.is_some();
                if let Some(altitude_m) = opposite_altitude_m {
                    self.opposite_altitude_km.1 = altitude_m / 1_000.0;
                }
                Operation::ChangePlane
            }
            Some(Goal::Escape { way, excess_m_s }) => {
                (self.escape_way, self.escape_excess_m_s) = (*way, *excess_m_s);
                Operation::Escape
            }
            Some(Goal::Spiral { altitude_m }) => {
                self.spiral_altitude_km = altitude_m / 1_000.0;
                Operation::Spiral
            }
            Some(Goal::Return { altitude_m }) => {
                self.return_altitude_km = altitude_m / 1_000.0;
                Operation::Return
            }
            Some(Goal::Capture { apoapsis_altitude_m }) => {
                self.capture_apoapsis_km.0 = apoapsis_altitude_m.is_some();
                if let Some(altitude_m) = apoapsis_altitude_m {
                    self.capture_apoapsis_km.1 = altitude_m / 1_000.0;
                }
                Operation::Capture
            }
            Some(Goal::Transfer { target, flight_seconds, pass }) => {
                self.target = Some(target.clone());
                self.flight_seconds = *flight_seconds;
                self.pass_side = pass.map(|pass| pass.side);
                if let Some(pass) = pass {
                    self.pass_altitude_km = pass.altitude_m / 1_000.0;
                }
                Operation::Transfer
            }
            Some(Goal::MatchVelocity { target }) => {
                self.target = Some(target.clone());
                Operation::MatchVelocity
            }
            Some(Goal::MatchPlane { target }) => {
                self.target = Some(target.clone());
                Operation::MatchPlane
            }
        };
    }

    /// A fresh Draft. The other settings stay as they were left.
    pub(super) fn reset_draft(&mut self) {
        self.operation = Operation::Custom;
        self.custom_delta_v = DVec3::ZERO;
        self.at_time = None;
        self.name = None;
        (self.chosen, self.picking, self.no_solution) = (None, false, false);
    }
}

/// What an impulse is planned against.
pub(super) struct Base<'a> {
    /// The craft's track without the impulse being planned.
    pub track: &'a Track,
    /// Where the search for an apsis or a plane crossing starts.
    pub from: Instant,
    /// When an "At time" operation burns while the panel has no time set.
    pub clock: Instant,
}

impl<'a> Base<'a> {
    /// For the Draft: the track as it is, searched from the clock on.
    pub(super) fn for_draft(track: &'a Track, now: Instant) -> Self {
        Self { track, from: track.start().map_or(now, |start| now.max(start)), clock: now }
    }

    /// For the impulse at `time`, with `before` from [`replan::track_before`].
    fn for_node(before: &'a Track, time: Instant) -> Self {
        Self { track: before, from: replan::Base::for_node(before, time).from, clock: time }
    }

    fn at_time(&self, panel: &ManeuverPanel) -> Instant {
        let time = panel.at_time.unwrap_or(self.clock);
        self.track.start().map_or(time, |start| time.max(start))
    }

    fn goal_base(&self, panel: &ManeuverPanel) -> replan::Base<'a> {
        replan::Base { track: self.track, from: self.from, at_time: self.at_time(panel) }
    }

    fn place_time(&self, panel: &ManeuverPanel) -> Option<Instant> {
        self.goal_base(panel).place_time(panel.place)
    }

    fn plane_change_time(&self, panel: &ManeuverPanel, system: &System) -> Option<Instant> {
        self.goal_base(panel).plane_time(system, panel.plane_place)
    }
}

/// The impulse the panel's operation asks for. `None` when it has no solution, and for
/// Custom and Transfer, which are not worked out from the orbit. `approach` is the closest
/// approach to the panel's target, which Match velocity burns at.
pub(super) fn plan(
    panel: &ManeuverPanel,
    system: &System,
    base: &Base,
    approach: Option<plan::Approach>,
) -> Option<Planned> {
    replan::impulse(system, &base.goal_base(panel), &panel.goal()?, approach)
}

/// What a Return was solved for: the craft, a hash of its track, the altitude's bits, and
/// the selected impulse.
pub(super) type ReturnFor = (em_mission::CraftId, Option<u64>, u64, Option<em_mission::EventId>);

/// What a flyby was solved for: the craft, a hash of its track, the selected impulse, the
/// burn's time, the flight time's bits, the pass and the target.
pub(super) type FlybyFor =
    (em_mission::CraftId, Option<u64>, Option<em_mission::EventId>, Instant, u64, Pass, String);

/// A Return with no solution is tried again when the clock has moved this share of the
/// craft's period, or this long on an orbit with none. The moon moves, and with it what
/// can be reached.
const RETURN_RETRY_PERIODS: f64 = 1.0 / 32.0;
const RETURN_RETRY_OPEN_SECONDS: f64 = 3_600.0;

/// What the planner reads and does not change.
pub(super) struct View<'a> {
    pub missions: &'a Missions,
    pub system: &'a System,
    pub track: &'a Track,
    /// The selected impulse. `None` while the planner works on the Draft.
    pub node: Option<&'a Event>,
    /// The impulse's place among the craft's, from 1. The Draft's is one past the last.
    pub number: usize,
    pub now: Instant,
    /// The closest approach of this craft to the panel's target, on the track as it is.
    pub approach: Option<plan::Approach>,
    pub clock: MissionClockMode,
}

fn altitude_text(system: &System, track: &Track, time: Instant, radius_m: f64) -> String {
    distance_text(radius_m - surface_radius(system, track, time).unwrap_or(0.0))
}

/// The "At time" time, as a Julian day and as seconds after the craft's start. "Now" is the
/// clock: the Draft then follows it, and a selected impulse moves to it.
fn time_fields(ui: &mut egui::Ui, panel: &mut ManeuverPanel, base: &Base, view: &View) {
    let time = base.at_time(panel);
    egui::Grid::new("maneuver_at_time").num_columns(3).show(ui, |ui| {
        ui.label("Time");
        let mut julian_day = time.to_julian_day();
        // A step of about a minute.
        let day = egui::DragValue::new(&mut julian_day).speed(0.0007).fixed_decimals(5).prefix("JD ");
        if ui.add(day).changed() && julian_day.is_finite() {
            panel.at_time = Some(Instant::from_julian_day(julian_day));
        }
        let follows = view.node.is_none() && panel.at_time.is_none();
        if ui.add_enabled(!follows, egui::Button::new("Now")).clicked() {
            panel.at_time = view.node.map(|_| view.now);
        }
        ui.end_row();
        if let Some(start) = base.track.start() {
            ui.label("After start");
            let mut after_start = (time - start).to_seconds();
            let seconds = egui::DragValue::new(&mut after_start).speed(1.0).range(0.0..=f64::MAX).suffix(" s");
            if ui.add(seconds).changed() && after_start.is_finite() {
                panel.at_time = Some(start + TimeDelta::from_seconds(after_start));
            }
            ui.end_row();
        }
    });
}

/// The impulse's components, editable, then its time and what the operation changes about
/// the orbit. Returns the components when one was edited. A typed name goes to the panel.
fn values(
    ui: &mut egui::Ui,
    panel: &mut ManeuverPanel,
    base: &Base,
    view: &View,
    planned: &Planned,
    escape: Option<replan::EscapePlan>,
    flyby: Option<planetary::Flyby>,
    returning: Option<replan::ReturnPlan>,
    propulsion: Option<Propulsion>,
) -> Option<DVec3> {
    let (system, track) = (view.system, base.track);
    let basis = track
        .local_state_at(planned.time)
        .and_then(|(position, velocity)| burn::orbital_basis(position, velocity));
    let delta_v = match planned.frame {
        BurnFrame::Orbital => Some(planned.delta_v),
        BurnFrame::Inertial => basis.map(|basis| basis.transpose() * planned.delta_v),
    };
    let shape = maneuver::shape_after(track, planned.time, planned.delta_v, planned.frame);
    let row = |ui: &mut egui::Ui, name: &str, value: String| {
        ui.label(name);
        ui.label(value);
        ui.end_row();
    };
    let mut edited = None;
    egui::Grid::new("maneuver_values").num_columns(2).show(ui, |ui| {
        if let Some(delta_v) = delta_v {
            let mut wanted = delta_v;
            for axis in 0..3 {
                ui.colored_label(AXIS_COLORS[axis], AXIS_NAMES[axis]);
                ui.add(egui::DragValue::new(&mut wanted[axis]).speed(0.1).suffix(" m/s"));
                ui.end_row();
            }
            if wanted != delta_v && wanted.is_finite() {
                edited = Some(wanted);
            }
        }
        row(ui, "Total", speed_text(planned.delta_v.length()));
        ui.label("Name");
        // The default fills the box but is not kept: only a typed name is.
        let mut name = panel.name.clone().unwrap_or_else(|| panel.operation.default_name(view.number));
        if ui.add(egui::TextEdit::singleline(&mut name).desired_width(140.0)).changed() {
            panel.name = (!name.trim().is_empty()).then_some(name);
        }
        ui.end_row();
        row(ui, "Time", format_sim_time_for_mode(view.clock, planned.time));
        let wait = (planned.time - view.now).to_seconds();
        if wait >= 0.0 {
            row(ui, "In", duration_text(wait));
        } else {
            row(ui, "Ago", duration_text(-wait));
        }
        let Some(shape) = shape else { return };
        let apsides = |ui: &mut egui::Ui| {
            row(ui, "Periapsis", altitude_text(system, track, planned.time, shape.periapsis_m));
            let apoapsis = shape.apoapsis_m.map(|radius| altitude_text(system, track, planned.time, radius));
            row(ui, "Apoapsis", apoapsis.unwrap_or_else(|| "Escapes".into()));
        };
        let inclination = |ui: &mut egui::Ui| {
            if let Some(pole) = pole(system, track, planned.time) {
                row(ui, "Inclination", format!("{:.2}°", shape.normal.angle_between(pole).to_degrees()));
            }
        };
        match panel.operation {
            Operation::Custom => {
                apsides(ui);
                inclination(ui);
            }
            Operation::ChangeApoapsis | Operation::ChangePeriapsis => apsides(ui),
            Operation::ChangePlane => {
                inclination(ui);
                if panel.opposite_altitude_km.0 {
                    apsides(ui);
                }
            }
            Operation::MatchPlane => {
                let before = maneuver::shape_after(track, planned.time, DVec3::ZERO, BurnFrame::Orbital);
                if let Some(before) = before {
                    row(ui, "Turn", format!("{:.2}°", before.normal.angle_between(shape.normal).to_degrees()));
                }
            }
            Operation::MatchVelocity => {
                if let (None, Some(approach)) = (view.node, view.approach) {
                    row(ui, "Miss", distance_text(approach.distance));
                }
            }
            Operation::Escape => {
                if let Some(found) = escape {
                    if let Some(exit) = found.burn.exit {
                        row(ui, "Escape time", duration_text((exit - found.burn.time).to_seconds()));
                    }
                    row(ui, "Velocity after", speed_text(found.velocity_after.length()));
                    row(ui, "Primary", speed_text(found.primary_velocity.length()));
                }
            }
            Operation::Return => {
                if let Some(found) = returning {
                    row(ui, "Escape time", duration_text((found.exit - found.time).to_seconds()));
                    row(ui, "Velocity after", speed_text(found.velocity_after.length()));
                    row(ui, "Primary", speed_text(found.primary_velocity.length()));
                    let name = match found.apsis {
                        maneuver::Apsis::Periapsis => "Periapsis speed",
                        maneuver::Apsis::Apoapsis => "Apoapsis speed",
                    };
                    row(ui, name, speed_text(found.apsis_speed));
                }
            }
            Operation::Transfer => {
                if let Some(flyby) = flyby {
                    row(ui, "Periapsis speed", speed_text(flyby.periapsis_speed));
                    row(ui, "Velocity before", speed_text(flyby.arrival_velocity.length()));
                    row(ui, "Velocity after", speed_text(flyby.exit_velocity.length()));
                    row(ui, "Target", speed_text(flyby.target_velocity.length()));
                }
            }
            Operation::Circularize | Operation::Capture | Operation::Spiral => {}
        }
        // What the burn costs the craft as it is when the burn starts.
        if let (Some(propulsion), Some(leg)) = (propulsion, track.leg_at(planned.time)) {
            let mass = leg.mass_at(planned.time);
            let speed = planned.delta_v.length();
            let (spent, held) = (propulsion.propellant_kg(mass, speed), mass - propulsion.dry_mass_kg);
            row(ui, "Propellant", format!("{spent:.1} of {held:.1} kg"));
            row(ui, "Burn time", duration_text(propulsion.burn_seconds(mass, speed)));
        }
    });
    edited
}

/// The target of an operation that has one: its name, and a way to pick it by selecting
/// it. There is no list, since a system may hold hundreds of craft.
fn target_picker(ui: &mut egui::Ui, panel: &mut ManeuverPanel, system: &System, targets: &[String]) {
    if panel.target.as_ref().is_some_and(|target| !targets.contains(target)) {
        panel.target = None;
    }
    ui.horizontal(|ui| {
        match panel.target.as_deref().map(|id| system.by_name(id).map_or(id, |body| system.info(body).display_name())) {
            Some(name) => ui.strong(name),
            None => ui.weak("No target"),
        };
        ui.toggle_value(&mut panel.picking, "Pick in view");
    });
}

/// The operation's own settings.
fn settings(ui: &mut egui::Ui, panel: &mut ManeuverPanel, base: &Base, view: &View) {
    let (system, track) = (view.system, base.track);
    let place = |ui: &mut egui::Ui, panel: &mut ManeuverPanel| {
        egui::ComboBox::from_id_salt("maneuver_place").selected_text(place_label(panel.place)).show_ui(ui, |ui| {
            for place in [BurnPlace::Periapsis, BurnPlace::Apoapsis, BurnPlace::Time] {
                ui.selectable_value(&mut panel.place, place, place_label(place));
            }
        });
    };
    match panel.operation {
        Operation::Custom => time_fields(ui, panel, base, view),
        Operation::Circularize => {
            ui.horizontal(|ui| {
                place(ui, panel);
                // The altitude there, which is the circle's.
                let radius = base
                    .place_time(panel)
                    .and_then(|time| Some((time, track.local_state_at(time)?.0.length())));
                if let Some((time, radius)) = radius {
                    ui.label(altitude_text(system, track, time, radius));
                }
            });
            if panel.place == BurnPlace::Time {
                time_fields(ui, panel, base, view);
            }
        }
        Operation::ChangeApoapsis | Operation::ChangePeriapsis => {
            place(ui, panel);
            if panel.place == BurnPlace::Time {
                time_fields(ui, panel, base, view);
            }
            let radius_km = surface_radius(system, track, base.from).map_or(0.0, |radius| radius / 1_000.0);
            ui.horizontal(|ui| {
                ui.label("Altitude");
                ui.add(
                    egui::DragValue::new(&mut panel.altitude_km)
                        .speed(10.0)
                        // Down to just above the primary's center.
                        .range(1.0 - radius_km..=f64::MAX)
                        .suffix(" km"),
                );
            });
        }
        Operation::ChangePlane => {
            egui::ComboBox::from_id_salt("maneuver_plane_place")
                .selected_text(plane_place_label(panel.plane_place))
                .show_ui(ui, |ui| {
                    for place in [PlanePlace::AscendingNode, PlanePlace::DescendingNode, PlanePlace::Time] {
                        ui.selectable_value(&mut panel.plane_place, place, plane_place_label(place));
                    }
                });
            if panel.plane_place == PlanePlace::Time {
                time_fields(ui, panel, base, view);
            }
            ui.horizontal(|ui| {
                ui.label("Angle");
                ui.add(egui::DragValue::new(&mut panel.plane_angle_deg).speed(0.1).range(-180.0..=180.0).suffix("°"));
            });
            // Unset, the field shows the far side's altitude as it is at the burn.
            let current_km = base.plane_change_time(panel, system).and_then(|time| {
                let surface = surface_radius(system, track, time)?;
                Some((maneuver::opposite_radius(track, time)? - surface) / 1_000.0)
            });
            if let (false, Some(current_km)) = (panel.opposite_altitude_km.0, current_km) {
                panel.opposite_altitude_km.1 = current_km;
            }
            ui.horizontal(|ui| {
                ui.checkbox(&mut panel.opposite_altitude_km.0, "Opposite altitude");
                ui.add_enabled(
                    panel.opposite_altitude_km.0,
                    egui::DragValue::new(&mut panel.opposite_altitude_km.1).speed(10.0).suffix(" km"),
                );
            });
        }
        Operation::Escape => {
            egui::ComboBox::from_id_salt("maneuver_escape_way")
                .selected_text(escape_way_label(panel.escape_way))
                .show_ui(ui, |ui| {
                    for way in [EscapeWay::Slowest, EscapeWay::Fastest] {
                        ui.selectable_value(&mut panel.escape_way, way, escape_way_label(way));
                    }
                });
            ui.horizontal(|ui| {
                ui.label("Excess velocity");
                ui.add(
                    egui::DragValue::new(&mut panel.escape_excess_m_s)
                        .speed(10.0)
                        .range(0.0..=f64::MAX)
                        .suffix(" m/s"),
                );
            });
        }
        Operation::Spiral => {
            time_fields(ui, panel, base, view);
            ui.horizontal(|ui| {
                ui.label("Altitude");
                let altitude = egui::DragValue::new(&mut panel.spiral_altitude_km).speed(10.0).suffix(" km");
                ui.add(altitude.range(0.0..=f64::MAX));
            });
        }
        Operation::Return => {
            ui.horizontal(|ui| {
                ui.label("Altitude");
                let altitude = egui::DragValue::new(&mut panel.return_altitude_km).speed(10.0).suffix(" km");
                ui.add(altitude.range(0.0..=f64::MAX));
            });
        }
        Operation::Capture => {
            ui.horizontal(|ui| {
                ui.checkbox(&mut panel.capture_apoapsis_km.0, "Apoapsis");
                let altitude = egui::DragValue::new(&mut panel.capture_apoapsis_km.1).speed(10.0).suffix(" km");
                ui.add_enabled(panel.capture_apoapsis_km.0, altitude.range(0.0..=f64::MAX));
            });
        }
        Operation::MatchPlane | Operation::MatchVelocity => {
            target_picker(ui, panel, system, &transfer_targets_from(system, track, base.from, false));
        }
        Operation::Transfer => {
            let before = panel.target.clone();
            target_picker(ui, panel, system, &transfer_targets_from(system, track, base.from, true));
            if panel.target != before {
                (panel.chosen, panel.flight_seconds) = (None, None);
            }
            let beyond = panel
                .target
                .as_ref()
                .and_then(|target| system.by_name(target))
                .filter(|body| planetary::reaches(system, track, *body, base.from) && system.mass(*body) > 0.0);
            if let Some(body) = beyond {
                let pass = panel.pass();
                ui.horizontal(|ui| {
                    ui.label("Arrive");
                    egui::ComboBox::from_id_salt("maneuver_pass").selected_text(pass_label(panel.pass_side)).show_ui(
                        ui,
                        |ui| {
                            for side in [Some(PassSide::Before), None, Some(PassSide::After)] {
                                ui.selectable_value(&mut panel.pass_side, side, pass_label(side));
                            }
                        },
                    );
                    if panel.pass_side.is_some() {
                        let altitude = egui::DragValue::new(&mut panel.pass_altitude_km).speed(10.0).suffix(" km");
                        ui.add(altitude.range(0.0..=f64::MAX));
                    }
                });
                if view.node.is_none() && panel.pass() != pass {
                    // The transfer chosen keeps its arrival and passes the new way.
                    panel.chosen = panel.chosen.and_then(|chosen| {
                        let from = revolution_around(track, chosen.depart).max(view.now);
                        planetary::transfer(system, track, body, from, chosen.arrive, panel.pass())
                    });
                }
            } else {
                panel.pass_side = None;
            }
            // Candidates are searched from the clock on the track as it is, which is the
            // Draft's base. A selected impulse keeps the one it was made from.
            if view.node.is_none() {
                let real = ui.input(|input| input.time);
                panel.find_candidates(view.missions, system, track, view.now, real);
                if let Some(candidate) = candidates::candidate_list(ui, panel, view.now) {
                    panel.chosen = Some(candidate);
                }
                if let Some(candidate) = porkchop::porkchop(ui, panel, view.missions, system, track, view.now) {
                    panel.chosen = Some(candidate);
                }
            }
        }
    }
}

/// The engine and dry mass `craft` was deployed with.
fn craft_propulsion(missions: &Missions, craft: em_mission::CraftId) -> Option<Propulsion> {
    missions.log().for_craft(craft).find_map(|event| match &event.kind {
        EventKind::Deploy { propulsion, .. } => *propulsion,
        _ => None,
    })
}

/// Half a revolution before `burn`, so a search of one revolution from there finds the
/// burn nearest it.
fn revolution_around(track: &Track, burn: Instant) -> Instant {
    track.leg_at(burn).and_then(|leg| Some((burn - leg.period()? * 0.5).max(leg.start))).unwrap_or(burn)
}

/// The flyby a transfer burning at `burn` ends in, when it passes beside a planetary
/// target. Solved again only when what it was solved for changes: between moons a solve
/// takes milliseconds.
fn flyby(panel: &mut ManeuverPanel, view: &View, track: &Track, burn: Instant) -> Option<planetary::Flyby> {
    let Goal::Transfer { target, flight_seconds: Some(flight), pass: Some(pass) } = panel.goal()? else { return None };
    let craft = view.track.craft;
    let print = view.missions.track_print(craft);
    let wanted: FlybyFor = (craft, print, view.node.map(|node| node.id), burn, flight.to_bits(), pass, target);
    if let Some((_, found)) = panel.flyby.as_ref().filter(|(solved_for, _)| *solved_for == wanted) {
        return *found;
    }
    let found = view.system.by_name(&wanted.6).and_then(|body| {
        let arrive = burn + TimeDelta::from_seconds(flight);
        planetary::fly(view.system, track, body, revolution_around(track, burn), arrive, Some(pass))?.1
    });
    panel.flyby = Some((wanted, found));
    found
}

pub(super) fn planner(ui: &mut egui::Ui, panel: &mut ManeuverPanel, view: &View, actions: &mut Vec<Action>) {
    let before_node;
    let base = match view.node {
        Some(node) => {
            before_node = track_before(view.track, node.time);
            // The gizmo moves the impulse too.
            panel.at_time = Some(node.time);
            Base::for_node(&before_node, node.time)
        }
        None => Base::for_draft(view.track, view.now),
    };
    let node_values = view.node.and_then(|node| match &node.kind {
        EventKind::Impulse { delta_v, frame, .. } => Some(Planned { time: node.time, delta_v: *delta_v, frame: *frame }),
        _ => None,
    });
    // A candidate whose departure has passed would put the node in the past.
    if panel.chosen.is_some_and(|chosen| chosen.depart < view.now) {
        panel.chosen = None;
    }
    let draft_planned = |panel: &ManeuverPanel| match panel.operation {
        Operation::Custom => {
            Some(Planned { time: base.at_time(panel), delta_v: panel.custom_delta_v, frame: BurnFrame::Orbital })
        }
        Operation::Transfer => panel.chosen.map(|chosen| Planned {
            time: chosen.depart,
            delta_v: chosen.delta_v,
            frame: BurnFrame::Inertial,
        }),
        _ => plan(panel, view.system, &base, view.approach),
    };

    let before = (panel.operation, panel.goal(), panel.at_time);
    egui::ComboBox::from_id_salt("maneuver_operation")
        .selected_text(panel.operation.label())
        .show_ui(ui, |ui| {
            for operation in Operation::ALL {
                ui.selectable_value(&mut panel.operation, operation, operation.label());
            }
        });
    if panel.operation != before.0 {
        match panel.operation {
            // The burn that moves an apsis most cheaply is at the other one.
            Operation::ChangeApoapsis => panel.place = BurnPlace::Periapsis,
            Operation::ChangePeriapsis => panel.place = BurnPlace::Apoapsis,
            // Custom starts from what the Draft's last operation worked out.
            Operation::Custom => {
                if view.node.is_none() {
                    // The dropdown has changed nothing but the operation so far.
                    let custom = std::mem::replace(&mut panel.operation, before.0);
                    let shown = draft_planned(panel);
                    panel.operation = custom;
                    if let Some(shown) = shown {
                        panel.set_custom(&base, shown);
                    }
                }
            }
            _ => {}
        }
        if !panel.operation.has_target() {
            panel.picking = false;
        }
        (panel.chosen, panel.flight_seconds) = (None, None);
    }
    settings(ui, panel, &base, view);
    let propulsion = craft_propulsion(view.missions, view.track.craft);
    // A spiral is a burn. As an instant change its ΔV gives another orbit.
    if panel.operation == Operation::Spiral {
        if view.node.is_some() && !panel.finite {
            actions.push(Action::Finite(true));
        }
        panel.finite = true;
    } else if propulsion.is_some() {
        let finite = panel.finite;
        ui.checkbox(&mut panel.finite, "Finite burn");
        if view.node.is_some() && panel.finite != finite {
            actions.push(Action::Finite(panel.finite));
        }
    }
    let changed = before != (panel.operation, panel.goal(), panel.at_time);
    let name_before = panel.name.clone();
    // Solved once for the Draft's impulse and for the rows under it.
    let escape = (panel.operation == Operation::Escape)
        .then(|| replan::escape(view.system, &base.goal_base(panel), panel.escape_way, panel.escape_excess_m_s))
        .flatten();

    let returning = (panel.operation == Operation::Return).then(|| panel.return_plan(view, &base)).flatten();

    let planned = match (view.node, node_values) {
        (Some(_), Some(current)) => {
            // A transfer's impulse came from a candidate, which only the Draft can choose.
            // One that kept its flight time can still be solved again, to pass another way.
            if changed && (panel.operation != Operation::Transfer || panel.flight_seconds.is_some()) {
                let rewritten = match panel.operation {
                    Operation::Custom => Some(Planned { time: base.at_time(panel), ..current }),
                    Operation::Return => {
                        returning.map(|found| Planned { time: found.time, delta_v: found.delta_v, frame: BurnFrame::Orbital })
                    }
                    _ => {
                        let approach = panel
                            .goal()
                            .and_then(|goal| replan::approach_for(view.system, &base.goal_base(panel), &goal));
                        plan(panel, view.system, &base, approach)
                    }
                };
                panel.no_solution = rewritten.is_none();
                if let Some(rewritten) = rewritten {
                    // A transfer whose burn moves still arrives when it did.
                    if let Some(flight) = &mut panel.flight_seconds {
                        *flight -= (rewritten.time - current.time).to_seconds();
                    }
                    actions.push(Action::Rewrite(rewritten, panel.goal()));
                }
            }
            Some(current)
        }
        _ if panel.operation == Operation::Escape => {
            escape.map(|found| Planned { time: found.burn.time, delta_v: found.burn.delta_v, frame: BurnFrame::Orbital })
        }
        _ if panel.operation == Operation::Spiral && propulsion.is_none() => None,
        _ if panel.operation == Operation::Return => {
            returning.map(|found| Planned { time: found.time, delta_v: found.delta_v, frame: BurnFrame::Orbital })
        }
        _ => draft_planned(panel),
    };

    if view.node.is_none() {
        panel.draft_node = planned.map(|planned| (view.track.craft, planned, panel.goal(), panel.finite));
    }

    ui.separator();
    let no_solution = match view.node {
        Some(_) => panel.no_solution,
        // A transfer with no candidate chosen is not yet a question with an answer.
        None => planned.is_none() && panel.operation != Operation::Transfer,
    };
    if no_solution {
        ui.colored_label(REFUSED_COLOR, "No solution");
    }
    let flyby = planned.as_ref().and_then(|planned| flyby(panel, view, base.track, planned.time));
    if let Some(planned) = &planned
        && let Some(edited) = values(ui, panel, &base, view, planned, escape, flyby, returning, propulsion)
    {
        match view.node {
            Some(_) => actions.push(Action::DeltaV(edited)),
            None => panel.set_custom(&base, Planned { delta_v: edited, frame: BurnFrame::Orbital, ..*planned }),
        }
        panel.operation = Operation::Custom;
    }

    if view.node.is_some() && panel.name != name_before {
        actions.push(Action::Name(panel.name.clone()));
    }

    ui.horizontal(|ui| match view.node {
        Some(_) => {
            if ui.button("Save").clicked() {
                actions.push(Action::Done);
            }
            if ui.button("Delete").clicked() {
                actions.push(Action::Delete);
            }
        }
        None => {
            let ready = planned.filter(|planned| {
                planned.delta_v != DVec3::ZERO && planned.delta_v.is_finite() && can_add_node(view.track, planned.time)
            });
            if let (true, Some(planned)) = (ui.add_enabled(ready.is_some(), egui::Button::new("Save")).clicked(), ready) {
                actions.push(Action::Save(planned, panel.goal(), panel.name.clone()));
            }
            if ui.button("Clear").clicked() {
                panel.reset_draft();
            }
        }
    });
}

impl ManeuverPanel {
    /// Make `planned` the Draft's Custom impulse.
    fn set_custom(&mut self, base: &Base, planned: Planned) {
        let basis = base
            .track
            .local_state_at(planned.time)
            .and_then(|(position, velocity)| burn::orbital_basis(position, velocity));
        let delta_v = match planned.frame {
            BurnFrame::Orbital => Some(planned.delta_v),
            BurnFrame::Inertial => basis.map(|basis| basis.transpose() * planned.delta_v),
        };
        if let Some(delta_v) = delta_v {
            self.custom_delta_v = delta_v;
            self.at_time = Some(planned.time);
        }
    }
}

#[cfg(test)]
mod tests {
    use em_mission::{CraftId, OrbitElements};
    use em_sim::presets::soi_test;

    use super::*;
    use crate::gui::planetarium::windows::maneuver::new_impulse;
    use crate::missions::recompile;

    /// Return and Capture give goals with the panel's numbers, and an impulse made from
    /// one shows them again.
    #[test]
    fn return_and_capture_keep_their_settings() {
        let made = [
            ManeuverPanel { operation: Operation::Return, return_altitude_km: 120.0, ..Default::default() },
            ManeuverPanel { operation: Operation::Capture, capture_apoapsis_km: (true, 9_000.0), ..Default::default() },
            ManeuverPanel { operation: Operation::Capture, ..Default::default() },
        ];
        let goals = [
            Goal::Return { altitude_m: 120.0e3 },
            Goal::Capture { apoapsis_altitude_m: Some(9_000.0e3) },
            Goal::Capture { apoapsis_altitude_m: None },
        ];
        for (panel, goal) in made.into_iter().zip(goals) {
            assert!(panel.goal() == Some(goal.clone()));
            let event = Event {
                id: em_mission::EventId::new(),
                author: em_mission::AuthorId::from_u128(1),
                craft: CraftId::new(),
                time: Instant::J2000,
                kind: EventKind::Impulse {
                    delta_v: DVec3::X,
                    frame: BurnFrame::Orbital,
                    exhaust_velocity_m_s: None,
                    finite: false,
                    goal: Some(goal.clone()),
                    name: None,
                },
            };
            let mut loaded = ManeuverPanel { capture_apoapsis_km: (true, 1.0), ..Default::default() };
            loaded.load(&event);
            assert!(loaded.operation == panel.operation && loaded.goal() == Some(goal));
            assert_eq!(shown_name(&event, 1), panel.operation.label());
        }
    }

    fn ship() -> (System, Missions, CraftId) {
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
        (system, missions, craft)
    }

    /// "At time" burns at the clock until a time is set, then at that time. The apoapsis
    /// raised there lands at the altitude asked.
    #[test]
    fn an_apsis_change_at_a_set_time_burns_then() {
        let (system, missions, craft) = ship();
        let track = &missions.tracks()[&craft];
        let now = Instant::from_seconds_since_j2000(100.0);
        let base = Base::for_draft(track, now);
        let mut panel = ManeuverPanel {
            operation: Operation::ChangeApoapsis,
            place: BurnPlace::Time,
            altitude_km: 20_000.0,
            ..Default::default()
        };
        assert_eq!(plan(&panel, &system, &base, None).unwrap().time, now);

        let set = Instant::from_seconds_since_j2000(2_000.0);
        panel.at_time = Some(set);
        let planned = plan(&panel, &system, &base, None).unwrap();
        assert_eq!(planned.time, set);
        let shape = maneuver::shape_after(track, set, planned.delta_v, planned.frame).unwrap();
        let wanted = surface_radius(&system, track, set).unwrap() + 20_000.0e3;
        assert!((shape.apoapsis_m.unwrap() - wanted).abs() < 1.0, "{shape:?}");

        // A time before the craft exists is moved to its start.
        panel.at_time = Some(Instant::from_seconds_since_j2000(-50.0));
        assert_eq!(plan(&panel, &system, &base, None).unwrap().time, Instant::J2000);

        // An apoapsis below the craft has no solution.
        panel.altitude_km = 100.0;
        assert_eq!(plan(&panel, &system, &base, None), None);
    }

    #[test]
    fn match_velocity_burns_the_relative_velocity_at_the_closest_approach() {
        let (system, missions, craft) = ship();
        let base = Base::for_draft(&missions.tracks()[&craft], Instant::J2000);
        let panel =
            ManeuverPanel { operation: Operation::MatchVelocity, target: Some("Luna".into()), ..Default::default() };
        assert_eq!(plan(&panel, &system, &base, None), None);
        let approach = plan::Approach {
            time: Instant::from_seconds_since_j2000(500.0),
            distance: 1_000.0,
            relative_velocity: DVec3::new(3.0, -4.0, 0.0),
        };
        let planned = plan(&panel, &system, &base, Some(approach)).unwrap();
        assert_eq!((planned.time, planned.delta_v, planned.frame), (approach.time, approach.relative_velocity, BurnFrame::Inertial));
    }

    /// Each operation's settings come back from the record kept on the impulse.
    #[test]
    fn an_impulses_settings_load_as_they_were_saved() {
        let (_, missions, craft) = ship();
        let settings = [
            ManeuverPanel { operation: Operation::Circularize, place: BurnPlace::Periapsis, ..Default::default() },
            ManeuverPanel {
                operation: Operation::ChangePeriapsis,
                place: BurnPlace::Time,
                altitude_km: 321.0,
                ..Default::default()
            },
            ManeuverPanel {
                operation: Operation::ChangePlane,
                plane_place: PlanePlace::DescendingNode,
                plane_angle_deg: -7.5,
                opposite_altitude_km: (true, 900.0),
                ..Default::default()
            },
            ManeuverPanel {
                operation: Operation::Escape,
                escape_way: EscapeWay::Slowest,
                escape_excess_m_s: 2_500.0,
                ..Default::default()
            },
            ManeuverPanel { operation: Operation::MatchPlane, target: Some("Luna".into()), ..Default::default() },
        ];
        for saved in settings {
            let goal = saved.goal();
            assert!(goal.is_some());
            let mut event = new_impulse(&missions, craft, Instant::from_seconds_since_j2000(60.0), DVec3::X, BurnFrame::Orbital);
            if let EventKind::Impulse { goal: kept, .. } = &mut event.kind {
                *kept = goal.clone();
            }
            let mut panel = ManeuverPanel::default();
            panel.load(&event);
            assert_eq!(panel.goal(), goal);
            assert_eq!(panel.at_time, Some(event.time));
        }
        // An impulse with no record is Custom, and with no name it is listed by number.
        let mut panel = ManeuverPanel { operation: Operation::Circularize, ..Default::default() };
        let mut event = new_impulse(&missions, craft, Instant::J2000, DVec3::X, BurnFrame::Orbital);
        panel.load(&event);
        assert!(panel.operation == Operation::Custom && panel.goal().is_none() && panel.name.is_none());
        assert_eq!(shown_name(&event, 3), "Maneuver 3");
        if let EventKind::Impulse { goal, .. } = &mut event.kind {
            *goal = Some(Goal::Apoapsis { at: BurnPlace::Periapsis, altitude_m: 1.0 });
        }
        assert_eq!(shown_name(&event, 3), "Change Apoapsis");
        if let EventKind::Impulse { name, .. } = &mut event.kind {
            *name = Some("Raise to GEO".into());
        }
        assert_eq!(shown_name(&event, 3), "Raise to GEO");
        panel.load(&event);
        assert_eq!(panel.name.as_deref(), Some("Raise to GEO"));
    }

    /// An impulse at the first apoapsis raised the periapsis. Planned again for a selected
    /// impulse, "at apoapsis" is still that passage with the clock two revolutions on, and
    /// the orbit read is the one before the impulse.
    #[test]
    fn a_selected_impulse_is_planned_against_the_track_without_it() {
        let (mut system, mut missions, craft) = ship();
        let raise = Instant::from_seconds_since_j2000(10.0);
        missions.draft_new(new_impulse(&missions, craft, raise, DVec3::X * 500.0, BurnFrame::Orbital));
        missions.commit_draft();
        recompile(&mut system, &mut missions);
        let panel = ManeuverPanel { operation: Operation::Circularize, ..Default::default() };
        let first = plan(&panel, &system, &Base::for_draft(&missions.tracks()[&craft], raise), None).unwrap();
        missions.draft_new(new_impulse(&missions, craft, first.time, first.delta_v, first.frame));
        missions.commit_draft();
        recompile(&mut system, &mut missions);

        let track = &missions.tracks()[&craft];
        let before = track_before(track, first.time);
        let again = plan(&panel, &system, &Base::for_node(&before, first.time), None).unwrap();
        assert!((again.time - first.time).to_seconds().abs() < 1e-3, "{:?} {:?}", again.time, first.time);
        assert!((again.delta_v - first.delta_v).length() < 1e-6, "{:?} {:?}", again.delta_v, first.delta_v);
        // On the track as it is, the craft is already on the circle.
        let later = first.time + track.legs.last().unwrap().period().unwrap() * 2.0;
        assert!(plan(&panel, &system, &Base::for_draft(track, later), None).is_none_or(|p| p.delta_v.length() < 1e-6));
    }
}
