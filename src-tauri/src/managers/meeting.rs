//! Records a meeting: the microphone and what the computer plays, mixed into
//! one recording on disk. The other people in a call only reach Handy through
//! the computer's own output.

use anyhow::{anyhow, Context, Result};
use handy_recorder::{AudioChunk, Channels, ErrorKind, Recorder, Sink};
use hound::{SampleFormat, WavReader, WavSpec, WavWriter};
use log::{info, warn};
use rodio::cpal::{
    self,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::VecDeque;
use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use tauri_specta::Event;

use crate::audio_toolkit::{get_cpal_host, Resampled};
use crate::managers::audio::AudioRecordingManager;
use crate::managers::history::{HistoryEntry, HistoryManager};
use crate::managers::transcription_jobs::TranscriptionJobManager;
use crate::notices::{self, Notice, NoticeCode, NoticeSource};

const SAMPLE_RATE: u32 = 16_000;
const SAMPLES_PER_MS: u64 = SAMPLE_RATE as u64 / 1000;
const TICK: Duration = Duration::from_millis(100);
/// How long a source may deliver nothing before it counts as silent. What the
/// computer plays arrives only while something is playing.
const SILENT_AFTER: u64 = 1000 * SAMPLES_PER_MS;
/// How late audio has to be before the gap ahead of it is filled.
const GAP: u64 = 200 * SAMPLES_PER_MS;
/// How often the file on disk is made complete, so a crash loses no more.
const FLUSH_EVERY: Duration = Duration::from_secs(5);
/// How often a lost or switched device is opened again.
const REOPEN_EVERY: Duration = Duration::from_secs(2);

const FILE_PREFIX: &str = "handy-meeting-";
const PARTIAL_SUFFIX: &str = ".wav.partial";

const MICROPHONE: usize = 0;
const COMPUTER: usize = 1;

/// The meeting being recorded.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Type)]
pub struct MeetingStatus {
    /// When it started, in milliseconds since the Unix epoch.
    pub started_at: i64,
    /// Whether the microphone is recorded.
    pub microphone: bool,
    /// Whether what the computer plays is recorded. Windows only.
    pub computer_audio: bool,
}

/// Sent when a meeting recording starts, ends, or gains or loses a source.
#[derive(Clone, Debug, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct MeetingChanged {
    pub status: Option<MeetingStatus>,
}

struct Meeting {
    status: MeetingStatus,
    messages: Sender<Message>,
    writer: JoinHandle<()>,
    partial: PathBuf,
}

pub struct MeetingManager {
    app: AppHandle,
    meeting: Mutex<Option<Meeting>>,
}

impl MeetingManager {
    pub fn new(app: &AppHandle) -> Arc<Self> {
        Arc::new(Self {
            app: app.clone(),
            meeting: Mutex::new(None),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Option<Meeting>> {
        self.meeting
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn status(&self) -> Option<MeetingStatus> {
        self.lock().as_ref().map(|m| m.status.clone())
    }

    /// Starts recording. Fails if neither source can be opened; with only one
    /// of them, the status says which.
    pub fn start(&self) -> Result<MeetingStatus> {
        let mut meeting = self.lock();
        if meeting.is_some() {
            return Err(anyhow!("A meeting is already being recorded"));
        }
        let started_at = chrono::Utc::now().timestamp_millis();
        let partial = self
            .app
            .state::<Arc<HistoryManager>>()
            .get_audio_file_path(&format!("{FILE_PREFIX}{started_at}{PARTIAL_SUFFIX}"));

        let (messages, received) = mpsc::channel();
        let (ready, opened) = mpsc::channel();
        let writer = thread::Builder::new().name("meeting".into()).spawn({
            let app = self.app.clone();
            let messages = messages.clone();
            let partial = partial.clone();
            move || run(&app, &partial, messages, &received, &ready)
        })?;
        let [microphone, computer_audio] = match opened.recv() {
            Ok(Ok(sources)) => sources,
            Ok(Err(e)) => {
                let _ = writer.join();
                return Err(e);
            }
            Err(_) => return Err(anyhow!("The meeting recorder stopped unexpectedly")),
        };
        let status = MeetingStatus {
            started_at,
            microphone,
            computer_audio,
        };
        info!("Recording a meeting: {status:?}");
        *meeting = Some(Meeting {
            status: status.clone(),
            messages,
            writer,
            partial,
        });
        drop(meeting);
        self.emit(Some(status.clone()));
        Ok(status)
    }

    /// Ends the recording, adds it to History as `name` and queues it to be
    /// transcribed by speaker.
    pub fn stop(&self, name: String) -> Result<HistoryEntry> {
        let meeting = self
            .lock()
            .take()
            .ok_or_else(|| anyhow!("No meeting is being recorded"))?;
        // Fails if the writer already gave up; what it wrote is still there.
        let _ = meeting.messages.send(Message::Stop);
        if meeting.writer.join().is_err() {
            warn!("The meeting recorder crashed; keeping what it had written");
        }
        self.emit(None);
        self.add_to_history(&meeting.partial, name)
    }

    /// Adds recordings that a crash or a quit cut short to History.
    pub fn recover(&self) {
        let hm = self.app.state::<Arc<HistoryManager>>();
        let marker = hm.get_audio_file_path(FILE_PREFIX);
        let Some(entries) = marker.parent().and_then(|dir| std::fs::read_dir(dir).ok()) else {
            return;
        };
        for entry in entries.flatten() {
            let file_name = entry.file_name().to_string_lossy().into_owned();
            if !file_name.starts_with(FILE_PREFIX) || !file_name.ends_with(PARTIAL_SUFFIX) {
                continue;
            }
            let path = entry.path();
            match self.add_to_history(&path, file_name.replace(PARTIAL_SUFFIX, ".wav")) {
                Ok(entry) => info!("Recovered a meeting as history entry {}", entry.id),
                Err(e) => warn!("Failed to recover {}: {}", path.display(), e),
            }
        }
    }

    fn add_to_history(&self, partial: &Path, name: String) -> Result<HistoryEntry> {
        let samples = WavReader::open(partial)
            .context("Failed to read the recording")?
            .len();
        if samples == 0 {
            let _ = std::fs::remove_file(partial);
            return Err(anyhow!("The recording has no audio"));
        }
        // Drops `.partial`.
        let recording = partial.with_extension("");
        std::fs::rename(partial, &recording).context("Failed to keep the recording")?;
        let file_name = recording
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.app
            .state::<Arc<TranscriptionJobManager>>()
            .add_recording(file_name, name, true)
    }

    fn set_sources(&self, [microphone, computer_audio]: [bool; 2]) {
        let status = {
            let mut meeting = self.lock();
            let Some(meeting) = meeting.as_mut() else {
                return;
            };
            meeting.status.microphone = microphone;
            meeting.status.computer_audio = computer_audio;
            meeting.status.clone()
        };
        self.emit(Some(status));
    }

    fn emit(&self, status: Option<MeetingStatus>) {
        if let Err(e) = (MeetingChanged { status }).emit(&self.app) {
            warn!("Failed to emit the meeting status: {}", e);
        }
    }
}

enum Message {
    Audio {
        track: usize,
        samples: Vec<f32>,
        at: Instant,
    },
    Stop,
}

/// The writer thread: owns both devices and the file.
fn run(
    app: &AppHandle,
    partial: &Path,
    messages: Sender<Message>,
    received: &Receiver<Message>,
    ready: &Sender<Result<[bool; 2]>>,
) {
    let started = Instant::now();
    let mut sources = Sources::open(app, messages);
    let mut open = sources.are_open();
    if open == [false; 2] {
        let error = sources
            .error
            .take()
            .unwrap_or_else(|| anyhow!("Neither the microphone nor the computer's audio opened"));
        let _ = ready.send(Err(error));
        return;
    }
    let mut writer = match create_wav(partial) {
        Ok(writer) => writer,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let _ = ready.send(Ok(open));

    let mut mixer = Mixer::default();
    let mut ticked = started;
    let mut flushed = started;
    let mut checked = started;
    let result = loop {
        match received.recv_timeout(TICK) {
            Ok(Message::Audio { track, samples, at }) => {
                mixer.push(track, &samples, position(started, at));
            }
            Ok(Message::Stop) | Err(RecvTimeoutError::Disconnected) => break Ok(()),
            Err(RecvTimeoutError::Timeout) => {}
        }
        let now = Instant::now();
        if now - ticked < TICK {
            continue;
        }
        ticked = now;
        mixer.pad_to(position(started, now).saturating_sub(SILENT_AFTER));
        if let Err(e) = write_samples(&mut writer, mixer.drain()) {
            break Err(e);
        }
        if now - flushed >= FLUSH_EVERY {
            flushed = now;
            if let Err(e) = writer.flush() {
                break Err(e);
            }
        }
        if now - checked >= REOPEN_EVERY {
            sources.reopen_lost();
            checked = Instant::now();
            if sources.are_open() != open {
                open = sources.are_open();
                app.state::<Arc<MeetingManager>>().set_sources(open);
            }
        }
    };

    // Closing hands over what the devices still hold.
    drop(sources);
    let result = result.and_then(|()| {
        for message in received.try_iter() {
            if let Message::Audio { track, samples, at } = message {
                mixer.push(track, &samples, position(started, at));
            }
        }
        mixer.pad_to(mixer.end());
        write_samples(&mut writer, mixer.drain())
    });
    if let Err(e) = result.and(writer.finalize()) {
        warn!("Failed to write the meeting recording: {}", e);
        notices::raise(
            app,
            Notice::new(NoticeCode::RecordingFailed, NoticeSource::File).with_detail(e.to_string()),
        );
    }
}

/// How many samples after `started` it was at `at`.
fn position(started: Instant, at: Instant) -> u64 {
    at.saturating_duration_since(started).as_micros() as u64 * SAMPLES_PER_MS / 1000
}

type Writer = WavWriter<BufWriter<File>>;

fn create_wav(path: &Path) -> Result<Writer> {
    let spec = WavSpec {
        channels: 1,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 16,
        sample_format: SampleFormat::Int,
    };
    WavWriter::create(path, spec).context("Failed to create the recording")
}

fn write_samples(writer: &mut Writer, samples: Vec<f32>) -> hound::Result<()> {
    for sample in samples {
        writer.write_sample((sample * i16::MAX as f32) as i16)?;
    }
    Ok(())
}

/// Adds up the sources on one timeline.
#[derive(Default)]
struct Mixer {
    tracks: [Track; 2],
}

#[derive(Default)]
struct Track {
    /// Not yet mixed. Both tracks' buffers start at the same moment.
    samples: VecDeque<f32>,
    /// Samples ever received or filled in.
    end: u64,
}

impl Track {
    fn pad_to(&mut self, end: u64) {
        if end > self.end {
            let missing = (end - self.end) as usize;
            self.samples.extend(std::iter::repeat_n(0.0, missing));
            self.end = end;
        }
    }
}

impl Mixer {
    /// Adds `samples`, the last of which was heard at `at`.
    fn push(&mut self, track: usize, samples: &[f32], at: u64) {
        let track = &mut self.tracks[track];
        let start = at.saturating_sub(samples.len() as u64);
        if start > track.end + GAP {
            track.pad_to(start);
        }
        track.samples.extend(samples);
        track.end += samples.len() as u64;
    }

    /// Fills sources that have delivered nothing up to `end` with silence.
    fn pad_to(&mut self, end: u64) {
        for track in &mut self.tracks {
            track.pad_to(end);
        }
    }

    fn end(&self) -> u64 {
        self.tracks.iter().map(|t| t.end).max().unwrap_or(0)
    }

    /// The mix, as far as every source reaches.
    fn drain(&mut self) -> Vec<f32> {
        let ready = self.tracks.iter().map(|t| t.samples.len()).min();
        let mut mix = vec![0.0f32; ready.unwrap_or(0)];
        for track in &mut self.tracks {
            for (sum, sample) in mix
                .iter_mut()
                .zip(track.samples.drain(..ready.unwrap_or(0)))
            {
                *sum += sample;
            }
        }
        for sample in &mut mix {
            *sample = sample.clamp(-1.0, 1.0);
        }
        mix
    }
}

struct Sources {
    app: AppHandle,
    messages: Sender<Message>,
    microphone: Option<Microphone>,
    computer: Option<ComputerAudio>,
    /// Why the microphone didn't open.
    error: Option<anyhow::Error>,
}

impl Sources {
    fn open(app: &AppHandle, messages: Sender<Message>) -> Self {
        let mut sources = Self {
            app: app.clone(),
            messages,
            microphone: None,
            computer: None,
            error: None,
        };
        sources.reopen_lost();
        sources
    }

    fn are_open(&self) -> [bool; 2] {
        [self.microphone.is_some(), self.computer.is_some()]
    }

    /// Opens what isn't open, has failed, or is no longer the default output.
    fn reopen_lost(&mut self) {
        if self.microphone.as_ref().is_none_or(Microphone::has_failed) {
            self.microphone = None;
            match Microphone::open(&self.app, self.messages.clone()) {
                Ok(microphone) => self.microphone = Some(microphone),
                Err(e) => {
                    warn!("Meeting: the microphone didn't open: {e}");
                    self.error = Some(e);
                }
            }
        }
        // Only WASAPI records an output device directly.
        if cfg!(windows) && self.computer.as_ref().is_none_or(ComputerAudio::is_stale) {
            self.computer = None;
            match ComputerAudio::open(self.messages.clone()) {
                Ok(computer) => self.computer = Some(computer),
                Err(e) => warn!("Meeting: the computer's audio didn't open: {e}"),
            }
        }
    }
}

struct Microphone {
    recorder: Recorder<MeetingSink>,
    failed: Arc<AtomicBool>,
}

struct MeetingSink(Sender<Message>);

impl Sink for MeetingSink {
    fn process_chunk(&mut self, chunk: AudioChunk<'_>) {
        let _ = self.0.send(Message::Audio {
            track: MICROPHONE,
            samples: chunk.samples[..chunk.valid_frames].to_vec(),
            at: Instant::now(),
        });
    }
}

impl Microphone {
    fn open(app: &AppHandle, messages: Sender<Message>) -> Result<Self> {
        let mut config = app
            .state::<Arc<AudioRecordingManager>>()
            .meeting_microphone_config();
        let failed = Arc::new(AtomicBool::new(false));
        let open = |config| {
            let failed = Arc::clone(&failed);
            Recorder::open_with_failure_handler(config, move |_| {
                failed.store(true, Ordering::Release)
            })
        };
        let recorder = match open(config.clone()) {
            // The channel was chosen on a different microphone.
            Err(e) if e.kind() == ErrorKind::InvalidChannel => {
                config.channels = Channels::MixToMono;
                open(config)
            }
            result => result,
        }?;
        recorder
            .start(MeetingSink(messages))
            .map_err(handy_recorder::Error::from)?;
        Ok(Self { recorder, failed })
    }

    fn has_failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }
}

impl Drop for Microphone {
    fn drop(&mut self) {
        // Delivers the last chunk.
        if let Err(e) = self.recorder.stop() {
            warn!("Meeting: the microphone didn't stop cleanly: {e}");
        }
    }
}

/// What the default output device plays, recorded in loopback.
struct ComputerAudio {
    _stream: cpal::Stream,
    device: Option<cpal::DeviceId>,
    failed: Arc<AtomicBool>,
}

impl ComputerAudio {
    fn open(messages: Sender<Message>) -> Result<Self> {
        let host = get_cpal_host();
        let id = default_output(&host);
        // The device itself, not "the default": WASAPI ends a stream on the
        // default when the user switches.
        let device = host
            .output_devices()?
            .find(|d| id.is_some() && d.id().ok() == id)
            .or_else(|| host.default_output_device())
            .ok_or_else(|| anyhow!("No output device found"))?;
        let config = device.default_output_config()?;
        let channels = usize::from(config.channels().max(1));
        let failed = Arc::new(AtomicBool::new(false));

        let mut resampled = Resampled::new(config.sample_rate())?;
        let on_audio = {
            let failed = Arc::clone(&failed);
            move |frames: &[f32]| {
                let mono = frames
                    .chunks_exact(channels)
                    .map(|frame| frame.iter().sum::<f32>() / channels as f32);
                if resampled.push(mono).is_err() {
                    failed.store(true, Ordering::Release);
                }
                let _ = messages.send(Message::Audio {
                    track: COMPUTER,
                    samples: resampled.take_output(),
                    at: Instant::now(),
                });
            }
        };
        let on_error = {
            let failed = Arc::clone(&failed);
            move |e: cpal::Error| {
                warn!("Meeting: the computer's audio stopped: {e}");
                failed.store(true, Ordering::Release);
            }
        };
        // Shared-mode WASAPI mixes in f32.
        if config.sample_format() != cpal::SampleFormat::F32 {
            return Err(anyhow!(
                "Unsupported output format: {:?}",
                config.sample_format()
            ));
        }
        let mut on_audio = on_audio;
        let stream = device.build_input_stream(
            config.into(),
            move |frames: &[f32], _: &cpal::InputCallbackInfo| on_audio(frames),
            on_error,
            None,
        )?;
        stream.play()?;
        Ok(Self {
            _stream: stream,
            device: id,
            failed,
        })
    }

    fn is_stale(&self) -> bool {
        self.failed.load(Ordering::Acquire) || default_output(&get_cpal_host()) != self.device
    }
}

fn default_output(host: &cpal::Host) -> Option<cpal::DeviceId> {
    host.default_output_device().and_then(|d| d.id().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sources_are_added_up_and_clamped() {
        let mut mixer = Mixer::default();
        mixer.push(MICROPHONE, &[0.25, 0.75, 0.5], 3);
        mixer.push(COMPUTER, &[0.5, 0.75], 2);

        assert_eq!(mixer.drain(), [0.75, 1.0]);

        mixer.push(COMPUTER, &[0.25], 3);
        assert_eq!(mixer.drain(), [0.75]);
    }

    #[test]
    fn a_silent_source_does_not_hold_up_the_other() {
        let mut mixer = Mixer::default();
        mixer.push(MICROPHONE, &[0.5; 1000], 1000);
        assert!(mixer.drain().is_empty());

        mixer.pad_to(600);

        assert_eq!(mixer.drain(), [0.5; 600]);
    }

    #[test]
    fn audio_after_a_pause_lands_when_it_was_heard() {
        let mut mixer = Mixer::default();
        mixer.push(COMPUTER, &[0.5; 10], 10);
        // Ten seconds later.
        let later = 160_000;
        mixer.push(COMPUTER, &[0.5; 10], later);
        mixer.pad_to(later);

        let mix = mixer.drain();

        assert_eq!(mix.len() as u64, later);
        assert_eq!(mix[later as usize - 10..], [0.5; 10]);
        assert!(mix[10..later as usize - 10].iter().all(|&s| s == 0.0));
    }

    #[test]
    fn jitter_leaves_no_holes() {
        let mut mixer = Mixer::default();
        for (chunk, late) in [0, 40, 0, 90, 10].into_iter().enumerate() {
            let at = (chunk as u64 + 1) * 480 + late * SAMPLES_PER_MS;
            mixer.push(MICROPHONE, &[0.5; 480], at);
        }
        mixer.pad_to(mixer.end());

        assert_eq!(mixer.drain(), [0.5; 5 * 480]);
    }

    #[test]
    fn an_unfinished_recording_keeps_what_was_flushed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("meeting.wav.partial");
        let mut writer = create_wav(&path).unwrap();
        write_samples(&mut writer, vec![0.5; 16_000]).unwrap();
        writer.flush().unwrap();
        write_samples(&mut writer, vec![0.5; 100]).unwrap();
        // A crash: neither finalized nor dropped.
        std::mem::forget(writer);

        let samples = crate::audio_toolkit::read_wav_samples(&path).unwrap();

        assert_eq!(samples.len(), 16_000);
    }
}
