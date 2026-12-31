import { get, post, delete as del, Response } from "submilli:http";
import { decodeComponent, encodeComponent, encodeQuery } from "submilli:url";
import { exists, read, stat, write } from "submilli:fs";
import secrets from "submilli:secrets";
import { check } from "submilli:security";

const API = "https://gmail.googleapis.com/gmail/v1/users/me";
const BATCH_API = "https://gmail.googleapis.com/batch/gmail/v1";
const THREAD_PATH_PREFIX = "/gmail/v1/users/me/threads/";
// Gmail caps per-user concurrency and quota (250 units/s; threads.get costs 10 units).
// 20 keeps the default page size (20) in one batch without tripping concurrent-request 429s.
const BATCH_SIZE = 20;
const MAX_BODY_BYTES = 1048576;
const MAX_ATTACHMENT_BYTES = 10485760;
const DOWNLOAD_MAX_BYTES = 20000000;
// Gmail returns base64url; bound the encoded input before allocating decoded bytes.
const DOWNLOAD_MAX_ENCODED_LENGTH = Math.ceil(DOWNLOAD_MAX_BYTES / 3) * 4;
// Exactly one `@` between two runs of printable ASCII. A character outside that range can look
// like, or be dropped to leave, an address policy refuses, and a lone surrogate is encoded as
// U+FFFD, so the header would not carry the string the check read. The characters RFC 5322
// reserves for address syntax, `()<>[]:;\,"`, are left out: they would let the mail system read a
// list, a group, a comment or a quoted name where policy saw one address.
const BARE_ADDRESS = /^[!#-'*+\-.\/0-9=?A-Z^_`a-z{|}~]+@[!#-'*+\-.\/0-9=?A-Z^_`a-z{|}~]+$/;

// The dots that end a fully qualified domain. The address is the same mailbox without them.
const TRAILING_DOTS = /\.+$/;

// A line break, CRLF or LF, and the space or tab that makes it folding.
const FOLD = /\r?\n([ \t])/g;

// RFC 2047 §2 forbids ASCII whitespace and `?` inside encoded-text.
const ENCODED_WORD_FORBIDDEN = /[ \t\r\n?]/;

// RFC 2047 Q-encoding: every `=` must introduce a two-hex-digit byte escape.
const VALID_Q_ENCODING = /^(?:[^=]|=[0-9A-Fa-f]{2})*$/;

const BASE64_WORD_PREFIX = "=?UTF-8?B?";
const QUOTED_WORD_PREFIX = "=?UTF-8?Q?";

/** A Gmail API or message-construction error with stable fields. */
export class GmailError extends Error {
    code: string;
    status: number;

    constructor(code: string, message: string, status: number) {
        super(message);
        this.name = "GmailError";
        this.code = code;
        this.status = status;
    }
}

/** Token pagination for Gmail list methods. */
export interface PageOptions {
    /** Maximum items per page; clamped to the endpoint's allowed range. */
    limit?: number;
    /** Continuation token from a previous page's `nextPageToken`. */
    pageToken?: string;
}

/** Search options for Gmail threads. */
export interface SearchOptions {
    /** Maximum threads per page; clamped to 1-100, default 20. */
    limit?: number;
    /** Continuation token from a previous page's `nextPageToken`. */
    pageToken?: string;
    /** Include threads from Spam and Trash in the results. */
    includeSpamTrash?: boolean;
}

/** One page of values and an explicit continuation token. */
export interface Page<T> {
    /** Values on this page. */
    items: T[];
    /** Token for the next page; empty string when there are no more pages. */
    nextPageToken: string;
}

/** Authenticated Gmail account profile. */
export interface Profile {
    /** The account's email address. */
    emailAddress: string;
    /** Total number of messages in the mailbox. */
    messagesTotal: number;
    /** Total number of threads in the mailbox. */
    threadsTotal: number;
    /** Current mailbox history ID (opaque numeric string). */
    historyId: string;
}

/** A decoded RFC 5322 header. */
export interface Header {
    /** Header name, e.g. "From", "Subject". */
    name: string;
    /** Header value with RFC 2047 encoded-words already decoded. */
    value: string;
}

/** Metadata for one MIME attachment. */
export interface Attachment {
    /** MIME part ID within the message payload. */
    partId: string;
    /** Attachment body ID; pass to `downloadAttachment`. May be empty for inline parts. */
    attachmentId: string;
    /** Original filename; may be empty. */
    filename: string;
    /** MIME type, lowercased, e.g. "application/pdf". */
    mimeType: string;
    /** Attachment body size in bytes. */
    size: number;
}

/** Normalized Gmail message with decoded text/HTML bodies and attachment metadata. */
export interface Message {
    /** Immutable message ID. */
    id: string;
    /** ID of the thread the message belongs to. */
    threadId: string;
    /** IDs of labels applied to the message, e.g. "INBOX", "UNREAD". */
    labelIds: string[];
    /** Short plain-text excerpt of the message body. */
    snippet: string;
    /** Internal receive time as epoch milliseconds in a string; empty if unknown. */
    internalDate: string;
    /** Decoded RFC 5322 headers from the message payload. */
    headers: Header[];
    /** Concatenated decoded text/plain body parts; empty if none. */
    text: string;
    /** Concatenated decoded text/html body parts; empty if none. */
    html: string;
    /** Metadata for the message's attachments. */
    attachments: Attachment[];
}

/** A thread and its messages. */
export interface Thread {
    /** Immutable thread ID. */
    id: string;
    /** Mailbox history ID of the thread's last change (opaque numeric string). */
    historyId: string;
    /** Messages in the thread, oldest first. */
    messages: Message[];
}

/** A lightweight thread search result. */
export interface ThreadRef {
    /** Thread ID; pass to `getThread` for the full thread. */
    id: string;
    /** Decoded Subject header of the thread; empty when absent. */
    subject: string;
    /** Short plain-text excerpt of the thread; empty if not provided. */
    snippet: string;
    /** Mailbox history ID of the thread's last change; empty if not provided. */
    historyId: string;
}

/** A stored Gmail draft. */
export interface Draft {
    /** Draft ID; pass to `sendDraft` or `deleteDraft`. */
    id: string;
    /** The draft's message content. */
    message: Message;
}

/** A Gmail label. */
export interface Label {
    /** Label ID, e.g. "INBOX" or "Label_1"; use in `LabelChanges`. */
    id: string;
    /** Display name. */
    name: string;
    /** "system" or "user"; empty if not provided. */
    type: string;
    /** Message-list visibility: "show" or "hide"; empty if not provided. */
    messageListVisibility: string;
    /** Label-list visibility: "labelShow", "labelShowIfUnread", or "labelHide"; empty if not provided. */
    labelListVisibility: string;
}

/** A VFS file attached to outgoing mail. */
export interface OutgoingAttachment {
    /** VFS path of the file to attach. */
    path: string;
    /** Filename shown to recipients; defaults to the path's basename. */
    filename?: string;
    /** MIME type; defaults to "application/octet-stream". */
    mimeType?: string;
}

/** Input for a new email or draft. */
export interface EmailInput {
    /**
     * Recipient addresses, one bare address such as "dana@example.com" per entry; at least one is
     * required. Every address is checked and sent in lowercase, without a dot after the domain.
     */
    to: readonly string[];
    /** Message subject. */
    subject: string;
    /** Plain-text body. Combined text and HTML bodies must stay under 1 MiB. */
    text: string;
    /** Cc recipient addresses, one bare address per entry. */
    cc?: readonly string[];
    /** Bcc recipient addresses, one bare address per entry. */
    bcc?: readonly string[];
    /** HTML body, sent as a multipart/alternative alongside the text body. */
    html?: string;
    /** One bare address to send from, such as a send-as alias; defaults to the authenticated account. */
    from?: string;
    /** VFS files to attach; combined contents must stay under 10 MiB. */
    attachments?: readonly Readonly<OutgoingAttachment>[];
}

/** Input for a reply or reply draft. */
export interface ReplyInput {
    /** ID of the message being replied to; recipients, subject, and threading headers derive from it. */
    messageId: string;
    /** Plain-text body of the reply. */
    text: string;
    /** HTML body, sent as a multipart/alternative alongside the text body. */
    html?: string;
    /** Also address the original To and Cc recipients, not just the sender. */
    replyAll?: boolean;
    /** VFS files to attach; combined contents must stay under 10 MiB. */
    attachments?: readonly Readonly<OutgoingAttachment>[];
}

/** Labels added and removed in a modification. */
export interface LabelChanges {
    /** Label IDs to add. */
    addLabelIds?: readonly string[];
    /** Label IDs to remove. */
    removeLabelIds?: readonly string[];
}

/** A bounded unread-inbox triage result. */
export interface TriageResult {
    /** Unread inbox threads on this page. */
    threads: ThreadRef[];
    /** Token for the next page; empty string when there are no more pages. */
    nextPageToken: string;
}

/** The To and Cc addresses of a reply, as bare addresses. */
export interface ReplyRecipients {
    /** To addresses: the original Reply-To addresses, or From when there are none, then on reply-all the original To. */
    to: string[];
    /** Cc addresses: on reply-all, the original Cc addresses that are not already in `to`; otherwise empty. */
    cc: string[];
}

interface ApiProfile {
    emailAddress: string;
    messagesTotal: number;
    threadsTotal: number;
    historyId: string;
}

interface ApiHeader {
    name: string;
    value: string;
}

interface ApiBody {
    attachmentId?: string | null;
    size?: number | null;
    data?: string | null;
}

interface ApiPart {
    partId?: string | null;
    mimeType?: string | null;
    filename?: string | null;
    headers?: ApiHeader[] | null;
    body?: ApiBody | null;
    parts?: ApiChildPart[] | null;
}

interface ApiChildPart {
    partId?: string | null;
    mimeType?: string | null;
    filename?: string | null;
    headers?: ApiHeader[] | null;
    body?: ApiBody | null;
    parts?: ApiLeafPart[] | null;
}

interface ApiLeafPart {
    partId?: string | null;
    mimeType?: string | null;
    filename?: string | null;
    headers?: ApiHeader[] | null;
    body?: ApiBody | null;
}

interface ApiMessage {
    id: string;
    threadId: string;
    labelIds?: string[] | null;
    snippet?: string | null;
    internalDate?: string | null;
    payload?: ApiPart | null;
}

interface ApiThread {
    id: string;
    historyId?: string | null;
    messages?: ApiMessage[] | null;
    snippet?: string | null;
}

interface ApiThreadMetadata {
    id?: string | null;
    messages?: ApiMetadataMessage[] | null;
}

interface ApiMetadataMessage {
    payload?: ApiMetadataPayload | null;
}

interface ApiMetadataPayload {
    headers?: ApiHeader[] | null;
}

interface HeaderBodySplit {
    headers: string;
    body: string;
}

interface HttpStatusLine {
    status: number;
    statusText: string;
}

interface ApiDraft {
    id: string;
    message: ApiMessage;
}

interface ThreadListResponse {
    threads?: ApiThread[];
    nextPageToken?: string;
}

interface DraftListResponse {
    drafts?: ApiDraft[];
    nextPageToken?: string;
}

interface LabelListResponse {
    labels?: ApiLabel[];
}

interface ApiLabel {
    id: string;
    name: string;
    type?: string | null;
    messageListVisibility?: string | null;
    labelListVisibility?: string | null;
}

interface AttachmentResponse {
    data: string;
    size?: number;
}

interface RawMessageRequest {
    raw: string;
    threadId?: string;
}

interface DraftRequest {
    message: RawMessageRequest;
}

interface LabelModifyRequest {
    addLabelIds: string[];
    removeLabelIds: string[];
}

interface LabelCreateRequest {
    name: string;
    labelListVisibility: string;
    messageListVisibility: string;
}

interface ParsedPart {
    text: string;
    html: string;
    attachments: Attachment[];
}

interface GoogleErrorEnvelope {
    error?: GoogleErrorBody;
}

interface GoogleErrorBody {
    message?: string;
    status?: string;
    errors?: GoogleErrorDetail[];
}

interface GoogleErrorDetail {
    reason?: string;
}

/**
 * Return the authenticated Gmail profile.
 * @returns The account's email address, message and thread totals, and current history ID.
 * @capability submilli/gmail.getProfile {}
 */
export function getProfile(): Profile {
    check("submilli/gmail.getProfile", {});
    const data = gmailGet("/profile", new Map<string, string>()).json<ApiProfile>();
    return {
        emailAddress: data.emailAddress,
        messagesTotal: data.messagesTotal,
        threadsTotal: data.threadsTotal,
        historyId: data.historyId,
    };
}

/**
 * Search Gmail threads using Gmail's query syntax.
 * @param query Gmail search query, such as `from:dana@example.com is:unread newer_than:7d`.
 * @param options Optional page size (1-100, default 20), continuation token, and spam/trash inclusion; omit it to use the defaults.
 * @returns One page of lightweight thread results (ID, subject, snippet, history ID) matching the query; `items` is empty when nothing matches and `nextPageToken` is empty on the last page.
 * @capability submilli/gmail.searchThreads {}
 */
export function searchThreads(query: string, options: Readonly<SearchOptions> = {}): Page<ThreadRef> {
    const { limit, pageToken, includeSpamTrash } = options;
    check("submilli/gmail.searchThreads", {});
    const params = new Map<string, string>();
    params.set("q", query);
    params.set("maxResults", bounded(limit, 20, 1, 100).toString());
    putQuery(params, "pageToken", pageToken);
    putBool(params, "includeSpamTrash", includeSpamTrash);
    const data = gmailGet("/threads", params).json<ThreadListResponse>();
    const items: ThreadRef[] = [];
    const threads = data.threads;
    if (threads && threads.length > 0) {
        const ids: string[] = [];
        for (const item of threads) ids.push(item.id);
        const subjects = fetchThreadSubjects(ids);
        for (const item of threads) {
            items.push({
                id: item.id,
                subject: subjects.get(item.id) ?? "",
                snippet: item.snippet ?? "",
                historyId: item.historyId ?? "",
            });
        }
    }
    return { items: items, nextPageToken: data.nextPageToken ?? "" };
}

/**
 * Return a bounded page of unread inbox threads.
 * @param options Optional page size (1-50, default 20) and continuation token; omit it to use the defaults.
 * @returns One page of unread inbox threads (lightweight references with ID, subject, snippet, and history ID) and a `nextPageToken` that is empty on the last page.
 * @capability submilli/gmail.triage {}
 */
export function triage(options: Readonly<PageOptions> = {}): TriageResult {
    const { limit, pageToken } = options;
    check("submilli/gmail.triage", {});
    const page = searchThreads("in:inbox is:unread", { limit: bounded(limit, 20, 1, 50), pageToken: pageToken });
    return { threads: page.items, nextPageToken: page.nextPageToken };
}

/**
 * Fetch and normalize one Gmail thread, returning null when absent.
 * @param threadId Gmail thread ID, such as the `id` of a `ThreadRef`.
 * @returns The thread with all its messages normalized, or `null` when the thread does not exist.
 * @capability submilli/gmail.getThread {}
 */
export function getThread(threadId: string): Thread | null {
    check("submilli/gmail.getThread", {});
    const response = gmailRawGet("/threads/" + encodeComponent(threadId), formatFull());
    if (response.status === 404) return null;
    requireOk(response);
    return threadFrom(response.json<ApiThread>());
}

/**
 * Fetch and normalize one Gmail message, returning null when absent.
 * @param messageId Gmail message ID, such as the `id` of a message in a `Thread`.
 * @returns The message with decoded headers, bodies, and attachment metadata, or `null` when the message does not exist.
 * @capability submilli/gmail.getMessage {}
 */
export function getMessage(messageId: string): Message | null {
    check("submilli/gmail.getMessage", {});
    return fetchMessage(messageId);
}

/**
 * List one page of drafts.
 * @param page Optional page size (1-100, default 20) and continuation token; omit it to use the defaults.
 * @returns One page of drafts with their draft, message and thread IDs but no message content (use `getDraft` for that); `items` is empty when there are no drafts and `nextPageToken` is empty on the last page.
 * @capability submilli/gmail.listDrafts {}
 */
export function listDrafts(page: Readonly<PageOptions> = {}): Page<Draft> {
    const { limit, pageToken } = page;
    check("submilli/gmail.listDrafts", {});
    const query = new Map<string, string>();
    applyPage(query, limit, pageToken, 20, 100);
    const data = gmailGet("/drafts", query).json<DraftListResponse>();
    const items: Draft[] = [];
    const drafts = data.drafts;
    if (drafts) {
        for (const draft of drafts) items.push({ id: draft.id, message: messageFrom(draft.message) });
    }
    return { items: items, nextPageToken: data.nextPageToken ?? "" };
}

/**
 * Fetch one draft, returning null when absent.
 * @param draftId Draft ID, such as the `id` of a `Draft`.
 * @returns The draft with its message content, or `null` when the draft does not exist.
 * @capability submilli/gmail.getDraft {}
 */
export function getDraft(draftId: string): Draft | null {
    check("submilli/gmail.getDraft", {});
    const draft = fetchDraft(draftId, formatFull());
    if (draft === null) return null;
    return { id: draft.id, message: messageFrom(draft.message) };
}

/**
 * Create a draft from structured headers, bodies, and VFS attachments.
 * @param input Recipients, subject, bodies, and optional cc, bcc, sender, and VFS attachments for the draft.
 * @returns The stored draft, including its `id` for `sendDraft` or `deleteDraft`.
 * @capability submilli/gmail.createDraft { recipients: string[], from: string }
 */
export function createDraft(input: Readonly<EmailInput>): Draft {
    const { to: requestedTo, subject, text, cc: requestedCc, bcc: requestedBcc, html, from } = input;
    const to: string[] = [];
    for (const entry of requestedTo) to.push(entry);
    let cc: string[] | undefined;
    if (requestedCc !== undefined) {
        cc = [];
        for (const entry of requestedCc) cc.push(entry);
    }
    let bcc: string[] | undefined;
    if (requestedBcc !== undefined) {
        bcc = [];
        for (const entry of requestedBcc) bcc.push(entry);
    }
    const attachments = input.attachments;
    const mail = composeInput({
        to: to,
        subject: subject,
        text: text,
        cc: cc,
        bcc: bcc,
        html: html,
        from: from,
    });
    check("submilli/gmail.createDraft", { recipients: messageRecipients(mail), from: mail.from ?? null });
    const raw = composeEmail(mail, attachments);
    const response = post(API + "/drafts", { message: { raw: raw } }, authHeaders());
    requireOk(response);
    const draft = response.json<ApiDraft>();
    return { id: draft.id, message: messageFrom(draft.message) };
}

/**
 * Create a draft reply after resolving recipients and threading headers.
 * @param input The message being replied to, the reply body, and optional reply-all flag and VFS attachments.
 * @returns The stored reply draft in the original message's thread, including its `id`.
 * @capability submilli/gmail.createReplyDraft { recipients: string[] }
 */
export function createReplyDraft(input: Readonly<ReplyInput>): Draft {
    const { messageId, text, html, replyAll } = input;
    const attachments = input.attachments;
    const resolved = replyEmail({
        messageId: messageId,
        text: text,
        html: html,
        replyAll: replyAll,
    });
    check("submilli/gmail.createReplyDraft", { recipients: messageRecipients(resolved.mail) });
    const raw = composeEmail(resolved.mail, attachments);
    const request: DraftRequest = { message: { raw: raw, threadId: resolved.threadId } };
    const response = post(API + "/drafts", request, authHeaders());
    requireOk(response);
    const draft = response.json<ApiDraft>();
    return { id: draft.id, message: messageFrom(draft.message) };
}

/**
 * Permanently delete a draft. Missing drafts are treated as already deleted.
 * @param draftId ID of the draft to delete.
 * @capability submilli/gmail.deleteDraft {}
 */
export function deleteDraft(draftId: string): void {
    check("submilli/gmail.deleteDraft", {});
    const response = del(API + "/drafts/" + encodeComponent(draftId), authHeaders());
    if (response.status !== 404) requireOk(response);
}

/**
 * Send a new email.
 * @param input Recipients, subject, bodies, and optional cc, bcc, sender, and VFS attachments for the email.
 * @returns The sent message as stored by Gmail, including its `id` and `threadId`.
 * @capability submilli/gmail.sendEmail { recipients: string[], from: string }
 */
export function sendEmail(input: Readonly<EmailInput>): Message {
    const { to: requestedTo, subject, text, cc: requestedCc, bcc: requestedBcc, html, from } = input;
    const to: string[] = [];
    for (const entry of requestedTo) to.push(entry);
    let cc: string[] | undefined;
    if (requestedCc !== undefined) {
        cc = [];
        for (const entry of requestedCc) cc.push(entry);
    }
    let bcc: string[] | undefined;
    if (requestedBcc !== undefined) {
        bcc = [];
        for (const entry of requestedBcc) bcc.push(entry);
    }
    const attachments = input.attachments;
    const mail = composeInput({
        to: to,
        subject: subject,
        text: text,
        cc: cc,
        bcc: bcc,
        html: html,
        from: from,
    });
    check("submilli/gmail.sendEmail", { recipients: messageRecipients(mail), from: mail.from ?? null });
    const response = post(API + "/messages/send", { raw: composeEmail(mail, attachments) }, authHeaders());
    requireOk(response);
    return messageFrom(response.json<ApiMessage>());
}

/**
 * Reply to a message after resolving reply or reply-all recipients.
 * @param input The message being replied to, the reply body, and optional reply-all flag and VFS attachments.
 * @returns The sent reply as stored by Gmail, in the original message's thread.
 * @capability submilli/gmail.reply { recipients: string[] }
 */
export function reply(input: Readonly<ReplyInput>): Message {
    const { messageId, text, html, replyAll } = input;
    const attachments = input.attachments;
    const resolved = replyEmail({
        messageId: messageId,
        text: text,
        html: html,
        replyAll: replyAll,
    });
    check("submilli/gmail.reply", { recipients: messageRecipients(resolved.mail) });
    const request: RawMessageRequest = { raw: composeEmail(resolved.mail, attachments), threadId: resolved.threadId };
    const response = post(API + "/messages/send", request, authHeaders());
    requireOk(response);
    return messageFrom(response.json<ApiMessage>());
}

/**
 * Send an existing draft. The draft is read first, so the check covers every address in its To, Cc and Bcc headers.
 * @param draftId ID of the draft to send.
 * @returns The sent message as stored by Gmail; throws `GmailError` `not_found` when the draft does not exist.
 * @capability submilli/gmail.sendDraft { recipients: string[], from: string }
 */
export function sendDraft(draftId: string): Message {
    const draft = fetchDraft(draftId, formatMetadata());
    if (draft === null) throw new GmailError("not_found", "Gmail draft was not found", 404);
    const headers = sentHeaders(draft.message);
    const recipients = draftRecipients(headers);
    const from = draftSender(headers);
    check("submilli/gmail.sendDraft", { recipients: recipients, from: from });
    const response = post(API + "/drafts/send", { id: draftId }, authHeaders());
    requireOk(response);
    return messageFrom(response.json<ApiMessage>());
}

/**
 * List Gmail system and user labels.
 * @returns Every label in the mailbox, system labels such as `INBOX` and user labels; use their `id` in `LabelChanges`.
 * @capability submilli/gmail.listLabels {}
 */
export function listLabels(): Label[] {
    check("submilli/gmail.listLabels", {});
    const data = gmailGet("/labels", new Map<string, string>()).json<LabelListResponse>();
    const labels: Label[] = [];
    const items = data.labels;
    if (items) for (const item of items) labels.push(labelFrom(item));
    return labels;
}

/**
 * Create a visible user label.
 * @param name Display name for the new label.
 * @returns The created label, including its `id` for use in `LabelChanges`.
 * @capability submilli/gmail.createLabel { name: string }
 */
export function createLabel(name: string): Label {
    check("submilli/gmail.createLabel", { name: name });
    const body: LabelCreateRequest = {
        name: name,
        labelListVisibility: "labelShow",
        messageListVisibility: "show",
    };
    const response = post(API + "/labels", body, authHeaders());
    requireOk(response);
    return labelFrom(response.json<ApiLabel>());
}

/**
 * Add and remove labels from every message in a thread.
 * @param threadId ID of the thread whose messages are modified.
 * @param changes Label IDs to add and remove; an omitted field adds or removes nothing.
 * @returns The thread with its messages after the label change.
 * @capability submilli/gmail.modifyThreadLabels {}
 */
export function modifyThreadLabels(threadId: string, changes: Readonly<LabelChanges>): Thread {
    const { addLabelIds: requestedAddLabelIds, removeLabelIds: requestedRemoveLabelIds } = changes;
    const addLabelIds: string[] = [];
    if (requestedAddLabelIds !== undefined) {
        for (const id of requestedAddLabelIds) addLabelIds.push(id);
    }
    const removeLabelIds: string[] = [];
    if (requestedRemoveLabelIds !== undefined) {
        for (const id of requestedRemoveLabelIds) removeLabelIds.push(id);
    }
    const request: LabelModifyRequest = { addLabelIds: addLabelIds, removeLabelIds: removeLabelIds };
    check("submilli/gmail.modifyThreadLabels", {});
    const response = post(
        API + "/threads/" + encodeComponent(threadId) + "/modify",
        request,
        authHeaders(),
    );
    requireOk(response);
    return threadFrom(response.json<ApiThread>());
}

/**
 * Add and remove labels from one message.
 * @param messageId ID of the message to modify.
 * @param changes Label IDs to add and remove; an omitted field adds or removes nothing.
 * @returns The message after the label change.
 * @capability submilli/gmail.modifyMessageLabels {}
 */
export function modifyMessageLabels(messageId: string, changes: Readonly<LabelChanges>): Message {
    const { addLabelIds: requestedAddLabelIds, removeLabelIds: requestedRemoveLabelIds } = changes;
    const addLabelIds: string[] = [];
    if (requestedAddLabelIds !== undefined) {
        for (const id of requestedAddLabelIds) addLabelIds.push(id);
    }
    const removeLabelIds: string[] = [];
    if (requestedRemoveLabelIds !== undefined) {
        for (const id of requestedRemoveLabelIds) removeLabelIds.push(id);
    }
    const request: LabelModifyRequest = { addLabelIds: addLabelIds, removeLabelIds: removeLabelIds };
    check("submilli/gmail.modifyMessageLabels", {});
    const response = post(
        API + "/messages/" + encodeComponent(messageId) + "/modify",
        request,
        authHeaders(),
    );
    requireOk(response);
    return messageFrom(response.json<ApiMessage>());
}

/**
 * Decode one Gmail attachment into the VFS, limited to 20 MB of decoded bytes.
 * The caller's `fs.write` rule checks the normalized destination and byte limit.
 * The package capability retains the caller's original `path` for compatibility.
 * @param messageId ID of the message containing the attachment.
 * @param attachmentId Attachment body ID from `Attachment.attachmentId`.
 * @param path Destination path in the session VFS, written with the decoded bytes.
 * @capability submilli/gmail.downloadAttachment { path: string }
 * @capability fs.write { path: string, max_bytes: number }
 */
export function downloadAttachment(messageId: string, attachmentId: string, path: string): void {
    check("submilli/gmail.downloadAttachment", { path: path });
    check("fs.write", { path: path, max_bytes: DOWNLOAD_MAX_BYTES });
    const endpoint = "/messages/" + encodeComponent(messageId) + "/attachments/" + encodeComponent(attachmentId);
    const data = gmailGet(endpoint, new Map<string, string>()).json<AttachmentResponse>();
    if (data.data.length > DOWNLOAD_MAX_ENCODED_LENGTH) {
        throw new GmailError("attachment_too_large", "attachment download exceeds 20 MB", 0);
    }
    const bytes = Uint8Array.fromBase64(data.data, { alphabet: "base64url" });
    if (bytes.length > DOWNLOAD_MAX_BYTES) {
        throw new GmailError("attachment_too_large", "attachment download exceeds 20 MB", 0);
    }
    write(path, bytes);
}

/**
 * Resolve the To and Cc addresses of a reply from the original message's headers, as bare addresses.
 * Pass header values as Gmail returns them, before RFC 2047 decoding. The `headers` of a `Message`
 * this package returns are already decoded and are not suitable input: decoding can turn a display
 * name into address syntax, which would then be read as a recipient. Throws `GmailError`
 * `invalid_recipient` when an address header does not resolve to bare addresses.
 * @param headers Original message headers with raw (undecoded) values, as Gmail returns them.
 * @param replyAll When true, also addresses the original To and Cc recipients, not only the sender.
 * @returns The bare To and Cc addresses of the reply, deduplicated across both lists.
 */
export function replyRecipients(headers: readonly Readonly<Header>[], replyAll: boolean): ReplyRecipients {
    const replyTo = headerAddresses(headers, "Reply-To");
    const seen = new Set<string>();
    const to: string[] = [];
    appendUnseen(to, replyTo.length > 0 ? replyTo : headerAddresses(headers, "From"), seen);
    const cc: string[] = [];
    if (replyAll) {
        appendUnseen(to, headerAddresses(headers, "To"), seen);
        appendUnseen(cc, headerAddresses(headers, "Cc"), seen);
    }
    return { to: to, cc: cc };
}

/**
 * Return every address in a draft's To, Cc and Bcc headers as bare addresses, deduplicated, in that order.
 * Pass header values as Gmail returns them, before RFC 2047 decoding. The `headers` of a `Message`
 * this package returns are already decoded and are not suitable input: decoding can turn a display
 * name into address syntax, which would then be read as a recipient. Throws `GmailError`
 * `invalid_recipient` when one of those headers does not resolve to bare addresses.
 * @param headers Draft headers with raw (undecoded) values, as Gmail returns them.
 * @returns The bare To, Cc, and Bcc addresses, deduplicated, in that order; empty when the headers name no recipients.
 */
export function draftRecipients(headers: readonly Readonly<Header>[]): string[] {
    const seen = new Set<string>();
    const recipients: string[] = [];
    for (const name of ["To", "Cc", "Bcc"]) appendUnseen(recipients, headerAddresses(headers, name), seen);
    return recipients;
}

interface ComposeInput {
    to: string[];
    subject: string;
    text: string;
    cc?: string[];
    bcc?: string[];
    html?: string;
    from?: string;
    inReplyTo?: string;
    references?: string;
}

interface ResolvedEmail {
    mail: ComposeInput;
    threadId: string;
}

interface EmailFields {
    to: string[];
    subject: string;
    text: string;
    cc?: string[];
    bcc?: string[];
    html?: string;
    from?: string;
}

interface ReplyFields {
    messageId: string;
    text: string;
    html?: string;
    replyAll?: boolean;
}

function replyEmail(fields: ReplyFields): ResolvedEmail {
    const original = fetchApiMessage(fields.messageId);
    if (original === null) throw new GmailError("not_found", "Gmail message was not found", 404);
    const headers = sentHeaders(original);
    const recipients = replyRecipients(headers, fields.replyAll === true);
    let subject = decodeHeader(unfold(headerValue(headers, "Subject")));
    if (!subject.toLowerCase().startsWith("re:")) subject = "Re: " + subject;
    let references = decodeHeader(unfold(headerValue(headers, "References")));
    const inReplyTo = decodeHeader(unfold(headerValue(headers, "Message-ID")));
    if (inReplyTo.length > 0) references = references.length > 0 ? references + " " + inReplyTo : inReplyTo;
    const mail: ComposeInput = {
        to: recipients.to,
        subject: subject,
        text: fields.text,
        inReplyTo: inReplyTo,
        references: references,
    };
    if (recipients.cc.length > 0) mail.cc = recipients.cc;
    const html = fields.html;
    if (html !== undefined) mail.html = html;
    return { mail: mail, threadId: original.threadId };
}

function composeInput(fields: EmailFields): ComposeInput {
    const { to, subject, text, cc, bcc, html, from } = fields;
    const result: ComposeInput = { to: bareAddresses(to, "to"), subject: subject, text: text };
    if (cc !== undefined) result.cc = bareAddresses(cc, "cc");
    if (bcc !== undefined) result.bcc = bareAddresses(bcc, "bcc");
    if (html !== undefined) result.html = html;
    if (from !== undefined) result.from = senderAddress(from);
    return result;
}

// The check reads the same lists `composeEmail` writes, so policy sees every address the message goes to.
function messageRecipients(mail: ComposeInput): string[] {
    const seen = new Set<string>();
    const recipients: string[] = [];
    appendUnseen(recipients, mail.to, seen);
    const cc = mail.cc;
    if (cc !== undefined) appendUnseen(recipients, cc, seen);
    const bcc = mail.bcc;
    if (bcc !== undefined) appendUnseen(recipients, bcc, seen);
    return recipients;
}

function composeEmail(input: ComposeInput, attachments: readonly Readonly<OutgoingAttachment>[] = []): string {
    if (input.to.length === 0) throw new GmailError("missing_recipient", "at least one recipient is required", 0);
    validateHeader(input.subject);
    let headers = addressHeader("To", input.to, "to");
    if (input.cc !== undefined && input.cc.length > 0) headers += addressHeader("Cc", input.cc, "cc");
    if (input.bcc !== undefined && input.bcc.length > 0) headers += addressHeader("Bcc", input.bcc, "bcc");
    if (input.from !== undefined) headers += addressHeader("From", [input.from], "from");
    headers += "Subject: " + encodeHeader(input.subject) + "\r\n";
    if (input.inReplyTo !== undefined && input.inReplyTo.length > 0) {
        validateHeader(input.inReplyTo);
        headers += "In-Reply-To: " + input.inReplyTo + "\r\n";
    }
    if (input.references !== undefined && input.references.length > 0) {
        validateHeader(input.references);
        headers += "References: " + input.references + "\r\n";
    }
    headers += "MIME-Version: 1.0\r\n";
    const textBytes = new TextEncoder().encode(input.text);
    const html = input.html;
    let bodyBytes = textBytes.length;
    if (html !== undefined) bodyBytes += new TextEncoder().encode(html).length;
    if (bodyBytes > MAX_BODY_BYTES) throw new GmailError("body_too_large", "combined text and HTML bodies exceed 1 MiB", 0);
    const boundary = "submilli_" + Temporal.Now.instant().epochMilliseconds.toString();
    if (attachments.length === 0 && html === undefined) {
        const message = headers + "Content-Type: text/plain; charset=UTF-8\r\nContent-Transfer-Encoding: base64\r\n\r\n" + textBytes.toBase64();
        return encodeRawMessage(message);
    }
    let mime = headers + "Content-Type: multipart/mixed; boundary=\"" + boundary + "\"\r\n\r\n";
    const alternative = boundary + "_alternative";
    if (html !== undefined) {
        mime += "--" + boundary + "\r\nContent-Type: multipart/alternative; boundary=\"" + alternative + "\"\r\n\r\n";
        mime += "--" + alternative + "\r\nContent-Type: text/plain; charset=UTF-8\r\nContent-Transfer-Encoding: base64\r\n\r\n";
        mime += textBytes.toBase64() + "\r\n";
        mime += "--" + alternative + "\r\nContent-Type: text/html; charset=UTF-8\r\nContent-Transfer-Encoding: base64\r\n\r\n";
        mime += new TextEncoder().encode(html).toBase64() + "\r\n--" + alternative + "--\r\n";
    } else {
        mime += "--" + boundary + "\r\nContent-Type: text/plain; charset=UTF-8\r\nContent-Transfer-Encoding: base64\r\n\r\n";
        mime += textBytes.toBase64() + "\r\n";
    }
    let total = 0;
    for (const attachment of attachments) {
        // One read of the path, so the size checked is the size of the file sent.
        const path = attachment.path;
        const filename = attachment.filename ?? basename(path);
        const mimeType = attachment.mimeType ?? "application/octet-stream";
        validateFilename(filename);
        validateHeader(mimeType);
        const metadata = exists(path) ? stat(path) : undefined;
        if (metadata === undefined || metadata.kind !== "file") throw new GmailError("attachment_not_found", "attachment is not a VFS file: " + path, 0);
        total += metadata.size;
        if (total > MAX_ATTACHMENT_BYTES) throw new GmailError("attachments_too_large", "combined attachment contents exceed 10 MiB", 0);
        const bytes = readAttachment(path);
        mime += "--" + boundary + "\r\nContent-Type: " + mimeType + "; name=\"" + filename + "\"\r\n";
        mime += "Content-Disposition: attachment; filename=\"" + filename + "\"\r\nContent-Transfer-Encoding: base64\r\n\r\n";
        mime += bytes.toBase64() + "\r\n";
    }
    return encodeRawMessage(mime + "--" + boundary + "--\r\n");
}

function readAttachment(path: string): Uint8Array {
    try {
        return read(path);
    } catch (error) {
        if (error instanceof RangeError) throw new GmailError("attachment_unreadable", "attachment exceeds the VFS whole-read limit", 0);
        throw error;
    }
}

// Refuses rather than repairs: the caller's check has already read these addresses.
function addressHeader(name: string, addresses: string[], field: string): string {
    for (const address of addresses) if (!isBareAddress(address)) throw invalidRecipient(field);
    return name + ": " + addresses.join(", ") + "\r\n";
}

function fetchMessage(messageId: string): Message | null {
    const item = fetchApiMessage(messageId);
    if (item === null) return null;
    return messageFrom(item);
}

function fetchApiMessage(messageId: string): ApiMessage | null {
    const response = gmailRawGet("/messages/" + encodeComponent(messageId), formatFull());
    if (response.status === 404) return null;
    requireOk(response);
    return response.json<ApiMessage>();
}

function fetchDraft(draftId: string, query: Map<string, string>): ApiDraft | null {
    const response = gmailRawGet("/drafts/" + encodeComponent(draftId), query);
    if (response.status === 404) return null;
    requireOk(response);
    return response.json<ApiDraft>();
}

function messageFrom(item: ApiMessage): Message {
    let parsed: ParsedPart = { text: "", html: "", attachments: [] };
    let headers: Header[] = [];
    const payload = item.payload;
    if (payload) {
        parsed = parsePart(payload);
        headers = headersFrom(payload.headers);
    }
    let labelIds: string[] = [];
    if (item.labelIds) labelIds = item.labelIds;
    return {
        id: item.id,
        threadId: item.threadId,
        labelIds: labelIds,
        snippet: item.snippet ?? "",
        internalDate: item.internalDate ?? "",
        headers: headers,
        text: parsed.text,
        html: parsed.html,
        attachments: parsed.attachments,
    };
}

function threadFrom(item: ApiThread): Thread {
    const messages: Message[] = [];
    const items = item.messages;
    if (items) for (const message of items) messages.push(messageFrom(message));
    return { id: item.id, historyId: item.historyId ?? "", messages: messages };
}

function parsePart(part: ApiPart): ParsedPart {
    const parsed: ParsedPart = { text: "", html: "", attachments: [] };
    const children = part.parts;
    if (children) for (const child of children) appendParsed(parsed, parseChildPart(child));
    appendParsed(parsed, parsePartBody(part.partId, part.mimeType, part.filename, part.body));
    return parsed;
}

function parseChildPart(part: ApiChildPart): ParsedPart {
    const parsed = parsePartBody(part.partId, part.mimeType, part.filename, part.body);
    const children = part.parts;
    if (children) for (const child of children) appendParsed(parsed, parseLeafPart(child));
    return parsed;
}

function parseLeafPart(part: ApiLeafPart): ParsedPart {
    return parsePartBody(part.partId, part.mimeType, part.filename, part.body);
}

function appendParsed(target: ParsedPart, source: ParsedPart): void {
    target.text += source.text;
    target.html += source.html;
    for (const attachment of source.attachments) target.attachments.push(attachment);
}

function parsePartBody(
    partId: string | null | undefined,
    mimeTypeValue: string | null | undefined,
    filenameValue: string | null | undefined,
    body: ApiBody | null | undefined,
): ParsedPart {
    let text = "";
    let html = "";
    const attachments: Attachment[] = [];
    const mimeType = (mimeTypeValue ?? "").toLowerCase();
    const filename = filenameValue ?? "";
    if (body) {
        const attachmentId = body.attachmentId ?? "";
        const bodyData = body.data;
        if (filename.length > 0 || attachmentId.length > 0) {
            attachments.push({
                partId: partId ?? "",
                attachmentId: attachmentId,
                filename: filename,
                mimeType: mimeType,
                size: body.size ?? 0,
            });
        } else if (bodyData) {
            const decoded = new TextDecoder().decode(Uint8Array.fromBase64(bodyData, { alphabet: "base64url" }));
            if (mimeType.startsWith("text/plain")) text += decoded;
            if (mimeType.startsWith("text/html")) html += decoded;
        }
    }
    return { text: text, html: html, attachments: attachments };
}

function headersFrom(values: ApiHeader[] | null | undefined): Header[] {
    const headers: Header[] = [];
    if (values) for (const header of values) headers.push({ name: header.name, value: decodeHeader(unfold(header.value)) });
    return headers;
}

// Headers as stored. They are not RFC 2047-decoded, because decoding an encoded display name
// can produce commas, quotes and angle brackets that were never address syntax. They are not
// unfolded either: an address header must show its line breaks to `unfoldAddresses`, and the
// reader of any other header unfolds it.
function sentHeaders(item: ApiMessage): Header[] {
    const headers: Header[] = [];
    const values = item.payload?.headers;
    if (values) for (const header of values) headers.push({ name: header.name, value: header.value });
    return headers;
}

// From may contain a display name, but must resolve to exactly one mailbox.
function draftSender(headers: Header[]): string | null {
    let from: string | null = null;
    let seen = false;
    for (const header of headers) {
        if (header.name.toLowerCase() !== "from") continue;
        if (seen) throw unresolvedHeader("From");
        seen = true;
        const addresses = addressList(header.value, "From");
        if (addresses.length !== 1) throw unresolvedHeader("From");
        for (const address of addresses) from = address;
    }
    return from;
}

function unfold(value: string): string {
    return value.replace(FOLD, "$1").replaceAll("\r", " ").replaceAll("\n", " ");
}

function decodeHeader(value: string): string {
    let result = "";
    let position = 0;
    let decodedPrevious = false;

    while (position < value.length) {
        const start = nextEncodedWordStart(value, position);
        if (start < 0) return result + value.slice(position);
        const encodedStart = start + BASE64_WORD_PREFIX.length;
        const end = value.indexOf("?=", encodedStart);
        if (end < 0) return result + value.slice(position);

        const isBase64 = value.slice(start, encodedStart).toUpperCase() === BASE64_WORD_PREFIX;
        const decoded = decodeEncodedWord(value.slice(encodedStart, end), isBase64);
        const between = value.slice(position, start);
        if (decoded === null) {
            // Advance past `=?` rather than `?=` so an unclosed word cannot swallow a later valid one.
            result += between + "=?";
            decodedPrevious = false;
            position = start + 2;
            continue;
        }
        // RFC 2047 §6.2: linear whitespace between two adjacent decoded encoded-words is ignored.
        if (!(decodedPrevious && trimSpacesAndTabs(between) === "")) {
            result += between;
        }
        result += decoded;
        decodedPrevious = true;
        position = end + 2;
    }

    return result;
}

// Scans `value` directly and uppercases only the fixed 10-char ASCII prefix so Unicode
// case-folding (such as `ß` -> `SS`) cannot shift indices into `value`.
function nextEncodedWordStart(value: string, from: number): number {
    let search = from;
    while (search < value.length) {
        const candidate = value.indexOf("=?", search);
        if (candidate < 0) return -1;
        const prefix = value.slice(candidate, candidate + BASE64_WORD_PREFIX.length).toUpperCase();
        if (prefix === BASE64_WORD_PREFIX || prefix === QUOTED_WORD_PREFIX) return candidate;
        search = candidate + 2;
    }
    return -1;
}

function decodeEncodedWord(encoded: string, isBase64: boolean): string | null {
    if (ENCODED_WORD_FORBIDDEN.test(encoded)) return null;
    if (!isBase64 && !VALID_Q_ENCODING.test(encoded)) return null;
    try {
        if (isBase64) {
            const bytes = Uint8Array.fromBase64(encoded);
            const text = new TextDecoder().decode(bytes);
            // `TextDecoder` replaces invalid bytes, so only valid UTF-8 encodes back to the
            // same bytes, apart from the byte order mark it drops, "77u/" in base64.
            const source = bytes.toBase64();
            const decoded = new TextEncoder().encode(text).toBase64();
            return source === decoded || source === "77u/" + decoded ? text : null;
        }
        // Escape literal `%` before converting Q-encoding `=` escapes so `decodeComponent` keeps `%` intact.
        return decodeComponent(encoded.replaceAll("%", "%25").replaceAll("_", " ").replaceAll("=", "%"));
    } catch {
        return null;
    }
}

function encodeHeader(value: string): string {
    validateHeader(value);
    for (let i = 0; i < value.length; i += 1) {
        if (value.charCodeAt(i) > 127) return "=?UTF-8?B?" + new TextEncoder().encode(value).toBase64() + "?=";
    }
    return value;
}

function headerValue(headers: Header[], name: string): string {
    const expected = name.toLowerCase();
    for (const header of headers) if (header.name.toLowerCase() === expected) return header.value;
    return "";
}

function headerAddresses(headers: readonly Readonly<Header>[], name: string): string[] {
    const expected = name.toLowerCase();
    const addresses: string[] = [];
    for (const header of headers) {
        if (header.name.toLowerCase() !== expected) continue;
        for (const address of addressList(header.value, name)) addresses.push(address);
    }
    return addresses;
}

// Anything that is not plainly `address` or `Name <address>` is refused rather than guessed at:
// for a stored draft the mail system reads the header itself, and the check must not see fewer
// addresses than it does.
function addressList(value: string, header: string): string[] {
    const addresses: string[] = [];
    for (const mailbox of addressSyntax(unfoldAddresses(value, header), header).split(",")) {
        const written = mailboxAddress(mailbox, header);
        if (written === null) continue;
        const address = normalizedAddress(written);
        if (address === null) throw unresolvedHeader(header);
        addresses.push(address);
    }
    return addresses;
}

// A line break followed by a space or a tab is folding, and is removed. Any other CR or LF ends
// the header for a mail system, which would read what follows as something else, so it is
// refused as the send path refuses it. The ends are trimmed first, so that a line break with
// only spaces after it counts as one that ends the header. The folds are removed in one pass:
// what removing one leaves behind is never read as another.
function unfoldAddresses(value: string, header: string): string {
    const unfolded = trimSpacesAndTabs(value).replace(FOLD, "$1");
    if (unfolded.includes("\r") || unfolded.includes("\n")) throw unresolvedHeader(header);
    return unfolded;
}

// Replaces each comment with a space and each quoted string with a bare `"`, so the commas and
// angle brackets that remain are address syntax and not display-name text. It moves from one
// quote or parenthesis to the next and copies what lies between them whole: reading a header
// one character at a time costs a host call per character.
function addressSyntax(value: string, header: string): string {
    const segments: string[] = [];
    let position = 0;
    let special = firstOf(value, ["\"", "(", ")"], position);
    while (special >= 0) {
        const char = value.charAt(special);
        if (char === ")") throw unresolvedHeader(header);
        if (char === "\"") {
            segments.push(value.slice(position, special + 1));
            position = quotedStringEnd(value, special + 1, header);
        } else {
            segments.push(value.slice(position, special));
            segments.push(" ");
            position = commentEnd(value, special + 1, header);
        }
        special = firstOf(value, ["\"", "(", ")"], position);
    }
    if (position === 0) return value;
    segments.push(value.slice(position));
    return segments.join("");
}

// The index after the `"` that closes a quoted string whose content starts at `start`.
function quotedStringEnd(value: string, start: number, header: string): number {
    let position = start;
    while (position < value.length) {
        const special = firstOf(value, ["\"", "\\"], position);
        if (special < 0) break;
        if (value.charAt(special) === "\"") return special + 1;
        // A backslash escapes the character after it, whichever it is.
        position = special + 2;
    }
    throw unresolvedHeader(header);
}

// The index after the `)` that closes a comment whose content starts at `start`. Comments nest.
function commentEnd(value: string, start: number, header: string): number {
    let position = start;
    let depth = 1;
    while (position < value.length) {
        const special = firstOf(value, ["(", ")", "\\"], position);
        if (special < 0) break;
        const char = value.charAt(special);
        if (char === "\\") {
            position = special + 2;
            continue;
        }
        depth += char === "(" ? 1 : -1;
        position = special + 1;
        if (depth === 0) return position;
    }
    throw unresolvedHeader(header);
}

// The lowest index at or after `from` that holds one of `marks`, or -1.
function firstOf(value: string, marks: string[], from: number): number {
    let first = -1;
    for (const mark of marks) {
        const index = value.indexOf(mark, from);
        if (index >= 0 && (first < 0 || index < first)) first = index;
    }
    return first;
}

// Returns null for an element that names nobody: an empty element or an empty group.
function mailboxAddress(mailbox: string, header: string): string | null {
    const open = mailbox.indexOf("<");
    if (open < 0) {
        const text = trimSpacesAndTabs(mailbox);
        if (text.length === 0 || isEmptyGroup(text)) return null;
        return text;
    }
    const close = mailbox.indexOf(">", open);
    // Mail systems disagree on whether an unquoted name holding `@`, or text after the `>`, is
    // a second address.
    const nameHoldsAddress = mailbox.slice(0, open).includes("@");
    const trailing = close < 0 ? "" : trimSpacesAndTabs(mailbox.slice(close + 1));
    if (close < 0 || nameHoldsAddress || trailing.length > 0) throw unresolvedHeader(header);
    return trimSpacesAndTabs(mailbox.slice(open + 1, close));
}

// `undisclosed-recipients:;` is what a message sent only to Bcc carries in To.
function isEmptyGroup(text: string): boolean {
    const colon = text.indexOf(":");
    return colon > 0 && !text.includes("@") && trimSpacesAndTabs(text.slice(colon + 1)) === ";";
}

// One address per entry, so the list the check reads is the list the mail system reads.
function bareAddresses(entries: string[], field: string): string[] {
    const addresses: string[] = [];
    for (const entry of entries) {
        const address = normalizedAddress(trimSpacesAndTabs(entry));
        if (address === null) throw invalidRecipient(field);
        addresses.push(address);
    }
    return addresses;
}

function senderAddress(from: string): string {
    const address = normalizedAddress(trimSpacesAndTabs(from));
    if (address === null) {
        throw new GmailError("invalid_sender", "from must hold one bare email address, such as dana@example.com, without a display name", 0);
    }
    return address;
}

// The one spelling of a bare address that policy reads and the header carries, or null when the
// value is not a bare address. Mail systems deliver to a mailbox whatever the case of its address
// and whether or not a dot ends its domain, so a rule naming one spelling would let another past.
function normalizedAddress(value: string): string | null {
    if (!isBareAddress(value)) return null;
    const address = value.toLowerCase().replace(TRAILING_DOTS, "");
    if (address.endsWith("@")) return null;
    return address;
}

// Removes the ASCII space and tab at either end, and nothing else. `trim` also removes line
// breaks, the no-break space and the other Unicode spaces, which would then never reach the
// `BARE_ADDRESS` test, while a stored header would still hold them.
function trimSpacesAndTabs(value: string): string {
    let start = 0;
    let end = value.length;
    while (start < end && isSpaceOrTab(value.charCodeAt(start))) start += 1;
    while (end > start && isSpaceOrTab(value.charCodeAt(end - 1))) end -= 1;
    if (start === 0 && end === value.length) return value;
    return value.slice(start, end);
}

function isSpaceOrTab(unit: number): boolean {
    return unit === 0x20 || unit === 0x09;
}

// One match per address rather than a test per character, which costs a host call each.
function isBareAddress(value: string): boolean {
    // An RFC 2047 encoded word could decode to an address other than the one the check reads.
    if (value.includes("=?")) return false;
    return BARE_ADDRESS.test(value);
}

function invalidRecipient(field: string): GmailError {
    const expected = "one bare email address per entry, such as dana@example.com, without a display name, "
        + "angle brackets, commas, or other address syntax; spaces and tabs around an entry are removed, "
        + "and any other whitespace is refused";
    return new GmailError("invalid_recipient", "recipient field " + field + " must hold " + expected, 0);
}

function unresolvedHeader(header: string): GmailError {
    return new GmailError(
        "invalid_recipient",
        "the " + header + " header of the stored message does not resolve to bare email addresses",
        0,
    );
}

// Appends, in order, each value `seen` does not hold yet. One set serves every list of a
// message, so an address appears once across them.
function appendUnseen(target: string[], values: string[], seen: Set<string>): void {
    for (const value of values) {
        if (seen.has(value)) continue;
        seen.add(value);
        target.push(value);
    }
}

function labelFrom(item: ApiLabel): Label {
    return {
        id: item.id,
        name: item.name,
        type: item.type ?? "",
        messageListVisibility: item.messageListVisibility ?? "",
        labelListVisibility: item.labelListVisibility ?? "",
    };
}

function formatFull(): Map<string, string> {
    const query = new Map<string, string>();
    query.set("format", "full");
    return query;
}

// Headers without bodies or attachments: all that a recipient check reads.
function formatMetadata(): Map<string, string> {
    const query = new Map<string, string>();
    query.set("format", "metadata");
    return query;
}

function gmailGet(path: string, query: Map<string, string>): Response {
    return requireOk(gmailRawGet(path, query));
}

function gmailRawGet(path: string, query: Map<string, string>): Response {
    const encoded = encodeQuery(query);
    return get(API + path + (encoded.length > 0 ? "?" + encoded : ""), authHeaders());
}

function authHeaders(): Map<string, string> {
    const token = secrets.get("GOOGLE_ACCESS_TOKEN");
    if (token === undefined) throw new GmailError("missing_token", "GOOGLE_ACCESS_TOKEN is not bound", 0);
    const headers = new Map<string, string>();
    headers.set("Authorization", "Bearer " + token);
    return headers;
}

function fetchThreadSubjects(threadIds: string[]): Map<string, string> {
    const subjects = new Map<string, string>();
    const uniqueIds: string[] = [];
    appendUnseen(uniqueIds, threadIds, new Set<string>());
    const query = threadSubjectQuery();
    for (let offset = 0; offset < uniqueIds.length; offset += BATCH_SIZE) {
        const chunk = uniqueIds.slice(offset, offset + BATCH_SIZE);
        fetchThreadSubjectBatch(chunk, query, subjects);
    }
    return subjects;
}

function fetchThreadSubjectBatch(chunk: string[], query: string, subjects: Map<string, string>): void {
    const encodedIds: string[] = [];
    for (const id of chunk) encodedIds.push(encodeComponent(id));
    const boundary = batchBoundary(encodedIds);
    const parts: string[] = [];
    for (let i = 0; i < chunk.length; i += 1) {
        parts.push(
            "--" + boundary + "\r\n"
            + "Content-Type: application/http\r\n"
            + "Content-ID: <item-" + i.toString() + ">\r\n"
            + "\r\n"
            + "GET " + THREAD_PATH_PREFIX + encodedIds[i] + "?" + query + " HTTP/1.1\r\n"
            + "\r\n",
        );
    }
    parts.push("--" + boundary + "--\r\n");
    const headers = authHeaders();
    headers.set("Content-Type", "multipart/mixed; boundary=" + boundary);
    const response = post(BATCH_API, parts.join(""), headers);
    requireOk(response);
    parseThreadSubjectBatch(response, chunk, subjects);
}

function threadSubjectQuery(): string {
    const query = new Map<string, string>();
    query.set("format", "metadata");
    query.set("metadataHeaders", "Subject");
    query.set("fields", "id,messages(payload/headers)");
    return encodeQuery(query);
}

function batchBoundary(encodedIds: string[]): string {
    let boundary = "submilli_batch";
    while (anyContains(encodedIds, boundary)) boundary += "_x";
    return boundary;
}

function anyContains(values: string[], needle: string): boolean {
    for (const value of values) if (value.includes(needle)) return true;
    return false;
}

function parseThreadSubjectBatch(response: Response, chunk: string[], subjects: Map<string, string>): void {
    const boundary = multipartBoundary(response.headers.get("content-type"));
    if (boundary === null) {
        throw new GmailError("invalid_batch_response", "Gmail batch response is missing a multipart boundary", response.status);
    }
    const parts = splitMultipartParts(response.body, boundary);
    if (parts === null || parts.length === 0) {
        throw new GmailError("invalid_batch_response", "Gmail batch response has malformed multipart framing", response.status);
    }
    const requested = new Set<string>();
    for (const id of chunk) requested.add(id);
    const resolved = new Set<string>();
    for (const part of parts) {
        const outer = splitHeaderBody(part);
        if (outer === null) {
            throw new GmailError("invalid_batch_response", "Gmail batch part is malformed", response.status);
        }
        const inner = splitInnerHttpResponse(outer.body);
        if (inner === null) {
            throw new GmailError("invalid_batch_response", "Gmail batch sub-response is malformed", response.status);
        }
        const statusLine = parseHttpStatusLine(inner.headers);
        if (statusLine === null) {
            throw new GmailError("invalid_batch_response", "Gmail batch sub-response is missing an HTTP status line", response.status);
        }
        // A thread can be deleted between `threads.list` and the metadata batch.
        if (statusLine.status === 404) {
            const vanishedId = contentIdThread(mimeHeaderValue(outer.headers, "content-id"), chunk);
            if (vanishedId === null || resolved.has(vanishedId)) {
                throw new GmailError("invalid_batch_response", "Gmail batch 404 sub-response could not be matched to a unique requested thread", response.status);
            }
            resolved.add(vanishedId);
            continue;
        }
        if (statusLine.status < 200 || statusLine.status >= 300) {
            throw gmailHttpError(statusLine.status, statusLine.statusText, inner.body);
        }
        const metadata = parseThreadMetadata(inner.body, response.status);
        const id = metadata.id;
        let threadId: string | null = null;
        if (id !== null && id !== undefined && id.length > 0) {
            threadId = requested.has(id) ? id : null;
        } else {
            threadId = contentIdThread(mimeHeaderValue(outer.headers, "content-id"), chunk);
        }
        if (threadId === null || resolved.has(threadId)) {
            throw new GmailError("invalid_batch_response", "Gmail batch sub-response could not be matched to a unique requested thread", response.status);
        }
        resolved.add(threadId);
        subjects.set(threadId, threadSubject(metadata.messages));
    }
    if (resolved.size !== chunk.length) {
        throw new GmailError("invalid_batch_response", "Gmail batch response did not cover every requested thread", response.status);
    }
}

function parseThreadMetadata(body: string, status: number): ApiThreadMetadata {
    try {
        return JSON.parse(body.trim()) as ApiThreadMetadata;
    } catch {
        throw new GmailError("invalid_batch_response", "Gmail batch sub-response body is not valid thread metadata JSON", status);
    }
}

function threadSubject(messages: ApiMetadataMessage[] | null | undefined): string {
    if (!messages) return "";
    for (const message of messages) {
        const headers = message.payload?.headers;
        if (!headers) continue;
        for (const header of headers) {
            if (header.name.toLowerCase() !== "subject") continue;
            const subject = decodeHeader(unfold(header.value));
            if (subject.length > 0) return subject;
        }
    }
    return "";
}

function multipartBoundary(contentType: string | undefined): string | null {
    if (contentType === undefined) return null;
    const firstSemi = contentType.indexOf(";");
    if (firstSemi < 0) return null;
    if (!contentType.slice(0, firstSemi).trim().toLowerCase().startsWith("multipart/")) return null;
    let position = firstSemi + 1;
    while (position < contentType.length) {
        while (position < contentType.length && (contentType.charAt(position) === ";" || isSpaceOrTab(contentType.charCodeAt(position)))) {
            position += 1;
        }
        if (position >= contentType.length) break;
        const equals = contentType.indexOf("=", position);
        const nextSemi = contentType.indexOf(";", position);
        if (equals < 0 || (nextSemi >= 0 && nextSemi < equals)) {
            if (nextSemi < 0) break;
            position = nextSemi + 1;
            continue;
        }
        const key = contentType.slice(position, equals).trim().toLowerCase();
        let valueStart = equals + 1;
        while (valueStart < contentType.length && isSpaceOrTab(contentType.charCodeAt(valueStart))) valueStart += 1;
        let value = "";
        if (valueStart < contentType.length && contentType.charAt(valueStart) === "\"") {
            let cursor = valueStart + 1;
            let closed = false;
            while (cursor < contentType.length) {
                const ch = contentType.charAt(cursor);
                if (ch === "\\" && cursor + 1 < contentType.length) {
                    value += contentType.charAt(cursor + 1);
                    cursor += 2;
                    continue;
                }
                if (ch === "\"") {
                    closed = true;
                    cursor += 1;
                    break;
                }
                value += ch;
                cursor += 1;
            }
            if (!closed) return null;
            const after = contentType.indexOf(";", cursor);
            position = after < 0 ? contentType.length : after + 1;
        } else {
            const end = contentType.indexOf(";", valueStart);
            value = contentType.slice(valueStart, end < 0 ? contentType.length : end).trim();
            position = end < 0 ? contentType.length : end + 1;
        }
        if (key === "boundary") return value.length > 0 ? value : null;
    }
    return null;
}

function splitMultipartParts(body: string, boundary: string): string[] | null {
    const delimiter = "--" + boundary;
    const parts: string[] = [];
    let partStart = -1;
    let lineStart = 0;

    while (lineStart < body.length) {
        const nextLf = body.indexOf("\n", lineStart);
        const rawLineEnd = nextLf < 0 ? body.length : nextLf;
        const lineEnd = rawLineEnd > lineStart && body.charCodeAt(rawLineEnd - 1) === 0x0d
            ? rawLineEnd - 1
            : rawLineEnd;
        const line = body.slice(lineStart, lineEnd);

        if (line.startsWith(delimiter)) {
            const rest = line.slice(delimiter.length);
            const isClose = rest.startsWith("--") && trimSpacesAndTabs(rest.slice(2)) === "";
            const isOpen = trimSpacesAndTabs(rest) === "";
            if (isClose || isOpen) {
                if (partStart >= 0) {
                    const partEnd = Math.max(partStart, prevLineEnd(body, lineStart));
                    parts.push(body.slice(partStart, partEnd));
                }
                if (isClose) return parts;
                if (nextLf < 0) return null;
                partStart = nextLf + 1;
            }
        }

        if (nextLf < 0) break;
        lineStart = nextLf + 1;
    }

    return null;
}

function prevLineEnd(body: string, lineStart: number): number {
    if (lineStart >= 2 && body.charCodeAt(lineStart - 2) === 0x0d && body.charCodeAt(lineStart - 1) === 0x0a) {
        return lineStart - 2;
    }
    if (lineStart >= 1 && body.charCodeAt(lineStart - 1) === 0x0a) {
        return lineStart - 1;
    }
    return lineStart;
}

// An empty-body inner HTTP response immediately before `--boundary` loses its blank-line
// terminator when `splitMultipartParts` strips the boundary's leading CRLF/LF, leaving a
// single trailing line break at the end of the headers.
function splitInnerHttpResponse(text: string): HeaderBodySplit | null {
    const split = splitHeaderBody(text);
    if (split !== null) return split;
    if (text.endsWith("\r\n")) return { headers: text.slice(0, text.length - 2), body: "" };
    if (text.endsWith("\n")) return { headers: text.slice(0, text.length - 1), body: "" };
    return null;
}

function splitHeaderBody(text: string): HeaderBodySplit | null {
    const crlf = text.indexOf("\r\n\r\n");
    const lf = text.indexOf("\n\n");
    if (crlf >= 0 && (lf < 0 || crlf < lf)) {
        return { headers: text.slice(0, crlf), body: text.slice(crlf + 4) };
    }
    if (lf >= 0) {
        return { headers: text.slice(0, lf), body: text.slice(lf + 2) };
    }
    return null;
}

function mimeHeaderValue(headers: string, name: string): string {
    const expected = name.toLowerCase();
    for (const rawLine of headers.split("\n")) {
        const line = rawLine.endsWith("\r") ? rawLine.slice(0, rawLine.length - 1) : rawLine;
        const colon = line.indexOf(":");
        if (colon < 0) continue;
        if (line.slice(0, colon).trim().toLowerCase() !== expected) continue;
        return line.slice(colon + 1).trim();
    }
    return "";
}

function parseHttpStatusLine(headers: string): HttpStatusLine | null {
    const cr = headers.indexOf("\r");
    const lf = headers.indexOf("\n");
    let end = headers.length;
    if (cr >= 0 && cr < end) end = cr;
    if (lf >= 0 && lf < end) end = lf;
    const line = headers.slice(0, end).trim();
    if (!line.startsWith("HTTP/")) return null;
    const firstSpace = line.indexOf(" ");
    if (firstSpace < 0) return null;
    const rest = line.slice(firstSpace + 1).trim();
    const secondSpace = rest.indexOf(" ");
    const codeText = secondSpace < 0 ? rest : rest.slice(0, secondSpace);
    if (!/^[0-9]{3}$/.test(codeText)) return null;
    const status = parseInt(codeText, 10);
    if (status < 100 || status > 599) return null;
    const statusText = secondSpace < 0 ? "" : rest.slice(secondSpace + 1).trim();
    return { status: status, statusText: statusText };
}

function contentIdThread(contentId: string, chunk: string[]): string | null {
    let value = stripAngleBrackets(contentId.trim());
    if (value.startsWith("response-")) {
        value = stripAngleBrackets(value.slice("response-".length).trim());
    }
    if (!value.startsWith("item-")) return null;
    const indexText = value.slice("item-".length);
    if (!/^[0-9]+$/.test(indexText)) return null;
    const index = parseInt(indexText, 10);
    if (index < 0 || index >= chunk.length) return null;
    return chunk[index];
}

function stripAngleBrackets(value: string): string {
    if (value.startsWith("<") && value.endsWith(">")) {
        return value.slice(1, value.length - 1).trim();
    }
    return value;
}

function requireOk(response: Response): Response {
    if (response.ok) return response;
    throw gmailHttpError(response.status, response.statusText, response.body);
}

function gmailHttpError(status: number, statusText: string, rawBody: string): GmailError {
    let code = status === 401 ? "unauthorized" : "http_error";
    let message = "Gmail request failed: HTTP " + status.toString() + " " + statusText;
    const trimmed = rawBody.trim();
    if (trimmed.startsWith("{")) {
        try {
            const envelope = JSON.parse(trimmed) as GoogleErrorEnvelope;
            const body = envelope.error;
            if (body !== undefined) {
                const errors = body.errors;
                const bodyStatus = body.status;
                const bodyMessage = body.message;
                if (errors !== undefined && errors.length > 0) {
                    const reason = errors[0].reason;
                    if (reason !== undefined) code = reason;
                } else if (bodyStatus !== undefined) {
                    code = bodyStatus;
                }
                if (bodyMessage !== undefined) message = bodyMessage;
            }
        } catch {
            // Fall back to the HTTP status message when the error body is not a GoogleErrorEnvelope.
        }
    }
    return new GmailError(code, message, status);
}

function applyPage(query: Map<string, string>, limit: number | undefined, pageToken: string | undefined, fallback: number, max: number): void {
    query.set("maxResults", bounded(limit, fallback, 1, max).toString());
    putQuery(query, "pageToken", pageToken);
}

function putQuery(query: Map<string, string>, name: string, value: string | undefined): void {
    if (value !== undefined) query.set(name, value);
}

function putBool(query: Map<string, string>, name: string, value: boolean | undefined): void {
    if (value !== undefined) query.set(name, value ? "true" : "false");
}

function bounded(value: number | undefined, fallback: number, min: number, max: number): number {
    const actual = value ?? fallback;
    if (actual < min) return min;
    if (actual > max) return max;
    return actual;
}

function basename(path: string): string {
    const parts = path.split("/");
    return parts.length === 0 ? "attachment" : parts[parts.length - 1];
}

// The name sits inside a quoted string, where a `"` would end it and a `\` would escape what follows.
function validateFilename(filename: string): void {
    validateHeader(filename);
    if (filename.includes("\"") || filename.includes("\\")) {
        throw new GmailError("invalid_attachment_filename", "attachment filenames must not contain a double quote or a backslash", 0);
    }
}

function validateHeader(value: string): void {
    if (value.includes("\r") || value.includes("\n")) throw new GmailError("invalid_header", "mail headers must not contain CR or LF", 0);
}

function encodeRawMessage(value: string): string {
    return new TextEncoder().encode(value).toBase64({ alphabet: "base64url", omitPadding: true });
}
