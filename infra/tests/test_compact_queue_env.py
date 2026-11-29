"""The Lambdas' compact queue variables (`compact_queue_env`, `short_queue_names`)."""

import json
from pathlib import Path

import pytest

from biffix_infra.config.model import QueuePricing
from biffix_infra.constructs import reconcile
from biffix_infra.constructs.reconcile import compact_queue_env, short_queue_names

SPOT: QueuePricing = {"capacity": "spot", "volume": {"gb": 300, "throughput": 500}}
ON_DEMAND: QueuePricing = {"capacity": "on_demand", "volume": {"gb": 30}}

# The value the Rust reader's test parses (`crates/biffix-ingest/tests/it/config_env.rs`), so a
# change to the shape on either side fails a test on that side.
FIXTURE = Path(__file__).parent / "fixtures" / "reconcile_queue_env.json"


def fixture_env() -> dict[str, str]:
    """The reconcile Lambda's queue variables for a small deploy (tenant `t`), with a queue-class
    named like the prefix (`biffix-t-gpu`, whose queue is `biffix-t-biffix-t-gpu`)."""
    return compact_queue_env(
        "biffix-t-",
        ["biffix-t-coordinator", "biffix-t-single-8xl"],
        ["biffix-t-cpu-spot", "biffix-t-arch-c7a", "biffix-t-biffix-t-gpu"],
        {
            "biffix-t-coordinator": ON_DEMAND,
            "biffix-t-single-8xl": {"capacity": "on_demand", "volume": {"gb": 100}},
            "biffix-t-cpu-spot": SPOT,
            "biffix-t-arch-c7a": SPOT,
            "biffix-t-biffix-t-gpu": {
                "capacity": "spot",
                "volume": {"gb": 1000, "iops": 16000, "throughput": 1000},
            },
        },
    )


def test_the_rust_reader_s_fixture_is_what_the_cdk_writes() -> None:
    assert json.loads(FIXTURE.read_text()) == fixture_env()


def test_each_queue_is_named_once_and_queues_that_price_alike_share_a_group() -> None:
    pricing = {
        "biffix-t-cpu-spot": SPOT,
        "biffix-t-arch-c7a": SPOT,
        "biffix-t-coordinator": ON_DEMAND,
        "biffix-t-cpu-ondemand": ON_DEMAND,
    }
    env = compact_queue_env(
        "biffix-t-",
        ["biffix-t-coordinator"],
        ["biffix-t-cpu-spot", "biffix-t-arch-c7a", "biffix-t-cpu-ondemand"],
        pricing,
    )
    assert env["BIFFIX_QUEUE_PREFIX"] == "biffix-t-"
    assert env["BIFFIX_COORDINATOR_QUEUES"] == "coordinator"
    # The probe's order, kept.
    assert env["BIFFIX_WORKER_QUEUES"] == "cpu-spot,arch-c7a,cpu-ondemand"
    groups = json.loads(env["BIFFIX_QUEUE_PRICING"])
    assert groups == [
        {**ON_DEMAND, "queues": ["coordinator", "cpu-ondemand"]},
        {**SPOT, "queues": ["arch-c7a", "cpu-spot"]},
    ]
    # The same input, in another order, writes the same value (a stable template).
    shuffled = dict(reversed(list(pricing.items())))
    assert (
        compact_queue_env("biffix-t-", [], [], shuffled)["BIFFIX_QUEUE_PRICING"]
        == (env["BIFFIX_QUEUE_PRICING"])
    )


def test_no_pricing_writes_no_pricing_variable() -> None:
    env = compact_queue_env("biffix-t-", ["biffix-t-coordinator"], [], None)
    assert "BIFFIX_QUEUE_PRICING" not in env
    assert env["BIFFIX_WORKER_QUEUES"] == ""


def test_a_queue_not_named_after_the_prefix_is_refused() -> None:
    # Its short name would be read back as another queue's.
    with pytest.raises(ValueError, match=r"queue 'other-cpu' is not named after .*'biffix-t-'"):
        short_queue_names("biffix-t-", ["other-cpu"])
    with pytest.raises(ValueError, match="not named after"):
        compact_queue_env("biffix-t-", [], [], {"other-cpu": SPOT})


def test_queue_variables_over_the_budget_are_refused_at_synth(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    # Rather than a deploy that CloudFormation rolls back: each distinct pricing is a group.
    pricing: dict[str, QueuePricing] = {
        f"biffix-t-q{i:02}": {"capacity": "spot", "volume": {"gb": 100 + i}} for i in range(60)
    }
    with pytest.raises(ValueError, match=r"queue variables take \d+ bytes, more than 3000"):
        compact_queue_env("biffix-t-", [], list(pricing), pricing)
    # The same queue-classes priced alike fit.
    alike = dict.fromkeys(pricing, SPOT)
    compact_queue_env("biffix-t-", [], list(alike), alike)
    monkeypatch.setattr(reconcile, "QUEUE_ENV_BUDGET", 10)
    with pytest.raises(ValueError, match="more than 10"):
        compact_queue_env("biffix-t-", [], list(alike), alike)
