import React, { useState } from "react";
import { useTranslation } from "react-i18next";
import {
  commands,
  type HistoryEntry,
  type SpeakerTranscript,
} from "@/bindings";
import { notify } from "@/stores/noticeStore";
import { Button } from "../../ui/Button";
import { Dialog } from "../../ui/Dialog";
import { Input } from "../../ui/Input";
import {
  formatTime,
  longestTurns,
  noteDate,
  noteFileName,
  toNote,
} from "./speakerNote";

interface SpeakerNoteDialogProps {
  entry: HistoryEntry;
  transcript: SpeakerTranscript;
  onClose: () => void;
}

/** Names an entry's speakers and saves it as a Markdown note. */
export const SpeakerNoteDialog: React.FC<SpeakerNoteDialogProps> = ({
  entry,
  transcript,
  onClose,
}) => {
  const { t } = useTranslation();
  const [names, setNames] = useState<string[]>(transcript.names ?? []);
  const [busy, setBusy] = useState(false);
  const speakers = longestTurns(transcript.turns);
  const defaultName = (number: number) =>
    t("settings.history.speakerName", { number });

  const rename = (speaker: number, name: string) =>
    setNames((prev) =>
      Array.from({ length: Math.max(prev.length, speaker) }, (_, i) =>
        i === speaker - 1 ? name : (prev[i] ?? ""),
      ),
    );

  // Resolves to whether the dialog is done.
  const saveNames = async () => {
    const result = await commands.setHistoryEntrySpeakerNames(entry.id, names);
    if (result.status !== "ok") throw new Error(result.error);
    return true;
  };

  const saveMarkdown = async () => {
    await saveNames();
    const date = new Date(entry.timestamp * 1000);
    const source = entry.source_name ?? entry.file_name;
    const title = entry.source_name
      ? entry.source_name.replace(/\.[^.]+$/, "")
      : t("settings.history.noteTitle", {
          name: noteDate(date),
        });
    const result = await commands.exportHistoryNote(
      noteFileName(title),
      toNote(
        { ...transcript, names },
        {
          title,
          type: t("settings.history.noteType"),
          date,
          source,
          summary: entry.summary
            ? {
                heading: t("settings.history.summary"),
                text: entry.summary,
                transcriptHeading: t("settings.history.transcript"),
              }
            : undefined,
          defaultName,
        },
      ),
    );
    if (result.status !== "ok") throw new Error(result.error);
    return result.data;
  };

  const run = async (action: () => Promise<boolean>) => {
    setBusy(true);
    try {
      if (await action()) onClose();
    } catch (error) {
      console.error("Failed to save the note:", error);
      notify({ title: t("settings.history.noteFailed") });
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog
      open
      title={t("settings.history.speakersTitle")}
      description={t("settings.history.speakersDescription")}
      closeLabel={t("common.close")}
      onOpenChange={onClose}
      footer={
        <>
          <Button
            variant="secondary"
            disabled={busy}
            onClick={() => run(saveNames)}
          >
            {t("settings.history.saveNames")}
          </Button>
          <Button disabled={busy} onClick={() => run(saveMarkdown)}>
            {t("settings.history.saveMarkdown")}
          </Button>
        </>
      }
    >
      <div className="flex flex-col gap-4">
        {speakers.map((turn) => (
          <label key={turn.speaker} className="flex flex-col gap-1">
            <Input
              value={names[turn.speaker - 1] ?? ""}
              placeholder={defaultName(turn.speaker)}
              onChange={(event) => rename(turn.speaker, event.target.value)}
            />
            <span className="text-xs text-ink-3 line-clamp-2">
              {formatTime(turn.start_ms)} {turn.text}
            </span>
          </label>
        ))}
      </div>
    </Dialog>
  );
};
