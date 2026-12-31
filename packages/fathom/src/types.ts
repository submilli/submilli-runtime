// Public types for @submilli/fathom. Concrete types only (no `any`).

/** Filter meetings by whether calendar invitees include external domains. */
export type InviteeDomainFilter = "all" | "only_internal" | "one_or_more_external";

/** Output format for formatted transcripts written to workspace files or text. */
export type TranscriptFormat = "markdown" | "text" | "json";

/** Filter and pagination controls for `listMeetings`. */
export interface ListMeetingsOptions {
    /** Opaque continuation cursor from a previous page's `nextCursor`. */
    cursor?: string;
    /** Return meetings created after this RFC 3339 timestamp (with timezone). */
    createdAfter?: string;
    /** Return meetings created before this RFC 3339 timestamp (with timezone). */
    createdBefore?: string;
    /** Filter by email addresses of users who recorded the meetings. */
    recordedBy?: readonly string[];
    /** Filter by one or more Fathom team names. */
    teams?: readonly string[];
    /** Filter by calendar invitee email addresses. */
    calendarInvitees?: readonly string[];
    /** Filter by company email domains of calendar invitees (e.g. `acme.com`). */
    calendarInviteesDomains?: readonly string[];
    /** Filter by internal vs external calendar invitees. */
    calendarInviteesDomainsType?: InviteeDomainFilter;
    /** Filter by meeting type name (discoverable via `listMeetingTypes`). */
    meetingType?: string;
    /** Include the AI summary for each meeting inline. */
    includeSummary?: boolean;
    /** Include the full verbatim transcript for each meeting inline. */
    includeTranscript?: boolean;
    /** Include extracted action items for each meeting inline. */
    includeActionItems?: boolean;
    /** Include linked CRM matches for each meeting inline. */
    includeCrmMatches?: boolean;
}

/** Options for `downloadTranscript`. */
export interface DownloadTranscriptOptions {
    /** Output format written to the file: `"markdown"` (default), `"text"`, or `"json"`. */
    format?: TranscriptFormat;
    /** Maximum UTF-8 bytes allowed to be written. Defaults to 10 MiB; hard ceiling 50 MiB. */
    maxBytes?: number;
}

/** Compact summary returned by `downloadTranscript` so transcript bytes stay out of model context. */
export interface DownloadTranscriptResult {
    /** Destination VFS path written. */
    path: string;
    /** Format written (`"markdown"`, `"text"`, or `"json"`). */
    format: TranscriptFormat;
    /** UTF-8 byte length written to the file. */
    bytes: number;
    /** Number of transcript utterances written. */
    entries: number;
    /** Distinct speaker display names observed in order of first appearance. */
    speakers: string[];
}

/** Options for `listTeams`. */
export interface ListTeamsOptions {
    /** Opaque continuation cursor from a previous page's `nextCursor`. */
    cursor?: string;
}

/** Options for `listTeamMembers`. */
export interface ListTeamMembersOptions {
    /** Opaque continuation cursor from a previous page's `nextCursor`. */
    cursor?: string;
    /** Optional team name filter. */
    team?: string;
}

/** Options for `listMeetingTypes`. */
export interface ListMeetingTypesOptions {
    /** Opaque continuation cursor from a previous page's `nextCursor`. */
    cursor?: string;
}

/** Speaker attribution for one transcript utterance. */
export interface TranscriptSpeaker {
    /** Speaker display name shown in Fathom. */
    displayName: string;
    /** Matched calendar invitee email address, or null if unmatched. */
    matchedCalendarInviteeEmail: string | null;
}

/** One spoken utterance in a Fathom meeting transcript. */
export interface TranscriptEntry {
    /** Speaker attribution for this utterance. */
    speaker: TranscriptSpeaker;
    /** Spoken text of this utterance. */
    text: string;
    /** Recording offset timestamp such as `"00:05:32"`. */
    timestamp: string;
}

/** AI-generated meeting summary. */
export interface MeetingSummary {
    /** Summary template name (for example `"general"`), or null. */
    templateName: string | null;
    /** Markdown-formatted summary body, or null. */
    markdownFormatted: string | null;
}

/** Assignee on a meeting action item. */
export interface ActionItemAssignee {
    /** Assignee display name, or null. */
    name: string | null;
    /** Assignee email address, or null. */
    email: string | null;
    /** Assignee email domain, or null. */
    emailDomain: string | null;
    /** Assignee Fathom team name, or null. */
    team: string | null;
}

/** One action item extracted from a meeting. */
export interface ActionItem {
    /** Action item text description. */
    description: string;
    /** True when manually created by a user rather than AI-extracted. */
    userGenerated: boolean;
    /** True when marked completed in Fathom. */
    completed: boolean;
    /** Recording offset timestamp (for example `"00:10:45"`), or null. */
    recordingTimestamp: string | null;
    /** Deep link to the recording playback offset, or null. */
    recordingPlaybackUrl: string | null;
    /** Assigned owner, or null when unassigned. */
    assignee: ActionItemAssignee | null;
}

/** One calendar invitee recorded on a meeting. */
export interface CalendarInvitee {
    /** Invitee display name, or null. */
    name: string | null;
    /** Invitee email address, or null. */
    email: string | null;
    /** Invitee email domain, or null. */
    emailDomain: string | null;
    /** True when the invitee is external to the recorder's organization. */
    isExternal: boolean;
    /** Matched transcript speaker display name, or null. */
    matchedSpeakerDisplayName: string | null;
}

/** User who recorded a meeting. */
export interface RecordedBy {
    /** Recorder display name, or null. */
    name: string | null;
    /** Recorder email address, or null. */
    email: string | null;
    /** Recorder email domain, or null. */
    emailDomain: string | null;
    /** Recorder Fathom team name, or null. */
    team: string | null;
}

/** Linked CRM contact record. */
export interface CrmContact {
    /** Contact display name, or null. */
    name: string | null;
    /** Contact email address, or null. */
    email: string | null;
    /** URL of the CRM contact record, or null. */
    recordUrl: string | null;
}

/** Linked CRM company record. */
export interface CrmCompany {
    /** Company name, or null. */
    name: string | null;
    /** URL of the CRM company record, or null. */
    recordUrl: string | null;
}

/** Linked CRM deal record. */
export interface CrmDeal {
    /** Deal name, or null. */
    name: string | null;
    /** Deal monetary amount, or null. */
    amount: number | null;
    /** URL of the CRM deal record, or null. */
    recordUrl: string | null;
}

/** Linked CRM matches associated with a meeting. */
export interface CrmMatches {
    /** Matched CRM contacts. */
    contacts: CrmContact[];
    /** Matched CRM companies. */
    companies: CrmCompany[];
    /** Matched CRM deals. */
    deals: CrmDeal[];
    /** Provider error message if CRM lookup failed, or null. */
    error: string | null;
}

/** One meeting returned by `listMeetings`. */
export interface Meeting {
    /** Unique positive integer Fathom recording ID. */
    recordingId: number;
    /** Display title of the recording in Fathom. */
    title: string;
    /** Calendar meeting title, or null. */
    meetingTitle: string | null;
    /** Configured Fathom meeting type name, or null. */
    meetingType: string | null;
    /** Fathom recording URL. */
    url: string;
    /** Video conferencing meeting URL (Zoom, Meet, Teams), or null. */
    meetingUrl: string | null;
    /** Fathom public or team share URL, or null. */
    shareUrl: string | null;
    /** ISO 8601 creation timestamp. */
    createdAt: string;
    /** Scheduled meeting start timestamp, or null. */
    scheduledStartTime: string | null;
    /** Scheduled meeting end timestamp, or null. */
    scheduledEndTime: string | null;
    /** Actual recording start timestamp, or null. */
    recordingStartTime: string | null;
    /** Actual recording end timestamp, or null. */
    recordingEndTime: string | null;
    /** Invitee domain classification (for example `"one_or_more_external"`), or null. */
    calendarInviteesDomainsType: string | null;
    /** Sharing scope (for example `"single_team"`), or null. */
    sharedWith: string | null;
    /** Detected transcript language code (for example `"en"`), or null. */
    transcriptLanguage: string | null;
    /** User who recorded the meeting, or null. */
    recordedBy: RecordedBy | null;
    /** Calendar invitees on the meeting. */
    calendarInvitees: CalendarInvitee[];
    /** Inline AI summary when requested, or null. */
    defaultSummary: MeetingSummary | null;
    /** Inline action items when requested, or null. */
    actionItems: ActionItem[] | null;
    /** Inline CRM matches when requested, or null. */
    crmMatches: CrmMatches | null;
    /** Inline verbatim transcript entries when requested, or null. */
    transcript: TranscriptEntry[] | null;
}

/** One page of meetings returned by `listMeetings`. */
export interface MeetingPage {
    /** Meetings on this page. */
    items: Meeting[];
    /** Provider page size limit, or null. */
    limit: number | null;
    /** Opaque cursor for the next page, or null when no more pages remain. */
    nextCursor: string | null;
}

/** One Fathom team returned by `listTeams`. */
export interface Team {
    /** Team name. */
    name: string;
    /** ISO 8601 team creation timestamp, or null. */
    createdAt: string | null;
}

/** One page of teams returned by `listTeams`. */
export interface TeamPage {
    /** Teams on this page. */
    items: Team[];
    /** Provider page size limit, or null. */
    limit: number | null;
    /** Opaque cursor for the next page, or null when no more pages remain. */
    nextCursor: string | null;
}

/** One Fathom team member returned by `listTeamMembers`. */
export interface TeamMember {
    /** Member display name, or null. */
    name: string | null;
    /** Member email address. */
    email: string;
    /** ISO 8601 creation timestamp, or null. */
    createdAt: string | null;
}

/** One page of team members returned by `listTeamMembers`. */
export interface TeamMemberPage {
    /** Team members on this page. */
    items: TeamMember[];
    /** Provider page size limit, or null. */
    limit: number | null;
    /** Opaque cursor for the next page, or null when no more pages remain. */
    nextCursor: string | null;
}

/** One Fathom meeting type returned by `listMeetingTypes`. */
export interface MeetingType {
    /** Meeting type name. */
    name: string;
    /** Meeting type status (for example `"active"`), or null. */
    status: string | null;
    /** ISO 8601 creation timestamp, or null. */
    createdAt: string | null;
}

/** One page of meeting types returned by `listMeetingTypes`. */
export interface MeetingTypePage {
    /** Meeting types on this page. */
    items: MeetingType[];
    /** Provider page size limit, or null. */
    limit: number | null;
    /** Opaque cursor for the next page, or null when no more pages remain. */
    nextCursor: string | null;
}
