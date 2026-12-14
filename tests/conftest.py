"""
Kosmokopy — External Integration Test Suite
=============================================

Shared fixtures, configuration, and the CLI runner helper.

Every test invokes the actual Kosmokopy Rust binary (via ``--cli``)
to perform the transfer, then verifies the results in Python.

Environment variables (all optional — remote tests are skipped if unset):

  KOSMOKOPY_TEST_REMOTE_HOST    SSH host for remote tests
                                  e.g. "myserver" or "user@myserver"
  KOSMOKOPY_TEST_REMOTE_PATH    Writable base path on that host
                                  e.g. "/tmp/kosmokopy_test"
  KOSMOKOPY_TEST_REMOTE_HOST2   Second SSH host (for remote→remote tests)
  KOSMOKOPY_TEST_REMOTE_PATH2   Writable base path on second host
  KOSMOKOPY_TEST_SOURCE_DIR     Local directory with real files to use as
                                  source material.  If unset, synthetic test
                                  files are generated automatically.
  KOSMOKOPY_BIN                 Path to the kosmokopy binary.  Defaults to
                                  target/debug/kosmokopy relative to the
                                  project root.
"""

import hashlib
import json
import os
import platform
import shutil
import subprocess
import tempfile
from datetime import datetime
from pathlib import Path

import pytest


# ── Locate the binary ──────────────────────────────────────────────────

_PROJECT_ROOT = Path(__file__).resolve().parent.parent
KOSMOKOPY_BIN = os.environ.get(
    "KOSMOKOPY_BIN",
    str(_PROJECT_ROOT / "target" / "debug" / "kosmokopy"),
)
_REPORTS_DIR = _PROJECT_ROOT / "tests" / "reports"


# ── Configuration from environment ──────────────────────────────────────

REMOTE_HOST = os.environ.get("KOSMOKOPY_TEST_REMOTE_HOST")
REMOTE_PATH = os.environ.get("KOSMOKOPY_TEST_REMOTE_PATH")
REMOTE_HOST2 = os.environ.get("KOSMOKOPY_TEST_REMOTE_HOST2")
REMOTE_PATH2 = os.environ.get("KOSMOKOPY_TEST_REMOTE_PATH2")
SOURCE_DIR = os.environ.get("KOSMOKOPY_TEST_SOURCE_DIR")

# SSH control-socket args — mirrors what the app uses
SSH_CTL = [
    "-o", "ControlMaster=auto",
    "-o", "ControlPath=/tmp/kosmokopy_test_ssh_%h_%p_%r",
    "-o", "ControlPersist=60",
]


# ── Skip markers ────────────────────────────────────────────────────────

requires_remote = pytest.mark.skipif(
    not (REMOTE_HOST and REMOTE_PATH),
    reason="KOSMOKOPY_TEST_REMOTE_HOST / _PATH not set",
)
requires_remote2 = pytest.mark.skipif(
    not (REMOTE_HOST2 and REMOTE_PATH2),
    reason="KOSMOKOPY_TEST_REMOTE_HOST2 / _PATH2 not set",
)
requires_rsync = pytest.mark.skipif(
    shutil.which("rsync") is None,
    reason="rsync not installed",
)


# Every run writes a transfer log. Unless a test names its own folder, the
# logs go to one temporary folder per test session, so test runs never write
# into the real log folder.
DEFAULT_LOG_DIR = tempfile.mkdtemp(prefix="kosmokopy_test_logs_")


def _env_with_log_dir(log_dir, extra_env=None):
    env = dict(os.environ)
    env["KOSMOKOPY_LOG_DIR"] = str(log_dir if log_dir is not None else DEFAULT_LOG_DIR)
    env.update(extra_env or {})
    return env


# ── CLI runner ──────────────────────────────────────────────────────────

def run_kosmokopy(
    *,
    src=None,
    dst,
    src_files=None,
    move=False,
    conflict="skip",
    strip_spaces=False,
    mode="folders",
    method="standard",
    exclude=None,
    log_dir=None,
    resume=False,
    extra_env=None,
):
    """
    Invoke ``kosmokopy --cli`` with the given options and return the
    parsed JSON result dict. ``extra_env`` adds or replaces environment
    variables for this run only.

    Returns a dict with either:
      {"status": "finished", "copied": N, "skipped": [...], "excluded": N, "errors": [...]}
    or:
      {"status": "error", "message": "..."}
    """
    cmd = [KOSMOKOPY_BIN, "--cli"]

    if src is not None:
        cmd += ["--src", str(src)]
    if src_files is not None:
        cmd += ["--src-files", ",".join(str(f) for f in src_files)]

    cmd += ["--dst", str(dst)]

    if move:
        cmd.append("--move")

    cmd += ["--conflict", conflict]

    if strip_spaces:
        cmd.append("--strip-spaces")

    if resume:
        cmd.append("--resume")

    cmd += ["--mode", mode]
    cmd += ["--method", method]

    if exclude:
        for pat in exclude:
            cmd += ["--exclude", pat]

    result = subprocess.run(
        cmd, capture_output=True, text=True, timeout=300, env=_env_with_log_dir(log_dir, extra_env),
    )

    # Parse the JSON line from stdout
    stdout = result.stdout.strip()
    if stdout:
        return json.loads(stdout)

    # Fallback — binary failed without producing JSON
    return {
        "status": "error",
        "message": f"exit code {result.returncode}: {result.stderr.strip()}",
    }


def run_kosmokopy_with_cancel(
    *,
    src=None,
    dst,
    src_files=None,
    move=False,
    conflict="skip",
    strip_spaces=False,
    mode="folders",
    method="standard",
    exclude=None,
    cancel_after=0.3,
    log_dir=None,
):
    """
    Invoke ``kosmokopy --cli`` and send SIGINT after *cancel_after* seconds.

    Returns the parsed JSON result dict (status should be ``"cancelled"``).
    """
    import signal
    import time

    cmd = [KOSMOKOPY_BIN, "--cli"]

    if src is not None:
        cmd += ["--src", str(src)]
    if src_files is not None:
        cmd += ["--src-files", ",".join(str(f) for f in src_files)]

    cmd += ["--dst", str(dst)]

    if move:
        cmd.append("--move")

    cmd += ["--conflict", conflict]

    if strip_spaces:
        cmd.append("--strip-spaces")

    cmd += ["--mode", mode]
    cmd += ["--method", method]

    if exclude:
        for pat in exclude:
            cmd += ["--exclude", pat]

    proc = subprocess.Popen(
        cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        env=_env_with_log_dir(log_dir),
    )
    time.sleep(cancel_after)
    proc.send_signal(signal.SIGINT)
    stdout, stderr = proc.communicate(timeout=30)

    stdout = stdout.strip()
    if stdout:
        return json.loads(stdout)

    return {
        "status": "error",
        "message": f"exit code {proc.returncode}: {stderr.strip()}",
    }


# ── Helpers ─────────────────────────────────────────────────────────────

def sha256_of_file(path):
    """Return hex SHA-256 digest of a local file."""
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def sha256_remote(host, remote_path):
    """Return hex SHA-256 digest of a remote file via SSH."""
    r = subprocess.run(
        ["ssh"] + SSH_CTL + [host, "sha256sum " + _sq(remote_path)],
        capture_output=True, text=True,
    )
    if r.returncode == 0 and r.stdout.strip():
        return r.stdout.strip().split()[0]
    r = subprocess.run(
        ["ssh"] + SSH_CTL + [host, "shasum -a 256 " + _sq(remote_path)],
        capture_output=True, text=True,
    )
    if r.returncode == 0 and r.stdout.strip():
        return r.stdout.strip().split()[0]
    raise RuntimeError("Cannot hash remote file {} on {}".format(remote_path, host))


def remote_file_exists(host, remote_path):
    r = subprocess.run(
        ["ssh"] + SSH_CTL + [host, "test -e " + _sq(remote_path)],
        capture_output=True,
    )
    return r.returncode == 0


def remote_ls(host, remote_dir):
    """List files under a remote directory (returns full paths)."""
    r = subprocess.run(
        ["ssh"] + SSH_CTL + [host, "find " + _sq(remote_dir) + " -type f 2>/dev/null"],
        capture_output=True, text=True,
    )
    if r.returncode != 0:
        return []
    return [l.strip() for l in r.stdout.strip().splitlines() if l.strip()]


def remote_read(host, remote_path):
    """Read a remote file's contents."""
    r = subprocess.run(
        ["ssh"] + SSH_CTL + [host, "cat " + _sq(remote_path)],
        capture_output=True,
    )
    assert r.returncode == 0, "Failed to read {} on {}".format(remote_path, host)
    return r.stdout


def remote_rm_rf(host, remote_path):
    """Recursively remove a remote directory."""
    subprocess.run(
        ["ssh"] + SSH_CTL + [host, "rm -rf " + _sq(remote_path)],
        capture_output=True,
    )


def _sq(s):
    """Shell-quote with single quotes (mirrors Kosmokopy's shell_quote)."""
    return "'" + s.replace("'", "'\\''") + "'"


def files_are_identical(a, b):
    """Byte-by-byte comparison — mirrors the Rust function."""
    a, b = Path(a), Path(b)
    if a.stat().st_size != b.stat().st_size:
        return False
    with open(a, "rb") as fa, open(b, "rb") as fb:
        while True:
            chunk_a = fa.read(8192)
            chunk_b = fb.read(8192)
            if chunk_a != chunk_b:
                return False
            if not chunk_a:
                return True


# ── Fixtures ────────────────────────────────────────────────────────────

@pytest.fixture
def tmp_src(tmp_path):
    """Create a temporary source directory with a handful of test files."""
    src = tmp_path / "source"
    src.mkdir()

    (src / "hello.txt").write_text("Hello, World!\n")
    (src / "data.bin").write_bytes(os.urandom(4096))
    (src / "notes.md").write_text("# Notes\nSome notes here.\n")

    sub = src / "subdir"
    sub.mkdir()
    (sub / "nested.txt").write_text("I am nested.\n")
    (sub / "deep.dat").write_bytes(os.urandom(2048))

    deep = sub / "level2"
    deep.mkdir()
    (deep / "bottom.txt").write_text("Bottom level.\n")

    return src


@pytest.fixture
def tmp_src_with_spaces(tmp_path):
    """Source tree with spaces in filenames and directory names."""
    src = tmp_path / "source spaces"
    src.mkdir()
    (src / "my file.txt").write_text("file with spaces\n")
    (src / "another doc.pdf").write_bytes(b"%PDF-fake content")
    sub = src / "sub folder"
    sub.mkdir()
    (sub / "inner file.txt").write_text("inner\n")
    return src


@pytest.fixture
def tmp_src_with_exclusions(tmp_path):
    """Source tree designed for testing exclusion patterns."""
    src = tmp_path / "source"
    src.mkdir()

    (src / "keep.txt").write_text("keep\n")
    (src / "skip_me.log").write_text("log\n")
    (src / "data.tmp").write_text("temp\n")
    (src / "PHOTO.JPG").write_bytes(b"\xff\xd8\xff\xe0 fake jpg")
    (src / "snapshot.jpg").write_bytes(b"\xff\xd8\xff\xe0 another jpg")

    exc = src / "cache"
    exc.mkdir()
    (exc / "cached.dat").write_bytes(b"cached")

    kept = src / "important"
    kept.mkdir()
    (kept / "doc.txt").write_text("important doc\n")

    build = src / "build_output"
    build.mkdir()
    (build / "artifact.o").write_bytes(b"obj")

    return src


@pytest.fixture
def tmp_dst(tmp_path):
    """Empty destination directory."""
    dst = tmp_path / "dest"
    dst.mkdir()
    return dst


@pytest.fixture
def real_source():
    """Use user-supplied source directory if available."""
    if SOURCE_DIR and Path(SOURCE_DIR).is_dir():
        return Path(SOURCE_DIR)
    pytest.skip("KOSMOKOPY_TEST_SOURCE_DIR not set or not a directory")


@pytest.fixture
def remote_dest():
    """Provide a unique remote destination path; clean up after test."""
    if not (REMOTE_HOST and REMOTE_PATH):
        pytest.skip("Remote host not configured")
    test_dir = "{}/test_{}_{}".format(REMOTE_PATH.rstrip("/"), os.getpid(), id(object()))
    subprocess.run(
        ["ssh"] + SSH_CTL + [REMOTE_HOST, "mkdir -p " + _sq(test_dir)],
        check=True, capture_output=True,
    )
    yield REMOTE_HOST, test_dir
    remote_rm_rf(REMOTE_HOST, test_dir)


@pytest.fixture
def remote_src():
    """Create a remote source directory with test files; clean up after."""
    if not (REMOTE_HOST and REMOTE_PATH):
        pytest.skip("Remote host not configured")
    test_dir = "{}/src_{}_{}".format(REMOTE_PATH.rstrip("/"), os.getpid(), id(object()))
    subprocess.run(
        ["ssh"] + SSH_CTL + [REMOTE_HOST, "mkdir -p " + _sq(test_dir)],
        check=True, capture_output=True,
    )
    with tempfile.TemporaryDirectory() as td:
        p = Path(td)
        (p / "remote_a.txt").write_text("Remote file A\n")
        (p / "remote_b.bin").write_bytes(os.urandom(2048))
        sub = p / "rsub"
        sub.mkdir()
        (sub / "remote_c.txt").write_text("Remote nested C\n")
        subprocess.run(
            ["scp"] + SSH_CTL + ["-q", "-r"]
            + [str(p / "remote_a.txt"), str(p / "remote_b.bin"), str(p / "rsub")]
            + ["{}:{}/".format(REMOTE_HOST, test_dir)],
            check=True, capture_output=True,
        )
    yield REMOTE_HOST, test_dir
    remote_rm_rf(REMOTE_HOST, test_dir)


@pytest.fixture
def remote_dest2():
    """Remote destination on second host; clean up after."""
    if not (REMOTE_HOST2 and REMOTE_PATH2):
        pytest.skip("Second remote host not configured")
    test_dir = "{}/test2_{}_{}".format(REMOTE_PATH2.rstrip("/"), os.getpid(), id(object()))
    subprocess.run(
        ["ssh"] + SSH_CTL + [REMOTE_HOST2, "mkdir -p " + _sq(test_dir)],
        check=True, capture_output=True,
    )
    yield REMOTE_HOST2, test_dir
    remote_rm_rf(REMOTE_HOST2, test_dir)


# -- Endpoints: one folder, on this machine or on a remote host ----------
#
# The tests that run on every route (local or remote source, local or remote
# destination, standard or rsync) use these so the same test body works on
# all of them. Each endpoint is a folder; paths given to its methods are
# relative to that folder and use "/" as the separator.

_unique_counter = [0]


def _unique_name(prefix):
    _unique_counter[0] += 1
    return "{}_{}_{}".format(prefix, os.getpid(), _unique_counter[0])


class LocalEndpoint:
    is_remote = False

    def __init__(self, path):
        self.path = Path(path)
        self.path.mkdir(parents=True, exist_ok=True)

    def spec(self, rel=""):
        """The path as given to --src or --dst."""
        return str(self.path / rel) if rel else str(self.path)

    def logged(self, rel=""):
        """The path as the transfer log writes it."""
        return self.spec(rel)

    def write(self, files):
        """Create files from a {relative path: bytes} dict."""
        for rel, data in files.items():
            p = self.path / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_bytes(data)

    def tree(self):
        """Return {relative path: sha256} for every file under the folder."""
        out = {}
        for p in self.path.rglob("*"):
            if p.is_file():
                out[p.relative_to(self.path).as_posix()] = sha256_of_file(p)
        return out

    def exists(self, rel):
        return (self.path / rel).exists()

    def cleanup(self):
        if self.path.exists():
            for p in self.path.rglob("*"):
                if p.is_dir():
                    p.chmod(0o755)
            shutil.rmtree(self.path, ignore_errors=True)


class RemoteEndpoint:
    is_remote = True

    def __init__(self, host, path):
        self.host = host
        self.path = path.rstrip("/")
        subprocess.run(
            ["ssh"] + SSH_CTL + [host, "mkdir -p " + _sq(self.path)],
            check=True, capture_output=True,
        )

    def spec(self, rel=""):
        return "{}:{}".format(self.host, self.path + "/" + rel if rel else self.path)

    def logged(self, rel=""):
        return self.spec(rel)

    def write(self, files):
        with tempfile.TemporaryDirectory() as td:
            staging = Path(td) / "tree"
            staging.mkdir()
            for rel, data in files.items():
                p = staging / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_bytes(data)
            # Copy the contents of the staging folder into the endpoint folder.
            subprocess.run(
                ["scp"] + SSH_CTL + ["-q", "-r"]
                + [str(p) for p in staging.iterdir()]
                + ["{}:{}/".format(self.host, self.path)],
                check=True, capture_output=True,
            )

    def tree(self):
        r = subprocess.run(
            ["ssh"] + SSH_CTL + [
                self.host,
                "cd " + _sq(self.path) + " && find . -type f -exec sha256sum {} +",
            ],
            capture_output=True, text=True,
        )
        out = {}
        for line in r.stdout.splitlines():
            if not line.strip():
                continue
            digest, rel = line.split("  ", 1)
            out[rel[2:] if rel.startswith("./") else rel] = digest
        return out

    def exists(self, rel):
        return remote_file_exists(self.host, self.path + "/" + rel)

    def cleanup(self):
        remote_rm_rf(self.host, self.path)


# Every combination the program handles: (source, destination, method).
ROUTES = [
    ("local", "local", "standard"),
    ("local", "local", "rsync"),
    ("local", "remote", "standard"),
    ("local", "remote", "rsync"),
    ("remote", "local", "standard"),
    ("remote", "local", "rsync"),
    ("remote", "remote", "standard"),
    ("remote", "remote", "rsync"),
]
ROUTE_IDS = ["{}-to-{}-{}".format(*r) for r in ROUTES]


class Route:
    """A source endpoint, a destination endpoint and a transfer method."""

    def __init__(self, src, dst, method):
        self.src = src
        self.dst = dst
        self.method = method

    @property
    def dst_is_remote(self):
        return self.dst.is_remote

    @property
    def src_is_remote(self):
        return self.src.is_remote

    def run(self, src_rel="", dst_rel="", **kwargs):
        """Run Kosmokopy from src/<src_rel> to dst/<dst_rel> on this route."""
        kwargs.setdefault("method", self.method)
        return run_kosmokopy(src=self.src.spec(src_rel), dst=self.dst.spec(dst_rel), **kwargs)


def _make_endpoint(where, tmp_path, label, second_host=False):
    if where == "local":
        return LocalEndpoint(tmp_path / label)
    if second_host:
        return RemoteEndpoint(REMOTE_HOST2, "{}/{}".format(REMOTE_PATH2.rstrip("/"), _unique_name(label)))
    return RemoteEndpoint(REMOTE_HOST, "{}/{}".format(REMOTE_PATH.rstrip("/"), _unique_name(label)))


def _route(param, tmp_path):
    src_where, dst_where, method = param
    if method == "rsync" and shutil.which("rsync") is None:
        pytest.skip("rsync not installed")
    if "remote" in (src_where, dst_where) and not (REMOTE_HOST and REMOTE_PATH):
        pytest.skip("KOSMOKOPY_TEST_REMOTE_HOST / _PATH not set")
    if src_where == "remote" and dst_where == "remote" and not (REMOTE_HOST2 and REMOTE_PATH2):
        pytest.skip("KOSMOKOPY_TEST_REMOTE_HOST2 / _PATH2 not set")

    src = _make_endpoint(src_where, tmp_path, "src")
    dst = _make_endpoint(dst_where, tmp_path, "dst", second_host=(src_where == "remote"))
    try:
        yield Route(src, dst, method)
    finally:
        src.cleanup()
        dst.cleanup()


@pytest.fixture(params=ROUTES, ids=ROUTE_IDS)
def route(request, tmp_path):
    yield from _route(request.param, tmp_path)


# The four routes that use rsync, for features only rsync has.
RSYNC_ROUTES = [r for r in ROUTES if r[2] == "rsync"]


@pytest.fixture(params=RSYNC_ROUTES, ids=["{}-to-{}-{}".format(*r) for r in RSYNC_ROUTES])
def rsync_route(request, tmp_path):
    yield from _route(request.param, tmp_path)


# ── Automatic report generation ─────────────────────────────────────────

_collected_results = []  # populated by pytest_runtest_makereport


@pytest.hookimpl(tryfirst=True, hookwrapper=True)
def pytest_runtest_makereport(item, call):
    """Capture every test outcome (setup / call / teardown)."""
    outcome = yield
    rep = outcome.get_result()
    # We only care about the "call" phase (the actual test body),
    # but also record setup/teardown failures.
    if rep.when == "call" or (rep.when != "call" and rep.failed):
        _collected_results.append(rep)


def pytest_terminal_summary(terminalreporter, exitstatus, config):
    """Generate a timestamped report file after the full test run."""
    _REPORTS_DIR.mkdir(parents=True, exist_ok=True)

    now = datetime.now()
    timestamp = now.strftime("%Y-%m-%d_%H%M%S")
    report_path = _REPORTS_DIR / "report_{}.txt".format(timestamp)

    passed = []
    failed = []
    skipped = []
    errored = []

    for rep in _collected_results:
        nodeid = rep.nodeid
        if rep.passed:
            passed.append(nodeid)
        elif rep.failed:
            failed.append((nodeid, rep.longreprtext))
        elif rep.skipped:
            skipped.append((nodeid, str(rep.longrepr)))

    # Also pick up skipped tests from the terminal reporter
    # (skips during collection or setup won't appear in _collected_results)
    if "skipped" in terminalreporter.stats:
        already_skipped = {s[0] for s in skipped}
        for rep in terminalreporter.stats["skipped"]:
            if rep.nodeid not in already_skipped:
                skipped.append((rep.nodeid, str(rep.longrepr)))

    total = len(passed) + len(failed) + len(skipped) + len(errored)
    duration = now - _session_start

    lines = []
    lines.append("=" * 72)
    lines.append("  Kosmokopy Test Report")
    lines.append("=" * 72)
    lines.append("")
    lines.append("Date     : {}".format(now.strftime("%Y-%m-%d %H:%M:%S")))
    lines.append("Duration : {:.2f}s".format(duration.total_seconds()))
    lines.append("Platform : {} {} ({})".format(
        platform.system(), platform.release(), platform.machine(),
    ))
    lines.append("Python   : {}".format(platform.python_version()))
    lines.append("Binary   : {}".format(KOSMOKOPY_BIN))
    lines.append("")

    lines.append("Remote hosts:")
    lines.append("  Host 1 : {}".format(REMOTE_HOST or "(not configured)"))
    if REMOTE_HOST:
        lines.append("  Path 1 : {}".format(REMOTE_PATH))
    lines.append("  Host 2 : {}".format(REMOTE_HOST2 or "(not configured)"))
    if REMOTE_HOST2:
        lines.append("  Path 2 : {}".format(REMOTE_PATH2))
    lines.append("")

    lines.append("-" * 72)
    lines.append("  SUMMARY:  {} passed, {} failed, {} skipped  (total {})".format(
        len(passed), len(failed), len(skipped), total,
    ))
    lines.append("-" * 72)
    lines.append("")

    if failed:
        lines.append("FAILURES ({})".format(len(failed)))
        lines.append("")
        for nodeid, longrepr in failed:
            lines.append("  FAIL  {}".format(nodeid))
            for detail_line in longrepr.splitlines():
                lines.append("        {}".format(detail_line))
            lines.append("")

    if skipped:
        lines.append("SKIPPED ({})".format(len(skipped)))
        lines.append("")
        for nodeid, reason in skipped:
            lines.append("  SKIP  {}  -- {}".format(nodeid, reason))
        lines.append("")

    lines.append("PASSED ({})".format(len(passed)))
    lines.append("")
    for nodeid in passed:
        lines.append("  OK    {}".format(nodeid))
    lines.append("")
    lines.append("=" * 72)
    lines.append("")

    report_text = "\n".join(lines)
    report_path.write_text(report_text)

    terminalreporter.write_sep("=", "Report saved to {}".format(report_path))


# Track session start time
_session_start = datetime.now()


def pytest_sessionstart(session):
    global _session_start
    _session_start = datetime.now()
    # macOS checks a newly built program the first time it runs, which can
    # delay its start by a second or more. Launch it once here, so the
    # cancellation tests (which press Ctrl+C a fraction of a second after
    # starting it) do not interrupt it before it is ready.
    if Path(KOSMOKOPY_BIN).exists():
        subprocess.run([KOSMOKOPY_BIN, "--cli"], capture_output=True, timeout=120)
