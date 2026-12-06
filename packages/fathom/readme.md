# @submilli/fathom

Read-only client for the Fathom Video external REST API (`https://api.fathom.ai/external/v1`):
paginated meeting discovery, AI summaries, action items, CRM matches, teams, team members,
meeting types, and speaker-attributed transcripts written directly to session files or
processed in memory.

## Credentials and setup

Generate a personal or internal API key in Fathom under **User Settings → API Access** and
bind it as `FATHOM_API_KEY`. This package sends the key in the `X-Api-Key` header and never
exposes it to caller code.

```sh
submilli install submilli/submilli-runtime @submilli/fathom
submilli blueprint add-package @submilli/fathom --no-capabilities
submilli blueprint secret add FATHOM_API_KEY --store fathom_api_key
submilli secret put fathom_api_key
submilli blueprint capability add fathom.ai/listMeetings --filter 'includeTranscript == false'
submilli blueprint capability add fathom.ai/downloadTranscript
submilli blueprint capability add fs.write --filter 'path glob "/transcripts/*"'
submilli blueprint capability add fathom.ai/getSummary
```

Grant only the capabilities your agent needs. `downloadTranscript` writes directly to the
session VFS and checks both `fathom.ai/downloadTranscript` and the caller's `fs.write` rule.
For application-supplied credentials:

```yaml
secrets:
  FATHOM_API_KEY:
    harness:
      required: true
```

The package requires HTTP GET to `api.fathom.ai`, secret access for `FATHOM_API_KEY`, and
`fs.write` (used only by `downloadTranscript`). Async `destination_url` callbacks and webhook
write endpoints are deliberately omitted. The derived capability catalog is
[capabilities.yaml](capabilities.yaml).

## Use

```ts
import fathom from "@submilli/fathom";

function main(): string {
    const page = fathom.listMeetings({ includeSummary: true, includeActionItems: true });
    if (page.items.length === 0) return JSON.stringify({ meetings: 0 });
    const first = page.items[0];
    const saved = fathom.downloadTranscript(first.recordingId, "/transcripts/latest.md");
    return JSON.stringify({ recordingId: first.recordingId, saved: saved });
}
```

Prefer `downloadTranscript(recordingId, path)` for long meetings so the verbatim transcript
is written to a session file and stays out of LLM context until read or searched selectively.
See [agent documentation](docs/readme.md) for usage examples, capability notes, and error codes.

## Development

```sh
cargo run -p submilli -- build test --skip-network -p @submilli/fathom
cargo run -p submilli -- build test -p @submilli/fathom --env-var FATHOM_API_KEY
```

The first command runs offline unit contracts and compiles documentation examples. The second
also executes the bounded live read smoke test when `FATHOM_API_KEY` is supplied. Without the
token, the live test explicitly skips.

Policy fixtures run after `submilli build publish-local -p @submilli/fathom`:
`submilli run packages/fathom/tests/policy/reads.ts --blueprint packages/fathom/tests/policy/reads.yaml`.
They require no token or network and verify caller attribution, check-before-validate ordering,
and `fs.write` enforcement on `downloadTranscript`.

References: [Fathom API documentation](https://developers.fathom.ai/).
