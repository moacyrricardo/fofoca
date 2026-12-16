// Speakers tab logic (specs 003 and 025): voices, their grouping by track, and the mic checkbox.

import { displayIndex } from "./format";
import type { Meeting, MeetingMeta, Segment, SpeakerInfo } from "./types";

export interface Voice { key: string; name: string; talk: number; samples: Segment[]; first?: Segment }
export interface VoiceGroup {
  /** Heading, or null when the voices aren't grouped (the mic isn't separated). */
  title: string | null;
  /** Shown when the group has no voices. */
  empty: string;
  voices: Voice[];
}

/** Voices on the mic track have `m` keys (spec 025); call voices have `s` keys. */
export const isMicVoice = (key: string) => key.startsWith("m");

/** Each voice with its talk time and a couple of example lines, in "Person N" order. */
export function voicesOf(m: Pick<Meeting, "segments" | "speakers">): Voice[] {
  const speakers = m.speakers ?? {};
  return Object.keys(speakers)
    .sort((a, b) => displayIndex(a, speakers) - displayIndex(b, speakers))
    .map((key) => {
      const lines = m.segments.filter((s) => s.speaker === key);
      const talk = lines.reduce((t, s) => t + (s.end - s.start), 0);
      const samples = [...lines].sort((a, b) => b.text.length - a.text.length).slice(0, 2);
      return { key, name: speakers[key]?.name ?? "", talk, samples, first: lines[0] };
    });
}

/** With the mic separated, voices are grouped under the call and the mic; otherwise one group. */
export function voiceGroups(voices: Voice[], separateMic: boolean): VoiceGroup[] {
  if (!separateMic) return [{ title: null, empty: "", voices }];
  return [
    { title: "🎧 On the call", empty: "No voices on the call track.", voices: voices.filter((v) => !isMicVoice(v.key)) },
    { title: "🎙 On the mic", empty: "No voices on the mic track.", voices: voices.filter((v) => isMicVoice(v.key)) },
  ];
}

/** Turning the mic off would clear a name given to a mic voice: ask first. */
export function micNamed(speakers: Record<string, SpeakerInfo> = {}): boolean {
  return Object.entries(speakers).some(([k, s]) => isMicVoice(k) && !!s.name?.trim());
}

/** Why the mic can't be separated once the audio is deleted (spec 011 retention). */
export const MIC_AUDIO_GONE = "The audio of this meeting was deleted, so the mic can't be separated. To keep audio longer, change Settings → Storage.";

/** The "Also separate voices on the mic" checkbox: hidden when the meeting has no mic track
 *  (imports, or `mic` known to be missing), disabled like "Separate again" and while asking.
 *  Once the audio is deleted it can't be turned on (`reason` says why), but it can still be
 *  turned off: that needs no audio. */
export function micToggle(meta: Pick<MeetingMeta, "imported_from" | "audio_deleted_at" | "separate_mic">, hasMicAudio: boolean | undefined, busy: boolean, asking: boolean) {
  const checked = meta.separate_mic === true;
  const gone = !!meta.audio_deleted_at;
  return {
    shown: !meta.imported_from && (hasMicAudio !== false || gone || checked),
    checked,
    disabled: busy || asking || (gone && !checked),
    reason: gone && !checked ? MIC_AUDIO_GONE : "",
  };
}

/** Runs a click on the mic checkbox (spec 025). The box goes back to the saved choice at once and
 *  shows the requested one only after a run stores it: the checkbox is bound one way, and Svelte
 *  doesn't rewrite a value that didn't change, so a refused run (busy, no audio) would otherwise
 *  leave it flipped. After an error the box shows what `reload` says is stored, since the choice
 *  may be saved even when the run failed; if that fails too, the saved choice stays. The error
 *  is returned, not thrown. */
export async function switchMic<M extends { meta: Pick<MeetingMeta, "separate_mic"> }>(box: { checked: boolean }, saved: boolean, run: (on: boolean) => Promise<M>, reload: () => Promise<M>): Promise<{ meeting?: M; error?: unknown }> {
  const want = box.checked;
  box.checked = saved;
  let out: { meeting?: M; error?: unknown };
  try {
    out = { meeting: await run(want) };
  } catch (error) {
    out = { meeting: await reload().catch(() => undefined), error };
  }
  if (out.meeting) box.checked = out.meeting.meta.separate_mic === true;
  return out;
}

/** Lines shown when there are no voices at all. The "in a room?" hint only while the mic can
 *  still be separated. */
export function emptyVoicesText(meta: Pick<MeetingMeta, "steps_done" | "separate_mic" | "audio_deleted_at">, micShown: boolean): string[] {
  const out = [meta.steps_done?.includes("speakers") ? "No other voices were found on the call track." : "Voices on the call haven't been separated for this meeting yet."];
  if (!meta.separate_mic && micShown && !meta.audio_deleted_at) out.push("In a room with several people? Separate the voices on the mic too.");
  return out;
}

/** Toast after a run: the voices per track. */
export function foundVoicesText(m: Pick<Meeting, "meta" | "speakers">): string {
  const keys = Object.keys(m.speakers ?? {});
  const call = keys.filter((k) => !isMicVoice(k)).length;
  const mic = keys.filter(isMicVoice).length;
  return m.meta.separate_mic ? `Found ${call} voice(s) on the call and ${mic} on the mic.` : `Found ${call} voice(s) on the call.`;
}
