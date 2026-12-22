---
title: Slack packages permission checks status
slug: slack-packages-permission-checks/status
sidebar:
  hidden: true
---

# Slack packages permission checks: status

2026-12-22 09:55 UTC: started. Branch `claude/slack-packages-permission-checks` from `main` at `e90220cd`. Big Brain read at `96208e15` and visit logged.

2026-12-22 10:15 UTC: milestone. Both Slack packages report read limits to `check()`. Policy tests, unit tests and readmes are done. The review loop is running before the Draft PR.

## What changed

Reads in `@submilli/slack-user` and `@submilli/slack-bot` pass page size, cursor, time bounds, message and thread timestamps, search query and options, and file IDs to `check()`. Omitted options are `null`. A `limit` below 1 or not a whole number throws `invalid_limit`, and a timestamp not in Slack's spelling throws `invalid_ts`, both before the check. Rules that name only `channelId` or `path` keep their outcomes.

## Cumulative volume caps

A stateless `check()` cannot cap the total read across pages, calls or a time window. The policy engine evaluates each call's context on its own (`crates/submilli-policy/src/filter.rs`, first-match-wins in `rules.rs`), and session variables are read-only strings. A counter kept inside a package would be unreliable: it is only as trustworthy as the package, counts requests rather than items returned, does not span packages, and is not known to survive a durable resume. A separate runtime ticket and a Doron runtime PR are needed. Design sketch: an optional `budget` on an allow rule (`field: limit`, `max: 2000`, `per: session` or a window), charged when the check allows, kept in durable session state, and denying with a clear reason once the sum would exceed `max`. The ticket has not been created.

## Checks

- `submilli build check` for both packages: pass.
- `submilli build test --skip-network` for both packages: pass (slack-user 6, slack-bot 12; network tests skipped).
- Policy scripts for both packages, run as `package_policy` runs them: all pass, including the new `read-limits` and `existing-rules`.
- `existing-rules` scripts against the unchanged `main` packages: same outcomes.
- Docs site: `npm ci` and `npm run check` pass. `npm run build` fails only at the prebuild video check, because this sandbox cannot reach `submilli-videos.onrender.com`; `astro build` and the post-build agent-docs check pass.
- Cargo suites from `packages.yml`: running.

## Notes

- `LIVE_BOARD_TOKEN` is not set in this session, so the live board row was not written.
- No external service API calls were made. `/workspace/shared/team/submilli-usage.log` is not reachable from this cloud session.

## Outbox
