// Replay (spec 014): starting playback across awaits. No imports, so `npm test` runs it under Node.
//
// play() awaits the AudioContext's resume() and then the elements' play(). By the time either
// settles the user may have paused, left the meeting or opened another one. A request that
// resumed then must not touch the player: not start the new meeting's tracks, not set it
// playing, not show its error.

/** Play requests by number: a new play, pause and unload each move on, so an older request that
 *  wakes up after an await finds it no longer owns the player. */
export class Requests {
  private n = 0;
  /** Start a request; it stays current until the next `start` or `cancel`. */
  start(): number {
    return ++this.n;
  }
  /** Invalidate every request made so far (pause, unload). */
  cancel(): void {
    this.n++;
  }
  isCurrent(id: number): boolean {
    return id === this.n;
  }
}

export interface Resumable { resume(): Promise<void> }
export interface Playable { play(): Promise<void> }

export type PlayOutcome =
  | { kind: "started" }
  /** Overtaken by a pause, unload or later play: do nothing. */
  | { kind: "stale" }
  | { kind: "failed"; error: unknown };

/** Resume `ctx`, then play `tracks`: the context and tracks captured when the request began,
 *  never whatever is loaded by the time an await returns. `current()` is checked after each
 *  await and on failure, so a request that lost the player reports "stale". */
export async function startTracks(ctx: Resumable | null, tracks: Playable[], current: () => boolean): Promise<PlayOutcome> {
  try {
    await ctx?.resume();
    if (!current()) return { kind: "stale" };
    await Promise.all(tracks.map((t) => t.play()));
    return current() ? { kind: "started" } : { kind: "stale" };
  } catch (error) {
    return current() ? { kind: "failed", error } : { kind: "stale" };
  }
}
