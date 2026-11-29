//! Why a failed run failed, in plain words ([`failure_summary`]).

use biffix_api::{FailureItem, FailureSummary, Task};
use biffix_core::event::{EventData, Kind};
use biffix_core::failure::FailureReport;
use biffix_core::ids::RunId;
use std::time::Duration;

use crate::error::ServiceError;
use crate::runs::logs::{log_lines, project_task_log_group};
use crate::store::RunDetailView;
use crate::AppState;

/// Failed steps a failure summary explains, and log lines it shows for each.
const SUMMARY_STEPS: usize = 3;

const SUMMARY_LOG_LINES: i32 = 20;

/// How much of a Snakemake job's log a failure summary reads to find the step's own last lines
/// above its Snakemake's failure epilogue, and its command's failure in it
/// ([`biffix_core::failure::snakemake_job_log`]).
const SNAKEMAKE_JOB_SCAN_LINES: i32 = 200;

/// The last lines of a log stream, oldest first; empty when there is none or it cannot be read (a
/// summary without its log is still worth showing). `project_group` as for [`log_lines`].
async fn log_tail(
    state: &AppState,
    project_group: Option<&str>,
    stream: Option<&str>,
) -> Vec<String> {
    log_lines(state, project_group, stream, SUMMARY_LOG_LINES).await
}

/// The run's failure.txt, the end of its engine's output the coordinator wrote when the engine
/// (or a step of its own) failed, from the run's own prefix in its project's bucket
/// ([`biffix_core::s3_layout::run_failure_report_key`]; the coordinator writes its logs there even
/// for a run with a shared output prefix, or a resume). `None` when the project has no bucket, or
/// the file is absent, blank, or cannot be read in time (logged at warn, except absent).
async fn failure_report(state: &AppState, bucket: &str, rid: &RunId) -> Option<FailureReport> {
    use crate::aws::objects::{read_capped, CappedReadError};
    if bucket.is_empty() {
        return None;
    }
    let uri =
        format!("s3://{bucket}/{}", biffix_core::s3_layout::run_failure_report_key(rid.as_str()));
    let read =
        read_capped(&*state.cloud, &uri, FAILURE_REPORT_BYTES, FAILURE_REPORT_READ_TIMEOUT).await;
    let body = match read {
        Ok(body) => body,
        Err(CappedReadError::Failed(crate::aws::AwsError::NotFound)) => return None,
        Err(e) => {
            tracing::warn!(%uri, "failure_summary: the run's failure.txt is not shown: {e}");
            return None;
        }
    };
    biffix_core::failure::parse_failure_report(&String::from_utf8_lossy(&body.bytes))
}

/// `lines` (the end of the engine's output, or of the coordinator's log) under a failure.txt's
/// `headline`, when it is shown.
fn under_headline(headline: Option<String>, lines: Vec<String>) -> Vec<String> {
    headline.into_iter().chain(lines).collect()
}

/// What [`SNAKEMAKE_JOB_SCAN_LINES`] of a Snakemake job's log's end say about its step: its own
/// last lines, cut above the job's own Snakemake's failure epilogue (which otherwise fills the
/// whole tail), and its command's failure from that epilogue.
async fn snakemake_job_log(
    state: &AppState,
    project_group: Option<&str>,
    stream: Option<&str>,
) -> biffix_core::failure::SnakemakeJobLog {
    let lines = log_lines(state, project_group, stream, SNAKEMAKE_JOB_SCAN_LINES).await;
    biffix_core::failure::snakemake_job_log(&lines, SUMMARY_LOG_LINES as usize)
}

/// Lines of a run's failure.txt an engine failure's summary shows.
const ENGINE_REPORT_LINES: usize = 50;
/// The most of failure.txt that is read. The coordinator quotes at most 64 KiB of the engine's
/// output, but decodes it with replacement characters (3 bytes each in UTF-8), so a file of
/// undecodable output can reach about 192 KiB; a read from the start must not cut its end.
const FAILURE_REPORT_BYTES: u64 = 256 * 1024;
const FAILURE_REPORT_READ_TIMEOUT: Duration = Duration::from_secs(3);

/// How long after a run's end its coordinator's own end is still awaited (`pending`): an engine
/// that reports the run failed (Nextflow at flow completion) does so before its coordinator has
/// uploaded the engine's last lines and Batch has reported the job's stop.
const SETTLE_WINDOW_SECS: f64 = biffix_api::FAILURE_SUMMARY_SETTLE_SECS as f64;

/// The exit code Snakemake's AWS Batch job exits with when its rule fails, whatever the rule's
/// command exited with.
const SNAKEMAKE_FAILED_JOB_EXIT: i64 = 1;

/// Failed tasks a failure summary reads per store page.
const FAILED_TASK_PAGE: i64 = 1000;

/// Order failed tasks earliest-finished first (unfinished last), ties by task key.
fn earliest_first(a: &Task, b: &Task) -> std::cmp::Ordering {
    a.finished_at
        .unwrap_or(f64::MAX)
        .total_cmp(&b.finished_at.unwrap_or(f64::MAX))
        .then_with(|| a.task_key.as_str().cmp(b.task_key.as_str()))
}

/// The run's first [`SUMMARY_STEPS`] failed tasks by [`earliest_first`], and how many failed in
/// all. The store has no finish-time order, so this pages through every failed task (in key order)
/// keeping the earliest seen so far — a key-ordered first page alone could miss the first failure.
async fn earliest_failed_tasks(
    state: &AppState,
    rid: &RunId,
) -> Result<(Vec<Task>, i64), ServiceError> {
    let now = biffix_core::clock::epoch_secs();
    let mut earliest: Vec<Task> = Vec::new();
    let mut offset = 0;
    loop {
        let query = crate::runs::task_page::TaskQuery {
            state: crate::runs::task_page::TaskStateFilter::Failed,
            offset,
            limit: FAILED_TASK_PAGE,
            ..Default::default()
        };
        let page =
            state.store.list_tasks(rid, &query, now).await.map_err(ServiceError::status_only)?;
        let read = page.tasks.len() as i64;
        earliest.extend(page.tasks);
        earliest.sort_by(earliest_first);
        earliest.truncate(SUMMARY_STEPS);
        offset += read;
        if read == 0 || offset >= page.total {
            return Ok((earliest, page.total));
        }
    }
}

/// Who to ask about `run`: its workflow version's `catalog.contact`, else the site's support
/// contact. A display nicety: a version or settings read that fails is logged and reads as none.
async fn support_contact(
    state: &AppState,
    run: &RunDetailView,
) -> Option<biffix_api::SupportContact> {
    if let Some(version) = &run.run.workflow {
        match state.registry.get_version(version.as_str()).await {
            Ok(rec) => {
                if let Some(c) =
                    crate::register::catalog::frozen_catalog(&rec.version.form_schema).contact
                {
                    return Some(c.into());
                }
            }
            Err(crate::store::StoreError::NotFound) => {}
            Err(e) => {
                tracing::warn!(error = %e, "failure_summary: reading the run's version failed");
            }
        }
    }
    match state.settings.get_settings().await {
        Ok(settings) => settings.support,
        Err(e) => {
            tracing::warn!(error = %e, "failure_summary: reading the site settings failed");
            None
        }
    }
}

/// The reason (and stage) the control plane recorded when it failed the run before it launched (a
/// `run_failed` carrying a reason). `None` otherwise, or when it cannot be read.
async fn control_plane_failure(state: &AppState, rid: &RunId) -> Option<(String, Option<String>)> {
    let ev = match state.store.run_event(rid, &Kind::RunFailed).await {
        Ok(ev) => ev?,
        Err(e) => {
            tracing::warn!(error = %e, "failure_summary: reading the run's run_failed failed");
            return None;
        }
    };
    match ev.data {
        EventData::RunFailed { reason, stage } => reason.map(|r| (r, stage)),
        _ => None,
    }
}

/// Why `run` failed, in plain words (`GET /runs/{id}/failure-summary`): its first failed steps
/// (earliest first), each with its cause, what to try, and the end of its log; or the control
/// plane's or the workflow engine's own failure when no step failed (with the end of the engine's
/// output from the run's failure.txt, else of the coordinator's log), `pending` while that may
/// still change. Empty for a run that did not fail.
pub(crate) async fn failure_summary(
    state: &AppState,
    run: &RunDetailView,
) -> Result<FailureSummary, ServiceError> {
    use biffix_core::failure::{
        diagnose, diagnose_coordinator_stop, diagnose_engine, diagnose_setup_step, FailedAttempt,
        FailureCause, TryAgain,
    };

    let rid = &run.run.run_id;
    if run.run.state != biffix_core::state::RunState::Failed.as_str() {
        return Ok(FailureSummary {
            failed_steps: 0,
            items: vec![],
            support: None,
            pending: false,
        });
    }
    let support = support_contact(state, run).await;
    // The submit path's own resume check (what `GET /runs/{id}` serves as `resumable`): a cause
    // that would resume re-runs instead when this run cannot be resumed.
    let projects = state.projects.current().await;
    let resumable = crate::runs::submit::resume::resumable_now(run, &projects).is_ok();
    let try_again = |cause: FailureCause| {
        match cause.try_again() {
            TryAgain::Resume if !resumable => TryAgain::Rerun,
            mode => mode,
        }
        .as_str()
        .to_string()
    };
    let (failed, failed_steps) = earliest_failed_tasks(state, rid).await?;
    let task_group = project_task_log_group(&projects, run);
    // An unknown engine is Snakemake's, as the rest of the backend reads it.
    let snakemake = run
        .run
        .engine
        .as_deref()
        .is_none_or(|e| e == biffix_workflow::engines::Engine::Snakemake.as_str());
    let engine = if snakemake {
        biffix_workflow::engines::Engine::Snakemake
    } else {
        biffix_workflow::engines::Engine::Nextflow
    };
    let keys: Vec<String> = failed.iter().map(|t| t.task_key.as_str().to_string()).collect();
    // Which sample each failed step was is a display nicety: a read that fails is logged and the
    // items name no sample, rather than failing the whole summary.
    let mut samples = match state.store.task_samples(rid, &keys).await {
        Ok(samples) => samples,
        Err(e) => {
            tracing::warn!(error = %e, "failure_summary: reading the failed steps' samples failed");
            Default::default()
        }
    };

    let mut items = Vec::new();
    for task in &failed {
        let attempts = state
            .store
            .get_attempts(rid, &task.task_key)
            .await
            .map_err(ServiceError::status_only)?;
        let mut recorded: Vec<FailedAttempt> = if attempts.is_empty() {
            // No Batch attempt recorded (a local rule): what the task itself says.
            vec![FailedAttempt {
                exit_code: task.exit_code,
                termination_category: task.termination_category.clone(),
                ..Default::default()
            }]
        } else {
            attempts
                .iter()
                .map(|a| {
                    // The attempt the workflow engine failed although its job did not (an engine
                    // verdict, on the task's display attempt): what the engine said is its ending,
                    // so its category and reason stand in for the ones a failed job carries.
                    let rejected = task.verdict_reason.is_some()
                        && task.batch_job_id.as_ref() == Some(&a.batch_job_id);
                    FailedAttempt {
                        exit_code: a.exit_code,
                        termination_category: a.termination_category.clone().or_else(|| {
                            rejected.then(|| task.termination_category.clone()).flatten()
                        }),
                        status_reason: if rejected {
                            task.verdict_reason.clone()
                        } else {
                            a.status_reason.clone()
                        },
                        // The attempt's end: a warning on its host, or its last execution's own
                        // account of a reclaimed spot host (the registry's lifecycle included).
                        spot_warned: a.spot_warned_at.is_some()
                            || ended_by_spot_reclaim(&a.executions),
                    }
                })
                .collect()
        };
        let stream =
            attempts.last().and_then(|a| a.log_stream.clone()).or_else(|| task.log_stream.clone());
        // A Snakemake job's log is its step's output wrapped in the job's own Snakemake run, whose
        // failure epilogue would be all a plain tail shows (an OOM-killed job included: its log is
        // its own, not the coordinator's): show the step's lines above it, then the epilogue's
        // line naming its command's failure. That line's exit status is the step's own: the job
        // exits 1 whatever its command did, so it replaces the last attempt's 1 (or none). The
        // cause is read from the step's lines alone, never the command text the error quotes.
        let (tail, step_lines) = if snakemake {
            let log = snakemake_job_log(state, task_group.as_deref(), stream.as_deref()).await;
            if let (Some(code), Some(last)) = (log.step_exit_code, recorded.last_mut()) {
                if last.exit_code.is_none_or(|c| c == SNAKEMAKE_FAILED_JOB_EXIT) {
                    last.exit_code = Some(code);
                }
            }
            (log.tail(SUMMARY_LOG_LINES as usize), log.step_lines)
        } else {
            let tail = log_tail(state, task_group.as_deref(), stream.as_deref()).await;
            (tail.clone(), tail)
        };
        let d = diagnose(&recorded, &step_lines);
        let reason = recorded.last().and_then(|a| a.status_reason.clone());
        items.push(FailureItem {
            // The last attempt's (the task's own when no Batch attempt was recorded).
            exit_code: recorded.last().and_then(|a| a.exit_code),
            batch_job_id: attempts
                .last()
                .map(|a| a.batch_job_id.clone())
                .or_else(|| task.batch_job_id.clone()),
            task_key: Some(task.task_key.clone()),
            // The step's rule or process, from its key when no group was recorded (never the
            // key itself: a Snakemake key carries its wildcard values).
            step: crate::runs::provenance::task_group(task, Some(engine)),
            cause: d.cause.as_str().to_string(),
            sample: samples.remove(task.task_key.as_str()),
            try_again: try_again(d.cause),
            message: d.message,
            advice: d.advice,
            attempts: task.attempts.max(recorded.len() as i64),
            lost_executions: attempts
                .iter()
                .flat_map(|a| &a.executions)
                .filter(|x| x.interruption.is_some())
                .count() as i64,
            log_tail: tail,
            reason,
            stage: None,
        });
    }
    if items.is_empty() {
        // Failed before it launched: the control plane's reason, and at which step.
        if let Some((reason, stage)) = control_plane_failure(state, rid).await {
            let (step, advice) =
                if stage.as_deref() == Some(biffix_core::event::FAILURE_STAGE_IMAGE_PREPARATION) {
                    (
                    "image preparation",
                    "Fix the image reference or its registry, or rebuild it from the workflow's \
                     page, then submit again.",
                )
                } else {
                    // `launch`, and any stage this build does not know (or none).
                    (
                    "launch",
                    "The run could not be launched; check the deploy and the workflow version's \
                     engine runtime, then submit again.",
                )
                };
            items.push(FailureItem {
                exit_code: None,
                batch_job_id: None,
                task_key: None,
                step: step.into(),
                cause: FailureCause::LaunchFailed.as_str().into(),
                sample: None,
                // Nothing ran, so there is nothing to resume.
                try_again: TryAgain::Rerun.as_str().into(),
                message: reason.clone(),
                advice: advice.into(),
                attempts: 0,
                lost_executions: 0,
                log_tail: vec![],
                reason: Some(reason),
                // The recorded stage as is (an open value), `launch` when none was recorded.
                stage: Some(
                    stage.unwrap_or_else(|| biffix_core::event::FAILURE_STAGE_LAUNCH.to_string()),
                ),
            });
            return Ok(FailureSummary { failed_steps, items, support, pending: false });
        }
        // The coordinator's executions (a display nicety: a read that fails is logged, and none are
        // counted).
        let coordinator_job =
            run.coordinator_job_id.as_ref().map(biffix_core::ids::CoordinatorJobId::as_str);
        let executions = match state.store.run_executions(rid, coordinator_job).await {
            Ok(executions) => executions.coordinator,
            Err(e) => {
                tracing::warn!(error = %e, "failure_summary: reading the coordinator's executions failed");
                vec![]
            }
        };
        // Batch's account of the coordinator's stop outranks its output (which a coordinator that
        // never started does not have). Coordinators always log to the shared group. A single-job
        // run's job may be on spot, where AWS says only that the host terminated: its last
        // execution says whether that was a reclaim, as for a step.
        let stop = &FailedAttempt {
            spot_warned: run.coordinator_stop.spot_warned || ended_by_spot_reclaim(&executions),
            ..run.coordinator_stop.clone()
        };
        let batch = diagnose_coordinator_stop(stop);
        // A coordinator that ran its exit steps wrote this attempt's failure.txt (and removed an
        // earlier attempt's): one that exited by itself, or whose engine the kernel killed for
        // memory. One that never started, or whose machine went away (spot or not), did not, so
        // any failure.txt there is another attempt's.
        let report = if batch.as_ref().is_none_or(|d| d.cause == FailureCause::OutOfMemory) {
            failure_report(state, &projects.for_run(run).bucket, rid).await
        } else {
            None
        };
        let log = || log_tail(state, None, run.coordinator_log_stream.as_deref());
        // The engine's own last lines (failure.txt), without the coordinator's post-engine lines
        // that end its log; the log when there is no file, or the file quotes no output. A file
        // that names a step of the coordinator's own keeps that headline in view above them.
        let (tail, output, label) = match report {
            Some(report) => {
                let label = report.label().map(str::to_string);
                if report.lines.is_empty() {
                    let output = log().await;
                    (under_headline(Some(report.headline), output.clone()), output, label)
                } else {
                    let keep = ENGINE_REPORT_LINES - usize::from(label.is_some());
                    let skip = report.lines.len().saturating_sub(keep);
                    let output: Vec<String> = report.lines.into_iter().skip(skip).collect();
                    let headline = label.is_some().then_some(report.headline);
                    (under_headline(headline, output.clone()), output, label)
                }
            }
            None => {
                let output = log().await;
                (output.clone(), output, None)
            }
        };
        let d = match (batch, label) {
            (Some(d), _) => d,
            // Its output is the step's own trouble, not the workflow's inputs or options.
            (None, Some(label)) => diagnose_setup_step(&label),
            (None, None) => diagnose_engine(&output),
        };
        items.push(FailureItem {
            exit_code: stop.exit_code,
            batch_job_id: None,
            task_key: None,
            step: "workflow engine".into(),
            cause: d.cause.as_str().to_string(),
            sample: None,
            try_again: try_again(d.cause),
            message: d.message,
            advice: d.advice,
            attempts: 1,
            lost_executions: executions.iter().filter(|x| x.interruption.is_some()).count() as i64,
            log_tail: tail,
            reason: stop.status_reason.clone(),
            stage: None,
        });
        // Batch has said nothing yet about how the coordinator stopped, shortly after the run
        // ended: the engine reported the failure first, and its last lines may not be in yet. The
        // window keeps a run whose stop facts never arrive (or predate them) from waiting forever,
        // and an end time ahead of this clock (the producer's) never waits.
        let now = biffix_core::clock::epoch_secs();
        let pending = stop.exit_code.is_none()
            && stop.status_reason.is_none()
            && stop.termination_category.is_none()
            && run
                .run
                .completed_at
                .is_some_and(|at| (0.0..SETTLE_WINDOW_SECS).contains(&(now - at)));
        return Ok(FailureSummary { failed_steps, items, support, pending });
    }
    Ok(FailureSummary { failed_steps, items, support, pending: false })
}

/// Whether a job's last execution (of `executions`, in order) ended with its spot host reclaimed,
/// by the rule `JobExecution.interruption` uses.
fn ended_by_spot_reclaim(executions: &[biffix_api::JobExecution]) -> bool {
    executions.last().and_then(|x| x.interruption.as_deref())
        == Some(crate::runs::executions::SPOT_RECLAIMED)
}
