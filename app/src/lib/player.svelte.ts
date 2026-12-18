// Replay (spec 014): one player shared by the Transcript tab, the mini player and the time chips.
// Two streaming <audio> elements (mic + call) play together; the call element is the master clock
// and the mic element is nudged back whenever it drifts.
//
// The elements are muted and their sound is taken through Web Audio (one AudioContext, a gain per
// track, which is also how a track is muted). WebKitGTK publishes every audible <audio> element
// as its own MPRIS player on the session bus and re-picks the "now playing" one as playback
// changes. gnome-shell's media controls got stuck on that churn and froze the desktop, and fo-foca
// has its own player bar. Muted elements are never "now playing", and the context isn't either.
// Measured on WebKitGTK 2.52: no MPRIS name through play, seeks and pause/resume, and the tracks
// are still heard. The audio comes from the loopback media server, another origin, so the
// elements are CORS-mode (`crossOrigin`); the server allows the app's origin.

import { startTracks, Requests } from "./playback";
import { clamp, nextRate, resync } from "./replay";

export interface TrackUrls { mic: string | null; call: string | null }

export const player = $state({
  /** Meeting whose audio is loaded, or null. */
  meetingId: null as string | null,
  hasMic: false,
  hasCall: false,
  time: 0,
  duration: 0,
  playing: false,
  rate: 1,
  muted: { you: false, call: false },
  follow: true,
  /** Last playback error, shown in the bar. */
  error: null as string | null,
});

let mic: HTMLAudioElement | null = null;
let call: HTMLAudioElement | null = null;
let ctx: AudioContext | null = null;
/** Play requests: pause, unload and a later play invalidate older ones (see lib/playback.ts). */
const requests = new Requests();
const gains: { mic: GainNode | null; call: GainNode | null } = { mic: null, call: null };
let syncTimer: ReturnType<typeof setInterval> | undefined;
let frame = 0;
/** When the follower was last moved (performance.now(), ms): by a corrective seek or a user seek. */
let lastSeek = -Infinity;

const master = () => call ?? mic;
const elements = () => [call, mic].filter((e): e is HTMLAudioElement => !!e);

function element(url: string): HTMLAudioElement {
  const a = new Audio();
  a.crossOrigin = "anonymous"; // Web Audio reads a cross-origin track only with CORS
  a.muted = true; // heard through Web Audio instead: see the top of this file
  a.preload = "metadata";
  a.src = url;
  a.onerror = () => {
    player.error = a.error?.message || "the audio file couldn't be read";
    pause();
  };
  return a;
}

/** Take an element's sound through the context; the returned gain is the track's mute. */
function route(c: AudioContext, e: HTMLAudioElement): GainNode {
  const g = c.createGain();
  c.createMediaElementSource(e).connect(g).connect(c.destination);
  return g;
}

/** Load a meeting's tracks (no-op when they're already loaded). `fallback` is the duration to show
 *  until the audio reports its own. */
export function load(meetingId: string, urls: TrackUrls, fallback: number) {
  if (player.meetingId === meetingId) return;
  unload();
  if (!urls.mic && !urls.call) return;
  player.meetingId = meetingId;
  player.hasMic = !!urls.mic;
  player.hasCall = !!urls.call;
  player.duration = fallback;
  mic = urls.mic ? element(urls.mic) : null;
  call = urls.call ? element(urls.call) : null;
  ctx = new AudioContext();
  gains.mic = mic ? route(ctx, mic) : null;
  gains.call = call ? route(ctx, call) : null;
  const m = master()!;
  m.onloadedmetadata = () => {
    if (Number.isFinite(m.duration) && m.duration > 0) player.duration = m.duration;
  };
  m.onended = () => {
    pause();
    player.time = player.duration;
  };
  for (const e of elements()) e.playbackRate = player.rate;
  applyMute();
}

/** Stop and forget the audio (leaving the meeting page). */
export function unload() {
  pause();
  for (const e of elements()) {
    e.removeAttribute("src");
    e.load();
  }
  void ctx?.close();
  ctx = gains.mic = gains.call = null;
  mic = call = null;
  player.meetingId = null;
  player.hasMic = player.hasCall = false;
  player.time = player.duration = 0;
  player.error = null;
}

export async function play() {
  const m = master();
  if (!m) return;
  if (player.time >= player.duration - 0.05) seek(0);
  player.error = null;
  const id = requests.start();
  const outcome = await startTracks(ctx, elements(), () => requests.isCurrent(id));
  if (outcome.kind === "stale") return; // paused, left or replaced while waiting
  if (outcome.kind === "failed") {
    player.error = String(outcome.error);
    pause();
    return;
  }
  player.playing = true;
  clearInterval(syncTimer);
  syncTimer = setInterval(() => {
    if (mic && call) {
      const busy = call.seeking || mic.seeking || call.readyState < 3 || mic.readyState < 3;
      const t = resync(call.currentTime, mic.currentTime, (performance.now() - lastSeek) / 1000, busy);
      if (t !== null) {
        mic.currentTime = t;
        lastSeek = performance.now();
      }
    }
  }, 250);
  const tick = () => {
    if (!player.playing) return;
    player.time = master()?.currentTime ?? player.time;
    frame = requestAnimationFrame(tick);
  };
  frame = requestAnimationFrame(tick);
}

export function pause() {
  requests.cancel(); // a play still waiting on resume() or play() must not start afterwards
  for (const e of elements()) e.pause();
  void ctx?.suspend(); // no idle output stream while paused
  player.playing = false;
  clearInterval(syncTimer);
  cancelAnimationFrame(frame);
  const m = master();
  if (m) player.time = m.currentTime;
}

export function toggle() {
  if (player.playing) pause();
  else void play();
}

export function seek(t: number) {
  const to = clamp(t, player.duration);
  for (const e of elements()) e.currentTime = to;
  lastSeek = performance.now(); // both just moved together: no correction right after
  player.time = to;
}

export const skip = (by: number) => seek(player.time + by);

export function cycleRate() {
  player.rate = nextRate(player.rate);
  for (const e of elements()) e.playbackRate = player.rate;
}

function applyMute() {
  if (gains.mic) gains.mic.gain.value = player.muted.you ? 0 : 1;
  if (gains.call) gains.call.gain.value = player.muted.call ? 0 : 1;
}

export function setMuted(track: "you" | "call", muted: boolean) {
  player.muted[track] = muted;
  applyMute();
}
