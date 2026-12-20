import asyncio
import contextlib
import io
import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from scripts import benchmark as bench


class BenchmarkTests(unittest.TestCase):
    def test_summary_groups_round_trips_before_nearest_rank_percentile(self) -> None:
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
        report = bench.summary(trials)
        self.assertEqual(report["launch"]["median_ms"], 12.5)
        self.assertEqual(
            report["tree"],
            {
                "n": 24,
                "min_ms": 3,
                "median_ms": 14.5,
                "max_ms": 26,
                "p95_ms": 25,
            },
        )

    def test_small_tail_run_has_no_launch_measurement_or_percentile(self) -> None:
        result = bench.summary([{"calls": [{"task": "tail", "ns": 500_000}]}])
        self.assertEqual(
            result,
            {"tail": {"n": 1, "min_ms": 0.5, "median_ms": 0.5, "max_ms": 0.5}},
        )

    def test_native_vs_native_baseline_metadata_and_summary(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            baseline = work / "largefile-mcp-base"
            candidate = work / "largefile-mcp-cand"
            baseline.write_bytes(b"native-2.0.0-binary")
            candidate.write_bytes(b"native-2.0.1-binary")
            invocations: list[tuple[Path, bool]] = []

            async def fake_trial(
                binary: Path,
                legacy: bool,
                trial_work: Path,
                hashes: dict[str, str],
                env: dict[str, str],
            ) -> dict:
                invocations.append((binary, legacy))
                is_base = binary == baseline
                return {
                    "server": {
                        "name": "largefile",
                        "version": "2.0.0" if is_base else "2.0.1",
                    },
                    "launch_ns": 10_000_000 if is_base else 8_000_000,
                    "calls": [
                        {
                            "task": "outline",
                            "ns": 2_000_000 if is_base else 1_500_000,
                        }
                    ],
                }

            with (
                patch.object(bench, "fixtures", return_value={"code.py": "a" * 64}),
                patch.object(bench, "trial", side_effect=fake_trial),
                contextlib.redirect_stdout(io.StringIO()),
            ):
                report = asyncio.run(
                    bench.benchmark(baseline, candidate, 2, work, stress=False)
                )

            self.assertEqual(
                invocations,
                [
                    (baseline, False),
                    (candidate, False),
                    (candidate, False),
                    (baseline, False),
                ],
            )
            self.assertFalse(report["baseline_legacy"])
            self.assertIsNone(report["baseline_python"])
            self.assertIsNone(report["baseline_packages"])
            self.assertEqual(
                report["server_version"],
                {"baseline": "2.0.0", "native": "2.0.1"},
            )
            self.assertEqual(
                report["executable_sha256"],
                {
                    "baseline": bench.digest(baseline),
                    "native": bench.digest(candidate),
                },
            )
            self.assertEqual(
                report["summary"]["baseline"]["outline"],
                {"n": 2, "min_ms": 2.0, "median_ms": 2.0, "max_ms": 2.0},
            )
            self.assertEqual(
                report["summary"]["native"]["outline"],
                {"n": 2, "min_ms": 1.5, "median_ms": 1.5, "max_ms": 1.5},
            )

    def test_detect_baseline_distinguishes_legacy_v1_venv_from_native_wheel(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            exe_name = "largefile-mcp.exe" if os.name == "nt" else "largefile-mcp"
            py_name = "python.exe" if os.name == "nt" else "python"
            launcher = work / exe_name
            launcher.write_bytes(b"launcher")

            with self.subTest(mode="standalone-native"):
                self.assertEqual(
                    bench.detect_baseline(launcher, {}, work), (False, None)
                )
                self.assertEqual(
                    bench.detect_baseline(launcher, {}, work, legacy_v1_baseline=True),
                    (True, None),
                )

            (work / py_name).write_bytes(b"python")
            v2_payload = json.dumps(["3.13.2", {"largefile": "2.0.1"}]).encode()
            with (
                self.subTest(mode="v2-wheel-in-venv"),
                patch.object(bench.subprocess, "check_output", return_value=v2_payload),
            ):
                self.assertEqual(
                    bench.detect_baseline(launcher, {}, work), (False, None)
                )
                with self.assertRaisesRegex(ValueError, "Expected largefile 1.1.0"):
                    bench.detect_baseline(launcher, {}, work, legacy_v1_baseline=True)

            v1_packages = {"largefile": "1.1.0", "mcp": "1.30.0"}
            v1_payload = json.dumps(["3.11.14", v1_packages]).encode()
            with (
                self.subTest(mode="v1-venv"),
                patch.object(bench.subprocess, "check_output", return_value=v1_payload),
            ):
                self.assertEqual(
                    bench.detect_baseline(launcher, {}, work),
                    (True, ("3.11.14", v1_packages)),
                )


if __name__ == "__main__":
    unittest.main()
