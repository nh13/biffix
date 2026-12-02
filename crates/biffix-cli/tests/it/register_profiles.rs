//! `biffix workflows register` on a checkout that declares `profiles:`: the profiles are sent on
//! the version's form, a backend that drops them is refused, and a block register cannot honour
//! is refused before anything is sent. Against a stub deployment, with a stand-in `nextflow` on
//! the PATH.

#![cfg(unix)]

use std::path::Path;
use std::process::Output;
use std::sync::{Arc, Mutex};

use axum::extract::Path as UrlPath;
use axum::routing::get;
use axum::Json;
use serde_json::{json, Value};

use crate::common::{biffix, git_ok, log_in, serve};

/// The stand-in: `config` declares no plugins, except under a profile set naming `typo`, where it
/// fails as Nextflow does for an unknown profile. A global `-c <file>` ahead of the command is
/// skipped.
const FAKE: &str = r#"#!/bin/sh
[ "$1" = -c ] && shift 2
case "$*" in
*'-profile '*typo*) echo "Unknown configuration profile: 'typo'" >&2; exit 1 ;;
esac
case "$1" in
config) echo '{"plugins": []}'; exit 0 ;;
*) exit 9 ;;
esac
"#;

const ENGINE: &str = "engine: nextflow\nengine_version: \"25.10.4\"\n";

/// A stand-in whose `config` resolves params per profile set: none and `biffix` leave `input`
/// unset, `biffix,test` sets `input` and `shard_count`, and `biffix,ultra-accuracy` sets
/// `winnowr` (and `outdir_extra`, which is no form field).
const FAKE_PARAMS: &str = r#"#!/bin/sh
[ "$1" = -c ] && shift 2
[ "$1" = config ] || exit 9
case "$*" in
*'-profile biffix,test'*) echo '{"params": {"input": "/x/in.csv", "shard_count": 4, "winnowr": true}}' ;;
*'-profile biffix,ultra-accuracy'*) echo '{"params": {"input": null, "winnowr": false, "outdir_extra": 1, "shard_count": 1}}' ;;
*) echo '{"params": {"input": null, "shard_count": 1, "winnowr": true}}' ;;
esac
"#;

/// The nf-schema the profile-params checkouts ship: the params `FAKE_PARAMS` resolves.
const SCHEMA: &str = r#"{"properties": {"input": {"type": "string"},
  "shard_count": {"type": "integer"}, "winnowr": {"type": "boolean"}}}"#;

/// A directory holding the stand-in `nextflow`.
fn fake_nextflow() -> tempfile::TempDir {
    fake_nextflow_running(FAKE)
}

/// A directory holding a stand-in `nextflow` running `script`.
fn fake_nextflow_running(script: &str) -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;
    let bin = tempfile::tempdir().unwrap();
    let exe = bin.path().join("nextflow");
    std::fs::write(&exe, script).unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

/// A committed git checkout of `files` with an `origin`, as `--source-mode git` registers it.
fn committed(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| git_ok(dir.path(), args);
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@t.t"]);
    git(&["config", "user.name", "t"]);
    git(&["config", "commit.gpgsign", "false"]);
    git(&["remote", "add", "origin", "https://example.com/wf.git"]);
    for (path, text) in files {
        std::fs::write(dir.path().join(path), text).unwrap();
        git(&["add", path]);
    }
    git(&["commit", "-q", "-m", "init"]);
    dir
}

/// What the stub deployment saw: each registration's body and each version read.
#[derive(Default)]
struct Seen {
    registered: Vec<Value>,
    /// The id each registration was given, in order.
    ids: Vec<String>,
    reads: Vec<String>,
}

/// A deploy of one project that registers each request as `{git_sha}:{hash}:0` and answers a
/// read of it with the form it was sent, less `profiles` when `drops_profiles` (a backend that
/// predates them). A read of any other id is a 404.
async fn deployment(drops_profiles: bool) -> (String, Arc<Mutex<Seen>>) {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let (on_post, on_get) = (seen.clone(), seen.clone());
    let app = axum::Router::new()
        .route(
            "/projects",
            get(|| async {
                Json(json!([{"id": "p", "bucket": "biffix-p", "uploads": false,
                              "viewer_cors": false, "default": true}]))
            }),
        )
        .route(
            "/workflows",
            axum::routing::post(move |Json(body): Json<Value>| async move {
                let id = format!(
                    "{}:{}:0",
                    body["git_sha"].as_str().unwrap(),
                    body["source_content_hash"].as_str().unwrap()
                );
                let mut seen = on_post.lock().unwrap();
                seen.registered.push(body.clone());
                seen.ids.push(id.clone());
                Json(json!({
                    "id": id, "name": body["name"], "project": "p", "image_digest": "",
                    "engine": "nextflow", "engine_version": "25.10.4", "git_sha": body["git_sha"],
                    "queue_classes": [], "created_at_micros": 0, "run_count": 0,
                }))
            }),
        )
        .route(
            "/workflows/{id}",
            get(move |UrlPath(id): UrlPath<String>| async move {
                let mut seen = on_get.lock().unwrap();
                seen.reads.push(id.clone());
                let Some(at) = seen.ids.iter().position(|i| *i == id) else {
                    return (
                        axum::http::StatusCode::NOT_FOUND,
                        Json(json!({"error": format!("no workflow version {id}")})),
                    );
                };
                let body = seen.registered[at].clone();
                let mut form = body["form_schema"].clone();
                if drops_profiles {
                    form.as_object_mut().unwrap().remove("profiles");
                }
                (
                    axum::http::StatusCode::OK,
                    Json(json!({
                        "id": id, "name": body["name"], "project": "p", "image_digest": "",
                        "engine": "nextflow", "engine_version": "25.10.4",
                        "git_sha": body["git_sha"], "queue_classes": [], "created_at_micros": 0,
                        "source_content_hash": body["source_content_hash"],
                        "entrypoint": "main.nf", "form_schema": form, "source": body["source"],
                        "build": 0, "registration_inputs": body["registration_inputs"],
                    })),
                )
            }),
        );
    (serve(app).await, seen)
}

/// `biffix workflows register <root>` against `base`, with `bin` first on the PATH.
async fn register(bin: &Path, base: &str, root: &Path) -> Output {
    let home = tempfile::tempdir().unwrap();
    log_in(home.path(), "default", base);
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    let mut cmd = biffix(home.path());
    cmd.env("PATH", path)
        .args([
            "--allow-insecure",
            "--url",
            base,
            "workflows",
            "register",
            "--no-wait",
            "--name",
            "wf",
        ])
        .arg(root);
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

#[tokio::test(flavor = "multi_thread")]
async fn register_sends_profiles() {
    let bin = fake_nextflow();
    let manifest = format!("{ENGINE}profiles:\n  default: [biffix]\n  allowed: [ultra-accuracy]\n");
    let dir = committed(&[("biffix.yaml", &manifest), ("main.nf", "workflow {}\n")]);
    let (base, seen) = deployment(false).await;
    let out = register(bin.path(), &base, dir.path()).await;
    assert!(out.status.success(), "{}", stderr(&out));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.registered.len(), 1);
    assert_eq!(
        seen.registered[0]["form_schema"]["profiles"],
        // Every default and allowed name is keyed, providing nothing here (no `params`).
        json!({"default": ["biffix"], "allowed": ["ultra-accuracy"],
               "provides": {"biffix": [], "ultra-accuracy": []}})
    );
    // Read back once, to make sure the deployment kept them.
    assert_eq!(seen.reads.len(), 1, "{:?}", seen.reads);
}

#[tokio::test(flavor = "multi_thread")]
async fn register_without_profiles_sends_none_and_reads_nothing_back() {
    let bin = fake_nextflow();
    for manifest in [ENGINE.to_string(), format!("{ENGINE}profiles: {{}}\n")] {
        let dir = committed(&[("biffix.yaml", &manifest), ("main.nf", "workflow {}\n")]);
        let (base, seen) = deployment(true).await;
        let out = register(bin.path(), &base, dir.path()).await;
        assert!(out.status.success(), "{}", stderr(&out));
        let seen = seen.lock().unwrap();
        assert!(seen.registered[0]["form_schema"].get("profiles").is_none(), "{manifest}");
        assert!(seen.reads.is_empty(), "{manifest}: {:?}", seen.reads);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn register_fails_when_backend_drops_profiles() {
    let bin = fake_nextflow();
    let manifest = format!("{ENGINE}profiles:\n  default: [biffix]\n");
    let dir = committed(&[("biffix.yaml", &manifest), ("main.nf", "workflow {}\n")]);
    let (base, seen) = deployment(true).await;
    let out = register(bin.path(), &base, dir.path()).await;
    let err = stderr(&out);
    // Unclassified: the registration itself succeeded.
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.contains("the deployment's backend predates profiles; upgrade it and re-register"),
        "{err}"
    );
    // The version is registered by then: the error names it, and it is the one read back.
    let seen = seen.lock().unwrap();
    assert_eq!(seen.reads, seen.ids, "{err}");
    let id = seen.ids[0].clone();
    assert!(err.contains(&format!("registered {id}")), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn register_refuses_snakemake_profiles() {
    let bin = fake_nextflow();
    let dir = committed(&[
        (
            "biffix.yaml",
            "engine: snakemake\nengine_version: \"9.27.0\"\nprofiles:\n  default: [biffix]\n",
        ),
        ("Snakefile", "rule all:\n    input: []\n"),
    ]);
    let (base, seen) = deployment(false).await;
    let out = register(bin.path(), &base, dir.path()).await;
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(6), "{err}");
    assert!(err.contains("`profiles` applies only to Nextflow workflows"), "{err}");
    assert!(seen.lock().unwrap().registered.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn register_fails_on_rejected_profile() {
    let bin = fake_nextflow();
    // A name `-profile` cannot carry, and one Nextflow rejects: neither is registered.
    for (block, want) in [
        ("profiles:\n  default: ['a,b']\n", "`a,b` is not a profile name"),
        ("profiles:\n  default: [biffix]\n  allowed: [typo]\n", "with `-profile biffix,typo`: "),
    ] {
        let manifest = format!("{ENGINE}{block}");
        let dir = committed(&[("biffix.yaml", &manifest), ("main.nf", "workflow {}\n")]);
        let (base, seen) = deployment(false).await;
        let out = register(bin.path(), &base, dir.path()).await;
        let err = stderr(&out);
        // Invalid input (exit 6), before anything is sent.
        assert_eq!(out.status.code(), Some(6), "{block}: {err}");
        assert!(err.contains(want), "{block}: {err}");
        assert!(seen.lock().unwrap().registered.is_empty(), "{block}");
    }
}

/// Register records, for each profile, the names of the form params it provides: each allowed
/// name against the defaults, the defaults against no profile. Values are never sent.
#[tokio::test(flavor = "multi_thread")]
async fn register_records_provides() {
    let bin = fake_nextflow_running(FAKE_PARAMS);
    let manifest =
        format!("{ENGINE}profiles:\n  default: [biffix]\n  allowed: [test, ultra-accuracy]\n");
    let dir = committed(&[
        ("biffix.yaml", &manifest),
        ("main.nf", "workflow {}\n"),
        ("nextflow_schema.json", SCHEMA),
    ]);
    let (base, seen) = deployment(false).await;
    let out = register(bin.path(), &base, dir.path()).await;
    assert!(out.status.success(), "{}", stderr(&out));
    let seen = seen.lock().unwrap();
    let profiles = &seen.registered[0]["form_schema"]["profiles"];
    assert_eq!(
        profiles["provides"],
        json!({"biffix": [], "test": ["input", "shard_count"], "ultra-accuracy": ["winnowr"]}),
        "{profiles}"
    );
    assert!(!seen.registered[0].to_string().contains("/x/in.csv"));
}

/// Register records, for each allowed profile that sets a param the defaults give a value back to
/// null, the names it clears; one that clears nothing is not keyed.
#[tokio::test(flavor = "multi_thread")]
async fn register_records_clears() {
    let script = FAKE_PARAMS.replacen(
        "\n*) echo",
        "\n*'-profile biffix,clear'*) echo '{\"params\": {\"input\": null, \"shard_count\": null}}' ;;\n*) echo",
        1,
    );
    let bin = fake_nextflow_running(&script);
    let manifest = format!("{ENGINE}profiles:\n  default: [biffix]\n  allowed: [test, clear]\n");
    let dir = committed(&[
        ("biffix.yaml", &manifest),
        ("main.nf", "workflow {}\n"),
        ("nextflow_schema.json", SCHEMA),
    ]);
    let (base, seen) = deployment(false).await;
    let out = register(bin.path(), &base, dir.path()).await;
    assert!(out.status.success(), "{}", stderr(&out));
    let seen = seen.lock().unwrap();
    let profiles = &seen.registered[0]["form_schema"]["profiles"];
    assert_eq!(profiles["clears"], json!({"clear": ["shard_count", "winnowr"]}), "{profiles}");
    assert_eq!(profiles["provides"]["clear"], json!([]), "{profiles}");
}

/// Every `nextflow config` register runs, the no-profile base pass included, targets
/// `./main.nf`: Nextflow resolves a bare `main.nf`'s base dir to `/`, so a pipeline's
/// `includeConfig "${projectDir}/…"` would fail there. The stand-in refuses a bare target.
#[tokio::test(flavor = "multi_thread")]
async fn register_targets_the_entrypoint_from_the_checkout() {
    let strict = FAKE_PARAMS.replacen(
        "[ \"$1\" = config ] || exit 9\n",
        "[ \"$1\" = config ] || exit 9\n\
         case \" $* \" in *' main.nf '*) echo 'bare main.nf target' >&2; exit 7 ;; esac\n",
        1,
    );
    let bin = fake_nextflow_running(&strict);
    let manifest =
        format!("{ENGINE}profiles:\n  default: [biffix]\n  allowed: [test, ultra-accuracy]\n");
    let dir = committed(&[
        ("biffix.yaml", &manifest),
        ("main.nf", "workflow {}\n"),
        ("nextflow_schema.json", SCHEMA),
    ]);
    let (base, seen) = deployment(false).await;
    let out = register(bin.path(), &base, dir.path()).await;
    let err = stderr(&out);
    assert!(out.status.success(), "{err}");
    assert!(!err.contains("bare main.nf target"), "{err}");
    let seen = seen.lock().unwrap();
    assert_eq!(
        seen.registered[0]["form_schema"]["profiles"]["provides"]["test"],
        json!(["input", "shard_count"])
    );
}

/// A form prefill for a param a profile provides would be submitted over the profile's value:
/// refused before anything is sent, naming the param, the profile and where the value belongs.
#[tokio::test(flavor = "multi_thread")]
async fn register_refuses_prefill_a_profile_provides() {
    let bin = fake_nextflow_running(FAKE_PARAMS);
    let manifest = format!(
        "{ENGINE}profiles:\n  default: [biffix]\n  allowed: [ultra-accuracy]\n\
         form:\n  params:\n    winnowr:\n      default: false\n"
    );
    let dir = committed(&[
        ("biffix.yaml", &manifest),
        ("main.nf", "workflow {}\n"),
        ("nextflow_schema.json", SCHEMA),
    ]);
    let (base, seen) = deployment(false).await;
    let out = register(bin.path(), &base, dir.path()).await;
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(6), "{err}");
    assert!(
        err.contains(
            "biffix.yaml `form.params.winnowr.default`: profile `ultra-accuracy` sets `winnowr` \
             (per `nextflow config`), so a run would submit the prefill over the profile's \
             value. Drop the prefill and set the value in a default profile \
             (`profiles.default`)"
        ),
        "{err}"
    );
    assert!(seen.lock().unwrap().registered.is_empty());
}

/// The no-profile base pass runs under a profile only biffix defines, so a pipeline `standard`
/// profile (which no run with defaults applies) does not hide what the defaults set; when that
/// pass fails, register only warns and records the defaults as setting nothing.
#[tokio::test(flavor = "multi_thread")]
async fn register_base_pass_skips_standard_and_may_fail() {
    // `biffix` and `standard` both set `shard_count: 4`; with no `-profile` the stand-in applies
    // `standard`, as Nextflow does.
    let script = |base: &str| {
        format!(
            r#"#!/bin/sh
[ "$1" = -c ] && shift 2
[ "$1" = config ] || exit 9
case "$*" in
*'-profile __biffix_no_profile__'*) {base} ;;
*'-profile biffix,test'*) echo '{{"params": {{"input": "/x/in.csv", "shard_count": 4}}}}' ;;
*'-profile biffix'*) echo '{{"params": {{"input": null, "shard_count": 4}}}}' ;;
*) echo '{{"params": {{"input": null, "shard_count": 4}}}}' ;;
esac
"#
        )
    };
    let manifest = format!("{ENGINE}profiles:\n  default: [biffix]\n  allowed: [test]\n");
    let files = [
        ("biffix.yaml", manifest.as_str()),
        ("main.nf", "workflow {}\n"),
        ("nextflow_schema.json", SCHEMA),
    ];
    for (base, want, warned) in [
        (
            r#"echo '{"params": {"input": null, "shard_count": 1}}'"#,
            json!({"biffix": ["shard_count"], "test": ["input"]}),
            false,
        ),
        ("echo 'ERROR ~ boom' >&2; exit 1", json!({"biffix": [], "test": ["input"]}), true),
    ] {
        let bin = fake_nextflow_running(&script(base));
        let dir = committed(&files);
        let (url, seen) = deployment(false).await;
        let out = register(bin.path(), &url, dir.path()).await;
        let err = stderr(&out);
        assert!(out.status.success(), "{err}");
        assert_eq!(seen.lock().unwrap().registered[0]["form_schema"]["profiles"]["provides"], want);
        assert_eq!(
            err.contains(
                "[biffix] warning: evaluating the pipeline with no profile (to find which params \
                 the default profiles set) failed: "
            ) && err.contains(
                "the default profiles are recorded as setting no params, so the form will ask \
                 for them"
            ),
            warned,
            "{err}"
        );
    }
}

/// A form field shown or hidden by a param a profile sets is warned of: the launch form decides
/// from the param's default. The registration goes ahead.
#[tokio::test(flavor = "multi_thread")]
async fn register_warns_of_show_if_on_a_provided_param() {
    let bin = fake_nextflow_running(FAKE_PARAMS);
    let manifest = format!(
        "{ENGINE}profiles:\n  default: [biffix]\n  allowed: [ultra-accuracy]\n\
         form:\n  params:\n    shard_count:\n      show_if: {{ winnowr: [true] }}\n"
    );
    let dir = committed(&[
        ("biffix.yaml", &manifest),
        ("main.nf", "workflow {}\n"),
        ("nextflow_schema.json", SCHEMA),
    ]);
    let (base, seen) = deployment(false).await;
    let out = register(bin.path(), &base, dir.path()).await;
    let err = stderr(&out);
    assert!(out.status.success(), "{err}");
    assert!(
        err.contains(
            "[biffix] warning: `shard_count` is shown or hidden by `winnowr`, which profile \
             `ultra-accuracy` sets; the launch form decides from `winnowr`'s default, not the \
             profile's value"
        ),
        "{err}"
    );
    assert_eq!(seen.lock().unwrap().registered.len(), 1);
}
