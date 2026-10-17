"""Unit tests for check_migration_rebuilds.problems (universe-facts first run,
2026-10-17)."""
import os
import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from check_migration_rebuilds import problems  # noqa: E402


def crate(root, rel, src, build=None):
    d = root / rel
    (d / "src").mkdir(parents=True)
    (d / "Cargo.toml").write_text("[package]\n")
    (d / "src" / "db.rs").write_text(src)
    if build is not None:
        (d / "build.rs").write_text(build)


def rerun(path):
    return 'fn main() { println!("cargo:rerun-if-changed=%s"); }\n' % path


MIGRATE = 'sqlx::migrate!("./migrations").run(pool).await\n'
SHARED = 'sqlx::migrate!("../../services/a/migrations")\n'


class Problems(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def test_a_crate_whose_build_script_tracks_its_migrations_passes(self):
        crate(self.root, "services/a", MIGRATE, rerun("migrations"))
        crate(self.root, "tools/b", SHARED, rerun("../../services/a/migrations"))
        self.assertEqual(problems(self.root), [])

    def test_a_crate_without_a_build_script_fails(self):
        crate(self.root, "services/a", MIGRATE)
        found = problems(self.root)
        self.assertEqual(len(found), 1)
        self.assertIn("has no build.rs", found[0])

    def test_a_build_script_tracking_another_directory_fails(self):
        crate(self.root, "tools/b", SHARED, rerun("migrations"))
        found = problems(self.root)
        self.assertEqual(len(found), 1)
        self.assertIn("does not print", found[0])

    def test_a_crate_with_no_migrations_needs_no_build_script(self):
        crate(self.root, "services/c", "fn main() {}\n")
        self.assertEqual(problems(self.root), [])

    def test_a_mention_in_a_doc_comment_is_not_a_call(self):
        crate(self.root, "services/c", "//! the service's own `sqlx::migrate!` set\n")
        self.assertEqual(problems(self.root), [])

    def test_the_build_output_is_not_searched(self):
        crate(self.root, "services/a", MIGRATE, rerun("migrations"))
        junk = self.root / "target" / "debug" / "x.rs"
        junk.parent.mkdir(parents=True)
        junk.write_text(SHARED)
        self.assertEqual(problems(self.root), [])


if __name__ == "__main__":
    unittest.main()
