//! The mission log in an .em file: `mission_events` and `mission_removed`.
//!
//! An event is stored as JSON. `serde_json` has `float_roundtrip` on, so its numbers read
//! back bit for bit, which every machine compiling the log depends on.

use std::path::PathBuf;

use bevy::log::warn;
use em_mission::{Event, EventId, MissionLog};
use rusqlite::{Connection, params};

use super::save_sqlite::{SqliteSaveError, open_em_file};

/// The mission log of an .em file. Empty for a file saved before the log was stored.
///
/// A row that cannot be read is skipped with a warning, so a file with one bad event, or
/// one from a build with event kinds this build lacks, still opens.
pub fn load_from_em(path: &PathBuf) -> Result<MissionLog, SqliteSaveError> {
    let conn = open_em_file(path)?;
    let mut log = MissionLog::new();

    // Removed ids first, so an event under one of them is refused as it would be in a merge.
    let mut removed = conn.prepare("SELECT id FROM mission_removed")?;
    for id in removed.query_map([], |row| row.get::<_, String>(0))? {
        let id = id?;
        match serde_json::from_value(serde_json::Value::String(id.clone())) {
            Ok(id) => {
                log.remove(id);
            }
            Err(e) => warn!("skipped removed mission event id {id:?} in {path:?}: {e}"),
        }
    }
    let mut events = conn.prepare("SELECT id, event FROM mission_events")?;
    let rows = events.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
    for row in rows {
        let (id, json) = row?;
        match serde_json::from_str::<Event>(&json) {
            Ok(event) if event.is_finite() => {
                log.insert(event);
            }
            Ok(_) => warn!("skipped mission event {id} in {path:?}: a number is not finite"),
            Err(e) => warn!("skipped mission event {id} in {path:?}: {e}"),
        }
    }
    Ok(log)
}

/// Refuses a log that would not read back.
pub(super) fn check(log: &MissionLog) -> Result<(), SqliteSaveError> {
    match log.events().find(|event| !event.is_finite()) {
        Some(event) => Err(SqliteSaveError::InvalidData(format!(
            "mission event {} has a number that is not finite",
            event.id
        ))),
        None => Ok(()),
    }
}

pub(super) fn save(conn: &Connection, log: &MissionLog) -> Result<(), SqliteSaveError> {
    let invalid = |e: serde_json::Error| SqliteSaveError::InvalidData(format!("mission log: {e}"));
    let text = |id: EventId| match serde_json::to_value(id).map_err(invalid)? {
        serde_json::Value::String(id) => Ok(id),
        other => Err(SqliteSaveError::InvalidData(format!("event id serialized as {other}"))),
    };
    for event in log.events() {
        conn.execute(
            "INSERT INTO mission_events (id, event) VALUES (?1, ?2)",
            params![text(event.id)?, serde_json::to_string(event).map_err(invalid)?],
        )?;
    }
    for id in log.removed() {
        conn.execute("INSERT INTO mission_removed (id) VALUES (?1)", params![text(id)?])?;
    }
    Ok(())
}
