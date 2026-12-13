"""Tests for affected.py: python3 -m unittest discover -s ci/meer"""

import unittest

from affected import affected


def package(name, directory, *dependencies):
    return {
        "id": name,
        "name": name,
        "manifest_path": f"/w/{directory}/Cargo.toml",
        "dependencies": [{"name": d, "path": f"/w/{d}"} for d in dependencies] + [{"name": "serde", "path": None}],
    }


METADATA = {
    "workspace_root": "/w",
    "workspace_members": ["core", "core-macros", "components", "adp", "tool"],
    "packages": [
        package("core", "lib/core"),
        package("core-macros", "lib/core/macros"),
        package("components", "lib/components", "core"),
        package("adp", "bin/adp", "components"),
        package("tool", "bin/tool"),
        {"id": "serde", "name": "serde", "manifest_path": "/registry/serde/Cargo.toml", "dependencies": []},
    ],
}


class Affected(unittest.TestCase):
    def check(self, files, expected):
        self.assertEqual(affected(files, METADATA), expected)

    def test_a_crate_and_its_transitive_dependents(self):
        self.check(["lib/core/src/lib.rs"], ["adp", "components", "core"])
        self.check(["lib/components/Cargo.toml"], ["adp", "components"])
        self.check(["bin/tool/src/main.rs"], ["tool"])

    def test_a_nested_crate_owns_its_files(self):
        self.check(["lib/core/macros/src/lib.rs"], ["core-macros"])

    def test_settings_affect_everything(self):
        for file in ("Cargo.lock", "rust-toolchain.toml", ".cargo/config.toml", "ci/meer/affected.py",
                     ".github/workflows/meer-ci.yml"):
            self.check([file], None)

    def test_docs_affect_nothing(self):
        self.check(["docs/index.md", "PATCHES.md", ".github/workflows/docs.yml"], [])

    def test_an_unknown_shared_file_affects_everything(self):
        self.check(["test/data/shared.yaml"], None)


if __name__ == "__main__":
    unittest.main()
