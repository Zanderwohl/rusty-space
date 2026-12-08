use bevy::prelude::*;
use bevy_egui::{egui, EguiContexts};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};

use crate::foundations::time::{Instant, TimeDelta};
use crate::gui::settings::Settings;
use crate::gui::style::vfd;
use crate::sim::SimTime;
use crate::sim::world::SimSystem;
use crate::util::format::format_duration;

const UNIX_EPOCH_AT_J2000_UTC: f64 = 946_728_000.0;
const SIDECAR_GAP: f32 = 8.0;
const SIDECAR_WIDTH: f32 = 176.0;
const SIDECAR_BUTTON_WIDTH: f32 = 26.0;
const THROTTLE_ARROW_COUNT: usize = 8;
const THROTTLE_ARROW_WIDTH_SCALE: f32 = 0.8;
const THROTTLE_ARROW_HEIGHT_SCALE: f32 = 0.6;
const THROTTLE_GROUP_PAD_X: f32 = 6.0;
const THROTTLE_MATCH_RATIO: f64 = 0.95;
const THROTTLE_ARROWS_REGION_RATIO: f32 = 0.62;
/// Dragging the readout one pixel moves the clock this many seconds of play at the
/// current speed, so the scrub is as coarse as the throttle.
const SCRUB_PLAY_SECONDS_PER_PIXEL: f64 = 0.02;
/// Slowest speed the scrub is scaled by, so a pixel always moves the readout.
const MIN_SCRUB_SPEED: f64 = 60.0;
const MIN_SCRUB_SPEED_JULIAN_DAY: f64 = 43_200.0;

const THROTTLE_SPEEDS: [f64; THROTTLE_ARROW_COUNT] = [
    1.0,      // 1 s/s
    10.0,     // 10 s/s
    60.0,     // 1 min/s
    3600.0,    // 1 hour/s
    86400.0,   // 1 day/s
    604800.0,  // 1 week/s
    2592000.0, // 1 month/s
    31536000.0, // 1 year/s
];

#[derive(Default, Clone, Copy, PartialEq)]
pub enum MissionClockMode {
    JulianDay,
    #[default]
    Utc,
    Met,
}

impl MissionClockMode {
    pub fn cycle(&mut self) {
        *self = match self {
            Self::JulianDay => Self::Utc,
            Self::Utc => Self::Met,
            Self::Met => Self::JulianDay,
        };
    }
}

#[derive(Resource, Default, Clone, Copy)]
pub struct MissionClockSettings {
    pub mode: MissionClockMode,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TimeThrottleLevel {
    Level1,
    Level2,
    Level3,
    Level4,
    Level5,
    Level6,
    Level7,
    Level8,
    #[default]
    Other,
}

impl TimeThrottleLevel {
    fn to_speed(self) -> Option<f64> {
        match self {
            Self::Level1 => Some(THROTTLE_SPEEDS[0]),
            Self::Level2 => Some(THROTTLE_SPEEDS[1]),
            Self::Level3 => Some(THROTTLE_SPEEDS[2]),
            Self::Level4 => Some(THROTTLE_SPEEDS[3]),
            Self::Level5 => Some(THROTTLE_SPEEDS[4]),
            Self::Level6 => Some(THROTTLE_SPEEDS[5]),
            Self::Level7 => Some(THROTTLE_SPEEDS[6]),
            Self::Level8 => Some(THROTTLE_SPEEDS[7]),
            Self::Other => None,
        }
    }

    fn active_count(self) -> usize {
        match self {
            Self::Level1 => 1,
            Self::Level2 => 2,
            Self::Level3 => 3,
            Self::Level4 => 4,
            Self::Level5 => 5,
            Self::Level6 => 6,
            Self::Level7 => 7,
            Self::Level8 => 8,
            Self::Other => 0,
        }
    }

    fn from_arrow_index(index: usize) -> Self {
        match index {
            0 => Self::Level1,
            1 => Self::Level2,
            2 => Self::Level3,
            3 => Self::Level4,
            4 => Self::Level5,
            5 => Self::Level6,
            6 => Self::Level7,
            7 => Self::Level8,
            _ => Self::Other,
        }
    }

    fn from_speed(speed: f64) -> Self {
        let mut best_idx = 0usize;
        let mut best_ratio = 0.0f64;

        for (idx, notch_speed) in THROTTLE_SPEEDS.iter().enumerate() {
            let ratio = speed_match_ratio(speed, *notch_speed);
            if ratio > best_ratio {
                best_ratio = ratio;
                best_idx = idx;
            }
        }

        if best_ratio >= THROTTLE_MATCH_RATIO {
            Self::from_arrow_index(best_idx)
        } else {
            Self::Other
        }
    }

}

pub fn mission_clock_widget(
    mut contexts: EguiContexts,
    mut sim_time: ResMut<SimTime>,
    mut clock_settings: ResMut<MissionClockSettings>,
    mut throttle_level: Local<TimeThrottleLevel>,
    // The text the entry opened with, and the text as typed.
    mut entry: Local<Option<(String, String)>>,
    settings: Res<Settings>,
    system: Res<SimSystem>,
) {
    let ctx = contexts.ctx_mut();
    if ctx.is_err() {
        return;
    }
    let ctx = ctx.unwrap();

    let mut clock_panel_rect: Option<egui::Rect> = None;

    // An integrator walks forward from where it is, so the clock cannot be set or reversed.
    let integrating = settings.simulation.newtonian && system.0.newtonian_count() > 0;
    if integrating {
        *entry = None;
        if sim_time.gui_speed < 0.0 {
            sim_time.gui_speed = -sim_time.gui_speed;
        }
    }

    // External speed changes update UI throttle state.
    *throttle_level = TimeThrottleLevel::from_speed(sim_time.gui_speed.abs());

    egui::Area::new("mission_clock".into())
        .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 12.0))
        .show(ctx, |ui| {
            let panel_bg = to_egui_color(vfd::PANEL_BG);
            let border = to_egui_color(vfd::BUTTON_BORDER);
            let text = to_egui_color(vfd::TEXT);
            let text_dim = to_egui_color(vfd::TEXT_DIM);

            egui::Frame::default()
                .fill(panel_bg)
                .stroke(egui::Stroke::new(1.0_f32, border))
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        if draw_mode_cycler(ui, clock_settings.mode, text, text_dim).clicked() {
                            clock_settings.mode.cycle();
                        }

                        let min_display_width = minimum_time_display_width(ui, text);
                        if let Some((opened, typed)) = entry.as_mut() {
                            let response = ui.add_sized(
                                [min_display_width, 0.0],
                                egui::TextEdit::singleline(typed).text_color(text),
                            );
                            response.request_focus();
                            if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                // The readout is rounded, so text left alone is not the instant.
                                if typed != opened
                                    && let Some(time) = parse_sim_time_for_mode(clock_settings.mode, typed)
                                {
                                    sim_time.time = time;
                                }
                                *entry = None;
                            } else if ui.input(|i| i.key_pressed(egui::Key::Escape))
                                || response.clicked_elsewhere()
                            {
                                *entry = None;
                            }
                        } else {
                            let display_text = format_sim_time_for_mode(clock_settings.mode, sim_time.time);
                            let response = ui.add_sized(
                                [min_display_width, 0.0],
                                egui::Label::new(egui::RichText::new(display_text.clone()).color(text))
                                    .selectable(false)
                                    .sense(egui::Sense::click_and_drag()),
                            );
                            if integrating {
                            } else if response.double_clicked() {
                                *entry = Some((display_text.clone(), display_text));
                            } else if response.dragged() {
                                let slowest = match clock_settings.mode {
                                    MissionClockMode::JulianDay => MIN_SCRUB_SPEED_JULIAN_DAY,
                                    _ => MIN_SCRUB_SPEED,
                                };
                                let seconds = response.drag_delta().x as f64
                                    * sim_time.gui_speed.abs().max(slowest)
                                    * SCRUB_PLAY_SECONDS_PER_PIXEL;
                                sim_time.time += TimeDelta::from_seconds(seconds);
                            }
                        }
                    });
                });
            clock_panel_rect = Some(ui.min_rect());
        });

    if let Some(rect) = clock_panel_rect {
        egui::Area::new("mission_clock_play_pause_sidecar".into())
            .fixed_pos(egui::pos2(rect.right() + SIDECAR_GAP, rect.top()))
            .show(ctx, |ui| {
                let panel_bg = to_egui_color(vfd::PANEL_BG);
                let border = to_egui_color(vfd::BUTTON_BORDER);
                let text = to_egui_color(vfd::TEXT);
                let button_bg = to_egui_color(vfd::BUTTON_BG);
                let button_hover = to_egui_color(vfd::BUTTON_HOVER);

                let running = sim_time.playing.then_some(sim_time.gui_speed.is_sign_negative());
                let (reverse_response, play_response, throttle_clicked_level) = draw_play_pause_sidecar(
                    ui,
                    rect.height(),
                    running,
                    !integrating,
                    *throttle_level,
                    sim_time.gui_speed,
                    panel_bg,
                    border,
                    text,
                    button_bg,
                    button_hover,
                );

                for (response, backward) in [(reverse_response, true), (play_response, false)] {
                    if response.clicked() && !(backward && integrating) {
                        if running == Some(backward) {
                            sim_time.playing = false;
                        } else {
                            let speed = sim_time.gui_speed.abs();
                            sim_time.gui_speed = if backward { -speed } else { speed };
                            sim_time.playing = true;
                        }
                    }
                }
                if let Some(level) = throttle_clicked_level {
                    *throttle_level = level;
                    if let Some(speed) = throttle_level.to_speed() {
                        sim_time.gui_speed = speed.copysign(sim_time.gui_speed);
                    }
                }
            });
    }
}

fn draw_mode_cycler(
    ui: &mut egui::Ui,
    mode: MissionClockMode,
    active: egui::Color32,
    inactive: egui::Color32,
) -> egui::Response {
    let desired_size = egui::vec2(40.0, 38.0);
    let (rect, response) = ui.allocate_exact_size(desired_size, egui::Sense::click());

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let radius = 4.0;
        let top_center = egui::pos2(rect.left() + 7.0, rect.top() + 6.5);
        let mid_center = egui::pos2(rect.left() + 7.0, rect.center().y);
        let bottom_center = egui::pos2(rect.left() + 7.0, rect.bottom() - 6.5);

        let jd_color = if matches!(mode, MissionClockMode::JulianDay) { active } else { inactive };
        let utc_color = if matches!(mode, MissionClockMode::Utc) { active } else { inactive };
        let met_color = if matches!(mode, MissionClockMode::Met) { active } else { inactive };

        painter.circle_filled(top_center, radius, jd_color);
        painter.circle_stroke(top_center, radius, egui::Stroke::new(1.0_f32, active));
        painter.circle_filled(mid_center, radius, utc_color);
        painter.circle_stroke(mid_center, radius, egui::Stroke::new(1.0_f32, active));
        painter.circle_filled(bottom_center, radius, met_color);
        painter.circle_stroke(bottom_center, radius, egui::Stroke::new(1.0_f32, active));

        let label_font = egui::FontId::proportional(9.0);
        painter.text(
            egui::pos2(rect.left() + 15.0, top_center.y),
            egui::Align2::LEFT_CENTER,
            "JD",
            label_font.clone(),
            jd_color,
        );
        painter.text(
            egui::pos2(rect.left() + 15.0, mid_center.y),
            egui::Align2::LEFT_CENTER,
            "UTC",
            label_font.clone(),
            utc_color,
        );
        painter.text(
            egui::pos2(rect.left() + 15.0, bottom_center.y),
            egui::Align2::LEFT_CENTER,
            "MET",
            label_font,
            met_color,
        );
    }

    response
}

fn minimum_time_display_width(ui: &egui::Ui, color: egui::Color32) -> f32 {
    let samples = [
        "0000-00-00 00:00:00", // UTC
        "MET +000000 00:00:00", // MET
        "JD 0000000.00",        // JD
    ];
    let font_id = egui::TextStyle::Body.resolve(ui.style());
    samples
        .iter()
        .map(|sample| {
            let galley = ui.painter().layout_no_wrap((*sample).to_string(), font_id.clone(), color);
            galley.size().x
        })
        .fold(0.0f32, f32::max)
}

fn draw_play_pause_sidecar(
    ui: &mut egui::Ui,
    height: f32,
    // `Some(true)` playing backward, `Some(false)` forward, `None` paused.
    running: Option<bool>,
    can_reverse: bool,
    throttle_level: TimeThrottleLevel,
    gui_speed: f64,
    panel_bg: egui::Color32,
    border_color: egui::Color32,
    icon_color: egui::Color32,
    button_bg: egui::Color32,
    button_hover: egui::Color32,
) -> (egui::Response, egui::Response, Option<TimeThrottleLevel>) {
    let (sidecar_rect, _) =
        ui.allocate_exact_size(egui::vec2(SIDECAR_WIDTH, height), egui::Sense::hover());
    let painter = ui.painter();

    painter.rect_filled(sidecar_rect, 0.0, panel_bg);
    painter.rect_stroke(
        sidecar_rect,
        0.0,
        egui::Stroke::new(1.0_f32, border_color),
        egui::StrokeKind::Middle,
    );

    let mut buttons = [true, false].into_iter().enumerate().map(|(slot, backward)| {
        let left = sidecar_rect.left() + slot as f32 * SIDECAR_BUTTON_WIDTH;
        let button_rect = egui::Rect::from_min_max(
            egui::pos2(left, sidecar_rect.top()),
            egui::pos2(left + SIDECAR_BUTTON_WIDTH, sidecar_rect.bottom()),
        );
        let response = ui.interact(
            button_rect,
            ui.id().with(("mission_clock_play_button", backward)),
            egui::Sense::click(),
        );
        let enabled = can_reverse || !backward;
        let fill = if response.hovered() && enabled { button_hover } else { button_bg };
        painter.rect_filled(button_rect, 0.0, fill);
        painter.rect_stroke(
            button_rect,
            0.0,
            egui::Stroke::new(1.0_f32, border_color),
            egui::StrokeKind::Middle,
        );
        let icon = if enabled { icon_color } else { border_color };
        if running == Some(backward) {
            draw_pause_icon(painter, button_rect, icon);
        } else {
            draw_play_icon(painter, button_rect, icon, backward);
        }
        response
    });
    let reverse_response = buttons.next().expect("two buttons");
    let play_response = buttons.next().expect("two buttons");
    let buttons_right = sidecar_rect.left() + 2.0 * SIDECAR_BUTTON_WIDTH;

    let throttle_rect = egui::Rect::from_min_max(
        egui::pos2(buttons_right, sidecar_rect.top()),
        sidecar_rect.right_bottom(),
    );
    let throttle_response = ui.interact(
        throttle_rect,
        ui.id().with("mission_clock_throttle"),
        egui::Sense::click(),
    );
    let throttle_draw_rect = throttle_rect.shrink2(egui::vec2(THROTTLE_GROUP_PAD_X, 0.0));
    let arrows_height = throttle_draw_rect.height() * THROTTLE_ARROWS_REGION_RATIO;
    let throttle_arrows_rect = egui::Rect::from_min_max(
        throttle_draw_rect.min,
        egui::pos2(throttle_draw_rect.max.x, throttle_draw_rect.min.y + arrows_height),
    );
    let throttle_label_rect = egui::Rect::from_min_max(
        egui::pos2(throttle_draw_rect.min.x, throttle_arrows_rect.max.y),
        throttle_draw_rect.max,
    );

    if throttle_response.hovered() {
        painter.rect_filled(throttle_draw_rect, 0.0, button_hover.gamma_multiply(0.25));
    }

    draw_throttle_arrows(
        painter,
        throttle_arrows_rect,
        throttle_level.active_count(),
        icon_color,
        border_color.gamma_multiply(0.8),
    );
    draw_throttle_label(
        painter,
        throttle_label_rect,
        gui_speed,
        icon_color,
    );

    let mut clicked_level = None;
    if throttle_response.clicked()
        && let Some(pos) = throttle_response.interact_pointer_pos() {
            let rel_x = (pos.x - throttle_arrows_rect.left()).clamp(0.0, throttle_arrows_rect.width());
            let idx = ((rel_x / throttle_arrows_rect.width()) * THROTTLE_ARROW_COUNT as f32)
                .floor()
                .clamp(0.0, (THROTTLE_ARROW_COUNT - 1) as f32) as usize;
            clicked_level = Some(TimeThrottleLevel::from_arrow_index(idx));
        }

    (reverse_response, play_response, clicked_level)
}

fn draw_play_icon(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32, backward: bool) {
    let center = rect.center();
    let half_w = if backward { -4.5 } else { 4.5 };
    let half_h = 5.5;
    let points = vec![
        egui::pos2(center.x - half_w, center.y - half_h),
        egui::pos2(center.x - half_w, center.y + half_h),
        egui::pos2(center.x + half_w, center.y),
    ];
    painter.add(egui::Shape::convex_polygon(points, color, egui::Stroke::NONE));
}

fn draw_pause_icon(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    let center = rect.center();
    let bar_half_h = 5.5;
    let bar_half_w = 1.5;
    let gap = 3.0;

    let left = egui::Rect::from_center_size(
        egui::pos2(center.x - gap, center.y),
        egui::vec2(bar_half_w * 2.0, bar_half_h * 2.0),
    );
    let right = egui::Rect::from_center_size(
        egui::pos2(center.x + gap, center.y),
        egui::vec2(bar_half_w * 2.0, bar_half_h * 2.0),
    );

    painter.rect_filled(left, 0.0, color);
    painter.rect_filled(right, 0.0, color);
}

fn draw_throttle_arrows(
    painter: &egui::Painter,
    rect: egui::Rect,
    active_count: usize,
    active_color: egui::Color32,
    inactive_color: egui::Color32,
) {
    let step = rect.width() / THROTTLE_ARROW_COUNT as f32;
    let y_center = rect.center().y;
    let arrow_half_h = (rect.height() * THROTTLE_ARROW_HEIGHT_SCALE) * 0.5;
    let y_top = y_center - arrow_half_h;
    let y_bottom = y_center + arrow_half_h;
    let arrow_w = step * THROTTLE_ARROW_WIDTH_SCALE;

    for i in 0..THROTTLE_ARROW_COUNT {
        let slot_left = rect.left() + i as f32 * step;
        let slot_right = slot_left + step;
        let left = slot_left + (step - arrow_w) * 0.5;
        let right = slot_right - (step - arrow_w) * 0.5;
        let points = vec![
            egui::pos2(right, y_center),
            egui::pos2(left, y_top),
            egui::pos2(left, y_bottom),
        ];
        let color = if i < active_count {
            active_color
        } else {
            inactive_color
        };
        painter.add(egui::Shape::convex_polygon(points, color, egui::Stroke::NONE));
    }
}

fn draw_throttle_label(
    painter: &egui::Painter,
    rect: egui::Rect,
    gui_speed: f64,
    color: egui::Color32,
) {
    let speed_text = format_duration(gui_speed.round() as i64);
    let label = format!("{speed_text} / s");

    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(9.0),
        color,
    );
}

fn speed_match_ratio(a: f64, b: f64) -> f64 {
    if a <= 0.0 || b <= 0.0 {
        return 0.0;
    }
    a.min(b) / a.max(b)
}

fn format_utc_string(unix_seconds: f64) -> String {
    let rounded = unix_seconds.round() as i64;
    let Some(datetime): Option<DateTime<Utc>> = DateTime::from_timestamp(rounded, 0) else {
        return "UTC out of range".to_string();
    };
    datetime.format("%Y-%m-%d %H:%M:%S").to_string()
}

fn format_met_string(seconds_since_j2000: f64) -> String {
    let total_seconds = seconds_since_j2000.round() as i64;
    let sign = if total_seconds < 0 { '-' } else { '+' };
    let abs_seconds = total_seconds.unsigned_abs();
    let days = abs_seconds / 86_400;
    let rem = abs_seconds % 86_400;
    let hours = rem / 3_600;
    let mins = (rem % 3_600) / 60;
    let secs = rem % 60;
    format!("MET {}{}d {:02}:{:02}:{:02}", sign, days, hours, mins, secs)
}

/// Reads what [`format_sim_time_for_mode`] writes, plus a bare date, a bare Julian day,
/// and for MET bare seconds, days alone (`3d`) or a clock alone (`12:00:00`).
fn parse_sim_time_for_mode(mode: MissionClockMode, text: &str) -> Option<Instant> {
    let text = text.trim();
    let without = |prefix: &str| {
        let cut = text.get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix));
        if cut { text[prefix.len()..].trim() } else { text }
    };
    let time = match mode {
        MissionClockMode::JulianDay => Instant::from_julian_day(without("JD").parse().ok()?),
        MissionClockMode::Utc => {
            let datetime = NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S")
                .ok()
                .or_else(|| NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?.and_hms_opt(0, 0, 0))?;
            Instant::from_seconds_since_j2000(
                datetime.and_utc().timestamp() as f64 - UNIX_EPOCH_AT_J2000_UTC,
            )
        }
        MissionClockMode::Met => Instant::from_seconds_since_j2000(parse_met_seconds(without("MET"))?),
    };
    time.is_finite().then_some(time)
}

fn parse_met_seconds(text: &str) -> Option<f64> {
    let (negative, text) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let clock = |clock: &str| {
        clock.split(':').try_fold(0.0, |seconds, part| Some(seconds * 60.0 + part.parse::<f64>().ok()?))
    };
    let seconds = match text.split_once(['d', 'D']) {
        Some((days, rest)) => {
            let rest = rest.trim();
            days.trim().parse::<f64>().ok()? * 86_400.0 + if rest.is_empty() { 0.0 } else { clock(rest)? }
        }
        None if text.contains(':') => clock(text)?,
        None => text.parse().ok()?,
    };
    Some(if negative { -seconds } else { seconds })
}

pub fn format_sim_time_for_mode(mode: MissionClockMode, time: Instant) -> String {
    match mode {
        MissionClockMode::JulianDay => format!("JD {:.2}", time.to_julian_day()),
        MissionClockMode::Utc => {
            let unix_seconds = time.to_j2000_seconds() + UNIX_EPOCH_AT_J2000_UTC;
            format_utc_string(unix_seconds)
        }
        MissionClockMode::Met => format_met_string(time.to_j2000_seconds()),
    }
}

fn to_egui_color(color: Color) -> egui::Color32 {
    let srgb = color.to_srgba();
    egui::Color32::from_rgba_premultiplied(
        (srgb.red * 255.0) as u8,
        (srgb.green * 255.0) as u8,
        (srgb.blue * 255.0) as u8,
        (srgb.alpha * 255.0) as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_instant_reads_back_what_the_readout_writes() {
        for seconds in [0.0, 5.0, -5.0, 86_400.0 * 400.0 + 3_723.0, -86_400.0 * 3.0 - 61.0] {
            let time = Instant::from_seconds_since_j2000(seconds);
            for mode in [MissionClockMode::Utc, MissionClockMode::Met] {
                let text = format_sim_time_for_mode(mode, time);
                assert_eq!(parse_sim_time_for_mode(mode, &text), Some(time), "{text}");
            }
        }
        let text = format_sim_time_for_mode(MissionClockMode::JulianDay, Instant::J2000);
        assert_eq!(parse_sim_time_for_mode(MissionClockMode::JulianDay, &text), Some(Instant::J2000));
    }

    #[test]
    fn met_takes_days_a_clock_or_seconds() {
        let met = |text| parse_sim_time_for_mode(MissionClockMode::Met, text).map(Instant::to_j2000_seconds);
        assert_eq!(met("3d"), Some(259_200.0));
        assert_eq!(met("met 12:00:00"), Some(43_200.0));
        assert_eq!(met("-90"), Some(-90.0));
        assert_eq!(met("MET -1d 00:00:30"), Some(-86_430.0));
        assert_eq!(met("soon"), None);
    }
}
