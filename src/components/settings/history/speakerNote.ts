import type { SpeakerTranscript, SpeakerTurn } from "@/bindings";

/** `83000` → `00:01:23`. */
export const formatTime = (ms: number): string => {
  const seconds = Math.floor(ms / 1000);
  return [seconds / 3600, (seconds / 60) % 60, seconds % 60]
    .map((part) => String(Math.floor(part)).padStart(2, "0"))
    .join(":");
};

/** What to call a speaker: the user's name for them, or `Speaker 1`. */
export const speakerName = (
  names: string[],
  speaker: number,
  defaultName: (number: number) => string,
): string => names[speaker - 1]?.trim() || defaultName(speaker);

/** Each speaker's longest turn, speaker 1 first. */
export const longestTurns = (turns: SpeakerTurn[]): SpeakerTurn[] => {
  const longest = new Map<number, SpeakerTurn>();
  for (const turn of turns) {
    const best = longest.get(turn.speaker);
    if (!best || turn.end_ms - turn.start_ms > best.end_ms - best.start_ms) {
      longest.set(turn.speaker, turn);
    }
  }
  return [...longest.values()].sort((a, b) => a.speaker - b.speaker);
};

/** The turns as Markdown: name and time, then what was said. */
export const turnsToMarkdown = (
  { turns, names }: SpeakerTranscript,
  defaultName: (number: number) => string,
): string =>
  turns
    .map(
      (turn) =>
        `**${speakerName(names ?? [], turn.speaker, defaultName)}** \`${formatTime(turn.start_ms)}\`\n${turn.text}`,
    )
    .join("\n\n");

/** A whole note, with its properties where Obsidian reads them. */
export const toNote = (
  transcript: SpeakerTranscript,
  options: {
    title: string;
    type: string;
    date: Date;
    source: string;
    /** Goes above the transcript, each under its heading. */
    summary?: { heading: string; text: string; transcriptHeading: string };
    defaultName: (number: number) => string;
  },
): string => {
  const { title, type, date, source, summary, defaultName } = options;
  const day = [date.getFullYear(), date.getMonth() + 1, date.getDate()]
    .map((part) => String(part).padStart(2, "0"))
    .join("-");
  const speakers = longestTurns(transcript.turns).map(({ speaker }) =>
    speakerName(transcript.names ?? [], speaker, defaultName),
  );
  // A JSON string is a valid YAML string, whatever it contains.
  return [
    "---",
    `type: ${JSON.stringify(type)}`,
    `created: ${day}`,
    `source: ${JSON.stringify(source)}`,
    "speakers:",
    ...[...new Set(speakers)].map((name) => `  - ${JSON.stringify(name)}`),
    "---",
    "",
    `# ${title}`,
    "",
    ...(summary
      ? [
          `## ${summary.heading}`,
          "",
          summary.text,
          "",
          `## ${summary.transcriptHeading}`,
          "",
        ]
      : []),
    turnsToMarkdown(transcript, defaultName),
    "",
  ].join("\n");
};

/** `title` as a file name Windows and Obsidian accept. */
export const noteFileName = (title: string): string => {
  const name = title
    .replace(/[\\/:*?"<>|#^[\]]/g, " ")
    .replace(/\s+/g, " ")
    .trim()
    .slice(0, 120)
    .replace(/[ .]+$/, "");
  return `${name || "note"}.md`;
};

/** A date and time that can be part of a file name, "2026-12-24 9.05". */
export const noteDate = (date: Date) =>
  `${date.toLocaleDateString("sv")} ${date.getHours()}.${String(date.getMinutes()).padStart(2, "0")}`;
