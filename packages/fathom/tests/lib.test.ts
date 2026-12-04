import { label } from "submilli:test";
import { FathomError, formatTranscript } from "@submilli/fathom";
import {
    buildCursorQuery,
    buildMeetingsQuery,
    distinctSpeakers,
    requireMaxBytes,
    requirePath,
    requireRecordingId,
    requireTranscriptFormat,
} from "../src/request";
import {
    decodeMeetingPage,
    decodeMeetingTypePage,
    decodeSummaryResponse,
    decodeTeamMemberPage,
    decodeTeamPage,
    decodeTranscriptResponse,
    fathomHttpError,
} from "../src/response";

function expectCode(code: string, action: () => void): void {
    let matched = false;
    try {
        action();
    } catch (cause) {
        matched = cause instanceof FathomError && cause.code === code && cause.status === 0;
    }
    assert(matched, "expected FathomError with code " + code);
}

function main(): void {
    label("recording IDs, paths, formats, and download byte caps validate strictly");
    assert(requireRecordingId(123456789) === 123456789, "positive safe integer accepted");
    for (const bad of [0, -1, 1.5, NaN, Infinity]) {
        expectCode("invalid_argument", () => { requireRecordingId(bad); });
    }
    assert(requirePath("/transcript.md") === "/transcript.md", "plain VFS path accepted");
    for (const bad of ["", "   ", "/bad\npath.md", "/bad\0path.md"]) {
        expectCode("invalid_argument", () => { requirePath(bad); });
    }
    assert(requireTranscriptFormat(undefined) === "markdown", "default format is markdown");
    assert(requireTranscriptFormat("text") === "text" && requireTranscriptFormat("json") === "json", "supported formats");
    expectCode("invalid_argument", () => { requireTranscriptFormat("html"); });
    assert(requireMaxBytes(undefined) === 10485760, "default maxBytes is 10 MiB");
    assert(requireMaxBytes(52428800) === 52428800, "ceiling maxBytes is 50 MiB");
    for (const bad of [0, -10, 1.5, NaN, 52428801]) {
        expectCode("invalid_argument", () => { requireMaxBytes(bad); });
    }

    label("meetings query builder encodes filters and rejects inverted windows");
    const query = buildMeetingsQuery({
        cursor: "abc+123",
        createdAfter: "2026-01-01T02:00:00+02:00",
        createdBefore: "2026-02-01T00:00:00Z",
        recordedBy: ["alice@acme.com"],
        teams: ["Sales", "Customer Success"],
        calendarInvitees: ["bob@client.com"],
        calendarInviteesDomains: ["client.com"],
        calendarInviteesDomainsType: "one_or_more_external",
        meetingType: "Quarterly Business Review",
        includeSummary: true,
        includeTranscript: false,
        includeActionItems: true,
        includeCrmMatches: true,
    });
    assert(query.includes("cursor=abc%2B123"), "cursor percent-encoded");
    assert(query.includes("created_after=2026-01-01T00%3A00%3A00Z"), "timestamp normalized to UTC");
    assert(query.includes("recorded_by[]=alice%40acme.com"), "recorded_by array param");
    assert(query.includes("teams[]=Sales&teams[]=Customer%20Success"), "teams array param");
    assert(query.includes("calendar_invitees[]=bob%40client.com"), "calendar_invitees array param");
    assert(query.includes("calendar_invitees_domains[]=client.com"), "domains array param");
    assert(query.includes("calendar_invitees_domains_type=one_or_more_external"), "domain filter");
    assert(query.includes("meeting_type=Quarterly%20Business%20Review"), "meeting_type filter");
    assert(query.includes("include_summary=true") && !query.includes("include_transcript"), "inline flags");
    assert(query.includes("include_action_items=true") && query.includes("include_crm_matches=true"), "action items and CRM");
    assert(buildCursorQuery("cur 1", "team", "Sales") === "cursor=cur%201&team=Sales", "cursor query helper");

    expectCode("invalid_argument", () => {
        buildMeetingsQuery({
            createdAfter: "2026-02-01T00:00:00Z",
            createdBefore: "2026-01-01T00:00:00Z",
            recordedBy: [], teams: [], calendarInvitees: [], calendarInviteesDomains: [],
            includeSummary: false, includeTranscript: false, includeActionItems: false, includeCrmMatches: false,
        });
    });
    expectCode("invalid_argument", () => {
        buildMeetingsQuery({
            createdAfter: "2026-01-01",
            recordedBy: [], teams: [], calendarInvitees: [], calendarInviteesDomains: [],
            includeSummary: false, includeTranscript: false, includeActionItems: false, includeCrmMatches: false,
        });
    });
    expectCode("invalid_argument", () => {
        buildMeetingsQuery({
            calendarInviteesDomainsType: "invalid",
            recordedBy: [], teams: [], calendarInvitees: [], calendarInviteesDomains: [],
            includeSummary: false, includeTranscript: false, includeActionItems: false, includeCrmMatches: false,
        });
    });

    label("meeting page decoder maps full Fathom payloads cleanly");
    const meetingJson = JSON.stringify({
        limit: 10,
        next_cursor: "eyJwYWdlIjoyfQ==",
        items: [
            {
                recording_id: 123456789,
                title: "Quarterly Business Review",
                meeting_title: "QBR 2026 Q1",
                meeting_type: "Quarterly Business Review",
                url: "https://fathom.video/calls/xyz123",
                meeting_url: "https://us02web.zoom.us/j/123",
                share_url: "https://fathom.video/share/xyz123",
                created_at: "2026-03-01T17:01:30Z",
                scheduled_start_time: "2026-03-01T16:00:00Z",
                scheduled_end_time: "2026-03-01T17:00:00Z",
                recording_start_time: "2026-03-01T16:01:12Z",
                recording_end_time: "2026-03-01T17:00:55Z",
                calendar_invitees_domains_type: "one_or_more_external",
                shared_with: "single_team",
                transcript_language: "en",
                recorded_by: { name: "Alice Johnson", email: "alice@acme.com", email_domain: "acme.com", team: "Sales" },
                calendar_invitees: [
                    { name: "John Smith", email: "john@client.com", email_domain: "client.com", is_external: true, matched_speaker_display_name: "John Smith" },
                ],
                default_summary: { template_name: "general", markdown_formatted: "## Summary\nReviewed Q1 goals." },
                action_items: [
                    {
                        description: "Email revised proposal",
                        user_generated: false,
                        completed: false,
                        recording_timestamp: "00:10:45",
                        recording_playback_url: "https://fathom.video/calls/xyz123?timestamp=645",
                        assignee: { name: "Alice Johnson", email: "alice@acme.com", email_domain: "acme.com", team: "Sales" },
                    },
                ],
                crm_matches: {
                    contacts: [{ name: "John Smith", email: "john@client.com", record_url: "https://app.hubspot.com/contacts/1" }],
                    companies: [{ name: "Client Co", record_url: "https://app.hubspot.com/companies/2" }],
                    deals: [{ name: "Q1 Renewal", amount: 50000, record_url: "https://app.hubspot.com/deals/3" }],
                },
            },
        ],
    });
    const page = decodeMeetingPage(meetingJson);
    assert(page.limit === 10 && page.nextCursor === "eyJwYWdlIjoyfQ==" && page.items.length === 1, "page metadata");
    const meeting = page.items[0];
    assert(meeting.recordingId === 123456789 && meeting.title === "Quarterly Business Review", "core identity");
    assert(meeting.recordedBy?.team === "Sales" && meeting.calendarInvitees[0].isExternal === true, "participants");
    assert(meeting.defaultSummary?.templateName === "general", "summary decoded");
    assert(meeting.actionItems !== null && meeting.actionItems[0].description === "Email revised proposal", "action items decoded");
    assert(meeting.crmMatches !== null && meeting.crmMatches.deals[0].amount === 50000, "crm deals decoded");
    assert(meeting.transcript === null, "omitted transcript stays null");

    label("transcript and summary decoders plus formatting helpers");
    const entries = decodeTranscriptResponse(JSON.stringify({
        transcript: [
            { speaker: { display_name: "Alice Johnson", matched_calendar_invitee_email: "alice@acme.com" }, text: "Welcome everyone.", timestamp: "00:00:05" },
            { speaker: { display_name: "John Smith", matched_calendar_invitee_email: null }, text: "Thanks for having me.", timestamp: "00:00:12" },
            { speaker: { display_name: "Alice Johnson", matched_calendar_invitee_email: "alice@acme.com" }, text: "Let's dive in.", timestamp: "00:00:18" },
        ],
    }));
    assert(entries.length === 3 && entries[0].speaker.displayName === "Alice Johnson", "entries decoded");
    const speakers = distinctSpeakers(entries);
    assert(speakers.length === 2 && speakers[0] === "Alice Johnson" && speakers[1] === "John Smith", "deduplicated speakers in order");
    const md = formatTranscript(entries, "markdown");
    assert(md.includes("[00:00:05] **Alice Johnson <alice@acme.com>:** Welcome everyone."), "markdown format");
    const txt = formatTranscript(entries, "text");
    assert(txt.includes("[00:00:12] John Smith: Thanks for having me."), "text format");
    const rawJson = formatTranscript(entries, "json");
    assert((JSON.parse(rawJson) as unknown[]).length === 3, "json format round-trips");
    assert(formatTranscript([], "markdown") === "", "empty transcript formats as empty string");
    const fallbackMd = formatTranscript(
        [{ speaker: { displayName: "   ", matchedCalendarInviteeEmail: null }, text: "Hello", timestamp: "  " }],
        "markdown",
    );
    assert(fallbackMd === "**Unknown:** Hello\n", "missing or blank speaker name and timestamp fall back cleanly");
    assert(distinctSpeakers([{ speaker: { displayName: "  ", matchedCalendarInviteeEmail: null }, text: "x", timestamp: "" }]).length === 0, "blank speakers omitted");

    const summary = decodeSummaryResponse('{"summary":{"template_name":"general","markdown_formatted":"## Notes"}}');
    assert(summary !== null && summary.templateName === "general" && summary.markdownFormatted === "## Notes", "summary decoded");
    assert(decodeSummaryResponse('{"summary":null}') === null, "null summary accepted when recording has no summary");

    label("teams, team members, and meeting types decoders");
    const teams = decodeTeamPage('{"limit":10,"next_cursor":null,"items":[{"name":"Sales","created_at":"2025-01-01T00:00:00Z"}]}');
    assert(teams.items.length === 1 && teams.items[0].name === "Sales" && teams.nextCursor === null, "teams decoded");
    const members = decodeTeamMemberPage('{"limit":10,"next_cursor":"next","items":[{"name":"Bob","email":"bob@acme.com","created_at":null}]}');
    assert(members.items.length === 1 && members.items[0].email === "bob@acme.com" && members.nextCursor === "next", "team members decoded");
    const types = decodeMeetingTypePage('{"limit":10,"next_cursor":"","items":[{"name":"Discovery","status":"active","created_at":"2025-01-01T00:00:00Z"}]}');
    assert(types.items.length === 1 && types.items[0].status === "active" && types.nextCursor === null, "meeting types decoded");

    label("malformed responses and array-as-object fields fail closed with invalid_response");
    for (const bad of [
        "not-json",
        "[]",
        "null",
        "{}",
        '{"items":{}}',
        '{"items":[[]]}',
        '{"items":[{"recording_id":0,"title":"x","url":"https://fathom.video","created_at":"2026-01-01T00:00:00Z"}]}',
        '{"items":[{"recording_id":1,"title":"x","url":"https://fathom.video","created_at":"2026-01-01T00:00:00Z","recorded_by":[]}]}',
    ]) {
        expectCode("invalid_response", () => { decodeMeetingPage(bad); });
    }
    expectCode("invalid_response", () => { decodeTranscriptResponse("{}"); });
    expectCode("invalid_response", () => { decodeTranscriptResponse('{"transcript":[[]]}'); });
    expectCode("invalid_response", () => { decodeSummaryResponse("{}"); });
    expectCode("invalid_response", () => { decodeSummaryResponse('{"summary":[]}'); });

    label("HTTP errors preserve status, retryable flag, Retry-After, and field details");
    const rate = fathomHttpError(429, '{"message":"Too many requests"}', "15");
    assert(rate.code === "rate_limited" && rate.status === 429 && rate.retryable === true && rate.retryAfter === 15, "429 retry metadata");
    const badReq = fathomHttpError(422, '{"message":"Validation failed","errors":{"created_after":["must be ISO 8601"]}}', null);
    assert(badReq.code === "invalid_request" && badReq.status === 422 && badReq.retryable === false && badReq.details[0] === "created_after: must be ISO 8601", "422 field errors");
    const blankFallback = fathomHttpError(400, '{"message":"   ","error":"Bad filter","errors":["invalid team"]}', null);
    assert(blankFallback.message.includes("Bad filter") && blankFallback.details[0] === "invalid team", "blank message falls back to error");
    const objError = fathomHttpError(429, '{"error":{"code":"rate_limited","message":"Slow down"},"errors":["retry later"]}', null);
    assert(objError.message.includes("Slow down") && objError.details[0] === "retry later", "nested object error does not drop diagnostics");
    const mixedError = fathomHttpError(500, '{"error":500,"message":"Internal failure","errors":["upstream"]}', null);
    assert(mixedError.message.includes("Internal failure") && mixedError.details[0] === "upstream", "non-string error preserves message and details");
    const objArrayErr = fathomHttpError(422, '{"message":"Validation failed","errors":[{"field":"cursor","message":"is invalid"}]}', null);
    assert(objArrayErr.details[0] === "cursor: is invalid", "structured error array entries extracted");
    const nestedErr = fathomHttpError(422, '{"error":{"message":"Validation failed","errors":{"team":["   ","required"]}}}', null);
    assert(nestedErr.message.includes("Validation failed") && nestedErr.details.length === 1 && nestedErr.details[0] === "team: required", "nested error.errors extracted and blanks skipped");
    assert(fathomHttpError(401, "").code === "unauthorized", "401");
    assert(fathomHttpError(403, "").code === "forbidden", "403");
    assert(fathomHttpError(404, "").code === "not_found", "404");
    assert(fathomHttpError(503, "<html>").retryable === true, "503 retryable");
}
