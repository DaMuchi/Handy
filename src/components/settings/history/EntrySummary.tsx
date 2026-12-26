import React, { useState } from "react";
import { Check, Copy } from "lucide-react";
import { useTranslation } from "react-i18next";
import { notify } from "@/stores/noticeStore";
import { copyToClipboard } from "./clipboard";

// Headings and bold are what the models write; the rest reads well as is.
const renderLine = (line: string) => {
  const heading = line.match(/^#{1,6}\s+(.*)$/);
  if (heading) {
    return (
      <span className="font-medium">{heading[1].replace(/\*\*/g, "")}</span>
    );
  }
  return line
    .replace(/^(\s*)[*-]\s+/, "$1• ")
    .split(/\*\*(.+?)\*\*/)
    .map((part, index) =>
      index % 2 ? (
        <span key={index} className="font-medium">
          {part}
        </span>
      ) : (
        part
      ),
    );
};

/** An entry's summary, above its transcript. */
export const EntrySummary: React.FC<{ summary: string }> = ({ summary }) => {
  const { t } = useTranslation();
  const [copied, setCopied] = useState(false);

  const copy = async () => {
    if (!(await copyToClipboard(summary))) {
      notify({ title: t("settings.history.copyError") });
      return;
    }
    setCopied(true);
    setTimeout(() => setCopied(false), 2000);
  };

  return (
    <details open className="border border-line rounded-lg px-3 py-2 text-sm">
      <summary className="font-medium cursor-pointer">
        {t("settings.history.summary")}
      </summary>
      <div className="pt-2 whitespace-pre-wrap break-words select-text cursor-text">
        {summary.split("\n").map((line, index) => (
          <React.Fragment key={index}>
            {index > 0 && "\n"}
            {renderLine(line)}
          </React.Fragment>
        ))}
      </div>
      <div className="pt-2 flex items-center justify-between gap-3">
        <span className="text-xs text-ink-3">
          {t("settings.history.summaryHint")}
        </span>
        <button
          type="button"
          onClick={copy}
          title={t("settings.history.copySummary")}
          className="p-1.5 rounded-md text-ink-3 hover:text-logo-primary cursor-pointer"
        >
          {copied ? (
            <Check width={16} height={16} />
          ) : (
            <Copy width={16} height={16} />
          )}
        </button>
      </div>
    </details>
  );
};
