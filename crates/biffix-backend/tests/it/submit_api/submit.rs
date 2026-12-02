//! Submitting a run: the happy path, output prefixes, retries, gated params and run names.

use super::*;

#[tokio::test]
async fn developer_registers_then_operator_submits() {
    let (state, events, cloud) = state();
    // The input is a versioned object: its version id is the run's provenance tag for it.
    cloud.objects.lock().unwrap().insert("s3://b/in.fastq".into(), b"ACGT".to_vec());
    cloud.versions.lock().unwrap().insert("s3://b/in.fastq".into(), "v-in-1".into());
    let app = api::router(state);

    // Developer registers a version.
    let res = app
        .clone()
        .oneshot(post("/workflows", Some("developers"), &register_body()))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);
    let v = json_body(res).await;
    let version_id = v["id"].as_str().unwrap().to_string();
    assert_eq!(version_id, "abc:hash:0");
    assert_eq!(v["image_digest"].as_str().unwrap(), format!("sha256:{}", "a".repeat(64)));

    // Viewer cannot submit.
    let submit_body = json!({
        "workflow_version_id": version_id,
        "params": {"reads": "s3://b/in.fastq", "outdir": "s3://b/out/"}
    });
    let res = app.clone().oneshot(post("/runs", Some("viewers"), &submit_body)).await.unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // Operator submits successfully.
    let res = app.clone().oneshot(post("/runs", Some("operators"), &submit_body)).await.unwrap();
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let out = json_body(res).await;
    assert!(out["run_id"].as_str().unwrap().starts_with("run-"));
    assert_eq!(out["coordinator_job_id"].as_str().unwrap(), "coord-1");

    // The anchor AND the coordinator→run binding were persisted (both are required: without the
    // binding the coordinator's AWS lifecycle events never attribute to the run).
    {
        let recorded = events.events.lock().unwrap();
        assert_eq!(recorded.len(), 2, "run_submitted + coordinator_submitted");
        let kinds: Vec<_> = recorded.iter().map(biffix_core::event::RunEvent::kind).collect();
        assert!(
            kinds.contains(&biffix_core::event::Kind::RunSubmitted),
            "run_submitted anchor missing: {kinds:?}"
        );
        assert!(
            kinds.contains(&biffix_core::event::Kind::CoordinatorSubmitted),
            "coordinator_submitted binding missing: {kinds:?}"
        );
        // The binding must carry the coordinator's batch_job_id, or attribution/reconciliation
        // has nothing to key off.
        let binding = recorded
            .iter()
            .find(|e| e.kind() == biffix_core::event::Kind::CoordinatorSubmitted)
            .unwrap();
        assert!(binding.batch_job_id.is_some(), "binding lacks batch_job_id");
    }
    let launched = cloud.launched.lock().unwrap();
    assert_eq!(launched.len(), 1);
    assert_eq!(launched[0].coordinator_queue, "coordinator");
    // A Snakemake version's tasks run its image derived with the engine runtime; the anchor keeps
    // the declared digest.
    let source = format!("sha256:{}", "a".repeat(64));
    let derived = biffix_workflow::images::derived_key(&source, &launched[0].variant.runtime_key);
    assert_eq!(launched[0].image_digest, format!("sha256:{derived}"));
    drop(launched);
    let anchor = recorded_anchor(&events);
    assert_eq!(anchor.image_source_digest, Some(source));
    // Each input's provenance tag is the version id its existence check saw.
    assert_eq!(
        anchor.input_provenance,
        Some(BTreeMap::from([("s3://b/in.fastq".to_string(), "v-in-1".to_string())]))
    );
}

#[tokio::test]
async fn submit_unknown_version_is_404() {
    let (state, _, _) = state();
    let body = json!({"workflow_version_id": "nope:nope", "params": {}});
    let res = api::router(state).oneshot(post("/runs", Some("operators"), &body)).await.unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn submit_output_prefix_must_be_within_project_bucket() {
    let (state, _events, cloud) = state();
    let app = api::router(state);
    // Register a version to submit against (project_bucket is "test-bucket").
    setup(&app, "/workflows", "developers", &register_body()).await;

    // A prefix outside the project bucket is rejected (the run role can't write there, and it would
    // let a caller aim outputs at an arbitrary bucket).
    // So is one in a bucket whose name merely starts with the project bucket's, or inside biffix's
    // own namespaces (another run's work dir, inputs and provenance; its caches; workflow sources).
    for (prefix, message) in [
        ("s3://someone-elses-bucket/x/", "within the project bucket s3://test-bucket/"),
        ("s3://test-bucket-evil/x/", "within the project bucket s3://test-bucket/"),
        (
            "s3://test-bucket/biffix/runs/run-other/",
            "must not be inside s3://test-bucket/biffix/runs/",
        ),
        // biffix's caches (the cache-expiry sweep deletes under them) and staged workflow sources.
        (
            "s3://test-bucket/biffix/cache/snakemake/",
            "must not be inside s3://test-bucket/biffix/cache/",
        ),
        (
            "s3://test-bucket/workflow-sources/x/",
            "must not be inside s3://test-bucket/workflow-sources/",
        ),
        // Spellings of the runs namespace a normalizing consumer would resolve into it.
        ("s3://test-bucket//biffix/runs/run-other/", "has an empty, `.` or `..` path segment"),
        ("s3://test-bucket/./biffix/runs/run-other/", "has an empty, `.` or `..` path segment"),
        ("s3://test-bucket/x/../biffix/runs/run-other/", "has an empty, `.` or `..` path segment"),
    ] {
        let bad = json!({
            "workflow_version_id": "abc:hash:0",
            "params": {"reads": "s3://b/in.fastq", "outdir": "s3://b/out/"},
            "output_prefix": prefix
        });
        let res = app.clone().oneshot(post("/runs", Some("operators"), &bad)).await.unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{prefix}");
        let text = text_body(res).await;
        assert!(text.contains(message), "{prefix}: {text}");
    }
    assert!(cloud.launched.lock().unwrap().is_empty());
    assert!(cloud.objects.lock().unwrap().is_empty());

    // A prefix within the project bucket is accepted and reaches the coordinator launch ending in
    // `/`, since the coordinator appends `work`, `.nextflow/cache`, … to it directly.
    for (prefix, launched_as) in [
        ("s3://test-bucket/", "s3://test-bucket/"),
        ("s3://test-bucket", "s3://test-bucket/"),
        ("s3://test-bucket/results", "s3://test-bucket/results/"),
    ] {
        let good = json!({
            "workflow_version_id": "abc:hash:0",
            "params": {"reads": "s3://b/in.fastq", "outdir": "s3://b/out/"},
            "output_prefix": prefix
        });
        let res = app.clone().oneshot(post("/runs", Some("operators"), &good)).await.unwrap();
        assert_eq!(res.status(), StatusCode::ACCEPTED, "{prefix}");
        let launched = cloud.launched.lock().unwrap();
        assert_eq!(launched.last().unwrap().output_prefix.as_deref(), Some(launched_as));
    }
}

#[tokio::test]
async fn submit_retries_and_keep_going_reach_the_coordinator_and_are_capped() {
    let (state, _events, cloud) = state();
    let app = api::router(state);
    setup(&app, "/workflows", "developers", &register_body()).await;
    let body = |extra: Value| {
        let mut b = json!({
            "workflow_version_id": "abc:hash:0",
            "params": {"reads": "s3://b/in.fastq", "outdir": "s3://b/out/"},
        });
        b.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        b
    };

    // More retries than the cap is rejected before anything launches.
    let res = app
        .clone()
        .oneshot(post("/runs", Some("operators"), &body(json!({"retries": 11}))))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(text_body(res).await, "retries must be at most 10");
    assert!(cloud.launched.lock().unwrap().is_empty());

    // Set: passed to the coordinator launch.
    let res = app
        .clone()
        .oneshot(post(
            "/runs",
            Some("operators"),
            &body(json!({"retries": 5, "keep_going": false})),
        ))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    // Unset: left to the coordinator's defaults.
    let res =
        app.clone().oneshot(post("/runs", Some("operators"), &body(json!({})))).await.unwrap();
    assert_eq!(res.status(), StatusCode::ACCEPTED);

    // The cap itself is allowed.
    let res = app
        .clone()
        .oneshot(post("/runs", Some("operators"), &body(json!({"retries": 10}))))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::ACCEPTED);

    let launched = cloud.launched.lock().unwrap();
    assert_eq!(launched.len(), 3);
    assert_eq!((launched[0].retries, launched[0].keep_going), (Some(5), Some(false)));
    assert_eq!((launched[1].retries, launched[1].keep_going), (None, None));
    assert_eq!(launched[2].retries, Some(10));
}

/// A version whose UMI inputs are shown only while `with_umi` is on.
fn gated_register_body() -> Value {
    let mut body = register_body();
    body["git_sha"] = json!("gated");
    body["form_schema"] = json!({
        "fields": [
            {"name": "with_umi", "widget": "enum", "required": false, "enum_values": ["true", "false"],
             "default": false, "is_output": false, "is_secret": false, "is_path_input": false},
            {"name": "umi_pattern", "widget": "text", "required": true,
             "show_if": [{"field": "with_umi", "values": [true]}],
             "is_output": false, "is_secret": false, "is_path_input": false},
            {"name": "umi_whitelist", "widget": "s3_file", "required": false,
             "show_if": [{"field": "with_umi", "values": [true]}],
             "is_output": false, "is_secret": false, "is_path_input": true}
        ],
        "warnings": []
    });
    body
}

#[tokio::test]
async fn submit_drops_hidden_params_and_records_the_run_name() {
    let (state, events, cloud) = state();
    let app = api::router(state);
    let res = app
        .clone()
        .oneshot(post("/workflows", Some("developers"), &gated_register_body()))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);

    // The gate is off, so the UMI params are hidden: the required pattern is not required, and the
    // malformed whitelist path is never checked (it would be a 400 if it were).
    let body = json!({
        "workflow_version_id": "gated:hash:0",
        "params": {"with_umi": "false", "umi_pattern": "NNNN", "umi_whitelist": "not-a-uri"},
        "run_name": "  batch-12  "
    });
    let res = app.clone().oneshot(post("/runs", Some("operators"), &body)).await.unwrap();
    assert_eq!(res.status(), StatusCode::ACCEPTED);

    let biffix_core::event::RunSubmitted { params, run_name, dropped_inactive, .. } =
        &recorded_anchor(&events);
    assert_eq!(params, &json!({"with_umi": false}));
    assert_eq!(run_name.as_deref(), Some("batch-12"));
    assert_eq!(
        dropped_inactive.as_deref(),
        Some(&["umi_pattern".to_string(), "umi_whitelist".to_string()][..])
    );
    assert_eq!(cloud.launched.lock().unwrap()[0].params, json!({"with_umi": false}));
}

#[tokio::test]
async fn submit_with_the_gate_on_requires_the_gated_params() {
    let (state, _, _) = state();
    let app = api::router(state);
    setup(&app, "/workflows", "developers", &gated_register_body()).await;
    let body = json!({"workflow_version_id": "gated:hash:0", "params": {"with_umi": true}});
    let res = app.clone().oneshot(post("/runs", Some("operators"), &body)).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let text = text_body(res).await;
    assert!(text.contains("umi_pattern: required"), "{text}");
}

#[tokio::test]
async fn a_file_or_folder_input_may_name_a_folder() {
    let (state, _, cloud) = state();
    let app = api::router(state);
    let mut register = register_body();
    register["git_sha"] = json!("either");
    // `p` is an nf-schema `format: path` (a file or a folder); `f` takes a file only.
    register["form_schema"] = json!({
        "fields": [
            {"name": "p", "widget": "s3_file", "required": false, "accepts_folder": true,
             "is_output": false, "is_secret": false, "is_path_input": true},
            {"name": "f", "widget": "s3_file", "required": false,
             "is_output": false, "is_secret": false, "is_path_input": true}
        ],
        "warnings": []
    });
    let res = app.clone().oneshot(post("/workflows", Some("developers"), &register)).await.unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);
    let folder = "s3://test-bucket/refs/star_index/";
    cloud.folders.lock().unwrap().insert(folder.into());
    let submit =
        |param: &str| json!({"workflow_version_id": "either:hash:0", "params": {param: folder}});
    let res = app.clone().oneshot(post("/runs", Some("operators"), &submit("p"))).await.unwrap();
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let res = app.clone().oneshot(post("/runs", Some("operators"), &submit("f"))).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(text_body(res).await, "input(s) missing in S3: s3://test-bucket/refs/star_index/");
    assert_eq!(cloud.launched.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn submit_rejects_an_overlong_run_name() {
    let (state, _, _) = state();
    let app = api::router(state);
    setup(&app, "/workflows", "developers", &register_body()).await;
    let body = json!({
        "workflow_version_id": "abc:hash:0",
        "params": {"reads": "s3://b/in.fastq", "outdir": "s3://b/out/"},
        "run_name": "x".repeat(201)
    });
    let res = app.clone().oneshot(post("/runs", Some("operators"), &body)).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(text_body(res).await, "run_name must be at most 200 characters");
}

#[tokio::test]
async fn a_submit_whose_launch_answer_was_lost_binds_its_job_or_parks_the_run() {
    use std::sync::atomic::Ordering::SeqCst;
    let (state, events, cloud) = state();
    let app = api::router(state.clone());
    setup(&app, "/workflows", "developers", &register_body()).await;
    let body = json!({
        "workflow_version_id": "abc:hash:0",
        "params": {"reads": "s3://b/in.fastq", "outdir": "s3://b/out/"}
    });
    // SubmitJob's answer was lost, and Batch lists the job it created: the run is bound to it.
    cloud.lose_launch_replies.store(1, SeqCst);
    let res = app.clone().oneshot(post("/runs", Some("operators"), &body)).await.unwrap();
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let out = json_body(res).await;
    assert_eq!(out["state"], "submitted", "{out}");
    assert_eq!(out["coordinator_job_id"], "coord-lost-1", "{out}");

    // Batch does not list it yet: whether there is one is unknown, so the run is not launched
    // again now but parked, for the launch sweep (which stops any it finds first).
    cloud.lose_launch_replies.store(1, SeqCst);
    cloud.hide_live_coordinators.store(true, SeqCst);
    let before = biffix_core::clock::epoch_micros();
    let res = app.clone().oneshot(post("/runs", Some("operators"), &body)).await.unwrap();
    let after = biffix_core::clock::epoch_micros();
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let out = json_body(res).await;
    assert_eq!(out["state"], "preparing_images", "{out}");
    assert!(out["coordinator_job_id"].is_null(), "{out}");
    assert_eq!(cloud.launched.lock().unwrap().len(), 2);
    let run_id = biffix_core::ids::RunId::new(out["run_id"].as_str().unwrap());
    let parked = state.store.get_pending_launch(&run_id).await.unwrap().expect("parked");
    // The queue it tried, where the sweep looks for that coordinator even if a deploy moves it.
    let tried = cloud.launched.lock().unwrap()[1].coordinator_queue.clone();
    assert_eq!(parked.plan["attempted_queues"], json!([tried]), "{}", parked.plan);
    // And when that launch began (during the request, before the job was created), so a sweep
    // before Batch lists that coordinator does not take an empty listing, or an older job, as
    // proof there is none.
    let at = parked.plan["launch_uncertain_at_micros"].as_i64().expect("recorded");
    assert!((before..=after).contains(&at), "{before}..={after}: {}", parked.plan);
    let created = cloud.coordinator_created_at.lock().unwrap()["coord-lost-2"];
    assert!(at <= created, "{at} > {created}");
    // And when its answer was found lost, after that, from which Batch's listing window counts.
    let lost = parked.plan["launch_answer_lost_at_micros"].as_i64().expect("recorded");
    assert!(created <= lost && lost <= after, "{created}..={after}: {}", parked.plan);
    // Recorded as preparing, never as submitted.
    let kinds: Vec<_> = events
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|e| e.run_id.as_ref() == Some(&run_id))
        .map(|e| e.kind().as_str().to_string())
        .collect();
    assert_eq!(kinds, ["run_preparing"]);

    // Batch lists one job, but one created before this launch began (an earlier launch's, still
    // ending): never taken for the job this launch created, so the run is parked.
    cloud.hide_live_coordinators.store(false, SeqCst);
    cloud.lose_launch_replies.store(1, SeqCst);
    cloud.backdate_coordinators.store(true, SeqCst);
    let res = app.clone().oneshot(post("/runs", Some("operators"), &body)).await.unwrap();
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let out = json_body(res).await;
    assert_eq!(out["state"], "preparing_images", "{out}");
    assert!(out["coordinator_job_id"].is_null(), "{out}");
}

#[tokio::test]
async fn a_nextflow_outdir_the_form_hides_is_never_filled_back_in() {
    let mut register = nextflow_register_body();
    register["form_schema"] = json!({
        "fields": [
            {"name": "reads", "widget": "s3_file", "required": true,
             "is_output": false, "is_secret": false, "is_path_input": true},
            {"name": "mode", "widget": "enum", "required": false,
             "enum_values": ["publish", "scratch"], "default": "scratch",
             "is_output": false, "is_secret": false, "is_path_input": false},
            {"name": "outdir", "widget": "s3_dir", "required": false,
             "show_if": [{"field": "mode", "values": ["publish"]}],
             "is_output": true, "is_secret": false, "is_path_input": false}
        ],
        "warnings": []
    });
    let submit = json!({
        "workflow_version_id": "abc:hash:0",
        "params": {"reads": "s3://b/in.fastq", "mode": "scratch"}
    });
    let (status, body, cloud, events) = resume_submit(None, register, submit, "operators").await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    // Hidden, so dropped: neither the engine nor the anchor gets a default for it.
    let launched = cloud.launched.lock().unwrap();
    assert!(launched[0].params.get("outdir").is_none(), "{:?}", launched[0].params);
    let anchor = recorded_anchor(&events);
    assert!(anchor.params.get("outdir").is_none(), "{:?}", anchor.params);
    assert_eq!(anchor.dropped_inactive, Some(vec!["outdir".to_string()]));
}

/// A run of a version with profiles that requests none applies its defaults: recorded on
/// the anchor and sent to the coordinator. A version without records neither.
#[tokio::test]
async fn submit_records_default_profiles() {
    for profiles in [Some(json!({"default": ["biffix"], "allowed": ["test"]})), None] {
        let (state, events, cloud) = state();
        let app = api::router(state);
        let mut register = nextflow_register_body();
        if let Some(p) = &profiles {
            register["form_schema"]["profiles"] = p.clone();
        }
        setup(&app, "/workflows", "developers", &register).await;
        let body = json!({
            "workflow_version_id": "abc:hash:0",
            "params": {"reads": "s3://b/in.fastq", "outdir": "s3://b/out/"},
        });
        let res = app.oneshot(post("/runs", Some("operators"), &body)).await.unwrap();
        let status = res.status();
        let text = text_body(res).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{text}");
        let resp: Value = serde_json::from_str(&text).unwrap();
        let anchor = recorded_anchor(&events);
        let launched = cloud.launched.lock().unwrap()[0].clone();
        if profiles.is_some() {
            assert_eq!(anchor.profiles, Some(vec!["biffix".to_string()]));
            assert_eq!(anchor.requested_profiles, Some(vec![]));
            assert_eq!(launched.profiles, vec!["biffix".to_string()]);
            assert_eq!(resp["requested_profiles"], json!([]));
        } else {
            assert_eq!((anchor.profiles, anchor.requested_profiles), (None, None));
            assert!(launched.profiles.is_empty());
            assert!(resp.get("requested_profiles").is_none(), "{resp}");
        }
    }
}

/// Register a Nextflow version whose form has `profiles` and submit `extra` over a run of it
/// (params `reads` and `outdir`, unless `extra` replaces them): the status, body text, and what
/// reached the cloud/event log.
async fn submit_with_profiles(
    profiles: Option<Value>,
    extra: Value,
) -> (StatusCode, String, Arc<FakeCloud>, Arc<MemEventSink>) {
    let mut register = nextflow_register_body();
    if let Some(p) = profiles {
        register["form_schema"]["profiles"] = p;
    }
    let mut submit = json!({
        "workflow_version_id": "abc:hash:0",
        "params": {"reads": "s3://b/in.fastq", "outdir": "s3://b/out/"},
    });
    submit.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    resume_submit(None, register, submit, "operators").await
}

fn biffix_profiles() -> Value {
    json!({"default": ["biffix"], "allowed": ["ultra-speed", "test"]})
}

/// The profiles a run requests follow the version's defaults on the anchor and to the
/// coordinator; the anchor also records what was asked for (names trimmed, blanks and repeats
/// dropped, in the order given).
#[tokio::test]
async fn submit_records_requested_profiles() {
    let (status, body, cloud, events) = submit_with_profiles(
        Some(biffix_profiles()),
        json!({"profiles": [" ultra-speed", "", "test", "biffix", "test ", "ultra-speed"]}),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let anchor = recorded_anchor(&events);
    let effective: Vec<String> =
        ["biffix", "ultra-speed", "test"].iter().map(ToString::to_string).collect();
    assert_eq!(anchor.profiles, Some(effective.clone()));
    assert_eq!(
        anchor.requested_profiles,
        Some(["ultra-speed", "test", "biffix"].iter().map(ToString::to_string).collect())
    );
    assert_eq!(cloud.launched.lock().unwrap()[0].profiles, effective);
    // The response echoes what was recorded, so a client can tell the backend applied them.
    let resp: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(resp["requested_profiles"], json!(["ultra-speed", "test", "biffix"]));
}

/// A name outside the version's default and allowed profiles is refused before any launch.
#[tokio::test]
async fn submit_refuses_unallowed_profile() {
    let (status, body, cloud, _) =
        submit_with_profiles(Some(biffix_profiles()), json!({"profiles": ["gpu"]})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("profiles: profile `gpu` is not one this version allows"), "{body}");
    assert!(cloud.launched.lock().unwrap().is_empty());
}

/// A version that declares no profiles refuses a request for any, and a Snakemake version
/// refuses one as Nextflow-only; an empty request is accepted as none.
#[tokio::test]
async fn submit_profiles_on_version_without_profiles() {
    let (status, body, cloud, _) = submit_with_profiles(None, json!({"profiles": ["test"]})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("profiles: this version declares no profiles"), "{body}");
    assert!(cloud.launched.lock().unwrap().is_empty());

    let (status, body, _, events) =
        submit_with_profiles(None, json!({"profiles": [" ", ""]})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let anchor = recorded_anchor(&events);
    assert_eq!((anchor.profiles, anchor.requested_profiles), (None, None));
    // A version without profiles echoes none.
    let resp: Value = serde_json::from_str(&body).unwrap();
    assert!(resp.get("requested_profiles").is_none(), "{resp}");

    let submit = json!({
        "workflow_version_id": "abc:hash:0",
        "params": {"reads": "s3://b/in.fastq", "outdir": "s3://b/out/"},
        "profiles": ["test"],
    });
    let (status, body, _, _) = resume_submit(None, register_body(), submit, "operators").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("profiles: profiles are Nextflow-only"), "{body}");
}

/// A required param a requested profile provides may be left out; without that profile it is
/// still required.
#[tokio::test]
async fn test_profile_satisfies_input() {
    let mut profiles = biffix_profiles();
    profiles["provides"] = json!({"test": ["reads"]});
    let params = json!({"params": {"outdir": "s3://b/out/"}});
    let mut with_test = params.clone();
    with_test["profiles"] = json!(["ultra-speed", "test"]);
    let (status, body, _, _) = submit_with_profiles(Some(profiles.clone()), with_test).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");

    let mut without = params;
    without["profiles"] = json!(["ultra-speed"]);
    let (status, body, cloud, _) = submit_with_profiles(Some(profiles), without).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("reads: required"), "{body}");
    assert!(cloud.launched.lock().unwrap().is_empty());
}

/// A required param a default profile provides is still required once a chosen profile clears
/// it (sets it back to null), even when another chosen profile sets it again: the check is
/// conservative whatever order Nextflow applies them in.
#[tokio::test]
async fn cleared_provided_input_is_required() {
    let mut profiles = biffix_profiles();
    profiles["provides"] = json!({"biffix": ["reads"], "ultra-speed": ["reads"]});
    profiles["clears"] = json!({"test": ["reads"]});
    let params = json!({"params": {"outdir": "s3://b/out/"}});
    let mut kept = params.clone();
    kept["profiles"] = json!(["ultra-speed"]);
    let (status, body, _, _) = submit_with_profiles(Some(profiles.clone()), kept).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");

    for chosen in [json!(["ultra-speed", "test"]), json!(["test", "ultra-speed"]), json!(["test"])]
    {
        let mut cleared = params.clone();
        cleared["profiles"] = chosen.clone();
        let (status, body, cloud, _) = submit_with_profiles(Some(profiles.clone()), cleared).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{chosen}: {body}");
        assert!(body.contains("reads: required"), "{chosen}: {body}");
        assert!(cloud.launched.lock().unwrap().is_empty(), "{chosen}");
    }
}

/// A required param with a default that a chosen profile clears needs a value: the run would get
/// it null, not the default. Given one, the run is accepted; without the clearing profile the
/// default satisfies it.
#[tokio::test]
async fn cleared_defaulted_input_is_required() {
    let mut register = nextflow_register_body();
    register["form_schema"]["profiles"] =
        json!({"default": ["biffix"], "allowed": ["test"], "clears": {"test": ["genome"]}});
    register["form_schema"]["fields"].as_array_mut().unwrap().push(json!(
        {"name": "genome", "widget": "text", "required": true, "default": "GRCh38",
         "is_output": false, "is_secret": false, "is_path_input": false}
    ));
    for (genome, profiles, ok) in [
        (None, json!([]), true),
        (None, json!(["test"]), false),
        (Some(json!(null)), json!(["test"]), false),
        (Some(json!("hg19")), json!(["test"]), true),
    ] {
        let mut params = json!({"reads": "s3://b/in.fastq", "outdir": "s3://b/out/"});
        if let Some(g) = genome.clone() {
            params["genome"] = g;
        }
        let submit =
            json!({"workflow_version_id": "abc:hash:0", "params": params, "profiles": profiles});
        let (status, body, cloud, _) =
            resume_submit(None, register.clone(), submit, "operators").await;
        let case = format!("{genome:?} {profiles}");
        if ok {
            assert_eq!(status, StatusCode::ACCEPTED, "{case}: {body}");
        } else {
            assert_eq!(status, StatusCode::BAD_REQUEST, "{case}: {body}");
            assert!(body.contains("genome: required"), "{case}: {body}");
            assert!(cloud.launched.lock().unwrap().is_empty(), "{case}");
        }
    }
}

/// A `null` given for a param a chosen profile sets is dropped before the run is planned:
/// Nextflow would read it from `-params-file` over the profile's value. A `null` for a param no
/// chosen profile sets is left as given.
#[tokio::test]
async fn null_for_provided_param_is_dropped() {
    let mut register = nextflow_register_body();
    register["form_schema"]["profiles"] =
        json!({"default": ["biffix"], "allowed": ["test"], "provides": {"test": ["reads"]}});
    register["form_schema"]["fields"].as_array_mut().unwrap().push(json!(
        {"name": "label", "widget": "text", "required": false,
         "is_output": false, "is_secret": false, "is_path_input": false}
    ));
    let submit = json!({
        "workflow_version_id": "abc:hash:0",
        "params": {"reads": null, "label": null, "outdir": "s3://b/out/"},
        "profiles": ["test"],
    });
    let (status, body, cloud, events) = resume_submit(None, register, submit, "operators").await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let anchor = recorded_anchor(&events);
    let params = anchor.params.as_object().unwrap();
    assert!(!params.contains_key("reads"), "{params:?}");
    assert_eq!(params.get("label"), Some(&Value::Null), "{params:?}");
    assert_eq!(cloud.launched.lock().unwrap().len(), 1);
}
