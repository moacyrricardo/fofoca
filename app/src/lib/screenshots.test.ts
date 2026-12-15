// Run with `npm test`.
import { test } from "node:test";
import assert from "node:assert/strict";
import { bannerText, currentAt, draftAfterReload, draftChoice, draftChoose, draftEntries, draftKeepAll, draftPending, draftSet, reloadNotice, effectiveAfterDone, folderStatus, kept, label, lineAtOrAfter, placeInline, reviewSummary, sourceText, tabVisible, ticks, toggleChoice, viewerList, withDraft } from "./screenshots";
import type { ShotItem, ShotSettings } from "./types";

// An invented 32-minute meeting: one picture just before, three during, one left out, one just after.
const shot = (n: number, at_s: number, place: ShotItem["place"] = "during", choice: ShotItem["choice"] = null): ShotItem =>
  ({ id: n, url: `shot/${n}`, sha256: `sha${n}`, taken_at: "2026-12-10T14:00:00-03:00", at_s, place, source: "name", choice, suggestion: null });
const items: ShotItem[] = [shot(0, 0, "before"), shot(1, 190), shot(2, 585, "during", "keep"), shot(3, 602), shot(4, 1290, "during", "leave_out"), shot(5, 1920, "after")];
const starts = [4, 22, 188, 214, 580, 600, 648, 1286, 1905];

test("labels: meeting time, or the margin", () => {
  assert.deepEqual(items.map(label), ["just before", "03:10", "09:45", "10:02", "21:30", "just after"]);
  assert.equal(label(shot(9, 4510)), "1:15:10");
});

test("inline rows go before the first line at or after their time; left-out ones never show", () => {
  const p = placeInline(starts, items);
  assert.deepEqual(p.before.map((s) => s.id), [0]);
  assert.deepEqual(p.at.map((row) => row.map((s) => s.id)), [[], [], [], [1], [], [2], [3], [], []]);
  assert.deepEqual(p.after.map((s) => s.id), [5], "21:30 is left out");
  // a picture past the last line goes below it, before "just after"
  const late = placeInline(starts, [...items, shot(6, 1910)]);
  assert.deepEqual(late.after.map((s) => s.id), [6, 5]);
  // a picture exactly at a line's start sits above that line
  assert.deepEqual(placeInline([10, 20], [shot(0, 20)]).at, [[], [shot(0, 20)]]);
  assert.deepEqual(placeInline([], items).after.map((s) => s.id), [1, 2, 3, 5], "no transcript: all at the end");
});

test("currentAt: the most recent kept picture at the playback time, the next one and the dots", () => {
  const at = (t: number) => { const c = currentAt(items, t); return [c.current?.id ?? null, c.next?.id ?? null, c.index, c.total, c.dots.join(",")]; };
  assert.deepEqual(at(0), [0, 1, 1, 5, "cur,,,,"]);
  assert.deepEqual(at(189), [0, 1, 1, 5, "cur,,,,"]);
  assert.deepEqual(at(592), [2, 3, 3, 5, "seen,seen,cur,,"]);
  assert.deepEqual(at(1500), [3, 5, 4, 5, "seen,seen,seen,cur,"], "the left-out 21:30 is skipped");
  assert.deepEqual(at(1920), [5, null, 5, 5, "seen,seen,seen,seen,cur"]);
  const none = currentAt(items.slice(1), 10);
  assert.deepEqual([none.current, none.next?.id, none.index, none.total], [null, 1, 0, 4]);
  assert.equal(currentAt([], 10).total, 0);
});

test("ticks: kept pictures as percentages of the bar", () => {
  assert.deepEqual(ticks(items, 1920).map((x) => Math.round(x * 10) / 10), [0, 9.9, 30.5, 31.4, 100]);
  assert.deepEqual(ticks(items, 0), []);
  assert.deepEqual(ticks([shot(0, 2500)], 1920), [100], "clamped to the bar");
});

test("review summary without suggestions: untouched pictures count as kept", () => {
  assert.deepEqual(reviewSummary(items, {}, false), { keep: 5, out: 1, open: 4, text: "5 keep · 1 leave out · 4 not chosen yet" });
  assert.deepEqual(reviewSummary(items.map((i) => ({ ...i, choice: "keep" as const })), {}, false).text, "6 keep · 0 leave out");
});

test("review summary with suggestions (phase 2): untouched pictures follow them; a choice wins", () => {
  const sugg = (keep: boolean) => ({ keep, reason: "invented", model: "m", at: "t" });
  const withSugg = items.map((i, k) => ({ ...i, suggestion: sugg(k % 2 === 1) }));
  // 0 before → out (suggested), 1 keep, 2 chosen keep (suggested out), 3 keep, 4 chosen out, 5 keep
  assert.deepEqual(reviewSummary(withSugg, {}, true), { keep: 4, out: 2, open: 4, text: "4 keep · 2 leave out · 4 not chosen yet, following the suggestion" });
  assert.deepEqual(reviewSummary(withSugg, {}, false).keep, 5, "suggestions off: ignored");
  assert.deepEqual(effectiveAfterDone(withSugg).map((i) => i.choice), ["leave_out", "keep", "keep", "keep", "leave_out", "keep"]);
  assert.deepEqual(effectiveAfterDone(items).map((i) => i.choice), ["keep", "keep", "keep", "keep", "leave_out", "keep"]);
});

test("choices toggle; the viewer steps through all while reviewing, kept ones after", () => {
  assert.equal(toggleChoice(null, "keep"), "keep");
  assert.equal(toggleChoice("keep", "keep"), null, "clicking the chosen button clears it");
  assert.equal(toggleChoice("keep", "leave_out"), "leave_out");
  assert.equal(viewerList(items, true).length, 6);
  assert.deepEqual(viewerList(items, false).map((s) => s.id), [0, 1, 2, 3, 5]);
  assert.equal(kept(items).length, 5);
});

test("show in transcript, banner, tab and source texts", () => {
  assert.equal(lineAtOrAfter(starts, 585), 5);
  assert.equal(lineAtOrAfter(starts, 0), 0);
  assert.equal(lineAtOrAfter(starts, 1920), 8, "past the end: the last line");
  assert.equal(lineAtOrAfter([], 5), -1);
  assert.equal(bannerText({ pending: 6, reviewed: false }), "6 screenshots matched this call.");
  assert.equal(bannerText({ pending: 1, reviewed: true }), "1 new screenshot matched this call.");
  assert.equal(bannerText({ pending: 0, reviewed: false }), null);
  assert.equal(tabVisible({ items: [], enabled: true }, false), true, "on: the tab says nothing matched");
  assert.equal(tabVisible({ items: [], enabled: true }, true), false, "imports are never matched");
  assert.equal(tabVisible({ items: [], enabled: false }, false), false, "off and nothing listed: hidden");
  assert.equal(tabVisible({ items: [items[1]], enabled: false }, false), true, "off but listed: shown");
  assert.equal(tabVisible(null, false), false);
  assert.equal(sourceText("name"), "Matched by the time in its file name.");
  assert.equal(sourceText("png"), "Matched by the creation time stored in the picture.");
});

test("settings status line", () => {
  const s: ShotSettings = { enabled: true, dir: "~/Pictures/Screenshots", default_dir: "~/Pictures/Screenshots", exists: true, count: 128, newest: "2026-12-10T14:42:00-03:00" };
  const when = () => "today, 2:42 PM";
  assert.deepEqual(folderStatus(s, when), { text: "128 pictures in this folder · newest today, 2:42 PM. Changing it applies to meetings opened from now on.", bad: false });
  assert.equal(folderStatus({ ...s, count: 1, newest: null }, when).text, "1 picture in this folder. Changing it applies to meetings opened from now on.");
  assert.equal(folderStatus({ ...s, exists: false }, when).bad, true);
  assert.match(folderStatus({ ...s, enabled: false, exists: false }, when).text, /^Off/);
});

test("the review is a draft: nothing hidden before Done, applied whole at Done (D7 A2)", () => {
  let draft = draftChoose({}, items[1], "leave_out");
  assert.equal(draftChoice(items[1], draft), "leave_out");
  // what the transcript, the panel and the ticks use is the saved list: still shown
  assert.deepEqual(kept(items).map((s) => s.id), [0, 1, 2, 3, 5]);
  assert.deepEqual(placeInline(starts, items).at.flat().map((s) => s.id), [1, 2, 3]);
  assert.equal(currentAt(items, 200).current?.id, 1);
  // the review grid shows the draft, and counts it as not applied yet
  assert.equal(withDraft(items, draft)[1].choice, "leave_out");
  assert.equal(draftPending(items, draft), 1);
  assert.deepEqual(reviewSummary(items, draft, false).out, 2);
  // clicking the chosen button again clears it; Keep all replaces the draft
  draft = draftChoose(draft, items[1], "leave_out");
  assert.equal(draftChoice(items[1], draft), null);
  draft = draftKeepAll(items);
  assert.deepEqual(effectiveAfterDone(items, draft, false).map((s) => s.choice), ["keep", "keep", "keep", "keep", "keep", "keep"]);
  // Done sends only the draft's entries, by stable id, with the bytes each was made on
  assert.deepEqual(draftEntries({ 3: { choice: "leave_out", sha256: "sha3" }, 5: { choice: null, sha256: "sha5" } }),
    [{ item: 3, sha256: "sha3", choice: "leave_out" }, { item: 5, sha256: "sha5", choice: null }]);
  // after a reload (stale Done, a re-scan): entries for pictures still listed survive
  const r = draftAfterReload({ 1: { choice: "leave_out", sha256: "sha1" }, 4: { choice: "keep", sha256: "sha4" }, 99: { choice: "keep", sha256: "x" } }, items);
  assert.deepEqual(r, { draft: { 1: { choice: "leave_out", sha256: "sha1" }, 4: { choice: "keep", sha256: "sha4" } }, dropped: 1 });
});

test("a draft edit is tied to the bytes it was made on: a reload clears it for a replaced picture (D7)", () => {
  // Keep on picture 1 and Leave out on picture 3, made on the bytes listed then
  let draft = draftSet(draftChoose({}, items[1], "keep"), items[3], "leave_out");
  assert.equal(draft[1].sha256, "sha1");
  // a re-scan found other bytes in picture 1 (same id), picture 3 untouched
  const reloaded = items.map((s) => (s.id === 1 ? { ...s, sha256: "sha1-new", replaced: true } : s));
  const r = draftAfterReload(draft, reloaded);
  assert.deepEqual(Object.keys(r.draft), ["3"], "the sibling's edit stays");
  assert.equal(r.dropped, 1);
  assert.equal(draftChoice(reloaded[1], r.draft), null, "the replaced picture shows no choice");
  assert.match(reloadNotice(r.dropped)!, /^The list changed\. 1 of your choices was for pictures that changed or left and was cleared/);
  assert.equal(reloadNotice(0), null);
  draft = r.draft;
  assert.deepEqual(draftEntries(draft), [{ item: 3, sha256: "sha3", choice: "leave_out" }]);
});

test("a replaced picture not chosen again is held back everywhere but the review grid (D16)", () => {
  const replaced: ShotItem = { ...shot(7, 700), replaced: true };
  const list = [shot(6, 600), replaced];
  assert.deepEqual(kept(list).map((s) => s.id), [6], "not inline, in replay or ticks");
  assert.deepEqual(viewerList(list, true).map((s) => s.id), [6, 7], "the review grid and its viewer still show it");
  assert.deepEqual(kept([shot(6, 600), { ...replaced, choice: "keep", replaced: false }]).map((s) => s.id), [6, 7], "a new Keep shows it again");
});

test("a row never fingerprinted is never shown as kept (D16)", () => {
  const bare: ShotItem = { ...shot(8, 800, "during", "keep"), sha256: "" };
  assert.deepEqual(kept([shot(6, 600), bare]).map((s) => s.id), [6]);
  assert.deepEqual(viewerList([shot(6, 600), bare], true).map((s) => s.id), [6, 8], "the review grid still lists it");
});
