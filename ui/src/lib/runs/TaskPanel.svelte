<script lang="ts">
  import { getTaskLogs } from '#lib/api/index.js';
  import { attemptLabel, executionLabel } from '#lib/runs/attempts.js';
  import LogStream from '#lib/components/LogStream.svelte';
  import { AttemptsLoader } from '#lib/runs/attemptsLoader.svelte.js';
  import { onDestroy } from 'svelte';

  // The expanded panel under a task row: its logs, plus — when the task ran more than once (e.g. a
  // spot reclaim then a retry) — a picker to read any attempt's logs, not just the one that won,
  // and, when AWS Batch ran the attempt more than once (after losing a host), its runs: each one's
  // host, time, ending and cost, and a picker for its own log.
  interface Props {
    runId: string;
    taskKey: string;
    /** The task's attempt count; the picker is fetched only when there is more than one. */
    attempts: number;
    /** Whether the task is still in flight — drives live-tail polling of the display attempt. */
    active?: boolean;
    /**
     * The display attempt's runs on a host (`Task.executions`) and how many lost theirs: the list
     * is fetched for these too, so one attempt Batch ran twice still shows its runs.
     */
    executions?: number;
    lostExecutions?: number;
    /** The task row's revision (`taskRevision`): the list is asked for again when it changes. */
    revision?: string;
  }
  let {
    runId,
    taskKey,
    attempts,
    active = false,
    executions = 0,
    lostExecutions = 0,
    revision,
  }: Props = $props();
  // The task's attempts, asked for again whenever a count changes (a new attempt, or a lost run's
  // replacement) or the task's revision does (a run ended, or its start or cost came in), so the
  // pickers and the display attempt follow the task.
  const tries = new AttemptsLoader();
  $effect(() => tries.watch(runId, taskKey, { attempts, executions, lostExecutions, revision }));
  onDestroy(() => tries.stop());
  const wantList = $derived(AttemptsLoader.wanted({ attempts, executions, lostExecutions }));
  const list = $derived(tries.list);
  const error = $derived(tries.error);
  const listed = $derived(tries.listed);
  // The picked attempt's job id; undefined ⇒ the display attempt (what the task row summarizes).
  let selected = $state<string | undefined>(undefined);

  const displayJob = $derived(list.find((a) => a.display)?.batch_job_id);
  // The attempt whose logs show, named explicitly once known: when a retry moves the display
  // attempt, this changes and the viewer starts over on the new attempt's stream rather than
  // tailing the old one's cursor.
  const job = $derived(selected ?? displayJob);
  // Only the display attempt can still be running; an older attempt's stream is final.
  const jobIsDisplay = $derived(selected === undefined || selected === displayJob);
  // With several attempts, wait for the list so the viewer opens once, on the right attempt.
  const ready = $derived(!wantList || listed);
  // The shown attempt's runs, when there is more than one or its only one lost its host.
  const shown = $derived(list.find((a) => a.batch_job_id === job));
  const runs = $derived(
    (shown?.executions ?? []).length > 1 || (shown?.executions ?? []).some((x) => x.interruption)
      ? (shown?.executions ?? [])
      : [],
  );
  // The picked run's id; undefined ⇒ the attempt's own log (its last run's). Reset when the
  // attempt changes.
  let pickedRun = $state<string | undefined>(undefined);
  $effect(() => {
    void job;
    pickedRun = undefined;
  });
  // The run whose log shows: the picked one, else the attempt's last. A Batch replacement keeps the
  // attempt (its job id), so when it becomes the last run this changes and the viewer starts over
  // on its stream rather than keeping the replaced run's lines and cursor.
  const shownRun = $derived(
    pickedRun ?? shown?.executions?.find((x) => x.final_execution)?.execution_id,
  );
  // Only the attempt's last run can still be running.
  const runIsLast = $derived(
    pickedRun === undefined || runs.find((x) => x.execution_id === pickedRun)?.final_execution,
  );
</script>

{#if list.length > 1}
  <!-- Toggle buttons (aria-pressed): each is its own tab stop, Enter/Space picks it. -->
  <div class="picker" role="group" aria-label="Attempts">
    {#each list as a (a.batch_job_id)}
      <button
        class="attempt {a.state}"
        aria-pressed={a.batch_job_id === job}
        title={a.status_reason ?? a.batch_job_id}
        onclick={() => (selected = a.display ? undefined : a.batch_job_id)}
      >
        {attemptLabel(a)}{a.display ? ' ✓' : ''}
      </button>
    {/each}
  </div>
{/if}
{#if error}
  <!-- Said beside a picker already shown too: it then holds the list from before the failure. -->
  <p class="hint">
    Couldn't load attempts: {error}
    <button class="retry" onclick={() => tries.retry()}>Retry</button>
  </p>
{/if}

{#if runs.length > 0}
  <!-- The attempt's runs on a host: each is a toggle for its own log, as the attempt picker. -->
  <div class="picker" role="group" aria-label="Runs on a host">
    {#each runs as x (x.execution_id)}
      <button
        class="attempt"
        class:lost={x.interruption}
        aria-pressed={pickedRun === undefined ? x.final_execution : x.execution_id === pickedRun}
        title={x.status_reason ?? x.execution_id}
        onclick={() => (pickedRun = x.final_execution ? undefined : x.execution_id)}
      >
        {executionLabel(x)}
      </button>
    {/each}
  </div>
{/if}

{#if ready}
  {#key `${job}|${shownRun}`}
    <LogStream
      fetchPage={(opts) => getTaskLogs(runId, taskKey, { ...opts, job, execution: pickedRun })}
      active={active && jobIsDisplay && !!runIsLast}
    />
  {/key}
{/if}

<style>
  .picker {
    display: flex;
    flex-wrap: wrap;
    gap: 0.35rem;
    margin: 0.35rem 0 0.25rem;
  }
  .retry {
    font-size: 0.72rem;
    padding: 0.05rem 0.4rem;
    margin-left: 0.35rem;
    border: 1px solid var(--border);
    border-radius: 0.35rem;
    background: none;
    color: inherit;
    cursor: pointer;
  }
  .attempt {
    font-size: 0.72rem;
    padding: 0.15rem 0.5rem;
    border: 1px solid var(--border);
    border-radius: 0.35rem;
    background: none;
    color: var(--text-muted);
    cursor: pointer;
  }
  .attempt[aria-pressed='true'] {
    color: inherit;
    border-color: #4a7cf5;
  }
  .attempt.failed,
  .attempt.lost {
    border-style: dashed;
  }
  .hint {
    margin: 0.25rem 0;
  }
</style>
