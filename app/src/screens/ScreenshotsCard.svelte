<script lang="ts">
  // Settings → Storage → Screenshots (spec 027, D10): on by default, the folder with a native
  // picker, and a status line about the folder.
  import { onMount } from "svelte";
  import { api } from "../lib/api";
  import { folderStatus } from "../lib/screenshots";
  import { when } from "../lib/format";
  import type { ShotSettings } from "../lib/types";

  let { notify }: { notify: (t: string, e?: boolean) => void } = $props();
  let s = $state<ShotSettings | null>(null);
  let saving = $state(false);

  onMount(() => {
    api.screenshotSettings().then((v) => (s = v)).catch((e) => notify(String(e), true));
  });

  async function save(enabled: boolean, dir: string) {
    saving = true;
    try {
      s = await api.setScreenshotSettings(enabled, dir);
    } catch (e) {
      notify(String(e), true);
    } finally {
      saving = false;
    }
  }

  async function choose() {
    if (!s) return;
    try {
      const p = await api.pickFolder(s.dir, "Screenshots folder");
      if (p) await save(s.enabled, p);
    } catch (e) {
      notify(String(e), true);
    }
  }

  const status = $derived(s ? folderStatus(s, (iso) => when(iso).replace(/^(Today|Yesterday) /, (_, d: string) => `${d.toLowerCase()}, `)) : null);
</script>

<div class="card shots" class:off={s && !s.enabled}>
  <h2>Screenshots</h2>
  <p class="muted small">Pictures you take during a call show up with that meeting, matched by the time they were taken. They stay where they are — fo-foca only shows them with the meeting, and never moves or deletes them.</p>
  {#if s}
    {@const v = s}
    <label class="toggle"><span class="sw"><input type="checkbox" checked={v.enabled} disabled={saving} onchange={(e) => save((e.target as HTMLInputElement).checked, v.dir)} /><i></i></span><b>Add screenshots taken during a meeting</b></label>
    <div class="dim">
      <div class="folderrow">
        <span class="faint small">Folder</span>
        <div class="path" title={v.dir}>{v.dir}</div>
        <button class="btn ghost sm" onclick={choose} disabled={saving}>Choose folder…</button>
        {#if v.dir !== v.default_dir}<button class="link small" onclick={() => save(v.enabled, v.default_dir)} disabled={saving}>Use the default</button>{/if}
      </div>
      {#if status}<div class="fstatus" class:bad={status.bad} class:faint={!status.bad}>{status.text}</div>{/if}
    </div>
  {:else}
    <p class="faint">Loading…</p>
  {/if}
</div>

<style>
  .shots { margin-top: 16px; }
  h2 { margin: 0 0 4px; }
  .small { font-size: 13px; }
  .off .dim { opacity: .5; pointer-events: none; }
  .toggle { display: flex; gap: 10px; align-items: center; margin-top: 10px; font-size: 13.5px; cursor: pointer; }
  .sw { position: relative; width: 38px; height: 22px; flex: none; }
  .sw input { opacity: 0; width: 0; height: 0; position: absolute; }
  .sw i { position: absolute; inset: 0; background: var(--navy-3); border: 1px solid var(--line); border-radius: 12px; transition: background .15s; }
  .sw i::after { content: ""; position: absolute; top: 2px; left: 2px; width: 16px; height: 16px; border-radius: 50%; background: var(--ink-2); transition: transform .15s, background .15s; }
  .sw input:checked + i { background: #2b6e73; border-color: var(--teal); }
  .sw input:checked + i::after { transform: translateX(16px); background: var(--ink); }
  .sw input:focus-visible + i { box-shadow: 0 0 0 2px #64bfc455; }
  .folderrow { display: flex; gap: 8px; align-items: center; margin-top: 12px; }
  .path { flex: 1; background: var(--navy); border: 1.5px solid var(--line); border-radius: 9px; padding: 7px 10px; font-size: 13px; color: var(--ink); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .fstatus { margin-top: 8px; font-size: 12.5px; }
  .fstatus.bad { color: var(--coral); }
  .link { background: none; border: 0; color: var(--teal); cursor: pointer; font-weight: 700; padding: 0; }
</style>
