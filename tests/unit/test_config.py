"""Configuration parsing and bounds validation tests."""

from src.config import _env_float, _env_int, _resolve_max_output_tokens, config


def test_env_int_falls_back_on_empty_or_invalid():
    assert _env_int("X", 42, environ={}) == 42
    assert _env_int("X", 42, environ={"X": ""}) == 42
    assert _env_int("X", 42, environ={"X": "not-a-number"}) == 42


def test_env_int_enforces_minimum():
    assert _env_int("X", 10, minimum=1, environ={"X": "0"}) == 1
    assert _env_int("X", 10, minimum=1, environ={"X": "-5"}) == 1
    assert _env_int("X", 10, minimum=0, environ={"X": "0"}) == 0


def test_env_float_clamps_bounds_and_falls_back():
    assert _env_float("F", 0.8, minimum=0.0, maximum=1.0, environ={"F": "bad"}) == 0.8
    assert _env_float("F", 0.8, minimum=0.0, maximum=1.0, environ={"F": "nan"}) == 0.8
    assert _env_float("F", 0.8, minimum=0.0, maximum=1.0, environ={"F": "inf"}) == 0.8
    assert _env_float("F", 0.8, minimum=0.0, maximum=1.0, environ={"F": "-1"}) == 0.0
    assert _env_float("F", 0.8, minimum=0.0, maximum=1.0, environ={"F": "2.5"}) == 1.0


def test_resolve_max_output_tokens_clamps_non_positive():
    assert _resolve_max_output_tokens({"LARGEFILE_MAX_OUTPUT_TOKENS": "0"}) == 1
    assert _resolve_max_output_tokens({"LARGEFILE_MAX_OUTPUT_TOKENS": "-10"}) == 1
    assert _resolve_max_output_tokens({"LARGEFILE_MAX_OUTPUT_TOKENS": "bad"}) == 4000


def test_dead_context_lines_attribute_removed():
    assert not hasattr(config, "context_lines")
