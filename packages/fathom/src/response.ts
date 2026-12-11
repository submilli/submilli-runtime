// Strict JSON response decoders and HTTP error mapping for @submilli/fathom.

import { FathomError, invalidResponse } from "./errors";
import {
    ActionItem,
    ActionItemAssignee,
    CalendarInvitee,
    CrmCompany,
    CrmContact,
    CrmDeal,
    CrmMatches,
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
} from "./types";

interface WireSpeaker {
    display_name?: string | null;
    matched_calendar_invitee_email?: string | null;
}

interface WireTranscriptEntry {
    speaker?: WireSpeaker | null;
    text?: string | null;
    timestamp?: string | null;
}

interface WireTranscriptResponse {
    transcript?: WireTranscriptEntry[] | null;
}

interface WireSummary {
    template_name?: string | null;
    markdown_formatted?: string | null;
}

interface WireSummaryResponse {
    summary?: WireSummary | null;
}

interface WireAssignee {
    name?: string | null;
    email?: string | null;
    email_domain?: string | null;
    team?: string | null;
}

interface WireActionItem {
    description?: string | null;
    user_generated?: boolean | null;
    completed?: boolean | null;
    recording_timestamp?: string | null;
    recording_playback_url?: string | null;
    assignee?: WireAssignee | null;
}

interface WireInvitee {
    name?: string | null;
    email?: string | null;
    email_domain?: string | null;
    is_external?: boolean | null;
    matched_speaker_display_name?: string | null;
}

interface WireRecordedBy {
    name?: string | null;
    email?: string | null;
    email_domain?: string | null;
    team?: string | null;
}

interface WireCrmContact {
    name?: string | null;
    email?: string | null;
    record_url?: string | null;
}

interface WireCrmCompany {
    name?: string | null;
    record_url?: string | null;
}

interface WireCrmDeal {
    name?: string | null;
    amount?: number | null;
    record_url?: string | null;
}

interface WireCrmMatches {
    contacts?: WireCrmContact[] | null;
    companies?: WireCrmCompany[] | null;
    deals?: WireCrmDeal[] | null;
    error?: string | null;
}

interface WireMeeting {
    recording_id?: number | null;
    title?: string | null;
    meeting_title?: string | null;
    meeting_type?: string | null;
    url?: string | null;
    meeting_url?: string | null;
    share_url?: string | null;
    created_at?: string | null;
    scheduled_start_time?: string | null;
    scheduled_end_time?: string | null;
    recording_start_time?: string | null;
    recording_end_time?: string | null;
    calendar_invitees_domains_type?: string | null;
    shared_with?: string | null;
    transcript_language?: string | null;
    recorded_by?: WireRecordedBy | null;
    calendar_invitees?: WireInvitee[] | null;
    default_summary?: WireSummary | null;
    action_items?: WireActionItem[] | null;
    crm_matches?: WireCrmMatches | null;
    transcript?: WireTranscriptEntry[] | null;
}

interface WireTeam {
    name?: string | null;
    created_at?: string | null;
}

interface WireTeamMember {
    name?: string | null;
    email?: string | null;
    created_at?: string | null;
}

interface WireMeetingType {
    name?: string | null;
    status?: string | null;
    created_at?: string | null;
}

interface WirePage<T> {
    items?: T[] | null;
    limit?: number | null;
    next_cursor?: string | null;
}

/**
 * Decode `GET /meetings` page JSON.
 * @param body Raw HTTP response JSON.
 * @returns Typed meeting page.
 */
export function decodeMeetingPage(body: string): MeetingPage {
    try {
        const page = parseObject(body, "meetings response") as WirePage<WireMeeting>;
        const rawItems = requireArray(page.items, "meetings response items");
        const items: Meeting[] = [];
        for (const raw of rawItems) {
            items.push(decodeMeeting(raw));
        }
        return {
            items: items,
            limit: readOptionalLimit(page.limit),
            nextCursor: readOptionalCursor(page.next_cursor),
        };
    } catch (cause) {
        if (cause instanceof FathomError) throw cause;
        throw invalidResponse("Fathom returned an invalid meetings response");
    }
}

/**
 * Decode `GET /recordings/{id}/transcript` JSON.
 * @param body Raw HTTP response JSON.
 * @returns Typed chronological transcript entries.
 */
export function decodeTranscriptResponse(body: string): TranscriptEntry[] {
    try {
        const parsed = parseObject(body, "transcript response") as WireTranscriptResponse;
        const rawEntries = requireArray(parsed.transcript, "transcript array");
        return decodeTranscriptEntries(rawEntries);
    } catch (cause) {
        if (cause instanceof FathomError) throw cause;
        throw invalidResponse("Fathom returned an invalid transcript response");
    }
}

/**
 * Decode `GET /recordings/{id}/summary` JSON.
 * @param body Raw HTTP response JSON.
 * @returns Typed meeting summary, or null when Fathom has no summary for the recording.
 */
export function decodeSummaryResponse(body: string): MeetingSummary | null {
    try {
        const parsed = parseObject(body, "summary response") as WireSummaryResponse;
        if (parsed.summary === undefined) {
            throw invalidResponse("Fathom summary response is missing the summary field");
        }
        if (parsed.summary === null) return null;
        if (!isPlainObject(parsed.summary)) {
            throw invalidResponse("Fathom summary field must be an object or null");
        }
        return decodeSummary(parsed.summary);
    } catch (cause) {
        if (cause instanceof FathomError) throw cause;
        throw invalidResponse("Fathom returned an invalid summary response");
    }
}

/**
 * Decode `GET /teams` page JSON.
 * @param body Raw HTTP response JSON.
 * @returns Typed team page.
 */
export function decodeTeamPage(body: string): TeamPage {
    try {
        const page = parseObject(body, "teams response") as WirePage<WireTeam>;
        const rawItems = requireArray(page.items, "teams response items");
        const items: Team[] = [];
        for (const raw of rawItems) {
            if (!isPlainObject(raw)) {
                throw invalidResponse("Fathom team item must be an object");
            }
            const name = requireString(raw.name, "team.name");
            items.push({
                name: name,
                createdAt: readOptionalString(raw.created_at),
            });
        }
        return {
            items: items,
            limit: readOptionalLimit(page.limit),
            nextCursor: readOptionalCursor(page.next_cursor),
        };
    } catch (cause) {
        if (cause instanceof FathomError) throw cause;
        throw invalidResponse("Fathom returned an invalid teams response");
    }
}

/**
 * Decode `GET /team_members` page JSON.
 * @param body Raw HTTP response JSON.
 * @returns Typed team member page.
 */
export function decodeTeamMemberPage(body: string): TeamMemberPage {
    try {
        const page = parseObject(body, "team_members response") as WirePage<WireTeamMember>;
        const rawItems = requireArray(page.items, "team_members response items");
        const items: TeamMember[] = [];
        for (const raw of rawItems) {
            if (!isPlainObject(raw)) {
                throw invalidResponse("Fathom team member item must be an object");
            }
            const email = requireString(raw.email, "team_member.email");
            items.push({
                name: readOptionalString(raw.name),
                email: email,
                createdAt: readOptionalString(raw.created_at),
            });
        }
        return {
            items: items,
            limit: readOptionalLimit(page.limit),
            nextCursor: readOptionalCursor(page.next_cursor),
        };
    } catch (cause) {
        if (cause instanceof FathomError) throw cause;
        throw invalidResponse("Fathom returned an invalid team members response");
    }
}

/**
 * Decode `GET /meeting_types` page JSON.
 * @param body Raw HTTP response JSON.
 * @returns Typed meeting type page.
 */
export function decodeMeetingTypePage(body: string): MeetingTypePage {
    try {
        const page = parseObject(body, "meeting_types response") as WirePage<WireMeetingType>;
        const rawItems = requireArray(page.items, "meeting_types response items");
        const items: MeetingType[] = [];
        for (const raw of rawItems) {
            if (!isPlainObject(raw)) {
                throw invalidResponse("Fathom meeting type item must be an object");
            }
            const name = requireString(raw.name, "meeting_type.name");
            items.push({
                name: name,
                status: readOptionalString(raw.status),
                createdAt: readOptionalString(raw.created_at),
            });
        }
        return {
            items: items,
            limit: readOptionalLimit(page.limit),
            nextCursor: readOptionalCursor(page.next_cursor),
        };
    } catch (cause) {
        if (cause instanceof FathomError) throw cause;
        throw invalidResponse("Fathom returned an invalid meeting types response");
    }
}

/**
 * Map a failed HTTP status, response body, and Retry-After header to `FathomError`.
 * @param status Non-2xx HTTP status code.
 * @param body Raw response body text.
 * @param retryAfterHeader Raw `Retry-After` header value, or null.
 * @returns Structured `FathomError`.
 */
export function fathomHttpError(
    status: number,
    body: string,
    retryAfterHeader: string | null = null,
): FathomError {
    let code = "http_error";
    if (status === 400 || status === 422) code = "invalid_request";
    else if (status === 401) code = "unauthorized";
    else if (status === 403) code = "forbidden";
    else if (status === 404) code = "not_found";
    else if (status === 429) code = "rate_limited";

    const retryable = status === 429 || status === 502 || status === 503 || status === 504;
    const retryAfter = parseRetryAfter(retryAfterHeader);
    const extracted = extractErrorDetails(body);
    const message = extracted.providerMessage !== null
        ? "Fathom API error (HTTP " + status.toString() + "): " + extracted.providerMessage
        : "Fathom API request failed with HTTP " + status.toString();

    return new FathomError(code, message, status, retryable, retryAfter, extracted.details);
}

function decodeMeeting(raw: WireMeeting): Meeting {
    if (!isPlainObject(raw)) {
        throw invalidResponse("Fathom meeting item must be an object");
    }
    const recordingId = raw.recording_id;
    if (typeof recordingId !== "number" || !Number.isSafeInteger(recordingId) || recordingId <= 0) {
        throw invalidResponse("Fathom meeting is missing a valid positive recording_id");
    }
    const title = requireString(raw.title, "meeting.title");
    const url = requireString(raw.url, "meeting.url");
    const createdAt = requireString(raw.created_at, "meeting.created_at");

    const invitees: CalendarInvitee[] = [];
    if (raw.calendar_invitees !== undefined && raw.calendar_invitees !== null) {
        if (!Array.isArray(raw.calendar_invitees)) {
            throw invalidResponse("Fathom meeting calendar_invitees must be an array");
        }
        for (const inv of raw.calendar_invitees) {
            if (!isPlainObject(inv)) {
                throw invalidResponse("Fathom calendar_invitees item must be an object");
            }
            invitees.push({
                name: readOptionalString(inv.name),
                email: readOptionalString(inv.email),
                emailDomain: readOptionalString(inv.email_domain),
                isExternal: inv.is_external === true,
                matchedSpeakerDisplayName: readOptionalString(inv.matched_speaker_display_name),
            });
        }
    }

    let recordedBy: RecordedBy | null = null;
    if (raw.recorded_by !== undefined && raw.recorded_by !== null) {
        if (!isPlainObject(raw.recorded_by)) {
            throw invalidResponse("Fathom meeting recorded_by must be an object");
        }
        recordedBy = {
            name: readOptionalString(raw.recorded_by.name),
            email: readOptionalString(raw.recorded_by.email),
            emailDomain: readOptionalString(raw.recorded_by.email_domain),
            team: readOptionalString(raw.recorded_by.team),
        };
    }

    let defaultSummary: MeetingSummary | null = null;
    if (raw.default_summary !== undefined && raw.default_summary !== null) {
        if (!isPlainObject(raw.default_summary)) {
            throw invalidResponse("Fathom meeting default_summary must be an object");
        }
        defaultSummary = decodeSummary(raw.default_summary);
    }

    let actionItems: ActionItem[] | null = null;
    if (raw.action_items !== undefined && raw.action_items !== null) {
        if (!Array.isArray(raw.action_items)) {
            throw invalidResponse("Fathom meeting action_items must be an array");
        }
        actionItems = [];
        for (const item of raw.action_items) {
            actionItems.push(decodeActionItem(item));
        }
    }

    let crmMatches: CrmMatches | null = null;
    if (raw.crm_matches !== undefined && raw.crm_matches !== null) {
        if (!isPlainObject(raw.crm_matches)) {
            throw invalidResponse("Fathom meeting crm_matches must be an object");
        }
        crmMatches = decodeCrmMatches(raw.crm_matches);
    }

    let transcript: TranscriptEntry[] | null = null;
    if (raw.transcript !== undefined && raw.transcript !== null) {
        if (!Array.isArray(raw.transcript)) {
            throw invalidResponse("Fathom meeting transcript must be an array");
        }
        transcript = decodeTranscriptEntries(raw.transcript);
    }

    return {
        recordingId: recordingId,
        title: title,
        meetingTitle: readOptionalString(raw.meeting_title),
        meetingType: readOptionalString(raw.meeting_type),
        url: url,
        meetingUrl: readOptionalString(raw.meeting_url),
        shareUrl: readOptionalString(raw.share_url),
        createdAt: createdAt,
        scheduledStartTime: readOptionalString(raw.scheduled_start_time),
        scheduledEndTime: readOptionalString(raw.scheduled_end_time),
        recordingStartTime: readOptionalString(raw.recording_start_time),
        recordingEndTime: readOptionalString(raw.recording_end_time),
        calendarInviteesDomainsType: readOptionalString(raw.calendar_invitees_domains_type),
        sharedWith: readOptionalString(raw.shared_with),
        transcriptLanguage: readOptionalString(raw.transcript_language),
        recordedBy: recordedBy,
        calendarInvitees: invitees,
        defaultSummary: defaultSummary,
        actionItems: actionItems,
        crmMatches: crmMatches,
        transcript: transcript,
    };
}

function decodeSummary(raw: WireSummary): MeetingSummary {
    return {
        templateName: readOptionalString(raw.template_name),
        markdownFormatted: readOptionalString(raw.markdown_formatted),
    };
}

function decodeActionItem(raw: WireActionItem): ActionItem {
    if (!isPlainObject(raw)) {
        throw invalidResponse("Fathom action item must be an object");
    }
    const description = requireString(raw.description, "action_item.description");
    let assignee: ActionItemAssignee | null = null;
    if (raw.assignee !== undefined && raw.assignee !== null) {
        if (!isPlainObject(raw.assignee)) {
            throw invalidResponse("Fathom action_item.assignee must be an object");
        }
        assignee = {
            name: readOptionalString(raw.assignee.name),
            email: readOptionalString(raw.assignee.email),
            emailDomain: readOptionalString(raw.assignee.email_domain),
            team: readOptionalString(raw.assignee.team),
        };
    }
    return {
        description: description,
        userGenerated: raw.user_generated === true,
        completed: raw.completed === true,
        recordingTimestamp: readOptionalString(raw.recording_timestamp),
        recordingPlaybackUrl: readOptionalString(raw.recording_playback_url),
        assignee: assignee,
    };
}

function decodeCrmMatches(raw: WireCrmMatches): CrmMatches {
    const contacts: CrmContact[] = [];
    if (raw.contacts !== undefined && raw.contacts !== null) {
        if (!Array.isArray(raw.contacts)) throw invalidResponse("Fathom crm_matches.contacts must be an array");
        for (const c of raw.contacts) {
            if (!isPlainObject(c)) {
                throw invalidResponse("Fathom crm_matches contact must be an object");
            }
            contacts.push({
                name: readOptionalString(c.name),
                email: readOptionalString(c.email),
                recordUrl: readOptionalString(c.record_url),
            });
        }
    }
    const companies: CrmCompany[] = [];
    if (raw.companies !== undefined && raw.companies !== null) {
        if (!Array.isArray(raw.companies)) throw invalidResponse("Fathom crm_matches.companies must be an array");
        for (const c of raw.companies) {
            if (!isPlainObject(c)) {
                throw invalidResponse("Fathom crm_matches company must be an object");
            }
            companies.push({
                name: readOptionalString(c.name),
                recordUrl: readOptionalString(c.record_url),
            });
        }
    }
    const deals: CrmDeal[] = [];
    if (raw.deals !== undefined && raw.deals !== null) {
        if (!Array.isArray(raw.deals)) throw invalidResponse("Fathom crm_matches.deals must be an array");
        for (const d of raw.deals) {
            if (!isPlainObject(d)) {
                throw invalidResponse("Fathom crm_matches deal must be an object");
            }
            let amount: number | null = null;
            if (d.amount !== undefined && d.amount !== null) {
                if (typeof d.amount !== "number" || !Number.isFinite(d.amount)) {
                    throw invalidResponse("Fathom crm_matches deal.amount must be a finite number");
                }
                amount = d.amount;
            }
            deals.push({
                name: readOptionalString(d.name),
                amount: amount,
                recordUrl: readOptionalString(d.record_url),
            });
        }
    }
    return {
        contacts: contacts,
        companies: companies,
        deals: deals,
        error: readOptionalString(raw.error),
    };
}

function decodeTranscriptEntries(rawEntries: WireTranscriptEntry[]): TranscriptEntry[] {
    const entries: TranscriptEntry[] = [];
    for (const raw of rawEntries) {
        if (!isPlainObject(raw)) {
            throw invalidResponse("Fathom transcript entry must be an object");
        }
        const text = requireString(raw.text, "transcript.text");
        const timestamp = readOptionalString(raw.timestamp) ?? "";
        let displayName = "";
        let email: string | null = null;
        if (raw.speaker !== undefined && raw.speaker !== null) {
            if (!isPlainObject(raw.speaker)) {
                throw invalidResponse("Fathom transcript entry speaker must be an object");
            }
            displayName = readOptionalString(raw.speaker.display_name) ?? "";
            email = readOptionalString(raw.speaker.matched_calendar_invitee_email);
        }
        entries.push({
            speaker: {
                displayName: displayName,
                matchedCalendarInviteeEmail: email,
            },
            text: text,
            timestamp: timestamp,
        });
    }
    return entries;
}

function extractErrorDetails(body: string): { providerMessage: string | null; details: string[] } {
    const details: string[] = [];
    let parsed: unknown;
    try {
        parsed = JSON.parse(body);
    } catch (cause) {
        return { providerMessage: null, details: details };
    }
    if (!isPlainObject(parsed)) {
        return { providerMessage: null, details: details };
    }
    const obj = parsed as { [key: string]: unknown };
    const nestedError = isPlainObject(obj["error"]) ? (obj["error"] as { [key: string]: unknown }) : null;
    let providerMessage = readNonEmptyString(obj["message"]) ?? readNonEmptyString(obj["error"]);
    if (providerMessage === null && nestedError !== null) {
        providerMessage = readNonEmptyString(nestedError["message"]);
    }
    const rawErrors = obj["errors"] !== undefined ? obj["errors"] : (nestedError !== null ? nestedError["errors"] : undefined);
    if (Array.isArray(rawErrors)) {
        for (const entry of rawErrors as unknown[]) {
            appendErrorArrayEntry(details, entry);
        }
    } else if (isPlainObject(rawErrors)) {
        const record = rawErrors as { [key: string]: unknown };
        for (const key of Object.keys(record)) {
            appendFieldErrors(details, key, record[key]);
        }
    }
    return { providerMessage: providerMessage, details: details };
}

function appendErrorArrayEntry(details: string[], entry: unknown): void {
    const text = readNonEmptyString(entry);
    if (text !== null) {
        details.push(text);
        return;
    }
    if (!isPlainObject(entry)) return;
    const item = entry as { [key: string]: unknown };
    const message = readNonEmptyString(item["message"]) ?? readNonEmptyString(item["detail"]);
    if (message === null) return;
    const field = readNonEmptyString(item["field"]) ?? readNonEmptyString(item["path"]);
    details.push(field !== null ? field + ": " + message : message);
}

function appendFieldErrors(details: string[], key: string, value: unknown): void {
    const single = readNonEmptyString(value);
    if (single !== null) {
        details.push(key + ": " + single);
    } else if (Array.isArray(value)) {
        for (const item of value as unknown[]) {
            const text = readNonEmptyString(item);
            if (text !== null) details.push(key + ": " + text);
        }
    }
}

function readNonEmptyString(value: unknown): string | null {
    if (typeof value !== "string") return null;
    const trimmed = value.trim();
    return trimmed.length > 0 ? trimmed : null;
}

function isPlainObject(value: unknown): boolean {
    return value !== null && typeof value === "object" && !Array.isArray(value);
}

function parseObject(body: string, label: string): unknown {
    let parsed: unknown;
    try {
        parsed = JSON.parse(body);
    } catch (cause) {
        throw invalidResponse("Fathom returned invalid JSON for " + label);
    }
    if (!isPlainObject(parsed)) {
        throw invalidResponse("Fathom returned a non-object JSON payload for " + label);
    }
    return parsed;
}

function requireArray<T>(value: T[] | null | undefined, label: string): T[] {
    if (!Array.isArray(value)) {
        throw invalidResponse("Fathom response is missing array field " + label);
    }
    return value;
}

function requireString(value: string | null | undefined, label: string): string {
    if (typeof value !== "string") {
        throw invalidResponse("Fathom response is missing string field " + label);
    }
    return value;
}

function readOptionalString(value: string | null | undefined): string | null {
    if (value === undefined || value === null) return null;
    if (typeof value !== "string") throw invalidResponse("Expected string or null in Fathom response");
    return value;
}

function readOptionalLimit(value: number | null | undefined): number | null {
    if (value === undefined || value === null) return null;
    if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) {
        throw invalidResponse("Fathom response limit must be a non-negative integer");
    }
    return value;
}

function readOptionalCursor(value: string | null | undefined): string | null {
    if (value === undefined || value === null) return null;
    if (typeof value !== "string") throw invalidResponse("Fathom response next_cursor must be a string or null");
    if (value.trim().length === 0) return null;
    return value;
}

function parseRetryAfter(value: string | null): number | null {
    if (value === null) return null;
    const trimmed = value.trim();
    if (!/^\d+$/.test(trimmed)) return null;
    const seconds = Number(trimmed);
    return Number.isSafeInteger(seconds) ? seconds : null;
}
