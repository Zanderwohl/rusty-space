//! SQLite-based save/load system for .em (Exotic Matters) save files.
//!
//! Uses a fully normalized database structure - no JSON blobs.

use std::path::PathBuf;
use std::collections::HashMap;
use bevy::math::{DQuat, DVec3};
use rusqlite::{Connection, params};

use crate::body::appearance::{Appearance, AppearanceColor, DebugBall, StarBall};
use crate::body::motive::info::{BodyInfo, BodyRotation, RotationEpoch, RotationMode};
use crate::body::motive::kepler_motive::{
    KeplerMotive, KeplerShape, KeplerRotation, KeplerEpoch,
    EccentricitySMA, Apsides,
    KeplerEulerAngles, KeplerFlatAngles, KeplerPrecessingEulerAngles,
    MeanAnomalyAtEpoch, TrueAnomalyAtEpoch, MeanAnomalyAtJ2000,
};
use crate::body::motive::{Motive, MotiveSelection, TransitionEvent};
use em_mission::{EventId, MissionLog};
use em_sim::motive::Lifetime;
use crate::body::universe::save::{
    UniverseFileContents, UniverseFileTime, UniversePhysics, ViewSettings,
    SomeBody, CompoundMotiveEntry,
};
use crate::foundations::time::{Instant, TimeDelta};
use crate::body::universe::save::TagState;
use crate::util::bitfutz;

use super::migrations;

/// Error type for SQLite save operations
#[derive(Debug)]
pub enum SqliteSaveError {
    Sqlite(rusqlite::Error),
    InvalidData(String),
    IO(std::io::Error),
}

impl From<rusqlite::Error> for SqliteSaveError {
    fn from(e: rusqlite::Error) -> Self {
        SqliteSaveError::Sqlite(e)
    }
}

impl From<std::io::Error> for SqliteSaveError {
    fn from(e: std::io::Error) -> Self {
        SqliteSaveError::IO(e)
    }
}

/// Open a connection to an .em file, running migrations as needed
pub fn open_em_file(path: &PathBuf) -> Result<Connection, SqliteSaveError> {
    let conn = Connection::open(path)?;
    
    // Enable foreign keys
    conn.execute("PRAGMA foreign_keys = ON", [])?;
    
    // Run any pending migrations
    migrations::run_migrations(&conn)?;
    
    Ok(conn)
}

/// Create a new .em file with the initial schema
pub fn create_em_file(path: &PathBuf) -> Result<Connection, SqliteSaveError> {
    // Remove existing file if present
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    
    let conn = Connection::open(path)?;
    
    // Enable foreign keys
    conn.execute("PRAGMA foreign_keys = ON", [])?;
    
    // Run all migrations to create schema
    migrations::run_migrations(&conn)?;
    
    Ok(conn)
}

/// Load a UniverseFileContents from an .em file
pub fn load_from_em(path: &PathBuf) -> Result<UniverseFileContents, SqliteSaveError> {
    let conn = open_em_file(path)?;
    
    // Load physics
    let physics = load_physics(&conn)?;
    
    // Load time
    let time = load_time(&conn)?;
    
    // Load view settings
    let view = load_view_settings(&conn)?;
    
    // Load bodies with their motives
    let bodies = load_bodies(&conn)?;
    
    Ok(UniverseFileContents {
        version: format!("em-{}", migrations::program_version()),
        time,
        view,
        physics,
        bodies,
    })
}

/// The mission log of an .em file. Empty for a file saved before the log was stored.
pub fn load_missions_from_em(path: &PathBuf) -> Result<MissionLog, SqliteSaveError> {
    let conn = open_em_file(path)?;
    let corrupt = |e: serde_json::Error| SqliteSaveError::InvalidData(format!("mission log: {e}"));
    let mut log = MissionLog::new();

    // Removed ids first, so an event under one of them is refused as it would be in a merge.
    let mut removed = conn.prepare("SELECT id FROM mission_removed")?;
    for id in removed.query_map([], |row| row.get::<_, String>(0))? {
        log.remove(serde_json::from_value(serde_json::Value::String(id?)).map_err(corrupt)?);
    }
    let mut events = conn.prepare("SELECT event FROM mission_events")?;
    for event in events.query_map([], |row| row.get::<_, String>(0))? {
        log.insert(serde_json::from_str(&event?).map_err(corrupt)?);
    }
    Ok(log)
}

fn save_missions(conn: &Connection, log: &MissionLog) -> Result<(), SqliteSaveError> {
    let corrupt = |e: serde_json::Error| SqliteSaveError::InvalidData(format!("mission log: {e}"));
    let text = |id: EventId| match serde_json::to_value(id).map_err(corrupt)? {
        serde_json::Value::String(id) => Ok(id),
        other => Err(SqliteSaveError::InvalidData(format!("event id serialized as {other}"))),
    };
    for event in log.events() {
        conn.execute(
            "INSERT INTO mission_events (id, event) VALUES (?1, ?2)",
            params![text(event.id)?, serde_json::to_string(event).map_err(corrupt)?],
        )?;
    }
    for id in log.removed() {
        conn.execute("INSERT INTO mission_removed (id) VALUES (?1)", params![text(id)?])?;
    }
    Ok(())
}

/// Save a UniverseFileContents to an .em file, with no mission log.
pub fn save_to_em(path: &PathBuf, contents: &UniverseFileContents) -> Result<(), SqliteSaveError> {
    save_to_em_with_missions(path, contents, &MissionLog::new())
}

pub fn save_to_em_with_missions(
    path: &PathBuf,
    contents: &UniverseFileContents,
    missions: &MissionLog,
) -> Result<(), SqliteSaveError> {
    let conn = create_em_file(path)?;
    
    // Save in a transaction
    conn.execute("BEGIN TRANSACTION", [])?;
    
    match (|| -> Result<(), SqliteSaveError> {
        save_physics(&conn, &contents.physics)?;
        save_time(&conn, &contents.time)?;
        // Save bodies first - this creates tags from body.info.tags
        save_bodies(&conn, &contents.bodies)?;
        // Then save view settings - this updates tag display settings (shown/trajectory)
        save_view_settings(&conn, &contents.view)?;
        save_missions(&conn, missions)?;
        Ok(())
    })() {
        Ok(()) => {
            conn.execute("COMMIT", [])?;
            Ok(())
        }
        Err(e) => {
            let _ = conn.execute("ROLLBACK", []);
            Err(e)
        }
    }
}

// ============================================================================
// Physics
// ============================================================================

fn load_physics(conn: &Connection) -> Result<UniversePhysics, SqliteSaveError> {
    let gravitational_constant: f64 = conn.query_row(
        "SELECT gravitational_constant FROM physics WHERE id = 1",
        [],
        |row| row.get(0),
    )?;
    
    Ok(UniversePhysics { gravitational_constant })
}

fn save_physics(conn: &Connection, physics: &UniversePhysics) -> Result<(), SqliteSaveError> {
    conn.execute(
        "UPDATE physics SET gravitational_constant = ?1 WHERE id = 1",
        [physics.gravitational_constant],
    )?;
    Ok(())
}

// ============================================================================
// Time
// ============================================================================

fn load_time(conn: &Connection) -> Result<UniverseFileTime, SqliteSaveError> {
    let row = conn.query_row(
        "SELECT time_julian_days, step, gui_speed, max_frame_time FROM sim_time WHERE id = 1",
        [],
        |row| {
            Ok((
                row.get::<_, f64>(0)?,
                row.get::<_, f64>(1)?,
                row.get::<_, f64>(2)?,
                row.get::<_, f64>(3)?,
            ))
        },
    )?;
    
    Ok(UniverseFileTime {
        time_julian_days: row.0,
        step: row.1,
        gui_speed: row.2,
        max_frame_time: row.3,
    })
}

fn save_time(conn: &Connection, time: &UniverseFileTime) -> Result<(), SqliteSaveError> {
    conn.execute(
        "UPDATE sim_time SET time_julian_days = ?1, step = ?2, gui_speed = ?3, max_frame_time = ?4 WHERE id = 1",
        rusqlite::params![time.time_julian_days, time.step, time.gui_speed, time.max_frame_time],
    )?;
    Ok(())
}

// ============================================================================
// View Settings
// ============================================================================

/// Read the row by column name rather than by tuple position.
///
/// The positional form this replaces is what let `show_axes` go unpersisted for several
/// versions: the SELECT list, the tuple, and the struct literal all had to be edited in
/// lockstep, and one of the three was missed with no compiler error to show for it.
fn load_view_settings(conn: &Connection) -> Result<ViewSettings, SqliteSaveError> {
    let mut view = conn.query_row(
        "SELECT distance_scale, logarithmic_distance_scale, logarithmic_distance_base,
                body_scale, logarithmic_body_scale, logarithmic_body_base,
                show_labels, show_trajectories, show_selected_labels,
                show_selected_trajectories, show_axes, show_spheres_of_influence,
                show_child_spheres_of_influence, trajectory_resolution
         FROM view_settings WHERE id = 1",
        [],
        |row| {
            let flag = |name: &str| -> rusqlite::Result<bool> {
                Ok(row.get::<_, i32>(name)? != 0)
            };
            Ok(ViewSettings {
                distance_scale: row.get("distance_scale")?,
                logarithmic_distance_scale: flag("logarithmic_distance_scale")?,
                logarithmic_distance_base: row.get("logarithmic_distance_base")?,
                body_scale: row.get("body_scale")?,
                logarithmic_body_scale: flag("logarithmic_body_scale")?,
                logarithmic_body_base: row.get("logarithmic_body_base")?,
                show_labels: flag("show_labels")?,
                show_trajectories: flag("show_trajectories")?,
                show_selected_labels: flag("show_selected_labels")?,
                show_selected_trajectories: flag("show_selected_trajectories")?,
                show_axes: flag("show_axes")?,
                show_spheres_of_influence: flag("show_spheres_of_influence")?,
                show_child_spheres_of_influence: flag("show_child_spheres_of_influence")?,
                tags: Default::default(),
                trajectory_resolution: row.get("trajectory_resolution")?,
            })
        },
    )?;

    view.tags = load_tags(conn)?;
    Ok(view)
}

fn save_view_settings(conn: &Connection, view: &ViewSettings) -> Result<(), SqliteSaveError> {
    conn.execute(
        "UPDATE view_settings SET
            distance_scale = ?1,
            logarithmic_distance_scale = ?2,
            logarithmic_distance_base = ?3,
            body_scale = ?4,
            logarithmic_body_scale = ?5,
            logarithmic_body_base = ?6,
            show_labels = ?7,
            show_trajectories = ?8,
            show_selected_labels = ?9,
            show_selected_trajectories = ?10,
            show_axes = ?11,
            show_spheres_of_influence = ?12,
            show_child_spheres_of_influence = ?13,
            trajectory_resolution = ?14
         WHERE id = 1",
        params![
            view.distance_scale,
            view.logarithmic_distance_scale as i32,
            view.logarithmic_distance_base,
            view.body_scale,
            view.logarithmic_body_scale as i32,
            view.logarithmic_body_base,
            view.show_labels as i32,
            view.show_trajectories as i32,
            view.show_selected_labels as i32,
            view.show_selected_trajectories as i32,
            view.show_axes as i32,
            view.show_spheres_of_influence as i32,
            view.show_child_spheres_of_influence as i32,
            view.trajectory_resolution as i32,
        ],
    )?;
    
    // Save tags
    save_tags(conn, &view.tags)?;
    
    Ok(())
}

// ============================================================================
// Tags
// ============================================================================

fn load_tags(conn: &Connection) -> Result<HashMap<String, TagState>, SqliteSaveError> {
    let mut tags = HashMap::new();
    
    let mut stmt = conn.prepare(
        "SELECT name, shown, trajectory FROM tags"
    )?;
    
    let tag_iter = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i32>(1)? != 0,
            row.get::<_, i32>(2)? != 0,
        ))
    })?;
    
    for tag_result in tag_iter {
        let (name, shown, trajectory) = tag_result?;
        
        // Load members for this tag
        let mut member_stmt = conn.prepare(
            "SELECT body_id FROM tag_members WHERE tag_name = ?1"
        )?;
        let members: std::collections::HashSet<String> = member_stmt
            .query_map([&name], |row| row.get(0))?
            .filter_map(|r| r.ok())
            .collect();
        
        tags.insert(name, TagState { shown, trajectory, members });
    }
    
    Ok(tags)
}

fn save_tags(conn: &Connection, tags: &HashMap<String, TagState>) -> Result<(), SqliteSaveError> {
    // Update tag display settings (shown/trajectory)
    // Note: Tags and tag_members are already created by save_bodies from body.info.tags
    // This function updates the display settings and can add additional tags from view settings
    
    for (name, state) in tags {
        // Update or insert tag with display settings
        conn.execute(
            "INSERT OR REPLACE INTO tags (name, shown, trajectory) VALUES (?1, ?2, ?3)",
            params![name, state.shown as i32, state.trajectory as i32],
        )?;
        
        // Add any members that might not be in body.info.tags
        for member in &state.members {
            conn.execute(
                "INSERT OR IGNORE INTO tag_members (tag_name, body_id) VALUES (?1, ?2)",
                params![name, member],
            )?;
        }
    }
    
    Ok(())
}

// ============================================================================
// Bodies
// ============================================================================

fn load_bodies(conn: &Connection) -> Result<Vec<SomeBody>, SqliteSaveError> {
    let mut bodies = Vec::new();
    
    let mut stmt = conn.prepare(
        "SELECT id, name, mass, major, designation FROM bodies"
    )?;
    
    let body_iter = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, f64>(2)?,
            row.get::<_, i32>(3)? != 0,
            row.get::<_, Option<String>>(4)?,
        ))
    })?;
    
    for body_result in body_iter {
        let (id, name, mass, major, designation) = body_result?;
        
        // Load tags for this body
        let mut tag_stmt = conn.prepare(
            "SELECT tag_name FROM tag_members WHERE body_id = ?1"
        )?;
        let tags: Vec<String> = tag_stmt
            .query_map([&id], |row| row.get(0))?
            .filter_map(|r| r.ok())
            .collect();
        
        let info = BodyInfo {
            id: id.clone(),
            name,
            mass,
            major,
            designation,
            tags,
        };
        
        // Load appearance
        let appearance = load_appearance(conn, &id)?;
        
        // Load motive
        let motive = load_motive(conn, &id)?;
        let rotation = load_body_rotation(conn, &id)?;
        
        bodies.push(SomeBody::CompoundMotiveEntry(CompoundMotiveEntry {
            info,
            motive,
            appearance,
            rotation,
        }));
    }
    
    Ok(bodies)
}

fn save_bodies(conn: &Connection, bodies: &[SomeBody]) -> Result<(), SqliteSaveError> {
    for body in bodies {
        let (info, appearance, motive, rotation) = match body {
            SomeBody::FixedEntry(e) => {
                let m = Motive::fixed(e.position);
                (&e.info, &e.appearance, m, e.rotation.as_ref())
            }
            SomeBody::NewtonEntry(e) => {
                let m = Motive::newtonian(e.position, e.velocity);
                (&e.info, &e.appearance, m, e.rotation.as_ref())
            }
            SomeBody::KeplerEntry(e) => {
                // Whole `KeplerMotive`, not field-by-field: a partial rebuild dropped
                // `anomalistic_period` on every save.
                let m = Motive::from_keplerian(e.params.clone());
                (&e.info, &e.appearance, m, e.rotation.as_ref())
            }
            SomeBody::CompoundEntry(e) => {
                // Deprecated patched-conics route. Take the first arc, as
                // `System::from_contents` does; writing `fixed(ZERO)` here silently
                // replaced the orbit with "sitting on the primary" on every save.
                let Some(first) = e.route.values().next() else {
                    return Err(SqliteSaveError::InvalidData(format!(
                        "body {} is a patched-conics entry with an empty route", e.info.id
                    )));
                };
                let m = Motive::from_keplerian(first.clone());
                (&e.info, &e.appearance, m, None)
            }
            SomeBody::CompoundMotiveEntry(e) => {
                (&e.info, &e.appearance, e.motive.clone(), e.rotation.as_ref())
            }
        };
        
        // Insert body
        conn.execute(
            "INSERT INTO bodies (id, name, mass, major, designation)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                info.id,
                info.name,
                info.mass,
                info.major as i32,
                info.designation,
            ],
        )?;
        
        // Save body's tags to tag_members
        for tag in &info.tags {
            let (default_shown, default_trajectory) = if tag == "Major Moon" || tag == "Major Planet" || tag == "Minor Planet" {
                (1, 1)
            } else {
                (1, 0)
            };
            conn.execute(
                "INSERT OR IGNORE INTO tags (name, shown, trajectory) VALUES (?1, ?2, ?3)",
                params![tag, default_shown, default_trajectory],
            )?;
            // Add body as member of this tag
            conn.execute(
                "INSERT OR IGNORE INTO tag_members (tag_name, body_id) VALUES (?1, ?2)",
                params![tag, info.id],
            )?;
        }
        
        // Save appearance
        save_appearance(conn, &info.id, appearance)?;
        
        // Save motive
        save_motive(conn, &info.id, &motive)?;
        save_body_rotation(conn, &info.id, rotation)?;
    }
    
    Ok(())
}

fn load_body_rotation(conn: &Connection, body_id: &str) -> Result<Option<BodyRotation>, SqliteSaveError> {
    let exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='body_rotations')",
            [],
            |row| row.get::<_, i32>(0),
        )
        .map(|v| v != 0)?;
    if !exists {
        return Ok(None);
    }

    let result = conn.query_row(
        "SELECT mode, orientation_x, orientation_y, orientation_z, orientation_w,
                angular_velocity, epoch_type, epoch_julian_day,
                primary_id, pole_x, pole_y, pole_z
         FROM body_rotations WHERE body_id = ?1",
        [body_id],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<f64>>(1)?,
                row.get::<_, Option<f64>>(2)?,
                row.get::<_, Option<f64>>(3)?,
                row.get::<_, Option<f64>>(4)?,
                row.get::<_, Option<f64>>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<f64>>(7)?,
                row.get::<_, Option<String>>(8)?,
                row.get::<_, Option<f64>>(9)?,
                row.get::<_, Option<f64>>(10)?,
                row.get::<_, Option<f64>>(11)?,
            ))
        },
    );

    match result {
        Ok((mode, ox, oy, oz, ow, angular_velocity, epoch_type, epoch_jd, primary_id, px, py, pz)) => {
            let rotation = match mode.as_str() {
                "Spinning" => {
                    let orientation_at_epoch = DQuat::from_xyzw(
                        ox.unwrap_or(0.0),
                        oy.unwrap_or(0.0),
                        oz.unwrap_or(0.0),
                        ow.unwrap_or(1.0),
                    );
                    let epoch = match epoch_type.as_deref() {
                        Some("JulianDay") => RotationEpoch::JulianDay(epoch_jd.unwrap_or(2451545.0)),
                        _ => RotationEpoch::J2000,
                    };
                    BodyRotation::spinning(orientation_at_epoch, angular_velocity.unwrap_or(0.0), epoch)
                }
                // An empty primary name never resolves, and `sync_rotations` then skips
                // the body silently, leaving it at whatever orientation it last held.
                "TidallyLocked" => {
                    let Some(primary_id) = primary_id else {
                        return Err(SqliteSaveError::InvalidData(format!(
                            "body {body_id} is tidally locked to a NULL primary"
                        )));
                    };
                    BodyRotation::tidally_locked(
                        primary_id,
                        DVec3::new(px.unwrap_or(0.0), py.unwrap_or(0.0), pz.unwrap_or(1.0)),
                    )
                }
                mode => {
                    return Err(SqliteSaveError::InvalidData(format!(
                        "body {body_id} has unknown rotation mode {mode:?}"
                    )))
                }
            };
            Ok(Some(rotation))
        }
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn save_body_rotation(
    conn: &Connection,
    body_id: &str,
    rotation: Option<&BodyRotation>,
) -> Result<(), SqliteSaveError> {
    let Some(rotation) = rotation else {
        return Ok(());
    };

    match &rotation.mode {
        RotationMode::Spinning {
            orientation_at_epoch,
            angular_velocity,
            epoch,
        } => {
            let (epoch_type, epoch_julian_day): (&str, Option<f64>) = match epoch {
                RotationEpoch::J2000 => ("J2000", None),
                RotationEpoch::JulianDay(jd) => ("JulianDay", Some(*jd)),
            };
            conn.execute(
                "INSERT INTO body_rotations (
                    body_id, mode, orientation_x, orientation_y, orientation_z, orientation_w,
                    angular_velocity, epoch_type, epoch_julian_day
                 ) VALUES (?1, 'Spinning', ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    body_id,
                    orientation_at_epoch.x,
                    orientation_at_epoch.y,
                    orientation_at_epoch.z,
                    orientation_at_epoch.w,
                    angular_velocity,
                    epoch_type,
                    epoch_julian_day,
                ],
            )?;
        }
        RotationMode::TidallyLocked { primary_id, pole } => {
            conn.execute(
                "INSERT INTO body_rotations (
                    body_id, mode, primary_id, pole_x, pole_y, pole_z
                 ) VALUES (?1, 'TidallyLocked', ?2, ?3, ?4, ?5)",
                params![body_id, primary_id, pole.x, pole.y, pole.z],
            )?;
        }
    }

    Ok(())
}

// ============================================================================
// Appearances
// ============================================================================

fn load_appearance(conn: &Connection, body_id: &str) -> Result<Appearance, SqliteSaveError> {
    let result = conn.query_row(
        "SELECT appearance_type, radius, color_r, color_g, color_b,
                light_r, light_g, light_b, absolute_magnitude
         FROM appearances WHERE body_id = ?1",
        [body_id],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<f64>>(1)?,
                row.get::<_, Option<i32>>(2)?,
                row.get::<_, Option<i32>>(3)?,
                row.get::<_, Option<i32>>(4)?,
                row.get::<_, Option<i32>>(5)?,
                row.get::<_, Option<i32>>(6)?,
                row.get::<_, Option<i32>>(7)?,
                row.get::<_, Option<f32>>(8)?,
            ))
        },
    );
    
    match result {
        Ok((appearance_type, radius, color_r, color_g, color_b, light_r, light_g, light_b, absolute_magnitude)) => {
            match appearance_type.as_str() {
                "Empty" => Ok(Appearance::Empty),
                "DebugBall" => {
                    Ok(Appearance::DebugBall(DebugBall {
                        radius: radius.unwrap_or(1.0),
                        color: AppearanceColor {
                            r: color_r.unwrap_or(255) as u16,
                            g: color_g.unwrap_or(255) as u16,
                            b: color_b.unwrap_or(255) as u16,
                        },
                        highlight_latitudes: vec![],
                    }))
                }
                "Star" => {
                    Ok(Appearance::Star(StarBall {
                        radius: radius.unwrap_or(1.0),
                        color: AppearanceColor {
                            r: color_r.unwrap_or(255) as u16,
                            g: color_g.unwrap_or(255) as u16,
                            b: color_b.unwrap_or(255) as u16,
                        },
                        light: AppearanceColor {
                            r: light_r.unwrap_or(255) as u16,
                            g: light_g.unwrap_or(255) as u16,
                            b: light_b.unwrap_or(255) as u16,
                        },
                        absolute_magnitude: absolute_magnitude.unwrap_or(4.83),
                    }))
                }
                _ => Ok(Appearance::Empty),
            }
        }
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(Appearance::Empty),
        Err(e) => Err(e.into()),
    }
}

fn save_appearance(conn: &Connection, body_id: &str, appearance: &Appearance) -> Result<(), SqliteSaveError> {
    match appearance {
        Appearance::Empty => {
            conn.execute(
                "INSERT INTO appearances (body_id, appearance_type) VALUES (?1, 'Empty')",
                [body_id],
            )?;
        }
        Appearance::DebugBall(ball) => {
            conn.execute(
                "INSERT INTO appearances (body_id, appearance_type, radius, color_r, color_g, color_b)
                 VALUES (?1, 'DebugBall', ?2, ?3, ?4, ?5)",
                params![
                    body_id,
                    ball.radius,
                    ball.color.r as i32,
                    ball.color.g as i32,
                    ball.color.b as i32,
                ],
            )?;
        }
        Appearance::Star(star) => {
            conn.execute(
                "INSERT INTO appearances (body_id, appearance_type, radius, color_r, color_g, color_b,
                                          light_r, light_g, light_b, absolute_magnitude)
                 VALUES (?1, 'Star', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    body_id,
                    star.radius,
                    star.color.r as i32,
                    star.color.g as i32,
                    star.color.b as i32,
                    star.light.r as i32,
                    star.light.g as i32,
                    star.light.b as i32,
                    star.absolute_magnitude,
                ],
            )?;
        }
    }
    Ok(())
}

// ============================================================================
// Motives
// ============================================================================

fn load_motive(conn: &Connection, body_id: &str) -> Result<Motive, SqliteSaveError> {
    let mut stmt = conn.prepare(
        "SELECT id, time_seconds, transition_event, motive_type
         FROM motives WHERE body_id = ?1 ORDER BY time_seconds"
    )?;
    
    let mut motive = Motive::empty();
    
    let motive_iter = stmt.query_map([body_id], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, f64>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;
    
    for motive_result in motive_iter {
        let (motive_id, time_seconds, event_str, motive_type) = motive_result?;
        
        let event = parse_transition_event(&event_str)?;
        let selection = load_motive_selection(conn, motive_id, &motive_type)?;
        
        motive.insert_event(Instant::from_seconds_since_j2000(time_seconds), event, selection);
    }
    
    // An empty motive set means the row is inconsistent, not that the body is fixed.
    // Defaulting put it at the world origin, on top of the primary, with no complaint.
    if motive.is_empty() {
        return Err(SqliteSaveError::InvalidData(format!(
            "body {body_id} has no motive rows"
        )));
    }

    let (from, until): (Option<f64>, Option<f64>) = conn.query_row(
        "SELECT exists_from_seconds, exists_until_seconds FROM bodies WHERE id = ?1",
        [body_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    motive.set_lifetime(Lifetime {
        from: from.map(Instant::from_seconds_since_j2000),
        until: until.map(Instant::from_seconds_since_j2000),
    });

    Ok(motive)
}

fn load_motive_selection(conn: &Connection, motive_id: i64, motive_type: &str) -> Result<MotiveSelection, SqliteSaveError> {
    match motive_type {
        "Fixed" => {
            let (primary_id, x, y, z): (Option<String>, f64, f64, f64) = conn.query_row(
                "SELECT primary_id, pos_x, pos_y, pos_z FROM motive_fixed WHERE motive_id = ?1",
                [motive_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?;
            Ok(MotiveSelection::Fixed { primary_id, position: DVec3::new(x, y, z) })
        }
        "Newtonian" => {
            let row: (f64, f64, f64, f64, f64, f64) = conn.query_row(
                "SELECT pos_x, pos_y, pos_z, vel_x, vel_y, vel_z FROM motive_newtonian WHERE motive_id = ?1",
                [motive_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
            )?;
            Ok(MotiveSelection::Newtonian {
                position: DVec3::new(row.0, row.1, row.2),
                velocity: DVec3::new(row.3, row.4, row.5),
            })
        }
        "Keplerian" => {
            let kepler = load_keplerian(conn, motive_id)?;
            Ok(MotiveSelection::Keplerian(kepler))
        }
        _ => Err(SqliteSaveError::InvalidData(format!("Unknown motive type: {}", motive_type))),
    }
}

/// A column the chosen shape/rotation/epoch type requires. NULL means the row was
/// written by an incompatible schema, not that the value is zero: an absent
/// `semi_major_axis` used to load as a body orbiting one meter from its primary, and an
/// absent `epoch_julian_day` silently reassigned a fitted element set to J2000.
fn required(value: Option<f64>, column: &str, kind: &str) -> Result<f64, SqliteSaveError> {
    value.ok_or_else(|| {
        SqliteSaveError::InvalidData(format!("{kind} needs {column}, which is NULL"))
    })
}

fn load_keplerian(conn: &Connection, motive_id: i64) -> Result<KeplerMotive, SqliteSaveError> {
    let row = conn.query_row(
        "SELECT primary_id, shape_type, eccentricity, semi_major_axis, periapsis, apoapsis,
                rotation_type, inclination, longitude_of_ascending_node, argument_of_periapsis,
                apsidal_precession_period, nodal_precession_period, longitude_of_periapsis,
                epoch_type, epoch_julian_day, mean_anomaly, true_anomaly, periapsis_time_julian_day,
                gravitational_parameter, anomalistic_period
         FROM motive_keplerian WHERE motive_id = ?1",
        [motive_id],
        |row| {
            Ok((
                row.get::<_, String>(0)?,   // primary_id
                row.get::<_, String>(1)?,   // shape_type
                row.get::<_, Option<f64>>(2)?,   // eccentricity
                row.get::<_, Option<f64>>(3)?,   // semi_major_axis
                row.get::<_, Option<f64>>(4)?,   // periapsis
                row.get::<_, Option<f64>>(5)?,   // apoapsis
                row.get::<_, String>(6)?,   // rotation_type
                row.get::<_, Option<f64>>(7)?,   // inclination
                row.get::<_, Option<f64>>(8)?,   // longitude_of_ascending_node
                row.get::<_, Option<f64>>(9)?,   // argument_of_periapsis
                row.get::<_, Option<f64>>(10)?,  // apsidal_precession_period
                row.get::<_, Option<f64>>(11)?,  // nodal_precession_period
                row.get::<_, Option<f64>>(12)?,  // longitude_of_periapsis
                row.get::<_, String>(13)?,  // epoch_type
                row.get::<_, Option<f64>>(14)?,  // epoch_julian_day
                row.get::<_, Option<f64>>(15)?,  // mean_anomaly
                row.get::<_, Option<f64>>(16)?,  // true_anomaly
                row.get::<_, Option<f64>>(17)?,  // periapsis_time_julian_day
                row.get::<_, Option<f64>>(18)?,  // gravitational_parameter
                row.get::<_, Option<f64>>(19)?,  // anomalistic_period
            ))
        },
    )?;
    
    let (primary_id, shape_type, eccentricity, semi_major_axis, periapsis, apoapsis,
         rotation_type, inclination, longitude_of_ascending_node, argument_of_periapsis,
         apsidal_precession_period, nodal_precession_period, longitude_of_periapsis,
         epoch_type, epoch_julian_day, mean_anomaly, true_anomaly, periapsis_time_julian_day,
         gravitational_parameter, anomalistic_period) = row;
    
    // Parse shape
    let shape = match shape_type.as_str() {
        "EccentricitySMA" => KeplerShape::EccentricitySMA(EccentricitySMA {
            eccentricity: required(eccentricity, "eccentricity", "EccentricitySMA")?,
            semi_major_axis: required(semi_major_axis, "semi_major_axis", "EccentricitySMA")?,
        }),
        "Apsides" => KeplerShape::Apsides(Apsides {
            periapsis: required(periapsis, "periapsis", "Apsides")?,
            apoapsis: required(apoapsis, "apoapsis", "Apsides")?,
        }),
        _ => return Err(SqliteSaveError::InvalidData(format!("Unknown shape type: {}", shape_type))),
    };
    
    // Parse rotation
    let rotation = match rotation_type.as_str() {
        "EulerAngles" => KeplerRotation::EulerAngles(KeplerEulerAngles {
            inclination: required(inclination, "inclination", "EulerAngles")?,
            longitude_of_ascending_node: required(longitude_of_ascending_node, "longitude_of_ascending_node", "EulerAngles")?,
            argument_of_periapsis: required(argument_of_periapsis, "argument_of_periapsis", "EulerAngles")?,
        }),
        "FlatAngles" => KeplerRotation::FlatAngles(KeplerFlatAngles {
            longitude_of_periapsis: required(longitude_of_periapsis, "longitude_of_periapsis", "FlatAngles")?,
        }),
        "PrecessingEulerAngles" => KeplerRotation::PrecessingEulerAngles(KeplerPrecessingEulerAngles {
            inclination: required(inclination, "inclination", "PrecessingEulerAngles")?,
            longitude_of_ascending_node: required(longitude_of_ascending_node, "longitude_of_ascending_node", "PrecessingEulerAngles")?,
            argument_of_periapsis: required(argument_of_periapsis, "argument_of_periapsis", "PrecessingEulerAngles")?,
            apsidal_precession_period: TimeDelta::from_days(required(apsidal_precession_period, "apsidal_precession_period", "PrecessingEulerAngles")?),
            nodal_precession_period: TimeDelta::from_days(required(nodal_precession_period, "nodal_precession_period", "PrecessingEulerAngles")?),
        }),
        _ => return Err(SqliteSaveError::InvalidData(format!("Unknown rotation type: {}", rotation_type))),
    };
    
    // Parse epoch
    let epoch = match epoch_type.as_str() {
        "MeanAnomaly" => KeplerEpoch::MeanAnomaly(MeanAnomalyAtEpoch {
            epoch: Instant::from_julian_day(required(epoch_julian_day, "epoch_julian_day", "MeanAnomaly")?),
            mean_anomaly: required(mean_anomaly, "mean_anomaly", "MeanAnomaly")?,
        }),
        "TimeAtPeriapsisPassage" => KeplerEpoch::TimeAtPeriapsisPassage(
            Instant::from_julian_day(required(periapsis_time_julian_day, "periapsis_time_julian_day", "TimeAtPeriapsisPassage")?),
        ),
        "TrueAnomaly" => KeplerEpoch::TrueAnomaly(TrueAnomalyAtEpoch {
            epoch: Instant::from_julian_day(required(epoch_julian_day, "epoch_julian_day", "TrueAnomaly")?),
            true_anomaly: required(true_anomaly, "true_anomaly", "TrueAnomaly")?,
        }),
        "J2000" => KeplerEpoch::J2000(MeanAnomalyAtJ2000 {
            mean_anomaly: required(mean_anomaly, "mean_anomaly", "J2000")?,
        }),
        _ => return Err(SqliteSaveError::InvalidData(format!("Unknown epoch type: {}", epoch_type))),
    };
    
    Ok(KeplerMotive {
        primary_id,
        shape,
        rotation,
        epoch,
        // NULL means "derive the rate from the semi-major axis", correct for an ideal
        // two-body orbit and wrong for a precessing or J2-perturbed one.
        anomalistic_period: anomalistic_period.map(TimeDelta::from_days),
        gravitational_parameter,
    })
}

fn save_motive(conn: &Connection, body_id: &str, motive: &Motive) -> Result<(), SqliteSaveError> {
    let lifetime = motive.lifetime();
    conn.execute(
        "UPDATE bodies SET exists_from_seconds = ?1, exists_until_seconds = ?2 WHERE id = ?3",
        params![
            lifetime.from.map(|t| t.to_j2000_seconds()),
            lifetime.until.map(|t| t.to_j2000_seconds()),
            body_id
        ],
    )?;
    for (time, event, selection) in motive.iter_events() {
        let time_seconds = time.to_j2000_seconds();
        let time_key = bitfutz::f64::to_u64(time_seconds) as i64;
        let event_str = serialize_transition_event(event);
        let motive_type = match selection {
            MotiveSelection::Fixed { .. } => "Fixed",
            MotiveSelection::Newtonian { .. } => "Newtonian",
            MotiveSelection::Keplerian(_) => "Keplerian",
            // Only a craft has one, and craft are rebuilt from the mission log.
            MotiveSelection::Sampled { .. } => {
                return Err(SqliteSaveError::InvalidData(format!(
                    "{body_id} has tabulated motion, which this format does not store"
                )));
            }
        };
        
        // Insert motive record
        conn.execute(
            "INSERT INTO motives (body_id, time_key, time_seconds, transition_event, motive_type)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![body_id, time_key, time_seconds, event_str, motive_type],
        )?;
        
        let motive_id = conn.last_insert_rowid();
        
        // Insert type-specific data
        match selection {
            MotiveSelection::Fixed { primary_id, position } => {
                conn.execute(
                    "INSERT INTO motive_fixed (motive_id, primary_id, pos_x, pos_y, pos_z) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![motive_id, primary_id, position.x, position.y, position.z],
                )?;
            }
            MotiveSelection::Newtonian { position, velocity } => {
                conn.execute(
                    "INSERT INTO motive_newtonian (motive_id, pos_x, pos_y, pos_z, vel_x, vel_y, vel_z)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![motive_id, position.x, position.y, position.z, velocity.x, velocity.y, velocity.z],
                )?;
            }
            MotiveSelection::Keplerian(kepler) => {
                save_keplerian(conn, motive_id, kepler)?;
            }
            MotiveSelection::Sampled { .. } => unreachable!("refused above"),
        }
    }
    
    Ok(())
}

fn save_keplerian(conn: &Connection, motive_id: i64, kepler: &KeplerMotive) -> Result<(), SqliteSaveError> {
    // Extract shape data
    let (shape_type, eccentricity, semi_major_axis, periapsis, apoapsis) = match &kepler.shape {
        KeplerShape::EccentricitySMA(esma) => (
            "EccentricitySMA",
            Some(esma.eccentricity),
            Some(esma.semi_major_axis),
            None,
            None,
        ),
        KeplerShape::Apsides(aps) => (
            "Apsides",
            None,
            None,
            Some(aps.periapsis),
            Some(aps.apoapsis),
        ),
    };
    
    // Extract rotation data
    let (rotation_type, inclination, longitude_of_ascending_node, argument_of_periapsis,
         apsidal_precession_period, nodal_precession_period, longitude_of_periapsis_val) = match &kepler.rotation {
        KeplerRotation::EulerAngles(ea) => (
            "EulerAngles",
            Some(ea.inclination),
            Some(ea.longitude_of_ascending_node),
            Some(ea.argument_of_periapsis),
            None,
            None,
            None,
        ),
        KeplerRotation::FlatAngles(fa) => (
            "FlatAngles",
            None,
            None,
            None,
            None,
            None,
            Some(fa.longitude_of_periapsis),
        ),
        KeplerRotation::PrecessingEulerAngles(pea) => (
            "PrecessingEulerAngles",
            Some(pea.inclination),
            Some(pea.longitude_of_ascending_node),
            Some(pea.argument_of_periapsis),
            Some(pea.apsidal_precession_period.to_days()),
            Some(pea.nodal_precession_period.to_days()),
            None,
        ),
    };
    
    // Extract epoch data
    let (epoch_type, epoch_julian_day, mean_anomaly, true_anomaly_val, periapsis_time_julian_day) = match &kepler.epoch {
        KeplerEpoch::MeanAnomaly(ma) => (
            "MeanAnomaly",
            Some(ma.epoch.to_julian_day()),
            Some(ma.mean_anomaly),
            None,
            None,
        ),
        KeplerEpoch::TimeAtPeriapsisPassage(tpp) => (
            "TimeAtPeriapsisPassage",
            None,
            None,
            None,
            Some(tpp.to_julian_day()),
        ),
        KeplerEpoch::TrueAnomaly(ta) => (
            "TrueAnomaly",
            Some(ta.epoch.to_julian_day()),
            None,
            Some(ta.true_anomaly),
            None,
        ),
        KeplerEpoch::J2000(j) => (
            "J2000",
            None,
            Some(j.mean_anomaly),
            None,
            None,
        ),
    };
    
    conn.execute(
        "INSERT INTO motive_keplerian (
            motive_id, primary_id,
            shape_type, eccentricity, semi_major_axis, periapsis, apoapsis,
            rotation_type, inclination, longitude_of_ascending_node, argument_of_periapsis,
            apsidal_precession_period, nodal_precession_period, longitude_of_periapsis,
            epoch_type, epoch_julian_day, mean_anomaly, true_anomaly, periapsis_time_julian_day,
            gravitational_parameter, anomalistic_period
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)",
        params![
            motive_id,
            kepler.primary_id,
            shape_type,
            eccentricity,
            semi_major_axis,
            periapsis,
            apoapsis,
            rotation_type,
            inclination,
            longitude_of_ascending_node,
            argument_of_periapsis,
            apsidal_precession_period,
            nodal_precession_period,
            longitude_of_periapsis_val,
            epoch_type,
            epoch_julian_day,
            mean_anomaly,
            true_anomaly_val,
            periapsis_time_julian_day,
            kepler.gravitational_parameter,
            kepler.anomalistic_period.map(|p| p.to_days()),
        ],
    )?;
    
    Ok(())
}

fn parse_transition_event(s: &str) -> Result<TransitionEvent, SqliteSaveError> {
    match s {
        "Epoch" => Ok(TransitionEvent::Epoch),
        "SOIChange" => Ok(TransitionEvent::SOIChange),
        "Impulse" => Ok(TransitionEvent::Impulse),
        "Release" => Ok(TransitionEvent::Release),
        _ => Err(SqliteSaveError::InvalidData(format!("Unknown transition event: {}", s))),
    }
}

fn serialize_transition_event(event: &TransitionEvent) -> &'static str {
    match event {
        TransitionEvent::Epoch => "Epoch",
        TransitionEvent::SOIChange => "SOIChange",
        TransitionEvent::Impulse => "Impulse",
        TransitionEvent::Release => "Release",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lifetime that is not stored leaves a body existing at every instant after a reload.
    #[test]
    fn a_body_lifetime_survives_a_save_and_load() {
        let conn = Connection::open_in_memory().unwrap();
        migrations::run_migrations(&conn).unwrap();

        let lifetime = Lifetime {
            from: Some(Instant::from_seconds_since_j2000(1.25e9)),
            until: None,
        };
        let body = |id: &str, lifetime: Lifetime| {
            let mut motive = Motive::fixed(bevy::math::DVec3::ZERO);
            motive.set_lifetime(lifetime);
            SomeBody::CompoundMotiveEntry(CompoundMotiveEntry {
                info: BodyInfo { id: id.into(), ..Default::default() },
                motive,
                appearance: Appearance::Empty,
                rotation: None,
            })
        };
        save_bodies(&conn, &[body("late", lifetime), body("always", Lifetime::ALWAYS)]).unwrap();

        for loaded in load_bodies(&conn).unwrap() {
            let SomeBody::CompoundMotiveEntry(entry) = loaded else { panic!("wrong entry kind") };
            let expected = if entry.info.id == "late" { lifetime } else { Lifetime::ALWAYS };
            assert_eq!(entry.motive.lifetime(), expected, "{}", entry.info.id);
        }
    }
}
