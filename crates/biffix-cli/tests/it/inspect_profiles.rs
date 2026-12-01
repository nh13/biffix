//! `biffix inspect` on a Nextflow checkout that declares `profiles:` runs `nextflow inspect` (and
//! `nextflow config`) once per declared profile set, with a stand-in `nextflow` on the PATH.

#![cfg(unix)]

use std::path::Path;
use std::process::Output;

use crate::common::{checkout, succeeded};

/// The stand-in: logs each call's arguments to `calls.log` beside it; `inspect` names `x:1` only
/// under `-profile biffix,ultra-accuracy`, `y:1` under `-profile docker`, and `base:1` always;
/// `config` declares no plugins, and fails under a set naming `broken`. A global `-c <file>`
/// ahead of the command is skipped.
const FAKE: &str = r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/calls.log"
[ "$1" = -c ] && shift 2
case "$1 $*" in
config*broken*) echo "Unknown configuration profile: 'broken'" >&2; exit 1 ;;
config*) echo '{"plugins": []}'; exit 0 ;;
inspect*) ;;
*) exit 9 ;;
esac
extra=''
case "$*" in
*'-profile biffix,ultra-accuracy '*) extra=', {"name": "ACCURATE", "container": "quay.io/b/x:1"}' ;;
*'-profile docker '*) extra=', {"name": "DOCKER", "container": "quay.io/b/y:1"}' ;;
esac
echo "{\"processes\": [{\"name\": \"BASE\", \"container\": \"quay.io/b/base:1\"}$extra]}"
"#;

const MANIFEST: &str = "engine: nextflow\nengine_version: \"25.10.4\"\nprofiles:\n  default: \
                        [biffix]\n  allowed: [ultra-accuracy]\n";

/// A directory holding the stand-in `nextflow`.
fn fake_nextflow() -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;
    let bin = tempfile::tempdir().unwrap();
    let exe = bin.path().join("nextflow");
    std::fs::write(&exe, FAKE).unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

/// `biffix inspect [args] <root> -- <after>`, with `bin` first on the PATH.
fn inspect(bin: &Path, root: &Path, args: &[&str], after: &[&str]) -> Output {
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    let mut cmd = crate::common::biffix(root);
    cmd.env("PATH", path).arg("inspect").args(args).arg(root);
    if !after.is_empty() {
        cmd.arg("--").args(after);
    }
    cmd.output().unwrap()
}

/// The calls the stand-in saw that start with `prefix`.
fn calls(bin: &Path, prefix: &str) -> Vec<String> {
    std::fs::read_to_string(bin.join("calls.log"))
        .unwrap()
        .lines()
        .filter(|l| l.starts_with(prefix))
        .map(str::to_string)
        .collect()
}

/// The `nextflow inspect` calls the stand-in saw.
fn inspect_calls(bin: &Path) -> Vec<String> {
    calls(bin, "inspect ")
}

#[test]
fn inspect_merges_images_per_profile() {
    let bin = fake_nextflow();
    let dir = checkout(&[("biffix.yaml", MANIFEST), ("main.nf", "workflow {}\n")]);
    let out = inspect(bin.path(), dir.path(), &[], &[]);
    let stderr = succeeded(&out);
    assert!(stderr.contains("found 2 images; 2 not yet in biffix.yaml"), "{stderr}");
    assert!(stderr.contains("quay.io/b/x:1 (process ACCURATE)"), "{stderr}");
    assert_eq!(
        inspect_calls(bin.path()),
        [
            "inspect -format json -profile biffix ./main.nf",
            "inspect -format json -profile biffix,ultra-accuracy ./main.nf",
        ]
    );
    let out = inspect(bin.path(), dir.path(), &["--write"], &[]);
    succeeded(&out);
    let text = std::fs::read_to_string(dir.path().join("biffix.yaml")).unwrap();
    assert!(
        text.contains("ref: quay.io/b/x:1") && text.contains("ref: quay.io/b/base:1"),
        "{text}"
    );
}

#[test]
fn inspect_profile_arg_adds_pass() {
    let bin = fake_nextflow();
    let dir = checkout(&[("biffix.yaml", MANIFEST), ("main.nf", "workflow {}\n")]);
    let out = inspect(bin.path(), dir.path(), &[], &["-profile", "docker"]);
    let stderr = succeeded(&out);
    assert!(stderr.contains("found 3 images"), "{stderr}");
    assert_eq!(
        inspect_calls(bin.path()),
        [
            "inspect -format json -profile biffix ./main.nf",
            "inspect -format json -profile biffix,ultra-accuracy ./main.nf",
            "inspect -format json -profile docker ./main.nf",
        ]
    );
    // `nextflow config` runs under the same sets, each with the empty global `-c`.
    assert_eq!(
        calls(bin.path(), "-c "),
        [
            "-c /dev/null config -output json -profile biffix ./main.nf",
            "-c /dev/null config -output json -profile biffix,ultra-accuracy ./main.nf",
            "-c /dev/null config -output json -profile docker ./main.nf",
        ]
    );
    // One progress line per set, for each command.
    for (command, set, i) in [
        ("inspect", "biffix", 1),
        ("inspect", "biffix,ultra-accuracy", 2),
        ("inspect", "docker", 3),
        ("config", "docker", 3),
    ] {
        let line =
            format!("[biffix] evaluating `nextflow {command}` with `-profile {set}` ({i}/3)");
        assert!(stderr.contains(&line), "{line}: {stderr}");
    }
}

#[test]
fn inspect_extra_args_reach_every_pass() {
    let bin = fake_nextflow();
    let dir = checkout(&[("biffix.yaml", MANIFEST), ("main.nf", "workflow {}\n")]);
    let out = inspect(bin.path(), dir.path(), &[], &["-params-file", "p.json"]);
    succeeded(&out);
    assert_eq!(
        inspect_calls(bin.path()),
        [
            "inspect -format json -profile biffix -params-file p.json ./main.nf",
            "inspect -format json -profile biffix,ultra-accuracy -params-file p.json ./main.nf",
        ]
    );
}

#[test]
fn inspect_without_profiles_runs_once_as_before() {
    let bin = fake_nextflow();
    for manifest in [
        "engine: nextflow\nengine_version: \"25.10.4\"\n",
        "engine: nextflow\nengine_version: \"25.10.4\"\nprofiles: {}\n",
    ] {
        let dir = checkout(&[("biffix.yaml", manifest), ("main.nf", "workflow {}\n")]);
        let _ = std::fs::remove_file(bin.path().join("calls.log"));
        let out = inspect(bin.path(), dir.path(), &[], &["-profile", "docker"]);
        let stderr = succeeded(&out);
        assert!(stderr.contains("found 2 images"), "{stderr}");
        assert_eq!(inspect_calls(bin.path()), ["inspect -format json -profile docker ./main.nf"]);
        // No progress lines without declared profiles.
        assert!(!stderr.contains("evaluating `nextflow"), "{stderr}");
    }
}

#[test]
fn inspect_refuses_profiles_on_a_snakemake_workflow() {
    let bin = fake_nextflow();
    let dir = checkout(&[
        ("biffix.yaml", "engine: snakemake\nprofiles:\n  default: [biffix]\n"),
        ("Snakefile", "rule all:\n    input: []\n"),
    ]);
    let out = inspect(bin.path(), dir.path(), &[], &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    // Invalid input (exit 6).
    assert_eq!(out.status.code(), Some(6), "{stderr}");
    assert!(stderr.contains("`profiles` applies only to Nextflow workflows"), "{stderr}");
}

/// A `nextflow config` that fails under a declared profile set fails `inspect`, naming the set;
/// without declared profiles it would only warn.
#[test]
fn inspect_fails_when_config_fails_under_a_declared_set() {
    let bin = fake_nextflow();
    let manifest = "engine: nextflow\nengine_version: \"25.10.4\"\nprofiles:\n  default: \
                    [biffix]\n  allowed: [broken]\n";
    let dir = checkout(&[("biffix.yaml", manifest), ("main.nf", "workflow {}\n")]);
    let out = inspect(bin.path(), dir.path(), &[], &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(6), "{stderr}");
    assert!(
        stderr.contains("with `-profile biffix,broken`: `nextflow config` failed")
            && stderr.contains("Unknown configuration profile"),
        "{stderr}"
    );
}

/// An entrypoint in a subdirectory (`biffix.yaml` `entrypoint`) is what both commands evaluate,
/// so its directory's `nextflow.config` is read as the run reads it.
#[test]
fn inspect_evaluates_a_subdirectory_entrypoint() {
    let bin = fake_nextflow();
    let manifest = format!("{MANIFEST}entrypoint: sub/main.nf\n");
    let dir = checkout(&[("biffix.yaml", &manifest), ("sub/main.nf", "workflow {}\n")]);
    let out = inspect(bin.path(), dir.path(), &[], &[]);
    succeeded(&out);
    assert_eq!(
        inspect_calls(bin.path()),
        [
            "inspect -format json -profile biffix sub/main.nf",
            "inspect -format json -profile biffix,ultra-accuracy sub/main.nf",
        ]
    );
    assert_eq!(
        calls(bin.path(), "-c "),
        [
            "-c /dev/null config -output json -profile biffix sub/main.nf",
            "-c /dev/null config -output json -profile biffix,ultra-accuracy sub/main.nf",
        ]
    );
}
