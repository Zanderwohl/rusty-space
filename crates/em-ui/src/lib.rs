//! Bevy-native menu chrome, shared by both products.
//!
//! Nothing here may know a game or TTRPG rule: it is a panel, some labels and some buttons in
//! a palette the caller chooses.

#![forbid(unsafe_code)]

#[cfg(feature = "egui")]
pub mod egui_text;
pub mod field;
pub mod number;
pub mod picking;
pub mod pointer;
pub mod reticle;
pub mod theme;
pub mod timeline;
pub mod widgets;

pub use theme::{MenuTheme, vfd};
pub use field::{Committed, Entered, NumberField, TextField, Typing};
pub use pointer::Controls;
pub use widgets::{Edge, MenuButton, MenuUi, Reached};

use bevy::prelude::*;

/// Registers the hover response and the number fields. Every screen built with [`MenuUi`] needs it
/// once.
pub struct MenuUiPlugin;

impl Plugin for MenuUiPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(field::FieldPlugin).add_systems(Update, widgets::button_hover_system);
    }
}
