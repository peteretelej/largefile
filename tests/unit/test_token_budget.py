"""Tests for the token-aware response budgets.

Covers: the estimator contract, env precedence (token var > deprecated
bytes var > default), per-surface ``estimated_tokens`` reporting, the
always-include-first-result guards on both search surfaces, and the
token-accurate single-line cap (the char-vs-byte truncation fix).
"""

import json

from src.config import _resolve_max_output_tokens, config
from src.tools import get_overview, read_content, search_content, search_directory
from src.utils import estimate_tokens

# Slack allowed between the reported estimate and the final payload: the
# estimated_tokens key itself is added after measuring and adds a few tokens.
REPORT_SLACK = 10


# --------------------------------------------------------------------------- #
# Estimator
# --------------------------------------------------------------------------- #


class TestEstimateTokens:
    def test_empty_string_is_zero(self):
        assert estimate_tokens("") == 0

    def test_ascii_is_four_chars_per_token_ceiling(self):
        assert estimate_tokens("abcd") == 1
        assert estimate_tokens("abc") == 1  # ceiling, no banker's rounding
        assert estimate_tokens("a" * 4000) == 1000
        assert estimate_tokens("a" * 4001) == 1001

    def test_non_ascii_is_one_token_per_code_point(self):
        assert estimate_tokens("あ" * 10) == 10
        assert estimate_tokens("😀") == 1
        assert estimate_tokens("👍🏽") == 2  # two code points (base + modifier)

    def test_mixed_ascii_and_cjk(self):
        assert estimate_tokens("abcd" + "ああああ") == 5


# --------------------------------------------------------------------------- #
# Env precedence (one rule site: src.config._resolve_max_output_tokens)
# --------------------------------------------------------------------------- #


class TestBudgetPrecedence:
    def test_token_var_wins_when_both_set(self):
        env = {
            "LARGEFILE_MAX_OUTPUT_TOKENS": "1234",
            "LARGEFILE_MAX_OUTPUT_BYTES": "999999",
        }
        assert _resolve_max_output_tokens(env) == 1234

    def test_bytes_only_converts_with_ceiling(self):
        assert (
            _resolve_max_output_tokens({"LARGEFILE_MAX_OUTPUT_BYTES": "32000"}) == 8000
        )
        assert (
            _resolve_max_output_tokens({"LARGEFILE_MAX_OUTPUT_BYTES": "16001"}) == 4001
        )
        assert _resolve_max_output_tokens({"LARGEFILE_MAX_OUTPUT_BYTES": "1"}) == 1

    def test_neither_set_defaults_to_4000(self):
        assert _resolve_max_output_tokens({}) == 4000

    def test_invalid_token_var_falls_through_to_bytes(self):
        env = {
            "LARGEFILE_MAX_OUTPUT_TOKENS": "abc",
            "LARGEFILE_MAX_OUTPUT_BYTES": "8000",
        }
        assert _resolve_max_output_tokens(env) == 2000

    def test_invalid_bytes_falls_through_to_default(self):
        assert _resolve_max_output_tokens({"LARGEFILE_MAX_OUTPUT_BYTES": "abc"}) == 4000

    def test_both_invalid_defaults(self):
        env = {
            "LARGEFILE_MAX_OUTPUT_TOKENS": "",
            "LARGEFILE_MAX_OUTPUT_BYTES": "not-a-number",
        }
        assert _resolve_max_output_tokens(env) == 4000

    def test_default_budget_with_clean_environment(self, monkeypatch):
        monkeypatch.delenv("LARGEFILE_MAX_OUTPUT_TOKENS", raising=False)
        monkeypatch.delenv("LARGEFILE_MAX_OUTPUT_BYTES", raising=False)
        assert _resolve_max_output_tokens() == 4000


# --------------------------------------------------------------------------- #
# Per-surface estimated_tokens reporting
# --------------------------------------------------------------------------- #


def _assert_reported_matches_payload(result: dict) -> None:
    assert "estimated_tokens" in result
    actual = estimate_tokens(json.dumps(result, default=str))
    # The key is inserted after measuring, so the true payload is a few
    # tokens larger than reported
    assert (
        result["estimated_tokens"] < actual <= result["estimated_tokens"] + REPORT_SLACK
    )


class TestEstimatedTokensReporting:
    def test_read_window_reports_with_next_offset(self, tmp_path, monkeypatch):
        monkeypatch.setattr(config, "max_output_tokens", 60)
        path = tmp_path / "wide.txt"
        path.write_text(
            "".join(f"line {i:02d} " + "x" * 100 + "\n" for i in range(1, 51))
        )
        result = read_content(str(path), offset=1, limit=50)
        assert result["truncated"] is True
        assert "next_offset" in result
        _assert_reported_matches_payload(result)
        assert estimate_tokens(result["content"]) <= 60

    def test_overview_outline_cap_reports(self, tmp_path, monkeypatch):
        monkeypatch.setattr(config, "max_output_tokens", 100)
        path = tmp_path / "many.py"
        path.write_text("".join(f"def fn_{i}():\n    pass\n\n" for i in range(500)))
        result = get_overview(str(path))
        assert result["truncated"] is True
        _assert_reported_matches_payload(result)

    def test_search_content_reports(self, tmp_path, monkeypatch):
        monkeypatch.setattr(config, "max_output_tokens", 80)
        path = tmp_path / "hits.txt"
        path.write_text("".join(f"needle {i} " + "y" * 80 + "\n" for i in range(50)))
        result = search_content(str(path), "needle", fuzzy=False, max_results=50)
        assert result["truncated"] is True
        assert len(result["results"]) < 50
        _assert_reported_matches_payload(result)

    def test_search_directory_groups_report(self, tmp_path, monkeypatch):
        monkeypatch.setattr(config, "max_output_tokens", 80)
        for i in range(10):
            (tmp_path / f"f{i}.txt").write_text("needle\n" + "z" * 200 + "\n")
        result = search_directory(str(tmp_path), "needle", fuzzy=False)
        assert result["truncated"] is True
        _assert_reported_matches_payload(result)


# --------------------------------------------------------------------------- #
# First-result guards (T1878) must survive the unit conversion
# --------------------------------------------------------------------------- #


class TestFirstResultGuards:
    def test_search_content_single_over_budget_result_still_returned(
        self, tmp_path, monkeypatch
    ):
        monkeypatch.setattr(config, "max_output_tokens", 5)
        path = tmp_path / "one.txt"
        path.write_text("needle " + "q" * 10_000 + "\nneedle two\n")
        result = search_content(str(path), "needle", fuzzy=False)
        # The over-budget first result is always included, capped by the
        # 500-char display cap; the second result is cut by the budget
        assert len(result["results"]) == 1
        assert result["truncated"] is True
        assert len(result["results"][0]["match"]) <= 503
        assert result["results"][0]["match"].endswith("...")

    def test_search_directory_first_group_first_match_kept(self, tmp_path, monkeypatch):
        monkeypatch.setattr(config, "max_output_tokens", 5)
        (tmp_path / "a.txt").write_text("needle " + "q" * 10_000 + "\nneedle two\n")
        (tmp_path / "b.txt").write_text("needle\n")
        result = search_directory(str(tmp_path), "needle", fuzzy=False)
        assert result["results"], "first group must survive the budget"
        assert result["results"][0]["file"] == "a.txt"
        assert len(result["results"][0]["matches"]) == 1
        assert result["results"][0]["matches"][0]["match"].endswith("...")
        assert result["truncated"] is True
        assert result["truncated_at"] == "a.txt"


# --------------------------------------------------------------------------- #
# Token-accurate capping on the budget path (T1875 char-vs-byte fix)
# --------------------------------------------------------------------------- #


class TestTruncationTokenAccuracy:
    def test_giant_cjk_line_capped_within_token_budget(self, tmp_path, monkeypatch):
        monkeypatch.setattr(config, "max_output_tokens", 100)
        path = tmp_path / "cjk.txt"
        path.write_text("日" * 20_000 + "\nsecond\n", encoding="utf-8")
        result = read_content(str(path), offset=1, limit=3)
        assert result["truncated"] is True
        assert result["next_offset"] == 2
        assert result["content"].endswith("...")
        assert estimate_tokens(result["content"]) <= 100

    def test_giant_ascii_line_capped_within_token_budget(self, tmp_path, monkeypatch):
        monkeypatch.setattr(config, "max_output_tokens", 100)
        path = tmp_path / "ascii.txt"
        path.write_text("a" * 100_000 + "\nsecond\n")
        result = read_content(str(path), offset=1, limit=3)
        assert estimate_tokens(result["content"]) <= 100

    def test_multibyte_lines_fit_token_budget(self, tmp_path, monkeypatch):
        monkeypatch.setattr(config, "max_output_tokens", 50)
        path = tmp_path / "cjk_many.txt"
        path.write_text("".join("文" * 30 + "\n" for _ in range(100)), encoding="utf-8")
        result = read_content(str(path), offset=1, limit=100)
        assert result["truncated"] is True
        assert estimate_tokens(result["content"]) <= 50
