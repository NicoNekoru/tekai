/** Everything the single status bar item has to say, without VS Code types. */
export interface StatusState {
  live: boolean;
  /** Set only while something the user is waiting for is running. */
  busy?: "live" | "build" | "check" | "preview";
  /** The PDF on screen is older than the source because this went wrong. */
  failure?: { summary: string; location?: string };
  lint: { errors: number; warnings: number };
  /** Duration of the last build that had something to do. */
  elapsedMs?: number;
}

export interface StatusView {
  text: string;
  /** Plain words for the tooltip's first line and for screen readers. */
  summary: string;
  tone: "normal" | "error";
}

export function formatDuration(ms: number): string {
  if (ms < 1) { return "<1 ms"; }
  if (ms < 100) { return `${Math.round(ms)} ms`; }
  return `${(ms / 1000).toFixed(ms < 9950 ? 1 : 0)} s`;
}

const plural = (count: number, noun: string) => `${count} ${noun}${count === 1 ? "" : "s"}`;

const BUSY = {
  live: ["Live", "Updating the PDF"],
  build: ["Building", "Building the PDF"],
  check: ["Checking", "Checking, then building the PDF"],
  preview: ["Preview", "Building a fast preview"],
} as const;

/**
 * One item answers one question: is the PDF beside me the document I wrote?
 * Lint counts stay in the tooltip. They never stop the PDF from updating, and
 * VS Code already shows them a few pixels away.
 */
export function describeStatus(state: StatusState): StatusView {
  const lint = [
    state.lint.errors ? plural(state.lint.errors, "lint error") : "",
    state.lint.warnings ? plural(state.lint.warnings, "lint warning") : "",
  ].filter(Boolean).join(", ");
  const view = (main: string, summary: string, tone: StatusView["tone"] = "normal"): StatusView => ({
    text: main,
    summary: lint ? `${summary} ${lint}.` : summary,
    tone,
  });
  if (state.busy) {
    const [label, summary] = BUSY[state.busy];
    return view(`$(sync~spin) ${label}`, `${summary}.`);
  }
  if (state.failure) {
    const where = state.failure.location ? ` ${state.failure.location}` : "";
    return view(`$(error) PDF not updated${where}`, `The PDF still shows the last good build. ${state.failure.summary}`, "error");
  }
  if (state.live) {
    const time = state.elapsedMs === undefined ? "" : ` ${formatDuration(state.elapsedMs)}`;
    return view(`$(circle-filled) Live${time}`, "Live is on. The PDF updates each time you save.");
  }
  return view("$(circle-outline) Tekai", "Live is off.");
}
