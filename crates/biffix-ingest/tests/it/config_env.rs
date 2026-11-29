//! The ingest Lambdas' environment contract: the variables each Lambda's config reads (listed
//! here, the reference for the deploy docs) against what the CDK sets on it. Every variable the CDK
//! sets must be read, and every one the binary requires must be set.

use std::collections::BTreeSet;

use biffix_core::env::{ConfigErrors, Env, EnvError};
use biffix_core::testing::cdk::{assert_contract, env_names};
use biffix_ingest::config::{Capacity, IngestConfig, ReconcileConfig};

const INGEST_PIPELINE: &str =
    include_str!("../../../../infra/biffix_infra/constructs/ingest_pipeline.py");
const RECONCILE: &str = include_str!("../../../../infra/biffix_infra/constructs/reconcile.py");
const WIRING: &str = include_str!("../../../../infra/biffix_infra/wiring.py");

const DB_VARS: &[&str] = &["BIFFIX_DB_SECRET_ARN", "DATABASE_URL"];

/// What the ingest (SQS writer) Lambda reads besides the database.
const INGEST_VARS: &[&str] = &["BIFFIX_COORDINATOR_QUEUES", "BIFFIX_QUEUE_PREFIX"];

/// What the reconcile Lambda reads besides the database.
const RECONCILE_VARS: &[&str] = &[
    "AWS_REGION",
    "BIFFIX_ALARM_PREFIX",
    "BIFFIX_API_READYZ_URL",
    "BIFFIX_CACHE_BUCKETS",
    "BIFFIX_COORDINATOR_QUEUES",
    "BIFFIX_INGEST_DLQ_URL",
    "BIFFIX_INGEST_QUEUE_URL",
    "BIFFIX_QUEUE_PREFIX",
    "BIFFIX_QUEUE_PRICING",
    "BIFFIX_RETENTION_DAYS",
    "BIFFIX_SNAKEMAKE_CACHE_DAYS",
    "BIFFIX_WORKER_QUEUES",
];

fn names(lists: &[&[&str]]) -> BTreeSet<String> {
    lists.iter().flat_map(|list| list.iter().map(|&name| name.to_owned())).collect()
}

/// The variables a config reads, and what it requires (one name, or names one of which suffices,
/// per error), from an empty environment.
fn contract<T: std::fmt::Debug>(
    read: impl Fn(&Env) -> Result<T, ConfigErrors<EnvError>>,
) -> (BTreeSet<String>, Vec<Vec<String>>) {
    let env = Env::from_pairs(std::iter::empty::<(String, String)>());
    let errors = read(&env).expect_err("a config with nothing set");
    let required = errors
        .0
        .iter()
        .filter_map(|error| match error {
            EnvError::Missing { var } => Some(vec![var.clone()]),
            EnvError::MissingOneOf { vars, .. } => Some(vars.clone()),
            _ => None,
        })
        .collect();
    (env.read(), required)
}

#[test]
fn the_ingest_lambda_reads_what_the_cdk_sets_it() {
    let (read, required) = contract(IngestConfig::from_env);
    assert_eq!(read, names(&[DB_VARS, INGEST_VARS]));
    let mut set = env_names(WIRING);
    set.extend(env_names(INGEST_PIPELINE));
    assert_contract("ingest", &set, &read, &required);
    assert!(set.contains("BIFFIX_COORDINATOR_QUEUES"), "{set:?}");
}

#[test]
fn the_reconcile_lambda_reads_what_the_cdk_sets_it() {
    let (read, required) = contract(ReconcileConfig::from_env);
    assert_eq!(read, names(&[DB_VARS, RECONCILE_VARS]));
    let mut set = env_names(WIRING);
    set.extend(env_names(RECONCILE));
    assert_contract("reconcile", &set, &read, &required);
    assert!(required.iter().flatten().any(|v| v == "BIFFIX_INGEST_QUEUE_URL"));
}

/// The queue variables `compact_queue_env` writes for a small deploy
/// (`infra/tests/test_compact_queue_env.py` asserts it writes exactly this), read back to the
/// full queue names and pricing: a change to the shape on either side fails a test on that side.
#[test]
fn the_reconcile_lambda_reads_the_queue_variables_the_cdk_writes() {
    const FIXTURE: &str = include_str!("../../../../infra/tests/fixtures/reconcile_queue_env.json");
    let written: std::collections::BTreeMap<String, String> =
        serde_json::from_str(FIXTURE).unwrap();
    let env = Env::from_pairs(written.into_iter().chain([
        ("DATABASE_URL".into(), "postgres://x".into()),
        ("BIFFIX_INGEST_QUEUE_URL".into(), "q".into()),
    ]));
    let config = ReconcileConfig::from_env(&env).unwrap();
    assert_eq!(config.coordinator_queues, ["biffix-t-coordinator", "biffix-t-single-8xl"]);
    // A queue-class named like the prefix keeps its own name after it.
    assert_eq!(
        config.worker_queues,
        ["biffix-t-cpu-spot", "biffix-t-arch-c7a", "biffix-t-biffix-t-gpu"]
    );
    let pricing: Vec<(&str, Option<&str>, f64, f64, f64)> = config
        .queue_pricing
        .iter()
        .map(|(queue, p)| {
            let v = p.volume.unwrap();
            (queue.as_str(), p.capacity.map(Capacity::as_str), v.gb, v.iops, v.throughput)
        })
        .collect();
    assert_eq!(
        pricing,
        [
            ("biffix-t-arch-c7a", Some("spot"), 300.0, 0.0, 500.0),
            ("biffix-t-biffix-t-gpu", Some("spot"), 1000.0, 16000.0, 1000.0),
            ("biffix-t-coordinator", Some("on_demand"), 30.0, 0.0, 0.0),
            ("biffix-t-cpu-spot", Some("spot"), 300.0, 0.0, 500.0),
            ("biffix-t-single-8xl", Some("on_demand"), 100.0, 0.0, 0.0),
        ]
    );
    // The ingest Lambda reads its coordinator list the same way.
    let ingest = IngestConfig::from_env(&env).unwrap();
    assert_eq!(ingest.coordinator_queues, config.coordinator_queues);
}
