"""Tests for verifying submilli-front-end publication before a runtime release."""

from contextlib import redirect_stdout
import importlib.util
import io
import json
from pathlib import Path
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import urllib.error


SCRIPT = Path(__file__).resolve().parents[1] / "check_front_end_published.py"
REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(SCRIPT.parent))
SPEC = importlib.util.spec_from_file_location("check_front_end_published", SCRIPT)
checker = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(checker)


def fake_bytes_response(raw):
    class Response(io.BytesIO):
        def __enter__(self):
            return self

        def __exit__(self, *args):
            self.close()

    return Response(raw)


def fake_json_response(payload):
    return fake_bytes_response(json.dumps(payload).encode("utf-8"))


def make_crate_archive(version, files):
    """Build a `.crate` tar.gz matching Cargo's layout (with generated files)."""
    buf = io.BytesIO()
    prefix = f"submilli-front-end-{version}"
    with tarfile.open(fileobj=buf, mode="w:gz") as archive:
        entries = {
            ".cargo_vcs_info.json": b'{"git":{"sha1":"deadbeef"}}',
            "Cargo.lock": b"# generated\n",
            "Cargo.toml": b"[package]\n# rewritten by cargo\n",
        }
        for rel, content in files.items():
            target = "Cargo.toml.orig" if rel == "Cargo.toml" else rel
            entries[target] = content.encode("utf-8") if isinstance(content, str) else content
        for name, data in sorted(entries.items()):
            info = tarfile.TarInfo(name=f"{prefix}/{name}")
            info.size = len(data)
            archive.addfile(info, io.BytesIO(data))
    return buf.getvalue()


def write_workspace(
    root,
    *,
    front_end_version='version = "0.7.0"',
    ws_dep='submilli-front-end = { path = "crates/submilli-front-end", version = "0.7" }',
    src_files=None,
):
    (root / "Cargo.toml").write_text(
        "[workspace]\n"
        'members = ["crates/submilli-front-end"]\n\n'
        "[workspace.package]\n"
        'version = "0.6.5"\n'
        "publish = false\n\n"
        "[workspace.dependencies]\n"
        f"{ws_dep}\n",
        encoding="utf-8",
    )
    fe = root / "crates/submilli-front-end"
    (fe / "src").mkdir(parents=True)
    cargo_toml = (
        "[package]\n"
        'name = "submilli-front-end"\n'
        f"{front_end_version}\n"
        "publish = true\n"
    )
    (fe / "Cargo.toml").write_text(cargo_toml, encoding="utf-8")
    written = {"Cargo.toml": cargo_toml}
    for rel, content in (src_files or {"src/lib.rs": "pub fn contract() {}\n"}).items():
        path = fe / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")
        if "snapshots" not in Path(rel).parts:
            written[rel] = content
    return written


class SemverMatchingTests(unittest.TestCase):
    def test_caret_requirements(self):
        cases = [
            ("0.7.0", "0.7", True),
            ("0.7.4", "0.7", True),
            ("0.7.0", "^0.7", True),
            ("0.7.0", "0.7.0", True),
            ("0.7.2", "0.7.1", True),
            ("0.7.0", "0.7.1", False),
            ("0.8.0", "0.7", False),
            ("0.6.5", "0.7", False),
            ("0.0.3", "0.0.3", True),
            ("0.0.4", "0.0.3", False),
            ("0.0.9", "^0.0", True),
            ("0.1.0", "^0.0", False),
            ("0.9.0", "^0", True),
            ("1.0.0", "^0", False),
            ("1.5.0", "1.2.3", True),
            ("2.0.0", "1.2.3", False),
        ]
        for version, req, expected in cases:
            with self.subTest(version=version, req=req):
                self.assertEqual(checker.semver_req_matches(version, req), expected)

    def test_exact_tilde_compound_wildcard_and_prerelease(self):
        cases = [
            ("0.6.5", "=0.6.5", True),
            ("0.6.6", "=0.6.5", False),
            ("0.7.3", "~0.7.1", True),
            ("0.8.0", "~0.7.1", False),
            ("0.9.0", "~0", True),
            ("1.0.0", "~0", False),
            ("0.7.2", ">=0.7.0, <0.8.0", True),
            ("0.8.0", ">=0.7.0, <0.8.0", False),
            ("0.7.9", "0.7.*", True),
            ("0.8.0", "0.7.*", False),
            ("0.7.0", "*", True),
            ("0.7.0-rc.1", "0.7", False),
            ("0.7.0-rc.2", "^0.7.0-rc.1", True),
            ("0.7.0", "^0.7.0-rc.1", True),
            ("0.7.0-rc.1", "=0.7.0-rc.1", True),
            # Cargo `semver` (`src/eval.rs`) partial comparator behavior on prereleases:
            ("0.7.0-rc.1", ">=0.7.0-rc.1, <0.7", False),
            ("0.8.0-rc.2", ">=0.8.0-rc.1, <0.8", False),
            ("0.7.0-rc.1", ">=0.7, <=0.7.0-rc.2", False),
            ("1.0.0-rc.1", ">=1, <=1.0.0-rc.2", False),
            ("0.7.0-rc.1", ">=0.7.0-rc.1, <=0.7", False),
            ("0.7.0-rc.1", ">=0.7.0-rc.1, =0.7", False),
            ("0.7.0-rc.1", ">=0.7.0-rc.1, 0.7.*", False),
            ("0.7.0-rc.1", "^0.7, >=0.7.0-rc.1", True),
            ("1.2.0-rc.1", "^1.2, >=1.2.0-rc.1", True),
            ("0.7.1-rc.1", "~0.7, >=0.7.1-rc.1", False),
        ]
        for version, req, expected in cases:
            with self.subTest(version=version, req=req):
                self.assertEqual(checker.semver_req_matches(version, req), expected)

    def test_invalid_requirements_raise(self):
        for req in ("", "not-a-version", "0.7,", "^0.7.*"):
            with self.subTest(req=req), self.assertRaises(ValueError):
                checker.semver_req_matches("0.7.0", req)


class ManifestTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)

    def test_independent_version_and_caret_requirement(self):
        write_workspace(self.root)
        self.assertEqual(checker.load_contract_version_and_req(self.root), ("0.7.0", "0.7"))

    def test_historical_workspace_inherited_version_is_supported(self):
        write_workspace(
            self.root,
            front_end_version="version.workspace = true",
            ws_dep='submilli-front-end = { path = "crates/submilli-front-end", version = "=0.6.5" }',
        )
        self.assertEqual(checker.load_contract_version_and_req(self.root), ("0.6.5", "=0.6.5"))

    def test_mismatched_requirement_fails_before_network(self):
        write_workspace(
            self.root,
            front_end_version='version = "0.7.0"',
            ws_dep='submilli-front-end = { path = "crates/submilli-front-end", version = "0.8" }',
        )
        with patch.object(checker.urllib.request, "urlopen") as urlopen:
            with self.assertRaisesRegex(ValueError, "does not satisfy"):
                checker.main(["--source-root", str(self.root)])
            urlopen.assert_not_called()

    def test_path_only_workspace_dependency_is_rejected(self):
        write_workspace(
            self.root,
            ws_dep='submilli-front-end = { path = "crates/submilli-front-end" }',
        )
        with self.assertRaisesRegex(ValueError, "must declare a version requirement"):
            checker.load_contract_version_and_req(self.root)

    def test_real_repository_manifests_parse_cleanly(self):
        version, req = checker.load_contract_version_and_req(REPO_ROOT)
        self.assertTrue(checker.semver_req_matches(version, req))
        # Also exercise the Python 3.9/3.10 fallback path on real manifests.
        root_text = (REPO_ROOT / "Cargo.toml").read_text(encoding="utf-8")
        fe_text = (REPO_ROOT / "crates/submilli-front-end/Cargo.toml").read_text(encoding="utf-8")
        self.assertEqual(checker.extract_fallback(root_text, fe_text), (version, req))


class CratesIoLookupTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.files = write_workspace(
            self.root,
            src_files={
                "src/lib.rs": "pub fn contract() {}\n",
                "src/snapshots/ignored.snap": "excluded from package\n",
            },
        )
        (self.root / "crates/submilli-front-end/.DS_Store").write_bytes(b"finder metadata")

    def mock_crates_io(self, info_payload, archive_bytes=None):
        def opener(request, timeout=30):
            if request.full_url.endswith(".crate"):
                return fake_bytes_response(archive_bytes)
            return fake_json_response(info_payload)

        return opener

    def test_published_matching_version_passes_and_ignores_snapshots(self):
        info = {"version": {"crate": "submilli-front-end", "num": "0.7.0", "yanked": False}}
        archive = make_crate_archive("0.7.0", self.files)
        with patch.object(
            checker.urllib.request, "urlopen", side_effect=self.mock_crates_io(info, archive)
        ) as mock_open:
            with redirect_stdout(io.StringIO()) as out:
                checker.main(["--source-root", str(self.root)])
        urls = [call.args[0].full_url for call in mock_open.call_args_list]
        self.assertEqual(
            urls,
            [
                "https://crates.io/api/v1/crates/submilli-front-end/0.7.0",
                "https://static.crates.io/crates/submilli-front-end/submilli-front-end-0.7.0.crate",
            ],
        )
        self.assertIn("submilli-runtime-ci", mock_open.call_args_list[0].args[0].get_header("User-agent"))
        self.assertEqual(mock_open.call_args_list[0].args[0].get_header("Accept"), "application/json")
        self.assertIsNone(mock_open.call_args_list[1].args[0].get_header("Accept"))
        self.assertIn("submilli-front-end 0.7.0 on crates.io matches", out.getvalue())

    def test_unreleased_local_edit_without_version_bump_is_refused(self):
        info = {"version": {"crate": "submilli-front-end", "num": "0.7.0", "yanked": False}}
        older_files = dict(self.files, **{"src/lib.rs": "pub fn old_contract() {}\n"})
        archive = make_crate_archive("0.7.0", older_files)
        with patch.object(
            checker.urllib.request, "urlopen", side_effect=self.mock_crates_io(info, archive)
        ):
            with self.assertRaisesRegex(RuntimeError, r"differs.*changed: src/lib\.rs.*front-end-release"):
                checker.main(["--source-root", str(self.root)])

    def test_added_or_removed_local_file_is_refused(self):
        info = {"version": {"crate": "submilli-front-end", "num": "0.7.0", "yanked": False}}
        published_only = dict(self.files, **{"src/old.rs": "pub fn removed() {}\n"})
        archive = make_crate_archive("0.7.0", published_only)
        (self.root / "crates/submilli-front-end/src/new.rs").write_text("pub fn added() {}\n")
        with patch.object(
            checker.urllib.request, "urlopen", side_effect=self.mock_crates_io(info, archive)
        ):
            with self.assertRaisesRegex(RuntimeError, r"added: src/new\.rs; removed: src/old\.rs"):
                checker.main(["--source-root", str(self.root)])

    def test_unpublished_404_fails_with_front_end_release_guidance(self):
        err = urllib.error.HTTPError(
            "https://crates.io/api/v1/crates/submilli-front-end/0.7.0",
            404,
            "Not Found",
            {},
            None,
        )
        with patch.object(checker.urllib.request, "urlopen", side_effect=err):
            with self.assertRaisesRegex(RuntimeError, "not published on crates.io.*front-end-release"):
                checker.main(["--source-root", str(self.root)])

    def test_yanked_version_is_refused(self):
        info = {"version": {"crate": "submilli-front-end", "num": "0.7.0", "yanked": True}}
        with patch.object(checker.urllib.request, "urlopen", return_value=fake_json_response(info)):
            with self.assertRaisesRegex(RuntimeError, "yanked on crates.io"):
                checker.main(["--source-root", str(self.root)])

    def test_malformed_crates_io_responses_raise_value_error(self):
        bad_payloads = [
            b"not json",
            json.dumps([]).encode("utf-8"),
            json.dumps({"version": {"num": "0.6.5", "yanked": False}}).encode("utf-8"),
            json.dumps({"version": {"num": "0.7.0", "yanked": "no"}}).encode("utf-8"),
        ]
        for raw in bad_payloads:
            with self.subTest(raw=raw):
                with patch.object(
                    checker.urllib.request, "urlopen", return_value=fake_bytes_response(raw)
                ):
                    with self.assertRaises(ValueError):
                        checker.main(["--source-root", str(self.root)])

    def test_corrupt_crate_archive_raises_value_error(self):
        import gzip

        info = {"version": {"crate": "submilli-front-end", "num": "0.7.0", "yanked": False}}
        # Truncate tar's zero-block trailer before re-gzipping so tarfile reads
        # through to the gzip CRC32 trailer and triggers gzip.BadGzipFile.
        tar_bytes = gzip.decompress(make_crate_archive("0.7.0", self.files))
        while tar_bytes.endswith(b"\0" * 512):
            tar_bytes = tar_bytes[:-512]
        bad_crc = bytearray(gzip.compress(tar_bytes))
        bad_crc[-5] ^= 0xFF
        for payload in (b"<html>not a gzip archive</html>", bytes(bad_crc)):
            with self.subTest(size=len(payload)):
                with patch.object(
                    checker.urllib.request,
                    "urlopen",
                    side_effect=self.mock_crates_io(info, payload),
                ):
                    with self.assertRaisesRegex(ValueError, "corrupt archive"):
                        checker.main(["--source-root", str(self.root)])

    def test_archive_404_reports_propagation_error_distinct_from_unpublished(self):
        info = {"version": {"crate": "submilli-front-end", "num": "0.7.0", "yanked": False}}

        def opener(request, timeout=30):
            if request.full_url.endswith(".crate"):
                raise urllib.error.HTTPError(request.full_url, 404, "Not Found", {}, None)
            return fake_json_response(info)

        with patch.object(checker.urllib.request, "urlopen", side_effect=opener):
            with self.assertRaisesRegex(RuntimeError, r"static\.crates\.io.*propagation"):
                checker.main(["--source-root", str(self.root)])

    def test_http_and_transport_errors_are_not_treated_as_absent(self):
        for error in (
            urllib.error.HTTPError("https://crates.io/...", 429, "Too Many Requests", {}, None),
            urllib.error.HTTPError("https://crates.io/...", 503, "Unavailable", {}, None),
            urllib.error.URLError("connection reset"),
        ):
            with self.subTest(error=error):
                with patch.object(checker.urllib.request, "urlopen", side_effect=error):
                    with self.assertRaises((RuntimeError, urllib.error.URLError)):
                        checker.main(["--source-root", str(self.root)])


if __name__ == "__main__":
    unittest.main()
