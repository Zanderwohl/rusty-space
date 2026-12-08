use bevy_egui::{egui, EguiContexts};
use bevy::prelude::*;
use bevy_egui::egui::Ui;
use crate::sim::world::SimMetrics;
use crate::body::universe::save::ViewSettings;
use crate::foundations::time::JD_SECONDS_PER_JULIAN_DAY;
use crate::gui::menu::UiState;
use crate::gui::settings::{Settings, UiTheme};
use crate::util::format;

pub fn control_window(
    mut contexts: EguiContexts,
    settings: Res<Settings>,
    ui_state: Res<UiState>,
    view_settings: ResMut<ViewSettings>,
    perf_metrics: Res<SimMetrics>,
    mut mission_view: ResMut<crate::missions::MissionView>,
) {
    if !settings.windows.controls {
        return;
    }

    let ctx = contexts.ctx_mut();
    if ctx.is_err() { return; }
    let ctx = ctx.unwrap();
    
    match settings.ui.theme {
        UiTheme::Light => ctx.set_visuals(egui::Visuals::light()),
        UiTheme::Dark => ctx.set_visuals(egui::Visuals::dark()),
    }

    egui::Window::new("Controls")
        .vscroll(true)
        .show(ctx, |ui| {
            planetarium_controls(ui, &ui_state, view_settings, &perf_metrics, &mut mission_view);
    });
}

pub fn planetarium_controls(
    ui: &mut Ui,
    ui_state: &UiState,
    mut view_settings: ResMut<ViewSettings>,
    perf_metrics: &SimMetrics,
    mission_view: &mut crate::missions::MissionView,
) {
    ui.horizontal(|ui| {
        ui.label("File:");
        match &ui_state.current_save {
            None => { ui.label("New Universe"); },
            Some(file) => { ui.label(file.file_name.clone()); }
        }
    });
    ui.label("Press Esc for menu");
    ui.separator();
    // Scale controls
    ui.horizontal(|ui| {
        ui.label("Distance Scale");
        ui.checkbox(&mut view_settings.logarithmic_distance_scale, "Logarithmic");
        if ui.button("-").clicked() { view_settings.distance_scale /= 10.0 }

        ui.label(format::sci_not(view_settings.distance_scale));
        if ui.button("+").clicked() { view_settings.distance_scale *= 10.0 }
    });
    if view_settings.logarithmic_distance_scale {
        ui.add(egui::Slider::new(&mut view_settings.logarithmic_distance_base, 2.0..=30.0)
            .text("Logarithmic Base")
            .step_by(1.0)
        );
    }
    ui.horizontal(|ui| {
        ui.label("Body Scale");
        ui.checkbox(&mut view_settings.logarithmic_body_scale, "Logarithmic");
        if ui.button("-").clicked() { view_settings.body_scale /= 10.0 }
        ui.label(format::sci_not(view_settings.body_scale));
        if ui.button("+").clicked() { view_settings.body_scale *= 10.0 }
    });
    if view_settings.logarithmic_body_scale {
        ui.add(egui::Slider::new(&mut view_settings.logarithmic_body_base, 2.0..=1000.0)
            .text("Logarithmic Base")
            .step_by(1.0)
        );
    }

    // View settings
    ui.separator();
    ui.label("Show/Hide");

    ui.horizontal(|ui| {
        ui.label("Selected");
        ui.checkbox(&mut view_settings.show_selected_labels, "");
        ui.checkbox(&mut view_settings.show_selected_trajectories, "");
    });

    ui.horizontal(|ui| {
        ui.label("All");
        ui.checkbox(&mut view_settings.show_labels, "");
        ui.checkbox(&mut view_settings.show_trajectories, "");
    });

    ui.horizontal(|ui| {
        ui.label("Spheres of Influence");
        ui.checkbox(&mut view_settings.show_spheres_of_influence, "");
        ui.checkbox(&mut view_settings.show_child_spheres_of_influence, "Children");
    });

    ui.checkbox(&mut mission_view.show_would_be, "Would-be craft paths");

    for (tag_name, tag_state) in &mut view_settings.tags {
        ui.horizontal(|ui| {
            ui.label(tag_name);
            ui.checkbox(&mut tag_state.shown, "");
            ui.checkbox(&mut tag_state.trajectory, "");

        });
    }

    // Simulation performance
    ui.separator();
    ui.collapsing("Simulation Performance", |ui| {
        ui.label(format!("Bodies: {}", perf_metrics.bodies));
        ui.label(format!("Integrated: {}", perf_metrics.newtonian_bodies));
        ui.separator();
        if perf_metrics.analytic_jump {
            // Nothing to integrate, so the system jumped straight to the target time.
            ui.label("Fully analytic - evaluated directly");
        } else {
            ui.label(format!("Step: {:.4}s", perf_metrics.step_size_seconds));
            ui.label(format!("Steps last frame: {}", perf_metrics.steps));
        }
        ui.label(format!("Propagation: {:.4} ms", perf_metrics.propagation_ms));

        ui.separator();
        if ui.button("Snapshot").clicked() {
            match toml::to_string_pretty(perf_metrics) {
                Ok(content) => {
                    let timestamp = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| {
                            let secs = d.as_secs();
                            let millis = d.subsec_millis();
                            // Break epoch seconds into date/time components
                            let seconds_per_day = JD_SECONDS_PER_JULIAN_DAY as u64;
                            let days = secs / seconds_per_day;
                            let day_secs = secs % seconds_per_day;
                            let hours = day_secs / 3600;
                            let mins = (day_secs % 3600) / 60;
                            let s = day_secs % 60;
                            // Days since 1970-01-01 to Y-M-D (simplified)
                            let (y, m, d) = epoch_days_to_ymd(days as i64);
                            format!("{y:04}-{m:02}-{d:02}T{hours:02}-{mins:02}-{s:02}.{millis:03}")
                        })
                        .unwrap_or_else(|_| "unknown".to_string());
                    let dir = std::path::Path::new("logs/performance");
                    if let Err(e) = std::fs::create_dir_all(dir) {
                        eprintln!("Failed to create {}: {e}", dir.display());
                    } else if let Err(e) = std::fs::write(dir.join(format!("{timestamp}.toml")), content) {
                        eprintln!("Failed to write snapshot: {e}");
                    }
                }
                Err(e) => eprintln!("Failed to serialize metrics: {e}"),
            }
        }
    });
}

/// Convert days since Unix epoch to (year, month, day).
fn epoch_days_to_ymd(mut days: i64) -> (i64, u32, u32) {
    // Shift to March-based year to simplify leap year handling
    days += 719468; // days from 0000-03-01 to 1970-01-01
    let era = days.div_euclid(146097);
    let doe = days.rem_euclid(146097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}
