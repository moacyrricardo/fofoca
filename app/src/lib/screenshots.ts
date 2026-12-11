// Meeting screenshots (spec 027): the pure parts of the review, the inline rows, the replay panel
// and the player's ticks. No imports besides types, so `npm test` can run this under plain Node.

import type { ShotChoice, ShotItem, ShotSettings, ShotSource, ShotView } from "./types";

type Placed = Pick<ShotItem, "at_s" | "place">;

function mmss(s: number): string {
  const t = Math.max(0, Math.floor(s));
  const h = Math.floor(t / 3600), m = Math.floor((t % 3600) / 60), sec = t % 60;
  const pad = (n: number) => String(n).padStart(2, "0");
  return h ? `${h}:${pad(m)}:${pad(sec)}` : `${pad(m)}:${pad(sec)}`;
}

/** `09:45`, or "just before" / "just after" for the margins. */
export function label(i: Placed): string {
  return i.place === "before" ? "just before" : i.place === "after" ? "just after" : mmss(i.at_s);
}

/** Left out by the user's choice (or "Not part of this call"). Suggestions never hide anything (A2). */
export const isOut = (i: Pick<ShotItem, "choice">): boolean => i.choice === "leave_out";

/** What the transcript, the panel and the ticks show: everything not left out (A7). */
export function kept<T extends Pick<ShotItem, "choice">>(items: T[]): T[] {
  return items.filter((i) => !isOut(i));
}

export interface Inline<T> {
  /** "just before" rows, above the first line. */
  before: T[];
  /** Rows to draw before line `i` (same length as the lines). */
  at: T[][];
  /** After the last line: pictures past it, then "just after". */
  after: T[];
}

/** Where each kept picture's inline row goes (D9): before the first line at or after its time. */
export function placeInline<T extends ShotItem>(starts: number[], items: T[]): Inline<T> {
  const shown = kept(items);
  const before = shown.filter((i) => i.place === "before");
  const during = shown.filter((i) => i.place === "during").sort((a, b) => a.at_s - b.at_s);
  const at: T[][] = starts.map(() => []);
  const rest: T[] = [];
  for (const s of during) {
    const line = starts.findIndex((t) => t >= s.at_s);
    if (line >= 0) at[line].push(s);
    else rest.push(s);
  }
  return { before, at, after: [...rest, ...shown.filter((i) => i.place === "after")] };
}

/** Kept pictures in timeline order ("just before" first, "just after" last). */
function timeline<T extends ShotItem>(items: T[]): T[] {
  const rank = { before: 0, during: 1, after: 2 } as const;
  return kept(items).slice().sort((a, b) => rank[a.place] - rank[b.place] || a.at_s - b.at_s);
}

export interface Current<T> {
  /** The most recent kept picture at time `t`, or null before the first. */
  current: T | null;
  next: T | null;
  /** 1-based position of `current` among the kept ones (0 when none). */
  index: number;
  total: number;
  /** For the progress dots: "cur", "seen" (already passed) or "" per kept picture. */
  dots: ("cur" | "seen" | "")[];
}

/** The replay panel's picture at playback time `t` (A5). */
export function currentAt<T extends ShotItem>(items: T[], t: number): Current<T> {
  const list = timeline(items);
  let idx = -1;
  list.forEach((s, i) => { if (s.at_s <= t) idx = i; });
  const current = idx >= 0 ? list[idx] : null;
  return {
    current,
    next: list[idx + 1] ?? null,
    index: idx + 1,
    total: list.length,
    dots: list.map((_, i) => (i === idx ? "cur" : i < idx ? "seen" : "")),
  };
}

/** The player's peach ticks: each kept picture's time as a percentage of the bar. */
export function ticks(items: ShotItem[], duration: number): number[] {
  if (!(duration > 0)) return [];
  return timeline(items).map((s) => Math.min(100, Math.max(0, (s.at_s / duration) * 100)));
}

/** A picture's effective choice: the user's, else the suggestion (when shown), else keep. */
export function effective(i: Pick<ShotItem, "choice" | "suggestion">, hasSuggestions: boolean): ShotChoice {
  if (i.choice) return i.choice;
  if (hasSuggestions && i.suggestion) return i.suggestion.keep ? "keep" : "leave_out";
  return "keep";
}

export interface ReviewSummary { keep: number; out: number; open: number; text: string }

/** The review bar's line: "4 keep · 2 leave out · 3 not chosen yet". */
export function reviewSummary(items: ShotItem[], hasSuggestions: boolean): ReviewSummary {
  const keep = items.filter((i) => effective(i, hasSuggestions) === "keep").length;
  const open = items.filter((i) => !i.choice).length;
  const out = items.length - keep;
  const tail = open ? ` · ${open} not chosen yet${hasSuggestions ? ", following the suggestion" : ""}` : "";
  return { keep, out, open, text: `${keep} keep · ${out} leave out${tail}` };
}

/** What Done does (A2): untouched pictures take the suggestion, or keep without one. */
export function effectiveAfterDone<T extends ShotItem>(items: T[], hasSuggestions = true): T[] {
  return items.map((i) => ({ ...i, choice: effective(i, hasSuggestions) }));
}

/** Clicking a review button: the chosen one again clears the choice (A3). */
export function toggleChoice(current: ShotChoice | null, clicked: ShotChoice): ShotChoice | null {
  return current === clicked ? null : clicked;
}

/** The viewer's time-source line (D1). */
export function sourceText(s: ShotSource): string {
  switch (s) {
    case "name": return "Matched by the time in its file name.";
    case "png": return "Matched by the creation time stored in the picture.";
    case "created": return "Matched by the date the file was created.";
    case "modified": return "Matched by the date the file was last changed.";
  }
}

/** "Show in transcript": the first line at or after `t` (the last line past the end; -1 without lines). */
export function lineAtOrAfter(starts: number[], t: number): number {
  const i = starts.findIndex((s) => s >= t);
  return i >= 0 ? i : starts.length - 1;
}

/** The review banner (A1); `null` when nothing waits for a review. */
export function bannerText(view: Pick<ShotView, "pending" | "reviewed">): string | null {
  const n = view.pending;
  if (n <= 0) return null;
  const what = `${n} ${view.reviewed ? "new " : ""}screenshot${n === 1 ? "" : "s"}`;
  return `${what} matched this call.`;
}

/** The tab shows when something is listed, or when matching is on for this meeting (D10). */
export function tabVisible(view: Pick<ShotView, "items" | "enabled"> | null, imported: boolean): boolean {
  return !!view && (view.items.length > 0 || (view.enabled && !imported));
}

/** The pictures the viewer steps through: all of them while reviewing, else the kept ones. */
export function viewerList<T extends ShotItem>(items: T[], reviewing: boolean): T[] {
  return reviewing ? items : kept(items);
}

/** Settings' status line under the folder (D10). `when` formats the newest picture's time. */
export function folderStatus(s: ShotSettings, when: (iso: string) => string): { text: string; bad: boolean } {
  if (!s.enabled) return { text: "Off — meetings don't look for screenshots. Ones already matched stay listed with their meeting.", bad: false };
  if (!s.exists) return { text: "Folder not found — no screenshots will be matched until it exists or you choose another.", bad: true };
  const count = `${s.count} picture${s.count === 1 ? "" : "s"} in this folder`;
  return { text: `${count}${s.newest ? ` · newest ${when(s.newest)}` : ""}. Changing it applies to meetings opened from now on.`, bad: false };
}
