// A task's attempts, as a job's panel lists them: asked for when there is more to show than the
// display attempt's one log (the task was tried more than once, or AWS Batch ran an attempt on more
// than one host). Counts and the task's revision trigger an immediate refresh; polling while the
// pane is open also picks up late execution facts, such as a spot warning for an earlier host,
// that do not move the task row. The shared poll skips hidden tabs and overlapping requests.
//
// A component owns one loader, calls `watch` from an `$effect` that reads every count (a live run's
// page replaces the task on every poll, so the counts, not the object, are read), and `stop`s it
// when it goes away. Re-running the effect with the same counts and revision keeps the poll:
//
//   const tries = new AttemptsLoader();
//   $effect(() => tries.watch(runId, taskKey, { attempts, executions, lostExecutions, revision }));
//   onDestroy(() => tries.stop());

import { getAttempts, type TaskAttempt } from '#lib/api/index.js';
import { startPoll } from '#lib/util/poll.js';

/** What decides whether a task's attempts are asked for, and when they are asked again. */
export interface AttemptCounts {
  /** The task's attempt count (`Task.attempts`). */
  attempts: number;
  /** The display attempt's runs on a host (`Task.executions`), and how many lost their host. */
  executions: number;
  lostExecutions: number;
  /**
   * What else of the task changes when its display attempt's runs do (its state, times, cost and
   * host; see `taskRevision`), so a run that ends, or a start or cost filled in later, is asked
   * for again although no count changed. Never decides whether the list is wanted.
   */
  revision?: string;
}

/** A task row's `AttemptCounts.revision`: the fields of it a change to its runs moves. */
export function taskRevision(task: {
  state: string;
  started_at?: number | null;
  finished_at?: number | null;
  run_seconds?: number | null;
  lost_seconds?: number | null;
  wait_seconds?: number | null;
  cost_usd?: number | null;
  host?: unknown;
}): string {
  return JSON.stringify([
    task.state,
    task.started_at ?? null,
    task.finished_at ?? null,
    task.run_seconds ?? null,
    task.lost_seconds ?? null,
    task.wait_seconds ?? null,
    task.cost_usd ?? null,
    task.host ?? null,
  ]);
}

export class AttemptsLoader {
  list = $state<TaskAttempt[]>([]);
  /** Why the attempts could not be loaded. */
  error = $state<string | null>(null);
  /** An answer (or a failure) has come back: until then the display attempt is unknown. */
  listed = $state(false);

  /** Whether there is more to show than the display attempt's one log. */
  static wanted(c: AttemptCounts): boolean {
    return c.attempts > 1 || c.executions > 1 || c.lostExecutions > 0;
  }

  // What the last ask was for, and how to drop its answer: a watch with the same key keeps it,
  // unless the ask failed, which forgets the key so the next watch asks again.
  #key: string | null = null;
  #drop: (() => void) | undefined;
  // The last watch's arguments, for `retry`.
  #last: [string, string, AttemptCounts] | undefined;

  /**
   * Ask for the task's attempts when they are wanted and any count, the revision, or the run or
   * task changed since the last ask. A newer ask drops an older one's answer, so a slower response
   * never lands over a newer one. Keep polling for execution-only changes while wanted. Refreshes
   * of the same task keep its list, even on failure; a different run or task clears the old view.
   */
  watch(runId: string, taskKey: string, counts: AttemptCounts): void {
    if (this.#last?.[0] !== runId || this.#last?.[1] !== taskKey) {
      this.stop();
      this.list = [];
      this.error = null;
      this.listed = false;
    }
    this.#last = [runId, taskKey, counts];
    if (!AttemptsLoader.wanted(counts)) {
      this.#drop?.();
      this.#drop = undefined;
      this.#key = null;
      return;
    }
    const key = JSON.stringify([
      runId,
      taskKey,
      counts.attempts,
      counts.executions,
      counts.lostExecutions,
      counts.revision ?? null,
    ]);
    if (key === this.#key) return;
    this.#drop?.();
    this.#key = key;
    const onError = (message: string) => {
      this.error = message;
      this.#key = null;
    };
    this.#drop = startPoll({
      fetch: () => getAttempts(runId, taskKey),
      onData: (res) => {
        this.list = res.attempts;
        this.error = null;
      },
      onError,
      onRefreshError: onError,
      onSettled: () => (this.listed = true),
      intervalMs: 5_000,
    });
  }

  /** Ask again for what the last watch asked for (the reader asked to, after a failure). */
  retry(): void {
    if (!this.#last) return;
    this.#key = null;
    this.watch(...this.#last);
  }

  /** Drop any answer still to come (the panel went away); a later watch asks again. */
  stop(): void {
    this.#drop?.();
    this.#drop = undefined;
    this.#key = null;
    this.#last = undefined;
  }
}
