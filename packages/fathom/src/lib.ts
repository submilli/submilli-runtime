// Read-only client for the Fathom Video external REST API (https://api.fathom.ai/external/v1).
//
// Credentials come from the `FATHOM_API_KEY` secret (sent as `X-Api-Key`), never from
// caller arguments. Webhook management and `destination_url` async push parameters are
// deliberately omitted so read-only callers cannot register outbound destinations or
// exfiltrate meeting content.
//
// Every operation enforces its capability check before validating non-capability arguments
// or reading secrets so denied callers always receive `PermissionDeniedError`. Caller
// lists and option fields are copied inline before `check()` to satisfy the read-once
// check discipline.

import { write } from "submilli:fs";
import { get, Response } from "submilli:http";
import secrets from "submilli:secrets";
import { check } from "submilli:security";
import { FathomError, missingCredentials, transcriptTooLarge } from "./errors";
import {
    buildCursorQuery,
    buildMeetingsQuery,
    DEFAULT_TRANSCRIPT_MAX_BYTES,
    distinctSpeakers,
    formatTranscript,
    optionalNonEmpty,
    requireMaxBytes,
    requirePath,
    requireRecordingId,
    requireTranscriptFormat,
} from "./request";
import {
    decodeMeetingPage,
    decodeMeetingTypePage,
    decodeSummaryResponse,
    decodeTeamMemberPage,
    decodeTeamPage,
    decodeTranscriptResponse,
    fathomHttpError,
} from "./response";
import {
    DownloadTranscriptOptions,
    DownloadTranscriptResult,
    ListMeetingsOptions,
    ListMeetingTypesOptions,
    ListTeamMembersOptions,
    ListTeamsOptions,
    MeetingPage,
    MeetingSummary,
    MeetingTypePage,
    TeamMemberPage,
    TeamPage,
    TranscriptEntry,
    TranscriptFormat,
} from "./types";

export { FathomError } from "./errors";
export { formatTranscript } from "./request";
export type {
    ActionItem,
    ActionItemAssignee,
    CalendarInvitee,
    CrmCompany,
    CrmContact,
    CrmDeal,
    CrmMatches,
    DownloadTranscriptOptions,
    DownloadTranscriptResult,
    InviteeDomainFilter,
    ListMeetingsOptions,
    ListMeetingTypesOptions,
    ListTeamMembersOptions,
    ListTeamsOptions,
    Meeting,
    MeetingPage,
    MeetingSummary,
    MeetingType,
    MeetingTypePage,
    RecordedBy,
    Team,
    TeamMember,
    TeamMemberPage,
    TeamPage,
    TranscriptEntry,
    TranscriptFormat,
    TranscriptSpeaker,
} from "./types";

const API = "https://api.fathom.ai/external/v1";

/**
 * List one cursor-paginated page of Fathom meetings with optional filters and inline payloads.
 * Pass `nextCursor` from the previous page to continue; stop when `nextCursor` is null.
 * @param options Optional date, participant, team, meeting-type, cursor, and inline-content filters.
 * @returns One page of meetings (`items`, `limit`, `nextCursor`).
 * @capability fathom.ai/listMeetings { teams: string[], recordedBy: string[], calendarInviteesDomainsType: string, includeSummary: boolean, includeTranscript: boolean }
 */
export function listMeetings(options: Readonly<ListMeetingsOptions> = {}): MeetingPage {
    const {
        cursor,
        createdAfter,
        createdBefore,
        recordedBy,
        teams,
        calendarInvitees,
        calendarInviteesDomains,
        calendarInviteesDomainsType,
        meetingType,
        includeSummary,
        includeTranscript,
        includeActionItems,
        includeCrmMatches,
    } = options;
    const teamsCopy: string[] = [];
    if (teams !== undefined) {
        for (const team of teams) teamsCopy.push(team.trim());
    }
    const recordedByCopy: string[] = [];
    if (recordedBy !== undefined) {
        for (const email of recordedBy) recordedByCopy.push(email.trim().toLowerCase());
    }
    const inviteesCopy: string[] = [];
    if (calendarInvitees !== undefined) {
        for (const email of calendarInvitees) inviteesCopy.push(email);
    }
    const domainsCopy: string[] = [];
    if (calendarInviteesDomains !== undefined) {
        for (const domain of calendarInviteesDomains) domainsCopy.push(domain);
    }
    const domainType = calendarInviteesDomainsType ?? "all";
    const wantSummary = includeSummary === true;
    const wantTranscript = includeTranscript === true;
    const wantActionItems = includeActionItems === true;
    const wantCrmMatches = includeCrmMatches === true;

    check("fathom.ai/listMeetings", {
        teams: teamsCopy,
        recordedBy: recordedByCopy,
        calendarInviteesDomainsType: domainType,
        includeSummary: wantSummary,
        includeTranscript: wantTranscript,
    });

    const query = buildMeetingsQuery({
        cursor: cursor,
        createdAfter: createdAfter,
        createdBefore: createdBefore,
        recordedBy: recordedByCopy,
        teams: teamsCopy,
        calendarInvitees: inviteesCopy,
        calendarInviteesDomains: domainsCopy,
        calendarInviteesDomainsType: calendarInviteesDomainsType,
        meetingType: meetingType,
        includeSummary: wantSummary,
        includeTranscript: wantTranscript,
        includeActionItems: wantActionItems,
        includeCrmMatches: wantCrmMatches,
    });
    const path = query.length > 0 ? "/meetings?" + query : "/meetings";
    return decodeMeetingPage(fathomGet(path));
}

/**
 * Fetch the speaker-attributed verbatim transcript for a recording in memory.
 * Prefer `downloadTranscript` when persisting a long meeting to a session file so
 * the transcript text stays out of LLM context.
 * @param recordingId Positive integer Fathom `recording_id`.
 * @returns Chronological speaker-attributed transcript utterances.
 * @capability fathom.ai/getTranscript { recordingId: number }
 */
export function getTranscript(recordingId: number): TranscriptEntry[] {
    check("fathom.ai/getTranscript", { recordingId: recordingId });
    const id = requireRecordingId(recordingId);
    return decodeTranscriptResponse(fathomGet("/recordings/" + id.toString() + "/transcript"));
}

/**
 * Fetch a recording's verbatim transcript and write it directly to a session VFS file.
 * Returns only compact file metadata (`path`, `format`, `bytes`, `entries`, `speakers`)
 * so the full transcript stays on disk and out of LLM context until read selectively.
 * Destination path and byte limits are enforced by the caller's normalized `fs.write` rule.
 * @param recordingId Positive integer Fathom `recording_id`.
 * @param path Destination path in the session VFS (for example `"/transcripts/latest.md"`).
 * @param options Optional output format (`"markdown"` default, `"text"`, or `"json"`) and `maxBytes`.
 * @returns File metadata and speaker summary.
 * @capability fathom.ai/downloadTranscript { recordingId: number }
 * @capability fs.write { path: string, max_bytes: number }
 */
export function downloadTranscript(
    recordingId: number,
    path: string,
    options: Readonly<DownloadTranscriptOptions> = {},
): DownloadTranscriptResult {
    const { format: requestedFormat, maxBytes: requestedMaxBytes } = options;
    check("fathom.ai/downloadTranscript", { recordingId: recordingId });
    const checkedMaxBytes = requestedMaxBytes !== undefined
        && Number.isSafeInteger(requestedMaxBytes)
        && requestedMaxBytes > 0
        ? requestedMaxBytes
        : DEFAULT_TRANSCRIPT_MAX_BYTES;
    check("fs.write", { path: path, max_bytes: checkedMaxBytes });

    const id = requireRecordingId(recordingId);
    const destination = requirePath(path);
    const maxBytes = requireMaxBytes(requestedMaxBytes);
    const format: TranscriptFormat = requireTranscriptFormat(requestedFormat);

    const entries = decodeTranscriptResponse(fathomGet("/recordings/" + id.toString() + "/transcript"));
    const formatted = formatTranscript(entries, format);
    const bytes = new TextEncoder().encode(formatted);
    if (bytes.length > maxBytes) {
        throw transcriptTooLarge(bytes.length, maxBytes);
    }
    write(destination, bytes);
    return {
        path: destination,
        format: format,
        bytes: bytes.length,
        entries: entries.length,
        speakers: distinctSpeakers(entries),
    };
}

/**
 * Fetch the AI-generated Markdown summary for a recording, or `null` when Fathom has no summary for it.
 * @param recordingId Positive integer Fathom `recording_id`.
 * @returns The summary template name and Markdown content, or `null` when absent.
 * @capability fathom.ai/getSummary { recordingId: number }
 */
export function getSummary(recordingId: number): MeetingSummary | null {
    check("fathom.ai/getSummary", { recordingId: recordingId });
    const id = requireRecordingId(recordingId);
    return decodeSummaryResponse(fathomGet("/recordings/" + id.toString() + "/summary"));
}

/**
 * List one cursor-paginated page of Fathom teams accessible to the API key.
 * @param options Optional pagination cursor.
 * @returns One page of teams.
 * @capability fathom.ai/listTeams {}
 */
export function listTeams(options: Readonly<ListTeamsOptions> = {}): TeamPage {
    const { cursor } = options;
    check("fathom.ai/listTeams", {});
    const query = buildCursorQuery(cursor);
    const path = query.length > 0 ? "/teams?" + query : "/teams";
    return decodeTeamPage(fathomGet(path));
}

/**
 * List one cursor-paginated page of team members, optionally filtered by team name.
 * @param options Optional `team` name and pagination `cursor`.
 * @returns One page of team members.
 * @capability fathom.ai/listTeamMembers { team: string }
 */
export function listTeamMembers(options: Readonly<ListTeamMembersOptions> = {}): TeamMemberPage {
    const { cursor, team } = options;
    const teamFilter = team !== undefined ? team.trim() : "";
    check("fathom.ai/listTeamMembers", { team: teamFilter });
    const validatedTeam = optionalNonEmpty(team, "team");
    const query = buildCursorQuery(cursor, validatedTeam !== null ? "team" : null, validatedTeam);
    const path = query.length > 0 ? "/team_members?" + query : "/team_members";
    return decodeTeamMemberPage(fathomGet(path));
}

/**
 * List one cursor-paginated page of configured Fathom meeting types.
 * @param options Optional pagination cursor.
 * @returns One page of meeting types.
 * @capability fathom.ai/listMeetingTypes {}
 */
export function listMeetingTypes(options: Readonly<ListMeetingTypesOptions> = {}): MeetingTypePage {
    const { cursor } = options;
    check("fathom.ai/listMeetingTypes", {});
    const query = buildCursorQuery(cursor);
    const path = query.length > 0 ? "/meeting_types?" + query : "/meeting_types";
    return decodeMeetingTypePage(fathomGet(path));
}

function fathomGet(path: string): string {
    const apiKey = secrets.get("FATHOM_API_KEY");
    if (apiKey === undefined || apiKey.trim().length === 0) {
        throw missingCredentials();
    }
    const headers = new Map<string, string>();
    headers.set("X-Api-Key", apiKey);
    headers.set("Accept", "application/json");
    const response: Response = get(API + path, headers);
    if (!response.ok) {
        throw fathomHttpError(response.status, response.body, response.headers.get("retry-after") ?? null);
    }
    return response.body;
}
