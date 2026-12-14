"""
Tests that run on every route.

A route is one combination of source (this machine or a remote host),
destination (this machine or a remote host) and method (standard or rsync).
Kosmokopy has a separate transfer routine for each, so each behaviour below
is checked on all eight routes. Routes that need a remote host are skipped
when the KOSMOKOPY_TEST_REMOTE_* variables are not set.
"""

import hashlib
import json
import tempfile
from pathlib import Path

import pytest  # noqa: F401  (the "route" fixture comes from conftest.py)

from conftest import run_kosmokopy


def h(data):
    return hashlib.sha256(data).hexdigest()


PHOTOS = {
    "photos/top.txt": b"top level\n",
    "photos/data.bin": bytes(range(256)) * 12,
    "photos/sub/nested.txt": b"nested\n",
    "photos/sub/deeper/bottom.txt": b"bottom\n",
}


def expected(files, prefix_from="photos/", prefix_to="photos/"):
    return {prefix_to + k[len(prefix_from):]: h(v) for k, v in files.items()}


# -- Copying and moving ----------------------------------------------------


class TestCopyAndMove:

    def test_copy_keeps_folder_structure(self, route):
        route.src.write(PHOTOS)
        result = route.run("photos")
        assert result["status"] == "finished", result
        assert result["copied"] == 4
        assert result["errors"] == []
        assert route.dst.tree() == expected(PHOTOS)
        assert route.src.tree() == {k: h(v) for k, v in PHOTOS.items()}

    def test_files_only_puts_every_file_in_one_folder(self, route):
        route.src.write(PHOTOS)
        result = route.run("photos", mode="files")
        assert result["status"] == "finished", result
        assert result["copied"] == 4
        assert route.dst.tree() == {k.rsplit("/", 1)[-1]: h(v) for k, v in PHOTOS.items()}

    def test_move_deletes_the_source_files(self, route):
        route.src.write(PHOTOS)
        result = route.run("photos", move=True)
        assert result["status"] == "finished", result
        assert result["copied"] == 4
        assert result["errors"] == []
        assert route.dst.tree() == expected(PHOTOS)
        assert route.src.tree() == {}

    def test_single_file_source(self, route):
        route.src.write({"photos/only.txt": b"just one\n"})
        if route.src_is_remote:
            result = route.run("photos/only.txt")
        else:
            result = run_kosmokopy(
                src_files=[route.src.spec("photos/only.txt")],
                dst=route.dst.spec(), method=route.method,
            )
        assert result["status"] == "finished", result
        assert result["copied"] == 1
        assert route.dst.tree() == {"only.txt": h(b"just one\n")}


    def test_no_temporary_folder_is_left(self, route, tmp_path):
        # Remote to remote transfers pass each file through a folder named
        # after the program's process id; it must be gone when the run ends.
        route.src.write(PHOTOS)
        result = route.run("photos", log_dir=tmp_path / "logs")
        assert result["status"] == "finished", result
        with open(result["log"], encoding="utf-8") as f:
            pid = json.loads(f.readline())["run"].split("_")[-2]
        assert not (Path(tempfile.gettempdir()) / "kosmokopy_relay_{}".format(pid)).exists()


# -- A second run onto the same destination --------------------------------


class TestSecondRun:

    def test_skip_leaves_destination_unchanged(self, route):
        route.src.write(PHOTOS)
        route.run("photos")
        before = route.dst.tree()
        route.src.write({"photos/top.txt": b"changed\n"})
        result = route.run("photos", conflict="skip")
        assert result["status"] == "finished", result
        assert result["copied"] == 0
        assert len(result["skipped"]) == 4
        assert route.dst.tree() == before

    def test_overwrite_replaces_changed_file(self, route):
        route.src.write(PHOTOS)
        route.run("photos")
        route.src.write({"photos/top.txt": b"changed\n"})
        result = route.run("photos", conflict="overwrite")
        assert result["status"] == "finished", result
        assert result["errors"] == []
        tree = route.dst.tree()
        assert tree["photos/top.txt"] == h(b"changed\n")
        assert "photos/top_1.txt" not in tree

    def test_rename_keeps_both_versions(self, route):
        route.src.write(PHOTOS)
        route.run("photos")
        route.src.write({"photos/top.txt": b"changed\n"})
        result = route.run("photos", conflict="rename")
        assert result["status"] == "finished", result
        assert result["errors"] == []
        tree = route.dst.tree()
        assert tree["photos/top.txt"] == h(b"top level\n")
        assert tree["photos/top_1.txt"] == h(b"changed\n")


# -- A file already at the destination ---------------------------------------
#
# The same rules apply on every route: a file with the same content as the one
# already at the destination is skipped whatever "If file already exists" says
# (and a move only deletes the source, so the file then exists only at the
# destination), while a file with the same name but different content is
# skipped, overwritten or renamed as chosen. Before, the routes involving a remote host
# did not compare the two files.


def reasons(result):
    return sorted(s.rsplit(": ", 1)[1] for s in result["skipped"])


class TestFileAlreadyThere:

    @pytest.mark.parametrize("conflict", ["skip", "overwrite", "rename"])
    def test_identical_files_are_skipped_whatever_the_setting(self, route, conflict):
        route.src.write(PHOTOS)
        route.run("photos")
        before = route.dst.tree()
        result = route.run("photos", conflict=conflict)
        assert result["status"] == "finished", result
        assert result["copied"] == 0
        assert result["errors"] == []
        assert reasons(result) == ["identical at destination"] * 4
        assert route.dst.tree() == before

    def test_skip_names_a_different_version(self, route):
        route.src.write(PHOTOS)
        route.run("photos")
        route.src.write({"photos/top.txt": b"changed\n"})
        result = route.run("photos", conflict="skip")
        assert result["status"] == "finished", result
        assert reasons(result) == ["different version exists at destination"] + ["identical at destination"] * 3

    @pytest.mark.parametrize("conflict", ["skip", "overwrite", "rename"])
    def test_move_onto_identical_files_only_deletes_the_source(self, route, conflict):
        route.src.write(PHOTOS)
        route.run("photos")
        before = route.dst.tree()
        result = route.run("photos", move=True, conflict=conflict)
        assert result["status"] == "finished", result
        assert result["copied"] == 4
        assert result["errors"] == []
        assert route.dst.tree() == before
        assert route.src.tree() == {}


# -- Two source files with the same name, in "files only" mode -------------
#
# Both files are sent to the same destination name in one run. The second
# must be treated as a clash with the first: skipped, renamed or (only when
# asked) overwritten. Before the fix, the routines that copy to a remote host
# checked for existing files only once, before the run, so the second file
# silently replaced the first whatever the setting was.

SAME_NAME = {
    "photos/a/same.txt": b"first\n",
    "photos/b/same.txt": b"second\n",
    "photos/c/other.txt": b"other\n",
}
FIRST_OR_SECOND = {h(b"first\n"), h(b"second\n")}


class TestSameNameInOneRun:

    def test_skip_keeps_the_first_file(self, route):
        route.src.write(SAME_NAME)
        result = route.run("photos", mode="files", conflict="skip")
        assert result["status"] == "finished", result
        assert result["copied"] == 2
        assert len(result["skipped"]) == 1
        tree = route.dst.tree()
        assert set(tree) == {"same.txt", "other.txt"}
        assert tree["same.txt"] in FIRST_OR_SECOND

    def test_rename_keeps_both_files(self, route):
        route.src.write(SAME_NAME)
        result = route.run("photos", mode="files", conflict="rename")
        assert result["status"] == "finished", result
        assert result["copied"] == 3
        tree = route.dst.tree()
        assert set(tree) == {"same.txt", "same_1.txt", "other.txt"}
        assert {tree["same.txt"], tree["same_1.txt"]} == FIRST_OR_SECOND

    def test_rename_counts_on_past_names_already_there(self, route):
        route.dst.write({"same.txt": b"old\n", "same_1.txt": b"old 1\n"})
        route.src.write(SAME_NAME)
        result = route.run("photos", mode="files", conflict="rename")
        assert result["status"] == "finished", result
        assert result["copied"] == 3
        tree = route.dst.tree()
        assert set(tree) == {"same.txt", "same_1.txt", "same_2.txt", "same_3.txt", "other.txt"}
        assert tree["same.txt"] == h(b"old\n")
        assert tree["same_1.txt"] == h(b"old 1\n")
        assert {tree["same_2.txt"], tree["same_3.txt"]} == FIRST_OR_SECOND

    def test_overwrite_keeps_one_file(self, route):
        route.src.write(SAME_NAME)
        result = route.run("photos", mode="files", conflict="overwrite")
        assert result["status"] == "finished", result
        assert result["copied"] == 3
        tree = route.dst.tree()
        assert set(tree) == {"same.txt", "other.txt"}
        assert tree["same.txt"] in FIRST_OR_SECOND


# -- Exclusions ------------------------------------------------------------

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


class TestExclusions:

    def test_excluded_files_and_folders_are_not_copied(self, route):
        route.src.write(WITH_EXCLUDED)
        result = route.run("photos", exclude=EXCLUDE)
        assert result["status"] == "finished", result
        assert result["copied"] == 2
        assert set(route.dst.tree()) == {"photos/keep.txt", "photos/sub/keep2.txt"}

    def test_exclusion_counts(self, route):
        route.src.write(WITH_EXCLUDED)
        result = route.run("photos", exclude=EXCLUDE)
        # skip_me.log and data.tmp; cache, sub/cache and build_out
        assert result["excluded_files"] == 2
        assert result["excluded_dirs"] == 3


# -- Removing spaces from names --------------------------------------------


class TestStripSpaces:

    def test_spaces_removed_below_destination_only(self, route):
        """The destination folder keeps its own name; spaces go from what is copied into it."""
        route.src.write({
            "my photos/my file.txt": b"one\n",
            "my photos/sub dir/inner file.txt": b"two\n",
        })
        result = route.run("my photos", dst_rel="dest base", strip_spaces=True)
        assert result["status"] == "finished", result
        assert result["copied"] == 2
        assert route.dst.tree() == {
            "dest base/myphotos/myfile.txt": h(b"one\n"),
            "dest base/myphotos/subdir/innerfile.txt": h(b"two\n"),
        }
