<script lang="ts">
  // Replay panel (spec 027, A5): the most recent kept screenshot at the playback time, sticky
  // beside the transcript, with "Next at …", "i of n" and progress dots.
  import type { ShotItem } from "../lib/types";
  import { currentAt, label } from "../lib/screenshots";
  import { clockTime } from "../lib/format";

  let { items, time, onopen }: { items: ShotItem[]; time: number; onopen: (n: number) => void } = $props();
  const c = $derived(currentAt(items, time));
</script>

<aside class="spanel">
  <div class="hd">📷 ON SCREEN <span class="count">{c.index} of {c.total}</span></div>
  {#if c.current}
    {@const s = c.current}
    {#key s.id}
      <button class="frame" onclick={() => onopen(s.id)} title="Open"><img src={s.url} alt="" /></button>
    {/key}
    <div class="meta">
      {#if s.place === "during"}<span class="t">{label(s)}</span>{:else}<span class="tag" class:after={s.place === "after"}>{label(s)}</span>{/if}
      <span class="faint">taken {clockTime(s.taken_at)}</span>
    </div>
  {:else}
    <div class="frame"><div class="empty">Screenshots appear here as the replay reaches them.</div></div>
  {/if}
  <div class="next">{c.next ? `Next at ${label(c.next)}` : "No more screenshots after this."}</div>
  <div class="dots">{#each c.dots as d, i (i)}<i class={d}></i>{/each}</div>
</aside>

<style>
  .spanel { position: sticky; top: 104px; margin: 10px 0; background: var(--navy); border: 1px solid var(--line); border-radius: 12px; padding: 12px; }
  .hd { display: flex; align-items: center; gap: 8px; font-size: 12px; font-weight: 800; letter-spacing: .5px; color: var(--ink-3); margin-bottom: 8px; }
  .count { margin-left: auto; font-weight: 700; letter-spacing: 0; }
  .frame { background: #0f2234; border-radius: 10px; overflow: hidden; aspect-ratio: 16/10; display: grid; place-items: center; width: 100%; padding: 0; border: 0; cursor: pointer; }
  div.frame { cursor: default; }
  .frame img { width: 100%; height: 100%; object-fit: cover; display: block; animation: arrive .35s ease-out; }
  @keyframes arrive { from { opacity: 0; transform: scale(.97); } to { opacity: 1; transform: none; } }
  .empty { color: var(--ink-3); font-size: 12.5px; padding: 0 16px; text-align: center; line-height: 1.4; }
  .meta { font-size: 12.5px; margin-top: 8px; display: flex; gap: 8px; align-items: center; }
  .meta .t { font-weight: 800; font-variant-numeric: tabular-nums; }
  .tag { font-size: 11px; font-weight: 800; border-radius: 8px; padding: 1px 7px; background: #3a3524; color: var(--warn); border: 1px solid #6b5c33; }
  .tag.after { background: #2c2b40; color: #c8c2ff; border-color: #4d4a78; }
  .next { font-size: 12px; color: var(--ink-3); margin-top: 4px; }
  .dots { display: flex; gap: 4px; margin-top: 8px; }
  .dots i { flex: 1; height: 4px; border-radius: 2px; background: #12263a; }
  .dots i.seen { background: #3f8d93; }
  .dots i.cur { background: var(--teal); }
</style>
