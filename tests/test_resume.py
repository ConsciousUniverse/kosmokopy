"""
Tests for "Resume interrupted transfers" (``--resume``, rsync only).

With resuming on, rsync keeps a partly copied file in a ".rsync-partial"
folder beside its destination, and the next run that copies the file sends
only the rest, then deletes the partial file. Before the first file, Kosmokopy
tests that rsync can do this on every machine in the run. If it cannot, the
window asks whether to go on without resuming; the command line has no one to
ask, so it stops with an error before transferring anything.
"""

import hashlib
import json
import os
import shutil
import stat
import subprocess
import tempfile
from pathlib import Path

from conftest import KOSMOKOPY_BIN, run_kosmokopy

# 1 MB with no repeating pattern rsync could take a shortcut on.
BIG = b"".join(hashlib.sha256(str(i).encode()).digest() for i in range(32_768))


def h(data):
    return hashlib.sha256(data).hexdigest()


def read_log(result):
    assert result.get("log"), result
    with open(result["log"], encoding="utf-8") as f:
        return [json.loads(line) for line in f if line.strip()]


def fake_rsync_without_partial_dir(folder):
    """A folder holding an "rsync" that refuses --partial-dir but otherwise
    runs the real rsync, like an rsync too old to resume."""
    real = shutil.which("rsync")
    folder.mkdir(parents=True, exist_ok=True)
    script = folder / "rsync"
    script.write_text(
        "#!/bin/sh\n"
        'for a in "$@"; do\n'
        '  case "$a" in --partial-dir*) echo "rsync: $a: unknown option" >&2; exit 1;; esac\n'
        "done\n"
        'exec "{}" "$@"\n'.format(real)
    )
    script.chmod(script.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return {"PATH": "{}{}{}".format(folder, os.pathsep, os.environ.get("PATH", ""))}


class TestResume:

    def test_copies_normally_and_leaves_nothing_behind(self, rsync_route, tmp_path):
        files = {"photos/a.txt": b"a\n", "photos/sub/big.bin": BIG}
        rsync_route.src.write(files)
        result = rsync_route.run("photos", resume=True, log_dir=tmp_path / "logs")
        assert result["status"] == "finished", result
        assert result["copied"] == 2
        assert result["errors"] == []
        # No .rsync-partial folder or file is left at the destination.
        assert rsync_route.dst.tree() == {k: h(v) for k, v in files.items()}

        log = read_log(result)
        assert log[0]["event"] == "run_started"
        assert log[0]["resume"] is True
        assert not [e for e in log if e["event"] == "resume_unavailable"]

        # Remote to remote, the folder on this machine that keeps partly
        # fetched files between runs is left with no empty folders.
        relay = Path(tempfile.gettempdir()) / "kosmokopy_relay_resume"
        if relay.exists():
            empty = [p for p in [relay, *relay.rglob("*")] if p.is_dir() and not any(p.iterdir())]
            assert empty == []

    def test_finishes_a_partly_copied_file(self, rsync_route):
        rsync_route.src.write({"photos/big.bin": BIG})
        # What an interrupted run leaves: the first part of the file, kept by rsync.
        rsync_route.dst.write({"photos/.rsync-partial/big.bin": BIG[:300_000]})
        result = rsync_route.run("photos", resume=True)
        assert result["status"] == "finished", result
        assert result["copied"] == 1
        assert result["errors"] == []
        # The file is complete and the partial file has been used up.
        assert rsync_route.dst.tree() == {"photos/big.bin": h(BIG)}

    def test_without_resume_a_partial_file_is_not_used(self, rsync_route):
        rsync_route.src.write({"photos/big.bin": BIG})
        rsync_route.dst.write({"photos/.rsync-partial/big.bin": BIG[:300_000]})
        result = rsync_route.run("photos")
        assert result["status"] == "finished", result
        assert rsync_route.dst.tree() == {
            "photos/big.bin": h(BIG),
            "photos/.rsync-partial/big.bin": h(BIG[:300_000]),
        }

    def test_rsync_that_cannot_resume_stops_the_run_before_any_file(self, rsync_route, tmp_path):
        rsync_route.src.write({"photos/a.txt": b"a\n"})
        env = fake_rsync_without_partial_dir(tmp_path / "old_rsync")
        result = rsync_route.run("photos", resume=True, extra_env=env, log_dir=tmp_path / "logs")
        assert result["status"] == "error", result
        assert "Interrupted transfers cannot be resumed" in result["message"]
        assert "run again without --resume" in result["message"]
        assert rsync_route.dst.tree() == {}

        log = read_log(result)
        (unavailable,) = [e for e in log if e["event"] == "resume_unavailable"]
        assert unavailable["continued"] is False
        assert "this machine" in unavailable["reason"]
        assert log[-1]["event"] == "run_ended"
        assert log[-1]["status"] == "error"
        assert not [e for e in log if e["event"] == "file"]

    def test_the_same_rsync_still_copies_without_resume(self, rsync_route, tmp_path):
        rsync_route.src.write({"photos/a.txt": b"a\n"})
        env = fake_rsync_without_partial_dir(tmp_path / "old_rsync")
        result = rsync_route.run("photos", extra_env=env)
        assert result["status"] == "finished", result
        assert rsync_route.dst.tree() == {"photos/a.txt": h(b"a\n")}


class TestResumeOption:

    def test_resume_needs_rsync(self, tmp_path):
        src = tmp_path / "src"
        src.mkdir()
        (src / "a.txt").write_bytes(b"a\n")
        out = subprocess.run(
            [KOSMOKOPY_BIN, "--cli", "--src", str(src), "--dst", str(tmp_path / "dst"), "--resume"],
            capture_output=True, text=True, timeout=60,
        )
        assert out.returncode == 1
        assert "--resume works only with --method rsync" in out.stderr
        assert not (tmp_path / "dst").exists()

    def test_resume_is_off_unless_asked(self, tmp_path):
        src = tmp_path / "src"
        src.mkdir()
        (src / "a.txt").write_bytes(b"a\n")
        result = run_kosmokopy(src=src, dst=tmp_path / "dst", method="rsync", log_dir=tmp_path / "logs")
        assert result["status"] == "finished", result
        assert read_log(result)[0]["resume"] is False
