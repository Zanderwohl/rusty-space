//! Where the ruler's ticks fall and what they say, in the mission clock's mode.

use chrono::{DateTime, Datelike, Months, NaiveDate, Utc};
use em_ui::timeline::{self, View};

use crate::foundations::time::Instant;
use crate::gui::planetarium::MissionClockMode;
use crate::gui::planetarium::windows::mission_clock::UNIX_EPOCH_AT_J2000_UTC;

const DAY: f64 = 86_400.0;

/// Ticks closer than this run their labels together.
const MIN_TICK_GAP_PX: f32 = 110.0;

/// J2000 is noon UTC, so day ticks counted from here fall on UTC midnights.
const UTC_MIDNIGHT: f64 = -0.5 * DAY;

pub struct Tick {
    /// Seconds since J2000.
    pub time: f64,
    pub label: String,
}

pub fn ticks(view: &View, width: f32, mode: MissionClockMode) -> Vec<Tick> {
    let step = timeline::tick_step(view.seconds_per_px(), MIN_TICK_GAP_PX);
    match mode {
        MissionClockMode::Utc => {
            if step >= 30.0 * DAY
                && let Some(ticks) = calendar_ticks(view, width, step)
            {
                return ticks;
            }
            timeline::ticks(view, width, step, UTC_MIDNIGHT)
                .into_iter()
                .map(|time| Tick { time, label: utc_label(time, step) })
                .collect()
        }
        MissionClockMode::Met => timeline::ticks(view, width, step, 0.0)
            .into_iter()
            .map(|time| Tick { time, label: met_label(time, step) })
            .collect(),
        MissionClockMode::JulianDay => timeline::ticks(view, width, step, 0.0)
            .into_iter()
            .map(|time| Tick { time, label: julian_label(time, step) })
            .collect(),
    }
}

fn utc(time: f64) -> Option<DateTime<Utc>> {
    let unix = time + UNIX_EPOCH_AT_J2000_UTC;
    DateTime::from_timestamp(unix.floor() as i64, ((unix - unix.floor()) * 1e9) as u32)
}

fn seconds_of(date: NaiveDate) -> Option<f64> {
    Some(date.and_hms_opt(0, 0, 0)?.and_utc().timestamp() as f64 - UNIX_EPOCH_AT_J2000_UTC)
}

/// Ticks on the first of a month, every 1, 3 or 6 months or every whole number of years,
/// whichever `step` is nearest. `None` outside the dates chrono can hold.
fn calendar_ticks(view: &View, width: f32, step: f64) -> Option<Vec<Tick>> {
    let months = if step < 360.0 * DAY {
        (step / (30.0 * DAY)).round() as u32
    } else {
        12 * (step / (365.0 * DAY)).round() as u32
    };
    let left = view.time_at(0.0, width);
    let from = utc(left)?.date_naive();
    let to = view.time_at(width, width);

    // Counted from year 0 so the ticks do not shift as the view pans.
    let index = from.year() as i64 * 12 + from.month0() as i64;
    let first = index.div_euclid(months as i64) * months as i64;
    let mut date = NaiveDate::from_ymd_opt(first.div_euclid(12) as i32, first.rem_euclid(12) as u32 + 1, 1)?;

    let mut ticks = Vec::new();
    while ticks.len() < 64 {
        let time = seconds_of(date)?;
        if time > to {
            break;
        }
        if time >= left {
            let label = if months >= 12 { date.format("%Y") } else { date.format("%Y-%m") };
            ticks.push(Tick { time, label: label.to_string() });
        }
        date = date.checked_add_months(Months::new(months))?;
    }
    Some(ticks)
}

fn utc_label(time: f64, step: f64) -> String {
    let Some(at) = utc(time) else { return String::new() };
    if step >= DAY || at.time() == chrono::NaiveTime::MIN {
        at.format("%Y-%m-%d").to_string()
    } else if step >= 60.0 {
        at.format("%H:%M").to_string()
    } else if step >= 1.0 {
        at.format("%H:%M:%S").to_string()
    } else {
        at.format("%H:%M:%S%.2f").to_string()
    }
}

fn met_label(time: f64, step: f64) -> String {
    let sign = if time < 0.0 { '-' } else { '+' };
    let seconds = time.abs();
    let days = (seconds / DAY).floor();
    let rest = seconds - days * DAY;
    let (hours, minutes) = ((rest / 3_600.0).floor(), ((rest % 3_600.0) / 60.0).floor());
    if step >= DAY {
        format!("{sign}{days}d")
    } else if step >= 60.0 {
        format!("{sign}{days}d {hours:02}:{minutes:02}")
    } else if step >= 1.0 {
        format!("{sign}{days}d {hours:02}:{minutes:02}:{:02}", (rest % 60.0).floor())
    } else {
        format!("{sign}{days}d {hours:02}:{minutes:02}:{:05.2}", rest % 60.0)
    }
}

fn julian_label(time: f64, step: f64) -> String {
    let decimals = match step {
        s if s >= DAY => 0,
        s if s >= 864.0 => 2,
        s if s >= 8.64 => 4,
        _ => 7,
    };
    format!("JD {:.*}", decimals, Instant::from_seconds_since_j2000(time).to_julian_day())
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: f32 = 1000.0;

    #[test]
    fn utc_day_ticks_fall_on_midnight() {
        let view = View::new(0.0, 600.0);
        let ticks = ticks(&view, WIDTH, MissionClockMode::Utc);
        let labels: Vec<_> = ticks.iter().map(|t| t.label.as_str()).collect();
        assert!(labels.contains(&"2000-01-01") && labels.contains(&"2000-01-02"), "{labels:?}");
        assert!(ticks.iter().all(|t| (t.time - UTC_MIDNIGHT) % DAY == 0.0));
    }

    #[test]
    fn utc_ticks_follow_the_calendar_once_a_month_fits() {
        let view = View::new(0.0, 30.0 * DAY / 150.0);
        let months = ticks(&view, WIDTH, MissionClockMode::Utc);
        let labels: Vec<_> = months.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(labels, ["1999-10", "1999-11", "1999-12", "2000-01", "2000-02", "2000-03", "2000-04"]);

        let view = View::new(0.0, 365.0 * DAY / 150.0);
        let years = ticks(&view, WIDTH, MissionClockMode::Utc);
        assert!(years.iter().any(|t| t.label == "2000"));
        assert!(years.iter().all(|t| t.label.len() == 4));
    }

    #[test]
    fn met_and_julian_labels_keep_the_digits_the_step_needs() {
        assert_eq!(met_label(93_784.0, 3_600.0), "+1d 02:03");
        assert_eq!(met_label(-93_784.0, 1.0), "-1d 02:03:04");
        assert_eq!(met_label(2.0 * DAY, DAY), "+2d");
        assert_eq!(julian_label(0.0, DAY), "JD 2451545");
        assert_eq!(julian_label(0.25 * DAY, 3_600.0), "JD 2451545.25");
    }
}
