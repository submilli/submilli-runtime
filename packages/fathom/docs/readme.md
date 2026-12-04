# Fathom meeting recordings, summaries, and transcripts

Use `@submilli/fathom` to read recorded meetings, AI summaries, action items, CRM matches,
and speaker-attributed transcripts from Fathom (`api.fathom.ai`). Credentials are supplied
internally via `FATHOM_API_KEY`; never ask for or pass API keys in calls. This package is
read-only and has no webhook-management or outbound push operations.

<!-- submilli:if all="fathom.ai/downloadTranscript fs.write" -->

```ts
import { downloadTranscript } from "@submilli/fathom";

function main(): string {
    const saved = downloadTranscript(123456789, "/transcript.md", { format: "markdown" });
    return JSON.stringify(saved);
}
```

`downloadTranscript(recordingId, path, options?)` fetches a recording's verbatim transcript
and writes it directly to a session file, returning only `{ path, format, bytes, entries, speakers }`
so long call transcripts stay on disk and out of LLM context. Read or search the saved file
selectively with `submilli:fs`. `format` defaults to `"markdown"` (`"text"` and `"json"` are
also supported); `maxBytes` defaults to 10 MiB (hard ceiling 50 MiB). Requires both
`fathom.ai/downloadTranscript` and `fs.write` on the destination path.

<!-- submilli:endif -->

<!-- submilli:if capability="fathom.ai/getTranscript" -->

```ts
import { getTranscript, formatTranscript } from "@submilli/fathom";

function main(): string {
    const entries = getTranscript(123456789);
    const preview = formatTranscript(entries.slice(0, 5), "text");
    return JSON.stringify({ count: entries.length, preview: preview });
}
```

`getTranscript(recordingId)` returns the chronological `TranscriptEntry[]` array in Wasm
memory (`speaker: { displayName, matchedCalendarInviteeEmail }`, `text`, `timestamp`).
Filter, slice, or format entries in code rather than returning an entire meeting transcript
to the model. `formatTranscript(entries, format?)` is a pure helper requiring no capabilities.

<!-- submilli:endif -->

<!-- submilli:if capability="fathom.ai/getSummary" -->

```ts
import { getSummary } from "@submilli/fathom";

function main(): string {
    const summary = getSummary(123456789);
    return JSON.stringify(summary);
}
```

`getSummary(recordingId)` returns `{ templateName, markdownFormatted }` for a recording,
or `null` when Fathom has not generated a summary for it.

<!-- submilli:endif -->

<!-- submilli:if capability="fathom.ai/listMeetings" -->

```ts
import { listMeetings } from "@submilli/fathom";

function main(): string {
    const page = listMeetings({
        createdAfter: "2026-01-01T00:00:00Z",
        calendarInviteesDomainsType: "one_or_more_external",
        includeSummary: true,
        includeActionItems: true,
    });
    return JSON.stringify({ count: page.items.length, nextCursor: page.nextCursor });
}
```

`listMeetings(options?)` returns one cursor-paginated page `{ items, limit, nextCursor }`
(Fathom returns up to 10 meetings per page). Pass `nextCursor` as `cursor` on the next call;
stop when `nextCursor` is null. Fathom has no single-meeting GET endpoint; use date, team,
`recordedBy`, `calendarInvitees`, `calendarInviteesDomains`, `calendarInviteesDomainsType`
(`"all"` default, `"only_internal"`, or `"one_or_more_external"`), or `meetingType` filters to locate
a meeting's `recordingId`. Prefer `includeTranscript: false` (the default) when listing
meetings, then call `downloadTranscript(recordingId, path)` for the calls you actually need.

<!-- submilli:endif -->

<!-- submilli:if any="fathom.ai/listTeams fathom.ai/listTeamMembers fathom.ai/listMeetingTypes" -->

```ts
import { listTeams, listTeamMembers, listMeetingTypes } from "@submilli/fathom";

function main(): string {
    const teams = listTeams();
    const members = listTeamMembers({ team: "Sales" });
    const types = listMeetingTypes();
    return JSON.stringify({
        teams: teams.items.length,
        members: members.items.length,
        meetingTypes: types.items.length,
    });
}
```

`listTeams(options?)`, `listTeamMembers(options?)`, and `listMeetingTypes(options?)` each
return one cursor-paginated page (`{ items, limit, nextCursor }`). Team endpoints require a
Fathom Team plan.

<!-- submilli:endif -->

## Errors and rate limits

Fathom enforces 60 requests per 60 seconds globally and 30 requests per 60 seconds for heavy
endpoints (`/recordings/{id}/transcript`, `/recordings/{id}/summary`, and `/meetings` with
inline summaries or transcripts). Rate-limited and transient responses throw `FathomError`
with `retryable: true`, `status`, and numeric `retryAfter` seconds when supplied. Because
programs cannot sleep, report rate-limit failures rather than retrying in a loop. Error
codes include `invalid_argument`, `missing_credentials`, `invalid_response`,
`transcript_too_large`, `invalid_request`, `unauthorized`, `forbidden`, `not_found`,
`rate_limited`, and `http_error`. Runtime permission and transport errors pass through unchanged.
