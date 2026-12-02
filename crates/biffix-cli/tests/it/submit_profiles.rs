//! `biffix runs submit --engine-profile`: the profiles a run requests are sent, a resume inherits
//! the ones the resumed run requested, and the pre-check counts a param a chosen profile provides
//! as given. Against a stub deployment, as the real binary.

use std::process::Output;
use std::sync::{Arc, Mutex};

use axum::extract::Path as UrlPath;
use axum::routing::get;
use axum::Json;
use serde_json::{json, Value};

use crate::common::{biffix, log_in, serve};

/// A Nextflow version whose `test` profile provides its required `input`.
const PROFILED: &str = "nfp:hash:0";
/// A Nextflow version that declares no profiles.
const PLAIN: &str = "nf:hash:0";
/// A Nextflow version whose profiles do not include `test`.
const NARROW: &str = "nfn:hash:0";
/// A Snakemake version (no profiles).
const SNAKEMAKE: &str = "sm:hash:0";
/// A version of an engine this CLI does not know, with `PROFILED`'s profiles.
const NEWER_ENGINE: &str = "ne:hash:0";

fn form(profiles: Option<Value>) -> Value {
    let mut form = json!({
        "fields": [{"name": "input", "widget": "s3_file", "required": true,
                    "is_output": false, "is_secret": false, "is_path_input": true}],
        "warnings": [],
    });
    if let Some(p) = profiles {
        form["profiles"] = p;
    }
    form
}

fn version(id: &str) -> Value {
    let profiles = match id {
        PROFILED | NEWER_ENGINE => Some(json!({"default": ["biffix"], "allowed": ["test", "fast"],
                                "provides": {"biffix": [], "test": ["input"], "fast": []}})),
        NARROW => Some(json!({"default": ["biffix"], "allowed": ["fast"]})),
        _ => None,
    };
    let engine = match id {
        SNAKEMAKE => "snakemake",
        NEWER_ENGINE => "newer-engine",
        _ => "nextflow",
    };
    json!({
        "id": id, "name": "wf", "project": "p", "image_digest": "", "engine": engine,
        "engine_version": "25.10.4", "git_sha": "abc", "queue_classes": [],
        "created_at_micros": 0, "source_content_hash": "hash", "entrypoint": "main.nf",
        "form_schema": form(profiles), "source": {"kind": "git"}, "build": 0,
        "registration_inputs": {"source_mode": "git", "cli_version": "0.0.0"},
    })
}

/// A finished run: `run-test` requested `test`, `run-fast-test` `fast` then `test`, `run-none`
/// requested none, and `run-unread` is one whose submit record the server could not read (no
/// `requested_profiles`).
fn run(id: &str) -> Option<Value> {
    let requested = match id {
        "run-test" => json!(["test"]),
        "run-fast-test" => json!(["fast", "test"]),
        "run-none" => json!([]),
        "run-unread" => Value::Null,
        _ => return None,
    };
    let mut detail = json!({
        "run_id": id, "state": "succeeded", "tasks_observed": 0, "tasks_succeeded": 0,
        "tasks_running": 0, "tasks_queued": 0, "tasks_failed": 0, "tasks_cached": 0,
        "outputs_total": 0, "outputs_reused": 0, "input_uris": [], "tasks": [],
        "params": {}, "dag": {"nodes": [], "edges": []},
    });
    if !requested.is_null() {
        detail["requested_profiles"] = requested;
    }
    Some(detail)
}

/// A deploy answering the five versions and four runs above, recording each submit's body. Its
/// `POST /runs` echoes the profiles requested as the backend records them (repeats dropped, for a
/// version with profiles).
async fn deployment() -> (String, Arc<Mutex<Vec<Value>>>) {
    deployment_echoing(true).await
}

/// [`deployment`], whose `POST /runs` echoes the requested profiles only when `echo` (without, as
/// a backend from before per-run profiles answers).
async fn deployment_echoing(echo: bool) -> (String, Arc<Mutex<Vec<Value>>>) {
    let submits = Arc::new(Mutex::new(Vec::new()));
    let on_post = submits.clone();
    let not_found = || (axum::http::StatusCode::NOT_FOUND, Json(json!({"error": "not found"})));
    let app = axum::Router::new()
        .route(
            "/workflows/{id}",
            get(move |UrlPath(id): UrlPath<String>| async move {
                if [PROFILED, PLAIN, NARROW, SNAKEMAKE, NEWER_ENGINE].contains(&id.as_str()) {
                    (axum::http::StatusCode::OK, Json(version(&id)))
                } else {
                    not_found()
                }
            }),
        )
        .route(
            "/runs/{id}",
            get(move |UrlPath(id): UrlPath<String>| async move {
                match run(&id) {
                    Some(detail) => (axum::http::StatusCode::OK, Json(detail)),
                    None => not_found(),
                }
            }),
        )
        .route("/experiments", get(|| async { Json(json!({"experiments": []})) }))
        .route(
            "/runs",
            axum::routing::post(move |Json(body): Json<Value>| async move {
                let mut answer = json!({"run_id": "run-new", "state": "submitted"});
                let id = body["workflow_version_id"].as_str().unwrap_or_default();
                if echo && [PROFILED, NARROW, NEWER_ENGINE].contains(&id) {
                    let mut requested: Vec<String> = Vec::new();
                    for n in body["profiles"].as_array().into_iter().flatten() {
                        let n = n.as_str().unwrap().trim().to_string();
                        if !n.is_empty() && !requested.contains(&n) {
                            requested.push(n);
                        }
                    }
                    answer["requested_profiles"] = json!(requested);
                }
                on_post.lock().unwrap().push(body);
                Json(answer)
            }),
        );
    (serve(app).await, submits)
}

/// `biffix runs submit <args>` against `base`.
async fn submit(base: &str, args: &[&str]) -> Output {
    let home = tempfile::tempdir().unwrap();
    log_in(home.path(), "default", base);
    let mut cmd = biffix(home.path());
    cmd.args(["--allow-insecure", "--url", base, "--output", "json", "runs", "submit"]).args(args);
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        tokio::process::Command::from(cmd).kill_on_drop(true).output(),
    )
    .await
    .unwrap()
    .unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// The one submit sent, asserting `out` succeeded.
#[track_caller]
fn sent(out: &Output, submits: &Mutex<Vec<Value>>) -> Value {
    assert!(out.status.success(), "{}", stderr(out));
    let submits = submits.lock().unwrap();
    assert_eq!(submits.len(), 1);
    submits[0].clone()
}

/// `out` refused as invalid input before anything was submitted; its stderr.
#[track_caller]
fn refused(out: &Output, submits: &Mutex<Vec<Value>>) -> String {
    let err = stderr(out);
    assert_eq!(out.status.code(), Some(6), "{err}");
    assert!(submits.lock().unwrap().is_empty(), "{err}");
    err
}

#[tokio::test(flavor = "multi_thread")]
async fn submit_sends_profiles() {
    // Split on commas, trimmed, blanks dropped, in the order given.
    let (base, submits) = deployment().await;
    let out = submit(
        &base,
        &[PROFILED, "--param", "input=s3://b/x", "--engine-profile", " fast , ,test"],
    )
    .await;
    assert_eq!(sent(&out, &submits)["profiles"], json!(["fast", "test"]));

    // Without the flag a fresh run sends none (the version's defaults only).
    let (base, submits) = deployment().await;
    let out = submit(&base, &[PROFILED, "--param", "input=s3://b/x"]).await;
    assert!(sent(&out, &submits).get("profiles").is_none());

    // An empty flag is explicitly none, accepted on a version without profiles too.
    for version in [PROFILED, PLAIN] {
        let (base, submits) = deployment().await;
        let out =
            submit(&base, &[version, "--param", "input=s3://b/x", "--engine-profile", ""]).await;
        assert_eq!(sent(&out, &submits)["profiles"], json!([]), "{version}");
    }

    // A name the version does not allow, or any name on a version without profiles, is refused
    // before the API is asked, as the server words it.
    let (base, submits) = deployment().await;
    let out =
        submit(&base, &[PROFILED, "--param", "input=s3://b/x", "--engine-profile", "nope"]).await;
    let err = refused(&out, &submits);
    assert!(err.contains("profiles: profile `nope` is not one this version allows"), "{err}");
    let (base, submits) = deployment().await;
    let out =
        submit(&base, &[PLAIN, "--param", "input=s3://b/x", "--engine-profile", "test"]).await;
    let err = refused(&out, &submits);
    assert!(err.contains("profiles: this version declares no profiles"), "{err}");

    // A Snakemake version refuses any, worded as the server words it.
    let (base, submits) = deployment().await;
    let out =
        submit(&base, &[SNAKEMAKE, "--param", "input=s3://b/x", "--engine-profile", "test"]).await;
    let err = refused(&out, &submits);
    assert!(err.contains("profiles: profiles are Nextflow-only"), "{err}");

    // Repeats are kept for the server to drop; the pre-check accepts them.
    let (base, submits) = deployment().await;
    let out = submit(
        &base,
        &[PROFILED, "--param", "input=s3://b/x", "--engine-profile", "test,fast,test"],
    )
    .await;
    assert_eq!(sent(&out, &submits)["profiles"], json!(["test", "fast", "test"]));
}

/// A resume keeps the order the prior run requested its profiles in.
#[tokio::test(flavor = "multi_thread")]
async fn resume_keeps_requested_order() {
    let (base, submits) = deployment().await;
    let out = submit(&base, &[PROFILED, "--resume-from", "run-fast-test"]).await;
    assert_eq!(sent(&out, &submits)["profiles"], json!(["fast", "test"]));
}

/// Inherited profiles the target version does not offer are refused, saying where they came from.
#[tokio::test(flavor = "multi_thread")]
async fn resume_refuses_inherited_profiles_the_version_lacks() {
    for (version, why) in [
        (NARROW, "profiles: profile `test` is not one this version allows"),
        (PLAIN, "profiles: this version declares no profiles"),
    ] {
        let (base, submits) = deployment().await;
        let out =
            submit(&base, &[version, "--resume-from", "run-test", "--param", "input=s3://b/x"])
                .await;
        let err = refused(&out, &submits);
        assert!(
            err.contains(why)
                && err
                    .contains(" (inherited from run-test; pass --engine-profile to choose others)"),
            "{version}: {err}"
        );
    }
    // A profile given on the command line gets no such note.
    let (base, submits) = deployment().await;
    let out = submit(
        &base,
        &[
            NARROW,
            "--resume-from",
            "run-test",
            "--engine-profile",
            "test",
            "--param",
            "input=s3://b/x",
        ],
    )
    .await;
    let err = refused(&out, &submits);
    assert!(err.contains("not one this version allows") && !err.contains("inherited"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_inherits_requested_profiles() {
    // `test` provides `input`, so the resume needs no --param.
    let (base, submits) = deployment().await;
    let out = submit(&base, &[PROFILED, "--resume-from", "run-test"]).await;
    assert_eq!(sent(&out, &submits)["profiles"], json!(["test"]));
    assert!(
        stderr(&out).contains("[biffix] inheriting profiles from run-test: test"),
        "{}",
        stderr(&out)
    );

    // A prior run that requested none: none again, and nothing said.
    let (base, submits) = deployment().await;
    let out =
        submit(&base, &[PROFILED, "--resume-from", "run-none", "--param", "input=s3://b/x"]).await;
    assert_eq!(sent(&out, &submits)["profiles"], json!([]));
    assert!(!stderr(&out).contains("inheriting profiles"), "{}", stderr(&out));

    // On a version without profiles, an unread prior list sends nothing.
    let (base, submits) = deployment().await;
    let out =
        submit(&base, &[PLAIN, "--resume-from", "run-unread", "--param", "input=s3://b/x"]).await;
    assert!(sent(&out, &submits).get("profiles").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_profile_flag_replaces() {
    let (base, submits) = deployment().await;
    let out = submit(
        &base,
        &[
            PROFILED,
            "--resume-from",
            "run-test",
            "--engine-profile",
            "fast",
            "--param",
            "input=s3://b/x",
        ],
    )
    .await;
    assert_eq!(sent(&out, &submits)["profiles"], json!(["fast"]));
    assert!(!stderr(&out).contains("inheriting profiles"), "{}", stderr(&out));

    // An empty flag drops the inherited ones; without `test`, `input` is required again.
    let (base, submits) = deployment().await;
    let out = submit(&base, &[PROFILED, "--resume-from", "run-test", "--engine-profile", ""]).await;
    let err = refused(&out, &submits);
    assert!(err.contains("input: required"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_refuses_unknown_prior_profiles() {
    let (base, submits) = deployment().await;
    let out =
        submit(&base, &[PROFILED, "--resume-from", "run-unread", "--param", "input=s3://b/x"])
            .await;
    let err = refused(&out, &submits);
    assert!(
        err.contains(
            "cannot read the profiles run run-unread requested; pass --engine-profile (empty for \
             none)"
        ),
        "{err}"
    );
    // The flag settles it.
    let (base, submits) = deployment().await;
    let out = submit(
        &base,
        &[
            PROFILED,
            "--resume-from",
            "run-unread",
            "--engine-profile",
            "",
            "--param",
            "input=s3://b/x",
        ],
    )
    .await;
    assert_eq!(sent(&out, &submits)["profiles"], json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn precheck_accepts_profile_provided_input() {
    let (base, submits) = deployment().await;
    let out = submit(&base, &[PROFILED, "--engine-profile", "test"]).await;
    assert_eq!(sent(&out, &submits)["profiles"], json!(["test"]));

    // Without the profile that provides it, `input` is required.
    let (base, submits) = deployment().await;
    let out = submit(&base, &[PROFILED, "--engine-profile", "fast"]).await;
    let err = refused(&out, &submits);
    assert!(err.contains("input: required"), "{err}");
}

/// A backend from before per-run profiles ignores `profiles` and echoes none: the run it launched
/// without them is named, with what to do. With nothing requested there is nothing to check.
#[tokio::test(flavor = "multi_thread")]
async fn submit_refuses_answer_without_requested_profiles() {
    let (base, submits) = deployment_echoing(false).await;
    let out = submit(&base, &[PROFILED, "--engine-profile", "test"]).await;
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert_eq!(submits.lock().unwrap().len(), 1);
    assert!(
        err.contains(
            "run run-new was submitted without the requested profiles test: the deployment's \
             backend predates per-run profiles; cancel it (`biffix runs cancel run-new`), \
             upgrade the backend, and submit again"
        ),
        "{err}"
    );

    let (base, submits) = deployment_echoing(false).await;
    let out = submit(&base, &[PROFILED, "--param", "input=s3://b/x"]).await;
    assert!(sent(&out, &submits).get("profiles").is_none());

    // A backend that echoes them is fine, repeats and all.
    let (base, submits) = deployment().await;
    let out = submit(&base, &[PROFILED, "--engine-profile", "test,fast,test"]).await;
    assert_eq!(sent(&out, &submits)["profiles"], json!(["test", "fast", "test"]));
}

/// On an engine this CLI does not know, the profiles are sent as given for the server to decide
/// (not refused as non-Nextflow), and the pre-check still counts what they provide.
#[tokio::test(flavor = "multi_thread")]
async fn unknown_engine_sends_profiles() {
    let (base, submits) = deployment().await;
    let out = submit(&base, &[NEWER_ENGINE, "--engine-profile", "test"]).await;
    assert_eq!(sent(&out, &submits)["profiles"], json!(["test"]));
    // A name the version does not list is the server's to refuse.
    let (base, submits) = deployment().await;
    let out =
        submit(&base, &[NEWER_ENGINE, "--param", "input=s3://b/x", "--engine-profile", "nope"])
            .await;
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(submits.lock().unwrap()[0]["profiles"], json!(["nope"]));
}
