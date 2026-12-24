//! Who said what: joins a transcription's word times with a diarization
//! model's speaker segments into one turn per speaker change.

use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::HashMap;
use transcribe_cpp::{SpeakerSegment, Word};

/// A turn this long starts a new paragraph at the next sentence end, so a
/// monologue still gets a timestamp now and then.
const LONG_TURN_MS: i64 = 60_000;
/// Word times are only good to a few frames, so up to this many words can
/// land on the wrong side of a speaker change.
const MAX_STRAY_WORDS: usize = 3;
/// A longer pause means the words before and after it aren't one sentence.
const SENTENCE_PAUSE_MS: i64 = 400;
/// Segments of one speaker this close together are decoded as one span.
const SPAN_GAP_MS: i64 = 1_000;
/// Shorter spans hold no recognizable word.
const MIN_SPAN_MS: i64 = 250;
/// Audio kept around a span, so its first and last sounds aren't cut off.
const SPAN_PAD_MS: i64 = 100;

/// What one speaker says until the next one takes over.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct SpeakerTurn {
    /// 1-based, in order of first appearance.
    pub speaker: u32,
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
}

/// A transcription split by speaker.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct SpeakerTranscript {
    pub turns: Vec<SpeakerTurn>,
    /// What the user calls each speaker, speaker 1 first. Empty or missing
    /// until they name them.
    #[serde(default)]
    pub names: Vec<String>,
}

impl SpeakerTranscript {
    /// Numbers the speakers in order of first appearance and drops turns
    /// without text.
    pub fn new(turns: Vec<SpeakerTurn>) -> Self {
        let mut numbers = HashMap::new();
        let turns = turns
            .into_iter()
            .filter(|turn| !turn.text.trim().is_empty())
            .map(|mut turn| {
                let next = numbers.len() as u32 + 1;
                turn.speaker = *numbers.entry(turn.speaker).or_insert(next);
                turn
            })
            .collect();
        Self {
            turns,
            names: Vec::new(),
        }
    }

    /// The text alone, one paragraph per turn.
    pub fn plain_text(&self) -> String {
        self.turns
            .iter()
            .map(|turn| turn.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

/// One word on the recording's clock.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SpokenWord {
    speaker: u32,
    start_ms: i64,
    end_ms: i64,
    text: String,
}

impl SpokenWord {
    fn ends_sentence(&self) -> bool {
        self.text
            .trim_end_matches(['"', '\'', '”', '“', '»', '«', ')'])
            .ends_with(['.', '?', '!', '…', '。', '？', '！'])
    }
}

/// Splits decoded chunks into turns. Each chunk's words count from its
/// `offset_ms` in the recording.
pub fn turns_from_words(
    chunks: &[(i64, Vec<Word>)],
    segments: &[SpeakerSegment],
) -> Vec<SpeakerTurn> {
    let mut words: Vec<SpokenWord> = chunks
        .iter()
        .flat_map(|(offset_ms, words)| {
            words
                .iter()
                .map(move |word| (offset_ms + word.t0_ms, offset_ms + word.t1_ms, word))
        })
        .filter(|(_, _, word)| !word.text.trim().is_empty())
        .map(|(start_ms, end_ms, word)| SpokenWord {
            speaker: speaker_at((start_ms + end_ms) / 2, segments),
            start_ms,
            end_ms,
            text: word.text.trim().to_string(),
        })
        .collect();
    align_changes_to_sentences(&mut words);
    join_words(&words)
}

/// The speaker at `at_ms`, or the nearest one in a pause. Where two overlap,
/// the shorter segment wins: it is the interjection, not the main speaker.
fn speaker_at(at_ms: i64, segments: &[SpeakerSegment]) -> u32 {
    segments
        .iter()
        .min_by_key(|s| {
            let distance = (s.t0_ms - at_ms).max(at_ms - s.t1_ms).max(0);
            (distance, s.t1_ms - s.t0_ms)
        })
        .map_or(1, |s| s.speaker_id.max(1) as u32)
}

/// Moves a speaker change that falls a few words beside a sentence end onto
/// that sentence end.
fn align_changes_to_sentences(words: &mut [SpokenWord]) {
    for i in 1..words.len() {
        let (before, after) = (words[i - 1].speaker, words[i].speaker);
        let pause = words[i].start_ms - words[i - 1].end_ms;
        if before == after || words[i - 1].ends_sentence() || pause >= SENTENCE_PAUSE_MS {
            continue;
        }
        for n in 1..=MAX_STRAY_WORDS {
            // The sentence ends just after the change: its rest still belongs
            // to the previous speaker.
            if let Some(rest) = words.get(i..i + n) {
                if rest[n - 1].ends_sentence() && rest.iter().all(|w| w.speaker == after) {
                    words[i..i + n].iter_mut().for_each(|w| w.speaker = before);
                    break;
                }
            }
            // It ended just before: these words already open the next turn.
            if i > n && words[i - n - 1].ends_sentence() {
                let opening = &mut words[i - n..i];
                if opening.iter().all(|w| w.speaker == before) {
                    opening.iter_mut().for_each(|w| w.speaker = after);
                    break;
                }
            }
        }
    }
}

fn join_words(words: &[SpokenWord]) -> Vec<SpeakerTurn> {
    let mut turns: Vec<SpeakerTurn> = Vec::new();
    let mut sentence_ended = false;
    for word in words {
        match turns.last_mut() {
            Some(turn)
                if turn.speaker == word.speaker
                    && !(sentence_ended && word.start_ms - turn.start_ms > LONG_TURN_MS) =>
            {
                turn.text.push(' ');
                turn.text.push_str(&word.text);
                turn.end_ms = word.end_ms;
            }
            _ => turns.push(SpeakerTurn {
                speaker: word.speaker,
                start_ms: word.start_ms,
                end_ms: word.end_ms,
                text: word.text.clone(),
            }),
        }
        sentence_ended = word.ends_sentence();
    }
    turns
}

/// The recording cut at speaker changes, for models that report no word
/// times: each span is decoded on its own. Spans come back in order, as turns
/// still without text. Speech over someone else's longer turn stays in it.
pub fn spans(segments: &[SpeakerSegment], total_ms: i64) -> Vec<SpeakerTurn> {
    let mut sorted: Vec<&SpeakerSegment> = segments.iter().collect();
    sorted.sort_by_key(|s| (s.t0_ms, s.t1_ms));
    let mut spans: Vec<SpeakerTurn> = Vec::new();
    for segment in sorted {
        let speaker = segment.speaker_id.max(1) as u32;
        let mut start_ms = segment.t0_ms;
        if let Some(last) = spans.last_mut() {
            if segment.t1_ms <= last.end_ms {
                continue;
            }
            if last.speaker == speaker && start_ms - last.end_ms < SPAN_GAP_MS {
                last.end_ms = segment.t1_ms;
                continue;
            }
            start_ms = start_ms.max(last.end_ms);
        }
        spans.push(SpeakerTurn {
            speaker,
            start_ms,
            end_ms: segment.t1_ms,
            text: String::new(),
        });
    }
    spans.retain(|span| span.end_ms - span.start_ms >= MIN_SPAN_MS);
    for span in &mut spans {
        span.start_ms = (span.start_ms - SPAN_PAD_MS).max(0);
        span.end_ms = (span.end_ms + SPAN_PAD_MS).min(total_ms);
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(speaker_id: i32, t0_ms: i64, t1_ms: i64) -> SpeakerSegment {
        SpeakerSegment {
            t0_ms,
            t1_ms,
            speaker_id,
            p: f32::NAN,
        }
    }

    /// Words of 200 ms each, 100 ms apart, from `start_ms`.
    fn words(start_ms: i64, text: &str) -> Vec<Word> {
        text.split_whitespace()
            .enumerate()
            .map(|(i, text)| Word {
                t0_ms: start_ms + i as i64 * 300,
                t1_ms: start_ms + i as i64 * 300 + 200,
                text: format!(" {text}"),
                ..Default::default()
            })
            .collect()
    }

    fn spoken(turns: &[SpeakerTurn]) -> Vec<(u32, &str)> {
        turns.iter().map(|t| (t.speaker, t.text.as_str())).collect()
    }

    #[test]
    fn words_go_to_whoever_is_speaking() {
        let chunks = [
            (0, words(0, "Guten Tag.")),
            (10_000, words(0, "Hallo zusammen.")),
        ];
        let turns = turns_from_words(&chunks, &[segment(1, 0, 600), segment(2, 9_900, 10_600)]);
        assert_eq!(spoken(&turns), [(1, "Guten Tag."), (2, "Hallo zusammen.")]);
        assert_eq!((turns[1].start_ms, turns[1].end_ms), (10_000, 10_500));
    }

    #[test]
    fn a_change_beside_a_sentence_end_moves_onto_it() {
        // "machen." starts after the diarizer already switched.
        let late = [(0, words(0, "Das können wir machen. Ja, sehr gern."))];
        let turns = turns_from_words(&late, &[segment(1, 0, 850), segment(2, 850, 3_000)]);
        assert_eq!(
            spoken(&turns),
            [(1, "Das können wir machen."), (2, "Ja, sehr gern.")]
        );
        // "Ja," is still inside the first speaker's segment.
        let early = [(
            0,
            words(0, "Das können wir machen. Ja, das ist sehr gut so."),
        )];
        let turns = turns_from_words(&early, &[segment(1, 0, 1_450), segment(2, 1_450, 4_000)]);
        assert_eq!(
            spoken(&turns),
            [
                (1, "Das können wir machen."),
                (2, "Ja, das ist sehr gut so.")
            ]
        );
    }

    #[test]
    fn an_interjection_over_a_longer_turn_is_kept() {
        let chunks = [(
            0,
            words(0, "Wir planen das so. Genau. Dann geht es weiter."),
        )];
        let turns = turns_from_words(&chunks, &[segment(1, 0, 5_000), segment(2, 1_150, 1_450)]);
        assert_eq!(
            spoken(&turns),
            [
                (1, "Wir planen das so."),
                (2, "Genau."),
                (1, "Dann geht es weiter.")
            ]
        );
    }

    #[test]
    fn a_long_turn_breaks_at_a_sentence_end() {
        let chunks = [
            (0, words(0, "Erster Satz.")),
            (61_000, words(0, "Zweiter Satz. Dritter Satz.")),
        ];
        let turns = turns_from_words(&chunks, &[segment(1, 0, 70_000)]);
        assert_eq!(
            spoken(&turns),
            [(1, "Erster Satz."), (1, "Zweiter Satz. Dritter Satz.")]
        );
    }

    #[test]
    fn speakers_are_numbered_as_they_appear() {
        let turn = |speaker, text: &str| SpeakerTurn {
            speaker,
            start_ms: 0,
            end_ms: 1,
            text: text.into(),
        };
        let transcript =
            SpeakerTranscript::new(vec![turn(4, " "), turn(3, "a"), turn(1, "b"), turn(3, "c")]);
        assert_eq!(spoken(&transcript.turns), [(1, "a"), (2, "b"), (1, "c")]);
        assert_eq!(transcript.plain_text(), "a\n\nb\n\nc");
    }

    #[test]
    fn spans_follow_the_speaker_changes() {
        let spans = spans(
            &[
                segment(1, 0, 2_000),
                segment(1, 2_500, 5_000),
                segment(2, 3_000, 3_600), // over speaker 1
                segment(2, 4_800, 8_000), // starts early
                segment(1, 8_050, 8_150), // too short
            ],
            8_050,
        );
        let ranges: Vec<_> = spans
            .iter()
            .map(|s| (s.speaker, s.start_ms, s.end_ms))
            .collect();
        assert_eq!(ranges, [(1, 0, 5_100), (2, 4_900, 8_050)]);
    }

    #[test]
    fn without_segments_everyone_is_speaker_one() {
        let turns = turns_from_words(&[(0, words(0, "Nur ich."))], &[]);
        assert_eq!(spoken(&turns), [(1, "Nur ich.")]);
    }
}
