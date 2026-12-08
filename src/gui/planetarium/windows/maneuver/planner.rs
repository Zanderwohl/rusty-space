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
use em_mission::{BurnFrame, BurnPlace, Event, EventKind, Goal, PlanePlace, Track, plan};
use em_sim::crossing::BodyPath;
use em_sim::flight::maneuver::{self, Apsis};
use em_sim::system::System;
use em_sim::{burn, propagate};

use super::candidates::{self, duration_text};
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
    Transfer,
    MatchVelocity,
    MatchPlane,
}

impl Operation {
    const ALL: [Self; 8] = [
        Self::Custom,
        Self::Circularize,
        Self::ChangeApoapsis,
        Self::ChangePeriapsis,
        Self::ChangePlane,
        Self::Transfer,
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
    fn goal(&self) -> Option<Goal> {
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
            Operation::Transfer => Goal::Transfer { target: target()? },
            Operation::MatchVelocity => Goal::MatchVelocity { target: target()? },
            Operation::MatchPlane => Goal::MatchPlane { target: target()? },
        })
    }

    /// Show the settings the impulse `event` was made from.
    pub(super) fn load(&mut self, event: &Event) {
        let EventKind::Impulse { goal, name, .. } = &event.kind else { return };
        self.at_time = Some(event.time);
        self.name = name.clone();
        (self.chosen, self.picking, self.no_solution) = (None, false, false);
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
            Some(Goal::Transfer { target }) => {
                self.target = Some(target.clone());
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

/// An impulse an operation asks for, before it is an event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Planned {
    pub time: Instant,
    pub delta_v: DVec3,
    pub frame: BurnFrame,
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

    /// For the impulse at `time`, with `before` from [`track_before`]. The search starts half
    /// a revolution earlier, so "at apoapsis" finds the apoapsis passage nearest the impulse
    /// wherever the clock is.
    fn for_node(before: &'a Track, time: Instant) -> Self {
        let from = before.legs.last().map_or(time, |leg| match leg.period() {
            Some(period) => (time - period * 0.5).max(leg.start),
            None => leg.start,
        });
        Self { track: before, from, clock: time }
    }

    fn at_time(&self, panel: &ManeuverPanel) -> Instant {
        let time = panel.at_time.unwrap_or(self.clock);
        self.track.start().map_or(time, |start| time.max(start))
    }

    fn place_time(&self, panel: &ManeuverPanel) -> Option<Instant> {
        match panel.place {
            BurnPlace::Periapsis => maneuver::next_apsis(self.track, self.from, Apsis::Periapsis),
            BurnPlace::Apoapsis => maneuver::next_apsis(self.track, self.from, Apsis::Apoapsis),
            BurnPlace::Time => Some(self.at_time(panel)),
        }
    }

    fn plane_change_time(&self, panel: &ManeuverPanel, system: &System) -> Option<Instant> {
        let ascending = match panel.plane_place {
            PlanePlace::Time => return Some(self.at_time(panel)),
            PlanePlace::AscendingNode => true,
            PlanePlace::DescendingNode => false,
        };
        let pole = pole(system, self.track, self.from)?;
        maneuver::next_plane_crossing(self.track, self.from, pole, Some(ascending)).map(|(time, _)| time)
    }
}

/// `track` as it would be without the impulse at `time`: the legs before it, with the last
/// left to coast on.
fn track_before(track: &Track, time: Instant) -> Track {
    let mut before = track.clone();
    before.path.legs.retain(|leg| leg.start < time);
    if let Some(last) = before.path.legs.last_mut() {
        last.end = None;
    }
    before.path.keyframes.retain(|keyframe| keyframe.time < time);
    before.path.end = None;
    before
}

/// The rotation pole of the primary `track` is about at `time`, in simulation axes.
fn pole(system: &System, track: &Track, time: Instant) -> Option<DVec3> {
    let primary = system.index_of(track.leg_at(time)?.primary)?;
    Some(em_mission::Plane::Equator.to_ecliptic(system, primary) * DVec3::Z)
}

fn surface_radius(system: &System, track: &Track, time: Instant) -> Option<f64> {
    Some(system.radius(system.index_of(track.leg_at(time)?.primary)?))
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
    let track = base.track;
    let orbital = |time: Instant, delta_v: DVec3| Planned { time, delta_v, frame: BurnFrame::Orbital };
    let set_apsis = |apsis: Apsis| {
        let time = base.place_time(panel)?;
        let radius = surface_radius(system, track, time)? + panel.altitude_km * 1_000.0;
        Some(orbital(time, maneuver::set_apsis(track, time, apsis, radius)?))
    };
    match panel.operation {
        Operation::Custom | Operation::Transfer => None,
        Operation::Circularize => {
            let time = base.place_time(panel)?;
            Some(orbital(time, maneuver::circularize(track, time)?))
        }
        Operation::ChangeApoapsis => set_apsis(Apsis::Apoapsis),
        Operation::ChangePeriapsis => set_apsis(Apsis::Periapsis),
        Operation::ChangePlane => {
            let time = base.plane_change_time(panel, system)?;
            let opposite = match panel.opposite_altitude_km {
                (true, altitude_km) => Some(surface_radius(system, track, time)? + altitude_km * 1_000.0),
                (false, _) => None,
            };
            let delta_v = maneuver::change_plane(track, time, panel.plane_angle_deg.to_radians(), opposite)?;
            Some(orbital(time, delta_v))
        }
        Operation::MatchPlane => {
            let from = base.from;
            let target = system.by_name(panel.target.as_deref()?)?;
            let (position, velocity) = propagate::local_state_at(system, target, from)?;
            let mut normal = position.cross(velocity).try_normalize()?;
            // A target going around the other way shares a plane with the craft when their
            // normals are opposite. Turning to its normal would reverse the craft's orbit.
            let (position, velocity) = track.local_state_at(from)?;
            if normal.dot(position.cross(velocity)) < 0.0 {
                normal = -normal;
            }
            // The cheaper of the next crossing each way: the slower one, further out.
            [true, false]
                .into_iter()
                .filter_map(|ascending| {
                    let (time, _) = maneuver::next_plane_crossing(track, from, normal, Some(ascending))?;
                    Some((time, maneuver::match_plane(track, time, normal)?))
                })
                .min_by(|a, b| a.1.length().total_cmp(&b.1.length()))
                .map(|(time, delta_v)| orbital(time, delta_v))
        }
        Operation::MatchVelocity => {
            let approach = approach?;
            can_add_node(track, approach.time).then_some(Planned {
                time: approach.time,
                delta_v: approach.relative_velocity,
                frame: BurnFrame::Inertial,
            })
        }
    }
}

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
fn values(ui: &mut egui::Ui, panel: &mut ManeuverPanel, base: &Base, view: &View, planned: &Planned) -> Option<DVec3> {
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
            Operation::Circularize | Operation::Transfer => {}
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
        Operation::MatchPlane | Operation::MatchVelocity => {
            target_picker(ui, panel, system, &transfer_targets_from(system, track, base.from));
        }
        Operation::Transfer => {
            let before = panel.target.clone();
            target_picker(ui, panel, system, &transfer_targets_from(system, track, base.from));
            if panel.target != before {
                panel.chosen = None;
            }
            // Candidates are searched from the clock on the track as it is, which is the
            // Draft's base. A selected impulse keeps the one it was made from.
            if view.node.is_none() {
                let real = ui.input(|input| input.time);
                panel.find_candidates(view.missions, system, track, view.now, real);
                if let Some(candidate) = candidates::candidate_list(ui, panel, view.now) {
                    panel.chosen = Some(candidate);
                }
            }
        }
    }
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
    let shown_before = draft_planned(panel);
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
                if let (None, Some(shown)) = (view.node, shown_before) {
                    panel.set_custom(&base, shown);
                }
            }
            _ => {}
        }
        if !panel.operation.has_target() {
            panel.picking = false;
        }
        panel.chosen = None;
    }
    settings(ui, panel, &base, view);
    let changed = before != (panel.operation, panel.goal(), panel.at_time);
    let name_before = panel.name.clone();

    let planned = match (view.node, node_values) {
        (Some(_), Some(current)) => {
            // A transfer's impulse came from a candidate, which only the Draft can choose.
            if changed && panel.operation != Operation::Transfer {
                let rewritten = match panel.operation {
                    Operation::Custom => Some(Planned { time: base.at_time(panel), ..current }),
                    Operation::MatchVelocity => {
                        let approach = panel.target.as_deref().and_then(|target| view.system.by_name(target)).and_then(
                            |target| {
                                let target = BodyPath::new(view.system, target);
                                plan::closest_approach(view.system, base.track, &target, base.from)
                            },
                        );
                        plan(panel, view.system, &base, approach)
                    }
                    _ => plan(panel, view.system, &base, None),
                };
                panel.no_solution = rewritten.is_none();
                if let Some(rewritten) = rewritten {
                    actions.push(Action::Rewrite(rewritten, panel.goal()));
                }
            }
            Some(current)
        }
        _ => draft_planned(panel),
    };

    ui.separator();
    let no_solution = match view.node {
        Some(_) => panel.no_solution,
        // A transfer with no candidate chosen is not yet a question with an answer.
        None => planned.is_none() && panel.operation != Operation::Transfer,
    };
    if no_solution {
        ui.colored_label(REFUSED_COLOR, "No solution");
    }
    if let Some(planned) = &planned
        && let Some(edited) = values(ui, panel, &base, view, planned)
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

    fn ship() -> (System, Missions, CraftId) {
        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        let mut missions = Missions::default();
        let craft = CraftId::new();
        missions.insert_event(craft, Instant::J2000, EventKind::Deploy {
            name: "Ship".into(),
            mass_kg: 1000.0,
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
        let panel = ManeuverPanel { operation: Operation::MatchVelocity, ..Default::default() };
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
