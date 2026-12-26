//! Summarizes a transcript with the model set up for post-processing.

use anyhow::{anyhow, Result};
use log::info;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use tauri::{AppHandle, Manager};
use tokio::task::AbortHandle;

use crate::actions::{strip_invisible_chars, strip_think_block};
use crate::llm_client;
use crate::managers::history::{HistoryEntry, HistoryManager};
use crate::settings::{
    get_settings, AppSettings, PostProcessApiFormat, PostProcessProvider,
    APPLE_INTELLIGENCE_PROVIDER_ID,
};

/// The error the frontend answers with where to set a model up.
pub const NO_MODEL: &str = "no-model";

/// How much transcript a local model gets at once, about an hour of talk. A
/// longer context takes more memory than most graphics cards have.
const LOCAL_PART_CHARS: usize = 48_000;
/// Cloud models take far more; this only keeps a very long one in bounds.
const CLOUD_PART_CHARS: usize = 400_000;
/// German and English are nearer to four; a low guess leaves room.
const CHARS_PER_TOKEN: usize = 3;
/// Room for the summary itself.
const ANSWER_TOKENS: usize = 3_072;

/// What the model is told, in the user's language.
pub struct Instructions {
    pub summarize: String,
    /// For joining the summaries of a long transcript's parts.
    pub merge: String,
}

/// The summaries being written.
#[derive(Default)]
pub struct Summaries {
    running: Mutex<HashMap<i64, AbortHandle>>,
}

impl Summaries {
    fn lock(&self) -> MutexGuard<'_, HashMap<i64, AbortHandle>> {
        self.running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Summarizes `transcript` and stores it with the entry. `None` if it was
    /// cancelled.
    pub async fn summarize(
        &self,
        app: &AppHandle,
        entry_id: i64,
        transcript: String,
        instructions: Instructions,
    ) -> Result<Option<HistoryEntry>> {
        let settings = get_settings(app);
        let task = {
            let mut running = self.lock();
            if running.contains_key(&entry_id) {
                return Err(anyhow!("A summary is already being written"));
            }
            let task =
                tokio::spawn(async move { summarize(&settings, &transcript, &instructions).await });
            running.insert(entry_id, task.abort_handle());
            task
        };
        let result = task.await;
        self.lock().remove(&entry_id);
        let summary = match result {
            Ok(summary) => summary?,
            Err(e) if e.is_cancelled() => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        app.state::<Arc<HistoryManager>>()
            .set_summary(entry_id, &summary)
            .map(Some)
    }

    /// Stops the entry's summary. Dropping the request also stops the model.
    pub fn cancel(&self, entry_id: i64) {
        if let Some(task) = self.lock().get(&entry_id) {
            task.abort();
        }
    }
}

async fn summarize(
    settings: &AppSettings,
    transcript: &str,
    instructions: &Instructions,
) -> Result<String> {
    let model = Model::from_settings(settings).await?;
    let mut parts = split(transcript, model.part_chars());
    info!(
        "Summarizing {} characters in {} part(s)",
        transcript.len(),
        parts.len()
    );
    // The same for every request, or Ollama loads the model again in between.
    let context = context_tokens(
        transcript.chars().count().min(model.part_chars())
            + instructions.summarize.len().max(instructions.merge.len()),
    );
    let mut prompt = &instructions.summarize;
    // Each round shortens the text a lot; the limit is for a model that
    // doesn't.
    for _ in 0..4 {
        let mut summaries = Vec::with_capacity(parts.len());
        for part in &parts {
            summaries.push(model.ask(prompt, part, context).await?);
        }
        if summaries.len() == 1 {
            return Ok(summaries.remove(0));
        }
        parts = split(&summaries.join("\n\n---\n\n"), model.part_chars());
        prompt = &instructions.merge;
    }
    Err(anyhow!("The model's summaries are too long to join"))
}

/// Cuts `text` between paragraphs into parts of at most `max` characters. Only
/// a paragraph that is longer by itself is cut inside.
fn split(text: &str, max: usize) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut len = 0;
    for paragraph in text.split("\n\n") {
        let chars: Vec<char> = paragraph.chars().collect();
        for piece in chars.chunks(max) {
            if len > 0 && len + 2 + piece.len() > max {
                parts.push(String::new());
                len = 0;
            }
            let part = parts.last_mut().expect("starts with one part");
            if len > 0 {
                part.push_str("\n\n");
                len += 2;
            }
            part.extend(piece);
            len += piece.len();
        }
    }
    parts
}

struct Model {
    provider: PostProcessProvider,
    api_key: String,
    name: String,
    /// Ollama's own address, if that is what answers.
    ollama: Option<String>,
}

impl Model {
    async fn from_settings(settings: &AppSettings) -> Result<Self> {
        let provider = settings
            .active_post_process_provider()
            .filter(|p| p.id != APPLE_INTELLIGENCE_PROVIDER_ID)
            .cloned()
            .ok_or_else(|| anyhow!(NO_MODEL))?;
        let name = settings
            .post_process_models
            .get(&provider.id)
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
            .ok_or_else(|| anyhow!(NO_MODEL))?;
        let api_key = settings
            .post_process_api_keys
            .get(&provider.id)
            .cloned()
            .unwrap_or_default();
        let ollama =
            if provider.id == "custom" && provider.api_format == PostProcessApiFormat::OpenAi {
                llm_client::ollama_root(&provider, &api_key).await
            } else {
                None
            };
        Ok(Self {
            provider,
            api_key,
            name,
            ollama,
        })
    }

    fn part_chars(&self) -> usize {
        if self.ollama.is_some() || llm_client::is_loopback(&self.provider.base_url) {
            LOCAL_PART_CHARS
        } else {
            CLOUD_PART_CHARS
        }
    }

    /// `context` is the context length in tokens, where it can be set.
    async fn ask(&self, instructions: &str, text: &str, context: usize) -> Result<String> {
        let prompt = format!("{instructions}\n\n<transcript>\n{text}\n</transcript>");
        let answer = match &self.ollama {
            // Through its OpenAI endpoint, Ollama silently drops the start of
            // whatever exceeds its small default context.
            Some(root) => {
                llm_client::send_ollama_chat(
                    &self.provider,
                    &self.api_key,
                    root,
                    &self.name,
                    prompt,
                    context,
                )
                .await
            }
            None => {
                let disable_reasoning =
                    matches!(self.provider.id.as_str(), "custom" | "openrouter");
                llm_client::send_chat_completion(
                    &self.provider,
                    self.api_key.clone(),
                    &self.name,
                    prompt,
                    disable_reasoning,
                )
                .await
                .map(Option::unwrap_or_default)
            }
        }
        .map_err(|e| anyhow!(e))?;
        let answer = strip_invisible_chars(strip_code_fence(strip_think_block(&answer)));
        if answer.trim().is_empty() {
            return Err(anyhow!("The model returned no text"));
        }
        Ok(answer.trim().to_string())
    }
}

/// The context a prompt of `chars` needs, in steps so that similar
/// transcripts share one.
fn context_tokens(chars: usize) -> usize {
    (chars / CHARS_PER_TOKEN + ANSWER_TOKENS).next_multiple_of(4_096)
}

/// Some models wrap Markdown in a code block.
fn strip_code_fence(text: &str) -> &str {
    let text = text.trim();
    text.strip_prefix("```markdown")
        .or_else(|| text.strip_prefix("```md"))
        .or_else(|| text.strip_prefix("```"))
        .and_then(|rest| rest.strip_suffix("```"))
        .unwrap_or(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_transcript_stays_whole() {
        assert_eq!(split("a\n\nb", 10), ["a\n\nb"]);
    }

    #[test]
    fn a_long_transcript_is_cut_between_turns() {
        assert_eq!(
            split("aaaa\n\nbbbb\n\ncccc", 10),
            ["aaaa\n\nbbbb".to_string(), "cccc".to_string()]
        );
    }

    #[test]
    fn a_turn_longer_than_a_part_is_cut_inside() {
        assert_eq!(split("a\n\nööööö", 3), ["a", "ööö", "öö"]);
    }

    #[test]
    fn the_context_holds_the_prompt_and_the_answer() {
        for chars in [0, 100, LOCAL_PART_CHARS] {
            assert!(context_tokens(chars) >= chars / CHARS_PER_TOKEN + ANSWER_TOKENS);
        }
        assert_eq!(context_tokens(LOCAL_PART_CHARS), 20_480);
    }

    #[test]
    fn a_wrapping_code_block_is_removed() {
        assert_eq!(strip_code_fence("```markdown\n### A\n```").trim(), "### A");
        assert_eq!(strip_code_fence("### A\n```x```"), "### A\n```x```");
    }
}
