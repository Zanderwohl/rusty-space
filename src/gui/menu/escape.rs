//! Escape menu for the planetarium - handles saving, quitting, and related dialogs.

use std::path::PathBuf;
use bevy::prelude::*;
use bevy_egui::EguiContexts;
use bevy::input_focus::AutoFocus;
use bevy::text::{EditableText, TextCursorStyle};

use crate::missions::Missions;
use crate::sim::world::SimSystem;
use crate::body::universe::save::{
    SaveFormat, UniverseFile, UniverseFileTime, UniversePhysics, ViewSettings,
};
use crate::body::universe::Universe;
use crate::gui::app::AppState;
use crate::sim::SimTime;

use super::{MenuState, UiState, SaveFileMeta};
use em_ui::{MenuTheme, MenuUi};
use crate::gui::style::vfd;

// ============================================================================
// State Machine
// ============================================================================

#[derive(States, Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum EscMenuState {
    #[default]
    Closed,
    Main,
    SaveNag,
    Naming,
    ConfirmOverwrite,
}

// ============================================================================
// Resources
// ============================================================================

#[derive(Resource, Default)]
pub struct EscMenuContext {
    pub intended_name: String,
    pub quit_after_save: bool,
    pub came_from_save_nag: bool,
    pub settings_window_visible: bool,
    pub was_playing_before_open: bool,
    pub restore_playing_on_close: bool,
}

#[derive(Resource, Default)]
pub struct UnsavedChanges(pub bool);

// ============================================================================
// Marker Components for Menu Screens
// ============================================================================

#[derive(Component)]
pub struct EscMenuOverlay;

#[derive(Component)]
pub struct MainMenuScreen;

#[derive(Component)]
pub struct SaveNagScreen;

#[derive(Component)]
pub struct NamingScreen;

#[derive(Component)]
pub struct ConfirmOverwriteScreen;

#[derive(Component)]
pub struct FileNameInput;

// ============================================================================
// Helper Functions
// ============================================================================

pub fn has_save_path(universe: &Universe) -> bool {
    universe
        .path
        .as_ref()
        .is_some_and(|p| p.starts_with("data/saves"))
}

fn file_exists(name: &str) -> bool {
    let path = PathBuf::from("data/saves").join(format!("{}.em", name));
    path.exists()
}

// ============================================================================
// Save Functionality
// ============================================================================

pub fn reconstruct_universe_file(
    sim_time: &SimTime,
    physics: &UniversePhysics,
    view_settings: &ViewSettings,
    system: &em_sim::system::System,
    missions: &em_mission::MissionLog,
    path: Option<PathBuf>,
) -> UniverseFile {
    let time = UniverseFileTime {
        time_julian_days: sim_time.time.to_julian_day(),
        step: sim_time.step,
        gui_speed: sim_time.gui_speed,
        max_frame_time: sim_time.max_frame_time,
    };
    let mut view = view_settings.clone();
    // Kept by the show/hide panel from the simulation. Saved, the members would be read
    // back as tags the bodies carry.
    for followed in [em_mission::install::CRAFT_TAG, crate::body::universe::save::PRIMARY_TAG] {
        if let Some(tag) = view.tags.get_mut(followed) {
            tag.members.clear();
        }
    }
    let mut contents = system.to_contents(time, physics.clone(), view);
    // Craft are rebuilt from the mission log, so a saved copy would only go stale.
    contents.bodies.retain(|body| match body {
        em_sim::universe::SomeBody::CompoundMotiveEntry(entry) => {
            !entry.info.tags.iter().any(|tag| tag == em_mission::install::CRAFT_TAG)
        }
        _ => true,
    });
    UniverseFile { file: path, contents, missions: missions.clone() }
}

pub fn perform_save(
    sim_time: &SimTime,
    physics: &UniversePhysics,
    view_settings: &ViewSettings,
    universe: &mut Universe,
    system: &em_sim::system::System,
    missions: &mut Missions,
    path: PathBuf,
) -> Result<(), String> {
    eprintln!("Saving {} bodies to {:?}", system.len(), path);
    eprintln!("  Time: {} Julian days (J2000 seconds: {})", 
        sim_time.time.to_julian_day(), 
        sim_time.time.to_j2000_seconds());

    let mut universe_file = reconstruct_universe_file(
        sim_time,
        physics,
        view_settings,
        system,
        // A node still being edited is part of what the player sees.
        &missions.log_to_save(),
        Some(path.clone()),
    );

    match universe_file.save_as(path.clone(), SaveFormat::Sqlite) {
        Ok(()) => {
            eprintln!("Save successful!");
            missions.mark_saved();
            universe.path = Some(path);
            Ok(())
        }
        Err(e) => {
            let err_msg = format!("Failed to save: {:?}", e);
            eprintln!("{}", err_msg);
            Err(err_msg)
        }
    }
}

// ============================================================================
// Esc Key Handler
// ============================================================================

pub fn handle_escape_key(
    keys: Res<ButtonInput<KeyCode>>,
    current_state: Res<State<EscMenuState>>,
    mut next_state: ResMut<NextState<EscMenuState>>,
    mut context: ResMut<EscMenuContext>,
    mut sim_time: ResMut<SimTime>,
    mut contexts: EguiContexts,
    track_menu: Option<Res<crate::missions::TrackMenu>>,
    timeline: Option<Res<crate::gui::planetarium::Timeline>>,
) {
    if !keys.just_pressed(KeyCode::Escape) {
        return;
    }
    // This press closes the menu on a track, or puts back events being moved.
    if track_menu.is_some_and(|menu| menu.0.is_some()) || timeline.is_some_and(|timeline| timeline.takes_escape()) {
        return;
    }

    if let Ok(ctx) = contexts.ctx_mut()
        && ctx.egui_wants_keyboard_input() {
            return;
        }

    match current_state.get() {
        EscMenuState::Closed => {
            context.was_playing_before_open = sim_time.playing;
            context.restore_playing_on_close = true;
            sim_time.playing = false;
            next_state.set(EscMenuState::Main);
        }
        _ => next_state.set(EscMenuState::Closed),
    }
}

// ============================================================================
// Dirty Tracking
// ============================================================================

pub fn track_unsaved_changes(
    sim_time: Res<SimTime>,
    missions: Res<Missions>,
    mut unsaved: ResMut<UnsavedChanges>,
) {
    if sim_time.is_changed() && sim_time.playing {
        unsaved.0 = true;
    }
    if missions.has_unsaved() && !unsaved.0 {
        unsaved.0 = true;
    }
}

// ============================================================================
// UI Building Helpers
// ============================================================================

fn spawn_overlay(commands: &mut Commands) -> Entity {
    commands
        .spawn((
            Node {
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                position_type: PositionType::Absolute,
                justify_content: JustifyContent::Center,
                align_items: AlignItems::Center,
                ..default()
            },
            BackgroundColor(vfd::OVERLAY_BACKDROP),
            EscMenuOverlay,
            GlobalZIndex(100),
        ))
        .id()
}

#[derive(Component, Clone)]
pub enum MenuAction {
    Resume,
    Settings,
    Save,
    Quit,
    SaveAndQuit,
    QuitWithoutSaving,
    Back,
    ConfirmSave,
    CancelNaming,
    Overwrite,
}

// ============================================================================
// Main Menu Screen
// ============================================================================

pub fn setup_main_menu(mut commands: Commands) {
    let overlay = spawn_overlay(&mut commands);
    commands.entity(overlay).insert(MainMenuScreen);

    let mut ui = MenuUi::new(&mut commands, MenuTheme::VFD);
    let panel = ui.panel(overlay);
    ui.title(panel, "Paused");
    ui.button(panel, "Resume", MenuAction::Resume);
    ui.button(panel, "Settings", MenuAction::Settings);
    ui.button(panel, "Save", MenuAction::Save);
    ui.button(panel, "Quit", MenuAction::Quit);
}

pub fn cleanup_main_menu(
    mut commands: Commands,
    query: Query<Entity, With<MainMenuScreen>>,
) {
    for entity in &query {
        commands.entity(entity).despawn();
    }
}

pub fn handle_main_menu_buttons(
    interaction_query: Query<(&Interaction, &MenuAction), (Changed<Interaction>, With<Button>)>,
    mut next_esc_state: ResMut<NextState<EscMenuState>>,
    mut next_app_state: ResMut<NextState<AppState>>,
    mut next_menu_state: ResMut<NextState<MenuState>>,
    mut context: ResMut<EscMenuContext>,
    mut unsaved: ResMut<UnsavedChanges>,
    mut ui_state: ResMut<UiState>,
    mut universe: ResMut<Universe>,
    sim_time: Res<SimTime>,
    physics: Res<UniversePhysics>,
    view_settings: Res<ViewSettings>,
    system: Res<SimSystem>,
    mut missions: ResMut<Missions>,
) {
    for (interaction, action) in &interaction_query {
        if *interaction != Interaction::Pressed {
            continue;
        }

        match action {
            MenuAction::Resume => {
                next_esc_state.set(EscMenuState::Closed);
            }
            MenuAction::Settings => {
                context.settings_window_visible = true;
                context.restore_playing_on_close = false;
                next_esc_state.set(EscMenuState::Closed);
            }
            MenuAction::Save => {
                context.quit_after_save = false;
                context.came_from_save_nag = false;
                
                if has_save_path(&universe) {
                    if let Some(path) = universe.path.clone()
                        && perform_save(
                            &sim_time,
                            &physics,
                            &view_settings,
                            &mut universe,
                            &system.0,
                            &mut missions,
                            path,
                        ).is_ok() {
                            unsaved.0 = false;
                        }
                    next_esc_state.set(EscMenuState::Closed);
                } else {
                    next_esc_state.set(EscMenuState::Naming);
                }
            }
            MenuAction::Quit => {
                if unsaved.0 {
                    next_esc_state.set(EscMenuState::SaveNag);
                } else {
                    context.restore_playing_on_close = false;
                    ui_state.current_save = None;
                    next_esc_state.set(EscMenuState::Closed);
                    next_app_state.set(AppState::MainMenu);
                    next_menu_state.set(MenuState::Planetarium);
                }
            }
            _ => {}
        }
    }
}

// ============================================================================
// Save Nag Screen
// ============================================================================

pub fn setup_save_nag(mut commands: Commands) {
    let overlay = spawn_overlay(&mut commands);
    commands.entity(overlay).insert(SaveNagScreen);

    let mut ui = MenuUi::new(&mut commands, MenuTheme::VFD);
    let panel = ui.panel(overlay);
    ui.title(panel, "Unsaved Changes");
    ui.message(panel, "You have unsaved changes.");
    ui.button(panel, "Save and Quit", MenuAction::SaveAndQuit);
    ui.button(panel, "Quit without Saving", MenuAction::QuitWithoutSaving);
    ui.button(panel, "Back", MenuAction::Back);
}

pub fn cleanup_save_nag(
    mut commands: Commands,
    query: Query<Entity, With<SaveNagScreen>>,
) {
    for entity in &query {
        commands.entity(entity).despawn();
    }
}

pub fn handle_save_nag_buttons(
    interaction_query: Query<(&Interaction, &MenuAction), (Changed<Interaction>, With<Button>)>,
    mut next_esc_state: ResMut<NextState<EscMenuState>>,
    mut next_app_state: ResMut<NextState<AppState>>,
    mut next_menu_state: ResMut<NextState<MenuState>>,
    mut context: ResMut<EscMenuContext>,
    mut unsaved: ResMut<UnsavedChanges>,
    mut ui_state: ResMut<UiState>,
    mut universe: ResMut<Universe>,
    sim_time: Res<SimTime>,
    physics: Res<UniversePhysics>,
    view_settings: Res<ViewSettings>,
    system: Res<SimSystem>,
    mut missions: ResMut<Missions>,
) {
    for (interaction, action) in &interaction_query {
        if *interaction != Interaction::Pressed {
            continue;
        }

        match action {
            MenuAction::SaveAndQuit => {
                context.quit_after_save = true;
                context.came_from_save_nag = true;
                context.restore_playing_on_close = false;
                
                if has_save_path(&universe) {
                    if let Some(path) = universe.path.clone()
                        && perform_save(
                            &sim_time,
                            &physics,
                            &view_settings,
                            &mut universe,
                            &system.0,
                            &mut missions,
                            path,
                        ).is_ok() {
                            unsaved.0 = false;
                        }
                    ui_state.current_save = None;
                    next_esc_state.set(EscMenuState::Closed);
                    next_app_state.set(AppState::MainMenu);
                    next_menu_state.set(MenuState::Planetarium);
                } else {
                    next_esc_state.set(EscMenuState::Naming);
                }
            }
            MenuAction::QuitWithoutSaving => {
                context.restore_playing_on_close = false;
                ui_state.current_save = None;
                next_esc_state.set(EscMenuState::Closed);
                next_app_state.set(AppState::MainMenu);
                next_menu_state.set(MenuState::Planetarium);
            }
            MenuAction::Back => {
                next_esc_state.set(EscMenuState::Main);
            }
            _ => {}
        }
    }
}

// ============================================================================
// Naming Screen
// ============================================================================

pub fn setup_naming(mut commands: Commands, mut context: ResMut<EscMenuContext>) {
    context.intended_name.clear();

    let overlay = spawn_overlay(&mut commands);
    commands.entity(overlay).insert(NamingScreen);

    let mut ui = MenuUi::new(&mut commands, MenuTheme::VFD);
    let panel = ui.panel(overlay);
    ui.title(panel, "Save As");
    ui.message(panel, "Enter a name for your save file:");

    let input = commands
        .spawn((
            // A file name, so newlines are meaningless and wrapping would hide the tail.
            EditableText { allow_newlines: false, ..default() },
            TextCursorStyle::default(),
            TextLayout::no_wrap(),
            TextFont { font_size: FontSize::Px(18.0), ..default() },
            TextColor(vfd::TEXT),
            // The naming screen exists only to be typed into.
            AutoFocus,
            Node {
                width: Val::Px(300.0),
                height: Val::Px(40.0),
                border: UiRect::all(Val::Px(2.0)),
                padding: UiRect::axes(Val::Px(10.0), Val::Px(8.0)),
                margin: UiRect::bottom(Val::Px(10.0)),
                align_items: AlignItems::Center,
                justify_content: JustifyContent::FlexStart,
                ..default()
            },
            BackgroundColor(Color::srgb(0.05, 0.12, 0.08)),
            BorderColor::all(vfd::BUTTON_BORDER),
            FileNameInput,
        ))
        .id();
    commands.entity(panel).add_child(input);

    let mut ui = MenuUi::new(&mut commands, MenuTheme::VFD);
    ui.button(panel, "Save", MenuAction::ConfirmSave);
    ui.button(panel, "Cancel", MenuAction::CancelNaming);
}

pub fn cleanup_naming(
    mut commands: Commands,
    query: Query<Entity, With<NamingScreen>>,
) {
    for entity in &query {
        commands.entity(entity).despawn();
    }
}

pub fn handle_naming_buttons(
    interaction_query: Query<(&Interaction, &MenuAction), (Changed<Interaction>, With<Button>)>,
    text_input_query: Query<&EditableText, With<FileNameInput>>,
    mut next_esc_state: ResMut<NextState<EscMenuState>>,
    mut next_app_state: ResMut<NextState<AppState>>,
    mut next_menu_state: ResMut<NextState<MenuState>>,
    mut context: ResMut<EscMenuContext>,
    mut unsaved: ResMut<UnsavedChanges>,
    mut ui_state: ResMut<UiState>,
    sim_time: Res<SimTime>,
    physics: Res<UniversePhysics>,
    view_settings: Res<ViewSettings>,
    system: Res<SimSystem>,
    mut universe: ResMut<Universe>,
    mut missions: ResMut<Missions>,
) {
    for (interaction, action) in &interaction_query {
        if *interaction != Interaction::Pressed {
            continue;
        }

        match action {
            MenuAction::ConfirmSave => {
                // `value()` is split around any in-flight IME preedit, so it arrives in pieces.
                let name = text_input_query
                    .iter()
                    .next()
                    .map(|buf| buf.value().into_iter().collect::<String>())
                    .unwrap_or_default()
                    .trim()
                    .to_string();

                if name.is_empty() {
                    continue;
                }

                context.intended_name = name.clone();

                if file_exists(&name) {
                    next_esc_state.set(EscMenuState::ConfirmOverwrite);
                } else {
                    let path = PathBuf::from("data/saves").join(format!("{}.em", name));
                    match perform_save(
                        &sim_time,
                        &physics,
                        &view_settings,
                        &mut universe,
                        &system.0,
                        &mut missions,
                        path.clone(),
                    ) {
                        Ok(()) => {
                            unsaved.0 = false;
                            ui_state.current_save = Some(SaveFileMeta {
                                path: path.clone(),
                                file_name: format!("{}.em", name),
                            });

                            if context.quit_after_save {
                                ui_state.current_save = None;
                                next_esc_state.set(EscMenuState::Closed);
                                next_app_state.set(AppState::MainMenu);
                                next_menu_state.set(MenuState::Planetarium);
                            } else {
                                next_esc_state.set(EscMenuState::Closed);
                            }
                        }
                        Err(e) => {
                            eprintln!("Failed to save file: {}", e);
                        }
                    }
                }
            }
            MenuAction::CancelNaming => {
                if context.came_from_save_nag {
                    next_esc_state.set(EscMenuState::SaveNag);
                } else {
                    next_esc_state.set(EscMenuState::Main);
                }
            }
            _ => {}
        }
    }
}

// ============================================================================
// Confirm Overwrite Screen
// ============================================================================

pub fn setup_confirm_overwrite(mut commands: Commands, context: Res<EscMenuContext>) {
    let overlay = spawn_overlay(&mut commands);
    commands.entity(overlay).insert(ConfirmOverwriteScreen);

    let mut ui = MenuUi::new(&mut commands, MenuTheme::VFD);
    let panel = ui.panel(overlay);
    ui.title(panel, "Confirm Overwrite");
    ui.message(panel, &format!("\"{}\" already exists. Overwrite?", context.intended_name));
    ui.button(panel, "Overwrite", MenuAction::Overwrite);
    ui.button(panel, "Back", MenuAction::Back);
}

pub fn cleanup_confirm_overwrite(
    mut commands: Commands,
    query: Query<Entity, With<ConfirmOverwriteScreen>>,
) {
    for entity in &query {
        commands.entity(entity).despawn();
    }
}

pub fn handle_confirm_overwrite_buttons(
    interaction_query: Query<(&Interaction, &MenuAction), (Changed<Interaction>, With<Button>)>,
    mut next_esc_state: ResMut<NextState<EscMenuState>>,
    mut next_app_state: ResMut<NextState<AppState>>,
    mut next_menu_state: ResMut<NextState<MenuState>>,
    context: Res<EscMenuContext>,
    mut unsaved: ResMut<UnsavedChanges>,
    mut ui_state: ResMut<UiState>,
    sim_time: Res<SimTime>,
    physics: Res<UniversePhysics>,
    view_settings: Res<ViewSettings>,
    system: Res<SimSystem>,
    mut universe: ResMut<Universe>,
    mut missions: ResMut<Missions>,
) {
    for (interaction, action) in &interaction_query {
        if *interaction != Interaction::Pressed {
            continue;
        }

        match action {
            MenuAction::Overwrite => {
                let path = PathBuf::from("data/saves").join(format!("{}.em", context.intended_name));
                match perform_save(
                    &sim_time,
                    &physics,
                    &view_settings,
                    &mut universe,
                    &system.0,
                    &mut missions,
                    path.clone(),
                ) {
                    Ok(()) => {
                        unsaved.0 = false;
                        ui_state.current_save = Some(SaveFileMeta {
                            path: path.clone(),
                            file_name: format!("{}.em", context.intended_name),
                        });

                        if context.quit_after_save {
                            ui_state.current_save = None;
                            next_esc_state.set(EscMenuState::Closed);
                            next_app_state.set(AppState::MainMenu);
                            next_menu_state.set(MenuState::Planetarium);
                        } else {
                            next_esc_state.set(EscMenuState::Closed);
                        }
                    }
                    Err(e) => {
                        eprintln!("Failed to save file: {}", e);
                    }
                }
            }
            MenuAction::Back => {
                next_esc_state.set(EscMenuState::Naming);
            }
            _ => {}
        }
    }
}

// ============================================================================
// Context Reset on Menu Close
// ============================================================================

pub fn reset_context_on_close(mut context: ResMut<EscMenuContext>, mut sim_time: ResMut<SimTime>) {
    if context.restore_playing_on_close {
        sim_time.playing = context.was_playing_before_open;
    }

    context.intended_name.clear();
    context.quit_after_save = false;
    context.came_from_save_nag = false;
    context.was_playing_before_open = false;
    context.restore_playing_on_close = false;
}

// ============================================================================
// Plugin Registration Helper
// ============================================================================

pub struct EscapeMenuPlugin;

impl Plugin for EscapeMenuPlugin {
    fn build(&self, app: &mut App) {
        // `EditableTextInputPlugin` arrives with `DefaultPlugins`; nothing to register here.
        app.insert_state(EscMenuState::Closed)
            .init_resource::<EscMenuContext>()
            .init_resource::<UnsavedChanges>()
            .add_systems(
                Update,
                (
                    handle_escape_key,
                    track_unsaved_changes,
                )
                    .run_if(in_state(AppState::Planetarium)),
            )
            .add_systems(OnEnter(EscMenuState::Main), setup_main_menu)
            .add_systems(OnExit(EscMenuState::Main), cleanup_main_menu)
            .add_systems(
                Update,
                handle_main_menu_buttons.run_if(in_state(EscMenuState::Main)),
            )
            .add_systems(OnEnter(EscMenuState::SaveNag), setup_save_nag)
            .add_systems(OnExit(EscMenuState::SaveNag), cleanup_save_nag)
            .add_systems(
                Update,
                handle_save_nag_buttons.run_if(in_state(EscMenuState::SaveNag)),
            )
            .add_systems(OnEnter(EscMenuState::Naming), setup_naming)
            .add_systems(OnExit(EscMenuState::Naming), cleanup_naming)
            .add_systems(
                Update,
                handle_naming_buttons.run_if(in_state(EscMenuState::Naming)),
            )
            .add_systems(OnEnter(EscMenuState::ConfirmOverwrite), setup_confirm_overwrite)
            .add_systems(OnExit(EscMenuState::ConfirmOverwrite), cleanup_confirm_overwrite)
            .add_systems(
                Update,
                handle_confirm_overwrite_buttons.run_if(in_state(EscMenuState::ConfirmOverwrite)),
            )
            .add_systems(OnEnter(EscMenuState::Closed), reset_context_on_close);
    }
}
