// Validation, query-string encoding, and transcript formatting for @submilli/fathom.

import { encodeComponent } from "submilli:url";
import { invalidArgument } from "./errors";
import { InviteeDomainFilter, TranscriptEntry, TranscriptFormat } from "./types";

export const DEFAULT_TRANSCRIPT_MAX_BYTES = 10485760; // 10 MiB
const HARD_TRANSCRIPT_MAX_BYTES = 52428800; // 50 MiB

const RFC3339_TIMESTAMP = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})$/;

/** Normalized parameters for `GET /meetings`, constructed after capability checks. */
export interface MeetingsQueryInput {
    cursor?: string;
    createdAfter?: string;
    createdBefore?: string;
    recordedBy: string[];
    teams: string[];
    calendarInvitees: string[];
    calendarInviteesDomains: string[];
    calendarInviteesDomainsType?: string;
    meetingType?: string;
    includeSummary: boolean;
    includeTranscript: boolean;
    includeActionItems: boolean;
    includeCrmMatches: boolean;
}

/**
 * Validate a Fathom recording ID (positive safe integer).
 * @param recordingId Numeric recording identifier.
 * @returns The validated positive safe integer.
 */
export function requireRecordingId(recordingId: number): number {
    if (!Number.isSafeInteger(recordingId) || recordingId <= 0) {
        throw invalidArgument("recordingId must be a positive safe integer");
    }
    return recordingId;
}

/**
 * Validate a destination VFS path is non-empty and free of control characters.
 * @param path Candidate VFS path.
 * @returns The validated path.
 */
export function requirePath(path: string): string {
    if (path.trim().length === 0 || path.includes("\r") || path.includes("\n") || path.includes("\u0000")) {
        throw invalidArgument("path must be a non-empty VFS path without control characters");
    }
    return path;
}

/**
 * Validate `maxBytes` for `downloadTranscript`, bounded by the hard 50 MiB ceiling.
 * @param value Optional caller byte cap.
 * @returns Resolved positive byte cap up to 50 MiB.
 */
export function requireMaxBytes(value: number | undefined): number {
    const limit = value ?? DEFAULT_TRANSCRIPT_MAX_BYTES;
    if (!Number.isSafeInteger(limit) || limit <= 0 || limit > HARD_TRANSCRIPT_MAX_BYTES) {
        throw invalidArgument(
            "maxBytes must be a positive safe integer up to " + HARD_TRANSCRIPT_MAX_BYTES.toString(),
        );
    }
    return limit;
}

/**
 * Validate `format` for transcript formatting and downloads.
 * @param value Optional format string (`"markdown"`, `"text"`, or `"json"`).
 * @returns Validated `TranscriptFormat`.
 */
export function requireTranscriptFormat(value: string | undefined): TranscriptFormat {
    const format = value ?? "markdown";
    if (format !== "markdown" && format !== "text" && format !== "json") {
        throw invalidArgument("format must be \"markdown\", \"text\", or \"json\"");
    }
    return format;
}

/**
 * Validate an optional non-empty filter string (such as team name or meeting type).
 * @param value Optional filter string.
 * @param name Parameter name for error reporting.
 * @returns Trimmed non-empty string, or null when omitted.
 */
export function optionalNonEmpty(value: string | undefined, name: string): string | null {
    if (value === undefined) return null;
    const trimmed = value.trim();
    if (trimmed.length === 0) throw invalidArgument(name + " must not be blank");
    return trimmed;
}

/**
 * Build the encoded query string for `GET /meetings`.
 * @param input Normalized meeting filter and inline-content parameters.
 * @returns Percent-encoded URL query string without a leading `?`.
 */
export function buildMeetingsQuery(input: MeetingsQueryInput): string {
    const params: string[] = [];
    const cursor = optionalCursor(input.cursor);
    if (cursor !== null) params.push("cursor=" + encodeComponent(cursor));

    const after = optionalTimestamp(input.createdAfter, "createdAfter");
    const before = optionalTimestamp(input.createdBefore, "createdBefore");
    if (after !== null && before !== null) {
        if (Temporal.Instant.compare(after, before) >= 0) {
            throw invalidArgument("createdAfter must be before createdBefore");
        }
    }
    if (after !== null) params.push("created_after=" + encodeComponent(after.toString()));
    if (before !== null) params.push("created_before=" + encodeComponent(before.toString()));

    for (const email of requireNonEmptyStrings(input.recordedBy, "recordedBy")) {
        params.push("recorded_by[]=" + encodeComponent(email));
    }
    for (const team of requireNonEmptyStrings(input.teams, "teams")) {
        params.push("teams[]=" + encodeComponent(team));
    }
    for (const email of requireNonEmptyStrings(input.calendarInvitees, "calendarInvitees")) {
        params.push("calendar_invitees[]=" + encodeComponent(email));
    }
    for (const domain of requireNonEmptyStrings(input.calendarInviteesDomains, "calendarInviteesDomains")) {
        params.push("calendar_invitees_domains[]=" + encodeComponent(domain));
    }

    const domainType = optionalDomainFilter(input.calendarInviteesDomainsType);
    if (domainType !== null) params.push("calendar_invitees_domains_type=" + encodeComponent(domainType));

    const meetingType = optionalNonEmpty(input.meetingType, "meetingType");
    if (meetingType !== null) params.push("meeting_type=" + encodeComponent(meetingType));

    if (input.includeSummary) params.push("include_summary=true");
    if (input.includeTranscript) params.push("include_transcript=true");
    if (input.includeActionItems) params.push("include_action_items=true");
    if (input.includeCrmMatches) params.push("include_crm_matches=true");

    return params.join("&");
}

/**
 * Build the encoded query string for cursor-paginated endpoints.
 * @param cursor Optional continuation cursor.
 * @param extraKey Optional extra query parameter key.
 * @param extraValue Optional extra query parameter value.
 * @returns Percent-encoded URL query string without a leading `?`.
 */
export function buildCursorQuery(cursor: string | undefined, extraKey: string | null = null, extraValue: string | null = null): string {
    const params: string[] = [];
    const checkedCursor = optionalCursor(cursor);
    if (checkedCursor !== null) params.push("cursor=" + encodeComponent(checkedCursor));
    if (extraKey !== null && extraValue !== null) {
        params.push(extraKey + "=" + encodeComponent(extraValue));
    }
    return params.join("&");
}

/**
 * Collect distinct speaker display names in order of first appearance.
 * @param entries Chronological transcript entries.
 * @returns Deduplicated non-empty speaker display names.
 */
export function distinctSpeakers(entries: TranscriptEntry[]): string[] {
    const seen = new Set<string>();
    const speakers: string[] = [];
    for (const entry of entries) {
        const name = entry.speaker.displayName.trim();
        if (name.length > 0 && !seen.has(name)) {
            seen.add(name);
            speakers.push(name);
        }
    }
    return speakers;
}

/**
 * Format transcript utterances as Markdown, plain text, or JSON.
 * Pure helper requiring no capabilities or network calls.
 * @param entries Chronological transcript entries from `getTranscript`.
 * @param format Output format: `"markdown"` (default), `"text"`, or `"json"`.
 * @returns Formatted transcript text ready for file writing or excerpting.
 */
export function formatTranscript(entries: readonly Readonly<TranscriptEntry>[], format: TranscriptFormat = "markdown"): string {
    const checkedFormat = requireTranscriptFormat(format);
    if (checkedFormat === "json") {
        return JSON.stringify(entries, null, 2) + "\n";
    }
    const lines: string[] = [];
    for (const entry of entries) {
        const rawSpeaker = entry.speaker.displayName.trim();
        const speaker = rawSpeaker.length > 0 ? rawSpeaker : "Unknown";
        const rawEmail = entry.speaker.matchedCalendarInviteeEmail;
        const email = rawEmail !== null ? rawEmail.trim() : "";
        const label = email.length > 0 ? speaker + " <" + email + ">" : speaker;
        const rawTs = entry.timestamp.trim();
        const ts = rawTs.length > 0 ? "[" + rawTs + "] " : "";
        if (checkedFormat === "markdown") {
            lines.push(ts + "**" + label + ":** " + entry.text);
        } else {
            lines.push(ts + label + ": " + entry.text);
        }
    }
    return lines.length > 0 ? lines.join("\n") + "\n" : "";
}

function optionalCursor(cursor: string | undefined): string | null {
    if (cursor === undefined) return null;
    if (cursor.trim().length === 0) throw invalidArgument("cursor must not be blank");
    return cursor;
}

function optionalTimestamp(value: string | undefined, name: string): Temporal.Instant | null {
    if (value === undefined) return null;
    if (!RFC3339_TIMESTAMP.test(value)) {
        throw invalidArgument(name + " must be an RFC 3339 timestamp with a timezone");
    }
    try {
        return Temporal.Instant.from(value);
    } catch (cause) {
        throw invalidArgument(name + " must be a valid RFC 3339 timestamp with a timezone");
    }
}

function requireNonEmptyStrings(values: string[], name: string): string[] {
    const result: string[] = [];
    for (const raw of values) {
        const trimmed = raw.trim();
        if (trimmed.length === 0) throw invalidArgument(name + " entries must not be blank");
        result.push(trimmed);
    }
    return result;
}

function optionalDomainFilter(value: string | undefined): InviteeDomainFilter | null {
    if (value === undefined) return null;
    if (value !== "all" && value !== "only_internal" && value !== "one_or_more_external") {
        throw invalidArgument(
            "calendarInviteesDomainsType must be \"all\", \"only_internal\", or \"one_or_more_external\"",
        );
    }
    return value;
}
