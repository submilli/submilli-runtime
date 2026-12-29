"""Render the Homebrew formula template against synthetic release checksums."""

import importlib.util
import io
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch


SCRIPT = Path(__file__).resolve().parents[1] / "render_homebrew_formula.py"
SPEC = importlib.util.spec_from_file_location("render_homebrew_formula", SCRIPT)
renderer = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(renderer)

TEMPLATE = renderer.TEMPLATE.read_text(encoding="utf-8")
REQUIRED = [
    f"{binary}-{target}"
    for binary in ("submilli", "submilli-server")
    for target in ("aarch64-apple-darwin", "x86_64-apple-darwin", "x86_64-unknown-linux-musl")
]
LINUX_ARM = ["submilli-aarch64-unknown-linux-musl", "submilli-server-aarch64-unknown-linux-musl"]


def sums(assets):
    lines = [f"{index:064x}  {asset}" for index, asset in enumerate(assets, 1)]
    return "\n".join(lines + ["f" * 64 + "  install.sh", ""])


class RenderTests(unittest.TestCase):
    def test_renders_every_platform_url_and_checksum(self):
        checksums = renderer.parse_checksums(sums(REQUIRED + LINUX_ARM))
        formula = renderer.render(TEMPLATE, "1.2.3", checksums)
        self.assertIn('version "1.2.3"', formula)
        for asset in REQUIRED + LINUX_ARM:
            self.assertIn(f"/releases/download/v1.2.3/{asset}\"", formula)
            self.assertIn(f'sha256 "{checksums[asset]}"', formula)
        self.assertNotRegex(formula, r"@[A-Z]")
        self.assertNotIn("@BEGIN", formula)
        self.assertNotIn("@END", formula)

    def test_drops_linux_arm_when_the_release_does_not_publish_it(self):
        formula = renderer.render(TEMPLATE, "1.2.3", renderer.parse_checksums(sums(REQUIRED)))
        self.assertNotIn("aarch64-unknown-linux-musl", formula)
        self.assertEqual(formula.count("on_arm do"), 1)
        self.assertIn("x86_64-unknown-linux-musl", formula)

    def test_missing_required_checksum_is_an_error(self):
        checksums = renderer.parse_checksums(sums(REQUIRED[1:]))
        with self.assertRaisesRegex(ValueError, "no checksum for required asset submilli-aarch64-apple-darwin"):
            renderer.render(TEMPLATE, "1.2.3", checksums)

    def test_rejects_malformed_and_duplicate_checksum_lines(self):
        with self.assertRaisesRegex(ValueError, "line 1"):
            renderer.parse_checksums("abc  submilli\n")
        with self.assertRaisesRegex(ValueError, "more than once"):
            renderer.parse_checksums(f"{'a' * 64}  x\n{'b' * 64} *x\n")

    def test_rejects_invalid_versions(self):
        with self.assertRaisesRegex(ValueError, "Invalid version"):
            renderer.render(TEMPLATE, "1.2", {})

    def test_cli_strips_the_tag_prefix_and_reports_missing_checksums(self):
        with tempfile.TemporaryDirectory() as directory:
            checksum_file = Path(directory) / "SHA256SUMS"
            output = Path(directory) / "Formula" / "submilli.rb"
            checksum_file.write_text(sums(REQUIRED), encoding="utf-8")
            argv = ["--version", "v0.6.7", "--checksums", str(checksum_file), "--output", str(output)]
            self.assertEqual(renderer.main(argv), 0)
            self.assertIn('version "0.6.7"', output.read_text(encoding="utf-8"))

            checksum_file.write_text(sums(REQUIRED[:-1]), encoding="utf-8")
            with patch("sys.stderr", new_callable=io.StringIO) as stderr:
                self.assertEqual(renderer.main(argv), 1)
            self.assertIn("submilli-server-x86_64-unknown-linux-musl", stderr.getvalue())

    def test_cli_reports_a_missing_checksums_file(self):
        with tempfile.TemporaryDirectory() as directory:
            argv = ["--version", "0.6.7", "--checksums", str(Path(directory) / "missing")]
            with patch("sys.stderr", new_callable=io.StringIO) as stderr:
                self.assertEqual(renderer.main(argv), 1)
            self.assertIn("error:", stderr.getvalue())

    def test_installs_executables_with_the_execute_bit(self):
        self.assertEqual(TEMPLATE.count("chmod 0755"), 2)


if __name__ == "__main__":
    unittest.main()
