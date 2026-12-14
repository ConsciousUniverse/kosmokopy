"""
Tests for the version number.

The version is set once, in Cargo.toml. ``kosmokopy --version`` prints it,
and every transfer log records it in its first line ("run_started").
"""

import json
import re
import subprocess
from pathlib import Path

from conftest import KOSMOKOPY_BIN, run_kosmokopy

CARGO_TOML = Path(__file__).resolve().parent.parent / "Cargo.toml"


def cargo_version():
    match = re.search(r'^version = "([^"]+)"$', CARGO_TOML.read_text(), re.MULTILINE)
    assert match, "no version line in Cargo.toml"
    return match.group(1)


class TestVersion:
    def test_version_option_prints_the_cargo_version(self):
        out = subprocess.run(
            [KOSMOKOPY_BIN, "--version"], capture_output=True, text=True, timeout=60,
        )
        assert out.returncode == 0
        assert out.stdout == f"kosmokopy {cargo_version()}\n"
        assert out.stderr == ""

    def test_log_records_the_cargo_version(self, tmp_path):
        src = tmp_path / "src"
        src.mkdir()
        (src / "a.txt").write_bytes(b"a\n")
        result = run_kosmokopy(src=src, dst=tmp_path / "dst", log_dir=tmp_path / "logs")
        assert result["status"] == "finished", result
        with open(result["log"], encoding="utf-8") as f:
            first = json.loads(f.readline())
        assert first["event"] == "run_started"
        assert first["kosmokopy_version"] == cargo_version()
