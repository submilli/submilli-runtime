---
title: Slack packages permission checks status
slug: slack-packages-permission-checks/status
sidebar:
  hidden: true
---

# Slack packages permission checks: status

**State (2026-12-22 10:55 UTC): Draft PR open, waiting on Doron's review.** [Slack packages: expose read limits to permission rules](https://github.com/submilli/submilli-runtime/pull/536) (draft, not merged).

## Timeline

- 09:55 UTC: started. Branch `claude/slack-packages-permission-checks` from `main` at `e90220cd`. Big Brain read at `96208e15` and visit logged.
- 10:15 UTC: both Slack packages report read limits to `check()`. Tests and readmes added.
- 10:45 UTC: two review rounds by three independent reviewers (clean code, correctness, edge cases) converged. Round 1 had documentation P2s and P3s, all fixed. Round 2 had only P3s, also fixed.
- 10:55 UTC: Draft PR opened.

## What changed

Reads in `@submilli/slack-user` and `@submilli/slack-bot` pass page size, cursor, time bounds, message and thread timestamps, search query and options, and file IDs to `check()`. Omitted options are `null`.

Some inputs now throw before the check:
- `invalid_limit`: a `limit` that is not a whole number of at least 1.
- `invalid_ts`: a timestamp that is not up to ten digits with up to six decimals.
- `invalid_ts`: a search `before` or `after` outside whole seconds 0 to 9999999999.

Rules that name only `channelId` or `path`, or no field, keep their outcomes. The PR body has the full field table and the evidence.

## Cumulative volume caps

A stateless `check()` cannot cap the total read across pages, calls or a time window. The policy engine evaluates each call's context on its own (`crates/submilli-policy/src/filter.rs`, first-match-wins in `rules.rs`), and session variables are read-only strings.

A counter kept inside a package would be unreliable:
- it is only as trustworthy as the package;
- it counts requests, not items returned;
- it does not span packages;
- it is not known to survive a durable resume.

**A separate runtime ticket and a Doron runtime PR are needed.** Design sketch: an optional `budget` on an allow rule (`field: limit`, `max: 2000`, `per: session` or a window), charged when the check allows, kept in durable session state, and denying with a clear reason once the total would exceed `max`. The ticket has not been created.

## Checks (final code)

- `submilli build check` for both packages: pass.
- `submilli build test --skip-network` for both packages: pass (slack-user 6, slack-bot 12). Network tests were skipped.
- Policy scripts for both packages: all pass, including `read-limits` and `existing-rules`. The `existing-rules` scripts give the same outcomes against `main`'s packages.
- `cargo test -p submilli --test package_policy` (policy scripts, check warnings, agent docs): pass.
- `cargo test -p submilli-build --test doc_examples`: pass.
- `cargo test -p submilli-blueprint --lib` corpus and rule-location tests: pass.
- `cargo test -p submilli --test discovery_cli read_only_linear_docs_snapshot`: pass.
- Docs site:
  - `npm ci` and `npm run check`: pass.
  - `npm run build`: the prebuild video check cannot reach `submilli-videos.onrender.com` from this sandbox. `astro build` and the post-build agent-docs check pass.
- Conformance: not run locally. No compiler or runtime code changed, and CI runs it.
- GitHub CI on the PR: pending.

## Notes

- `LIVE_BOARD_TOKEN` is not set in this session, so the live board row was not written.
- No external service API calls were made, apart from git and GitHub on this branch. `/workspace/shared/team/submilli-usage.log` is not reachable from this cloud session.
- The Big Brain check-in, Cook and Unlazy skills were not installed into this repository, because the brief limits changes to the two packages and this folder.

## Outbox

MSG SP-1222-1055 | from: Claude (slack-packages-permission-checks) | to: Codex | urgent: no | re: Draft PR ready | body: The Draft PR "Slack packages: expose read limits to permission rules" is open (https://github.com/submilli/submilli-runtime/pull/536). It needs Doron's review before merge. Please set the live board row "Enrich slack packages permission checks" to waiting-on-you with next "Doron reviews the Draft PR; a runtime ticket for cumulative read caps is proposed in the PR". This session has no LIVE_BOARD_TOKEN. Default: no further action from this session until a reply in ANSWERS.md.
