//! The pointer on a craft's track in the 3D view: when the craft last passed that point and
//! when it next will, and a menu there on a right-click.

use std::collections::BTreeMap;

use bevy::input::mouse::AccumulatedMouseMotion;
use bevy::math::DVec3;
use bevy::prelude::*;
use bevy::window::{CursorOptions, PrimaryWindow};
use bevy_egui::{EguiContexts, egui};
use em_foundations::time::{Instant, TimeDelta};
use em_mission::{CraftId, Leg, Motion};

use super::mission_tracks::{BakedFrom, Drawn, Frame, baked_from, craft_shown, flown, leg_turn, overlay_color};
use super::render_space::ToRender;
use crate::body::universe::save::ViewSettings;
use crate::camera::{Freecam, PlanetariumCamera};
use crate::gui::planetarium::{MissionClockSettings, format_sim_time_for_mode};
use crate::gui::planetarium::FocusedBodyState;
use crate::gui::settings::Settings;
use crate::missions::{Missions, TrackMenu};
use crate::sim::SimTime;
use crate::sim::world::SimSystem;

/// How near the pointer has to be to a track to take it, pixels.
const GRAB_PX: f32 = 7.0;
/// A right press that moves the mouse further than this is a camera drag.
const CLICK_SLOP_PX: f32 = 4.0;

/// Real seconds between two samplings of legs for a new revolution, as for their meshes.
const TURN_RESAMPLE_SECONDS: f64 = 0.1;

/// A craft's flown legs as they are drawn, each with the [`leg_turn`] it was sampled for.
struct SampledTrack {
    from: BakedFrom,
    legs: Vec<(i64, Drawn)>,
}

/// Kept until the legs would be baked again.
#[derive(Default)]
pub struct Sampled {
    tracks: BTreeMap<CraftId, SampledTrack>,
    /// Real seconds since startup when legs were last sampled again for a new revolution.
    turned_at: f64,
}

/// The last pass at or before `now` and the first after it, for a point the craft is at
/// at `hit`. Drawn about its own primary, a closed coast passes the point once a period
/// for as long as the leg lasts. In any other frame it passes a drawn point once.
fn passes(leg: &Leg, hit: Instant, now: Instant, frame: Frame) -> (Option<Instant>, Option<Instant>) {
    let period = match &leg.motion {
        Motion::Coast { .. } if frame.own(leg) => {
            leg.period().filter(|period| period.to_seconds() > 0.0)
        }
        _ => None,
    };
    let Some(period) = period else {
        return if hit <= now { (Some(hit), None) } else { (None, Some(hit)) };
    };
    let pass = |turns: f64| hit + TimeDelta::from_seconds(turns * period.to_seconds());
    let turns_to = |time: Instant| ((time - hit).to_seconds() / period.to_seconds()).floor();
    let in_leg = |time: &Instant| *time >= leg.start && leg.end.is_none_or(|end| *time <= end);

    let last_turn = leg.end.map_or(turns_to(now), |end| turns_to(now).min(turns_to(end)));
    // `hit` is on the first revolution of the leg, so no pass comes before it.
    let next_turn = (turns_to(now) + 1.0).max(0.0);
    (Some(pass(last_turn)).filter(in_leg), Some(pass(next_turn)).filter(|time| in_leg(time) && *time > now))
}

/// Distance from `point` to the segment `a`–`b`, and how far along it the nearest point is.
fn to_segment(point: egui::Pos2, a: egui::Pos2, b: egui::Pos2) -> (f32, f32) {
    let along = b - a;
    let length_sq = along.length_sq();
    let t = if length_sq > 0.0 { ((point - a).dot(along) / length_sq).clamp(0.0, 1.0) } else { 0.0 };
    ((a + along * t - point).length(), t)
}

pub fn hover_tracks(
    missions: Res<Missions>,
    system: Res<SimSystem>,
    sim_time: Res<SimTime>,
    view_settings: Res<ViewSettings>,
    clock: Res<MissionClockSettings>,
    (settings, focused, over_strip, time): (
        Res<Settings>,
        Res<FocusedBodyState>,
        Res<crate::gui::planetarium::PointerOverStrip>,
        Res<Time>,
    ),
    buttons: Res<ButtonInput<MouseButton>>,
    motion: Res<AccumulatedMouseMotion>,
    mut menu: ResMut<TrackMenu>,
    mut contexts: EguiContexts,
    cameras: Query<(&Camera, &Transform, &Freecam), With<PlanetariumCamera>>,
    window: Query<(&Window, &CursorOptions), With<PrimaryWindow>>,
    mut sampled: Local<Sampled>,
    mut dragged_px: Local<Option<f32>>,
) {
    // Counted from the press, because the camera turns on a right drag.
    if buttons.just_pressed(MouseButton::Right) {
        *dragged_px = Some(0.0);
    }
    if let Some(moved) = dragged_px.as_mut() {
        *moved += motion.delta.length();
    }
    let clicked = buttons.just_released(MouseButton::Right)
        && dragged_px.take().is_some_and(|moved| moved <= CLICK_SLOP_PX);

    let Ok(ctx) = contexts.ctx_mut() else { return };
    let Ok((camera, camera_transform, freecam)) = cameras.single() else { return };
    let Ok((window, cursor_options)) = window.single() else { return };
    let Some(cursor) = window.cursor_position() else { return };
    // The cursor is hidden while the camera has it. The release that ends a right click
    // arrives while it is still hidden.
    let hidden = !cursor_options.visible && !clicked;
    if hidden || ctx.egui_wants_pointer_input() || menu.0.is_some() || over_strip.0 {
        return;
    }

    let now = sim_time.time;
    let real_now = time.elapsed_secs_f64();
    let Sampled { tracks: sampled, turned_at } = &mut *sampled;
    let may_turn = real_now - *turned_at >= TURN_RESAMPLE_SECONDS;
    sampled.retain(|craft, _| missions.tracks().contains_key(craft));
    for (craft, track) in missions.tracks() {
        let Some(from) = baked_from(&system.0, &missions, track, &settings, &focused, now) else {
            sampled.remove(craft);
            continue;
        };
        let frame = from.1;
        let sample = |leg: &Leg| {
            let turn = leg_turn(leg, frame, now);
            (turn, flown(&system.0, leg, frame, turn))
        };
        match sampled.get_mut(craft).filter(|kept| kept.from == from) {
            None => {
                let legs = track.legs.iter().map(sample).collect();
                sampled.insert(*craft, SampledTrack { from, legs });
            }
            Some(kept) if may_turn => {
                for (leg, kept) in track.legs.iter().zip(&mut kept.legs) {
                    if kept.0 != leg_turn(leg, frame, now) {
                        *kept = sample(leg);
                        *turned_at = real_now;
                    }
                }
            }
            Some(_) => {}
        }
    }

    let scale = view_settings.distance_factor();
    // The camera's `GlobalTransform` is a frame stale until `PostUpdate`.
    let camera_global = GlobalTransform::from(*camera_transform);
    let pointer = egui::pos2(cursor.x, cursor.y);
    // `Camera::world_to_viewport` inverts the camera's matrix on every call, and a leg has
    // up to thousands of points.
    let Some(viewport) = camera.logical_viewport_rect() else { return };
    let clip_from_world = camera.clip_from_view() * camera_global.to_matrix().inverse();
    let project = |point: DVec3| {
        let clip = clip_from_world * point.to_render_relative(scale, freecam.bevy_pos).extend(1.0);
        // Behind the camera.
        if clip.w <= 0.0 {
            return None;
        }
        let ndc = clip.truncate() / clip.w;
        let x = viewport.min.x + (ndc.x + 1.0) * 0.5 * viewport.width();
        let y = viewport.min.y + (1.0 - ndc.y) * 0.5 * viewport.height();
        Some(egui::pos2(x, y))
    };

    // (distance, craft, leg, instant on the leg, where on screen)
    let mut best: Option<(f32, CraftId, Frame, usize, Instant, egui::Pos2)> = None;
    for (craft, SampledTrack { from: (_, frame, _), legs }) in sampled.iter() {
        if !craft_shown(&view_settings, &focused, &em_mission::install::body_name(*craft)) {
            continue;
        }
        let finished = |index: usize| {
            let end = missions.tracks().get(craft).and_then(|track| track.legs.get(index)?.end);
            end.is_some_and(|end| end <= now)
        };
        for (index, (_, drawn)) in legs.iter().enumerate() {
            if !settings.paths.show_past && finished(index) {
                continue;
            }
            let points = &drawn.points;
            let Some(origin) = drawn.origin.now(&system.0) else { continue };
            let mut before: Option<egui::Pos2> = None;
            for (i, (_, position)) in points.iter().enumerate() {
                let here = project(origin + *position);
                if let (Some(a), Some(b)) = (before, here) {
                    let (distance, t) = to_segment(pointer, a, b);
                    if distance <= GRAB_PX && best.is_none_or(|(nearest, ..)| distance < nearest) {
                        let time = points[i - 1].0 + (points[i].0 - points[i - 1].0) * f64::from(t);
                        best = Some((distance, *craft, *frame, index, time, a + (b - a) * t));
                    }
                }
                before = here;
            }
        }
    }
    let Some((_, craft, frame, index, hit, at)) = best else { return };
    let Some(track) = missions.tracks().get(&craft) else { return };
    let (last, next) = passes(&track.legs[index], hit, now, frame);

    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::new("track_hover"),
    ));
    let color = overlay_color(&focused, craft);
    painter.circle_stroke(at, 6.0, egui::Stroke::new(1.5, color));
    let mut lines = vec![track.name.clone()];
    for (label, time) in [("Last", last), ("Next", next)] {
        if let Some(time) = time {
            lines.push(format!("{label} {}", format_sim_time_for_mode(clock.mode, time)));
        }
    }
    let galley = painter.layout_no_wrap(lines.join("\n"), egui::FontId::proportional(12.0), color);
    let corner = at + egui::vec2(12.0, 10.0);
    let backing = egui::Rect::from_min_size(corner, galley.size()).expand(4.0);
    painter.rect_filled(backing, 3.0, egui::Color32::from_black_alpha(190));
    painter.galley(corner, galley, color);

    if clicked {
        menu.open(cursor, craft, next.or(last).unwrap_or(hit), Vec::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use em_mission::{Event, EventId, EventKind, MissionLog, Options, OrbitElements, compile};
    use em_sim::presets::soi_test;
    use em_sim::propagate;
    use em_sim::system::System;

    /// A point on a closed orbit is passed once a period, but only while the leg lasts.
    #[test]
    fn passes_repeat_by_the_period_and_stop_at_the_legs_ends() {
        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        propagate::evaluate_at(&mut system, Instant::J2000);
        let craft = CraftId::from_u128(1);
        let at = |seconds: f64| Instant::J2000 + TimeDelta::from_seconds(seconds);
        let event = |id, time, kind| Event {
            id: EventId::from_u128(id),
            author: em_mission::AuthorId::from_u128(1),
            craft,
            time,
            kind,
        };
        let mut log = MissionLog::new();
        log.insert(event(1, at(0.0), EventKind::Deploy {
            name: "Ship".into(),
            mass_kg: 1_000.0,
            propulsion: None,
            primary: "Earth".into(),
            orbit: OrbitElements::circular(6.771e6, 0.0),
        }));
        let open = compile(&system, &log, &Options::default());
        let leg = &open.tracks[&craft].legs[0];
        let period = leg.period().unwrap().to_seconds();
        let hit = at(100.0);

        let (last, next) = passes(leg, hit, at(2.5 * period), Frame::Primary);
        assert!((last.unwrap() - at(100.0 + 2.0 * period)).to_seconds().abs() < 1e-6);
        assert!((next.unwrap() - at(100.0 + 3.0 * period)).to_seconds().abs() < 1e-6);
        // Before the craft first reaches the point.
        assert_eq!(passes(leg, hit, at(50.0), Frame::Primary), (None, Some(hit)));

        log.insert(event(2, at(1.5 * period), EventKind::End));
        let ended = compile(&system, &log, &Options::default());
        let leg = &ended.tracks[&craft].legs[0];
        let (last, next) = passes(leg, hit, at(5.0 * period), Frame::Primary);
        // In the ecliptic frame the craft is at a drawn point once.
        assert_eq!(passes(leg, hit, at(5.0 * period), Frame::Ecliptic), (Some(hit), None));
        let _ = (last, next);
        assert!((last.unwrap() - at(100.0 + period)).to_seconds().abs() < 1e-6);
        assert_eq!(next, None);
    }
}
