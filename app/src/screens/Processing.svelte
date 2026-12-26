<script lang="ts">
  import mascot from "../assets/mascot.jpg";
  import type { ProcessingEvent } from "../lib/types";
  import { canStartRecording, isFinished, percent, processingTitle, resourceChip, STATE_LABEL, STEP_INFO, stepTitle } from "../lib/processing";

  // Spec 028, D10 (mock: specs/028-assets/processing-mock.html): this meeting's steps with their
  // state and resource; several can run at once. Processing goes on whatever button is pressed.
  let { event, recording, stopping, onopen, onnew, onback, onretry }: {
    event?: ProcessingEvent; recording: boolean; stopping: boolean;
    onopen: () => void; onnew: () => void; onback: () => void; onretry: (step: string) => void;
  } = $props();

  const done = $derived(!!event && isFinished(event));
  const mark = { done: "✓", failed: "!", skipped: "–", waiting: "", running: "" } as const;
</script>

<section class="proc">
  <img src={mascot} alt="" />
  <h1>{processingTitle(event, stopping)}</h1>
  <div class="muted">The recording is saved. Steps that use different parts of the computer run at the same time.</div>
  <div class="steps">
    {#if !event}
      <div class="step running">
        <span class="st"></span>
        <div><b>Finish the live transcript</b><div class="d">the last chunks · then the meeting is saved</div></div>
        <span class="stepright"><span class="chip gpu">GPU</span></span>
      </div>
    {:else}
      {#each event.steps as s (s.id)}
        <div class="step {s.state}">
          <span class="st">{mark[s.state]}</span>
          <div>
            <b>{stepTitle(s.id)}</b>
            <div class="d">{STEP_INFO[s.id]?.detail ?? ""} · {STATE_LABEL[s.state]}{percent(s) ? ` · ${percent(s)}` : ""}</div>
            {#if s.message && s.state !== "done"}<div class="d why">{s.message}</div>{:else if s.message}<div class="d">{s.message}</div>{/if}
            {#if s.state === "running" && s.progress > 0}<div class="bar"><i style="width:{Math.round(s.progress * 100)}%"></i></div>{/if}
          </div>
          <span class="stepright">
            {#if s.state === "failed"}<button class="btn teal sm" onclick={() => onretry(s.id)}>Retry</button>{/if}
            <span class="chip" class:gpu={s.resource === "gpu"} class:cpu={s.resource === "cpu"}>{resourceChip(s)}</span>
          </span>
        </div>
      {/each}
    {/if}
  </div>
  <div class="actions">
    <button class="btn rec" onclick={onnew} disabled={!canStartRecording(recording)} title={recording ? "A recording is already running" : undefined}>● New recording</button>
    <button class="btn ghost" onclick={onback}>Back to meetings</button>
    {#if done}<button class="btn teal" onclick={onopen}>Open the notes →</button>{/if}
  </div>
  <div class="note">Processing goes on either way. If you quit, it continues the next time fo-foca opens.</div>
</section>

<style>
  .proc { max-width: 640px; margin: 30px auto; text-align: center; padding: 0 20px; }
  .proc img { width: 150px; border-radius: 16px; }
  h1 { margin-top: 12px; }
  .steps { text-align: left; margin: 22px 0 18px; display: flex; flex-direction: column; gap: 10px; }
  .step { display: flex; align-items: center; gap: 12px; background: var(--navy-2); border: 1px solid var(--line); border-radius: 12px; padding: 12px 14px; }
  .stepright { margin-left: auto; display: flex; align-items: center; gap: 8px; }
  .st { width: 22px; height: 22px; border-radius: 50%; border: 2px solid var(--line); flex: none; display: grid; place-items: center; font-size: 12px; font-weight: 900; }
  .step.done .st { background: var(--ok); border-color: var(--ok); color: #0d2a17; }
  .step.running .st { border-top-color: var(--teal); animation: sp .8s linear infinite; }
  .step.waiting, .step.skipped { opacity: .6; }
  .step.skipped .st { border-style: dashed; }
  .step.failed { border-color: #a04848; }
  .step.failed .st { background: var(--bad); border-color: var(--bad); color: #3a0c0c; }
  .d { font-size: 12.5px; color: var(--ink-3); }
  .d.why { color: var(--warn); }
  .bar { height: 4px; border-radius: 4px; background: var(--navy-3); margin-top: 6px; overflow: hidden; width: 220px; }
  .bar i { display: block; height: 100%; background: var(--teal); }
  .actions { display: flex; gap: 10px; justify-content: center; }
  .note { font-size: 12.5px; color: var(--ink-3); margin-top: 10px; }
</style>
