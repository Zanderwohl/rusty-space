use bevy::prelude::*;
use bevy_egui::{egui, EguiContexts};

use std::collections::HashSet;

use em_sim::id::BodyIndex;
use em_sim::system::System;
use em_sim::universe::TagState;

use crate::body::universe::save::ViewSettings;
use crate::gui::planetarium::FocusedBodyState;
use crate::gui::style::vfd;
use crate::sim::world::SimSystem;

const BUTTON_SIZE: f32 = 24.0;
const BUTTON_SPACING: f32 = 4.0;
const DOT_RADIUS: f32 = 4.0;
const DOT_OFFSET: f32 = 6.0;
const PANEL_MARGIN: f32 = 12.0;
const HOVER_LABEL_GAP: f32 = 8.0;

const TAG_ORDER: &[&str] = &[
    "Star",
    "Planet",
    "Major Planet",
    "Minor Planet",
    "Moon",
    "Major Moon",
    "Minor Moon",
    "Barycenter",
];

/// The tag every craft's body carries.
const CRAFT_TAG: &str = em_mission::install::CRAFT_TAG;
use crate::body::universe::save::PRIMARY_TAG;

/// Keeps the members of the two tags that follow the simulation: every craft, and the
/// selected body's primaries. Their rows are on by default.
pub fn sync_followed_tags(
    mut view_settings: ResMut<ViewSettings>,
    system: Res<SimSystem>,
    focused: Res<FocusedBodyState>,
) {
    let system = &system.0;
    let craft = || system.indices().filter(|&body| em_mission::install::is_craft(system, body));
    let primaries = || {
        let selected = focused.current_body_id.as_deref().and_then(|id| system.by_name(id));
        std::iter::successors(selected.and_then(|body| system.parent(body)), |&body| system.parent(body))
    };
    sync_tag(&mut view_settings, system, CRAFT_TAG, craft);
    sync_tag(&mut view_settings, system, PRIMARY_TAG, primaries);
}

/// Compared before anything is built or written: this runs every frame, and writing would
/// mark the settings changed.
fn sync_tag<I: Iterator<Item = BodyIndex>>(
    view_settings: &mut ResMut<ViewSettings>,
    system: &System,
    tag: &str,
    bodies: impl Fn() -> I,
) {
    let current = view_settings.tags.get(tag);
    let same = current.is_some_and(|state| {
        bodies().count() == state.members.len()
            && bodies().all(|body| state.members.contains(&system.info(body).id))
    });
    if same {
        return;
    }
    let members: HashSet<String> = bodies().map(|body| system.info(body).id.clone()).collect();
    view_settings
        .tags
        .entry(tag.to_string())
        .or_insert(TagState { shown: true, trajectory: true, ..Default::default() })
        .members = members;
}

#[derive(Clone, PartialEq)]
enum Row {
    Selected,
    All,
    /// A tag and the name shown for it.
    Tag(String, String),
}

pub fn show_hide_panel_widget(
    mut contexts: EguiContexts,
    mut view_settings: ResMut<ViewSettings>,
) {
    let ctx = contexts.ctx_mut();
    if ctx.is_err() {
        return;
    }
    let ctx = ctx.unwrap();

    let panel_bg = to_egui_color(vfd::PANEL_BG);
    let border = to_egui_color(vfd::BUTTON_BORDER);
    let text_color = to_egui_color(vfd::TEXT);
    let text_dim = to_egui_color(vfd::TEXT_DIM);
    let button_bg = to_egui_color(vfd::BUTTON_BG);
    let button_hover = to_egui_color(vfd::BUTTON_HOVER);

    let mut rows = vec![Row::Selected];
    for (tag, name) in [(CRAFT_TAG, "Craft"), (PRIMARY_TAG, "Primary")] {
        if view_settings.tags.contains_key(tag) {
            rows.push(Row::Tag(tag.to_string(), name.to_string()));
        }
    }
    rows.push(Row::All);
    rows.extend(build_ordered_tags(&view_settings).into_iter().map(|tag| Row::Tag(tag.clone(), tag)));
    let panel_height = rows.len() as f32 * (BUTTON_SIZE + BUTTON_SPACING) - BUTTON_SPACING;

    let mut hovered_label: Option<(egui::Pos2, String)> = None;
    let mut clicked: Option<Row> = None;

    egui::Area::new("show_hide_panel".into())
        .anchor(egui::Align2::LEFT_CENTER, egui::vec2(PANEL_MARGIN, 0.0))
        .show(ctx, |ui| {
            ui.set_min_height(panel_height);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = BUTTON_SPACING;

                for row in &rows {
                    let (labels, trajectory, name) = match row {
                        Row::Selected => (
                            view_settings.show_selected_labels,
                            view_settings.show_selected_trajectories,
                            "Selected",
                        ),
                        Row::All => (view_settings.show_labels, view_settings.show_trajectories, "All"),
                        Row::Tag(tag, name) => {
                            let Some(state) = view_settings.tags.get(tag) else { continue };
                            (state.shown, state.trajectory, name.as_str())
                        }
                    };
                    let response = draw_show_hide_button(
                        ui,
                        labels,
                        trajectory,
                        text_color,
                        text_dim,
                        button_bg,
                        button_hover,
                        border,
                    );
                    if response.clicked() {
                        clicked = Some(row.clone());
                    }
                    if response.hovered() {
                        let pos = egui::pos2(
                            response.rect.right() + HOVER_LABEL_GAP,
                            response.rect.center().y,
                        );
                        hovered_label = Some((pos, name.to_string()));
                    }
                }
            });
        });

    match clicked {
        Some(Row::Selected) => {
            (view_settings.show_selected_labels, view_settings.show_selected_trajectories) =
                cycle_state(view_settings.show_selected_labels, view_settings.show_selected_trajectories);
        }
        Some(Row::All) => {
            (view_settings.show_labels, view_settings.show_trajectories) =
                cycle_state(view_settings.show_labels, view_settings.show_trajectories);
        }
        Some(Row::Tag(tag, _)) => {
            if let Some(state) = view_settings.tags.get_mut(&tag) {
                (state.shown, state.trajectory) = cycle_state(state.shown, state.trajectory);
            }
        }
        None => {}
    }

    if let Some((pos, label)) = hovered_label {
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Tooltip,
            egui::Id::new("show_hide_hover_label"),
        ));
        let font = egui::FontId::proportional(12.0);
        let galley = painter.layout_no_wrap(label, font.clone(), text_color);
        let text_size = galley.size();
        let padding = egui::vec2(6.0, 2.0);
        let bg_rect = egui::Rect::from_min_size(
            egui::pos2(pos.x, pos.y - text_size.y / 2.0 - padding.y),
            text_size + padding * 2.0,
        );
        painter.rect_filled(bg_rect, 0.0, panel_bg);
        painter.galley(
            egui::pos2(bg_rect.left() + padding.x, bg_rect.top() + padding.y),
            galley,
            text_color,
        );
    }
}

fn draw_show_hide_button(
    ui: &mut egui::Ui,
    labels_on: bool,
    trajectory_on: bool,
    active_color: egui::Color32,
    inactive_color: egui::Color32,
    button_bg: egui::Color32,
    button_hover: egui::Color32,
    border_color: egui::Color32,
) -> egui::Response {
    let desired_size = egui::vec2(BUTTON_SIZE, BUTTON_SIZE);
    let (rect, response) = ui.allocate_exact_size(desired_size, egui::Sense::click());

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();

        let fill = if response.hovered() {
            button_hover
        } else {
            button_bg
        };
        painter.rect_filled(rect, 2.0, fill);
        painter.rect_stroke(
            rect,
            2.0,
            egui::Stroke::new(1.0_f32, border_color),
            egui::StrokeKind::Middle,
        );

        let top_left_dot = egui::pos2(rect.left() + DOT_OFFSET, rect.top() + DOT_OFFSET);
        let bottom_right_dot =
            egui::pos2(rect.right() - DOT_OFFSET, rect.bottom() - DOT_OFFSET);

        let label_color = if labels_on { active_color } else { inactive_color };
        painter.circle_filled(top_left_dot, DOT_RADIUS, label_color);
        painter.circle_stroke(top_left_dot, DOT_RADIUS, egui::Stroke::new(1.0_f32, active_color));

        let traj_color = if trajectory_on {
            active_color
        } else {
            inactive_color
        };
        painter.circle_filled(bottom_right_dot, DOT_RADIUS, traj_color);
        painter.circle_stroke(
            bottom_right_dot,
            DOT_RADIUS,
            egui::Stroke::new(1.0_f32, active_color),
        );
    }

    response
}

fn cycle_state(labels: bool, trajectory: bool) -> (bool, bool) {
    match (labels, trajectory) {
        (false, false) => (true, false),
        (true, false) => (false, true),
        (false, true) => (true, true),
        (true, true) => (false, false),
    }
}

fn build_ordered_tags(view_settings: &ViewSettings) -> Vec<String> {
    let mut result: Vec<String> = Vec::new();

    for preset_tag in TAG_ORDER {
        if view_settings.tags.contains_key(*preset_tag) {
            result.push((*preset_tag).to_string());
        }
    }

    let mut extra_tags: Vec<String> = view_settings
        .tags
        .keys()
        .filter(|k| !TAG_ORDER.contains(&k.as_str()) && ![CRAFT_TAG, PRIMARY_TAG].contains(&k.as_str()))
        .cloned()
        .collect();
    extra_tags.sort();
    result.extend(extra_tags);

    result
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
    use bevy::ecs::system::RunSystemOnce;
    use em_foundations::time::Instant;
    use em_sim::presets::soi_test;
    use em_sim::propagate;

    use super::*;

    /// The Primary row has to reach the selected body's primary and every body above it,
    /// and follow the selection.
    #[test]
    fn the_primary_tag_holds_every_body_the_selected_one_orbits() {
        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        propagate::evaluate_at(&mut system, Instant::J2000);
        let id = |name: &str| system.info(system.by_name(name).unwrap()).id.clone();
        let luna = id("Luna");
        let earth = id("Earth");
        let star = system.info(system.parent(system.by_name("Earth").unwrap()).unwrap()).id.clone();

        let mut world = World::new();
        world.insert_resource(SimSystem(system));
        world.insert_resource(ViewSettings::default());
        world.insert_resource(FocusedBodyState { current_body_id: Some(luna), ..Default::default() });
        world.run_system_once(sync_followed_tags).unwrap();
        let tags = &world.resource::<ViewSettings>().tags;
        assert_eq!(tags[PRIMARY_TAG].members, HashSet::from([earth.clone(), star.clone()]));
        assert!(tags[PRIMARY_TAG].shown && tags[PRIMARY_TAG].trajectory);
        assert!(tags[CRAFT_TAG].members.is_empty());

        world.resource_mut::<ViewSettings>().tags.get_mut(PRIMARY_TAG).unwrap().trajectory = false;
        world.resource_mut::<FocusedBodyState>().current_body_id = Some(earth);
        world.run_system_once(sync_followed_tags).unwrap();
        let primary = &world.resource::<ViewSettings>().tags[PRIMARY_TAG];
        assert_eq!(primary.members, HashSet::from([star]));
        assert!(!primary.trajectory, "the row's state outlives a change of selection");
    }
}
