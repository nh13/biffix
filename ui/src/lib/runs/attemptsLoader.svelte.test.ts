import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { TaskAttempt } from '#lib/api/index.js';

// Each request is recorded; `answer` is what the next one answers (a string is a failed request).
let answer: TaskAttempt[] | string = [];
const calls: string[] = [];

vi.mock('#lib/api/index.js', () => ({
  getAttempts: async (runId: string, taskKey: string) => {
    calls.push(`${runId}/${taskKey}`);
    if (typeof answer === 'string') throw new Error(answer);
    return { task_key: taskKey, attempts: answer };
  },
}));

const { AttemptsLoader } = await import('./attemptsLoader.svelte');

/** Let settled promises run their handlers. */
const flush = async () => {
  for (let i = 0; i < 5; i++) await Promise.resolve();
};
const attempt = (n: number): TaskAttempt => ({
  batch_job_id: `job-${n}`,
  attempt: n,
  state: 'failed',
});

beforeEach(() => {
  vi.useFakeTimers();
  answer = [attempt(1), attempt(2)];
  calls.length = 0;
});
afterEach(() => {
  vi.clearAllTimers();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe('AttemptsLoader', () => {
  it('asks nothing for one attempt that ran once and kept its host', async () => {
    const tries = new AttemptsLoader();
    expect(
      tries.watch('r', 't', { attempts: 1, executions: 1, lostExecutions: 0 }),
    ).toBeUndefined();
    await flush();
    expect(calls).toEqual([]);
    expect(tries.listed).toBe(false);
  });

  it('asks for the attempts of a task tried more than once, or run again on a new host', async () => {
    for (const counts of [
      { attempts: 2, executions: 1, lostExecutions: 0 },
      { attempts: 1, executions: 2, lostExecutions: 1 },
      { attempts: 1, executions: 1, lostExecutions: 1 },
    ]) {
      calls.length = 0;
      const tries = new AttemptsLoader();
      tries.watch('r', 't', counts);
      await flush();
      expect(calls, JSON.stringify(counts)).toEqual(['r/t']);
      expect(tries.listed).toBe(true);
      expect(tries.list.map((a) => a.attempt)).toEqual([1, 2]);
    }
  });

  it('asks again when a count changes while the list is still wanted, and not otherwise', async () => {
    // As TaskPanel calls it, from an effect that re-runs on every count: a new attempt (2 → 3) or a
    // lost run's replacement (1 → 2 runs) keeps the list wanted yet must ask again; the same counts
    // (a poll that changed nothing) must not.
    const tries = new AttemptsLoader();
    const two = { attempts: 2, executions: 1, lostExecutions: 0 };
    tries.watch('r', 't', two);
    await flush();
    tries.watch('r', 't', { ...two });
    await flush();
    expect(calls).toEqual(['r/t']);
    answer = [attempt(1), attempt(2), attempt(3)];
    tries.watch('r', 't', { ...two, attempts: 3 });
    await flush();
    expect(calls).toEqual(['r/t', 'r/t']);
    expect(tries.list.map((a) => a.attempt)).toEqual([1, 2, 3]);
    tries.watch('r', 't', { attempts: 3, executions: 2, lostExecutions: 0 });
    await flush();
    expect(calls).toHaveLength(3);
    // Another task asks for its own.
    tries.watch('r', 'u', { attempts: 3, executions: 2, lostExecutions: 0 });
    await flush();
    expect(calls.at(-1)).toBe('r/u');
  });

  it("asks nothing when its caller's effect re-runs with the same counts (cleanup, then watch)", async () => {
    // Svelte re-runs the effect on any count it reads; the counts alone decide whether to ask.
    const tries = new AttemptsLoader();
    const two = { attempts: 2, executions: 1, lostExecutions: 0 };
    tries.watch('r', 't', two);
    await flush();
    for (let i = 0; i < 3; i++) {
      tries.watch('r', 't', { ...two });
      await flush();
    }
    expect(calls).toEqual(['r/t']);
    expect(tries.list.map((a) => a.attempt)).toEqual([1, 2]);
  });

  it('asks again when the task changes although no count did, and not when the list is unwanted', async () => {
    // A replacement run that ends, or a start, host or cost filled in later, moves the task row
    // (its revision) but no count.
    const { taskRevision } = await import('./attemptsLoader.svelte');
    const running = { state: 'running', started_at: 10, run_seconds: 5 };
    const done = { ...running, state: 'succeeded', finished_at: 40, cost_usd: 0.06 };
    expect(taskRevision(running)).toBe(taskRevision({ ...running }));
    expect(taskRevision(running)).not.toBe(taskRevision(done));
    const tries = new AttemptsLoader();
    const counts = { attempts: 1, executions: 2, lostExecutions: 1 };
    tries.watch('r', 't', { ...counts, revision: taskRevision(running) });
    tries.watch('r', 't', { ...counts, revision: taskRevision({ ...running }) });
    await flush();
    expect(calls).toEqual(['r/t']);
    tries.watch('r', 't', { ...counts, revision: taskRevision(done) });
    await flush();
    expect(calls).toEqual(['r/t', 'r/t']);
    // The revision never makes the list wanted on its own.
    const once = new AttemptsLoader();
    once.watch('r', 'u', { attempts: 1, executions: 1, lostExecutions: 0, revision: 'x' });
    await flush();
    expect(calls).toHaveLength(2);
  });

  it("drops a superseded ask's answer, so a slower older one never lands over the newer", async () => {
    let release: ((a: TaskAttempt[]) => void) | null = null;
    const api = await import('#lib/api/index.js');
    const tries = new AttemptsLoader();
    vi.spyOn(api, 'getAttempts').mockImplementationOnce(
      () => new Promise((resolve) => (release = (a) => resolve({ task_key: 't', attempts: a }))),
    );
    tries.watch('r', 't', { attempts: 2, executions: 1, lostExecutions: 0 });
    answer = [attempt(1), attempt(2), attempt(3)];
    tries.watch('r', 't', { attempts: 3, executions: 1, lostExecutions: 0 });
    await flush();
    release!([attempt(9)]);
    await flush();
    expect(tries.list.map((a) => a.attempt)).toEqual([1, 2, 3]);
  });

  it('drops an answer still to come once stopped, and asks again on a later watch', async () => {
    const tries = new AttemptsLoader();
    const two = { attempts: 2, executions: 1, lostExecutions: 0 };
    tries.watch('r', 't', two);
    tries.stop();
    await flush();
    expect(tries.list).toEqual([]);
    tries.watch('r', 't', two);
    await flush();
    expect(calls).toEqual(['r/t', 'r/t']);
    expect(tries.list.map((a) => a.attempt)).toEqual([1, 2]);
  });

  it('asks again after a failure, on the next watch or a retry, and keeps the list it had', async () => {
    const tries = new AttemptsLoader();
    const two = { attempts: 2, executions: 1, lostExecutions: 0 };
    tries.watch('r', 't', two);
    await flush();
    expect(tries.list.map((a) => a.attempt)).toEqual([1, 2]);
    // A refresh fails: the error is said and the list it had is kept.
    answer = 'unavailable';
    tries.watch('r', 't', { ...two, revision: 'b' });
    await flush();
    expect(tries.error).toBe('unavailable');
    expect(tries.list.map((a) => a.attempt)).toEqual([1, 2]);
    // The same counts ask again, as a failure is never kept as the answer.
    answer = [attempt(1), attempt(2), attempt(3)];
    tries.watch('r', 't', { ...two, revision: 'b' });
    await flush();
    expect(calls).toHaveLength(3);
    expect(tries.error).toBeNull();
    expect(tries.list.map((a) => a.attempt)).toEqual([1, 2, 3]);
    // Once answered, the same counts ask nothing.
    tries.watch('r', 't', { ...two, revision: 'b' });
    await flush();
    expect(calls).toHaveLength(3);
    // A retry asks again for what was last watched, failed or not.
    answer = 'unavailable';
    tries.watch('r', 't', { ...two, revision: 'c' });
    await flush();
    answer = [attempt(1)];
    tries.retry();
    await flush();
    expect(calls).toHaveLength(5);
    expect(tries.error).toBeNull();
    expect(tries.list.map((a) => a.attempt)).toEqual([1]);
  });

  it.each([
    ['other-run', 't'],
    ['r', 'other-task'],
  ])(
    'clears the previous task before loading %s/%s, even if the new ask fails',
    async (runId, taskKey) => {
      const tries = new AttemptsLoader();
      const two = { attempts: 2, executions: 1, lostExecutions: 0 };
      tries.watch('r', 't', two);
      await flush();
      answer = 'old error';
      tries.watch('r', 't', { ...two, revision: 'b' });
      await flush();
      expect(tries.list).toHaveLength(2);
      expect(tries.error).toBe('old error');

      answer = 'new error';
      tries.watch(runId, taskKey, two);
      expect(tries.list).toEqual([]);
      expect(tries.error).toBeNull();
      expect(tries.listed).toBe(false);
      await flush();
      expect(tries.list).toEqual([]);
      expect(tries.error).toBe('new error');
      expect(tries.listed).toBe(true);
    },
  );

  it('clears the previous task when the new task needs no list, including its retry target', async () => {
    const tries = new AttemptsLoader();
    tries.watch('r', 't', { attempts: 2, executions: 1, lostExecutions: 0 });
    await flush();
    tries.watch('other-run', 't', { attempts: 1, executions: 1, lostExecutions: 0 });
    expect(tries.list).toEqual([]);
    expect(tries.error).toBeNull();
    expect(tries.listed).toBe(false);
    tries.retry();
    await flush();
    expect(calls).toEqual(['r/t']);
  });

  it.each(['r', 'other-run'])(
    'drops a pending answer when %s/t no longer needs a list',
    async (runId) => {
      let release!: (attempts: TaskAttempt[]) => void;
      const api = await import('#lib/api/index.js');
      vi.spyOn(api, 'getAttempts').mockImplementationOnce(
        () =>
          new Promise((resolve) => (release = (attempts) => resolve({ task_key: 't', attempts }))),
      );
      const tries = new AttemptsLoader();
      const two = { attempts: 2, executions: 1, lostExecutions: 0 };
      tries.watch('r', 't', two);
      tries.watch(runId, 't', { attempts: 1, executions: 1, lostExecutions: 0 });
      release([attempt(9)]);
      await flush();
      expect(tries.list).toEqual([]);
      expect(tries.listed).toBe(false);
      tries.watch(runId, 't', two);
      await flush();
      expect(tries.list.map((a) => a.attempt)).toEqual([1, 2]);
    },
  );

  it('refreshes a late spot warning even when no task field or count changes', async () => {
    const tries = new AttemptsLoader();
    const counts = { attempts: 1, executions: 2, lostExecutions: 1, revision: 'done' };
    const lost = {
      execution_id: 'first-host',
      ordinal: 1,
      ended: true,
      final_execution: false,
      interruption: 'host_lost',
    };
    answer = [{ ...attempt(1), executions: [lost] }];
    tries.watch('r', 't', counts);
    await flush();
    expect(tries.list[0].executions?.[0].interruption).toBe('host_lost');
    answer = [
      {
        ...attempt(1),
        executions: [{ ...lost, interruption: 'spot_reclaimed', spot_warned_at: 10 }],
      },
    ];
    await vi.advanceTimersByTimeAsync(5_000);
    expect(tries.list[0].executions?.[0].interruption).toBe('spot_reclaimed');
    expect(tries.list[0].executions?.[0].spot_warned_at).toBe(10);
    tries.stop();
    await vi.advanceTimersByTimeAsync(10_000);
    expect(calls).toEqual(['r/t', 'r/t']);
  });

  it('keeps the last list on a background failure and recovers on a later poll', async () => {
    const tries = new AttemptsLoader();
    tries.watch('r', 't', { attempts: 2, executions: 1, lostExecutions: 0 });
    await flush();
    answer = 'unavailable';
    await vi.advanceTimersByTimeAsync(5_000);
    expect(tries.error).toBe('unavailable');
    expect(tries.list).toHaveLength(2);
    answer = [attempt(3)];
    await vi.advanceTimersByTimeAsync(5_000);
    expect(tries.error).toBeNull();
    expect(tries.list.map((a) => a.attempt)).toEqual([3]);
  });

  it('stops refreshing when a different task needs no list', async () => {
    const tries = new AttemptsLoader();
    tries.watch('r', 't', { attempts: 2, executions: 1, lostExecutions: 0 });
    await flush();
    tries.watch('other-run', 't', { attempts: 1, executions: 1, lostExecutions: 0 });
    await vi.advanceTimersByTimeAsync(10_000);
    expect(tries.list).toEqual([]);
    expect(calls).toEqual(['r/t']);
  });

  it('says why the attempts could not be loaded', async () => {
    answer = 'unavailable';
    const tries = new AttemptsLoader();
    tries.watch('r', 't', { attempts: 2, executions: 1, lostExecutions: 0 });
    await flush();
    expect(tries.error).toBe('unavailable');
    expect(tries.listed).toBe(true);
  });
});
