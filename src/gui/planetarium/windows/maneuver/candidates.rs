//! The Transfer operation's candidates: finding them, and the table that lists them.

use bevy_egui::egui;
use em_foundations::time::{Instant, TimeDelta};
use em_mission::{CraftId, Track, install, plan, planetary};
use em_sim::crossing::BodyPath;
use em_sim::system::System;

use super::ManeuverPanel;
use crate::missions::Missions;

/// The craft, its target, a hash of each one's track, and the limits.
pub(super) type SearchedFor = (CraftId, String, Option<u64>, Option<u64>, plan::Limits);

/// Candidates are found again when the clock has moved this share of the craft's period,
/// and at most this often in seconds of real time.
const SEARCH_AGAIN_PERIODS: f64 = 1.0 / 32.0;
const SEARCH_AGAIN_SECONDS: f64 = 1.0;
/// On a leg with no period, the seconds the clock has to move instead.
const SEARCH_AGAIN_OPEN_SECONDS: f64 = 600.0;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Sort {
    #[default]
    Time,
    VelocityChange,
    ApproachVelocity,
    ApproachDistance,
    Total,
}

impl Sort {
    const ALL: [Self; 5] =
        [Self::Time, Self::VelocityChange, Self::ApproachVelocity, Self::ApproachDistance, Self::Total];

    fn label(self) -> &'static str {
        match self {
            Self::Time => "Time to maneuver",
            Self::VelocityChange => "Least ΔV",
            Self::ApproachVelocity => "Least relative velocity",
            Self::ApproachDistance => "Least miss distance",
            Self::Total => "Cheapest",
        }
    }

    /// What a candidate is ordered by, least first.
    fn key(self, candidate: &plan::Candidate, now: Instant) -> f64 {
        match self {
            Self::Time => (candidate.depart - now).to_seconds(),
            Self::VelocityChange => candidate.delta_v.length(),
            Self::ApproachVelocity => candidate.relative_speed,
            Self::ApproachDistance => candidate.approach,
            Self::Total => total_cost(candidate),
        }
    }
}

/// The departure burn and the burn that would match velocity at the closest approach,
/// meters a second.
fn total_cost(candidate: &plan::Candidate) -> f64 {
    candidate.delta_v.length() + candidate.relative_speed
}

impl ManeuverPanel {
    pub(super) fn limits(&self) -> plan::Limits {
        plan::Limits {
            arrive_within: self.arrive_within.0.then(|| TimeDelta::from_days(self.arrive_within.1)),
            approach_within: self.approach_within.0.then_some(self.approach_within.1 * 1_000.0),
        }
    }

    /// Bring `candidates` up to date with the target, the tracks, the limits and the clock.
    pub(super) fn find_candidates(
        &mut self,
        missions: &Missions,
        system: &System,
        track: &Track,
        now: Instant,
        real: f64,
    ) {
        let Some(target) = self.target.clone() else {
            self.candidates.clear();
            self.candidates_for = None;
            return;
        };
        let target_track = install::craft_of(&target).and_then(|craft| missions.track_print(craft));
        let wanted = (track.craft, target, missions.track_print(track.craft), target_track, self.limits());
        let stale = |moved: f64| {
            let period = track.leg_at(now).and_then(|leg| leg.period()).map(|period| period.to_seconds());
            moved.abs() > period.map_or(SEARCH_AGAIN_OPEN_SECONDS, |period| SEARCH_AGAIN_PERIODS * period)
        };
        let from = track.start().map_or(now, |start| now.max(start));
        if system.by_name(&wanted.1).is_some_and(|body| planetary::reaches(system, track, body, from)) {
            // The plot's field is the search, and gives the candidates when it is whole.
            if self.candidates_for.as_ref().is_none_or(|(searched, ..)| *searched != wanted) {
                self.candidates.clear();
                self.candidates_for = Some((wanted, now, real));
            }
            return;
        }
        if let Some((searched, at, real_then)) = &self.candidates_for
            && *searched == wanted
            && (real - real_then < SEARCH_AGAIN_SECONDS || !stale((now - *at).to_seconds()))
        {
            return;
        }
        self.candidates = system
            .by_name(&wanted.1)
            .map(|body| plan::candidates(system, track, &BodyPath::new(system, body), now, wanted.4))
            .unwrap_or_default();
        self.candidates_for = Some((wanted, now, real));
    }
}

/// "Miss" is the distance at the closest approach and "Rel V" the relative speed there.
const HEADERS: [&str; 5] = ["Time", "ΔV", "Miss", "Rel V", "Total"];

/// One candidate as the table's five cells. Every cell of a column has the same unit and
/// the same count of decimals, so right-aligned in a fixed-width font the points line up.
fn cells(candidate: &plan::Candidate, now: Instant) -> [String; 5] {
    [
        duration_text((candidate.depart - now).to_seconds()),
        format!("{:.1} m/s", candidate.delta_v.length()),
        format!("{:.1} km", candidate.approach / 1_000.0),
        format!("{:.1} m/s", candidate.relative_speed),
        format!("{:.1} m/s", total_cost(candidate)),
    ]
}

/// `rows` in the chosen order.
fn sorted(candidates: &[plan::Candidate], sort: Sort, now: Instant) -> Vec<plan::Candidate> {
    let mut rows = candidates.to_vec();
    rows.sort_by(|a, b| sort.key(a, now).total_cmp(&sort.key(b, now)));
    rows
}

/// The limits on transfer candidates, the order to list them in, then the table. Returns
/// the candidate whose "Use" was clicked.
pub(super) fn candidate_list(ui: &mut egui::Ui, panel: &mut ManeuverPanel, now: Instant) -> Option<plan::Candidate> {
    ui.horizontal(|ui| {
        ui.checkbox(&mut panel.arrive_within.0, "Arrive within");
        ui.add_enabled(
            panel.arrive_within.0,
            egui::DragValue::new(&mut panel.arrive_within.1).speed(0.1).range(0.01..=f64::MAX).suffix(" d"),
        );
    });
    ui.horizontal(|ui| {
        ui.checkbox(&mut panel.approach_within.0, "Approach within");
        ui.add_enabled(
            panel.approach_within.0,
            egui::DragValue::new(&mut panel.approach_within.1).speed(1.0).range(0.0..=f64::MAX).suffix(" km"),
        );
    });
    if panel.target.is_none() {
        return None;
    }
    egui::ComboBox::from_id_salt("maneuver_candidate_sort")
        .selected_text(panel.candidate_sort.label())
        .show_ui(ui, |ui| {
            for sort in Sort::ALL {
                ui.selectable_value(&mut panel.candidate_sort, sort, sort.label());
            }
        });
    // A search is kept for a while, and the clock may have passed a departure since.
    let ahead: Vec<plan::Candidate> =
        panel.candidates.iter().copied().filter(|candidate| candidate.depart >= now).collect();
    if ahead.is_empty() {
        ui.weak("No candidates.");
        return None;
    }

    let mut used = None;
    let rows = sorted(&ahead, panel.candidate_sort, now);
    let texts: Vec<[String; 5]> = rows.iter().map(|candidate| cells(candidate, now)).collect();
    let widths: [usize; 5] = std::array::from_fn(|column| {
        texts.iter().map(|row| row[column].chars().count()).chain([HEADERS[column].chars().count()]).max().unwrap_or(0)
    });
    let cell = |text: &str, column: usize| {
        egui::RichText::new(format!("{text:>width$}", width = widths[column])).monospace()
    };
    egui::Grid::new("maneuver_candidates").num_columns(6).show(ui, |ui| {
        for (column, header) in HEADERS.iter().enumerate() {
            ui.label(cell(header, column).weak());
        }
        ui.end_row();
        for (candidate, row) in rows.iter().zip(&texts) {
            for (column, text) in row.iter().enumerate() {
                ui.label(cell(text, column));
            }
            let chosen = panel.chosen == Some(*candidate);
            if ui.add(egui::Button::new("Use").small().selected(chosen)).clicked() {
                used = Some(*candidate);
            }
            ui.end_row();
        }
    });
    used
}

/// A span of seconds in its two largest units.
pub(super) fn duration_text(seconds: f64) -> String {
    let seconds = seconds.max(0.0) as u64;
    let (days, hours, minutes) = (seconds / 86_400, seconds / 3_600 % 24, seconds / 60 % 60);
    match (days, hours) {
        (0, 0) => format!("{minutes} m {} s", seconds % 60),
        (0, _) => format!("{hours} h {minutes} m"),
        _ => format!("{days} d {hours} h"),
    }
}

#[cfg(test)]
mod tests {
    use bevy::math::DVec3;

    use super::*;

    #[test]
    fn a_span_reads_in_its_two_largest_units() {
        assert_eq!(duration_text(75.0), "1 m 15 s");
        assert_eq!(duration_text(3.0 * 3_600.0 + 12.0 * 60.0), "3 h 12 m");
        assert_eq!(duration_text(2.0 * 86_400.0 + 5.0 * 3_600.0), "2 d 5 h");
        assert_eq!(duration_text(-4.0), "0 m 0 s");
    }

    fn candidate(depart: f64, delta_v: f64, approach: f64, relative_speed: f64) -> plan::Candidate {
        plan::Candidate {
            depart: Instant::from_seconds_since_j2000(depart),
            arrive: Instant::from_seconds_since_j2000(depart + 1_000.0),
            delta_v: DVec3::X * delta_v,
            approach,
            relative_speed,
            timed: false,
        }
    }

    #[test]
    fn each_order_puts_its_least_candidate_first() {
        let now = Instant::J2000;
        let found = [
            candidate(300.0, 900.0, 0.0, 400.0),
            candidate(100.0, 120.0, 9_000.0, 110.0),
            candidate(200.0, 100.0, 4_000.0, 800.0),
        ];
        let first = |sort| (sorted(&found, sort, now)[0].depart - now).to_seconds();
        assert_eq!(first(Sort::Time), 100.0);
        assert_eq!(first(Sort::VelocityChange), 200.0);
        assert_eq!(first(Sort::ApproachVelocity), 100.0);
        assert_eq!(first(Sort::ApproachDistance), 300.0);
        assert_eq!(first(Sort::Total), 100.0);
    }

    /// Every cell of a numeric column ends in the same unit after one decimal, so padding to
    /// one width puts the points in one column.
    #[test]
    fn a_columns_decimal_points_line_up_when_right_aligned() {
        let rows = [candidate(0.0, 7.25, 1_234_567.0, 0.04), candidate(0.0, 1_234.5, 12.0, 900.0)];
        let texts: Vec<[String; 5]> = rows.iter().map(|row| cells(row, Instant::J2000)).collect();
        for column in 1..5 {
            let from_end: Vec<usize> = texts
                .iter()
                .map(|row| row[column].len() - row[column].find('.').expect("a decimal point"))
                .collect();
            assert_eq!(from_end[0], from_end[1], "column {column}");
        }
    }

    /// A craft on its way out of Earth's sphere has no period to judge the clock by. With
    /// the clock still, a paused frame must not search again.
    #[test]
    fn candidates_are_kept_while_the_clock_stands_still() {
        use em_mission::{BurnFrame, EventKind, OrbitElements};
        use em_sim::presets::soi_test;

        use crate::gui::planetarium::windows::maneuver::new_impulse;
        use crate::missions::recompile;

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
        let escape = Instant::from_seconds_since_j2000(10.0);
        missions.draft_new(new_impulse(&missions, craft, escape, DVec3::X * 4_000.0, BurnFrame::Orbital));
        missions.commit_draft();
        recompile(&mut system, &mut missions);
        let track = &missions.tracks()[&craft];
        let now = Instant::from_seconds_since_j2000(100.0);
        assert!(track.leg_at(now).unwrap().period().is_none());

        let mut panel = ManeuverPanel { target: Some("Luna".into()), ..Default::default() };
        let searched_at = |panel: &ManeuverPanel| panel.candidates_for.as_ref().map(|found| found.2);
        panel.find_candidates(&missions, &system, track, now, 0.0);
        assert_eq!(searched_at(&panel), Some(0.0));
        panel.find_candidates(&missions, &system, track, now, 30.0);
        assert_eq!(searched_at(&panel), Some(0.0));
        let later = now + TimeDelta::from_seconds(2.0 * SEARCH_AGAIN_OPEN_SECONDS);
        panel.find_candidates(&missions, &system, track, later, 60.0);
        assert_eq!(searched_at(&panel), Some(60.0));
    }
}
