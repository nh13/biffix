import type { Host, JobExecution, RunInterruptions, TaskAttempt } from '#lib/api/index.js';
import { fmtBytes, fmtWallTime, plural } from '#lib/util/format.js';
import { jobCostText } from '#lib/runs/cost.js';

/**
 * Why an attempt ended, as one lowercase cause ranked the way the server's failure diagnosis ranks
 * it (`biffix_core::failure::diagnose`): out of memory first, then a spot reclaim (EC2 warned that
 * its spot host would be reclaimed, or Batch says `spot`), then Batch's own category. A try warned
 * of a reclaim may still have run out of memory first; a host Batch saw terminate after a warning
 * was reclaimed. The Expert view's `terminationLabel` and the Lab view's try lines both word this
 * one answer, so they never disagree. Null when nothing is known.
 */
export function attemptEnding(t: {
  spot_warned_at?: number | null;
  termination_category?: string | null;
}): string | null {
  const category = t.termination_category?.toLowerCase() || null;
  if (category === 'oom') return 'oom';
  if (t.spot_warned_at != null || category === 'spot') return 'spot';
  return category;
}

/**
 * Why an attempt ended, for display (`attemptEnding`): `spot reclaim` for a reclaimed spot host,
 * `no result reported (run ended)` for a task left open when its run ended (shown failed, though it
 * never reported a failure), else Batch's category in words (`host terminated`).
 */
export function terminationLabel(t: {
  spot_warned_at?: number | null;
  termination_category?: string | null;
}): string | undefined {
  const ending = attemptEnding(t);
  if (ending === 'spot') return 'spot reclaim';
  if (ending === 'run_ended') return 'no result reported (run ended)';
  return ending?.replaceAll('_', ' ');
}

/**
 * Why the workflow engine failed a task whose AWS Batch job did not fail (e.g. it did not write its
 * declared outputs), for display; undefined when it did not.
 */
export function verdictLabel(t: { verdict_reason?: string | null }): string | undefined {
  const reason = t.verdict_reason?.trim();
  return reason ? `Failed by the workflow engine: ${reason}` : undefined;
}

/** An EC2 lifecycle for display: `spot`, `on-demand`, `capacity-block`… */
export function lifecycleLabel(lifecycle?: string | null): string | undefined {
  return lifecycle?.replaceAll('_', '-');
}

/** A host's capacity for display (`lifecycleLabel`). */
export function capacityLabel(host?: Host | null): string | undefined {
  return lifecycleLabel(host?.capacity);
}

/** A host's type and AZ, e.g. `c8g.16xlarge us-east-1b`; undefined when neither is known. */
export function hostLabel(host?: Host | null): string | undefined {
  const parts = [host?.instance_type, host?.availability_zone].filter(Boolean);
  return parts.length > 0 ? parts.join(' ') : undefined;
}

/**
 * vCPUs and memory (MiB) for display, e.g. `4 vCPU · 29 GiB`, with memory in `fmtBytes`'s binary
 * units; just the part known when only one is, and undefined when neither is. `separator` joins the
 * two (the attempt picker, itself `·`-separated, uses `, `).
 */
export function resourcesLabel(
  vcpus?: number | null,
  memoryMib?: number | null,
  separator = ' · ',
): string | undefined {
  const parts: string[] = [];
  if (vcpus != null) parts.push(`${Number(vcpus.toFixed(2))} vCPU`);
  if (memoryMib != null) parts.push(fmtBytes(memoryMib * 1024 * 1024));
  return parts.length > 0 ? parts.join(separator) : undefined;
}

/**
 * What a task's Batch job asked for (not what its host has), as `resourcesLabel`; undefined when
 * unknown (e.g. a run recorded before biffix kept the request).
 */
export function requestedLabel(t: {
  requested_vcpus?: number | null;
  requested_memory_mib?: number | null;
}): string | undefined {
  return resourcesLabel(t.requested_vcpus, t.requested_memory_mib);
}

/** What a host can hold (its ECS-registered vCPUs and memory), as `resourcesLabel`. */
export function hostCapacityLabel(host?: Host | null): string | undefined {
  return resourcesLabel(host?.registered_vcpus, host?.registered_memory_mib);
}

/**
 * A one-line summary of an attempt for the attempt picker, e.g.
 * `attempt 1 · failed · spot reclaim · exit 137 · requested 4 vCPU, 8.0 GiB · c8g.16xlarge us-east-1b
 * · spot · 12m`.
 * Parts that are unknown are left out.
 */
export function attemptLabel(a: TaskAttempt): string {
  const parts = [a.attempt != null ? `attempt ${a.attempt}` : 'attempt ?', a.state];
  const ending = terminationLabel(a);
  if (ending) parts.push(ending);
  if (a.exit_code != null) parts.push(`exit ${a.exit_code}`);
  const requested = resourcesLabel(a.requested_vcpus, a.requested_memory_mib, ', ');
  if (requested) parts.push(`requested ${requested}`);
  const host = hostLabel(a.host);
  if (host) parts.push(host);
  const capacity = capacityLabel(a.host);
  if (capacity) parts.push(capacity);
  if (a.started_at != null) parts.push(fmtWallTime(a.started_at, a.finished_at));
  const runs = executionsNote(a.executions);
  if (runs) parts.push(runs);
  if (a.awaiting_host) parts.push('waiting for a new host');
  if (a.cost) parts.push(jobCostText(a.cost.usd));
  return parts.join(' · ');
}

/**
 * How an execution lost its host, for display: `spot reclaim` or `host lost`. Open, as the API
 * says: a value it does not know reads as `host lost`. Undefined for one that did not lose it.
 */
export function interruptionLabel(x: { interruption?: string | null }): string | undefined {
  if (!x.interruption) return undefined;
  return x.interruption === 'spot_reclaimed' ? 'spot reclaim' : 'host lost';
}

/**
 * An attempt's executions in a few words, when AWS Batch ran its job more than once or lost the
 * host of its only run: `2 runs, 1 lost with its host`. Undefined otherwise (one run that kept its
 * host is the attempt itself), and for a run recorded before executions were.
 */
export function executionsNote(executions?: readonly JobExecution[] | null): string | undefined {
  const list = executions ?? [];
  return runsWords(list.length, list.filter((x) => x.interruption).length);
}

/** `runs` runs on a host, `lost` of them lost with their host: `2 runs, 1 lost with its host`.
 * Undefined for one run that kept its host (or none). */
function runsWords(runs: number, lost: number): string | undefined {
  if (runs <= 1 && lost === 0) return undefined;
  const words = plural(runs, 'run');
  return lost === 0
    ? words
    : `${words}, ${lost} lost with ${lost === 1 ? 'its host' : 'their hosts'}`;
}

/**
 * A task's display attempt's runs in a few words, for its job pane, when AWS Batch ran it more than
 * once or lost the host of its only run: `2 runs, 1 lost with its host · 11 min lost, 2 min
 * waiting for a host`. From the task's counts and its span's split; undefined otherwise.
 */
export function taskExecutionsNote(t: {
  executions?: number;
  lost_executions?: number;
  lost_seconds?: number | null;
  wait_seconds?: number | null;
}): string | undefined {
  const runs = runsWords(t.executions ?? 0, t.lost_executions ?? 0);
  if (!runs) return undefined;
  const parts = [runs];
  const mins = (secs?: number | null) =>
    secs == null || secs <= 0
      ? null
      : secs < 60
        ? 'under a minute'
        : `${Math.round(secs / 60)} min`;
  const lostTime = mins(t.lost_seconds);
  const waitTime = mins(t.wait_seconds);
  const time = [lostTime && `${lostTime} lost`, waitTime && `${waitTime} waiting for a host`]
    .filter(Boolean)
    .join(', ');
  if (time) parts.push(time);
  return parts.join(' · ');
}

/**
 * One execution as a line for an attempt's execution list, e.g.
 * `run 1 · spot reclaim · c6a.4xlarge us-east-1b · spot · 11m · ~$0.06`. Its start can be missing
 * (AWS reported only its end): then no time is given, and `start not reported` says why. A run that
 * has not ended says `running`.
 */
export function executionLabel(x: JobExecution): string {
  const parts = [`run ${x.ordinal}`];
  const lost = interruptionLabel(x);
  if (lost) parts.push(lost);
  else if (!x.ended) parts.push('running');
  if (x.exit_code != null) parts.push(`exit ${x.exit_code}`);
  const host = hostLabel(x.host);
  if (host) parts.push(host);
  const capacity = capacityLabel(x.host);
  if (capacity) parts.push(capacity);
  if (x.started_at != null) parts.push(fmtWallTime(x.started_at, x.stopped_at));
  else if (x.ended) parts.push('start not reported');
  if (x.cost) parts.push(jobCostText(x.cost.usd));
  return parts.join(' · ');
}

/**
 * The run's interruptions as one line, as `biffix runs show` words them:
 * `3 executions lost (2 spot reclaims, 1 host lost), 26 min lost`. No time is given when none is
 * known (AWS reported no start for any of them). Undefined when the run lost none.
 */
export function interruptionsLine(lost?: RunInterruptions | null): string | undefined {
  if (!lost || lost.lost_executions <= 0) return undefined;
  const hosts = Math.max(0, lost.lost_executions - lost.spot_reclaims);
  const why = [
    lost.spot_reclaims > 0 ? plural(lost.spot_reclaims, 'spot reclaim') : null,
    hosts > 0 ? plural(hosts, 'host lost', 'hosts lost') : null,
  ].filter(Boolean);
  const time =
    lost.lost_seconds <= 0
      ? ''
      : lost.lost_seconds < 60
        ? ', under a minute lost'
        : `, ${Math.round(lost.lost_seconds / 60)} min lost`;
  return `${plural(lost.lost_executions, 'execution')} lost${why.length ? ` (${why.join(', ')})` : ''}${time}`;
}

/** A human description of a cost estimate's price basis (`JobCost.price_source`). */
export function priceSourceLabel(source: string): string {
  switch (source) {
    case 'on_demand':
      return 'on-demand list price';
    case 'spot_history':
      return 'spot price history for the host type and AZ';
    case 'spot_at_on_demand':
      return 'spot, priced at on-demand (history unavailable; an upper bound)';
    case 'unknown_at_on_demand':
      return 'capacity type unknown, priced at on-demand';
    case 'mixed':
      return 'mixed (a job AWS Batch ran on hosts priced differently)';
    default:
      return source;
  }
}
