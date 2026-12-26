import { create } from "zustand";
import { commands, type HistoryEntry } from "@/bindings";
import i18n from "@/i18n";
import { notify } from "@/stores/noticeStore";
import { turnsToMarkdown } from "./speakerNote";

// What the backend answers when no post-processing model is set up.
const NO_MODEL = "no-model";

// Entries being summarized. Kept here, since a summary takes minutes and goes
// on while another view is open.
export const useSummariesStore = create<{ running: number[] }>()(() => ({
  running: [],
}));

/** Has the post-processing model summarize the entry. The result arrives as
 * an update of the entry. */
export const summarize = async (entry: HistoryEntry): Promise<void> => {
  const { id } = entry;
  if (useSummariesStore.getState().running.includes(id)) return;
  useSummariesStore.setState(({ running }) => ({ running: [...running, id] }));
  const transcript = entry.speakers
    ? turnsToMarkdown(entry.speakers, (number) =>
        i18n.t("settings.history.speakerName", { number }),
      )
    : entry.transcription_text;
  try {
    const result = await commands.summarizeHistoryEntry(
      id,
      transcript,
      i18n.t("settings.history.summaryPrompt"),
      i18n.t("settings.history.summaryMergePrompt"),
    );
    if (result.status !== "ok") throw result.error;
  } catch (error) {
    console.error("Failed to summarize:", error);
    let detail = String(error);
    if (detail === NO_MODEL) {
      detail = i18n.t("settings.history.summaryNoModel");
    } else if (detail.includes("(kind: connect")) {
      detail = i18n.t("settings.history.summaryNoServer");
    }
    notify({ title: i18n.t("settings.history.summaryFailed"), detail });
  } finally {
    useSummariesStore.setState(({ running }) => ({
      running: running.filter((other) => other !== id),
    }));
  }
};
