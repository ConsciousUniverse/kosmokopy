"""
Tests for the transfer log.

Every run writes a log file with one JSON object per line: a first line
recording the settings ("run_started"), a line for each excluded file or
folder ("excluded"), a line for each source file ("file") and a last line
with the totals ("run_ended"). These tests run transfers through
``kosmokopy --cli`` and check the log against what actually happened.
"""

import hashlib
import json
import os
import platform
import re
import subprocess
from pathlib import Path

import pytest

from conftest import KOSMOKOPY_BIN, run_kosmokopy, run_kosmokopy_with_cancel

ISO_UTC = re.compile(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$")


def h(data):
    return hashlib.sha256(data).hexdigest()


def read_log(result):
    """Parse the log named in a run's result: a list of dicts, one per line."""
    assert result.get("log"), result
    with open(result["log"], encoding="utf-8") as f:
        return [json.loads(line) for line in f if line.strip()]


def events(log, kind):
    return [e for e in log if e["event"] == kind]


def file_lines_by_source(log):
    return {e["source"]: e for e in events(log, "file")}


PHOTOS = {
    "photos/top.txt": b"top level\n",
    "photos/data.bin": bytes(range(256)) * 12,
    "photos/sub/nested.txt": b"nested\n",
    "photos/sub/deeper/bottom.txt": b"bottom\n",
}

WITH_EXCLUDED = {
    "photos/keep.txt": b"keep\n",
    "photos/skip_me.log": b"log\n",
    "photos/data.tmp": b"temp\n",
    "photos/cache/cached.dat": b"cached\n",
    "photos/sub/keep2.txt": b"keep 2\n",
    "photos/sub/cache/inner.dat": b"inner\n",
    "photos/build_out/artifact.o": b"obj\n",
}
EXCLUDE = ["/cache", "skip_me.log", "~/build*", "~*.tmp"]


# -- Every route -----------------------------------------------------------


class TestLogOnEveryRoute:

    def test_log_is_written_where_asked(self, route, tmp_path):
        route.src.write(PHOTOS)
        log_dir = tmp_path / "logs"
        result = route.run("photos", log_dir=log_dir)
        assert result["status"] == "finished", result
        assert Path(result["log"]).parent == log_dir
        assert Path(result["log"]).name.endswith(".jsonl")

    def test_first_and_last_lines(self, route, tmp_path):
        route.src.write(WITH_EXCLUDED)
        result = route.run("photos", exclude=EXCLUDE, log_dir=tmp_path / "logs")
        log = read_log(result)

        # Every line belongs to this run and carries a UTC time.
        assert len({e["run"] for e in log}) == 1
        assert all(ISO_UTC.match(e["time"]) for e in log)

        first, last = log[0], log[-1]
        assert first["event"] == "run_started"
        assert first["interface"] == "command line"
        assert first["source"] == route.src.logged("photos")
        assert first["destination"] == route.dst.spec()
        assert first["operation"] == "copy"
        assert first["method"] == route.method
        assert first["mode"] == "folders and files"
        assert first["if_file_exists"] == "skip"
        assert first["strip_spaces"] is False
        assert first["resume"] is False
        assert first["exclusions"] == EXCLUDE
        assert first["machine"]

        assert last["event"] == "run_ended"
        assert last["status"] == "finished"
        assert last["copied"] == result["copied"] == 2
        assert last["skipped"] == len(result["skipped"])
        assert last["errors"] == len(result["errors"])
        assert last["excluded_files"] == result["excluded_files"]
        assert last["excluded_dirs"] == result["excluded_dirs"]

    def test_one_line_per_file_with_destination_size_and_hash(self, route, tmp_path):
        route.src.write(PHOTOS)
        result = route.run("photos", log_dir=tmp_path / "logs")
        log = read_log(result)
        lines = file_lines_by_source(log)
        assert len(events(log, "file")) == len(PHOTOS)

        dst_tree = route.dst.tree()
        for rel, data in PHOTOS.items():
            line = lines[route.src.logged(rel)]
            assert line["outcome"] == "copied"
            assert line["destination"] == route.dst.logged(rel)
            assert line["size"] == len(data)
            assert line["sha256"] == h(data) == dst_tree[rel]
            assert "reason" not in line

    def test_excluded_files_and_folders_are_named(self, route, tmp_path):
        route.src.write(WITH_EXCLUDED)
        result = route.run("photos", exclude=EXCLUDE, log_dir=tmp_path / "logs")
        excluded = events(read_log(result), "excluded")
        folders = {e["path"] for e in excluded if e["kind"] == "folder"}
        files = {e["path"] for e in excluded if e["kind"] == "file"}
        assert folders == {
            route.src.logged("photos/cache"),
            route.src.logged("photos/sub/cache"),
            route.src.logged("photos/build_out"),
        }
        assert files == {
            route.src.logged("photos/skip_me.log"),
            route.src.logged("photos/data.tmp"),
        }

    def test_move_is_recorded_as_moved(self, route, tmp_path):
        route.src.write(PHOTOS)
        result = route.run("photos", move=True, log_dir=tmp_path / "logs")
        log = read_log(result)
        assert read_log(result)[0]["operation"] == "move"
        assert [e["outcome"] for e in events(log, "file")] == ["moved"] * len(PHOTOS)

    def test_skip_rename_and_overwrite_are_recorded(self, route, tmp_path):
        route.src.write(PHOTOS)
        route.run("photos")
        route.src.write({"photos/top.txt": b"changed\n"})
        top = route.src.logged("photos/top.txt")

        skip = file_lines_by_source(read_log(route.run("photos", conflict="skip", log_dir=tmp_path / "a")))
        assert skip[top]["outcome"] == "skipped"
        assert skip[top]["destination"] == route.dst.logged("photos/top.txt")
        assert skip[top]["reason"]

        rename = file_lines_by_source(read_log(route.run("photos", conflict="rename", log_dir=tmp_path / "b")))
        assert rename[top]["outcome"] == "copied"
        assert rename[top]["renamed_from"] == route.dst.logged("photos/top.txt")
        assert rename[top]["destination"] == route.dst.logged("photos/top_1.txt")
        assert rename[top]["sha256"] == h(b"changed\n")

        route.src.write({"photos/top.txt": b"changed again\n"})
        overwrite = file_lines_by_source(read_log(route.run("photos", conflict="overwrite", log_dir=tmp_path / "c")))
        assert overwrite[top]["outcome"] == "copied"
        assert overwrite[top]["replaced_existing"] is True
        assert overwrite[top]["destination"] == route.dst.logged("photos/top.txt")

    def test_identical_file_already_there_is_recorded(self, route, tmp_path):
        route.src.write({"photos/a.txt": b"same\n"})
        route.run("photos")
        a = route.src.logged("photos/a.txt")

        copy = file_lines_by_source(read_log(route.run("photos", conflict="overwrite", log_dir=tmp_path / "a")))
        assert copy[a]["outcome"] == "skipped"
        assert copy[a]["reason"] == "identical at destination"
        assert copy[a]["destination"] == route.dst.logged("photos/a.txt")
        assert copy[a]["sha256"] == h(b"same\n")

        move = file_lines_by_source(read_log(route.run("photos", move=True, log_dir=tmp_path / "b")))
        assert move[a]["outcome"] == "moved"
        assert move[a]["note"] == "an identical copy was already at the destination, so only the source was deleted"
        assert move[a]["sha256"] == h(b"same\n")
        assert not route.src.exists("photos/a.txt")

    def test_same_name_clash_in_one_run_is_recorded(self, route, tmp_path):
        route.src.write({
            "photos/a/same.txt": b"first\n",
            "photos/b/same.txt": b"second\n",
        })
        result = route.run("photos", mode="files", conflict="skip", log_dir=tmp_path / "logs")
        outcomes = sorted(e["outcome"] for e in events(read_log(result), "file"))
        assert outcomes == ["copied", "skipped"]
        for e in events(read_log(result), "file"):
            assert e["destination"] == route.dst.logged("same.txt")


# -- Things that only need this machine ------------------------------------


class TestLogLocal:

    def test_failed_files_are_recorded_with_the_reason(self, tmp_path):
        src = tmp_path / "src" / "photos"
        (src / "sub").mkdir(parents=True)
        (src / "ok.txt").write_bytes(b"ok\n")
        (src / "sub" / "blocked.txt").write_bytes(b"blocked\n")
        dst = tmp_path / "dst"
        (dst / "photos" / "sub").mkdir(parents=True)
        (dst / "photos" / "sub").chmod(0o555)
        try:
            result = run_kosmokopy(src=src, dst=dst, log_dir=tmp_path / "logs")
        finally:
            (dst / "photos" / "sub").chmod(0o755)
        lines = file_lines_by_source(read_log(result))
        assert lines[str(src / "ok.txt")]["outcome"] == "copied"
        blocked = lines[str(src / "sub" / "blocked.txt")]
        assert blocked["outcome"] == "failed"
        assert blocked["reason"]
        assert read_log(result)[-1]["errors"] == len(result["errors"]) == 1

    def test_log_folder_that_cannot_be_used_stops_the_run(self, tmp_path):
        src = tmp_path / "src"
        src.mkdir()
        (src / "a.txt").write_bytes(b"a\n")
        blocker = tmp_path / "not_a_folder"
        blocker.write_text("x")
        dst = tmp_path / "dst"
        result = run_kosmokopy(src=src, dst=dst, log_dir=blocker / "logs")
        assert result["status"] == "error"
        assert "transfer log" in result["message"]
        assert result["log"] is None
        assert not dst.exists() or not any(dst.rglob("*"))

    def test_each_run_gets_its_own_log(self, tmp_path):
        src = tmp_path / "src"
        src.mkdir()
        (src / "a.txt").write_bytes(b"a\n")
        logs = tmp_path / "logs"
        first = run_kosmokopy(src=src, dst=tmp_path / "d1", log_dir=logs)
        second = run_kosmokopy(src=src, dst=tmp_path / "d2", log_dir=logs)
        assert first["log"] != second["log"]
        assert len(list(logs.iterdir())) == 2

    def test_cancelled_run_lists_the_files_done_so_far(self, tmp_path):
        src = tmp_path / "big"
        src.mkdir()
        for i in range(400):
            (src / "file_{:04d}.bin".format(i)).write_bytes(os.urandom(64 * 1024))
        result = run_kosmokopy_with_cancel(
            src=src, dst=tmp_path / "dst", cancel_after=0.3, log_dir=tmp_path / "logs",
        )
        assert result["status"] in ("cancelled", "finished"), result
        log = read_log(result)
        assert log[-1]["event"] == "run_ended"
        assert log[-1]["status"] == result["status"]
        done = [e for e in events(log, "file") if e["outcome"] == "copied"]
        assert len(done) == result["copied"] == log[-1]["copied"]

    def test_unusual_file_names_are_written_correctly(self, tmp_path):
        names = ['quote".txt', "back\\slash.txt", "tab\there.txt", "accent\u00e9.txt"]
        src = tmp_path / "src"
        src.mkdir()
        for n in names:
            (src / n).write_bytes(n.encode("utf-8"))
        result = run_kosmokopy(src=src, dst=tmp_path / "dst", log_dir=tmp_path / "logs")
        assert result["status"] == "finished", result
        sources = set(file_lines_by_source(read_log(result)))
        assert sources == {str(src / n) for n in names}

    def test_individual_files_are_listed_in_the_first_line(self, tmp_path):
        src = tmp_path / "src"
        src.mkdir()
        files = [src / "one.txt", src / "two.txt"]
        for f in files:
            f.write_bytes(f.name.encode())
        result = run_kosmokopy(src_files=files, dst=tmp_path / "dst", log_dir=tmp_path / "logs")
        first = read_log(result)[0]
        assert first["source_files"] == [str(f) for f in files]
        assert "source" not in first

    def test_default_log_folder(self, tmp_path):
        """With no log folder named, logs go to the usual place under the home folder."""
        src = tmp_path / "src"
        src.mkdir()
        (src / "a.txt").write_bytes(b"a\n")
        home = tmp_path / "home"
        home.mkdir()
        env = {k: v for k, v in os.environ.items() if k not in ("KOSMOKOPY_LOG_DIR", "XDG_STATE_HOME")}
        env["HOME"] = str(home)
        out = subprocess.run(
            [KOSMOKOPY_BIN, "--cli", "--src", str(src), "--dst", str(tmp_path / "dst")],
            capture_output=True, text=True, env=env, timeout=60,
        )
        result = json.loads(out.stdout)
        if platform.system() == "Darwin":
            expected = home / "Library" / "Logs" / "Kosmokopy"
        else:
            expected = home / ".local" / "state" / "kosmokopy"
        assert Path(result["log"]).parent == expected
