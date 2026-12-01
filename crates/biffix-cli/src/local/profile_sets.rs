//! The Nextflow `-profile` sets `biffix inspect` and `register` evaluate a pipeline under: those
//! `biffix.yaml` `profiles:` declares ([`declared_passes`]), plus a `-profile` given after `--`
//! ([`profile_sets`]), and how their failures are named ([`under_profile`]).

use biffix_workflow::manifest::BiffixManifest;
use biffix_workflow::profiles::ProfileDecl;

use crate::error::{CliError, CliResult};
use crate::local::nf_plugins::NextflowError;

/// The arguments of the user's `nextflow inspect` that also go to `nextflow config`: only a
/// `-profile` (`-profile x` or `-profile=x`), so profile-scoped config evaluates as it will for the
/// run. `nextflow config` (25.10 and 26.x) takes no `-params-file`, `-c` or `--param`, so config
/// that branches on a param sees its default. The pipeline's plugins at run time are its own
/// config's: biffix adds none through `-c`. A `-profile` with no value (last, or `-profile=`), or
/// more than one `-profile`, is refused rather than dropped.
pub(crate) fn profile_args(args: &[String]) -> CliResult<Vec<String>> {
    let needs_value = || {
        CliError::InvalidInput(
            "`-profile` after `--` needs a value (e.g. `-- -profile docker`)".into(),
        )
    };
    let mut found = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let value = if a == "-profile" {
            it.next().ok_or_else(needs_value)?.as_str()
        } else if let Some(p) = a.strip_prefix("-profile=") {
            p
        } else {
            continue;
        };
        if value.is_empty() {
            return Err(needs_value());
        }
        if found.is_some() {
            return Err(CliError::InvalidInput(
                "`-profile` is given more than once after `--`; give it once, with the profiles \
                 comma-separated (e.g. `-- -profile test,docker`)"
                    .into(),
            ));
        }
        found = Some(value);
    }
    Ok(found.map(|v| vec!["-profile".into(), v.to_string()]).unwrap_or_default())
}

/// `-profile a,b` for the set `[a, b]`; nothing for none.
pub(crate) fn profile_flag(profiles: &[String]) -> Vec<String> {
    if profiles.is_empty() {
        Vec::new()
    } else {
        vec!["-profile".into(), profiles.join(",")]
    }
}

/// The profile sets `biffix.yaml` declares ([`ProfileDecl::passes`]); none for no `profiles:`
/// block, or an empty one ([`ProfileDecl::is_empty`]).
pub(crate) fn declared_passes(manifest: &BiffixManifest) -> Vec<Vec<String>> {
    manifest
        .profiles
        .as_ref()
        .filter(|p| !p.is_empty())
        .map(ProfileDecl::passes)
        .unwrap_or_default()
}

/// The profile sets to evaluate the pipeline under: the declared `passes`, then the `-profile`
/// among the user's `args`, exactly as given, unless a declared set is already that. No passes and
/// no `-profile`: one set with no profile (no `-profile` at all). A `-profile` with no value, or
/// two, is an error ([`profile_args`]).
pub(crate) fn profile_sets(passes: &[Vec<String>], args: &[String]) -> CliResult<Vec<Vec<String>>> {
    let mut sets = passes.to_vec();
    if let Some(value) = profile_args(args)?.pop() {
        if !sets.iter().any(|s| s.join(",") == value) {
            sets.push(vec![value]);
        }
    }
    if sets.is_empty() {
        sets.push(Vec::new());
    }
    Ok(sets)
}

/// The user's `args` without their `-profile` (each set brings its own, [`profile_sets`]).
pub(crate) fn without_profile(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "-profile" {
            it.next();
        } else if !a.starts_with("-profile=") {
            out.push(a.clone());
        }
    }
    out
}

/// The profile set `set` as its error messages name it: `` `-profile a,b` ``, or
/// `` no `-profile` `` for the empty set.
pub(crate) fn profile_label(set: &[String]) -> String {
    if set.is_empty() {
        "no `-profile`".to_string()
    } else {
        format!("`-profile {}`", set.join(","))
    }
}

/// Say that `nextflow <command>` is evaluating the `i`-th (from 1) of `n` profile sets, `set`:
/// each run starts Nextflow's JVM, so a version with several allowed profiles takes a while. Only
/// when `biffix.yaml` declares profiles (`declared`); otherwise there is one run, as before.
pub(crate) fn announce(declared: bool, command: &str, set: &[String], i: usize, n: usize) {
    if declared {
        teprintln!(
            "[biffix] evaluating `nextflow {command}` with {} ({i}/{n})",
            profile_label(set)
        );
    }
}

/// `e`, from evaluating the pipeline under the profile set `set` when `biffix.yaml` declares
/// `profiles:`, as an error naming the set ([`NextflowError::Required`]);
/// [`NextflowError::Invalid`] stays as it is. `set` may be a declared one or a `-profile` given
/// after `--`.
pub(crate) fn under_profile(set: &[String], e: NextflowError) -> NextflowError {
    let label = profile_label(set);
    match e {
        NextflowError::NotInstalled => NextflowError::Required(CliError::InvalidInput(format!(
            "`nextflow` is not on your PATH; biffix.yaml declares `profiles:`, so every profile \
             set must be evaluated (this one: with {label}): install Nextflow \
             (https://www.nextflow.io/docs/latest/install.html)"
        ))),
        NextflowError::Failed(e) => {
            NextflowError::Required(e.map_message(|m| format!("with {label}: {m}")))
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(std::string::ToString::to_string).collect()
    }

    fn sets(list: &[&[&str]]) -> Vec<Vec<String>> {
        list.iter().map(|s| strings(s)).collect()
    }

    #[test]
    fn the_profile_flag_joins_the_set() {
        assert!(profile_flag(&[]).is_empty());
        assert_eq!(profile_flag(&strings(&["biffix"])), strings(&["-profile", "biffix"]));
        assert_eq!(profile_flag(&strings(&["a", "b"])), strings(&["-profile", "a,b"]));
    }

    #[test]
    fn an_argument_profile_adds_one_set() {
        let declared = sets(&[&["biffix"], &["biffix", "test"]]);
        let args = |a: &[&str]| strings(a);
        // None declared: the one set today's `nextflow config` ran with.
        assert_eq!(profile_sets(&[], &args(&[])).unwrap(), sets(&[&[]]));
        assert_eq!(
            profile_sets(&[], &args(&["-profile", "docker"])).unwrap(),
            sets(&[&["docker"]])
        );
        assert_eq!(profile_sets(&declared, &args(&["-params-file", "p.json"])).unwrap(), declared);
        // Exactly the value given, once.
        assert_eq!(
            profile_sets(&declared, &args(&["-profile=test,docker"])).unwrap(),
            sets(&[&["biffix"], &["biffix", "test"], &["test,docker"]])
        );
        assert_eq!(profile_sets(&declared, &args(&["-profile", "biffix,test"])).unwrap(), declared);
        assert_eq!(
            without_profile(&args(&["-profile", "x", "-params-file", "p.json", "-profile=y"])),
            args(&["-params-file", "p.json"])
        );
    }

    #[test]
    fn the_profile_alone_reaches_nextflow_config() {
        let args = |a: &[&str]| strings(a);
        assert_eq!(
            profile_args(&args(&["-params-file", "p.json", "-profile", "test,docker"])).unwrap(),
            args(&["-profile", "test,docker"])
        );
        assert_eq!(profile_args(&args(&["-profile=test"])).unwrap(), args(&["-profile", "test"]));
        assert!(profile_args(&args(&["-params-file", "p.json"])).unwrap().is_empty());
    }

    #[test]
    fn a_profile_without_a_value_is_refused() {
        let args = |a: &[&str]| strings(a);
        for given in [&["-params-file", "p.json", "-profile"][..], &["-profile="][..]] {
            match profile_args(&args(given)) {
                Err(CliError::InvalidInput(m)) => {
                    assert_eq!(
                        m,
                        "`-profile` after `--` needs a value (e.g. `-- -profile docker`)"
                    );
                }
                other => panic!("{given:?}: expected InvalidInput, got {other:?}"),
            }
            assert!(profile_sets(&[], &args(given)).is_err(), "{given:?}");
        }
    }

    #[test]
    fn under_no_profile_says_so() {
        let m = match under_profile(&[], NextflowError::NotInstalled) {
            NextflowError::Required(CliError::InvalidInput(m)) => m,
            other => panic!("expected Required, got {:?}", other.into_cli()),
        };
        assert!(m.contains("(this one: with no `-profile`)"), "{m}");
        let failed = NextflowError::Failed(CliError::Unclassified("boom".into()));
        match under_profile(&[], failed) {
            NextflowError::Required(e) => assert_eq!(e.to_string(), "with no `-profile`: boom"),
            other => panic!("expected Required, got {:?}", other.into_cli()),
        }
    }

    #[test]
    fn a_second_profile_is_refused() {
        let args = |a: &[&str]| strings(a);
        for given in [
            &["-profile", "test", "-profile", "docker"][..],
            &["-profile=test", "-params-file", "p.json", "-profile", "docker"][..],
            &["-profile=test", "-profile=docker"][..],
        ] {
            match profile_args(&args(given)) {
                Err(CliError::InvalidInput(m)) => assert!(
                    m.contains("`-profile` is given more than once after `--`")
                        && m.contains("-- -profile test,docker"),
                    "{given:?}: {m}"
                ),
                other => panic!("{given:?}: expected InvalidInput, got {other:?}"),
            }
            assert!(profile_sets(&[], &args(given)).is_err(), "{given:?}");
        }
    }
}
