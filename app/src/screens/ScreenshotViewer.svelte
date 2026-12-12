<script lang="ts">
  // Screenshot viewer (spec 027, D8): the picture with its meeting time, "taken …", "i of n",
  // prev/next (← →, Esc closes), the time source, Show in transcript and Not part of this call.
  import type { ShotItem } from "../lib/types";
  import { isOut, label, sourceText } from "../lib/screenshots";
  import { clockTime } from "../lib/format";

  let { items, n, onclose, onstep, onexclude, onputback, onshow }: {
    /** The pictures to step through (all while reviewing, else the kept ones). */
    items: ShotItem[]; n: number;
    onclose: () => void; onstep: (n: number) => void; onexclude: (n: number) => void; onputback: (n: number) => void; onshow: (at_s: number) => void;
  } = $props();

  const i = $derived(items.findIndex((s) => s.id === n));
  const s = $derived(i >= 0 ? items[i] : null);

  function step(d: number) {
    const next = items[i + d];
    if (next) onstep(next.id);
  }
  function onkey(e: KeyboardEvent) {
    if (e.key === "Escape") onclose();
    else if (e.key === "ArrowLeft") step(-1);
    else if (e.key === "ArrowRight") step(1);
    else return;
    e.preventDefault();
    e.stopPropagation();
  }
</script>

<svelte:window onkeydown={onkey} />

{#if s}
  <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
  <div class="scrim" onclick={(e) => { if (e.target === e.currentTarget) onclose(); }}>
    <div class="viewer" role="dialog" aria-label="Screenshot">
      <div class="vhead">
        {#if s.place === "during"}<span class="t">{label(s)}</span>{:else}<span class="tag" class:after={s.place === "after"}>{label(s)}</span>{/if}
        <span class="faint small">taken {clockTime(s.taken_at)}</span>
        <span class="faint small">· {i + 1} of {items.length}</span>
        <button class="btn ghost sm close" onclick={onclose}>Close</button>
      </div>
      <div class="vimg">
        <img src={s.url} alt="" />
        <button class="nav2 p" disabled={i === 0} onclick={() => step(-1)} aria-label="Previous">‹</button>
        <button class="nav2 n" disabled={i === items.length - 1} onclick={() => step(1)} aria-label="Next">›</button>
      </div>
      <div class="vfoot">
        <span class="src">{sourceText(s.source)}</span>
        <button class="btn ghost sm" onclick={() => onshow(s.at_s)}>Show in transcript</button>
        {#if isOut(s)}
          <button class="btn ghost sm" onclick={() => onputback(s.id)}>↩ Put back</button>
        {:else}
          <button class="btn ghost sm danger" onclick={() => onexclude(s.id)}>✕ Not part of this call</button>
        {/if}
      </div>
    </div>
  </div>
{/if}

<style>
  .scrim { position: fixed; inset: 0; background: #0b1826e6; display: flex; align-items: center; justify-content: center; z-index: 20; }
  .viewer { width: 860px; max-width: calc(100% - 40px); background: var(--navy-2); border: 1px solid var(--line); border-radius: 14px; box-shadow: 0 24px 60px #0009; padding: 14px 16px 16px; }
  .vhead { display: flex; align-items: center; gap: 10px; margin-bottom: 10px; }
  .vhead .t { font-weight: 800; font-size: 15px; font-variant-numeric: tabular-nums; }
  .close { margin-left: auto; }
  .small { font-size: 13px; }
  .tag { font-size: 11px; font-weight: 800; border-radius: 8px; padding: 1px 7px; background: #3a3524; color: var(--warn); border: 1px solid #6b5c33; }
  .tag.after { background: #2c2b40; color: #c8c2ff; border-color: #4d4a78; }
  .vimg { position: relative; background: #0f2234; border-radius: 10px; overflow: hidden; }
  .vimg img { display: block; width: 100%; aspect-ratio: 16/10; object-fit: contain; max-height: calc(100vh - 200px); }
  .nav2 { position: absolute; top: 50%; transform: translateY(-50%); background: #0b1826cc; border: 1px solid var(--line); color: var(--ink); width: 36px; height: 36px; border-radius: 50%; font-size: 18px; font-weight: 900; cursor: pointer; }
  .nav2.p { left: 10px; }
  .nav2.n { right: 10px; }
  .nav2:disabled { opacity: .3; cursor: default; }
  .vfoot { display: flex; align-items: center; gap: 10px; margin-top: 12px; }
  .vfoot .src { color: var(--ink-3); font-size: 12.5px; margin-right: auto; }
  .btn.danger { border-color: #8a4a3b; color: #ffd2c4; }
  .btn.danger:hover { border-color: var(--coral); }
</style>
