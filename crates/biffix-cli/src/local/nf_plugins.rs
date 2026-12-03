//! A Nextflow workflow's own plugins (its `nextflow.config` `plugins {}`, e.g. nf-core's
//! nf-schema). The coordinator runs Nextflow offline, so they must be in the version's runtime
//! layer: `biffix inspect` reads them from the pipeline (`nextflow config`) into `biffix.yaml`'s
//! `plugins:`, `register` checks that list against the pipeline the same way, and pins each by the
//! sha256 of its registry zip for the runtime build. Under declared profiles, the same runs also
//! give each set's params, which [`crate::local::profile_params`] turns into what each profile
//! provides.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use biffix_api::NextflowPluginRequest;
use biffix_workflow::runtime::{
    parse_plugin_specs, plugin_zip_url, recipe_for, RuntimeRecipe, RUNTIME_NEXTFLOW_PLUGINS,
};
use reqwest::StatusCode;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::error::{CliError, CliResult};
use crate::local::profile_params::{Params, SetParams};
use crate::local::profile_sets::{
    announce, profile_flag, profile_label, profile_sets, under_profile,
};

/// The Nextflow runtime `engine_version` names, if biffix has one.
fn nextflow_recipe(engine_version: Option<&str>) -> Option<RuntimeRecipe> {
    let pinned =
        biffix_workflow::engines::check_engine_version("nextflow", engine_version?).ok()?;
    recipe_for("nextflow", pinned.version)
}

// ── Running Nextflow ─────────────────────────────────────────────────────────────────────────────

/// Why `nextflow` gave no answer.
pub(crate) enum NextflowError {
    /// `nextflow` is not on the PATH.
    NotInstalled,
    /// It ran and failed, or its output could not be read.
    Failed(CliError),
    /// It answered, and what the pipeline declares cannot run offline on biffix (an unversioned
    /// plugin, one of biffix's own at another version, an id `plugins:` could not hold).
    Invalid(CliError),
    /// It is not on the PATH, or failed, under a `-profile` set the workflow declares
    /// (`biffix.yaml` `profiles:`): the config of every run depends on it, so this is never only a
    /// warning. The error names the `-profile` value.
    Required(CliError),
}

impl NextflowError {
    /// As the error `biffix inspect` reports.
    pub(crate) fn into_cli(self) -> CliError {
        match self {
            NextflowError::NotInstalled => CliError::InvalidInput(
                "`nextflow` is not on your PATH; install Nextflow \
                 (https://www.nextflow.io/docs/latest/install.html) to inspect a Nextflow pipeline"
                    .into(),
            ),
            NextflowError::Failed(e) | NextflowError::Invalid(e) | NextflowError::Required(e) => e,
        }
    }
}

/// The Nextflow launcher: the `nextflow` on the PATH.
pub(crate) const NEXTFLOW: &str = "nextflow";

/// The variables that turn on Nextflow's agent mode from 26.04, any of them truthy (Nextflow's
/// `SysEnv.isAgentMode`). It prints `[PIPELINE]`/`[WORKDIR]`/`[SUCCESS]` lines to stdout around a
/// command's own output, so the JSON of `inspect -format json` would not parse. Cleared for every
/// `nextflow` biffix runs, since it reads their stdout (`biffix inspect` run by a coding agent).
const NEXTFLOW_AGENT_MODE_ENV: [&str; 3] = ["NXF_AGENT_MODE", "AGENT", "CLAUDECODE"];

/// `<nextflow>`, outside agent mode ([`NEXTFLOW_AGENT_MODE_ENV`]).
fn nextflow_command(nextflow: &str) -> Command {
    let mut cmd = Command::new(nextflow);
    for var in NEXTFLOW_AGENT_MODE_ENV {
        cmd.env_remove(var);
    }
    cmd
}

/// An empty config file, passed as a global `-c` to a `nextflow config` under a `-profile`:
/// Nextflow checks that a profile exists only when it read a config file, so without one (a
/// pipeline with no `nextflow.config`) `nextflow config -profile x` succeeds where the run, which
/// always has biffix's own `-c`, fails with "Unknown configuration profile". It adds nothing.
/// Nextflow (and so this check) runs on POSIX hosts only, where `/dev/null` reads as an empty file.
const EMPTY_CONFIG: &str = "/dev/null";

/// What `nextflow config` and `nextflow inspect` evaluate in a checkout: its entrypoint `path`
/// (root-relative, as `register` records it and the coordinator runs it), so they read the configs
/// the run reads (the root's and the entrypoint directory's), or `.` when it cannot be resolved.
/// A bare file name (`main.nf`) is given a `./`: Nextflow takes the base directory of a target with
/// no directory part to be `/`, so a config's `${projectDir}` would not resolve to the checkout.
pub(crate) fn nextflow_target(entrypoint: Option<&str>) -> String {
    match entrypoint {
        None => ".".to_string(),
        Some(path) if path.contains('/') || path == "." => path.to_string(),
        Some(path) => format!("./{path}"),
    }
}

/// Run `<nextflow> [<global>] <command> <args> <target>` in `root`; its stdout. `global` are
/// options before the command (Nextflow's `-c` is one); `target` is the entrypoint
/// ([`nextflow_target`]).
pub(crate) fn try_run_nextflow(
    nextflow: &str,
    root: &Path,
    global: &[String],
    command: &str,
    args: &[String],
    target: &str,
) -> Result<String, NextflowError> {
    let output = nextflow_command(nextflow)
        .args(global)
        .arg(command)
        .args(args)
        .arg(target)
        .current_dir(root)
        .output()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => NextflowError::NotInstalled,
            _ => NextflowError::Failed(CliError::Unclassified(format!(
                "running `nextflow {command}`: {e}"
            ))),
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail: Vec<&str> = stderr.lines().rev().take(10).collect();
        return Err(NextflowError::Failed(CliError::InvalidInput(format!(
            "`nextflow {command}` failed ({}):\n{}",
            output.status,
            tail.into_iter().rev().collect::<Vec<_>>().join("\n")
        ))));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Run `nextflow <command> <args> <target>` in `root`; its stdout.
pub(crate) fn run_nextflow(
    root: &Path,
    command: &str,
    args: &[String],
    target: &str,
) -> Result<String, NextflowError> {
    try_run_nextflow(NEXTFLOW, root, &[], command, args, target)
}

// ── What the pipeline declares ───────────────────────────────────────────────────────────────────

/// The JSON document a `nextflow` command printed: from the first line that opens an object.
/// Nextflow 26.04 prints its own lines to stdout ahead of it (`Downloading plugin …`,
/// `WARN: Unrecognized config option …`), which never start with `{`.
pub(crate) fn json_document(stdout: &str) -> &str {
    let mut offset = 0;
    for line in stdout.split_inclusive('\n') {
        if line.trim_start().starts_with('{') {
            return &stdout[offset..];
        }
        offset += line.len();
    }
    stdout
}

/// The keys biffix reads of `nextflow config -output json`'s document, parsed once per run; each
/// is checked only when read ([`Self::plugins`], [`Self::params`]), so a bad `params` never fails
/// a pipeline whose params are not read.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct ConfigDoc {
    #[serde(default)]
    plugins: Option<serde_json::Value>,
    #[serde(default)]
    params: Option<serde_json::Value>,
}

impl ConfigDoc {
    /// The document `nextflow config -output json` printed ([`json_document`]).
    pub(crate) fn parse(stdout: &str) -> CliResult<Self> {
        serde_json::from_str(json_document(stdout)).map_err(|e| {
            CliError::Unclassified(format!("`nextflow config` printed no JSON document: {e}"))
        })
    }

    /// Its `plugins` list (none when it has no key).
    fn plugins(&self) -> CliResult<Vec<String>> {
        match &self.plugins {
            None | Some(serde_json::Value::Null) => Ok(Vec::new()),
            Some(serde_json::Value::Array(items)) => items
                .iter()
                .map(|i| {
                    i.as_str().map(str::to_string).ok_or_else(|| {
                        CliError::Unclassified(format!(
                            "`nextflow config`: a plugin is not a string: {i}"
                        ))
                    })
                })
                .collect(),
            Some(other) => Err(CliError::Unclassified(format!(
                "`nextflow config`: `plugins` is not a list: {other}"
            ))),
        }
    }

    /// Its `params` map (empty when it has no key), moved out.
    pub(crate) fn params(self) -> CliResult<Params> {
        match self.params {
            None | Some(serde_json::Value::Null) => Ok(Params::new()),
            Some(serde_json::Value::Object(m)) => Ok(m),
            Some(other) => Err(CliError::Unclassified(format!(
                "`nextflow config`: `params` is not a map: {other}"
            ))),
        }
    }
}

/// The plugins the pipeline at `root` declares, as `biffix.yaml`'s `plugins:` would list them
/// ([`pipeline_plugins`]), read with `nextflow config -output json <target>` (the entrypoint,
/// [`nextflow_target`]) once per profile set ([`profile_sets`] of the declared `passes` and the
/// `-profile` among `args`) and merged as a union. Under a `-profile`, an empty config is passed
/// too ([`EMPTY_CONFIG`]), so an unknown profile is refused as the run refuses it. With `passes`
/// (declared profiles), a `nextflow` missing or failing is [`NextflowError::Required`], naming the
/// `-profile`. A plugin two sets declare at different versions is [`NextflowError::Invalid`],
/// naming both sets: the runtime carries one version of each. biffix's own runtime plugins are
/// exempt from that comparison (each spec is still checked against the runtime's pin,
/// [`pipeline_plugins`]). `biffix inspect` and `register` both read them this way.
///
/// With `passes`, each set's params come back too, read from the same runs, for the names each
/// profile provides ([`crate::local::profile_params`]); without, none.
pub(crate) fn detect(
    root: &Path,
    target: &str,
    args: &[String],
    engine_version: Option<&str>,
    passes: &[Vec<String>],
) -> Result<(Vec<String>, SetParams), NextflowError> {
    evaluate_with(NEXTFLOW, root, target, args, engine_version, passes)
}

/// The `-c` ahead of `nextflow config` for the profile set `set` ([`EMPTY_CONFIG`] under one).
fn config_global(set: &[String]) -> Vec<String> {
    if set.is_empty() {
        Vec::new()
    } else {
        vec!["-c".to_string(), EMPTY_CONFIG.to_string()]
    }
}

/// `nextflow <global> config -output json <target>` in `root` under the profile set `profiles`,
/// parsed ([`ConfigDoc`]).
pub(crate) fn config_doc(
    nextflow: &str,
    root: &Path,
    global: &[String],
    target: &str,
    profiles: &[String],
) -> Result<ConfigDoc, NextflowError> {
    let args =
        [["-output".to_string(), "json".to_string()].as_slice(), &profile_flag(profiles)].concat();
    let json = try_run_nextflow(nextflow, root, global, "config", &args, target)?;
    ConfigDoc::parse(&json).map_err(NextflowError::Failed)
}

/// [`detect`], with `nextflow` for the binary.
fn evaluate_with(
    nextflow: &str,
    root: &Path,
    target: &str,
    args: &[String],
    engine_version: Option<&str>,
    passes: &[Vec<String>],
) -> Result<(Vec<String>, SetParams), NextflowError> {
    let mut params = Vec::new();
    // Every spec any set declares, biffix's own included: `pipeline_plugins` checks each.
    let mut declared = BTreeSet::new();
    // Each plugin id → the first spec declaring it and the set it was declared under.
    let mut first: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
    let sets = profile_sets(passes, args).map_err(NextflowError::Invalid)?;
    for (i, set) in sets.iter().enumerate() {
        announce(!passes.is_empty(), "config", set, i + 1, sets.len());
        let named = |e| if passes.is_empty() { e } else { under_profile(set, e) };
        let doc = config_doc(nextflow, root, &config_global(set), target, set).map_err(named)?;
        let one = doc.plugins().map_err(|e| named(NextflowError::Failed(e)))?;
        if !passes.is_empty() {
            let p = doc.params().map_err(|e| named(NextflowError::Failed(e)))?;
            params.push((set.clone(), p));
        }
        for spec in one {
            let id = split_spec(&spec).0;
            // biffix's own resolve to the runtime's version, unversioned or pinned to it; any
            // other version is refused by `pipeline_plugins`, whichever set declares it.
            if !RUNTIME_NEXTFLOW_PLUGINS.contains(&id) {
                match first.entry(id.to_string()) {
                    Entry::Occupied(o) if o.get().0 != spec && o.get().1 != *set => {
                        let id = o.key();
                        let (seen, seen_set) = o.get();
                        return Err(NextflowError::Invalid(CliError::InvalidInput(format!(
                            "the pipeline declares the Nextflow plugin `{id}` at different \
                             versions under different profiles: {seen} (with {}) and {spec} \
                             (with {}); biffix builds one version of each plugin into the \
                             runtime, so declare the same version under every profile",
                            profile_label(seen_set),
                            profile_label(set)
                        ))));
                    }
                    // The same spec, or a second one in the same set (refused below, as a
                    // plugin declared more than once).
                    Entry::Occupied(_) => {}
                    Entry::Vacant(v) => {
                        v.insert((spec.clone(), set.clone()));
                    }
                }
            }
            declared.insert(spec);
        }
    }
    let declared: Vec<String> = declared.into_iter().collect();
    let plugins = pipeline_plugins(&declared, engine_version).map_err(NextflowError::Invalid)?;
    Ok((plugins, params))
}

/// The plugins a pipeline declares (`nextflow config`'s `plugins`) as `biffix.yaml`'s `plugins:`
/// lists them: sorted, `id@version`, without the ones biffix's own runtime provides (nf-amazon,
/// nf-cloudcache, nf-biffix), unversioned or at the versions the runtime of `engine_version`
/// carries. Any other unversioned plugin, one of biffix's at another version, or a plugin
/// `biffix.yaml` could not declare is an error for the author.
fn pipeline_plugins<S: AsRef<str>>(
    declared: &[S],
    engine_version: Option<&str>,
) -> CliResult<Vec<String>> {
    let recipe = nextflow_recipe(engine_version);
    let mut keep = Vec::new();
    for entry in declared {
        let entry = entry.as_ref();
        let (id, version) = match entry.split_once('@') {
            Some((id, version)) => (id, Some(version)),
            None => (entry, None),
        };
        if RUNTIME_NEXTFLOW_PLUGINS.contains(&id) {
            // Unversioned, Nextflow resolves it offline to the one the layer carries.
            let Some(version) = version else { continue };
            match recipe.as_ref().and_then(|r| r.runtime_plugin_version(id)) {
                Some(pinned) if pinned == version => continue,
                Some(pinned) => {
                    return Err(CliError::InvalidInput(format!(
                        "nextflow.config declares {entry}, but biffix's runtime for Nextflow {} \
                         carries {id}@{pinned}; declare that version, or none, or drop it",
                        engine_version.unwrap_or_default()
                    )))
                }
                None => {
                    return Err(CliError::InvalidInput(format!(
                        "nextflow.config declares {entry}, which biffix's runtime provides; set a \
                         supported `engine_version` in biffix.yaml so its version can be checked"
                    )))
                }
            }
        }
        if version.is_none() {
            return Err(CliError::InvalidInput(format!(
                "nextflow.config declares the plugin `{entry}` without a version; pin one in \
                 nextflow.config (`id '{entry}@<version>'`): biffix runs Nextflow offline, so it \
                 cannot fetch the latest"
            )));
        }
        keep.push(entry);
    }
    let parsed = parse_plugin_specs(&keep)
        .map_err(|e| CliError::InvalidInput(format!("nextflow.config: {e}")))?;
    Ok(parsed.into_iter().map(|(id, version)| format!("{id}@{version}")).collect())
}

/// `id@version` as `(id, version)` (`(spec, "")` without an `@`), for comparing lists.
fn split_spec(spec: &str) -> (&str, &str) {
    spec.split_once('@').unwrap_or((spec, ""))
}

/// Whether `listed` (`biffix.yaml`'s `plugins:`) is a different set of `(id, version)` from
/// `detected` (the pipeline's). Order does not count.
pub(crate) fn plugins_changed(detected: &[String], listed: &[String]) -> bool {
    fn set(l: &[String]) -> BTreeSet<(&str, &str)> {
        l.iter().map(|s| split_spec(s)).collect()
    }
    set(detected) != set(listed)
}

/// The `detected` plugins (`id@version`) that `listed` (`biffix.yaml`'s, checked) lacks at that
/// version. `listed` may hold more: a profile can add plugins.
fn undeclared(detected: &[String], listed: &[(String, String)]) -> Vec<String> {
    let listed: BTreeSet<(&str, &str)> =
        listed.iter().map(|(id, v)| (id.as_str(), v.as_str())).collect();
    detected.iter().filter(|d| !listed.contains(&split_spec(d))).cloned().collect()
}

/// The `id` entries (`id 'x@1'` or `id "x@1"`) of the `plugins { … }` blocks in a
/// `nextflow.config`'s text: a text read, which sees neither `includeConfig` nor profiles.
fn config_text_plugins(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("plugins") {
        let before = &rest[..at];
        let after = &rest[at + "plugins".len()..];
        rest = after;
        // The `plugins` scope itself: at the start of a statement, followed by `{`.
        let starts_statement =
            before.chars().next_back().is_none_or(|c| c.is_whitespace() || c == ';' || c == '}');
        let Some(body) = after.trim_start().strip_prefix('{') else {
            continue;
        };
        if !starts_statement {
            continue;
        }
        let body = &body[..body.find('}').unwrap_or(body.len())];
        for stmt in body.split(['\n', ';']) {
            let Some(arg) = stmt.trim().strip_prefix("id") else {
                continue;
            };
            let arg = arg.trim();
            for q in ['\'', '"'] {
                if let Some(spec) = arg.strip_prefix(q).and_then(|a| a.split(q).next()) {
                    out.push(spec.to_string());
                }
            }
        }
    }
    out
}

/// Check `biffix.yaml`'s `plugins:` (`listed`, checked) against what the pipeline at `root`
/// declares for its `entrypoint` (as `register` records it), read as `biffix inspect` reads it
/// (under each declared profile set in `passes`, or none without; with `passes`, a `nextflow`
/// missing or failing is an error naming the `-profile`, [`detect`]): every plugin it declares
/// must be listed at that version, else every run fails offline, so that is an error, as is a
/// declared plugin that cannot run offline at all ([`pipeline_plugins`]). Without `nextflow` on
/// the PATH, `nextflow.config` next to the entrypoint is read as text instead, and what it names
/// beyond biffix's own plugins and `listed` is only a warning (the text read misses
/// `includeConfig`). A `nextflow config` that fails is also only a warning. Both are warnings
/// only when no profiles are declared (`passes` empty); with them, either is an error.
///
/// With `passes`, the answer is each set's params ([`Params`], read from the same runs, as
/// [`detect`] returns them). Without, it is empty.
pub(crate) fn check_declared(
    root: &Path,
    entrypoint: &str,
    listed: &[(String, String)],
    engine_version: &str,
    passes: &[Vec<String>],
) -> CliResult<SetParams> {
    check_declared_with(NEXTFLOW, root, entrypoint, listed, engine_version, passes)
}

fn check_declared_with(
    nextflow: &str,
    root: &Path,
    entrypoint: &str,
    listed: &[(String, String)],
    engine_version: &str,
    passes: &[Vec<String>],
) -> CliResult<SetParams> {
    let lists = || listed.iter().map(|(id, v)| format!("{id}@{v}")).collect::<Vec<_>>().join(", ");
    let target = nextflow_target(Some(entrypoint));
    match evaluate_with(nextflow, root, &target, &[], Some(engine_version), passes) {
        Ok((detected, params)) => {
            let missing = undeclared(&detected, listed);
            if !missing.is_empty() {
                return Err(missing_error(&missing, &lists()));
            }
            Ok(params)
        }
        // What it declares cannot run offline whatever `plugins:` lists.
        Err(NextflowError::Invalid(e) | NextflowError::Required(e)) => Err(e),
        Err(NextflowError::Failed(e)) => {
            teprintln!(
                "[biffix] warning: could not read the pipeline's Nextflow plugins to check \
                 biffix.yaml `plugins:` against them: {e}"
            );
            Ok(Vec::new())
        }
        Err(NextflowError::NotInstalled) => {
            warn_from_config_text(root, entrypoint, listed, &lists());
            Ok(Vec::new())
        }
    }
}

/// The error for `missing`, plugins the pipeline declares that `biffix.yaml` (listing `lists`)
/// does not.
fn missing_error(missing: &[String], lists: &str) -> CliError {
    CliError::InvalidInput(format!(
        "the pipeline declares Nextflow plugins biffix.yaml `plugins:` does not list at \
         that version: {} (biffix.yaml lists [{lists}]); biffix runs Nextflow offline, so \
         every run would fail. Run `biffix inspect --write` to set `plugins:`",
        missing.join(", "),
    ))
}

/// Without `nextflow`: warn about the plugins `nextflow.config` next to the entrypoint names, as
/// text, beyond biffix's own and `listed` (`lists`).
fn warn_from_config_text(root: &Path, entrypoint: &str, listed: &[(String, String)], lists: &str) {
    // The entrypoint's directory, or the entrypoint itself when it names one.
    let entry = root.join(entrypoint);
    let dir = if entry.is_dir() {
        entry
    } else {
        entry.parent().map_or_else(|| root.to_path_buf(), Path::to_path_buf)
    };
    let Ok(text) = std::fs::read_to_string(dir.join("nextflow.config")) else {
        return;
    };
    let ids: BTreeSet<&str> = listed.iter().map(|(id, _)| id.as_str()).collect();
    let missing: Vec<String> = config_text_plugins(&text)
        .into_iter()
        .filter(|spec| {
            let (id, version) = split_spec(spec);
            !RUNTIME_NEXTFLOW_PLUGINS.contains(&id)
                && if version.is_empty() {
                    !ids.contains(id)
                } else {
                    !listed.iter().any(|(i, v)| i == id && v == version)
                }
        })
        .collect();
    if !missing.is_empty() {
        teprintln!(
            "[biffix] warning: nextflow.config declares Nextflow plugins biffix.yaml \
             `plugins:` does not list: {} (biffix.yaml lists [{lists}]); runs would fail \
             (biffix runs Nextflow offline). `nextflow` is not on your PATH, so only \
             nextflow.config's text was read; run `biffix inspect --write` where Nextflow \
             is installed",
            missing.join(", "),
        );
    }
}

// ── Pinning ──────────────────────────────────────────────────────────────────────────────────────

/// How a plugin zip is downloaded to pin it.
struct Download {
    /// Refused once the body passes this, so a wrong URL cannot run forever.
    max_bytes: u64,
    /// One attempt's timeout.
    timeout: Duration,
    /// Attempts in all (a dropped connection, a 5xx or a body that breaks off is retried).
    attempts: u32,
    /// The wait before the second attempt, doubled each time after.
    backoff: Duration,
}

/// The registry's plugin zips (the largest plugins are a few tens of MiB).
const REGISTRY: Download = Download {
    max_bytes: 200 * 1024 * 1024,
    timeout: Duration::from_secs(300),
    attempts: 4,
    backoff: Duration::from_secs(1),
};

/// One download attempt's failure, and whether another attempt may succeed.
enum Failure {
    Retry(CliError),
    Fatal(CliError),
}

/// The sha256 (hex) of the file at `url` (`what`, e.g. `nf-schema@2.7.2`, names it in errors),
/// hashed as it streams, retried per `d`. A public download: no credential is ever sent.
async fn download_sha256(
    http: &reqwest::Client,
    url: &str,
    what: &str,
    d: &Download,
) -> CliResult<String> {
    let mut wait = d.backoff;
    for attempt in 1..=d.attempts {
        match download_once(http, url, what, d).await {
            Ok(sha) => return Ok(sha),
            Err(Failure::Fatal(e)) => return Err(e),
            Err(Failure::Retry(e)) if attempt == d.attempts => return Err(e),
            Err(Failure::Retry(e)) => {
                teprintln!("[biffix] {e}; retrying");
                tokio::time::sleep(wait).await;
                wait = wait.saturating_mul(2);
            }
        }
    }
    unreachable!("at least one attempt")
}

async fn download_once(
    http: &reqwest::Client,
    url: &str,
    what: &str,
    d: &Download,
) -> Result<String, Failure> {
    let at = |m: String| format!("downloading Nextflow plugin {what} from {url}: {m}");
    let mut resp = http.get(url).timeout(d.timeout).send().await.map_err(|e| {
        Failure::Retry(CliError::Unavailable(at(CliError::unreachable(
            "the Nextflow plugin registry",
            &e,
        )
        .to_string())))
    })?;
    let status = resp.status();
    if status == StatusCode::NOT_FOUND {
        return Err(Failure::Fatal(CliError::InvalidInput(format!(
            "the Nextflow plugin registry has no {what} ({url}); check `plugins:` in biffix.yaml"
        ))));
    }
    if !status.is_success() {
        let m = at(format!("the Nextflow plugin registry answered {status}"));
        return Err(
            if status.is_server_error()
                || status == StatusCode::TOO_MANY_REQUESTS
                || status == StatusCode::REQUEST_TIMEOUT
            {
                Failure::Retry(CliError::Unavailable(m))
            } else {
                Failure::Fatal(CliError::Unclassified(m))
            },
        );
    }
    let too_large = || {
        Failure::Fatal(CliError::InvalidInput(at(format!(
            "larger than {} MiB",
            d.max_bytes / (1024 * 1024)
        ))))
    };
    if resp.content_length().is_some_and(|n| n > d.max_bytes) {
        return Err(too_large());
    }
    let mut hasher = Sha256::new();
    let mut read: u64 = 0;
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                read += chunk.len() as u64;
                if read > d.max_bytes {
                    return Err(too_large());
                }
                hasher.update(&chunk);
            }
            Ok(None) => break,
            Err(e) => {
                return Err(Failure::Retry(CliError::Unavailable(at(format!(
                    "the download broke off: {e}"
                )))))
            }
        }
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Pin each of `plugins` (`(id, version)`, checked) by the sha256 of its zip, downloaded from the
/// Nextflow plugin registry (public; needs no biffix session).
pub(crate) async fn pin(plugins: &[(String, String)]) -> CliResult<Vec<NextflowPluginRequest>> {
    pin_with(&reqwest::Client::new(), plugin_zip_url, &REGISTRY, plugins).await
}

async fn pin_with(
    http: &reqwest::Client,
    url_of: impl Fn(&str, &str) -> String,
    d: &Download,
    plugins: &[(String, String)],
) -> CliResult<Vec<NextflowPluginRequest>> {
    let mut out = Vec::with_capacity(plugins.len());
    for (id, version) in plugins {
        let sha256 =
            download_sha256(http, &url_of(id, version), &format!("{id}@{version}"), d).await?;
        teprintln!("[biffix] Nextflow plugin {id}@{version} (sha256 {sha256})");
        out.push(NextflowPluginRequest { id: id.clone(), version: version.clone(), sha256 });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    fn err(r: CliResult<Vec<String>>) -> String {
        match r.unwrap_err() {
            CliError::InvalidInput(m) => m,
            other => panic!("expected InvalidInput, got {other:?}"),
        }
    }

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(std::string::ToString::to_string).collect()
    }

    /// [`detect`]'s plugins, with `nextflow` for the binary.
    fn detect_with(
        nextflow: &str,
        root: &Path,
        target: &str,
        args: &[String],
        engine_version: Option<&str>,
        passes: &[Vec<String>],
    ) -> Result<Vec<String>, NextflowError> {
        evaluate_with(nextflow, root, target, args, engine_version, passes)
            .map(|(plugins, _)| plugins)
    }

    #[test]
    fn the_pipeline_s_plugins_are_listed_without_biffix_s_own() {
        assert_eq!(
            pipeline_plugins(
                &["nf-schema@2.7.2", "nf-amazon@3.4.4", "nf-prov@1.4.0", "nf-biffix@0.8.2"],
                Some("25.10.4")
            )
            .unwrap(),
            ["nf-prov@1.4.0", "nf-schema@2.7.2"]
        );
        // On Nextflow 26 the runtime carries that release's own nf-amazon.
        assert_eq!(
            pipeline_plugins(&["nf-amazon@3.12.1", "nf-schema@2.7.3"], Some("26.10.5")).unwrap(),
            ["nf-schema@2.7.3"]
        );
        assert!(pipeline_plugins::<&str>(&[], None).unwrap().is_empty());
        // Without biffix's own, no engine_version is needed.
        assert_eq!(pipeline_plugins(&["nf-schema@2.7.2"], None).unwrap(), ["nf-schema@2.7.2"]);
        // Unversioned, biffix's own resolve offline to the layer's: dropped, engine_version or not.
        assert_eq!(
            pipeline_plugins(&["nf-amazon", "nf-biffix", "nf-cloudcache", "nf-schema@2.7.2"], None)
                .unwrap(),
            ["nf-schema@2.7.2"]
        );
    }

    #[test]
    fn a_plugin_the_runtime_cannot_carry_is_the_author_s_to_fix() {
        let m = err(pipeline_plugins(&["nf-schema"], Some("25.10.4")));
        assert!(m.contains("without a version") && m.contains("offline"), "{m}");
        let m = err(pipeline_plugins(&["nf-amazon@3.0.0"], Some("25.10.4")));
        assert!(m.contains("runtime for Nextflow 25.10.4 carries nf-amazon@3.4.4"), "{m}");
        // 25.10's nf-amazon is not 26.10's.
        let m = err(pipeline_plugins(&["nf-amazon@3.4.4"], Some("26.10.5")));
        assert!(m.contains("runtime for Nextflow 26.10.5 carries nf-amazon@3.12.1"), "{m}");
        let m = err(pipeline_plugins(&["nf-amazon@3.4.4"], None));
        assert!(m.contains("engine_version"), "{m}");
        let m = err(pipeline_plugins(&["nf-schema@2.7.2", "nf-schema@2.7.3"], None));
        assert!(m.contains("more than once"), "{m}");
        let m = err(pipeline_plugins(&["nf-schema@>=2.0"], None));
        assert!(m.contains("one exact release"), "{m}");
    }

    #[test]
    fn plugins_change_only_as_a_set() {
        let a = strings(&["nf-a@1", "nf-a-b@1"]);
        let b = strings(&["nf-a-b@1", "nf-a@1"]);
        assert!(!plugins_changed(&a, &b));
        assert!(!plugins_changed(&b, &a));
        assert!(plugins_changed(&a, &strings(&["nf-a@1", "nf-a-b@2"])));
        assert!(plugins_changed(&a, &strings(&["nf-a@1"])));
        assert!(plugins_changed(&[], &strings(&["nf-a@1"])));
        assert!(!plugins_changed(&[], &[]));
    }

    #[test]
    fn biffix_yaml_must_list_every_detected_plugin_at_its_version() {
        let detected = strings(&["nf-prov@1.4.0", "nf-schema@2.8.0"]);
        assert_eq!(
            undeclared(&detected, &listed(&[("nf-schema", "2.7.2")])),
            ["nf-prov@1.4.0", "nf-schema@2.8.0"]
        );
        // A superset is fine: a profile can add plugins.
        assert!(undeclared(
            &detected,
            &listed(&[("nf-prov", "1.4.0"), ("nf-schema", "2.8.0"), ("nf-x", "1.0.0")])
        )
        .is_empty());
        assert!(undeclared(&[], &[]).is_empty());
    }

    #[test]
    fn a_config_s_plugins_block_is_read_from_its_text() {
        assert_eq!(
            config_text_plugins(
                "manifest { name = 'x' }\nplugins {\n  id 'nf-schema@2.7.2'\n  id \"nf-prov\"\n}\n"
            ),
            ["nf-schema@2.7.2", "nf-prov"]
        );
        assert_eq!(
            config_text_plugins("  plugins{ id 'nf-schema@2.7.2'; id 'nf-amazon' }"),
            ["nf-schema@2.7.2", "nf-amazon"]
        );
        assert!(config_text_plugins("params.plugins = 1\n// no plugins here\n").is_empty());
        assert!(config_text_plugins("pluginsDir = 'x'\nmyplugins { id 'x@1' }\n").is_empty());
    }

    fn listed(l: &[(&str, &str)]) -> Vec<(String, String)> {
        l.iter().map(|(i, v)| (i.to_string(), v.to_string())).collect()
    }

    #[test]
    fn without_nextflow_the_config_text_is_checked_and_only_warned_about() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(
            dir.path().join("sub/nextflow.config"),
            "plugins { id 'nf-schema@2.7.2' }\n",
        )
        .unwrap();
        let missing = dir.path().join("no-such-nextflow");
        let check = |entrypoint: &str| {
            check_declared_with(
                missing.to_str().unwrap(),
                dir.path(),
                entrypoint,
                &[],
                "25.10.4",
                &[],
            )
        };
        assert!(check("sub/main.nf").is_ok());
        // A missing config is nothing to check.
        assert!(check("main.nf").is_ok());
    }

    /// A stand-in `nextflow` whose `config` prints `json` (or fails).
    #[cfg(unix)]
    fn fake_nextflow(dir: &Path, json: Option<&str>) -> String {
        use std::os::unix::fs::PermissionsExt;
        let exe = dir.join("nextflow");
        let body = match json {
            Some(json) => {
                format!("#!/bin/sh\ncase \" $* \" in *' config '*) ;; *) exit 9 ;; esac\ncat <<'EOF'\n{json}\nEOF\n")
            }
            None => "#!/bin/sh\necho 'ERROR ~ cannot parse config' >&2\nexit 1\n".into(),
        };
        std::fs::write(&exe, body).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        exe.to_str().unwrap().to_string()
    }

    #[cfg(unix)]
    #[test]
    fn register_refuses_a_plugins_list_that_drifted_from_the_pipeline() {
        let dir = tempfile::tempdir().unwrap();
        let nf = fake_nextflow(
            dir.path(),
            Some(r#"{"plugins": ["nf-schema@2.8.0", "nf-amazon", "nf-biffix@0.8.2"]}"#),
        );
        let check = |l: &[(&str, &str)]| {
            check_declared_with(&nf, dir.path(), "main.nf", &listed(l), "25.10.4", &[])
        };
        // Matches (biffix's own are not listed); a superset is fine too.
        assert!(check(&[("nf-schema", "2.8.0")]).is_ok());
        assert!(check(&[("nf-schema", "2.8.0"), ("nf-prov", "1.4.0")]).is_ok());
        for stale in [&[("nf-schema", "2.7.2")][..], &[]] {
            match check(stale).unwrap_err() {
                CliError::InvalidInput(m) => assert!(
                    m.contains("does not list at that version: nf-schema@2.8.0")
                        && m.contains("biffix inspect --write"),
                    "{m}"
                ),
                other => panic!("expected InvalidInput, got {other:?}"),
            }
        }
        // A declared plugin that cannot run offline (unversioned) is refused, whatever is listed.
        let bad = tempfile::tempdir().unwrap();
        let nf = fake_nextflow(bad.path(), Some(r#"{"plugins": ["nf-prov"]}"#));
        match check_declared_with(&nf, dir.path(), "main.nf", &[], "25.10.4", &[]).unwrap_err() {
            CliError::InvalidInput(m) => assert!(m.contains("without a version"), "{m}"),
            other => panic!("expected InvalidInput, got {other:?}"),
        }
        // A `nextflow config` that fails only warns.
        let failing = tempfile::tempdir().unwrap();
        let nf = fake_nextflow(failing.path(), None);
        assert!(check_declared_with(&nf, dir.path(), "main.nf", &[], "25.10.4", &[]).is_ok());
    }

    /// A stand-in `nextflow` running `body` (a shell script's lines after the `#!`).
    #[cfg(unix)]
    fn fake_script(dir: &Path, body: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let exe = dir.join("nextflow");
        std::fs::write(&exe, format!("#!/bin/sh\n{body}")).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        exe.to_str().unwrap().to_string()
    }

    fn sets(list: &[&[&str]]) -> Vec<Vec<String>> {
        list.iter().map(|s| strings(s)).collect()
    }

    #[cfg(unix)]
    #[test]
    fn plugins_union_over_passes() {
        let dir = tempfile::tempdir().unwrap();
        let nf = fake_script(
            dir.path(),
            "case \" $* \" in *' config '*) ;; *) exit 9 ;; esac\n\
             case \"$*\" in\n\
             *'-profile biffix,test'*) echo '{\"plugins\": [\"nf-schema@2.7.2\", \"nf-prov@1.4.0\"]}' ;;\n\
             *'-profile biffix'*) echo '{\"plugins\": [\"nf-schema@2.7.2\"]}' ;;\n\
             *'-profile'*) exit 8 ;;\n\
             *) echo '{}' ;;\n\
             esac\n",
        );
        let passes = sets(&[&["biffix"], &["biffix", "test"]]);
        let got =
            detect_with(&nf, dir.path(), "main.nf", &[], Some("25.10.4"), &passes).ok().unwrap();
        assert_eq!(got, ["nf-prov@1.4.0", "nf-schema@2.7.2"]);
        // Register checks the union: a plugin only one profile adds must be listed too.
        let m = match check_declared_with(
            &nf,
            dir.path(),
            "main.nf",
            &listed(&[("nf-schema", "2.7.2")]),
            "25.10.4",
            &passes,
        )
        .unwrap_err()
        {
            CliError::InvalidInput(m) => m,
            other => panic!("expected InvalidInput, got {other:?}"),
        };
        assert!(m.contains("does not list at that version: nf-prov@1.4.0"), "{m}");
        check_declared_with(
            &nf,
            dir.path(),
            "main.nf",
            &listed(&[("nf-schema", "2.7.2"), ("nf-prov", "1.4.0")]),
            "25.10.4",
            &passes,
        )
        .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn pass_failure_names_profile() {
        let dir = tempfile::tempdir().unwrap();
        let nf = fake_script(
            dir.path(),
            "case \"$*\" in *biffix,typo*) echo 'ERROR ~ Unknown configuration profile' >&2; \
             exit 1 ;; esac\necho '{}'\n",
        );
        let passes = sets(&[&["biffix"], &["biffix", "typo"]]);
        match detect_with(&nf, dir.path(), "main.nf", &[], Some("25.10.4"), &passes) {
            Err(NextflowError::Required(CliError::InvalidInput(m))) => {
                assert!(
                    m.starts_with("with `-profile biffix,typo`: ")
                        && m.contains("Unknown configuration"),
                    "{m}"
                );
            }
            Err(e) => panic!("expected Required, got {:?}", e.into_cli()),
            Ok(p) => panic!("expected an error, got {p:?}"),
        }
        // Register refuses it, where without profiles a failing `nextflow config` only warns.
        let err =
            check_declared_with(&nf, dir.path(), "main.nf", &[], "25.10.4", &passes).unwrap_err();
        assert!(err.to_string().starts_with("with `-profile biffix,typo`: "), "{err}");
        // Without profiles nothing names `biffix,typo`, so the same fake succeeds.
        check_declared_with(&nf, dir.path(), "main.nf", &[], "25.10.4", &[]).unwrap();
    }

    #[test]
    fn missing_nextflow_is_error_with_profiles() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("nextflow.config"), "plugins { id 'nf-schema@2.7.2' }\n")
            .unwrap();
        let missing = dir.path().join("no-such-nextflow");
        let missing = missing.to_str().unwrap();
        let passes = sets(&[&["biffix"], &["biffix", "test"]]);
        let err = check_declared_with(missing, dir.path(), "main.nf", &[], "25.10.4", &passes)
            .unwrap_err();
        let m = err.to_string();
        // The first set, named whole: `biffix` alone, not a prefix of `biffix,test`.
        assert!(
            m.contains("not on your PATH") && m.contains("(this one: with `-profile biffix`)"),
            "{m}"
        );
        // Still only a warning without profiles (the config text is read instead).
        check_declared_with(missing, dir.path(), "main.nf", &[], "25.10.4", &[]).unwrap();
    }

    /// Nextflow 26 in agent mode surrounds a command's stdout with its own status lines; biffix
    /// clears the variables that turn it on, whatever its own environment.
    #[test]
    fn nextflow_runs_without_agent_mode() {
        let cmd = nextflow_command("nextflow");
        let removed: std::collections::BTreeSet<_> =
            cmd.get_envs().filter(|(_, v)| v.is_none()).map(|(k, _)| k.to_str().unwrap()).collect();
        // Nextflow 26's SysEnv.isAgentMode reads exactly these.
        assert_eq!(removed, ["AGENT", "CLAUDECODE", "NXF_AGENT_MODE"].into());
    }

    #[cfg(unix)]
    #[test]
    fn detection_reads_the_pipeline_s_plugins_through_nextflow_config() {
        let dir = tempfile::tempdir().unwrap();
        let nf =
            fake_nextflow(dir.path(), Some(r#"{"plugins": ["nf-schema@2.7.2", "nf-prov@1.4.0"]}"#));
        let got = detect_with(&nf, dir.path(), "main.nf", &[], Some("25.10.4"), &[]).ok().unwrap();
        assert_eq!(got, ["nf-prov@1.4.0", "nf-schema@2.7.2"]);
        let missing = dir.path().join("none");
        assert!(matches!(
            detect_with(missing.to_str().unwrap(), dir.path(), "main.nf", &[], None, &[]),
            Err(NextflowError::NotInstalled)
        ));
    }

    #[test]
    fn the_json_document_starts_at_its_first_object_line() {
        assert_eq!(json_document("{}"), "{}");
        assert_eq!(json_document("WARN: x\n  {\"a\": 1}\n"), "  {\"a\": 1}\n");
        assert_eq!(json_document("[PIPELINE] main.nf\n{\n}\n[SUCCESS]\n"), "{\n}\n[SUCCESS]\n");
        assert_eq!(json_document("no json"), "no json");
    }

    #[cfg(unix)]
    #[test]
    fn conflicting_plugin_versions_name_their_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let nf = fake_script(
            dir.path(),
            "case \"$*\" in\n\
             *'-profile biffix,test'*) echo '{\"plugins\": [\"nf-schema@2.8.0\"]}' ;;\n\
             *) echo '{\"plugins\": [\"nf-schema@2.7.2\"]}' ;;\n\
             esac\n",
        );
        let passes = sets(&[&["biffix"], &["biffix", "test"]]);
        match detect_with(&nf, dir.path(), "main.nf", &[], Some("25.10.4"), &passes) {
            Err(NextflowError::Invalid(CliError::InvalidInput(m))) => assert!(
                m.contains(
                    "nf-schema@2.7.2 (with `-profile biffix`) and nf-schema@2.8.0 (with \
                     `-profile biffix,test`)"
                ),
                "{m}"
            ),
            Err(e) => panic!("expected Invalid, got {:?}", e.into_cli()),
            Ok(p) => panic!("expected an error, got {p:?}"),
        }
    }

    /// A bare file name is given a `./`: Nextflow takes the base directory of a target with no
    /// directory part to be `/`, so its config's `${projectDir}` (an `includeConfig` of one) would
    /// not resolve; so is a bare directory. A path with a directory and the `.` fallback are
    /// unchanged.
    #[test]
    fn the_target_resolves_from_the_checkout() {
        assert_eq!(nextflow_target(Some("main.nf")), "./main.nf");
        assert_eq!(nextflow_target(Some("./main.nf")), "./main.nf");
        assert_eq!(nextflow_target(Some("sub/main.nf")), "sub/main.nf");
        assert_eq!(nextflow_target(Some("sub")), "./sub");
        assert_eq!(nextflow_target(Some(".")), ".");
        assert_eq!(nextflow_target(None), ".");
    }

    /// A stand-in `nextflow` that logs each call's arguments to `calls.log` beside it and prints
    /// `{}` (no plugins); the log's lines.
    #[cfg(unix)]
    fn logged_calls(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// `nextflow config` evaluates the entrypoint (so the run's configs, root and entrypoint
    /// directory, are read), and under a `-profile` also an empty global `-c`, so a profile no
    /// config defines is refused as the run refuses it. Without a profile the call is as before,
    /// less the target.
    #[cfg(unix)]
    #[test]
    fn config_reads_the_entrypoint_and_refuses_an_unknown_profile() {
        let dir = tempfile::tempdir().unwrap();
        let nf =
            fake_script(dir.path(), "echo \"$*\" >> \"$(dirname \"$0\")/calls.log\"\necho '{}'\n");
        let passes = sets(&[&["biffix"], &["biffix", "test"]]);
        detect_with(&nf, dir.path(), "sub/main.nf", &[], Some("25.10.4"), &passes).ok().unwrap();
        assert_eq!(
            logged_calls(dir.path()),
            [
                "-c /dev/null config -output json -profile biffix sub/main.nf",
                "-c /dev/null config -output json -profile biffix,test sub/main.nf",
            ]
        );
        std::fs::remove_file(dir.path().join("calls.log")).unwrap();
        detect_with(&nf, dir.path(), ".", &[], Some("25.10.4"), &[]).ok().unwrap();
        assert_eq!(logged_calls(dir.path()), ["config -output json ."]);
        // A `-profile` after `--` alone gets the `-c` too.
        std::fs::remove_file(dir.path().join("calls.log")).unwrap();
        let args = strings(&["-profile", "docker"]);
        detect_with(&nf, dir.path(), "main.nf", &args, Some("25.10.4"), &[]).ok().unwrap();
        assert_eq!(
            logged_calls(dir.path()),
            ["-c /dev/null config -output json -profile docker main.nf"]
        );
    }

    /// Register checks the plugins of the entrypoint it records.
    #[cfg(unix)]
    #[test]
    fn register_checks_the_entrypoint_s_config() {
        let dir = tempfile::tempdir().unwrap();
        let nf = fake_script(
            dir.path(),
            "echo \"$*\" >> \"$(dirname \"$0\")/calls.log\"\n\
             case \"$*\" in *' sub/main.nf') echo '{\"plugins\": [\"nf-prov@1.4.0\"]}' ;; \
             *) echo '{}' ;; esac\n",
        );
        let passes = sets(&[&["x"]]);
        let err = check_declared_with(&nf, dir.path(), "sub/main.nf", &[], "25.10.4", &passes)
            .unwrap_err();
        assert!(err.to_string().contains("does not list at that version: nf-prov@1.4.0"), "{err}");
        assert_eq!(
            logged_calls(dir.path()),
            ["-c /dev/null config -output json -profile x sub/main.nf"]
        );
        // A root entrypoint is evaluated as `./main.nf` ([`nextflow_target`]).
        std::fs::remove_file(dir.path().join("calls.log")).unwrap();
        check_declared_with(&nf, dir.path(), "main.nf", &[], "25.10.4", &passes).unwrap();
        assert_eq!(
            logged_calls(dir.path()),
            ["-c /dev/null config -output json -profile x ./main.nf"]
        );
    }

    /// With a real `nextflow` on the PATH: a root `nextflow.config` that includes a config by
    /// `${projectDir}` is read through a root entrypoint, which Nextflow resolves from `/` when it
    /// is given as a bare file name. CI installs no Nextflow, so it skips there (as it does
    /// wherever `nextflow -version` does not run, or fails); it runs where `nextflow` is installed.
    #[cfg(unix)]
    #[test]
    fn a_real_nextflow_reads_a_project_dir_include_through_a_root_entrypoint() {
        match nextflow_command(NEXTFLOW).arg("-version").output() {
            Ok(out) if out.status.success() => {}
            Ok(out) => {
                teprintln!("skipped: `nextflow -version` failed ({})", out.status);
                return;
            }
            Err(e) => {
                teprintln!("skipped: could not run `nextflow -version`: {e}");
                return;
            }
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("conf")).unwrap();
        std::fs::write(dir.path().join("conf/base.config"), "params.x = 'from-base'\n").unwrap();
        std::fs::write(
            dir.path().join("nextflow.config"),
            "includeConfig \"${projectDir}/conf/base.config\"\n\
             profiles {\n  biffix {\n    params.p = 'b'\n  }\n}\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("main.nf"), "workflow {}\n").unwrap();
        let passes = sets(&[&["biffix"]]);
        check_declared_with(NEXTFLOW, dir.path(), "main.nf", &[], "25.10.4", &passes).unwrap();
    }

    /// biffix's own plugins resolve to the runtime's version, so one set declaring nf-amazon
    /// unversioned and another pinned to the runtime's is no conflict; another version is still
    /// refused by the pin check, whichever set declares it.
    #[cfg(unix)]
    #[test]
    fn runtime_plugins_are_not_a_profile_conflict() {
        let fake = |dir: &Path, second: &str| {
            fake_script(
                dir,
                &format!(
                    "case \"$*\" in\n\
                     *'-profile biffix,test'*) echo '{{\"plugins\": [\"{second}\", \"nf-schema@2.7.2\"]}}' ;;\n\
                     *) echo '{{\"plugins\": [\"nf-amazon\", \"nf-schema@2.7.2\"]}}' ;;\n\
                     esac\n"
                ),
            )
        };
        let passes = sets(&[&["biffix"], &["biffix", "test"]]);
        let dir = tempfile::tempdir().unwrap();
        let nf = fake(dir.path(), "nf-amazon@3.4.4");
        let got = detect_with(&nf, dir.path(), "main.nf", &[], Some("25.10.4"), &passes);
        assert_eq!(got.ok().unwrap(), ["nf-schema@2.7.2"]);
        let dir = tempfile::tempdir().unwrap();
        let nf = fake(dir.path(), "nf-amazon@9.9.9");
        match detect_with(&nf, dir.path(), "main.nf", &[], Some("25.10.4"), &passes) {
            Err(NextflowError::Invalid(CliError::InvalidInput(m))) => assert!(
                m.contains("declares nf-amazon@9.9.9") && m.contains("carries nf-amazon@3.4.4"),
                "{m}"
            ),
            Err(e) => panic!("expected Invalid, got {:?}", e.into_cli()),
            Ok(p) => panic!("expected an error, got {p:?}"),
        }
    }

    /// One set declaring a plugin twice is the duplicate `pipeline_plugins` refuses, not a
    /// conflict "under different profiles".
    #[cfg(unix)]
    #[test]
    fn a_duplicate_within_one_set_is_not_a_profile_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let nf = fake_script(
            dir.path(),
            "echo '{\"plugins\": [\"nf-schema@2.7.2\", \"nf-schema@2.8.0\"]}'\n",
        );
        for passes in [sets(&[&["biffix"]]), vec![]] {
            match detect_with(&nf, dir.path(), "main.nf", &[], Some("25.10.4"), &passes) {
                Err(NextflowError::Invalid(CliError::InvalidInput(m))) => {
                    assert!(m.contains("more than once"), "{m}");
                    assert!(!m.contains("under different profiles"), "{m}");
                }
                Err(e) => panic!("expected Invalid, got {:?}", e.into_cli()),
                Ok(p) => panic!("expected an error, got {p:?}"),
            }
        }
    }

    #[test]
    fn the_config_document_s_params_are_read() {
        let params = |json: &str| ConfigDoc::parse(json).unwrap().params();
        let got = params("WARN: x\n{\"params\": {\"input\": null, \"n\": 4}, \"plugins\": []}\n");
        assert_eq!(
            serde_json::Value::Object(got.unwrap()),
            serde_json::json!({"input": null, "n": 4})
        );
        assert!(params(r#"{"plugins": []}"#).unwrap().is_empty());
        assert!(params(r#"{"params": [1]}"#).unwrap_err().to_string().contains("not a map"));
        // A bad `params` does not fail reading the plugins.
        let doc = ConfigDoc::parse(r#"{"params": [1], "plugins": ["nf-schema@2.7.2"]}"#).unwrap();
        assert_eq!(doc.plugins().unwrap(), ["nf-schema@2.7.2"]);
    }

    /// A bad `params` shape never fails plugin detection for a pipeline without profiles (its
    /// params are not read); with declared profiles it is an error naming the set.
    #[cfg(unix)]
    #[test]
    fn bad_params_fail_only_with_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let nf =
            fake_script(dir.path(), "echo '{\"params\": [1], \"plugins\": [\"nf-prov@1.4.0\"]}'\n");
        let got = detect_with(&nf, dir.path(), "main.nf", &[], Some("25.10.4"), &[]).ok().unwrap();
        assert_eq!(got, ["nf-prov@1.4.0"]);
        match detect_with(&nf, dir.path(), "main.nf", &[], Some("25.10.4"), &sets(&[&["biffix"]])) {
            Err(NextflowError::Required(e)) => {
                let m = e.to_string();
                assert!(
                    m.starts_with("with `-profile biffix`: ") && m.contains("not a map"),
                    "{m}"
                );
            }
            Err(e) => panic!("expected Required, got {:?}", e.into_cli()),
            Ok(p) => panic!("expected an error, got {p:?}"),
        }
    }

    /// Register returns every declared set's params, read from the same runs as the plugins (no
    /// extra run: the no-profile base is read by `profile_params`).
    #[cfg(unix)]
    #[test]
    fn register_returns_each_set_s_params() {
        let dir = tempfile::tempdir().unwrap();
        let nf = fake_script(
            dir.path(),
            "echo \"$*\" >> \"$(dirname \"$0\")/calls.log\"\n\
             case \"$*\" in\n\
             *'-profile biffix,test'*) echo '{\"params\": {\"input\": \"/x/in.csv\", \"shard_count\": 4}}' ;;\n\
             *'-profile test'*) echo '{\"params\": {\"input\": \"/t/in.csv\"}}' ;;\n\
             *) echo '{\"params\": {\"input\": null}}' ;;\n\
             esac\n",
        );
        let passes = sets(&[&["biffix"], &["biffix", "test"]]);
        let got = check_declared_with(&nf, dir.path(), "main.nf", &[], "25.10.4", &passes).unwrap();
        assert_eq!(
            logged_calls(dir.path()),
            [
                "-c /dev/null config -output json -profile biffix ./main.nf",
                "-c /dev/null config -output json -profile biffix,test ./main.nf",
            ]
        );
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].0, strings(&["biffix"]));
        assert_eq!(serde_json::Value::Object(got[1].1.clone())["shard_count"], 4);

        // No defaults: the first set applies no profile (as such a run does), then `test`.
        std::fs::remove_file(dir.path().join("calls.log")).unwrap();
        let passes = sets(&[&[], &["test"]]);
        let got = check_declared_with(&nf, dir.path(), "main.nf", &[], "25.10.4", &passes).unwrap();
        assert_eq!(
            logged_calls(dir.path()),
            [
                "config -output json ./main.nf",
                "-c /dev/null config -output json -profile test ./main.nf",
            ]
        );
        assert_eq!(got[0].0, strings(&[]));
        assert_eq!(got[1].0, strings(&["test"]));

        // No profiles: one pass as before, and no params.
        std::fs::remove_file(dir.path().join("calls.log")).unwrap();
        let got = check_declared_with(&nf, dir.path(), "main.nf", &[], "25.10.4", &[]).unwrap();
        assert!(got.is_empty());
        assert_eq!(logged_calls(dir.path()), ["config -output json ./main.nf"]);
    }

    fn plugins_of_config_json(json: &str) -> CliResult<Vec<String>> {
        ConfigDoc::parse(json)?.plugins()
    }

    #[test]
    fn the_config_document_s_plugins_are_read() {
        assert_eq!(
            plugins_of_config_json(r#"{"plugins": ["nf-schema@2.7.2"], "process": {}}"#).unwrap(),
            ["nf-schema@2.7.2"]
        );
        assert!(plugins_of_config_json(r#"{"process": {}}"#).unwrap().is_empty());
        let unclassified = |r: CliResult<Vec<String>>| match r.unwrap_err() {
            CliError::Unclassified(m) => m,
            other => panic!("expected Unclassified, got {other:?}"),
        };
        assert!(
            unclassified(plugins_of_config_json(r#"{"plugins": [1]}"#)).contains("not a string")
        );
        assert!(unclassified(plugins_of_config_json(r#"{"plugins": "x"}"#)).contains("not a list"));
        assert!(unclassified(plugins_of_config_json("not json")).contains("no JSON document"));
        // Nextflow 26.04's own stdout lines ahead of the document are skipped.
        let noisy = "Downloading plugin nf-schema@2.7.3\nWARN: Unrecognized config option \
                     'foo.bar'\n{\n    \"plugins\": [\"nf-schema@2.7.3\"]\n}\n";
        assert_eq!(plugins_of_config_json(noisy).unwrap(), ["nf-schema@2.7.3"]);
    }

    // ── downloads ──

    /// A stub HTTP server: the n-th connection gets `responses[n]` (the last one repeats), raw,
    /// and is closed. Returns its base URL and every request's head as received.
    async fn serve_raw(responses: Vec<Vec<u8>>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let requests = seen.clone();
        tokio::spawn(async move {
            for n in 0.. {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let mut head = Vec::new();
                let mut buf = [0u8; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(k) => head.extend_from_slice(&buf[..k]),
                    }
                }
                requests.lock().unwrap().push(String::from_utf8_lossy(&head).into_owned());
                let resp = &responses[n.min(responses.len() - 1)];
                let _ = sock.write_all(resp).await;
                let _ = sock.shutdown().await;
            }
        });
        (base, seen)
    }

    fn ok_with_length(body: &[u8]) -> Vec<u8> {
        let mut r = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        r.extend_from_slice(body);
        r
    }

    /// No Content-Length: the body runs to the end of the connection.
    fn ok_unsized(body: &[u8]) -> Vec<u8> {
        let mut r = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec();
        r.extend_from_slice(body);
        r
    }

    fn status(code: &str) -> Vec<u8> {
        format!("HTTP/1.1 {code}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
    }

    const FAST: Download = Download {
        max_bytes: 1024,
        timeout: Duration::from_secs(10),
        attempts: 3,
        backoff: Duration::from_millis(1),
    };

    async fn pin_from(
        base: &str,
        plugins: &[(&str, &str)],
    ) -> CliResult<Vec<NextflowPluginRequest>> {
        let plugins: Vec<(String, String)> =
            plugins.iter().map(|(i, v)| (i.to_string(), v.to_string())).collect();
        let base = base.to_string();
        pin_with(
            &reqwest::Client::new(),
            move |id, v| format!("{base}/{id}-{v}.zip"),
            &FAST,
            &plugins,
        )
        .await
    }

    #[tokio::test]
    async fn a_pin_is_the_sha256_of_the_zip_and_sends_no_credential() {
        let body = vec![7u8; 1000];
        let (base, seen) = serve_raw(vec![ok_with_length(&body)]).await;
        let got = pin_from(&base, &[("nf-schema", "2.7.2")]).await.unwrap();
        assert_eq!(
            got,
            [NextflowPluginRequest {
                id: "nf-schema".into(),
                version: "2.7.2".into(),
                sha256: crate::local::source::sha256_hex(&body),
            }]
        );
        let seen = seen.lock().unwrap();
        assert!(seen[0].starts_with("GET /nf-schema-2.7.2.zip "), "{}", seen[0]);
        assert!(!seen[0].to_ascii_lowercase().contains("authorization"), "{}", seen[0]);
    }

    #[tokio::test]
    async fn the_cap_holds_on_a_streamed_body_without_a_length() {
        let (base, _) = serve_raw(vec![ok_unsized(&[1u8; 1025])]).await;
        let e = pin_from(&base, &[("nf-schema", "2.7.2")]).await.unwrap_err();
        assert!(
            matches!(e, CliError::InvalidInput(ref m) if m.contains("larger than")
                && m.contains("nf-schema@2.7.2")),
            "{e:?}"
        );
        // At the cap is fine.
        let (base, _) = serve_raw(vec![ok_unsized(&[1u8; 1024])]).await;
        assert!(pin_from(&base, &[("nf-schema", "2.7.2")]).await.is_ok());
        // A declared length over the cap is refused before the body.
        let (base, _) = serve_raw(vec![ok_with_length(&[1u8; 1025])]).await;
        let e = pin_from(&base, &[("nf-schema", "2.7.2")]).await.unwrap_err();
        assert!(matches!(e, CliError::InvalidInput(ref m) if m.contains("larger than")), "{e:?}");
    }

    #[tokio::test]
    async fn a_missing_plugin_names_it_and_the_url() {
        let (base, seen) = serve_raw(vec![status("404 Not Found")]).await;
        let e = pin_from(&base, &[("nf-nope", "1.0.0")]).await.unwrap_err();
        assert!(
            matches!(e, CliError::InvalidInput(ref m)
                if m.contains("registry has no nf-nope@1.0.0")
                    && m.contains(&format!("{base}/nf-nope-1.0.0.zip"))),
            "{e:?}"
        );
        // Not retried.
        assert_eq!(seen.lock().unwrap().len(), 1);
        // Another refusal is the registry's, never biffix's (no `biffix login` for a 401).
        let (base, _) = serve_raw(vec![status("401 Unauthorized")]).await;
        let e = pin_from(&base, &[("nf-x", "1.0.0")]).await.unwrap_err();
        assert!(
            matches!(e, CliError::Unclassified(ref m)
                if m.contains("Nextflow plugin registry answered 401")
                    && m.contains("nf-x@1.0.0")
                    && !m.contains("biffix login")),
            "{e:?}"
        );
    }

    #[tokio::test]
    async fn a_download_that_breaks_off_or_a_5xx_is_retried() {
        let body = vec![9u8; 500];
        // Promises 500 bytes, sends 100, closes; then a 503; then the file.
        let mut cut =
            b"HTTP/1.1 200 OK\r\nContent-Length: 500\r\nConnection: close\r\n\r\n".to_vec();
        cut.extend_from_slice(&body[..100]);
        let (base, seen) =
            serve_raw(vec![cut, status("503 Service Unavailable"), ok_with_length(&body)]).await;
        let got = pin_from(&base, &[("nf-schema", "2.7.2")]).await.unwrap();
        assert_eq!(got[0].sha256, crate::local::source::sha256_hex(&body));
        assert_eq!(seen.lock().unwrap().len(), 3);
        // Out of attempts: the registry's error, naming the plugin.
        let (base, seen) = serve_raw(vec![status("503 Service Unavailable")]).await;
        let e = pin_from(&base, &[("nf-schema", "2.7.2")]).await.unwrap_err();
        assert!(
            matches!(e, CliError::Unavailable(ref m)
                if m.contains("nf-schema@2.7.2") && m.contains("registry answered 503")
                    && !m.contains("biffix API")),
            "{e:?}"
        );
        assert_eq!(seen.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn an_unreachable_registry_is_named_as_such() {
        let base = format!("http://{}", crate::error::CLOSED_LOOPBACK);
        let e = pin_from(&base, &[("nf-x", "1.0.0")]).await.unwrap_err();
        assert!(
            matches!(e, CliError::Unavailable(ref m)
                if m.contains("cannot reach the Nextflow plugin registry")
                    && m.contains("nf-x@1.0.0")),
            "{e:?}"
        );
    }
}
