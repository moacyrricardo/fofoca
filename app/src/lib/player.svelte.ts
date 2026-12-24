// Replay (spec 014): one player shared by the Transcript tab, the mini player and the time chips.
// Two streaming <audio> elements (mic + call) play together. `player.time` is meeting time (spec
// 021): each element's position goes through its track's time map, the call is the master clock
// unless it's in a gap, and the other element is nudged to its mapped target when it drifts
// (lib/replay.ts `ReplayClock` decides; this file only applies its actions).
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
import { clamp, endStops, nextRate, ReplayClock } from "./replay";
import type { ReplayAction, TrackId } from "./replay";
import { TimeMap } from "./timemap";
import type { TrackTiming } from "./timemap";

/** `timing`: each track's anchors from timing.json (spec 021); null or absent → identity maps. */
export interface TrackUrls { mic: string | null; call: string | null; timing?: TrackTiming | null }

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
/** Meeting time ↔ both elements (spec 021); null when nothing is loaded. */
let clock: ReplayClock | null = null;

const el = (t: TrackId) => (t === "call" ? call : mic);
const elements = () => [call, mic].filter((e): e is HTMLAudioElement => !!e);
/** The elements that should be playing: not waiting out a gap in their track. */
const activeElements = () => (clock?.active() ?? []).map(el).filter((e): e is HTMLAudioElement => !!e);
const nowS = () => performance.now() / 1000;

function apply(acts: ReplayAction[]) {
  for (const a of acts) {
    const e = el(a.track);
    if (!e) continue;
    if (a.kind === "seek") e.currentTime = a.to;
    else if (a.kind === "pause") e.pause();
    else if (player.playing) void e.play().catch(() => {});
  }
}

/** One clock step: gap edges, handovers, then 014's re-sync with a mapped target. */
function step() {
  if (!clock) return;
  const files: Partial<Record<TrackId, number>> = {};
  if (call) files.call = call.currentTime;
  if (mic) files.mic = mic.currentTime;
  const busy = activeElements().some((e) => e.seeking || e.readyState < 3);
  apply(clock.step(files, nowS(), busy));
  player.time = clock.time;
}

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
  const maps = { call: call ? new TimeMap(urls.timing?.call) : undefined, mic: mic ? new TimeMap(urls.timing?.mic) : undefined };
  clock = new ReplayClock(maps);
  // Spec 021: the timeline ends at the last anchor; without timing, today's rule.
  const ends = [maps.call?.end(), maps.mic?.end()].filter((x): x is number => typeof x === "number");
  if (ends.length) player.duration = Math.max(...ends);
  else {
    const m = (call ?? mic)!;
    m.onloadedmetadata = () => {
      if (Number.isFinite(m.duration) && m.duration > 0) player.duration = m.duration;
    };
  }
  for (const [track, e] of [["call", call], ["mic", mic]] as const) {
    if (!e) continue;
    e.onended = () => {
      // timed: the other track may still have audio (a mic tail); legacy: the master's end ends it
      if (!clock || !endStops(clock, track, ends.length > 0)) return;
      pause();
      player.time = player.duration;
    };
  }
  for (const e of elements()) e.playbackRate = player.rate;
  applyMute();
  // start through the clock: a track that starts late waits for its first anchor (spec 021)
  apply(clock.seek(0, nowS()));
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
  clock = null;
  player.meetingId = null;
  player.hasMic = player.hasCall = false;
  player.time = player.duration = 0;
  player.error = null;
}

export async function play() {
  if (!clock) return;
  if (player.time >= player.duration - 0.05) seek(0);
  player.error = null;
  const id = requests.start();
  const outcome = await startTracks(ctx, activeElements(), () => requests.isCurrent(id));
  if (outcome.kind === "stale") return; // paused, left or replaced while waiting
  if (outcome.kind === "failed") {
    player.error = String(outcome.error);
    pause();
    return;
  }
  player.playing = true;
  clearInterval(syncTimer);
  // every frame, and every 250 ms when frames are throttled (a hidden window)
  syncTimer = setInterval(step, 250);
  const tick = () => {
    if (!player.playing) return;
    step();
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
  if (clock) player.time = clock.time;
}

export function toggle() {
  if (player.playing) pause();
  else void play();
}

export function seek(t: number) {
  if (!clock) return;
  const to = clamp(t, player.duration);
  // each element to its own file position; one inside a gap waits (a user seek counts for the cooldown)
  apply(clock.seek(to, nowS()));
  player.time = clock.time;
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
