//! Background transcription, always chunked: chunks are the unit of
//! progress, of yielding to dictation, and of retry.

use anyhow::Result;
use log::{debug, info, warn};
use std::path::Path;
use std::time::Instant;
use transcribe_cpp::{RunOptions, TimestampKind, Transcript};

use super::{
    agreed_language, engine_error, post_process_transcription_text, real_time_factor, BatchContext,
    Transcription, TranscriptionManager,
};
use crate::audio_toolkit::chunking::{join_transcripts, Chunker};
use crate::engine_supervisor::EngineError;
use crate::language_detection::LanguageDecision;
use crate::managers::audio::create_detector;
use crate::managers::diarizer::diarize;
use crate::speakers::{spans, turns_from_words, SpeakerTranscript};

/// Tries per chunk when a dictation's cancel interrupts it.
const MAX_CHUNK_ATTEMPTS: usize = 3;

/// Audio handed to the chunker at a time: the first chunk is transcribed
/// without scoring the whole file first. Cuts match the whole-file plan (a
/// rare short blip at a feed boundary can nudge one within its pause).
const FEED_SAMPLES: usize = 60 * 16_000;

/// Percent of a transcription by speaker that finding the speakers takes.
const DIARIZE_SHARE: usize = 40;

/// What a background transcription asks of whoever runs it.
pub trait ChunkControl {
    /// Called before each feed to the chunker and before each chunk is
    /// decoded. Blocks while dictation is using the engine; `false` stops the
    /// transcription.
    fn proceed(&self) -> bool;
    /// `done` of `total` samples are transcribed.
    fn progress(&self, done: usize, total: usize);
}

impl TranscriptionManager {
    /// Transcribe `audio` chunk by chunk with the selected model, one
    /// paragraph per chunk. `None` if `control` stopped it.
    pub fn transcribe_in_chunks(
        &self,
        audio: Vec<f32>,
        control: &dyn ChunkControl,
    ) -> Result<Option<Transcription>> {
        let started = Instant::now();
        let total = audio.len();
        if total == 0 {
            return Ok(Some(Transcription {
                text: String::new(),
                language: None,
            }));
        }

        self.touch_activity();
        self.initiate_model_load(false);
        // Read once: the model can't change until the job ends.
        let BatchContext {
            settings,
            active_model,
            setup,
            ..
        } = self.batch_context(&audio)?;

        let backend = settings.vad_backend;
        let app_handle = self.app_handle.clone();
        let mut chunker = Chunker::new(Box::new(move || create_detector(backend, &app_handle)));
        let mut pieces = audio.chunks(FEED_SAMPLES);

        let mut transcripts: Vec<Transcript> = Vec::new();
        let mut done = 0;
        control.progress(done, total);
        loop {
            // Scoring waits out dictation too, and stops on cancel.
            if !control.proceed() {
                return Ok(None);
            }
            let (chunks, last) = match pieces.next() {
                Some(piece) => (chunker.push(piece), false),
                None => (chunker.finish(), true),
            };
            for chunk in chunks {
                let len = chunk.len();
                let Some(transcript) = self.decode_background_chunk(
                    chunk,
                    &setup.run_options,
                    &active_model,
                    control,
                )?
                else {
                    return Ok(None);
                };
                transcripts.push(transcript);
                done += len;
                control.progress(done, total);
            }
            if last {
                break;
            }
        }

        debug!("Transcribed {} chunks in the background", transcripts.len());
        let language = setup.spoken_language(agreed_language(&transcripts).as_deref());
        let paragraphs: Vec<String> = transcripts
            .into_iter()
            .map(|t| {
                let output_language = setup.output_language(&settings, t.language);
                post_process_transcription_text(
                    t.text,
                    &settings,
                    setup.custom_words_prompted(),
                    &output_language,
                    &setup.languages,
                )
            })
            .filter(|p| !p.trim().is_empty())
            .collect();

        let elapsed_secs = started.elapsed().as_secs_f64();
        let audio_secs = total as f64 / 16_000.0;
        info!(
            "Background transcription of {:.1}s of audio in {} paragraphs took {:.1}s ({:.1}x real time)",
            audio_secs,
            paragraphs.len(),
            elapsed_secs,
            real_time_factor(audio_secs, elapsed_secs)
        );
        Ok(Some(Transcription {
            text: paragraphs.join("\n\n"),
            language: Some(language),
        }))
    }

    /// One chunk's transcript, tried again when a dictation's cancel caught
    /// it. `None` if `control` stopped it.
    fn decode_background_chunk(
        &self,
        chunk: Vec<f32>,
        run_options: &RunOptions,
        active_model: &str,
        control: &dyn ChunkControl,
    ) -> Result<Option<Transcript>> {
        let mut attempts = 0;
        loop {
            if !control.proceed() {
                return Ok(None);
            }
            attempts += 1;
            // A fresh mark per chunk: a dictation's cancel stops only
            // the chunk it caught, which is then tried again.
            let mark = self.engine.cancel_mark();
            match self.run_batch(mark, chunk.clone(), run_options, active_model) {
                Ok(transcript) => return Ok(Some(transcript)),
                Err(EngineError::Cancelled) if attempts < MAX_CHUNK_ATTEMPTS => {
                    warn!("A background chunk was cancelled; trying it again");
                }
                Err(e) => return Err(engine_error(e)),
            }
        }
    }

    /// Transcribe `audio` like [`transcribe_in_chunks`](Self::transcribe_in_chunks),
    /// split by who speaks. A model with word times decodes the usual chunks
    /// and each word goes to its speaker; any other model decodes each
    /// speaker's stretch of audio on its own.
    pub fn transcribe_by_speaker(
        &self,
        audio: Vec<f32>,
        diarizer: &Path,
        control: &dyn ChunkControl,
    ) -> Result<Option<(SpeakerTranscript, Option<LanguageDecision>)>> {
        let started = Instant::now();
        let total = audio.len();
        self.touch_activity();
        self.initiate_model_load(false);
        let segments = {
            let finding = Share {
                control,
                from: 0,
                of: DIARIZE_SHARE,
            };
            match diarize(diarizer, &audio, &finding)? {
                Some(segments) => segments,
                None => return Ok(None),
            }
        };
        if segments.is_empty() {
            return Ok(Some((SpeakerTranscript::default(), None)));
        }
        let BatchContext {
            info,
            settings,
            active_model,
            setup,
        } = self.batch_context(&audio)?;
        let decoding = Share {
            control,
            from: DIARIZE_SHARE,
            of: 100 - DIARIZE_SHARE,
        };
        let backend = settings.vad_backend;
        let new_chunker = || {
            let app_handle = self.app_handle.clone();
            Chunker::new(Box::new(move || create_detector(backend, &app_handle)))
        };

        let word_times = matches!(
            info.capabilities.max_timestamp_kind,
            TimestampKind::Word | TimestampKind::Token
        );
        let mut transcripts: Vec<Transcript> = Vec::new();
        let turns = if word_times {
            // What the model times is what gets split, so it has to be asked
            // for; the default leaves it to the model.
            let run_options = RunOptions {
                timestamps: info.capabilities.max_timestamp_kind,
                ..setup.run_options.clone()
            };
            let mut chunker = new_chunker();
            let mut pieces = audio.chunks(FEED_SAMPLES);
            let mut words = Vec::new();
            let mut done = 0;
            loop {
                if !decoding.proceed() {
                    return Ok(None);
                }
                let (chunks, last) = match pieces.next() {
                    Some(piece) => (chunker.push(piece), false),
                    None => (chunker.finish(), true),
                };
                for chunk in chunks {
                    let len = chunk.len();
                    let Some(mut transcript) =
                        self.decode_background_chunk(chunk, &run_options, &active_model, control)?
                    else {
                        return Ok(None);
                    };
                    words.push((samples_to_ms(done), std::mem::take(&mut transcript.words)));
                    transcripts.push(transcript);
                    done += len;
                    decoding.progress(done, total);
                }
                if last {
                    break;
                }
            }
            turns_from_words(&words, &segments)
        } else {
            let mut turns = spans(&segments, samples_to_ms(total));
            for turn in &mut turns {
                let end = ms_to_samples(turn.end_ms).min(total);
                let start = ms_to_samples(turn.start_ms).min(end);
                let mut chunker = new_chunker();
                let mut chunks = chunker.push(&audio[start..end]);
                chunks.extend(chunker.finish());
                let mut texts = Vec::new();
                for chunk in chunks {
                    let Some(transcript) = self.decode_background_chunk(
                        chunk,
                        &setup.run_options,
                        &active_model,
                        control,
                    )?
                    else {
                        return Ok(None);
                    };
                    texts.push(transcript.text.clone());
                    transcripts.push(transcript);
                }
                turn.text = join_transcripts(&texts);
                decoding.progress(end, total);
            }
            turns
        };

        let detected = agreed_language(&transcripts);
        let language = setup.spoken_language(detected.as_deref());
        let output_language = setup.output_language(&settings, detected);
        let transcript = SpeakerTranscript::new(
            turns
                .into_iter()
                .map(|mut turn| {
                    turn.text = post_process_transcription_text(
                        turn.text,
                        &settings,
                        setup.custom_words_prompted(),
                        &output_language,
                        &setup.languages,
                    );
                    turn
                })
                .collect(),
        );
        info!(
            "Split {:.1}s of audio into {} turns in {:.1}s",
            total as f64 / 16_000.0,
            transcript.turns.len(),
            started.elapsed().as_secs_f64()
        );
        Ok(Some((transcript, Some(language))))
    }
}

fn samples_to_ms(samples: usize) -> i64 {
    (samples / 16) as i64
}

fn ms_to_samples(ms: i64) -> usize {
    ms.max(0) as usize * 16
}

/// One step's part of a job's progress: `of` percent, after the first `from`.
struct Share<'a> {
    control: &'a dyn ChunkControl,
    from: usize,
    of: usize,
}

impl ChunkControl for Share<'_> {
    fn proceed(&self) -> bool {
        self.control.proceed()
    }

    fn progress(&self, done: usize, total: usize) {
        self.control
            .progress(self.from * total + self.of * done, 100 * total);
    }
}
