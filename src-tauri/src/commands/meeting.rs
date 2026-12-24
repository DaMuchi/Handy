use crate::managers::{
    history::HistoryEntry,
    meeting::{MeetingManager, MeetingStatus},
};
use std::sync::Arc;
use tauri::State;

/// Records the microphone and what the computer plays until
/// [`stop_meeting`].
#[tauri::command]
#[specta::specta]
pub async fn start_meeting(
    meetings: State<'_, Arc<MeetingManager>>,
) -> Result<MeetingStatus, String> {
    let meetings = Arc::clone(&meetings);
    // Opening a device can take seconds.
    tauri::async_runtime::spawn_blocking(move || meetings.start())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))
}

/// Adds the recording to History as `name` and queues it to be transcribed by
/// speaker.
#[tauri::command]
#[specta::specta]
pub async fn stop_meeting(
    meetings: State<'_, Arc<MeetingManager>>,
    name: String,
) -> Result<HistoryEntry, String> {
    let meetings = Arc::clone(&meetings);
    tauri::async_runtime::spawn_blocking(move || meetings.stop(name))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))
}

/// The meeting being recorded, if any.
#[tauri::command]
#[specta::specta]
pub fn get_meeting(meetings: State<'_, Arc<MeetingManager>>) -> Option<MeetingStatus> {
    meetings.status()
}
