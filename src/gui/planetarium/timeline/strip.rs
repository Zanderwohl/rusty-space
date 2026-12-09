//! The strip's entities: built once, rows rebuilt when the tracks change, and everything
//! placed each frame from the view.

use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};

use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use em_mission::{CraftId, EventKind, KeyframeKind, Motion, Track};
use em_sim::id::BodyId;
use em_ui::timeline;

use crate::gui::planetarium::{FocusedBodyState, MissionClockSettings};
use crate::gui::style::vfd;
use crate::missions::Missions;
use crate::sim::SimTime;

use super::{LABEL_WIDTH, MAX_ROWS, ROW_HEIGHT, RULER_HEIGHT, Timeline, ruler};

const TICK_POOL: usize = 40;
const GLYPH_SIZE: f32 = 9.0;
/// Marks closer than this are drawn as one with a count.
pub(super) const MERGE_PX: f32 = 10.0;
const ISSUE_COLOR: Color = Color::srgb(1.0, 0.25, 0.2);
const LEG_COLORS: [Color; 5] = [
    Color::srgb(0.20, 0.55, 0.40),
    Color::srgb(0.25, 0.45, 0.70),
    Color::srgb(0.55, 0.40, 0.65),
    Color::srgb(0.60, 0.50, 0.25),
    Color::srgb(0.30, 0.60, 0.62),
];

#[derive(Resource)]
pub struct Strip {
    root: Entity,
    rows: Entity,
    head: Entity,
    /// The rectangle a drag selects with.
    selecting: Entity,
    tab_label: Entity,
    /// (line, label)
    ticks: Vec<(Entity, Entity)>,
    built: Option<u64>,
    ticks_for: Option<(u64, u64, u32, u8)>,
}

#[derive(Component)]
pub struct RowLabel(CraftId);

const SELECTED_LABEL: Color = Color::srgb(1.0, 0.55, 0.12);
const SELECTED_MARK: Color = Color::WHITE;

pub fn color_row_labels(
    focused: Res<FocusedBodyState>,
    mut labels: Query<(&RowLabel, &mut TextColor)>,
) {
    for (label, mut color) in &mut labels {
        let selected = focused.is_focused(&em_mission::install::body_name(label.0));
        let wanted = if selected { SELECTED_LABEL } else { vfd::TEXT };
        if color.0 != wanted {
            color.0 = wanted;
        }
    }
}

/// A rectangle spanning a stretch of time. `to: None` runs to the right edge.
#[derive(Component)]
pub struct Bar {
    from: f64,
    to: Option<f64>,
    min_px: f32,
}

pub struct Mark {
    /// Seconds since J2000.
    pub time: f64,
    pub name: &'static str,
    /// The authored event behind the mark, if it has one.
    pub event: Option<em_mission::EventId>,
    glyph: Entity,
    count: Entity,
}

pub struct Row {
    pub craft: CraftId,
    /// The craft's first instant and its last keyframe, seconds since J2000.
    pub extent: (f64, f64),
    /// In time order.
    pub marks: Vec<Mark>,
}

#[derive(Resource, Default)]
pub struct StripRows(pub Vec<Row>);

fn text(content: &str, size: f32, color: Color) -> impl Bundle {
    (
        Text::new(content),
        TextFont { font_size: FontSize::Px(size), ..default() },
        TextColor(color),
        TextLayout { linebreak: LineBreak::NoWrap, ..default() },
    )
}

fn absolute(left: f32, top: f32, width: f32, height: f32) -> Node {
    Node {
        position_type: PositionType::Absolute,
        left: Val::Px(left),
        top: Val::Px(top),
        width: Val::Px(width),
        height: Val::Px(height),
        ..default()
    }
}

/// The part of a row or of the ruler that time runs across, right of the label column.
fn time_area() -> Node {
    Node {
        position_type: PositionType::Absolute,
        left: Val::Px(LABEL_WIDTH),
        right: Val::Px(0.0),
        top: Val::Px(0.0),
        bottom: Val::Px(0.0),
        overflow: Overflow::clip(),
        ..default()
    }
}

pub fn spawn_strip(mut commands: Commands) {
    let button = |left: f32| Node {
        border: UiRect::all(Val::Px(1.0)),
        justify_content: JustifyContent::Center,
        align_items: AlignItems::Center,
        ..absolute(left, 3.0, 18.0, 18.0)
    };

    let root = commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(0.0),
                bottom: Val::Px(0.0),
                width: Val::Percent(100.0),
                height: Val::Px(RULER_HEIGHT),
                flex_direction: FlexDirection::Column,
                border: UiRect::top(Val::Px(1.0)),
                overflow: Overflow::clip(),
                ..default()
            },
            BackgroundColor(vfd::PANEL_BG),
            BorderColor::all(vfd::BUTTON_BORDER),
        ))
        .id();

    let ruler = commands
        .spawn((
            Node {
                width: Val::Percent(100.0),
                height: Val::Px(RULER_HEIGHT),
                flex_shrink: 0.0,
                border: UiRect::bottom(Val::Px(1.0)),
                ..default()
            },
            BorderColor::all(vfd::TEXT_DIM),
            ChildOf(root),
        ))
        .id();
    let tab = commands
        .spawn((button(super::TAB_LEFT), BackgroundColor(vfd::BUTTON_BG), BorderColor::all(vfd::BUTTON_BORDER), ChildOf(ruler)))
        .id();
    let tab_label = commands.spawn((text("v", 11.0, vfd::TEXT), ChildOf(tab))).id();
    let fit = commands
        .spawn((button(super::FIT_LEFT), BackgroundColor(vfd::BUTTON_BG), BorderColor::all(vfd::BUTTON_BORDER), ChildOf(ruler)))
        .id();
    commands.spawn((text("<>", 9.0, vfd::TEXT), ChildOf(fit)));
    let add = commands
        .spawn((button(super::ADD_LEFT), BackgroundColor(vfd::BUTTON_BG), BorderColor::all(vfd::BUTTON_BORDER), ChildOf(ruler)))
        .id();
    commands.spawn((text("+", 11.0, vfd::TEXT), ChildOf(add)));

    let tick_area = commands.spawn((time_area(), ChildOf(ruler))).id();
    let ticks = (0..TICK_POOL)
        .map(|_| {
            let hidden = |node: Node| Node { display: Display::None, ..node };
            let line = commands
                .spawn((hidden(absolute(0.0, 0.0, 1.0, RULER_HEIGHT)), BackgroundColor(vfd::TEXT_DIM), ChildOf(tick_area)))
                .id();
            let label = commands
                .spawn((text("", 11.0, vfd::TEXT), hidden(Node {
                    position_type: PositionType::Absolute,
                    top: Val::Px(5.0),
                    ..default()
                }), ChildOf(tick_area)))
                .id();
            (line, label)
        })
        .collect();

    let rows = commands
        .spawn((
            Node { width: Val::Percent(100.0), flex_direction: FlexDirection::Column, ..default() },
            ChildOf(root),
        ))
        .id();
    let head = commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                top: Val::Px(0.0),
                bottom: Val::Px(0.0),
                width: Val::Px(1.0),
                ..default()
            },
            BackgroundColor(vfd::AMBER),
            ChildOf(root),
        ))
        .id();

    let selecting = commands
        .spawn((
            Node { display: Display::None, border: UiRect::all(Val::Px(1.0)), ..absolute(0.0, 0.0, 0.0, 0.0) },
            BackgroundColor(vfd::AMBER.with_alpha(0.12)),
            BorderColor::all(vfd::AMBER),
            ChildOf(root),
        ))
        .id();

    commands.insert_resource(Strip { root, rows, head, selecting, tab_label, ticks, built: None, ticks_for: None });
    commands.insert_resource(StripRows::default());
}

pub fn despawn_strip(mut commands: Commands, strip: Option<Res<Strip>>) {
    if let Some(strip) = strip {
        commands.entity(strip.root).despawn();
        commands.remove_resource::<Strip>();
    }
    commands.insert_resource(StripRows::default());
}

enum Shape {
    Square,
    Diamond,
    Circle,
    Tick,
}

/// What a keyframe looks like. Authored events are amber; what the compiler found is the
/// panel's green. `None` for a kind another mark already shows.
fn glyph_of(kind: KeyframeKind) -> Option<(Shape, bool, Color, &'static str)> {
    Some(match kind {
        KeyframeKind::Deploy => (Shape::Square, true, vfd::AMBER, "Deploy"),
        KeyframeKind::Impulse => (Shape::Diamond, true, vfd::AMBER, "Impulse"),
        KeyframeKind::BurnStart => (Shape::Tick, true, vfd::AMBER, "Burn"),
        // The burn's bar ends here.
        KeyframeKind::BurnEnd => return None,
        KeyframeKind::SoiEnter(_) => (Shape::Circle, true, vfd::TEXT, "Sphere entry"),
        KeyframeKind::SoiExit(_) => (Shape::Circle, false, vfd::TEXT, "Sphere exit"),
        KeyframeKind::Separate => (Shape::Diamond, false, vfd::AMBER, "Separation"),
        KeyframeKind::Separated => (Shape::Square, false, vfd::AMBER, "Separated"),
        KeyframeKind::Dock => (Shape::Square, false, vfd::AMBER, "Dock"),
        KeyframeKind::Docked => (Shape::Square, false, vfd::AMBER, "Docked"),
        KeyframeKind::Impact(_) => (Shape::Circle, true, ISSUE_COLOR, "Impact"),
        KeyframeKind::End => (Shape::Tick, true, vfd::TEXT, "End"),
    })
}

fn spawn_glyph(commands: &mut Commands, parent: Entity, shape: Shape, filled: bool, color: Color) -> Entity {
    let (width, height) = match shape {
        Shape::Tick => (2.0, 12.0),
        Shape::Diamond => (GLYPH_SIZE - 1.5, GLYPH_SIZE - 1.5),
        _ => (GLYPH_SIZE, GLYPH_SIZE),
    };
    let mut node = absolute(0.0, 0.5 * (ROW_HEIGHT - height), width, height);
    if !filled {
        node.border = UiRect::all(Val::Px(1.5));
    }
    if matches!(shape, Shape::Circle) {
        node.border_radius = BorderRadius::MAX;
    }
    let turn = if matches!(shape, Shape::Diamond) { 45.0 } else { 0.0 };
    commands
        .spawn((
            node,
            BackgroundColor(if filled { color } else { Color::NONE }),
            BorderColor::all(color),
            Outline { width: Val::Px(1.5), offset: Val::Px(1.5), color: Color::NONE },
            UiTransform::from_rotation(Rot2::degrees(turn)),
            ChildOf(parent),
        ))
        .id()
}

fn leg_color(primary: BodyId) -> Color {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    primary.hash(&mut hasher);
    LEG_COLORS[(hasher.finish() % LEG_COLORS.len() as u64) as usize]
}

/// Tracks in row order: each craft, then the craft separated from it, by start time.
fn row_order(missions: &Missions) -> Vec<(&Track, Option<f64>, usize)> {
    let tracks = missions.tracks();
    let mut parent_of: BTreeMap<CraftId, (CraftId, f64)> = BTreeMap::new();
    for event in missions.log().in_order() {
        if let EventKind::Separate { child, .. } = &event.kind
            && tracks.contains_key(&event.craft)
        {
            parent_of.insert(*child, (event.craft, event.time.to_j2000_seconds()));
        }
    }
    let start = |track: &Track| track.start().map_or(f64::MAX, |t| t.to_j2000_seconds());
    let mut by_start: Vec<&Track> = tracks.values().collect();
    by_start.sort_by(|a, b| start(a).total_cmp(&start(b)));

    fn visit<'a>(
        track: &'a Track,
        separated_at: Option<f64>,
        depth: usize,
        by_start: &[&'a Track],
        parent_of: &BTreeMap<CraftId, (CraftId, f64)>,
        out: &mut Vec<(&'a Track, Option<f64>, usize)>,
    ) {
        out.push((track, separated_at, depth));
        for child in by_start {
            if let Some((parent, time)) = parent_of.get(&child.craft)
                && *parent == track.craft
            {
                visit(child, Some(*time), depth + 1, by_start, parent_of, out);
            }
        }
    }

    let mut out = Vec::new();
    for track in &by_start {
        if !parent_of.contains_key(&track.craft) {
            visit(track, None, 0, &by_start, &parent_of, &mut out);
        }
    }
    out
}

pub fn rebuild_rows(
    mut commands: Commands,
    missions: Res<Missions>,
    strip: Option<ResMut<Strip>>,
    mut rows: ResMut<StripRows>,
) {
    let Some(mut strip) = strip else { return };
    if strip.built == Some(missions.track_revision()) {
        return;
    }
    strip.built = Some(missions.track_revision());
    commands.entity(strip.rows).despawn_children();
    rows.0.clear();

    for (track, separated_at, depth) in row_order(&missions) {
        let row = commands
            .spawn((
                Node { width: Val::Percent(100.0), height: Val::Px(ROW_HEIGHT), flex_shrink: 0.0, ..default() },
                ChildOf(strip.rows),
            ))
            .id();
        let label = commands
            .spawn((
                Node { overflow: Overflow::clip(), ..absolute(0.0, 0.0, LABEL_WIDTH, ROW_HEIGHT) },
                ChildOf(row),
            ))
            .id();
        commands.spawn((
            RowLabel(track.craft),
            text(&track.name, 12.0, vfd::TEXT),
            Node {
                position_type: PositionType::Absolute,
                left: Val::Px(8.0 + 12.0 * depth as f32),
                top: Val::Px(3.0),
                ..default()
            },
            ChildOf(label),
        ));
        let area = commands.spawn((time_area(), ChildOf(row))).id();

        let mut bar = |from: f64, to: Option<f64>, top: f32, height: f32, min_px: f32, color: Color| {
            commands.spawn((
                absolute(0.0, top, 0.0, height),
                BackgroundColor(color),
                Bar { from, to, min_px },
                ChildOf(area),
            ));
        };
        for leg in &track.legs {
            let from = leg.start.to_j2000_seconds();
            let to = leg.end.or(track.end).map(|t| t.to_j2000_seconds());
            bar(from, to, 0.5 * (ROW_HEIGHT - 4.0), 4.0, 1.0, leg_color(leg.primary));
            if matches!(leg.motion, Motion::Burn(_)) {
                bar(from, to, 0.5 * (ROW_HEIGHT - 8.0), 8.0, 2.0, vfd::AMBER.with_alpha(0.6));
            }
        }
        if let Some(time) = separated_at {
            bar(time, Some(time), 0.0, 0.5 * ROW_HEIGHT, 1.0, vfd::TEXT_DIM);
        }

        let mut marks = Vec::new();
        let mut mark = |commands: &mut Commands, time: f64, shape, filled, color, name, event| {
            let glyph = spawn_glyph(commands, area, shape, filled, color);
            let count = commands
                .spawn((
                    text("", 9.0, vfd::TEXT),
                    Node { position_type: PositionType::Absolute, top: Val::Px(0.0), ..default() },
                    ChildOf(area),
                ))
                .id();
            marks.push(Mark { time, name, event, glyph, count });
        };
        for keyframe in &track.keyframes {
            if let Some((shape, filled, color, name)) = glyph_of(keyframe.kind) {
                let event = keyframe.event.map(em_mission::EventId::from_u128);
                mark(&mut commands, keyframe.time.to_j2000_seconds(), shape, filled, color, name, event);
            }
        }
        for issue in missions.issues() {
            if let Some(event) = missions.event(issue.event)
                && event.craft == track.craft
            {
                let time = event.time.to_j2000_seconds();
                mark(&mut commands, time, Shape::Diamond, true, ISSUE_COLOR, "Did not apply", Some(event.id));
            }
        }
        marks.sort_by(|a, b| a.time.total_cmp(&b.time));

        let first = track.start().map_or(0.0, |t| t.to_j2000_seconds());
        let last = marks.last().map_or(first, |mark| mark.time);
        rows.0.push(Row { craft: track.craft, extent: (first, last), marks });
    }
}

fn set<T: PartialEq>(slot: &mut T, value: T) -> bool {
    let changed = *slot != value;
    if changed {
        *slot = value;
    }
    changed
}

/// Place everything from the view. Each write is skipped when the value is already there,
/// so a still strip costs no UI layout.
pub fn layout_strip(
    timeline: Res<Timeline>,
    strip: Option<ResMut<Strip>>,
    rows: Res<StripRows>,
    sim_time: Res<SimTime>,
    clock: Res<MissionClockSettings>,
    window: Query<&Window, With<PrimaryWindow>>,
    missions: Res<Missions>,
    bars: Query<(Entity, &Bar)>,
    mut outlines: Query<&mut Outline>,
    mut nodes: Query<&mut Node>,
    mut texts: Query<&mut Text>,
) {
    let (Some(mut strip), Ok(window)) = (strip, window.single()) else { return };
    let width = (window.width() - LABEL_WIDTH).max(1.0);
    let view = &timeline.view;

    let mut place = |entity: Entity, edit: &dyn Fn(&Node) -> Node| {
        if let Ok(mut node) = nodes.get_mut(entity) {
            let wanted = edit(&node);
            if *node != wanted {
                *node = wanted;
            }
        }
    };
    let shown = |on: bool| if on { Display::Flex } else { Display::None };

    let rows_height = rows.0.len().min(MAX_ROWS) as f32 * ROW_HEIGHT * timeline.open_fraction;
    place(strip.root, &|node| Node { height: Val::Px(RULER_HEIGHT + 1.0 + rows_height), ..node.clone() });
    if let Ok(mut label) = texts.get_mut(strip.tab_label) {
        let wanted = if timeline.open { "v" } else { "^" };
        if label.0 != wanted {
            label.0 = wanted.into();
        }
    }

    let head = view.x_of(sim_time.time.to_j2000_seconds(), width);
    place(strip.head, &|node| Node {
        left: Val::Px(LABEL_WIDTH + head.round()),
        display: shown((0.0..=width).contains(&head)),
        ..node.clone()
    });

    for (entity, bar) in &bars {
        let from = view.x_of(bar.from, width).max(-8.0);
        let to = bar.to.map_or(width + 8.0, |to| view.x_of(to, width).min(width + 8.0));
        place(entity, &|node| Node {
            left: Val::Px(from),
            width: Val::Px((to - from).max(bar.min_px)),
            display: shown(to >= 0.0 && from <= width),
            ..node.clone()
        });
    }

    let (low, high) = timeline.rectangle().unwrap_or_default();
    place(strip.selecting, &|node| Node {
        left: Val::Px(LABEL_WIDTH + low.x.max(0.0)),
        top: Val::Px(low.y.max(RULER_HEIGHT + 1.0)),
        width: Val::Px(high.x - low.x.max(0.0)),
        height: Val::Px((high.y - low.y.max(RULER_HEIGHT + 1.0)).max(0.0)),
        display: shown(timeline.rectangle().is_some()),
        ..node.clone()
    });

    for row in &rows.0 {
        let xs: Vec<f32> = row.marks.iter().map(|mark| view.x_of(mark.time, width)).collect();
        for (first, count) in timeline::clusters(&xs, MERGE_PX) {
            // Only the first of a cluster is drawn, so it stands for the others.
            let cluster = &row.marks[first..first + count];
            let selected = cluster.iter().any(|mark| mark.event.is_some_and(|id| missions.selection().contains(&id)));
            let wanted = if selected { SELECTED_MARK } else { Color::NONE };
            if let Ok(mut outline) = outlines.get_mut(cluster[0].glyph)
                && outline.color != wanted
            {
                outline.color = wanted;
            }
            for (offset, mark) in cluster.iter().enumerate() {
                let x = xs[first];
                let visible = offset == 0 && (-GLYPH_SIZE..=width + GLYPH_SIZE).contains(&x);
                place(mark.glyph, &|node| {
                    let half = match node.width {
                        Val::Px(w) => 0.5 * w,
                        _ => 0.0,
                    };
                    Node { left: Val::Px(x - half), display: shown(visible), ..node.clone() }
                });
                let counted = visible && count > 1;
                place(mark.count, &|node| Node {
                    left: Val::Px(x + 0.5 * GLYPH_SIZE + 2.0),
                    display: shown(counted),
                    ..node.clone()
                });
                if counted
                    && let Ok(mut label) = texts.get_mut(mark.count)
                {
                    let wanted = count.to_string();
                    if label.0 != wanted {
                        label.0 = wanted;
                    }
                }
            }
        }
    }

    let ticks_for = (view.center.to_bits(), view.log_scale.to_bits(), width.to_bits(), clock.mode as u8);
    if set(&mut strip.ticks_for, Some(ticks_for)) {
        let ticks = ruler::ticks(view, width, clock.mode);
        for (index, (line, label)) in strip.ticks.iter().enumerate() {
            let tick = ticks.get(index);
            let x = tick.map_or(0.0, |tick| view.x_of(tick.time, width).round());
            place(*line, &|node| Node { left: Val::Px(x), display: shown(tick.is_some()), ..node.clone() });
            place(*label, &|node| Node { left: Val::Px(x + 4.0), display: shown(tick.is_some()), ..node.clone() });
            if let (Some(tick), Ok(mut text)) = (tick, texts.get_mut(*label))
                && text.0 != tick.label
            {
                text.0.clone_from(&tick.label);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::missions::{demo, recompile_missions};
    use crate::sim::world::SimSystem;
    use em_foundations::time::Instant;
    use em_sim::presets::soi_test;
    use em_sim::system::System;

    /// The demo missions, compiled and laid out in a 1000-pixel window with no renderer.
    fn laid_out() -> App {
        let mut system = System::from_contents(&soi_test()).expect("the test system builds");
        em_sim::propagate::evaluate_at(&mut system, Instant::J2000);
        let mut missions = Missions::default();
        missions.replace_log(demo::log(&system, Instant::J2000).expect("Earth and Luna are present"));

        let mut timeline = Timeline::default();
        timeline.view = timeline::View::new(0.0, 600.0);

        let mut app = App::new();
        app.insert_resource(SimSystem(system))
            .insert_resource(missions)
            .insert_resource(timeline)
            .init_resource::<StripRows>()
            .init_resource::<SimTime>()
            .init_resource::<MissionClockSettings>()
            .add_systems(Startup, spawn_strip)
            .add_systems(Update, (recompile_missions, rebuild_rows, layout_strip).chain());
        app.world_mut().spawn((
            Window { resolution: (1000u32 + LABEL_WIDTH as u32, 600u32).into(), ..default() },
            PrimaryWindow,
        ));
        app.update();
        app.update();
        app
    }

    fn left_of(app: &App, entity: Entity) -> f32 {
        match app.world().get::<Node>(entity).unwrap().left {
            Val::Px(left) => left,
            other => panic!("left is {other:?}"),
        }
    }

    #[test]
    fn a_separated_craft_sits_under_its_parent() {
        let app = laid_out();
        let missions = app.world().resource::<Missions>();
        let names: Vec<&str> = app
            .world()
            .resource::<StripRows>()
            .0
            .iter()
            .map(|row| missions.tracks()[&row.craft].name.as_str())
            .collect();
        let tug = names.iter().position(|name| *name == "Tug").unwrap();
        assert_eq!(names.len(), 4);
        assert_eq!(names[tug + 1], "Probe");
    }

    /// A rectangle takes the events of the marks inside it, on the rows it crosses only.
    #[test]
    fn a_rectangle_takes_the_events_of_the_marks_inside_it() {
        let app = laid_out();
        let rows = app.world().resource::<StripRows>();
        let view = &app.world().resource::<Timeline>().view;
        let row_top = |row: usize| RULER_HEIGHT + 1.0 + row as f32 * ROW_HEIGHT;
        let everything = (Vec2::new(-1.0e9, row_top(0)), Vec2::new(1.0e9, row_top(rows.0.len()) - 1.0));
        let all = crate::gui::planetarium::timeline::events_inside(rows, view, 1000.0, everything);
        let authored: std::collections::BTreeSet<_> =
            rows.0.iter().flat_map(|row| &row.marks).filter_map(|mark| mark.event).collect();
        assert_eq!(all.iter().copied().collect::<std::collections::BTreeSet<_>>(), authored);
        assert_eq!(all.len(), authored.len());

        let first_row = (Vec2::new(-1.0e9, row_top(0) + 2.0), Vec2::new(1.0e9, row_top(0) + 5.0));
        let some = crate::gui::planetarium::timeline::events_inside(rows, view, 1000.0, first_row);
        let wanted: Vec<_> = rows.0[0].marks.iter().filter_map(|mark| mark.event).collect();
        assert!(!some.is_empty() && some.iter().all(|id| wanted.contains(id)) && some.len() < all.len());

        let x = view.x_of(rows.0[0].marks[0].time, 1000.0);
        let before = (Vec2::new(x - 50.0, row_top(0)), Vec2::new(x - 20.0, row_top(0) + 5.0));
        assert!(crate::gui::planetarium::timeline::events_inside(rows, view, 1000.0, before).is_empty());
    }

    #[test]
    fn marks_and_the_head_land_where_the_view_puts_them() {
        let app = laid_out();
        let strip = app.world().resource::<Strip>();
        assert_eq!(left_of(&app, strip.head), LABEL_WIDTH + 500.0);

        let rows = app.world().resource::<StripRows>();
        let missions = app.world().resource::<Missions>();
        let tug = rows.0.iter().find(|row| missions.tracks()[&row.craft].name == "Tug").unwrap();
        let names: Vec<_> = tug.marks.iter().map(|mark| mark.name).collect();
        assert_eq!(names, ["Deploy", "Burn", "Separation"]);
        // The separation is three hours in: 10800 s at 600 s a pixel, right of center.
        let separation = app.world().get::<Node>(tug.marks[2].glyph).unwrap();
        assert_eq!(separation.display, Display::Flex);
        let center = left_of(&app, tug.marks[2].glyph) + 0.5 * (GLYPH_SIZE - 1.5);
        assert!((center - 518.0).abs() < 0.01, "drawn at {center}");
        // The deploy and the burn are 2 px apart, so they draw as one mark with a count.
        assert_eq!(app.world().get::<Node>(tug.marks[1].glyph).unwrap().display, Display::None);
        assert_eq!(app.world().get::<Text>(tug.marks[0].count).unwrap().0, "2");
    }
}
