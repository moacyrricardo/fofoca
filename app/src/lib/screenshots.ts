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

/** What the transcript, the panel and the ticks show: everything not left out (A7), except a
 *  replaced file that wasn't chosen again and a row never fingerprinted (`sha256` empty), D16. */
export function kept<T extends Pick<ShotItem, "choice"> & { replaced?: boolean; sha256?: string }>(items: T[]): T[] {
  return items.filter((i) => !isOut(i) && !i.replaced && i.sha256 !== "");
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

// ── The review draft (D7 A2) ─────────────────────────────────────────────────────────────
// Keep, Leave out and Keep all change a draft held by the meeting page; nothing is written and
// nothing is hidden until Done, which sends the whole draft in one write (D14). Entries are by
// stable item id, each tied to the bytes it was made on (the item's sha256 then, D7); a choice may
// be `null` (the saved choice cleared).

export interface DraftEntry { choice: ShotChoice | null; sha256: string }
export type Draft = Readonly<Record<number, DraftEntry>>;

/** The choice the review shows for a picture: the draft's, else the saved one. */
export function draftChoice(i: Pick<ShotItem, "id" | "choice">, draft: Draft): ShotChoice | null {
  return i.id in draft ? draft[i.id].choice : i.choice;
}

/** The items as the review shows them (the draft applied), for the grid and the viewer. */
export function withDraft<T extends ShotItem>(items: T[], draft: Draft): T[] {
  return items.map((i) => (i.id in draft ? { ...i, choice: draft[i.id].choice } : i));
}

/** One picture's draft choice, made on the bytes it's listed with now. */
export function draftSet(draft: Draft, item: Pick<ShotItem, "id" | "sha256">, choice: ShotChoice | null): Draft {
  return { ...draft, [item.id]: { choice, sha256: item.sha256 } };
}

/** Clicking Keep / Leave out in the review: the chosen one again clears it (A3). */
export function draftChoose(draft: Draft, item: Pick<ShotItem, "id" | "choice" | "sha256">, clicked: ShotChoice): Draft {
  return draftSet(draft, item, toggleChoice(draftChoice(item, draft), clicked));
}

/** Keep all: every picture Keep, in the draft. */
export function draftKeepAll(items: Pick<ShotItem, "id" | "sha256">[]): Draft {
  return Object.fromEntries(items.map((i) => [i.id, { choice: "keep" as ShotChoice, sha256: i.sha256 }]));
}

/** After the list was reloaded (a re-scan, a stale Done): keep the edits for pictures still listed
 *  **with the same bytes**; drop those for pictures that left or whose file changed (D7), and say
 *  how many were dropped. */
export function draftAfterReload(draft: Draft, items: Pick<ShotItem, "id" | "sha256">[]): { draft: Draft; dropped: number } {
  const listed = new Map(items.map((i) => [i.id, i.sha256]));
  const keep = Object.entries(draft).filter(([id, e]) => listed.get(Number(id)) === e.sha256);
  return { draft: Object.fromEntries(keep), dropped: Object.keys(draft).length - keep.length };
}

/** The notice after a reload dropped draft edits (D7), or `null` when none were dropped. */
export function reloadNotice(dropped: number): string | null {
  if (dropped <= 0) return null;
  const were = dropped === 1 ? "was" : "were";
  return `The list changed. ${dropped} of your choices ${were} for pictures that changed or left and ${were} cleared — check them and press Done again.`;
}

/** What Done sends: only the pictures the draft changed, each with the bytes it was made on. */
export function draftEntries(draft: Draft): { item: number; sha256: string; choice: ShotChoice | null }[] {
  return Object.entries(draft).map(([id, e]) => ({ item: Number(id), sha256: e.sha256, choice: e.choice }));
}

/** Entries that differ from what's saved: "not applied yet". */
export const draftPending = (items: Pick<ShotItem, "id" | "choice">[], draft: Draft): number =>
  items.filter((i) => i.id in draft && draft[i.id].choice !== i.choice).length;

export interface ReviewSummary { keep: number; out: number; open: number; text: string }

/** The review bar's line, from the draft: "4 keep · 2 leave out · 3 not chosen yet". */
export function reviewSummary(items: ShotItem[], draft: Draft, hasSuggestions: boolean): ReviewSummary {
  const shown = withDraft(items, draft);
  const keep = shown.filter((i) => effective(i, hasSuggestions) === "keep").length;
  const open = shown.filter((i) => !i.choice).length;
  const out = shown.length - keep;
  const tail = open ? ` · ${open} not chosen yet${hasSuggestions ? ", following the suggestion" : ""}` : "";
  return { keep, out, open, text: `${keep} keep · ${out} leave out${tail}` };
}

/** What Done does (A2): the draft applied, then untouched pictures take the suggestion, or keep. */
export function effectiveAfterDone<T extends ShotItem>(items: T[], draft: Draft = {}, hasSuggestions = true): T[] {
  return withDraft(items, draft).map((i) => ({ ...i, choice: effective(i, hasSuggestions) }));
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
