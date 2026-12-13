#!/usr/bin/env python3
"""Lists the workspace crates a change touches, and every workspace crate that depends on them.

    git diff --name-only <base> <head> | affected.py <cargo metadata JSON>

Prints `cargo` package arguments on one line: `-p a -p b`, `--workspace` when the change can affect
every crate, or nothing when it touches no crate. Used by .github/workflows/meer-ci.yml.
"""

import json
import sys
from pathlib import PurePosixPath

# A change here can affect every crate: toolchain, lint and build settings, the lock file, this CI.
GLOBAL_FILES = {"Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "rustfmt.toml", "clippy.toml",
                ".github/workflows/meer-ci.yml"}
GLOBAL_DIRS = (".cargo/", ".config/", "ci/meer/")
# Files outside every crate that no crate reads.
UNRELATED_DIRS = ("docs/", "releasenotes/", ".github/", ".gitlab/")
UNRELATED_SUFFIXES = {".md"}


def affected(files, metadata):
    """Returns the sorted names of the affected crates, or None for the whole workspace."""
    root = metadata["workspace_root"].rstrip("/") + "/"
    members = set(metadata["workspace_members"])
    packages = [p for p in metadata["packages"] if p["id"] in members]
    dirs = {p["manifest_path"].removeprefix(root).removesuffix("Cargo.toml"): p["name"] for p in packages}

    touched = set()
    for file in files:
        if file in GLOBAL_FILES or file.startswith(GLOBAL_DIRS):
            return None
        owner = max((d for d in dirs if file.startswith(d)), key=len, default=None)
        if owner is not None:
            touched.add(dirs[owner])
        elif not (file.startswith(UNRELATED_DIRS) or PurePosixPath(file).suffix in UNRELATED_SUFFIXES):
            # Some crates read files beside them (schemas, test data), so be safe.
            return None

    # Path dependencies of every kind: a dev-dependency changes the tests, a build-dependency the code.
    dependents = {}
    for package in packages:
        for dependency in package["dependencies"]:
            if dependency.get("path"):
                dependents.setdefault(dependency["name"], set()).add(package["name"])
    queue = list(touched)
    while queue:
        for name in dependents.get(queue.pop(), ()):
            if name not in touched:
                touched.add(name)
                queue.append(name)
    return sorted(touched)


def main():
    with open(sys.argv[1], encoding="utf-8") as f:
        metadata = json.load(f)
    crates = affected([line for line in sys.stdin.read().splitlines() if line], metadata)
    print("--workspace" if crates is None else " ".join(f"-p {name}" for name in crates))


if __name__ == "__main__":
    main()
