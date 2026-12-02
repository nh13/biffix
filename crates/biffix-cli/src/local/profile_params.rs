//! The params each declared Nextflow profile provides (`form_schema.profiles.provides`), from
//! `nextflow config`'s params under each profile set ([`crate::local::nf_plugins::detect`] and
//! `check_declared` return them) and under no profile at all (`base_params`).
//!
//! A run always passes `-profile <defaults>` when the version has defaults, so Nextflow never
//! applies its implicit `standard` profile to it. The base the defaults are compared against must
//! not apply it either, so it is read under a profile nobody defines ([`NO_PROFILE`]), from an
//! extra `-c` that defines it empty, rather than with no `-profile` (which applies `standard`).
//!
//! The same sets give `form_schema.profiles.clears`: the params an allowed profile sets back to
//! null (or drops) where the defaults give them a value ([`profile_clears`]).

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;

use biffix_workflow::formschema::FormSchema;
use biffix_workflow::profiles::ProfileDecl;
use biffix_workflow::validate::NEXTFLOW_OUTDIR_PARAM;

use crate::error::CliError;
use crate::local::nf_plugins::{config_doc, NextflowError, NEXTFLOW};

/// A pipeline's params as `nextflow config -output json` resolves them: name → value.
pub(crate) type Params = serde_json::Map<String, serde_json::Value>;

/// One evaluated profile set with its [`Params`].
pub(crate) type SetParam = (Vec<String>, Params);

/// Each evaluated profile set with its [`Params`].
pub(crate) type SetParams = Vec<SetParam>;

/// The profile the base pass runs under ([`fill_provides`]): defined empty by biffix's own `-c`, so
/// it sets nothing, and named so no pipeline defines it (one `biffix.yaml` declares is avoided).
pub(crate) const NO_PROFILE: &str = "__biffix_no_profile__";

/// [`NO_PROFILE`], or a variant of it no name in `declared` is.
fn no_profile_name(declared: &[String]) -> String {
    let mut name = NO_PROFILE.to_string();
    while declared.contains(&name) {
        name.push('_');
    }
    name
}

/// The names of the params `with` gives a value that `base` does not have: non-null, and absent
/// from `base` or different there. Sorted.
pub(crate) fn provided_params(base: &Params, with: &Params) -> Vec<String> {
    let mut out: Vec<String> = with
        .iter()
        .filter(|(k, v)| !v.is_null() && base.get(*k) != Some(*v))
        .map(|(k, _)| k.clone())
        .collect();
    out.sort();
    out
}

/// The `provides` of a version's profiles (`form_schema.profiles.provides`) from the params of
/// each profile set (`sets`, as [`ProfileDecl::passes`] builds them) and of the pipeline under no
/// profile (`base`): each of `defaults` gets what the defaults together provide over `base`, each
/// of `allowed` what the defaults plus it provide over the defaults. Without `base` (its pass
/// failed), the defaults provide nothing. Only `fields` (the form's field names) are kept: a param
/// that is no form field cannot be asked for. The Nextflow outdir ([`NEXTFLOW_OUTDIR_PARAM`]) is
/// never kept: biffix fills it for every run, over any profile's value. A set missing from `sets`
/// provides nothing.
pub(crate) fn profile_provides(
    defaults: &[String],
    allowed: &[String],
    base: Option<&Params>,
    sets: &[SetParam],
    fields: &BTreeSet<&str>,
) -> BTreeMap<String, Vec<String>> {
    let empty = Params::new();
    let of = |set: &[String]| sets.iter().find(|(s, _)| s == set).map_or(&empty, |(_, p)| p);
    let keep = |names: Vec<String>| -> Vec<String> {
        names
            .into_iter()
            .filter(|n| fields.contains(n.as_str()) && n != NEXTFLOW_OUTDIR_PARAM)
            .collect()
    };
    let passes = ProfileDecl { default: defaults.to_vec(), allowed: allowed.to_vec() }.passes();
    let (at, extras) = passes.split_first().expect("passes always holds the defaults");
    let at_defaults = of(at);
    let by_defaults = base.map(|b| keep(provided_params(b, at_defaults))).unwrap_or_default();
    let mut out: BTreeMap<String, Vec<String>> =
        at.iter().map(|d| (d.clone(), by_defaults.clone())).collect();
    for set in extras {
        let name = set.last().expect("an allowed pass adds one name");
        out.insert(name.clone(), keep(provided_params(at_defaults, of(set))));
    }
    out
}

/// The names of the params `base` gives a value that `with` does not: non-null in `base`, null or
/// absent in `with`. Sorted.
pub(crate) fn cleared_params(base: &Params, with: &Params) -> Vec<String> {
    let mut out: Vec<String> = base
        .iter()
        .filter(|(k, v)| !v.is_null() && with.get(*k).is_none_or(serde_json::Value::is_null))
        .map(|(k, _)| k.clone())
        .collect();
    out.sort();
    out
}

/// The `clears` of a version's profiles (`form_schema.profiles.clears`) from the same `sets` as
/// [`profile_provides`]: each of `allowed` (not a default) that clears anything, keyed with the
/// params the defaults give a value and the defaults plus it do not ([`cleared_params`]). No base
/// pass is needed, so it is recorded even when that pass failed. Only `fields` are kept, never the
/// Nextflow outdir; an allowed name that clears nothing, or whose set is missing, is not keyed.
pub(crate) fn profile_clears(
    defaults: &[String],
    allowed: &[String],
    sets: &[SetParam],
    fields: &BTreeSet<&str>,
) -> BTreeMap<String, Vec<String>> {
    let of = |set: &[String]| sets.iter().find(|(s, _)| s == set).map(|(_, p)| p);
    let passes = ProfileDecl { default: defaults.to_vec(), allowed: allowed.to_vec() }.passes();
    let (at, extras) = passes.split_first().expect("passes always holds the defaults");
    let Some(at_defaults) = of(at) else { return BTreeMap::new() };
    let mut out = BTreeMap::new();
    for set in extras {
        let Some(with) = of(set) else { continue };
        let name = set.last().expect("an allowed pass adds one name");
        let cleared: Vec<String> = cleared_params(at_defaults, with)
            .into_iter()
            .filter(|n| fields.contains(n.as_str()) && n != NEXTFLOW_OUTDIR_PARAM)
            .collect();
        if !cleared.is_empty() {
            out.insert(name.clone(), cleared);
        }
    }
    out
}

/// The pipeline's params under no profile, not even `standard` ([`NO_PROFILE`]), the base the
/// defaults are compared against: `<nextflow> -c <file> config -output json -profile <none>
/// <target>` in `root`, `<file>` a temporary config defining the profile empty (removed after).
/// `declared` are the version's default and allowed names, which the profile must not be. A
/// failure is only a warning: the defaults are then recorded as setting no params, so the form
/// asks for them.
fn base_params(nextflow: &str, root: &Path, target: &str, declared: &[String]) -> Option<Params> {
    teprintln!(
        "[biffix] evaluating `nextflow config` with no profile, for the params the default \
         profiles set"
    );
    match try_base_params(nextflow, root, target, declared) {
        Ok(params) => Some(params),
        Err(e) => {
            teprintln!(
                "[biffix] warning: evaluating the pipeline with no profile (to find which params \
                 the default profiles set) failed: {e}; the default profiles are recorded as \
                 setting no params, so the form will ask for them"
            );
            None
        }
    }
}

fn try_base_params(
    nextflow: &str,
    root: &Path,
    target: &str,
    declared: &[String],
) -> Result<Params, CliError> {
    let name = no_profile_name(declared);
    let mut file = tempfile::Builder::new()
        .prefix("biffix-no-profile-")
        .suffix(".config")
        .tempfile()
        .map_err(|e| CliError::Unclassified(format!("cannot write a temporary config: {e}")))?;
    writeln!(file, "profiles {{ {name} {{ }} }}")
        .and_then(|()| file.flush())
        .map_err(|e| CliError::Unclassified(format!("cannot write a temporary config: {e}")))?;
    let global = ["-c".to_string(), file.path().display().to_string()];
    // The file is removed when `file` drops, after the run.
    config_doc(nextflow, root, &global, target, &[name]).map_err(NextflowError::into_cli)?.params()
}

/// Fill `form.profiles.provides` and `form.profiles.clears` from `sets` (each declared profile
/// set's params, as `check_declared` or `detect` returns them), reading the no-profile base (under
/// [`NO_PROFILE`]) when the form has defaults. Nothing for a form without profiles.
pub(crate) fn fill_provides(root: &Path, target: &str, form: &mut FormSchema, sets: &[SetParam]) {
    fill_provides_with(NEXTFLOW, root, target, form, sets);
}

fn fill_provides_with(
    nextflow: &str,
    root: &Path,
    target: &str,
    form: &mut FormSchema,
    sets: &[SetParam],
) {
    let Some(profiles) = form.profiles.as_mut() else { return };
    let base = if profiles.default.is_empty() {
        // No defaults: a run passes no `-profile`, as the first set was read, so nothing is keyed
        // against a base.
        None
    } else {
        let declared: Vec<String> =
            profiles.default.iter().chain(&profiles.allowed).cloned().collect();
        base_params(nextflow, root, target, &declared)
    };
    let fields = form.fields.iter().map(|f| f.name.as_str()).collect();
    profiles.provides =
        profile_provides(&profiles.default, &profiles.allowed, base.as_ref(), sets, &fields);
    profiles.clears = profile_clears(&profiles.default, &profiles.allowed, sets, &fields);
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use biffix_workflow::formschema::FormField;
    use biffix_workflow::profiles::FormProfiles;

    use super::*;

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(std::string::ToString::to_string).collect()
    }

    fn params(v: serde_json::Value) -> Params {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn provided_params_diff() {
        let base = params(serde_json::json!({"a": 1, "b": 2}));
        let with = params(serde_json::json!({"a": 1, "b": 3, "c": 4}));
        assert_eq!(provided_params(&base, &with), ["b", "c"]);
        assert!(provided_params(&with, &with).is_empty());
    }

    #[test]
    fn null_is_not_provided() {
        let with = params(serde_json::json!({"input": null}));
        assert!(provided_params(&Params::new(), &with).is_empty());
        // Unset by the profile (null where the base has a value) provides nothing either.
        let base = params(serde_json::json!({"input": "x"}));
        assert!(provided_params(&base, &with).is_empty());
    }

    /// Each default gets what the defaults together provide over the base; each allowed name
    /// what it adds to the defaults. Names that are not form fields are dropped.
    #[test]
    fn provides_per_profile() {
        let base = params(serde_json::json!({"input": null, "x": 1}));
        let sets = vec![
            (strings(&["biffix", "aws"]), params(serde_json::json!({"input": null, "x": 2}))),
            (
                strings(&["biffix", "aws", "test"]),
                params(serde_json::json!({"input": "/x/in.csv", "x": 2, "shard_count": 4, "y": 1})),
            ),
        ];
        let fields: BTreeSet<&str> = ["input", "x", "shard_count"].into();
        let defaults = strings(&["biffix", "aws"]);
        let got = profile_provides(&defaults, &strings(&["test"]), Some(&base), &sets, &fields);
        assert_eq!(
            got,
            BTreeMap::from([
                ("aws".to_string(), strings(&["x"])),
                ("biffix".to_string(), strings(&["x"])),
                ("test".to_string(), strings(&["input", "shard_count"])),
            ])
        );
        // Without the base (its pass failed), the defaults provide nothing, while each allowed
        // name is still read against the defaults: never every non-null default param.
        let got = profile_provides(&defaults, &strings(&["test"]), None, &sets, &fields);
        assert_eq!(
            got,
            BTreeMap::from([
                ("aws".to_string(), strings(&[])),
                ("biffix".to_string(), strings(&[])),
                ("test".to_string(), strings(&["input", "shard_count"])),
            ])
        );
    }

    /// The keys are those of [`ProfileDecl::passes`]: repeats dropped, an allowed name that is a
    /// default keyed once, as a default.
    #[test]
    fn provides_keys_follow_passes() {
        let sets = vec![
            (strings(&["biffix"]), params(serde_json::json!({"x": 1}))),
            (strings(&["biffix", "test"]), params(serde_json::json!({"x": 1, "y": 2}))),
        ];
        let fields: BTreeSet<&str> = ["x", "y"].into();
        let got = profile_provides(
            &strings(&["biffix", "biffix"]),
            &strings(&["test", "biffix", "test"]),
            Some(&Params::new()),
            &sets,
            &fields,
        );
        assert_eq!(
            got,
            BTreeMap::from([
                ("biffix".to_string(), strings(&["x"])),
                ("test".to_string(), strings(&["y"])),
            ])
        );
    }

    /// A profile that sets the outdir provides nothing for it: biffix fills it for every run.
    #[test]
    fn provides_never_holds_the_outdir() {
        let base = params(serde_json::json!({"outdir": null}));
        let sets = vec![
            (strings(&["biffix"]), params(serde_json::json!({"outdir": "results", "x": 1}))),
            (strings(&["biffix", "test"]), params(serde_json::json!({"outdir": "t", "x": 1}))),
        ];
        let fields: BTreeSet<&str> = ["outdir", "x"].into();
        let got = profile_provides(
            &strings(&["biffix"]),
            &strings(&["test"]),
            Some(&base),
            &sets,
            &fields,
        );
        assert_eq!(
            got,
            BTreeMap::from([
                ("biffix".to_string(), strings(&["x"])),
                ("test".to_string(), strings(&[])),
            ])
        );
    }

    /// An allowed profile clears a param the defaults give a value that it sets back to null, or
    /// drops: only form fields, never the outdir, and an allowed name that clears nothing (or
    /// whose set was not read) is not keyed.
    #[test]
    fn clears_per_allowed_profile() {
        let sets = vec![
            (
                strings(&["biffix"]),
                params(serde_json::json!({"genome": "GRCh38", "mode": "a", "y": 1, "outdir": "o"})),
            ),
            (
                strings(&["biffix", "clear"]),
                params(serde_json::json!({"genome": null, "y": null, "outdir": null})),
            ),
            (
                strings(&["biffix", "fast"]),
                params(serde_json::json!({"genome": "GRCh38", "mode": "b", "y": 1, "outdir": "o"})),
            ),
        ];
        let fields: BTreeSet<&str> = ["genome", "mode", "outdir"].into();
        let got = profile_clears(
            &strings(&["biffix"]),
            &strings(&["clear", "fast", "unread", "biffix"]),
            &sets,
            &fields,
        );
        assert_eq!(got, BTreeMap::from([("clear".to_string(), strings(&["genome", "mode"]))]));
        // Without defaults, the first set (no `-profile`) is the one compared against.
        let sets = vec![
            (strings(&[]), params(serde_json::json!({"genome": "GRCh38"}))),
            (strings(&["clear"]), params(serde_json::json!({"genome": null}))),
        ];
        let got = profile_clears(&[], &strings(&["clear"]), &sets, &fields);
        assert_eq!(got, BTreeMap::from([("clear".to_string(), strings(&["genome"]))]));
    }

    #[test]
    fn no_profile_avoids_declared_names() {
        assert_eq!(no_profile_name(&strings(&["biffix"])), NO_PROFILE);
        let taken = strings(&[NO_PROFILE, &format!("{NO_PROFILE}_")]);
        assert_eq!(no_profile_name(&taken), format!("{NO_PROFILE}__"));
    }

    /// A stand-in `nextflow` running `body` after logging its call to `calls.log` beside it: a
    /// global `-c <file>` is logged as `-c <file's text>` (its path is a temporary one), then
    /// skipped.
    #[cfg(unix)]
    fn fake(dir: &Path, body: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let exe = dir.join("nextflow");
        let script = format!(
            "#!/bin/sh\nlog=\"$(dirname \"$0\")/calls.log\"\n\
             if [ \"$1\" = -c ] && [ \"$2\" != /dev/null ]; then \
             c=\"$(cat \"$2\")\"; echo \"$2\" >> \"$(dirname \"$0\")/files.log\"; shift 2; \
             echo \"-c <$c> $*\" >> \"$log\"; \
             else echo \"$*\" >> \"$log\"; [ \"$1\" = -c ] && shift 2; fi\n{body}"
        );
        std::fs::write(&exe, script).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        exe.to_str().unwrap().to_string()
    }

    #[cfg(unix)]
    fn log(dir: &Path, name: &str) -> Vec<String> {
        std::fs::read_to_string(dir.join(name))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn form_with(default: &[&str], allowed: &[&str], fields: &[&str]) -> FormSchema {
        FormSchema {
            fields: fields
                .iter()
                .map(|n| FormField { name: (*n).into(), ..FormField::default() })
                .collect(),
            profiles: Some(FormProfiles {
                default: strings(default),
                allowed: strings(allowed),
                ..FormProfiles::default()
            }),
            ..FormSchema::default()
        }
    }

    /// The base pass runs under a profile only biffix's own `-c` defines (empty), so the
    /// pipeline's `standard`, which no run with defaults applies, does not count as the base: a
    /// param `standard` and the defaults both set is still provided by the defaults. The `-c`
    /// file is removed after.
    #[cfg(unix)]
    #[test]
    fn base_pass_skips_standard() {
        let dir = tempfile::tempdir().unwrap();
        // With no `-profile` Nextflow would apply `standard` (`x: 2`).
        let nf = fake(
            dir.path(),
            "case \"$*\" in\n\
             *'-profile __biffix_no_profile__ '*) echo '{\"params\": {\"x\": 1}}' ;;\n\
             *'-profile'*) echo '{\"params\": {\"x\": 2}}' ;;\n\
             *) echo '{\"params\": {\"x\": 2}}' ;;\n\
             esac\n",
        );
        let sets = vec![
            (strings(&["biffix"]), params(serde_json::json!({"x": 2}))),
            (strings(&["biffix", "test"]), params(serde_json::json!({"x": 2}))),
        ];
        let mut form = form_with(&["biffix"], &["test"], &["x"]);
        fill_provides_with(&nf, dir.path(), "main.nf", &mut form, &sets);
        assert_eq!(
            form.profiles.unwrap().provides,
            BTreeMap::from([
                ("biffix".to_string(), strings(&["x"])),
                ("test".to_string(), strings(&[])),
            ])
        );
        assert_eq!(
            log(dir.path(), "calls.log"),
            ["-c <profiles { __biffix_no_profile__ { } }> config -output json -profile \
                 __biffix_no_profile__ main.nf"]
        );
        let files = log(dir.path(), "files.log");
        assert_eq!(files.len(), 1);
        assert!(!Path::new(&files[0]).exists(), "{files:?}");
    }

    /// A failing base pass only warns: the defaults provide nothing, and each allowed name is
    /// still read against the defaults.
    #[cfg(unix)]
    #[test]
    fn failing_base_pass_leaves_defaults_empty() {
        let dir = tempfile::tempdir().unwrap();
        let nf = fake(dir.path(), "echo 'ERROR ~ no such param' >&2\nexit 1\n");
        let sets = vec![
            (strings(&["biffix"]), params(serde_json::json!({"x": 2, "y": null}))),
            (strings(&["biffix", "test"]), params(serde_json::json!({"x": null, "y": 3}))),
        ];
        let mut form = form_with(&["biffix"], &["test"], &["x", "y"]);
        fill_provides_with(&nf, dir.path(), "main.nf", &mut form, &sets);
        let profiles = form.profiles.unwrap();
        assert_eq!(
            profiles.provides,
            BTreeMap::from([
                ("biffix".to_string(), strings(&[])),
                ("test".to_string(), strings(&["y"])),
            ])
        );
        // What an allowed profile clears needs no base: it is read against the defaults.
        assert_eq!(profiles.clears, BTreeMap::from([("test".to_string(), strings(&["x"]))]));
        assert_eq!(log(dir.path(), "calls.log").len(), 1);
    }

    /// Without defaults no base pass runs: the first set (no `-profile`) is what a run applies.
    /// Without profiles nothing runs and nothing is filled.
    #[cfg(unix)]
    #[test]
    fn no_base_pass_without_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let nf = fake(dir.path(), "exit 9\n");
        let sets = vec![
            (strings(&[]), params(serde_json::json!({"x": 1}))),
            (strings(&["test"]), params(serde_json::json!({"x": 2}))),
        ];
        let mut form = form_with(&[], &["test"], &["x"]);
        fill_provides_with(&nf, dir.path(), "main.nf", &mut form, &sets);
        assert_eq!(
            form.profiles.unwrap().provides,
            BTreeMap::from([("test".to_string(), strings(&["x"]))])
        );
        let mut plain = FormSchema::default();
        fill_provides_with(&nf, dir.path(), "main.nf", &mut plain, &sets);
        assert!(plain.profiles.is_none());
        assert!(log(dir.path(), "calls.log").is_empty());
    }
}
