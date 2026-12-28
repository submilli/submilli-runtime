"""Render the Homebrew formula template for a runtime release from its SHA256SUMS."""

import argparse
from pathlib import Path
import re
import sys


ROOT = Path(__file__).resolve().parents[1]
TEMPLATE = ROOT / "distribution" / "homebrew" / "submilli.rb"
VERSION_PATTERN = re.compile(r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z.-]+)?$")
CHECKSUM_LINE = re.compile(r"^([0-9a-fA-F]{64}) [ *](.+)$")
PLACEHOLDER = re.compile(r"@SHA256:([^@\s]+)@")
LEFTOVER = re.compile(r"@[A-Z][A-Z0-9_ :.-]*@")
BEGIN_OPTIONAL = "@BEGIN OPTIONAL@"
END_OPTIONAL = "@END OPTIONAL@"


def parse_checksums(text):
    """Map asset names to lowercase SHA-256 digests from sha256sum output."""
    checksums = {}
    for number, line in enumerate(text.splitlines(), 1):
        line = line.rstrip()
        if not line:
            continue
        match = CHECKSUM_LINE.match(line)
        if not match:
            raise ValueError(f"SHA256SUMS line {number} is not '<sha256>  <asset>'")
        digest, name = match.group(1).lower(), match.group(2)
        if name in checksums:
            raise ValueError(f"SHA256SUMS lists {name} more than once")
        checksums[name] = digest
    return checksums


def substitute(line, checksums):
    def digest(match):
        asset = match.group(1)
        if asset not in checksums:
            raise KeyError(asset)
        return checksums[asset]

    return PLACEHOLDER.sub(digest, line)


def render(template, version, checksums):
    """Fill the template; optional blocks are dropped when any asset they name is missing."""
    if not VERSION_PATTERN.match(version):
        raise ValueError(f"Invalid version {version!r} (expected X.Y.Z without the leading v)")
    output = []
    optional = None
    for line in template.splitlines(keepends=True):
        if BEGIN_OPTIONAL in line:
            if optional is not None:
                raise ValueError("Nested optional blocks are not supported")
            optional = []
            continue
        if END_OPTIONAL in line:
            if optional is None:
                raise ValueError(f"{END_OPTIONAL} without {BEGIN_OPTIONAL}")
            try:
                output.extend([substitute(block_line, checksums) for block_line in optional])
            except KeyError:
                pass  # The release does not publish this block's assets.
            optional = None
            continue
        line = line.replace("@VERSION@", version)
        if optional is not None:
            optional.append(line)
            continue
        try:
            output.append(substitute(line, checksums))
        except KeyError as missing:
            raise ValueError(f"SHA256SUMS has no checksum for required asset {missing.args[0]}") from None
    if optional is not None:
        raise ValueError(f"{BEGIN_OPTIONAL} without {END_OPTIONAL}")
    rendered = "".join(output)
    leftover = LEFTOVER.search(rendered)
    if leftover:
        raise ValueError(f"Rendered formula still contains placeholder {leftover.group(0)}")
    return rendered


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True, help="Release version, with or without a leading v")
    parser.add_argument("--checksums", required=True, type=Path, help="Path to the release's SHA256SUMS")
    parser.add_argument("--template", type=Path, default=TEMPLATE)
    parser.add_argument("--output", type=Path, help="Write here instead of standard output")
    args = parser.parse_args(argv)

    version = args.version[1:] if args.version.startswith("v") else args.version
    try:
        rendered = render(
            args.template.read_text(encoding="utf-8"),
            version,
            parse_checksums(args.checksums.read_text(encoding="utf-8")),
        )
    except (OSError, ValueError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(rendered, encoding="utf-8")
    else:
        sys.stdout.write(rendered)
    return 0


if __name__ == "__main__":
    sys.exit(main())
