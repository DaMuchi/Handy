use crate::managers::{
    history::{HistoryEntry, HistoryManager, PaginatedHistory},
    transcription_jobs::TranscriptionJobManager,
};
use crate::summary::{Instructions, Summaries};
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;

#[tauri::command]
#[specta::specta]
pub async fn get_history_entries(
    _app: AppHandle,
    history_manager: State<'_, Arc<HistoryManager>>,
    cursor: Option<i64>,
    limit: Option<usize>,
) -> Result<PaginatedHistory, String> {
    history_manager
        .get_history_entries(cursor, limit)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn toggle_history_entry_saved(
    _app: AppHandle,
    history_manager: State<'_, Arc<HistoryManager>>,
    id: i64,
) -> Result<(), String> {
    history_manager
        .toggle_saved_status(id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn get_audio_file_path(
    _app: AppHandle,
    history_manager: State<'_, Arc<HistoryManager>>,
    file_name: String,
) -> Result<String, String> {
    let path = history_manager.get_audio_file_path(&file_name);
    path.to_str()
        .ok_or_else(|| "Invalid file path".to_string())
        .map(|s| s.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn delete_history_entry(
    _app: AppHandle,
    history_manager: State<'_, Arc<HistoryManager>>,
    jobs: State<'_, Arc<TranscriptionJobManager>>,
    summaries: State<'_, Arc<Summaries>>,
    id: i64,
) -> Result<(), String> {
    jobs.cancel(id);
    summaries.cancel(id);
    history_manager
        .delete_entry(id)
        .await
        .map_err(|e| e.to_string())
}

/// Queues the entry to be transcribed again with the current model. Its
/// progress and outcome arrive as `TranscriptionJob` events.
#[tauri::command]
#[specta::specta]
pub fn retry_history_entry_transcription(jobs: State<'_, Arc<TranscriptionJobManager>>, id: i64) {
    jobs.retry(id);
}

/// Stops the entry's background transcription: a queued one is dropped, a
/// running one stops after the chunk it is on. The entry keeps the text it
/// had before.
#[tauri::command]
#[specta::specta]
pub fn cancel_history_entry_transcription(jobs: State<'_, Arc<TranscriptionJobManager>>, id: i64) {
    jobs.cancel(id);
}

/// Queues the entry to be transcribed again, split by speaker. Downloads the
/// diarization model first if it's missing.
#[tauri::command]
#[specta::specta]
pub fn separate_history_entry_speakers(jobs: State<'_, Arc<TranscriptionJobManager>>, id: i64) {
    jobs.separate_speakers(id);
}

/// Stores what the user calls the entry's speakers, speaker 1 first.
#[tauri::command]
#[specta::specta]
pub async fn set_history_entry_speaker_names(
    history_manager: State<'_, Arc<HistoryManager>>,
    id: i64,
    names: Vec<String>,
) -> Result<HistoryEntry, String> {
    history_manager
        .set_speaker_names(id, names)
        .map_err(|e| e.to_string())
}

/// Summarizes `transcript`, which is the entry as the user sees it, with the
/// post-processing model. `None` if it was cancelled.
#[tauri::command]
#[specta::specta]
pub async fn summarize_history_entry(
    app: AppHandle,
    summaries: State<'_, Arc<Summaries>>,
    id: i64,
    transcript: String,
    instructions: String,
    merge_instructions: String,
) -> Result<Option<HistoryEntry>, String> {
    summaries
        .summarize(
            &app,
            id,
            transcript,
            Instructions {
                summarize: instructions,
                merge: merge_instructions,
            },
        )
        .await
        .map_err(|e| e.to_string())
}

/// Stops the entry's summary; it keeps the one it had.
#[tauri::command]
#[specta::specta]
pub fn cancel_history_entry_summary(summaries: State<'_, Arc<Summaries>>, id: i64) {
    summaries.cancel(id);
}

/// Asks where to save a Markdown note and writes it there. `false` if the
/// user closed the dialog.
#[tauri::command]
#[specta::specta]
pub async fn export_history_note(
    app: AppHandle,
    file_name: String,
    contents: String,
) -> Result<bool, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .add_filter("Markdown", &["md"])
        .set_file_name(file_name)
        .save_file(move |path| {
            let _ = tx.send(path);
        });
    let Some(path) = rx.await.map_err(|e| e.to_string())? else {
        return Ok(false);
    };
    let path = path.into_path().map_err(|e| e.to_string())?;
    std::fs::write(&path, contents)
        .map_err(|e| format!("Failed to write {}: {}", path.display(), e))?;
    Ok(true)
}

/// Adds an audio or video file to History and queues its transcription, split
/// by speaker if asked to.
/// Fails without adding anything if the file has no audio Handy can read.
#[tauri::command]
#[specta::specta]
pub async fn transcribe_file(
    jobs: State<'_, Arc<TranscriptionJobManager>>,
    path: String,
    by_speaker: bool,
) -> Result<HistoryEntry, String> {
    let jobs = Arc::clone(&jobs);
    tauri::async_runtime::spawn_blocking(move || {
        jobs.transcribe_file(PathBuf::from(path), by_speaker)
    })
    .await
    .map_err(|e| format!("Failed to read the file: {}", e))?
    .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn update_history_limit(
    app: AppHandle,
    history_manager: State<'_, Arc<HistoryManager>>,
    limit: usize,
) -> Result<(), String> {
    let mut settings = crate::settings::get_settings(&app);
    settings.history_limit = limit;
    crate::settings::write_settings(&app, settings);

    history_manager
        .cleanup_old_entries()
        .map_err(|e| e.to_string())?;

    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn update_recording_retention_period(
    app: AppHandle,
    history_manager: State<'_, Arc<HistoryManager>>,
    period: String,
) -> Result<(), String> {
    use crate::settings::RecordingRetentionPeriod;

    let retention_period = match period.as_str() {
        "never" => RecordingRetentionPeriod::Never,
        "preserve_limit" => RecordingRetentionPeriod::PreserveLimit,
        "days3" => RecordingRetentionPeriod::Days3,
        "weeks2" => RecordingRetentionPeriod::Weeks2,
        "months3" => RecordingRetentionPeriod::Months3,
        _ => return Err(format!("Invalid retention period: {}", period)),
    };

    let mut settings = crate::settings::get_settings(&app);
    settings.recording_retention_period = retention_period;
    crate::settings::write_settings(&app, settings);

    history_manager
        .cleanup_old_entries()
        .map_err(|e| e.to_string())?;

    Ok(())
}
