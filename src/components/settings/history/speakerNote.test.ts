import assert from "node:assert/strict";
import {
  formatTime,
  longestTurns,
  noteFileName,
  speakerName,
  toNote,
} from "./speakerNote";

const defaultName = (number: number) => `Speaker ${number}`;
const turn = (
  speaker: number,
  start_ms: number,
  end_ms: number,
  text = "",
) => ({
  speaker,
  start_ms,
  end_ms,
  text,
});

assert.equal(formatTime(0), "00:00:00");
assert.equal(formatTime(3_683_999), "01:01:23");

assert.equal(speakerName(["", " Anna "], 1, defaultName), "Speaker 1");
assert.equal(speakerName(["", " Anna "], 2, defaultName), "Anna");
assert.equal(speakerName([], 3, defaultName), "Speaker 3");

const turns = [turn(2, 0, 5), turn(1, 5, 6), turn(1, 6, 9), turn(2, 9, 10)];
assert.deepEqual(longestTurns(turns), [turns[2], turns[0]]);

assert.equal(
  toNote(
    {
      turns: [turn(1, 0, 2_000, "Hallo."), turn(2, 61_000, 62_000, "Ja.")],
      names: ['Anna "A."'],
    },
    {
      title: "Sitzung",
      type: "besprechung",
      date: new Date(2026, 0, 5, 23, 30),
      source: "a: b.m4a",
      defaultName,
    },
  ),
  `---
type: "besprechung"
created: 2026-01-05
source: "a: b.m4a"
speakers:
  - "Anna \\"A.\\""
  - "Speaker 2"
---

# Sitzung

**Anna "A."** \`00:00:00\`
Hallo.

**Speaker 2** \`00:01:01\`
Ja.
`,
);

assert.ok(
  toNote(
    { turns: [turn(1, 0, 1, "Hallo.")], names: [] },
    {
      title: "Sitzung",
      type: "besprechung",
      date: new Date(2026, 0, 5),
      source: "a.m4a",
      summary: {
        heading: "Zusammenfassung",
        text: "### Entscheide\n- Keine",
        transcriptHeading: "Transkript",
      },
      defaultName,
    },
  ).endsWith(`# Sitzung

## Zusammenfassung

### Entscheide
- Keine

## Transkript

**Speaker 1** \`00:00:00\`
Hallo.
`),
);

assert.equal(noteFileName('Sitzung #1: "Q4/Q1".'), "Sitzung 1 Q4 Q1.md");
assert.equal(noteFileName("???"), "note.md");

console.log("speakerNote: all assertions passed");
