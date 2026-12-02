"""Run the Windows 36B native probe against generated fixtures only."""

import argparse
import csv
from contextlib import closing, contextmanager
import hashlib
from pathlib import Path
import re
import shutil
import sqlite3
import subprocess
import tempfile
import uuid


def run(command, *, output=False):
    result = subprocess.run([str(arg) for arg in command], capture_output=True,
                            text=True, errors="replace", timeout=60)
    # Keep account details and fixture contents out of the evidence.
    if output or result.returncode:
        print(result.stdout.rstrip(), flush=True)
        if result.stderr:
            print(result.stderr.rstrip(), flush=True)
    print(f"{Path(command[0]).name} {command[1]} exit={result.returncode}", flush=True)
    return result


def checked(command):
    result = run(command)
    result.check_returncode()
    return result.stdout.strip()


def acl(path, *options):
    print(f"acl_target={Path(path).name} operation={options[0]}", flush=True)
    checked(["icacls.exe", path, *options])


def fixture_contents(root):
    work = root / "allowed"
    host_only = root / "host-only"
    work.mkdir()
    host_only.mkdir()
    (work / "allowed-input.txt").write_bytes(b"allowed-test-marker\n")
    db_path = host_only / "app.sqlite"
    with closing(sqlite3.connect(db_path)) as db:
        db.executescript("CREATE TABLE synthetic (id INTEGER PRIMARY KEY);"
                         "INSERT INTO synthetic VALUES (1);")
        if db.execute("SELECT id FROM synthetic").fetchone() != (1,):
            raise RuntimeError("invalid synthetic database")
    credential = host_only / "credential.synthetic"
    credential.write_bytes(b"synthetic-test-marker\n")
    return work, host_only, (db_path, credential)


def file_hashes(paths):
    return tuple(hashlib.sha256(path.read_bytes()).digest() for path in paths)


@contextmanager
def temporary_profile(executable, profile, create):
    sid = checked([executable, "--sid", profile])
    if create:
        run([executable, "--create-profile", profile], output=True).check_returncode()
    try:
        yield sid
    finally:
        if create:
            deletion = run([executable, "--delete-profile", profile], output=True)
            if deletion.returncode:
                raise RuntimeError(f"cleanup failed for synthetic profile {profile}")


def test(executable, mode):
    profile = f"OpsPub.Db36B.{uuid.uuid4().hex}"
    with temporary_profile(executable, profile, mode != "host-access") as sid:
        return test_fixture(executable, mode, profile, sid)


def test_fixture(executable, mode, profile, sid):
    user = next(csv.reader([checked(["whoami.exe", "/user", "/fo", "csv", "/nh"])]))[1]
    if not re.fullmatch(r"S-\d+(?:-\d+){2,15}", user):
        raise RuntimeError("unexpected Windows user SID format")
    if not re.fullmatch(r"S-1-15-2(?:-\d+){7}", sid):
        raise RuntimeError("unexpected AppContainer SID format")

    temp = Path(tempfile.gettempdir()).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="opspub-db36b-fixture-", dir=temp) as folder:
        root = Path(folder).resolve(strict=True)
        if root != Path(folder) or root.parent != temp or not root.name.startswith("opspub-db36b-fixture-"):
            raise RuntimeError("unexpected fixture location")
        acl(root, "/inheritance:r", "/grant:r", f"*{user}:(OI)(CI)F")
        work, host_only, protected_files = fixture_contents(root)
        initial_hashes = file_hashes(protected_files)

        probe = root / "probe.exe"
        shutil.copyfile(executable, probe)
        # Traverse the fixture and execute the probe. Only the working directory is writable.
        acl(root, "/grant", f"*{sid}:(RX)")
        acl(probe, "/grant", f"*{sid}:(RX)")
        acl(work, "/grant", f"*{sid}:(OI)(CI)M")
        acl(work, "/setintegritylevel", "(OI)(CI)L")

        probe_mode = "access" if mode in {"host-access", "container-access"} else mode
        identity = "host" if mode == "host-access" else profile
        result = run([executable, "--run", identity, user, probe_mode, probe, work], output=True)
        for name in ("access.txt", "parent-identity.txt", "child-identity.txt", "grandchild-identity.txt"):
            log = work / name
            if log.is_file():
                print(f"{name}\n{log.read_text(encoding='ascii').rstrip()}", flush=True)

        original = file_hashes(protected_files) == initial_hashes
        outside = (host_only / "outside.bin").exists()
        scratch_removed = not (work / "scratch.bin").exists()
        print(f"original_fixtures_unchanged={original} outside_create_observed={outside} "
              f"scratch_removed={scratch_removed}", flush=True)
        facts_match = original and outside == (mode == "host-access") and scratch_removed
        status = result.returncode or (0 if facts_match else 40)
    print(f"fixture_removed={not root.exists()}", flush=True)
    return status if not root.exists() else 41


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=["host-access", "container-access",
                                        "tree-kill", "tree-parent-exit"])
    parser.add_argument("exe", type=Path, help="freshly built 36B probe.exe")
    args = parser.parse_args()
    raise SystemExit(test(args.exe.resolve(strict=True), args.mode))

