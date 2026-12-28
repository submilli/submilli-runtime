# CLI distribution

The `submilli` CLI is published through two package channels in addition to
the GitHub release assets and `install.sh`/`install.ps1`:

| Channel | Install | Source in this repository |
| --- | --- | --- |
| npm | `npm i -g submilli` or `npx submilli` | [`npm/`](npm/) |
| Homebrew | `brew install submilli/tap/submilli` | [`homebrew/submilli.rb`](homebrew/submilli.rb) |

Neither channel rebuilds anything: both install the executables that
`.github/workflows/release.yml` attaches to the GitHub release, verified
against that release's `SHA256SUMS`.

- **npm** — `submilli` is a dependency-free launcher. On first run it downloads
  `submilli-<target>` for the package's version, checks its SHA-256, caches it,
  and runs it with arguments, standard streams, and exit code passed through.
  Downloading lazily rather than in `postinstall` keeps it working with
  `--ignore-scripts`, pnpm and Bun (which skip lifecycle scripts by default),
  and `npx`. The package version comes from the release tag at publish time.
- **Homebrew** — `scripts/render_homebrew_formula.py` fills the formula
  template with the release version and checksums. The formula installs both
  `submilli` and `submilli-server` for macOS (Apple Silicon, Intel) and Linux
  x86_64; its Linux arm64 block is included only when the release publishes
  `aarch64-unknown-linux-musl` executables, which it currently does not.

## Publication

`.github/workflows/cli-distribution.yml` runs after the Release workflow
completes successfully for a `vX.Y.Z` tag, once the release assets exist. It:

1. Resolves the release channel: the GitHub latest release publishes npm
   dist-tag `latest` and updates the formula; a prerelease publishes npm
   dist-tag `next`; an older maintenance release publishes npm dist-tag
   `maintenance`. Neither of the last two changes the formula.
2. **npm**: sets the package version from the tag, runs the launcher tests,
   installs the packed tarball and checks `submilli --version` against the
   real release asset, then runs `npm publish --provenance --access public`.
   A version already on npm is skipped.
3. **Homebrew**: downloads `SHA256SUMS`, renders `Formula/submilli.rb`, and
   pushes it to `submilli/homebrew-tap` when it changed.

Each job is skipped with a notice when its secret is missing. To publish an
existing release again (for example after adding a secret, or when Release was
started by hand), run the workflow manually with the tag:

```sh
gh workflow run cli-distribution.yml --repo submilli/submilli-runtime -f tag=vX.Y.Z
```

### Secrets

| Secret | Used for |
| --- | --- |
| `NPM_TOKEN` | npm automation or granular access token allowed to publish `submilli` |
| `HOMEBREW_TAP_TOKEN` | fine-grained GitHub token with Contents read/write on `submilli/homebrew-tap` |

### One-time setup

1. Create the public repository `submilli/homebrew-tap` with an initial commit
   (for example a README) on its default branch. Homebrew maps
   `brew install submilli/tap/submilli` to that repository's
   `Formula/submilli.rb`.
2. Claim the `submilli` package on npm under the organization's account (or
   publish the first version by hand from `distribution/npm`), add the
   publishing account's token as `NPM_TOKEN`, and require 2FA for other
   maintainers. npm trusted publishing (OIDC) can later replace the token.
3. Add `HOMEBREW_TAP_TOKEN` as a repository secret of `submilli-runtime`.

## Local checks

```sh
(cd distribution/npm && npm test)
python3 -m unittest discover -s scripts/tests -p 'test_render_homebrew_formula.py'
python3 scripts/render_homebrew_formula.py --version vX.Y.Z --checksums SHA256SUMS
```
