//! The planner's fields for the chosen operation.

use super::*;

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
pub(super) fn settings(ui: &mut egui::Ui, panel: &mut ManeuverPanel, base: &Base, view: &View) {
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
                // The altitude at the place chosen so far, which is the circle's.
                let there = base.place_time(panel, system).and_then(|time| {
                    Some(track.local_state_at(time)?.0.length() - surface_radius(system, track, time)?)
                });
                egui::ComboBox::from_id_salt("maneuver_place").selected_text(place_label(panel.place)).show_ui(ui, |ui| {
                    for place in [BurnPlace::Periapsis, BurnPlace::Apoapsis, BurnPlace::Time] {
                        ui.selectable_value(&mut panel.place, place, place_label(place));
                    }
                    let at_altitude = matches!(panel.place, BurnPlace::Altitude { .. });
                    // Starts at the altitude of the place it replaces, which the craft passes.
                    let place = BurnPlace::Altitude { altitude_m: there.unwrap_or(0.0) };
                    if ui.selectable_label(at_altitude, place_label(place)).clicked() && !at_altitude {
                        panel.place = place;
                    }
                });
                match &mut panel.place {
                    BurnPlace::Altitude { altitude_m } => {
                        let mut km = *altitude_m / 1_000.0;
                        if ui.add(egui::DragValue::new(&mut km).speed(10.0).suffix(" km")).changed() && km.is_finite() {
                            *altitude_m = km * 1_000.0;
                        }
                    }
                    _ => {
                        if let Some(there) = there {
                            ui.label(distance_text(there));
                        }
                    }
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
            let label = |to: Option<Plane>| match to {
                None => "Turn by",
                Some(Plane::Ecliptic) => "Inclination to ecliptic",
                Some(_) => "Inclination to equator",
            };
            let was = panel.inclination_to;
            ui.horizontal(|ui| {
                egui::ComboBox::from_id_salt("maneuver_plane_angle")
                    .selected_text(label(panel.inclination_to))
                    .show_ui(ui, |ui| {
                        for to in [None, Some(Plane::Equator), Some(Plane::Ecliptic)] {
                            ui.selectable_value(&mut panel.inclination_to, to, label(to));
                        }
                    });
                let range = if panel.inclination_to.is_some() { 0.0..=180.0 } else { -180.0..=180.0 };
                ui.add(egui::DragValue::new(&mut panel.plane_angle_deg).speed(0.1).range(range).suffix("°"));
            });
            // The new kind of angle starts at the one that leaves the orbit as it is.
            if panel.inclination_to != was {
                let current = panel.inclination_to.and_then(|plane| {
                    let time = base.plane_change_time(panel, system)?;
                    let orbit = maneuver::shape_after(track, time, DVec3::ZERO, BurnFrame::Orbital)?;
                    Some(orbit.normal.angle_between(replan::pole_of(system, track, time, plane)?).to_degrees())
                });
                panel.plane_angle_deg = current.unwrap_or(0.0);
            }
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
