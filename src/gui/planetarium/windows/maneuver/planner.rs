//! The planner in the Maneuver window: an operation, where it burns, and the node that
//! would do it. The node's time, cost and resulting orbit are shown before it is created.

use bevy::math::DVec3;
use bevy_egui::egui;
use em_foundations::time::{Instant, TimeDelta};
use em_mission::{BurnFrame, Track, plan};
use em_sim::flight::maneuver::{self, Apsis};
use em_sim::propagate;
use em_sim::system::System;

use super::candidates::{self, duration_text};
use super::{Action, ManeuverPanel, REFUSED_COLOR, can_add_node, transfer_targets_from};
use crate::gui::planetarium::{MissionClockMode, format_sim_time_for_mode};
use crate::missions::Missions;
use crate::presentation::{distance_text, speed_text};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Operation {
    Circularize,
    ChangeApoapsis,
    ChangePeriapsis,
    ChangePlane,
    Transfer,
    MatchVelocity,
    MatchPlane,
}

impl Operation {
    pub(super) const ALL: [Self; 7] = [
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

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Circularize => "Circularize",
            Self::ChangeApoapsis => "Change apoapsis",
            Self::ChangePeriapsis => "Change periapsis",
            Self::Transfer => "Transfer to",
            Self::MatchVelocity => "Match velocity with",
            Self::ChangePlane => "Change plane",
            Self::MatchPlane => "Match plane with",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    Periapsis,
    Apoapsis,
    /// At [`ManeuverPanel::at_time`], or at the clock while that is unset.
    Clock,
}

impl Place {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Periapsis => "At periapsis",
            Self::Apoapsis => "At apoapsis",
            Self::Clock => "At time",
        }
    }
}

/// Where a plane change burns. The nodes are the crossings of the primary's equator.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PlanePlace {
    AscendingNode,
    DescendingNode,
    /// At [`ManeuverPanel::at_time`], or at the clock while that is unset.
    Clock,
}

impl PlanePlace {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::AscendingNode => "At ascending node",
            Self::DescendingNode => "At descending node",
            Self::Clock => "At time",
        }
    }
}

/// The target of an operation that has one: its name, and a way to pick it by selecting
/// it. There is no list, since a system may hold hundreds of craft.
pub(super) fn target_picker(ui: &mut egui::Ui, panel: &mut ManeuverPanel, system: &System, targets: &[String]) {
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

/// A node an operation asks for, before it is an event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Planned {
    pub time: Instant,
    pub delta_v: DVec3,
    pub frame: BurnFrame,
}

/// The clock, or the craft's start when that is later.
fn earliest(track: &Track, now: Instant) -> Instant {
    track.start().map_or(now, |start| now.max(start))
}

/// When an "At time" operation burns.
fn clock_time(panel: &ManeuverPanel, track: &Track, now: Instant) -> Instant {
    let time = panel.at_time.unwrap_or(now);
    track.start().map_or(time, |start| time.max(start))
}

fn place_time(panel: &ManeuverPanel, track: &Track, now: Instant) -> Option<Instant> {
    match panel.place {
        Place::Periapsis => maneuver::next_apsis(track, earliest(track, now), Apsis::Periapsis),
        Place::Apoapsis => maneuver::next_apsis(track, earliest(track, now), Apsis::Apoapsis),
        Place::Clock => Some(clock_time(panel, track, now)),
    }
}

/// The rotation pole of the primary `track` is about at `time`, in simulation axes.
fn pole(system: &System, track: &Track, time: Instant) -> Option<DVec3> {
    let primary = system.index_of(track.leg_at(time)?.primary)?;
    Some(em_mission::Plane::Equator.to_ecliptic(system, primary) * DVec3::Z)
}

fn plane_change_time(panel: &ManeuverPanel, system: &System, track: &Track, now: Instant) -> Option<Instant> {
    let ascending = match panel.plane_place {
        PlanePlace::Clock => return Some(clock_time(panel, track, now)),
        PlanePlace::AscendingNode => true,
        PlanePlace::DescendingNode => false,
    };
    let from = earliest(track, now);
    maneuver::next_plane_crossing(track, from, pole(system, track, from)?, Some(ascending)).map(|(time, _)| time)
}

fn surface_radius(system: &System, track: &Track, time: Instant) -> Option<f64> {
    Some(system.radius(system.index_of(track.leg_at(time)?.primary)?))
}

/// The node the panel's operation asks for. `None` when it has no solution, and for a
/// transfer, whose nodes come from its candidates. `approach` is the closest approach to
/// the panel's target, which Match velocity burns at.
pub(super) fn plan(
    panel: &ManeuverPanel,
    system: &System,
    track: &Track,
    now: Instant,
    approach: Option<plan::Approach>,
) -> Option<Planned> {
    let orbital = |time: Instant, delta_v: DVec3| Planned { time, delta_v, frame: BurnFrame::Orbital };
    let set_apsis = |apsis: Apsis| {
        let time = place_time(panel, track, now)?;
        let radius = surface_radius(system, track, time)? + panel.altitude_km * 1_000.0;
        Some(orbital(time, maneuver::set_apsis(track, time, apsis, radius)?))
    };
    match panel.operation {
        Operation::Circularize => {
            let time = place_time(panel, track, now)?;
            Some(orbital(time, maneuver::circularize(track, time)?))
        }
        Operation::ChangeApoapsis => set_apsis(Apsis::Apoapsis),
        Operation::ChangePeriapsis => set_apsis(Apsis::Periapsis),
        Operation::ChangePlane => {
            let time = plane_change_time(panel, system, track, now)?;
            let opposite = match panel.opposite_altitude_km {
                (true, altitude_km) => Some(surface_radius(system, track, time)? + altitude_km * 1_000.0),
                (false, _) => None,
            };
            let delta_v = maneuver::change_plane(track, time, panel.plane_angle_deg.to_radians(), opposite)?;
            Some(orbital(time, delta_v))
        }
        Operation::MatchPlane => {
            let from = earliest(track, now);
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
        Operation::Transfer => None,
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
    pub now: Instant,
    /// The closest approach of this craft to the panel's target.
    pub approach: Option<plan::Approach>,
    pub clock: MissionClockMode,
}

fn altitude_text(system: &System, track: &Track, time: Instant, radius_m: f64) -> String {
    distance_text(radius_m - surface_radius(system, track, time).unwrap_or(0.0))
}

/// The time an "At time" operation burns at, as a Julian day and as seconds after the
/// craft's start. Editing either stops the time from following the clock.
fn time_fields(ui: &mut egui::Ui, panel: &mut ManeuverPanel, track: &Track, now: Instant) {
    let time = clock_time(panel, track, now);
    egui::Grid::new("maneuver_at_time").num_columns(3).show(ui, |ui| {
        ui.label("Time");
        let mut julian_day = time.to_julian_day();
        // A step of about a minute.
        let day = egui::DragValue::new(&mut julian_day).speed(0.0007).fixed_decimals(5).prefix("JD ");
        if ui.add(day).changed() && julian_day.is_finite() {
            panel.at_time = Some(Instant::from_julian_day(julian_day));
        }
        if ui.add_enabled(panel.at_time.is_some(), egui::Button::new("Now")).clicked() {
            panel.at_time = None;
        }
        ui.end_row();
        if let Some(start) = track.start() {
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

/// The planned node's time and cost, and what the operation changes about the orbit.
fn preview(ui: &mut egui::Ui, panel: &ManeuverPanel, view: &View, planned: &Planned) {
    let View { system, track, now, .. } = *view;
    let shape = maneuver::shape_after(track, planned.time, planned.delta_v, planned.frame);
    let row = |ui: &mut egui::Ui, name: &str, value: String| {
        ui.label(name);
        ui.label(value);
        ui.end_row();
    };
    egui::Grid::new("maneuver_preview").num_columns(2).show(ui, |ui| {
        row(ui, "Time", format_sim_time_for_mode(view.clock, planned.time));
        let wait = (planned.time - now).to_seconds();
        if wait >= 0.0 {
            row(ui, "In", duration_text(wait));
        } else {
            row(ui, "Ago", duration_text(-wait));
        }
        row(ui, "ΔV", speed_text(planned.delta_v.length()));
        let Some(shape) = shape else { return };
        let apsides = |ui: &mut egui::Ui| {
            row(ui, "Periapsis", altitude_text(system, track, planned.time, shape.periapsis_m));
            let apoapsis = shape.apoapsis_m.map(|radius| altitude_text(system, track, planned.time, radius));
            row(ui, "Apoapsis", apoapsis.unwrap_or_else(|| "Escapes".into()));
        };
        match panel.operation {
            Operation::ChangeApoapsis | Operation::ChangePeriapsis => apsides(ui),
            Operation::ChangePlane => {
                if let Some(pole) = pole(system, track, planned.time) {
                    row(ui, "Inclination", format!("{:.2}°", shape.normal.angle_between(pole).to_degrees()));
                }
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
                if let Some(approach) = view.approach {
                    row(ui, "Miss", distance_text(approach.distance));
                }
            }
            Operation::Circularize | Operation::Transfer => {}
        }
    });
}

pub(super) fn planner(ui: &mut egui::Ui, panel: &mut ManeuverPanel, view: &View, actions: &mut Vec<Action>) {
    let View { missions, system, track, now, .. } = *view;
    let before = panel.operation;
    egui::ComboBox::from_id_salt("maneuver_operation")
        .selected_text(panel.operation.label())
        .show_ui(ui, |ui| {
            for operation in Operation::ALL {
                ui.selectable_value(&mut panel.operation, operation, operation.label());
            }
        });
    if panel.operation != before {
        // The burn that moves an apsis most cheaply is at the other one.
        match panel.operation {
            Operation::ChangeApoapsis => panel.place = Place::Periapsis,
            Operation::ChangePeriapsis => panel.place = Place::Apoapsis,
            _ => {}
        }
        if !panel.operation.has_target() {
            panel.picking = false;
        }
    }

    let place = |ui: &mut egui::Ui, panel: &mut ManeuverPanel| {
        egui::ComboBox::from_id_salt("maneuver_place").selected_text(panel.place.label()).show_ui(ui, |ui| {
            for place in [Place::Periapsis, Place::Apoapsis, Place::Clock] {
                ui.selectable_value(&mut panel.place, place, place.label());
            }
        });
    };
    match panel.operation {
        Operation::Circularize => {
            ui.horizontal(|ui| {
                place(ui, panel);
                // The altitude there, which is the circle's.
                let radius = place_time(panel, track, now)
                    .and_then(|time| Some((time, track.local_state_at(time)?.0.length())));
                if let Some((time, radius)) = radius {
                    ui.label(altitude_text(system, track, time, radius));
                }
            });
            if panel.place == Place::Clock {
                time_fields(ui, panel, track, now);
            }
        }
        Operation::ChangeApoapsis | Operation::ChangePeriapsis => {
            place(ui, panel);
            if panel.place == Place::Clock {
                time_fields(ui, panel, track, now);
            }
            let radius_km = surface_radius(system, track, earliest(track, now)).map_or(0.0, |radius| radius / 1_000.0);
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
                .selected_text(panel.plane_place.label())
                .show_ui(ui, |ui| {
                    for place in [PlanePlace::AscendingNode, PlanePlace::DescendingNode, PlanePlace::Clock] {
                        ui.selectable_value(&mut panel.plane_place, place, place.label());
                    }
                });
            if panel.plane_place == PlanePlace::Clock {
                time_fields(ui, panel, track, now);
            }
            ui.horizontal(|ui| {
                ui.label("Angle");
                ui.add(egui::DragValue::new(&mut panel.plane_angle_deg).speed(0.1).range(-180.0..=180.0).suffix("°"));
            });
            // Unset, the field shows the far side's altitude as it is at the burn.
            let current_km = plane_change_time(panel, system, track, now).and_then(|time| {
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
            target_picker(ui, panel, system, &transfer_targets_from(system, track, now));
        }
        Operation::Transfer => {
            target_picker(ui, panel, system, &transfer_targets_from(system, track, now));
            let real = ui.input(|input| input.time);
            panel.find_candidates(missions, system, track, now, real);
            candidates::candidate_list(ui, panel, now, actions);
            // A transfer is made by choosing one of its candidates.
            return;
        }
    }

    let planned = plan(panel, system, track, now, view.approach);
    match &planned {
        Some(planned) => preview(ui, panel, view, planned),
        None => {
            ui.colored_label(REFUSED_COLOR, "No solution");
        }
    }
    if let (true, Some(planned)) = (ui.add_enabled(planned.is_some(), egui::Button::new("Create node")).clicked(), planned) {
        actions.push(Action::Plan(planned));
    }
}

#[cfg(test)]
mod tests {
    use em_mission::{CraftId, EventKind, OrbitElements};
    use em_sim::presets::soi_test;

    use super::*;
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
    /// raised there, from a point that is no apsis of the new orbit's making, lands at the
    /// altitude asked.
    #[test]
    fn an_apsis_change_at_a_set_time_burns_then() {
        let (system, missions, craft) = ship();
        let track = &missions.tracks()[&craft];
        let now = Instant::from_seconds_since_j2000(100.0);
        let mut panel = ManeuverPanel {
            operation: Operation::ChangeApoapsis,
            place: Place::Clock,
            altitude_km: 20_000.0,
            ..Default::default()
        };
        assert_eq!(plan(&panel, &system, track, now, None).unwrap().time, now);

        let set = Instant::from_seconds_since_j2000(2_000.0);
        panel.at_time = Some(set);
        let planned = plan(&panel, &system, track, now, None).unwrap();
        assert_eq!(planned.time, set);
        let shape = maneuver::shape_after(track, set, planned.delta_v, planned.frame).unwrap();
        let wanted = surface_radius(&system, track, set).unwrap() + 20_000.0e3;
        assert!((shape.apoapsis_m.unwrap() - wanted).abs() < 1.0, "{shape:?}");

        // A time before the craft exists is moved to its start.
        panel.at_time = Some(Instant::from_seconds_since_j2000(-50.0));
        assert_eq!(plan(&panel, &system, track, now, None).unwrap().time, Instant::J2000);

        // An apoapsis below the craft has no solution.
        panel.altitude_km = 100.0;
        assert_eq!(plan(&panel, &system, track, now, None), None);
    }

    #[test]
    fn match_velocity_burns_the_relative_velocity_at_the_closest_approach() {
        let (system, missions, craft) = ship();
        let track = &missions.tracks()[&craft];
        let panel = ManeuverPanel { operation: Operation::MatchVelocity, ..Default::default() };
        assert_eq!(plan(&panel, &system, track, Instant::J2000, None), None);
        let approach = plan::Approach {
            time: Instant::from_seconds_since_j2000(500.0),
            distance: 1_000.0,
            relative_velocity: DVec3::new(3.0, -4.0, 0.0),
        };
        let planned = plan(&panel, &system, track, Instant::J2000, Some(approach)).unwrap();
        assert_eq!((planned.time, planned.delta_v, planned.frame), (approach.time, approach.relative_velocity, BurnFrame::Inertial));
    }
}
