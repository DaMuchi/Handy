//! The diarization model (who spoke when), loaded in Handy's process on CPU
//! for one recording at a time, like the language detector.

use anyhow::{anyhow, Result};
use log::info;
use std::path::Path;
use std::time::Instant;
use transcribe_cpp::{Backend, DiarizeOptions, Model, ModelOptions, SpeakerSegment};

use super::transcription::ChunkControl;
use crate::audio_toolkit::cpu_engine::init_cpu_backends;

/// Audio fed at a time: how often a cancel or a dictation gets through.
const FEED_SAMPLES: usize = 10 * 16_000;

/// Finds the speaker segments in 16 kHz mono `audio` with the model at `path`.
/// `None` if `control` stopped it.
pub fn diarize(
    path: &Path,
    audio: &[f32],
    control: &dyn ChunkControl,
) -> Result<Option<Vec<SpeakerSegment>>> {
    init_cpu_backends()?;
    let started = Instant::now();
    let model = Model::load_with(
        path,
        &ModelOptions {
            backend: Backend::Cpu,
            device: None,
            ..Default::default()
        },
    )
    .map_err(|e| anyhow!("Failed to load the speaker model: {e}"))?;
    let mut session = model
        .diarize_session()
        .map_err(|e| anyhow!("Model can't tell speakers apart: {e}"))?;
    // Default options are the offline ones; streaming them gives the same
    // result as one run, but can stop in between.
    let mut stream = session.stream(&DiarizeOptions::default())?;
    let mut done = 0;
    for piece in audio.chunks(FEED_SAMPLES) {
        if !control.proceed() {
            return Ok(None);
        }
        stream.feed(piece)?;
        done += piece.len();
        control.progress(done, audio.len());
    }
    if !control.proceed() {
        return Ok(None);
    }
    let segments = stream.flush()?.segments;
    info!(
        "Found {} speaker segments in {:.1}s of audio in {:.1}s",
        segments.len(),
        audio.len() as f64 / 16_000.0,
        started.elapsed().as_secs_f64()
    );
    Ok(Some(segments))
}
