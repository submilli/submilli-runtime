# GitHub package traffic reads — status

2026-12-21: started. Adding typed traffic views/clones reads to `@submilli/github`.

## Progress

- Implemented `getTrafficViews` / `getTrafficClones` with capabilities `github.com/traffic.views`
  and `github.com/traffic.clones`, docs, contract, unit and policy tests.
- `cargo run -p submilli -- build test --skip-network -p @submilli/github`: 23 passed.
- `node --test packages/github/scripts/contract.test.mjs`: 28 passed.
- `package_policy` and `doc_examples` cargo tests: running.
- Independent review round 1 (clean code, correctness, edge cases): running.
- Live board: not updated — `LIVE_BOARD_TOKEN` is not set in this cloud session.
- Big Brain visitor log: signed.

## Outbox
