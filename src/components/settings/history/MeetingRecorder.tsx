import React, { useEffect, useState } from "react";
import { Circle, Square, Users } from "lucide-react";
import { useTranslation } from "react-i18next";
import { commands, events, type MeetingStatus } from "@/bindings";
import { notify } from "@/stores/noticeStore";
import { Button } from "../../ui/Button";
import { formatTime, noteDate } from "./speakerNote";

const sourcesKey = ({ microphone, computer_audio }: MeetingStatus) => {
  if (microphone && computer_audio) return "meetingBothSources";
  if (microphone) return "meetingMicrophoneOnly";
  return computer_audio ? "meetingComputerOnly" : "meetingNoSource";
};

interface MeetingRecorderProps {
  onTranscribeFile: () => void;
}

/** Records a meeting, or takes one that is already recorded. */
export const MeetingRecorder: React.FC<MeetingRecorderProps> = ({
  onTranscribeFile,
}) => {
  const { t } = useTranslation();
  const [meeting, setMeeting] = useState<MeetingStatus | null>(null);
  const [busy, setBusy] = useState(false);
  const [now, setNow] = useState(Date.now);

  // The recording goes on while this view, or the window, is closed.
  useEffect(() => {
    let changed = false;
    const unlisten = events.meetingChanged.listen((event) => {
      changed = true;
      setMeeting(event.payload.status);
    });
    commands.getMeeting().then((status) => {
      if (!changed) setMeeting(status);
    });
    return () => {
      unlisten.then((fn) => fn());
    };
  }, []);

  const recording = meeting !== null;
  useEffect(() => {
    if (!recording) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [recording]);

  const run = async (action: () => Promise<void>, failed: string) => {
    setBusy(true);
    try {
      await action();
    } catch (error) {
      console.error("Meeting recording failed:", error);
      notify({ title: t(failed), detail: String(error) });
    } finally {
      setBusy(false);
    }
  };

  const start = async () => {
    const result = await commands.startMeeting();
    if (result.status !== "ok") throw result.error;
  };

  const stop = async (startedAt: number) => {
    const name = t("settings.history.noteTitle", {
      name: noteDate(new Date(startedAt)),
    });
    const result = await commands.stopMeeting(`${name}.wav`);
    if (result.status !== "ok") throw result.error;
  };

  return (
    <div className="space-y-2">
      <h2 className="px-4 text-xs font-medium text-ink-3 uppercase tracking-wide">
        {t("settings.history.meeting")}
      </h2>
      <div className="bg-background border border-line rounded-lg px-4 py-3 flex items-center justify-between gap-4">
        {meeting ? (
          <>
            <div className="min-w-0">
              <p className="text-sm font-medium flex items-center gap-2">
                <Circle className="w-3 h-3 shrink-0 fill-red-500 text-red-500 animate-pulse" />
                {t("settings.history.meetingRecording")}
                <span className="tabular-nums">
                  {formatTime(Math.max(0, now - meeting.started_at))}
                </span>
              </p>
              <p className="text-xs text-ink-3">
                {t(`settings.history.${sourcesKey(meeting)}`)}
              </p>
            </div>
            <Button
              size="sm"
              disabled={busy}
              className="flex items-center gap-2 shrink-0"
              onClick={() =>
                run(
                  () => stop(meeting.started_at),
                  "settings.history.meetingStopFailed",
                )
              }
            >
              <Square className="w-4 h-4" />
              <span>{t("settings.history.stopMeeting")}</span>
            </Button>
          </>
        ) : (
          <>
            <Button
              size="sm"
              disabled={busy}
              className="flex items-center gap-2"
              onClick={() => run(start, "settings.history.meetingStartFailed")}
            >
              <Circle className="w-4 h-4" />
              <span>{t("settings.history.recordMeeting")}</span>
            </Button>
            <Button
              size="sm"
              variant="secondary"
              className="flex items-center gap-2"
              onClick={onTranscribeFile}
            >
              <Users className="w-4 h-4" />
              <span>{t("settings.history.transcribeMeeting")}</span>
            </Button>
          </>
        )}
      </div>
    </div>
  );
};
