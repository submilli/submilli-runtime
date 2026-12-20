---
name: front-end-release
description: Prepare and publish an independent `submilli-front-end` contract release to crates.io and GitHub Releases (`front-end-vX.Y.Z`), including verification, a direct push to main with its tag, and delivery checks. Use for contract-only releases; use `release` for runtime releases.
---

# Front-end release

Cut an independent `submilli-front-end` release directly on `main`, bypassing a
pull request. An explicit request to release `submilli-front-end` authorizes the
release commit (when version files change), annotated tag, direct push to `main`,
and tag-triggered publication; do not ask for the same permission again. Editing
this skill or preparing a candidate without publishing does not authorize
publication.

Read `AGENTS.md` and `.github/workflows/front-end-release.yml` first. The
workflow starts when a `front-end-v*` tag is pushed (or via `workflow_dispatch`
for an existing tag). It verifies the tag matches the crate version and sits on
`main`, runs the crate's formatting, safety-lint clippy, tests, and dry-run
packaging, publishes `submilli-front-end` to crates.io through the `crates-io`
environment (which waits for reviewer approval), and creates a GitHub release
that is **not** marked latest (`install.sh` resolves the CLI through
`releases/latest`). Treat the workflow as the authority if its behavior changes.
Do not invoke `open-pr` or `ship`: this skill owns the contract release sequence.

For a runtime release, use [release](../release/SKILL.md). Runtime releases no
longer version or publish `submilli-front-end`, and refuse any candidate whose
workspace requires a `submilli-front-end` version that crates.io does not yet
serve; cut a front-end release first whenever the contract changes. For a
chart-only release, use [chart-release](../chart-release/SKILL.md).

## 1. Establish the candidate and choose the version

- Inspect the working tree, index, branch, remotes, releases, and tags. Verify
  the canonical repository `submilli/submilli-runtime`, normally remote
  `upstream`.
- Fetch canonical `main` and tags. Start from its latest commit, preserving user
  changes; use a separate worktree if needed. Include pending work only when the
  user explicitly includes it. Do not sweep unrelated staged files or branch
  commits into the release.
- Find the previous `front-end-v*` tag on `main`. For the first independent
  release (`0.7.0`), use the last runtime tag that shipped `submilli-front-end`
  (`v0.6.5`). Inspect the entire change range under `crates/submilli-front-end`:

  ```sh
  git log --oneline <prev-tag>..HEAD -- crates/submilli-front-end
  ```

- Check crates.io for the latest published `submilli-front-end` version and
  check local and remote `front-end-v*` tags for collisions. An existing tag or
  published version is a resume case, never permission to overwrite it.
- Choose the version from the change range (or use the user-requested version,
  clarifying material ambiguity before editing):
  - While `0.x`: **any change to a public shape** (a struct field, enum variant,
    trait method, public type, or helper signature) bumps the **minor** version
    (`0.(Y+1).0`).
  - A fix that changes **no public shape** bumps the **patch** version
    (`0.Y.(Z+1)`).
  - Cargo uses `X.Y.Z`; tags use `front-end-vX.Y.Z`. State the selected version
    and reasoning before editing.

## 2. Prepare versions

- Update `crates/submilli-front-end/Cargo.toml` `version = "X.Y.Z"` (keep it
  independent; never inherit `version.workspace = true`).
- Update root `Cargo.toml` `[workspace.dependencies]` `submilli-front-end`:
  - Keep a **caret requirement**, never `=`, so external front ends (such as
    `ts-rust`) built against `0.Y.x` and the runtime resolve to one crate.
  - On a minor bump (`0.Y.0`), set `version = "0.Y"`.
  - On a patch bump (`0.Y.Z`), keep `version = "0.Y"` unless the workspace
    depends on the patch fix; if it does, set `version = "0.Y.Z"` (still a caret
    requirement `>=0.Y.Z, <0.(Y+1).0`).
- Do **not** bump `[workspace.package].version`, runtime crate pins
  (`interpreter`, `submilli-policy`, `submilli-build`, `submilli-blueprint`,
  `submilli-shared`), `charts/submilli/Chart.yaml`, or
  `ARTIFACT_SCHEMA_VERSION`.
- Refresh `Cargo.lock` (`cargo metadata --format-version 1 > /dev/null`) and
  inspect `git diff Cargo.lock` to verify only `submilli-front-end` changed;
  avoid unrelated dependency upgrades or blanket `cargo update`.
- If `main` already carries the exact target version and dependency requirement
  (for example, the initial `0.7.0` migration commit), skip creating an empty
  version commit and verify that commit directly as the release candidate.

## 3. Write release notes

Use the `<prev-tag>..HEAD` diff, commits, and merged PRs touching
`crates/submilli-front-end` as evidence. Write concise, user-facing release
notes for front-end implementers and embedders:

- List the contract changes, calling out `Contract:` issues and any public shape
  or behavioral changes in `TypedAst`, `PackageDeclaration`, `FrontEnd`, types,
  diagnostics, or shared helpers.
- Include a GitHub comparison link (`<prev-tag>...front-end-vX.Y.Z`) and
  relevant issue/PR links. Do not use a raw commit dump or claim unshipped
  changes.
- Write the notes to a UTF-8 Markdown file outside the checkout (for example
  `/tmp/front-end-vX.Y.Z-notes.md`) and retain it through publication. The
  annotated tag carries these notes verbatim, and `front-end-release.yml`
  publishes them to the GitHub release. Update the notes if the candidate
  changes.

## 4. Verify the candidate

Run these checks locally on the final candidate commit before tagging or
pushing:

```sh
cargo fmt --all --check
cargo clippy --locked -p submilli-front-end --lib -- -D warnings
cargo clippy --locked -p submilli-front-end --all-targets -- -D warnings
cargo test --locked -p submilli-front-end
cargo test --locked -p submilli-front-end --features test-support
cargo publish --dry-run --locked -p submilli-front-end
```

Also verify downstream engine integration at the candidate:

```sh
cargo clippy --workspace --all-targets -- -D warnings
SUBMILLI_SKIP_HTTP_TESTS=1 SUBMILLI_FULL_TEST=0 cargo test --locked -p submilli-engine
```

- Reuse completed results for the exact candidate and environment.
- Inspect the final diff, `Cargo.lock`, release notes, and version agreement.
  Any failed or blocked required check prevents tagging and publication.
- Full workspace, package, and nightly-only conformance suites are not required
  for a contract-only release; they run in PR CI and runtime releases.

## 5. Commit, tag, and push

If version files changed, stage only those intended files
(`crates/submilli-front-end/Cargo.toml`, `Cargo.toml`, `Cargo.lock`), inspect
the staged diff, and commit with `Release submilli-front-end X.Y.Z` (include
relevant issue IDs if applicable).

Fetch canonical `main` again. If it advanced, integrate the new commits before
tagging, reassess the contract change range and notes, and rerun verification on
the integrated candidate. Confirm the candidate fast-forwards remote `main` (or
already sits on remote `main`) and the release worktree is clean.

Set `release_remote`, `release_tag` (`front-end-vX.Y.Z`), `release_commit` (full
SHA), `release_repo` (`submilli/submilli-runtime`), and `release_notes` (notes
file path). Create the annotated tag with `--cleanup=verbatim` so Markdown `#`
headings in the notes are preserved:

```sh
git tag -a "$release_tag" "$release_commit" --cleanup=verbatim -F "$release_notes"
```

Push to `upstream`:

- When a new release commit was created on `main`, push both refs atomically:

  ```sh
  git push --atomic "$release_remote" "$release_commit:refs/heads/main" "refs/tags/$release_tag:refs/tags/$release_tag"
  ```

- When tagging a commit already on remote `main`, push only the tag:

  ```sh
  git push "$release_remote" "refs/tags/$release_tag:refs/tags/$release_tag"
  ```

Never force-push `main` or rewrite a published tag. If an atomic push is
rejected, inspect remote state: concurrent `main` changes require renewed
integration and verification, recreating only an unpublished local tag. If
branch protection denies a direct push, report the block without changing
protections or silently substituting a PR. Do not split a rejected atomic push
into a tag-only push.

## 6. Watch workflow and verify delivery

Pushing `front-end-vX.Y.Z` starts `.github/workflows/front-end-release.yml`.

- Find the matching `front-end-release.yml` run for `$release_tag` and
  `$release_commit`, and follow it through `verify`, `publish`, and `release`
  (`gh run watch <run-id> --exit-status`).
- The `publish` job pauses at the `crates-io` environment waiting for reviewer
  approval. When it reaches `waiting`, tell the user the run URL so they can
  approve it, then continue watching until all jobs finish.
- Confirm crates.io serves the exact version and it is not yanked:

  ```sh
  curl -sf -A 'submilli-runtime-ci (https://github.com/submilli/submilli-runtime)' \
    "https://crates.io/api/v1/crates/submilli-front-end/$version" \
    | jq '{crate: .version.crate, num: .version.num, yanked: .version.yanked}'
  ```

  Also confirm `python3 scripts/check_front_end_published.py` passes against the
  tagged candidate.
- Confirm the GitHub release exists for `$release_tag`, is published
  (`isDraft == false`), and carries the curated release notes:

  ```sh
  gh release view "$release_tag" --repo "$release_repo" --json tagName,isDraft,url,body
  ```

- Confirm the repository's `releases/latest` still points to the latest runtime
  `v*` release (so `$release_tag` is not marked latest):

  ```sh
  gh release view --repo "$release_repo" --json tagName --jq .tagName
  ```
- Report the crates.io URL, GitHub release URL, commit, tag, workflow run URL,
  and verification results.

## Resume and failures

Before retrying mutations, inspect remote `main`, the tag, crates.io, GitHub
releases, and workflow runs. Reuse matching state; stop on tag/commit
mismatches.

- **Missing `crates-io` tag policy:** if the `publish` job is rejected by the
  `crates-io` environment's deployment branch/tag policy, report that an
  administrator must add the `front-end-v*` tag pattern under Settings →
  Environments → `crates-io` → Deployment branches and tags. Do not change
  repository settings automatically. Once added, rerun the failed job or
  dispatch the workflow.
- **Retrying or resuming an existing tag:** after verifying the tag sits on
  `main` and matches the crate version, dispatch:

  ```sh
  gh workflow run front-end-release.yml --repo "$release_repo" --ref main -f "tag=$release_tag"
  ```

  `publish` checks crates.io and `.cargo_vcs_info.json` before uploading, so
  rerunning after a partial failure skips an already-published identical version
  and completes GitHub release creation.
- A crates.io version cannot be overwritten and a public tag must not be moved;
  source fixes after publication require a new version. Report partial
  publication without deleting releases, rolling back `main`, or altering repo
  settings.
