from scripts.benchmark import summary


def test_summary_groups_round_trips_before_nearest_rank_percentile():
    trials = [
        {
            "launch_ns": i * 1_000_000,
            "calls": [
                {"task": "tree", "ns": i * 1_000_000},
                {"task": "tree", "ns": 2_000_000},
            ],
        }
        for i in range(24, 0, -1)
    ]
    report = summary(trials)
    assert report["launch"]["median_ms"] == 12.5
    assert report["tree"] == {
        "n": 24,
        "min_ms": 3,
        "median_ms": 14.5,
        "max_ms": 26,
        "p95_ms": 25,
    }


def test_small_tail_run_has_no_launch_measurement_or_percentile():
    result = summary([{"calls": [{"task": "tail", "ns": 500_000}]}])
    assert result == {"tail": {"n": 1, "min_ms": 0.5, "median_ms": 0.5, "max_ms": 0.5}}
