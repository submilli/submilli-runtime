"""Verify that crates.io serves the workspace's exact submilli-front-end crate."""

import argparse
import gzip
import hashlib
import http.client
import io
import json
from pathlib import Path
import re
import sys
import tarfile
import urllib.error
import urllib.parse
import urllib.request
import zlib

try:
    import tomllib
except ModuleNotFoundError:
    tomllib = None


ROOT = Path(__file__).resolve().parents[1]
CRATE_NAME = "submilli-front-end"
USER_AGENT = "submilli-runtime-ci (https://github.com/submilli/submilli-runtime)"
CRATES_IO_API = "https://crates.io/api/v1/crates"
CRATES_IO_STATIC = "https://static.crates.io/crates"
GENERATED_ARCHIVE_FILES = frozenset({".cargo_vcs_info.json", "Cargo.lock", "Cargo.toml"})

SEMVER_RE = re.compile(
    r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)"
    r"(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?"
    r"(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$"
)
COMPARATOR_RE = re.compile(
    r"^(>=|<=|>|<|=|\^|~)?\s*"
    r"(\*|[xX]|0|[1-9][0-9]*)"
    r"(?:\.(\*|[xX]|0|[1-9][0-9]*))?"
    r"(?:\.(\*|[xX]|0|[1-9][0-9]*))?"
    r"(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?"
    r"(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$"
)


def main(arguments=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--source-root",
        type=Path,
        default=ROOT,
        help="Read workspace and crate manifests from this checkout",
    )
    args = parser.parse_args(arguments)
    version, req = load_contract_version_and_req(args.source_root)
    if not semver_req_matches(version, req):
        raise ValueError(
            f"{CRATE_NAME} {version} in crates/{CRATE_NAME}/Cargo.toml does not satisfy "
            f"Cargo.toml [workspace.dependencies].{CRATE_NAME} = {req!r}"
        )
    ensure_published_on_crates_io(version, args.source_root / "crates" / CRATE_NAME)
    print(f"{CRATE_NAME} {version} on crates.io matches the workspace")


def load_contract_version_and_req(source_root):
    """Return `(crate_version, workspace_req)` from root and front-end manifests."""
    root_text = (source_root / "Cargo.toml").read_text(encoding="utf-8")
    front_end_text = (source_root / "crates" / CRATE_NAME / "Cargo.toml").read_text(
        encoding="utf-8"
    )
    if tomllib is not None:
        return extract_with_tomllib(root_text, front_end_text)
    return extract_fallback(root_text, front_end_text)


def extract_with_tomllib(root_text, front_end_text):
    root = tomllib.loads(root_text)
    front_end = tomllib.loads(front_end_text)
    pkg = front_end.get("package", {})
    if pkg.get("name") != CRATE_NAME:
        raise ValueError(f"crates/{CRATE_NAME}/Cargo.toml must declare package {CRATE_NAME}")

    workspace = root.get("workspace", {})
    raw_version = pkg.get("version")
    if isinstance(raw_version, dict) and raw_version.get("workspace") is True:
        raw_version = workspace.get("package", {}).get("version")
    if not isinstance(raw_version, str) or not SEMVER_RE.fullmatch(raw_version):
        raise ValueError(f"Invalid or missing {CRATE_NAME} version: {raw_version!r}")

    ws_deps = workspace.get("dependencies", {})
    dep = ws_deps.get(CRATE_NAME)
    if isinstance(dep, str):
        req = dep
    elif isinstance(dep, dict) and isinstance(dep.get("version"), str):
        req = dep["version"]
    else:
        raise ValueError(
            f"Cargo.toml [workspace.dependencies].{CRATE_NAME} must declare a version requirement"
        )
    return raw_version, req


def extract_fallback(root_text, front_end_text):
    """Python 3.9/3.10 fallback reading only the three manifest tables we check."""
    pkg = section_body(front_end_text, "package")
    name = string_field(pkg, "name")
    if name != CRATE_NAME:
        raise ValueError(f"crates/{CRATE_NAME}/Cargo.toml must declare package {CRATE_NAME}")

    version = string_field(pkg, "version")
    if version is None:
        if re.search(
            r"^\s*version(?:\.workspace\s*=\s*true|\s*=\s*\{[^}]*\bworkspace\s*=\s*true\b)",
            pkg,
            re.MULTILINE,
        ):
            version = string_field(section_body(root_text, "workspace.package"), "version")
    if not version or not SEMVER_RE.fullmatch(version):
        raise ValueError(f"Invalid or missing {CRATE_NAME} version: {version!r}")

    ws_deps = section_body(root_text, "workspace.dependencies")
    req = extract_dep_version(ws_deps, CRATE_NAME)
    if not req:
        raise ValueError(
            f"Cargo.toml [workspace.dependencies].{CRATE_NAME} must declare a version requirement"
        )
    return version, req


def section_body(text, header):
    pattern = rf"^\[{re.escape(header)}\]\s*(?:#[^\n]*)?$\n(.*?)(?=^\[|\Z)"
    match = re.search(pattern, text, re.MULTILINE | re.DOTALL)
    return match.group(1) if match else ""


def string_field(body, key):
    match = re.search(rf'^\s*{re.escape(key)}\s*=\s*"([^"\n]+)"', body, re.MULTILINE)
    return match.group(1) if match else None


def extract_dep_version(body, key):
    direct = string_field(body, key)
    if direct is not None:
        return direct
    inline = re.search(
        rf"^\s*{re.escape(key)}\s*=\s*\{{([^}}\n]*)\}}", body, re.MULTILINE
    )
    if inline is None:
        return None
    ver = re.search(r'\bversion\s*=\s*"([^"\n]+)"', inline.group(1))
    return ver.group(1) if ver else None


def ensure_published_on_crates_io(version, crate_dir):
    encoded = urllib.parse.quote(version, safe="")
    info_url = f"{CRATES_IO_API}/{CRATE_NAME}/{encoded}"
    body = fetch_json(info_url, version)
    if not isinstance(body, dict) or not isinstance(body.get("version"), dict):
        raise ValueError("crates.io returned an unexpected response shape")
    info = body["version"]
    if info.get("num") != version:
        raise ValueError(
            f"crates.io returned version {info.get('num')!r} when checking {version!r}"
        )
    yanked = info.get("yanked")
    if not isinstance(yanked, bool):
        raise ValueError("crates.io response did not include a boolean yanked field")
    if yanked:
        raise RuntimeError(
            f"{CRATE_NAME} {version} is yanked on crates.io; "
            "publish a replacement with front-end-release first"
        )

    archive_url = f"{CRATES_IO_STATIC}/{CRATE_NAME}/{CRATE_NAME}-{encoded}.crate"
    archive_bytes = fetch_bytes(
        archive_url,
        version,
        not_found_message=(
            f"{CRATE_NAME} {version} archive is not yet served by static.crates.io; "
            "retry once crates.io propagation completes"
        ),
    )
    published_files = read_archive_hashes(archive_bytes, version)
    local_files = read_local_hashes(crate_dir)
    if published_files != local_files:
        diff = describe_file_diff(published_files, local_files)
        raise RuntimeError(
            f"local crates/{CRATE_NAME} differs from published {CRATE_NAME} {version} "
            f"on crates.io ({diff}); run front-end-release first"
        )


def fetch_json(url, version):
    raw = fetch_bytes(
        url,
        version,
        accept="application/json",
        not_found_message=(
            f"{CRATE_NAME} {version} is not published on crates.io; "
            "release it with front-end-release first"
        ),
    )
    try:
        return json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise ValueError(f"crates.io returned invalid JSON for {CRATE_NAME} {version}") from error


def fetch_bytes(url, version, *, accept=None, not_found_message):
    headers = {"User-Agent": USER_AGENT}
    if accept is not None:
        headers["Accept"] = accept
    request = urllib.request.Request(url, headers=headers)
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return response.read()
    except urllib.error.HTTPError as error:
        if error.code == 404:
            raise RuntimeError(not_found_message) from error
        raise RuntimeError(
            f"crates.io request failed for {CRATE_NAME} {version} (HTTP {error.code})"
        ) from error


def read_archive_hashes(archive_bytes, version):
    prefix = f"{CRATE_NAME}-{version}/"
    hashes = {}
    try:
        with tarfile.open(fileobj=io.BytesIO(archive_bytes), mode="r:gz") as archive:
            for entry in archive:
                if entry.isdir():
                    continue
                if not entry.isfile() or not entry.name.startswith(prefix):
                    raise ValueError(f"Unexpected crate archive entry: {entry.name}")
                rel = entry.name[len(prefix) :]
                if rel in GENERATED_ARCHIVE_FILES:
                    continue
                if rel == "Cargo.toml.orig":
                    rel = "Cargo.toml"
                if rel in hashes:
                    raise ValueError(f"Duplicate crate archive entry: {rel}")
                with archive.extractfile(entry) as file:
                    hashes[rel] = hashlib.sha256(file.read()).hexdigest()
    except (tarfile.TarError, gzip.BadGzipFile, EOFError, zlib.error) as error:
        raise ValueError(
            f"crates.io returned a corrupt archive for {CRATE_NAME} {version}"
        ) from error
    return hashes


def read_local_hashes(crate_dir):
    hashes = {}
    for path in sorted(crate_dir.rglob("*")):
        if not path.is_file():
            continue
        rel = path.relative_to(crate_dir)
        # Skip dotfiles (Cargo omits them unless explicitly included) and
        # `snapshots` (matches `exclude = ["**/snapshots/**"]` in Cargo.toml).
        if any(part.startswith(".") or part == "snapshots" for part in rel.parts):
            continue
        hashes[rel.as_posix()] = hashlib.sha256(path.read_bytes()).hexdigest()
    return hashes


def describe_file_diff(published_files, local_files):
    added = sorted(local_files.keys() - published_files.keys())
    removed = sorted(published_files.keys() - local_files.keys())
    changed = sorted(
        key
        for key in (local_files.keys() & published_files.keys())
        if local_files[key] != published_files[key]
    )
    parts = []
    if changed:
        parts.append("changed: " + ", ".join(changed[:5]))
    if added:
        parts.append("added: " + ", ".join(added[:5]))
    if removed:
        parts.append("removed: " + ", ".join(removed[:5]))
    return "; ".join(parts)


def parse_semver(text):
    match = SEMVER_RE.fullmatch(text.strip())
    if match is None:
        raise ValueError(f"Invalid semantic version: {text!r}")
    major, minor, patch = int(match.group(1)), int(match.group(2)), int(match.group(3))
    pre = tuple(match.group(4).split(".")) if match.group(4) else ()
    return (major, minor, patch, pre)


def compare_pre(l_pre, r_pre):
    if l_pre == r_pre:
        return 0
    if not l_pre:
        return 1
    if not r_pre:
        return -1
    for l_id, r_id in zip(l_pre, r_pre):
        if l_id == r_id:
            continue
        l_num, r_num = l_id.isdigit(), r_id.isdigit()
        if l_num and r_num:
            return -1 if int(l_id) < int(r_id) else 1
        if l_num != r_num:
            return -1 if l_num else 1
        return -1 if l_id < r_id else 1
    return -1 if len(l_pre) < len(r_pre) else 1


def semver_req_matches(version_text, req_text):
    version = parse_semver(version_text)
    parts = [part.strip() for part in req_text.split(",")]
    if not parts or any(not part for part in parts):
        raise ValueError(f"Invalid Cargo version requirement: {req_text!r}")
    comparators = [parse_comparator(part) for part in parts]
    if version[3]:
        if not any(
            comp["pre"] and (comp["major"], comp["minor"], comp["patch"]) == version[:3]
            for comp in comparators
        ):
            return False
    return all(comparator_matches(version, comp) for comp in comparators)


def parse_comparator(text):
    match = COMPARATOR_RE.fullmatch(text)
    if match is None:
        raise ValueError(f"Invalid Cargo version comparator: {text!r}")
    explicit_op = match.group(1)
    op = explicit_op or "^"
    raw_parts = [match.group(2), match.group(3), match.group(4)]
    pre = tuple(match.group(5).split(".")) if match.group(5) else ()
    wildcards = {"*", "x", "X"}

    if raw_parts[0] in wildcards:
        if explicit_op not in (None, "=") or raw_parts[1] or raw_parts[2] or pre:
            raise ValueError(f"Invalid wildcard comparator: {text!r}")
        return {"op": "*", "major": None, "minor": None, "patch": None, "pre": ()}

    major = int(raw_parts[0])
    minor, patch, is_wildcard = parse_minor_patch(raw_parts[1], raw_parts[2], pre, text, wildcards)
    if pre and (minor is None or patch is None):
        raise ValueError(f"Prerelease requires major.minor.patch: {text!r}")
    if is_wildcard:
        if explicit_op not in (None, "="):
            raise ValueError(f"Wildcard cannot combine with operator {op!r}: {text!r}")
        op = "="
    return {"op": op, "major": major, "minor": minor, "patch": patch, "pre": pre}


def parse_minor_patch(raw_minor, raw_patch, pre, text, wildcards):
    if raw_minor is None:
        return None, None, False
    if raw_minor in wildcards:
        if raw_patch is not None or pre:
            raise ValueError(f"Invalid wildcard comparator: {text!r}")
        return None, None, True
    minor = int(raw_minor)
    if raw_patch is None:
        return minor, None, False
    if raw_patch in wildcards:
        if pre:
            raise ValueError(f"Invalid wildcard comparator: {text!r}")
        return minor, None, True
    return minor, int(raw_patch), False


# Mirrors Cargo's `semver` crate (`src/eval.rs`).
def comparator_matches(version, comp):
    op = comp["op"]
    if op == "*":
        return True
    if op == "=":
        return matches_exact(version, comp)
    if op == ">":
        return matches_greater(version, comp)
    if op == ">=":
        return matches_exact(version, comp) or matches_greater(version, comp)
    if op == "<":
        return matches_less(version, comp)
    if op == "<=":
        return matches_exact(version, comp) or matches_less(version, comp)
    if op == "~":
        return matches_tilde(version, comp)
    if op == "^":
        return matches_caret(version, comp)
    raise ValueError(f"Unsupported comparator operator: {op!r}")


def matches_exact(ver, cmp):
    if ver[0] != cmp["major"]:
        return False
    if cmp["minor"] is not None and ver[1] != cmp["minor"]:
        return False
    if cmp["patch"] is not None and ver[2] != cmp["patch"]:
        return False
    return ver[3] == cmp["pre"]


def matches_greater(ver, cmp):
    if ver[0] != cmp["major"]:
        return ver[0] > cmp["major"]
    if cmp["minor"] is None:
        return False
    if ver[1] != cmp["minor"]:
        return ver[1] > cmp["minor"]
    if cmp["patch"] is None:
        return False
    if ver[2] != cmp["patch"]:
        return ver[2] > cmp["patch"]
    return compare_pre(ver[3], cmp["pre"]) > 0


def matches_less(ver, cmp):
    if ver[0] != cmp["major"]:
        return ver[0] < cmp["major"]
    if cmp["minor"] is None:
        return False
    if ver[1] != cmp["minor"]:
        return ver[1] < cmp["minor"]
    if cmp["patch"] is None:
        return False
    if ver[2] != cmp["patch"]:
        return ver[2] < cmp["patch"]
    return compare_pre(ver[3], cmp["pre"]) < 0


def matches_tilde(ver, cmp):
    if ver[0] != cmp["major"]:
        return False
    if cmp["minor"] is not None and ver[1] != cmp["minor"]:
        return False
    if cmp["patch"] is not None and ver[2] != cmp["patch"]:
        return ver[2] > cmp["patch"]
    return compare_pre(ver[3], cmp["pre"]) >= 0


def matches_caret(ver, cmp):
    if ver[0] != cmp["major"]:
        return False
    if cmp["minor"] is None:
        return True
    if cmp["patch"] is None:
        return ver[1] >= cmp["minor"] if cmp["major"] > 0 else ver[1] == cmp["minor"]
    if cmp["major"] > 0:
        if ver[1] != cmp["minor"]:
            return ver[1] > cmp["minor"]
        if ver[2] != cmp["patch"]:
            return ver[2] > cmp["patch"]
    elif cmp["minor"] > 0:
        if ver[1] != cmp["minor"]:
            return False
        if ver[2] != cmp["patch"]:
            return ver[2] > cmp["patch"]
    elif ver[1] != cmp["minor"] or ver[2] != cmp["patch"]:
        return False
    return compare_pre(ver[3], cmp["pre"]) >= 0


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, RuntimeError, http.client.HTTPException) as error:
        print(f"Front-end crates.io check failed: {error}", file=sys.stderr)
        sys.exit(1)
