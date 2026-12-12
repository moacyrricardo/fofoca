<script lang="ts">
  // The meeting's Screenshots tab (spec 027): the review grid (Keep / Leave out, Keep all, Done)
  // and, after review, the kept grid with the left-out list. Follows specs/027-assets/screenshots-mock.html
  // in its "suggestions off" state (phase 1).
  import type { ShotChoice, ShotItem } from "../lib/types";
  import { draftChoice, isOut, kept, label, reviewSummary, type Draft } from "../lib/screenshots";
  import { clockTime } from "../lib/format";

  let { items, reviewing, draft = {}, folder, scanNote = null, onchoose, onkeepall, ondone, onreviewagain, onexclude, onputback, onopen, onsettings }: {
    items: ShotItem[]; reviewing: boolean; folder: string | null;
    /** The review's unapplied edits (D7 A2): shown here, applied at Done. */
    draft?: Draft;
    /** Why the last scan changed nothing (D15), e.g. "Folder can't be read". */
    scanNote?: string | null;
    onchoose: (id: number, clicked: ShotChoice) => void; onkeepall: () => void; ondone: () => void; onreviewagain: () => void;
    onexclude: (n: number) => void; onputback: (n: number) => void; onopen: (n: number) => void; onsettings?: () => void;
  } = $props();

  let showOut = $state(false);
  const summary = $derived(reviewSummary(items, draft, false));
  const shown = $derived(kept(items));
  const out = $derived(items.filter(isOut));
</script>

{#snippet cap(s: ShotItem, pad = false)}
  <div class="cap" class:pad>
    {#if s.place === "during"}<span class="t">{label(s)}</span>{:else}<span class="tag" class:after={s.place === "after"}>{label(s)}</span>{/if}
    <span class="faint">taken {clockTime(s.taken_at)}</span>
  </div>
{/snippet}

{#if scanNote}<p class="scannote">⚠ {scanNote} — the list wasn't updated; what was matched before is unchanged.</p>{/if}
{#if !items.length}
  <p class="faint">No screenshots were taken during this call.</p>
{:else if reviewing}
  <div class="revbar">
    <span class="sum"><b>Review:</b> choose which screenshots stay with this meeting. {summary.keep} keep · {summary.out} leave out{#if summary.open}{" · "}<span class="faint">{summary.open} not chosen yet</span>{/if}{" · "}<span class="faint">Changes apply when you press Done.</span></span>
    <button class="btn ghost sm" onclick={onkeepall}>Keep all</button>
    <button class="btn teal sm" onclick={ondone}>Done</button>
  </div>
  <div class="shotgrid">
    {#each items as s (s.id)}
      {@const c = draftChoice(s, draft)}
      <div class="shot" class:out={c === "leave_out"}>
        <button class="picbtn" onclick={() => onopen(s.id)} title="Open"><img class="pic" src={s.url} alt="" /></button>
        {@render cap(s)}
        <div class="rv">
          <div class="seg2">
            <button class="k" class:on={c === "keep"} onclick={() => onchoose(s.id, "keep")}>✓ Keep</button>
            <button class="o" class:on={c === "leave_out"} onclick={() => onchoose(s.id, "leave_out")}>✕ Leave out</button>
          </div>
          {#if c}<span class="chosen you">Your choice{#if c !== s.choice}{" "}(not applied yet){/if}</span>{:else if s.replaced}<span class="chosen">Changed since your review — shown again once you choose</span>{:else}<span class="chosen">Not chosen yet — kept unless you leave it out</span>{/if}
        </div>
      </div>
    {/each}
  </div>
{:else}
  <div class="revbar">
    <span class="sum">{shown.length} screenshot{shown.length === 1 ? "" : "s"} kept with this meeting.</span>
    <button class="btn ghost sm" onclick={onreviewagain}>Review again</button>
  </div>
  <div class="shotgrid">
    {#each shown as s (s.id)}
      <div class="shot">
        <button class="picbtn" onclick={() => onopen(s.id)} title="Open"><img class="pic" src={s.url} alt="" /></button>
        <button class="x" onclick={() => onexclude(s.id)} title="Not part of this call">✕</button>
        {@render cap(s, true)}
      </div>
    {:else}
      <p class="faint">All screenshots were left out of this meeting.</p>
    {/each}
  </div>
  {#if out.length}
    <div class="shotfoot faint">
      {out.length} left out · <button class="link" onclick={() => (showOut = !showOut)}>{showOut ? "hide" : "show"}</button>
      {#if showOut}
        <div class="exl">
          {#each out as s (s.id)}
            <div class="exrow"><img src={s.url} alt="" /><span class="grow">{label(s)} · taken {clockTime(s.taken_at)} — not part of this call</span><button class="btn ghost sm" onclick={() => onputback(s.id)}>Put back</button></div>
          {/each}
        </div>
      {/if}
    </div>
  {/if}
{/if}
<div class="card shotnote">Screenshots you took between 1 min before and 3 min after the call{#if folder}, from <code>{folder}</code>{/if}. They stay in that folder — fo-foca only shows them here.{#if onsettings}{" "}<button class="link" onclick={onsettings}>Settings</button>{/if}</div>

<style>
  .scannote { font-size: 12.5px; margin: 0 0 10px; color: var(--warn); }
  .revbar { display: flex; align-items: center; gap: 10px; max-width: 900px; margin-bottom: 14px; flex-wrap: wrap; }
  .revbar .sum { color: var(--ink-2); font-size: 13px; margin-right: auto; }
  .shotgrid { display: grid; grid-template-columns: repeat(auto-fill, minmax(206px, 1fr)); gap: 14px; max-width: 900px; }
  .shot { position: relative; background: var(--navy-2); border: 1px solid var(--line); border-radius: 14px; overflow: hidden; display: flex; flex-direction: column; }
  .picbtn { padding: 0; border: 0; background: none; cursor: pointer; display: block; line-height: 0; }
  .pic { display: block; width: 100%; aspect-ratio: 16/10; object-fit: cover; background: #0f2234; }
  .picbtn:hover .pic { filter: brightness(1.06); }
  .cap { display: flex; align-items: center; gap: 8px; padding: 8px 10px 0; font-size: 12.5px; }
  .cap.pad { padding-bottom: 9px; }
  .cap .t { font-weight: 800; font-variant-numeric: tabular-nums; }
  .shot.out { border-color: #6a3b33; }
  .shot.out .pic { opacity: .35; }
  .x { position: absolute; top: 8px; right: 8px; background: #0b1826dd; border: 1px solid var(--line); color: var(--ink); border-radius: 9px; font-size: 12px; font-weight: 800; padding: 3px 8px; cursor: pointer; opacity: 0; transition: opacity .12s; }
  .shot:hover .x, .x:focus { opacity: 1; }
  .x:hover { border-color: var(--coral); color: var(--coral); }
  .tag { font-size: 11px; font-weight: 800; border-radius: 8px; padding: 1px 7px; background: #3a3524; color: var(--warn); border: 1px solid #6b5c33; }
  .tag.after { background: #2c2b40; color: #c8c2ff; border-color: #4d4a78; }
  .rv { padding: 8px 10px 10px; display: flex; flex-direction: column; gap: 7px; }
  .seg2 { display: grid; grid-template-columns: 1fr 1fr; border: 1.5px solid var(--line); border-radius: 10px; overflow: hidden; }
  .seg2 button { background: none; border: 0; color: var(--ink-2); font-weight: 800; font-size: 12.5px; padding: 6px 4px; cursor: pointer; }
  .seg2 button + button { border-left: 1.5px solid var(--line); }
  .seg2 button.on.k { background: var(--teal); color: #08262a; }
  .seg2 button.on.o { background: var(--coral); color: #3a1206; }
  .chosen { font-size: 11.5px; color: var(--ink-3); }
  .chosen.you { color: var(--ink); font-weight: 700; }
  .shotfoot { margin-top: 16px; max-width: 900px; font-size: 13px; }
  .exl { margin-top: 8px; display: flex; flex-direction: column; gap: 6px; max-width: 560px; }
  .exrow { display: flex; align-items: center; gap: 10px; background: var(--navy); border: 1px solid var(--line); border-radius: 10px; padding: 6px 10px; }
  .exrow img { width: 64px; height: 40px; border-radius: 6px; opacity: .5; object-fit: cover; }
  .exrow .grow { flex: 1; color: var(--ink-3); font-size: 12.5px; }
  .shotnote { margin-top: 14px; font-size: 12.5px; color: var(--ink-2); max-width: 900px; }
  .link { background: none; border: 0; color: var(--teal); cursor: pointer; font-weight: 700; padding: 0; font-size: inherit; }
  code { font-size: 12.5px; color: var(--ink-2); }
</style>
