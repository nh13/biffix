//! The Nextflow profiles a version's runs apply (`-profile`): the `profiles:` block of
//! `biffix.yaml`.
//!
//! ```yaml
//! profiles:
//!   default: [biffix]             # passed to Nextflow in this order; see below for which one wins
//!   allowed: [ultra-speed, test]  # names a run may add
//! ```
//!
//! Each default also counts as allowed. A run's effective list is the defaults, then the names it
//! requests in the order given, duplicates dropped ([`effective`]). biffix promises no order
//! between chosen profiles: Nextflow's v1 config parser applies them in the order the config file
//! defines them, the v2 parser in `-profile` order. Snakemake has no profiles in this sense, so a
//! Snakemake workflow may not declare any.
//!
//! The lists travel on the version's FormSchema ([`FormProfiles`]), with `provides`: the names of
//! the params each default or allowed profile gives a value (names only, never the values), and
//! `clears`: the params each allowed profile sets back to null. The CLI reads both at registration
//! from `nextflow config` (each default against no profile, each allowed name against the
//! defaults); the backend re-validates what it is sent. A form prefill for a provided param is
//! refused: the UI submits a prefill explicitly, so it would override the profile's value.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::engines::Engine;
use crate::formschema::FormField;

/// A profile name as biffix passes it in `-profile a,b`: no comma (it would split the name), no
/// leading `-` (it would read as an option), no whitespace.
static PROFILE_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.][A-Za-z0-9_.-]*$").expect("valid"));

/// The most names `default` and `allowed` may each hold: every allowed name is one more
/// evaluation at registration, and the run's list travels in the coordinator's environment.
pub const MAX_PROFILES: usize = 32;

/// The longest profile name, in bytes (ASCII).
pub const MAX_PROFILE_NAME_LEN: usize = 64;

/// The `profiles:` block of `biffix.yaml`. Unknown keys are refused rather than silently
/// declaring nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileDecl {
    /// Applied to every run, in this order.
    #[serde(default)]
    pub default: Vec<String>,
    /// Single names a run may add.
    #[serde(default)]
    pub allowed: Vec<String>,
}

/// A version's profiles as its FormSchema records them (`form_schema.profiles`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FormProfiles {
    /// Applied to every run, in this order.
    #[serde(default)]
    pub default: Vec<String>,
    /// Single names a run may add (each default may be requested too).
    #[serde(default)]
    pub allowed: Vec<String>,
    /// A default or allowed profile → the names of the params it provides (a non-null value the
    /// run without it does not have). Each default is keyed with what the defaults together
    /// provide over no profile; each allowed name with what it adds to the defaults. Names only:
    /// a value may hold the registering machine's paths. The backend checks that every key is a
    /// default or allowed profile and every name a form field, never the Nextflow outdir (biffix
    /// fills it for every run, over any profile's) and never a prefilled one
    /// ([`FormProfiles::validate`]); the CLI also records each list sorted.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub provides: BTreeMap<String, Vec<String>>,
    /// An allowed profile → the names of the params it clears: non-null under the defaults, null
    /// (or absent) under the defaults plus it. [`FormProfiles::provided`] counts none of them as
    /// given once the profile is chosen. Names only, form fields only, never the Nextflow outdir,
    /// as for `provides`; the CLI records each list sorted.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub clears: BTreeMap<String, Vec<String>>,
}

/// Why a `profiles:` block, or a run's requested profiles, is not accepted. The messages name the
/// block as `profiles`; a caller that read it from `biffix.yaml` says so.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProfileError {
    #[error("`profiles` applies only to Nextflow workflows")]
    NeedsNextflow,
    #[error(
        "`profiles`: `{0}` is not a profile name (ASCII letters, digits and `_ . -`, not \
         starting with `-`)"
    )]
    BadName(String),
    #[error("`profiles`: `{0}` is longer than {MAX_PROFILE_NAME_LEN} characters")]
    NameTooLong(String),
    #[error("`profiles.{list}` lists {count} names; at most {MAX_PROFILES} are allowed")]
    TooMany { list: &'static str, count: usize },
    #[error("`profiles`: `{0}` is listed more than once")]
    Duplicate(String),
    #[error("`profiles.provides`: `{0}` is not a default or allowed profile")]
    UnknownProvider(String),
    #[error(
        "`profiles.provides`: profile `{profile}` provides `{param}`, which is not a form field"
    )]
    UnknownField { profile: String, param: String },
    #[error(
        "`profiles.provides`: profile `{0}` provides `{outdir}`, the Nextflow outdir, which \
         biffix fills for every run over any profile's value",
        outdir = crate::validate::NEXTFLOW_OUTDIR_PARAM
    )]
    ProvidesOutdir(String),
    #[error("`profiles.clears`: `{0}` is not an allowed profile")]
    UnknownClearer(String),
    #[error("`profiles.clears`: profile `{profile}` clears `{param}`, which is not a form field")]
    UnknownClearedField { profile: String, param: String },
    #[error(
        "`profiles.clears`: profile `{0}` clears `{outdir}`, the Nextflow outdir, which biffix \
         fills for every run over any profile's value",
        outdir = crate::validate::NEXTFLOW_OUTDIR_PARAM
    )]
    ClearsOutdir(String),
    #[error(
        "`profiles.provides`: profile `{profile}` provides `{param}`, which the form prefills \
         (`form.params.{param}.default`); a run would submit the prefill over the profile's \
         value. {}",
        prefill_advice(profile, *.default)
    )]
    PrefilledProvided {
        profile: String,
        param: String,
        /// Whether `profile` is one of the defaults, which every run applies already.
        default: bool,
    },
    #[error("profile `{name}` is not one this version allows{}", allowed_note(.allowed))]
    NotAllowed { name: String, allowed: Vec<String> },
    #[error("profiles are Nextflow-only")]
    RunNeedsNextflow,
    #[error("this version declares no profiles")]
    NoneDeclared,
}

/// What to do about a form prefill for a param `profile` provides ([`ProfileError::PrefilledProvided`];
/// `default`: whether `profile` is one of the defaults).
pub fn prefill_advice(profile: &str, default: bool) -> String {
    if default {
        format!("Drop the prefill (the default profile `{profile}` already sets it)")
    } else {
        "Drop the prefill and set the value in a default profile (`profiles.default`)".to_string()
    }
}

fn allowed_note(allowed: &[String]) -> String {
    if allowed.is_empty() {
        " (it allows none)".to_string()
    } else {
        format!(" (it allows: {})", allowed.join(", "))
    }
}

/// Check the default and allowed lists for a version of `engine`: Nextflow only, each list at
/// most [`MAX_PROFILES`] names, every name in the grammar and at most [`MAX_PROFILE_NAME_LEN`]
/// long, and no name listed twice (in either list, or in both: a default is allowed already).
fn check_lists(engine: Engine, default: &[String], allowed: &[String]) -> Result<(), ProfileError> {
    if engine != Engine::Nextflow {
        return Err(ProfileError::NeedsNextflow);
    }
    for (list, names) in [("default", default), ("allowed", allowed)] {
        if names.len() > MAX_PROFILES {
            return Err(ProfileError::TooMany { list, count: names.len() });
        }
    }
    let mut seen = BTreeSet::new();
    for name in default.iter().chain(allowed) {
        if !PROFILE_NAME.is_match(name) {
            return Err(ProfileError::BadName(name.clone()));
        }
        if name.len() > MAX_PROFILE_NAME_LEN {
            return Err(ProfileError::NameTooLong(name.clone()));
        }
        if !seen.insert(name.as_str()) {
            return Err(ProfileError::Duplicate(name.clone()));
        }
    }
    Ok(())
}

/// `names` with later repeats dropped, in order.
fn dedup<'a>(names: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    names.into_iter().filter(|n| seen.insert(n.as_str())).cloned().collect()
}

impl ProfileDecl {
    /// Check the block for a version of `engine` (see [`check_lists`]).
    pub fn validate(&self, engine: Engine) -> Result<(), ProfileError> {
        check_lists(engine, &self.default, &self.allowed)
    }

    /// Whether the block declares no profile at all (both lists empty): a version with no
    /// profiles, as without the block.
    pub fn is_empty(&self) -> bool {
        self.default.is_empty() && self.allowed.is_empty()
    }

    /// The profile sets registration evaluates the workflow under: the defaults alone, then the
    /// defaults plus each allowed name (duplicates dropped, order kept).
    pub fn passes(&self) -> Vec<Vec<String>> {
        let defaults = dedup(&self.default);
        let mut passes = vec![defaults.clone()];
        for name in dedup(&self.allowed) {
            if !defaults.contains(&name) {
                passes.push(defaults.iter().chain([&name]).cloned().collect());
            }
        }
        passes
    }
}

impl FormProfiles {
    /// Check the recorded profiles for a version of `engine` whose form has `fields`: the lists as
    /// [`ProfileDecl::validate`] checks them, every `provides` key a default or allowed name, and
    /// every provided param a form field without a prefill ([`FormField::prefill`]), never the
    /// Nextflow outdir ([`NEXTFLOW_OUTDIR_PARAM`](crate::validate::NEXTFLOW_OUTDIR_PARAM)); every
    /// `clears` key an allowed name and every cleared param a form field, never the outdir.
    pub fn validate(&self, engine: Engine, fields: &[FormField]) -> Result<(), ProfileError> {
        check_lists(engine, &self.default, &self.allowed)?;
        let field_names: BTreeSet<&str> = fields.iter().map(|f| f.name.as_str()).collect();
        let prefilled: BTreeSet<&str> =
            fields.iter().filter(|f| f.prefill.is_some()).map(|f| f.name.as_str()).collect();
        for (profile, params) in &self.provides {
            if !self.allows(profile) {
                return Err(ProfileError::UnknownProvider(profile.clone()));
            }
            if let Some(param) = params.iter().find(|p| !field_names.contains(p.as_str())) {
                return Err(ProfileError::UnknownField {
                    profile: profile.clone(),
                    param: param.clone(),
                });
            }
            if params.iter().any(|p| p == crate::validate::NEXTFLOW_OUTDIR_PARAM) {
                return Err(ProfileError::ProvidesOutdir(profile.clone()));
            }
            if let Some(param) = params.iter().find(|p| prefilled.contains(p.as_str())) {
                return Err(ProfileError::PrefilledProvided {
                    profile: profile.clone(),
                    param: param.clone(),
                    default: self.default.contains(profile),
                });
            }
        }
        for (profile, params) in &self.clears {
            if !self.allowed.contains(profile) {
                return Err(ProfileError::UnknownClearer(profile.clone()));
            }
            if let Some(param) = params.iter().find(|p| !field_names.contains(p.as_str())) {
                return Err(ProfileError::UnknownClearedField {
                    profile: profile.clone(),
                    param: param.clone(),
                });
            }
            if params.iter().any(|p| p == crate::validate::NEXTFLOW_OUTDIR_PARAM) {
                return Err(ProfileError::ClearsOutdir(profile.clone()));
            }
        }
        Ok(())
    }

    /// Whether the recorded profiles declare nothing (no default, no allowed name, nothing
    /// provided or cleared): a version with no profiles, as without them.
    pub fn is_empty(&self) -> bool {
        self.default.is_empty()
            && self.allowed.is_empty()
            && self.provides.is_empty()
            && self.clears.is_empty()
    }

    /// The coordinator contract a version with these profiles requires:
    /// [`PROFILES_CONTRACT`](crate::runtime::PROFILES_CONTRACT) when it declares any, else none
    /// (0), as [`QueueAssignment::coordinator_contract`](crate::queues::QueueAssignment::coordinator_contract)
    /// does. A version with only `allowed` names requires it too: a coordinator from before it
    /// would ignore the profiles a run requests once per-run requests exist, so the contract is
    /// bumped now rather than in a change that otherwise needs none.
    pub fn coordinator_contract(&self) -> u32 {
        if self.is_empty() {
            0
        } else {
            crate::runtime::PROFILES_CONTRACT
        }
    }

    /// The params the `effective` profiles set: the union of what each provides, minus every
    /// param any of them clears (`clears`). A name with no `provides` or `clears` entry adds or
    /// removes nothing. Conservative whatever order Nextflow applies them in: a cleared param is
    /// not counted even when another chosen profile sets it again, so a required one is asked for
    /// rather than skipped while the run gets it null.
    pub fn provided(&self, effective: &[String]) -> BTreeSet<String> {
        let cleared = self.cleared_by(effective);
        effective
            .iter()
            .filter_map(|p| self.provides.get(p))
            .flatten()
            .filter(|n| !cleared.contains(n))
            .cloned()
            .collect()
    }

    /// The params the `effective` profiles clear (`clears`): the run may get them null, even when
    /// another of them sets them again or the field has a default, so a required one needs a value
    /// ([`validate_params_provided`](crate::validate::validate_params_provided)).
    pub fn cleared(&self, effective: &[String]) -> BTreeSet<String> {
        self.cleared_by(effective).into_iter().cloned().collect()
    }

    /// [`cleared`](Self::cleared), borrowed.
    fn cleared_by<'a>(&'a self, effective: &[String]) -> BTreeSet<&'a String> {
        effective.iter().filter_map(|p| self.clears.get(p)).flatten().collect()
    }

    /// Whether a run may request `name`: a default or allowed one.
    fn allows(&self, name: &str) -> bool {
        self.default.iter().chain(&self.allowed).any(|n| n == name)
    }
}

/// A run's effective profiles: `p`'s defaults, then `requested` in the order given, duplicates
/// dropped. Every requested name must be a default or allowed one.
pub fn effective(p: &FormProfiles, requested: &[String]) -> Result<Vec<String>, ProfileError> {
    if let Some(name) = requested.iter().find(|n| !p.allows(n)) {
        return Err(ProfileError::NotAllowed {
            name: name.clone(),
            allowed: dedup(p.default.iter().chain(&p.allowed)),
        });
    }
    Ok(dedup(p.default.iter().chain(requested)))
}

/// A run's Nextflow profiles, as [`run_profiles`] resolves them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunProfiles {
    /// The names the run requested beyond the defaults, in the order given, repeats dropped (a
    /// default requested explicitly is kept).
    pub requested: Vec<String>,
    /// The version's defaults, then the requested names, repeats dropped ([`effective`]); empty
    /// for a version without profiles.
    pub effective: Vec<String>,
}

/// The one rule for the profiles a run of a version of `engine` whose form records `form` applies
/// when it requests `requested` (as given: each name is trimmed, blanks dropped, so none left is
/// none requested), shared by the CLI's pre-check and the server: any name is refused on a
/// Snakemake version ([`ProfileError::RunNeedsNextflow`]) or one that declares no profiles
/// ([`ProfileError::NoneDeclared`]), and a name outside the
/// defaults and allowed ones as [`effective`] refuses it. Callers prefix `profiles: `.
pub fn run_profiles(
    engine: Engine,
    form: Option<&FormProfiles>,
    requested: &[String],
) -> Result<RunProfiles, ProfileError> {
    let trimmed: Vec<String> =
        requested.iter().map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).collect();
    let requested = dedup(&trimmed);
    if requested.is_empty() {
        let effective = form.map(|p| dedup(&p.default)).unwrap_or_default();
        return Ok(RunProfiles { requested, effective });
    }
    if engine != Engine::Nextflow {
        return Err(ProfileError::RunNeedsNextflow);
    }
    let p = form.ok_or(ProfileError::NoneDeclared)?;
    let effective = effective(p, &requested)?;
    Ok(RunProfiles { requested, effective })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::BiffixManifest;

    fn names(xs: &[&str]) -> Vec<String> {
        xs.iter().map(ToString::to_string).collect()
    }

    fn decl(default: &[&str], allowed: &[&str]) -> ProfileDecl {
        ProfileDecl { default: names(default), allowed: names(allowed) }
    }

    fn form(default: &[&str], allowed: &[&str]) -> FormProfiles {
        FormProfiles { default: names(default), allowed: names(allowed), ..FormProfiles::default() }
    }

    #[test]
    fn parses_profiles_block() {
        let m = BiffixManifest::parse_yaml(
            "profiles:\n  default: [biffix]\n  allowed: [ultra-speed, test]\n",
        )
        .unwrap();
        assert!(m.unknown_keys().is_empty());
        assert_eq!(m.profiles, Some(decl(&["biffix"], &["ultra-speed", "test"])));
        assert_eq!(
            BiffixManifest::parse_yaml("profiles:\n  allowed: [test]\n").unwrap().profiles,
            Some(decl(&[], &["test"]))
        );
        assert!(BiffixManifest::default().profiles.is_none());
        let err = BiffixManifest::parse_yaml("profiles:\n  defaults: [biffix]\n").unwrap_err();
        assert!(err.to_string().contains("unknown field `defaults`"), "{err}");
    }

    #[test]
    fn refuses_bad_name() {
        for bad in ["a b", "", "-x", "a,b"] {
            let err = decl(&[], &[bad]).validate(Engine::Nextflow).unwrap_err();
            assert_eq!(err, ProfileError::BadName(bad.into()));
            assert!(err.to_string().contains(&format!("`{bad}`")), "{err}");
            let err = decl(&[bad], &[]).validate(Engine::Nextflow).unwrap_err();
            assert_eq!(err, ProfileError::BadName(bad.into()));
            let err = form(&[bad], &[]).validate(Engine::Nextflow, &[]).unwrap_err();
            assert_eq!(err, ProfileError::BadName(bad.into()));
        }
        for good in ["biffix", "ultra-speed", "a.b_c", "_x", ".x", "9"] {
            decl(&[good], &[]).validate(Engine::Nextflow).unwrap();
        }
    }

    #[test]
    fn refuses_snakemake() {
        let err = decl(&["biffix"], &[]).validate(Engine::Snakemake).unwrap_err();
        assert_eq!(err, ProfileError::NeedsNextflow);
        assert!(err.to_string().contains("only to Nextflow"), "{err}");
        let err = form(&[], &["test"]).validate(Engine::Snakemake, &[]).unwrap_err();
        assert_eq!(err, ProfileError::NeedsNextflow);
    }

    #[test]
    fn refuses_duplicate() {
        for (d, name) in [
            (decl(&["biffix", "biffix"], &[]), "biffix"),
            (decl(&[], &["test", "test"]), "test"),
            (decl(&["biffix"], &["biffix"]), "biffix"),
        ] {
            let err = d.validate(Engine::Nextflow).unwrap_err();
            assert_eq!(err, ProfileError::Duplicate(name.into()), "{d:?}");
            assert!(
                err.to_string().contains(&format!("`{name}` is listed more than once")),
                "{err}"
            );
        }
        let err = form(&["biffix"], &["biffix"]).validate(Engine::Nextflow, &[]).unwrap_err();
        assert_eq!(err, ProfileError::Duplicate("biffix".into()));
    }

    #[test]
    fn refuses_too_many_or_too_long() {
        let many: Vec<String> = (0..=MAX_PROFILES).map(|i| format!("p{i}")).collect();
        let at_cap = &many[..MAX_PROFILES];
        // At the cap, each list is fine (with names of its own: a name in both is a duplicate).
        let other: Vec<String> = (0..MAX_PROFILES).map(|i| format!("q{i}")).collect();
        let ok = ProfileDecl { default: at_cap.to_vec(), allowed: other };
        ok.validate(Engine::Nextflow).unwrap();
        for (list, d) in [
            ("default", ProfileDecl { default: many.clone(), allowed: vec![] }),
            ("allowed", ProfileDecl { default: vec![], allowed: many.clone() }),
        ] {
            let err = d.validate(Engine::Nextflow).unwrap_err();
            assert_eq!(err, ProfileError::TooMany { list, count: MAX_PROFILES + 1 });
            let msg = err.to_string();
            assert!(
                msg.contains(&format!("`profiles.{list}`")) && msg.contains("at most 32"),
                "{msg}"
            );
            let f = FormProfiles { default: d.default, allowed: d.allowed, ..Default::default() };
            assert!(matches!(f.validate(Engine::Nextflow, &[]), Err(ProfileError::TooMany { .. })));
        }
        let long = "a".repeat(MAX_PROFILE_NAME_LEN + 1);
        decl(&[&long[..MAX_PROFILE_NAME_LEN]], &[]).validate(Engine::Nextflow).unwrap();
        let err = decl(&[], &[&long]).validate(Engine::Nextflow).unwrap_err();
        assert_eq!(err, ProfileError::NameTooLong(long.clone()));
        assert!(err.to_string().contains("longer than 64"), "{err}");
    }

    #[test]
    fn form_profiles_is_empty_counts_provides() {
        assert!(FormProfiles::default().is_empty());
        assert!(!form(&["biffix"], &[]).is_empty());
        assert!(!form(&[], &["test"]).is_empty());
        let mut p = FormProfiles::default();
        p.provides.insert("x".into(), vec![]);
        assert!(!p.is_empty());
        assert_eq!(FormProfiles::default().coordinator_contract(), 0);
        assert_eq!(
            form(&["biffix"], &[]).coordinator_contract(),
            crate::runtime::PROFILES_CONTRACT
        );
        // Allowed alone requires it too, ahead of per-run requests.
        assert_eq!(form(&[], &["test"]).coordinator_contract(), crate::runtime::PROFILES_CONTRACT);
    }

    #[test]
    fn passes_order() {
        assert_eq!(
            decl(&["biffix"], &["ultra-speed", "test"]).passes(),
            vec![names(&["biffix"]), names(&["biffix", "ultra-speed"]), names(&["biffix", "test"])]
        );
        // Deduped, order kept, even for a block validation would refuse.
        assert_eq!(
            decl(&["biffix", "biffix"], &["biffix", "test", "test"]).passes(),
            vec![names(&["biffix"]), names(&["biffix", "test"])]
        );
        // No defaults: the first pass applies no profile.
        assert_eq!(decl(&[], &["test"]).passes(), vec![names(&[]), names(&["test"])]);
    }

    #[test]
    fn an_empty_block_declares_nothing() {
        assert!(decl(&[], &[]).is_empty());
        assert!(!decl(&["biffix"], &[]).is_empty());
        assert!(!decl(&[], &["test"]).is_empty());
    }

    #[test]
    fn effective_appends_and_dedups() {
        let p = form(&["biffix"], &["ultra-speed", "test"]);
        assert_eq!(
            effective(&p, &names(&["test", "biffix", "ultra-speed"])).unwrap(),
            names(&["biffix", "test", "ultra-speed"])
        );
        assert_eq!(effective(&p, &[]).unwrap(), names(&["biffix"]));
        assert_eq!(effective(&p, &names(&["test", "test"])).unwrap(), names(&["biffix", "test"]));
    }

    #[test]
    fn effective_refuses_unknown() {
        let p = form(&["biffix"], &["ultra-speed", "test"]);
        let err = effective(&p, &names(&["test", "fast"])).unwrap_err();
        assert_eq!(
            err,
            ProfileError::NotAllowed {
                name: "fast".into(),
                allowed: names(&["biffix", "ultra-speed", "test"])
            }
        );
        let msg = err.to_string();
        assert!(msg.contains("`fast`") && msg.contains("biffix, ultra-speed, test"), "{msg}");
        let none = effective(&FormProfiles::default(), &names(&["fast"])).unwrap_err();
        assert!(none.to_string().contains("allows none"), "{none}");
    }

    #[test]
    fn form_profiles_refuses_unknown_provides_field() {
        let fields = vec![FormField { name: "input".into(), ..FormField::default() }];
        let mut p = form(&["biffix"], &["test"]);
        p.provides.insert("test".into(), names(&["input"]));
        p.provides.insert("biffix".into(), names(&[]));
        p.validate(Engine::Nextflow, &fields).unwrap();

        p.provides.insert("test".into(), names(&["input", "outdir"]));
        let err = p.validate(Engine::Nextflow, &fields).unwrap_err();
        assert_eq!(
            err,
            ProfileError::UnknownField { profile: "test".into(), param: "outdir".into() }
        );
        assert!(err.to_string().contains("`outdir`"), "{err}");

        // The Nextflow outdir is refused even as a form field: biffix fills it for every run.
        let with_outdir =
            [fields.clone(), vec![FormField { name: "outdir".into(), ..FormField::default() }]]
                .concat();
        let err = p.validate(Engine::Nextflow, &with_outdir).unwrap_err();
        assert_eq!(err, ProfileError::ProvidesOutdir("test".into()));
        assert_eq!(
            err.to_string(),
            "`profiles.provides`: profile `test` provides `outdir`, the Nextflow outdir, which \
             biffix fills for every run over any profile's value"
        );

        let mut p = form(&["biffix"], &["test"]);
        p.provides.insert("fast".into(), names(&["input"]));
        let err = p.validate(Engine::Nextflow, &fields).unwrap_err();
        assert_eq!(err, ProfileError::UnknownProvider("fast".into()));
        assert!(err.to_string().contains("`fast`"), "{err}");
    }

    #[test]
    fn form_profiles_refuses_bad_clears() {
        let fields = vec![
            FormField { name: "genome".into(), ..FormField::default() },
            FormField { name: "outdir".into(), ..FormField::default() },
        ];
        let mut p = form(&["biffix"], &["clear"]);
        p.clears.insert("clear".into(), names(&["genome"]));
        p.validate(Engine::Nextflow, &fields).unwrap();
        assert!(!FormProfiles { clears: p.clears.clone(), ..FormProfiles::default() }.is_empty());

        // Keyed by an allowed name only: a default is the base clears are read against.
        for key in ["biffix", "fast"] {
            let mut bad = form(&["biffix"], &["clear"]);
            bad.clears.insert(key.into(), names(&["genome"]));
            let err = bad.validate(Engine::Nextflow, &fields).unwrap_err();
            assert_eq!(err, ProfileError::UnknownClearer(key.into()));
            assert!(err.to_string().starts_with(&format!("`profiles.clears`: `{key}`")), "{err}");
        }
        let mut bad = form(&["biffix"], &["clear"]);
        bad.clears.insert("clear".into(), names(&["nope"]));
        let err = bad.validate(Engine::Nextflow, &fields).unwrap_err();
        assert_eq!(
            err,
            ProfileError::UnknownClearedField { profile: "clear".into(), param: "nope".into() }
        );
        assert!(err.to_string().contains("clears `nope`, which is not a form field"), "{err}");
        let mut bad = form(&["biffix"], &["clear"]);
        bad.clears.insert("clear".into(), names(&["outdir"]));
        let err = bad.validate(Engine::Nextflow, &fields).unwrap_err();
        assert_eq!(err, ProfileError::ClearsOutdir("clear".into()));
        assert!(err.to_string().contains("clears `outdir`, the Nextflow outdir"), "{err}");
    }

    #[test]
    fn form_profiles_round_trip_omits_empty_clears() {
        let mut p = form(&["biffix"], &["clear"]);
        p.clears.insert("clear".into(), names(&["genome"]));
        let json = serde_json::to_value(&p).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"default": ["biffix"], "allowed": ["clear"],
                               "clears": {"clear": ["genome"]}})
        );
        assert_eq!(serde_json::from_value::<FormProfiles>(json).unwrap(), p);
    }

    #[test]
    fn form_profiles_refuses_prefill_of_provided_param() {
        let fields = vec![
            FormField {
                name: "winnowr".into(),
                prefill: Some(serde_json::json!(false)),
                ..FormField::default()
            },
            FormField { name: "input".into(), ..FormField::default() },
        ];
        let mut p = form(&["biffix"], &["ultra-accuracy"]);
        p.provides.insert("ultra-accuracy".into(), names(&["input"]));
        p.validate(Engine::Nextflow, &fields).unwrap();

        p.provides.insert("ultra-accuracy".into(), names(&["input", "winnowr"]));
        let err = p.validate(Engine::Nextflow, &fields).unwrap_err();
        assert_eq!(
            err,
            ProfileError::PrefilledProvided {
                profile: "ultra-accuracy".into(),
                param: "winnowr".into(),
                default: false
            }
        );
        let msg = err.to_string();
        assert!(
            msg.starts_with("`profiles.provides`: ")
                && msg.contains("`ultra-accuracy`")
                && msg.contains("`winnowr`")
                && msg.contains("set the value in a default profile"),
            "{msg}"
        );

        // A default provider already sets it: the advice is only to drop the prefill.
        let mut p = form(&["biffix"], &["ultra-accuracy"]);
        p.provides.insert("biffix".into(), names(&["winnowr"]));
        let err = p.validate(Engine::Nextflow, &fields).unwrap_err();
        assert_eq!(
            err,
            ProfileError::PrefilledProvided {
                profile: "biffix".into(),
                param: "winnowr".into(),
                default: true
            }
        );
        let msg = err.to_string();
        assert!(
            msg.contains("Drop the prefill (the default profile `biffix` already sets it)")
                && !msg.contains("set the value in a default profile"),
            "{msg}"
        );
    }

    #[test]
    fn run_profiles_resolves_and_dedups() {
        let p = form(&["biffix"], &["ultra-speed", "test"]);
        let got =
            run_profiles(Engine::Nextflow, Some(&p), &names(&["test", "biffix", "test"])).unwrap();
        assert_eq!(
            got,
            RunProfiles {
                requested: names(&["test", "biffix"]),
                effective: names(&["biffix", "test"])
            }
        );
        // The requested order is kept.
        let got =
            run_profiles(Engine::Nextflow, Some(&p), &names(&["test", "ultra-speed"])).unwrap();
        assert_eq!(got.effective, names(&["biffix", "test", "ultra-speed"]));
        // None requested: the defaults, on any version.
        assert_eq!(
            run_profiles(Engine::Nextflow, Some(&p), &[]).unwrap(),
            RunProfiles { requested: vec![], effective: names(&["biffix"]) }
        );
        assert_eq!(run_profiles(Engine::Snakemake, None, &[]).unwrap(), RunProfiles::default());
        // Names are trimmed and blanks dropped; only blanks is none requested, on any version.
        assert_eq!(
            run_profiles(Engine::Nextflow, Some(&p), &names(&[" test", "", "test ", " "])).unwrap(),
            RunProfiles { requested: names(&["test"]), effective: names(&["biffix", "test"]) }
        );
        assert_eq!(
            run_profiles(Engine::Snakemake, None, &names(&[" ", ""])).unwrap(),
            RunProfiles::default()
        );
        assert_eq!(run_profiles(Engine::Nextflow, None, &[]).unwrap(), RunProfiles::default());
    }

    #[test]
    fn run_profiles_refuses() {
        let p = form(&["biffix"], &["test"]);
        let err = run_profiles(Engine::Snakemake, None, &names(&["test"])).unwrap_err();
        assert_eq!(err, ProfileError::RunNeedsNextflow);
        assert_eq!(err.to_string(), "profiles are Nextflow-only");
        let err = run_profiles(Engine::Nextflow, None, &names(&["test"])).unwrap_err();
        assert_eq!(err, ProfileError::NoneDeclared);
        assert_eq!(err.to_string(), "this version declares no profiles");
        let err = run_profiles(Engine::Nextflow, Some(&p), &names(&["gpu"])).unwrap_err();
        assert!(matches!(err, ProfileError::NotAllowed { ref name, .. } if name == "gpu"), "{err}");
    }

    #[test]
    fn form_profiles_round_trip_omits_empty_provides() {
        let p = form(&["biffix"], &["test"]);
        let json = serde_json::to_value(&p).unwrap();
        assert_eq!(json, serde_json::json!({"default": ["biffix"], "allowed": ["test"]}));
        let back: FormProfiles =
            serde_json::from_value(serde_json::json!({"default": ["biffix"], "later": 1})).unwrap();
        assert_eq!(back, form(&["biffix"], &[]));
    }

    #[test]
    fn provided_unions_effective() {
        let p = FormProfiles {
            provides: BTreeMap::from([
                ("biffix".to_string(), names(&["input", "outdir"])),
                ("test".to_string(), names(&["genome", "input"])),
                ("fast".to_string(), names(&[])),
                ("unused".to_string(), names(&["max_cpus"])),
            ]),
            ..form(&["biffix"], &["test", "fast", "unused"])
        };
        assert_eq!(
            p.provided(&names(&["biffix", "test", "fast", "missing"])),
            BTreeSet::from(["genome".to_string(), "input".to_string(), "outdir".to_string()])
        );
        assert!(p.provided(&[]).is_empty());
    }

    /// A param any effective allowed profile clears is not provided, whatever provides it and in
    /// whatever order: conservative, so the form asks for it rather than skip a needed one.
    #[test]
    fn provided_drops_what_a_chosen_profile_clears() {
        let p = FormProfiles {
            provides: BTreeMap::from([
                ("biffix".to_string(), names(&["genome", "mode"])),
                ("clear".to_string(), names(&[])),
                ("again".to_string(), names(&["genome"])),
            ]),
            clears: BTreeMap::from([("clear".to_string(), names(&["genome"]))]),
            ..form(&["biffix"], &["clear", "again"])
        };
        let mode = BTreeSet::from(["mode".to_string()]);
        let both = BTreeSet::from(["genome".to_string(), "mode".to_string()]);
        assert_eq!(p.provided(&names(&["biffix"])), both);
        assert_eq!(p.provided(&names(&["biffix", "again"])), both);
        assert_eq!(p.provided(&names(&["biffix", "clear"])), mode);
        // A later profile that sets it again does not bring it back.
        assert_eq!(p.provided(&names(&["biffix", "clear", "again"])), mode);
        assert_eq!(p.provided(&names(&["biffix", "again", "clear"])), mode);
    }

    /// What the effective profiles clear, whoever sets it again; a default clears nothing.
    #[test]
    fn cleared_unions_effective_clears() {
        let p = FormProfiles {
            provides: BTreeMap::from([("again".to_string(), names(&["genome"]))]),
            clears: BTreeMap::from([("clear".to_string(), names(&["genome", "mode"]))]),
            ..form(&["biffix"], &["clear", "again"])
        };
        let both = BTreeSet::from(["genome".to_string(), "mode".to_string()]);
        assert!(p.cleared(&names(&["biffix"])).is_empty());
        assert!(p.cleared(&names(&["biffix", "again"])).is_empty());
        assert_eq!(p.cleared(&names(&["biffix", "clear"])), both);
        assert_eq!(p.cleared(&names(&["biffix", "clear", "again"])), both);
    }
}
