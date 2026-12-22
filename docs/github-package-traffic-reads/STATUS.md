---
title: GitHub package traffic reads status
slug: github-package-traffic-reads/status
sidebar:
  hidden: true
---

# GitHub package traffic reads: status

2026-12-21: started. Adding typed traffic views and clones reads to `@submilli/github`.

## Final state (2026-12-21)

Done and waiting on review. The draft PR "GitHub package: add typed repository traffic views and
clones reads" is open: https://github.com/submilli/submilli-runtime/pull/533. Do not merge it;
Doron must review it before merge.

- New functions: `getTrafficViews(owner, repo, { per })` and `getTrafficClones(owner, repo, { per })`,
  where `per` is `"day"` or `"week"`.
- New capabilities: `github.com/traffic.views` and `github.com/traffic.clones`, filtered by `owner` and `repo`.
- GitHub permission: push access to the repository (OAuth app or classic token), or
  Administration: read (fine-grained token or GitHub App).
- Rollout: no change to Submilli policy or runtime is needed. grok.submilli.ai needs its
  submilli-runtime pin moved to a revision with this change, then a redeploy. submilli-agents
  workspaces need a new submilli-runtime release, then a pin update.

## Checks (on ee630f7)

- `cargo run -p submilli -- build test --skip-network -p @submilli/github`: 23 passed, 0 failed.
- `node --test packages/github/scripts/contract.test.mjs`: 28 passed, 0 failed.
- `cargo test --locked -p submilli --test package_policy`: 7 passed, 0 failed.
- `cargo test --locked -p submilli-build --test doc_examples`: 1 passed, 0 failed.
- Independent review (3 reviewers, round 1): one P2 found (a secondary rate limit got the
  permission hint). It is fixed and covered by a test. The P3 findings are fixed.

## Notes

- Live board: not updated, because `LIVE_BOARD_TOKEN` is not set in this cloud session.
- Mailbox PR: not created. There are no outgoing messages, and Big Brain
  `context/L1/agent-working-rules.md` says to skip mailbox-only PRs for new work.
- Big Brain visitor log: signed.

## Outbox
