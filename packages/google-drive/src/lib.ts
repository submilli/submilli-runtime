import {
    get,
    post,
    patch,
    put,
    delete as del,
    download,
    DownloadOptions,
    DownloadResult,
    Response,
} from "submilli:http";
import { exists, readBytes, stat } from "submilli:fs";
import { encodeComponent, encodeQuery, parse } from "submilli:url";
import secrets from "submilli:secrets";
import { check } from "submilli:security";

const GOOGLE_API = "https://www.googleapis.com/";
const API = GOOGLE_API + "drive/v3";
const UPLOAD_API = GOOGLE_API + "upload/drive/v3";
const CHUNK_SIZE = 8388608;
const DOWNLOAD_MAX_BYTES = 52428800;
// Exactly one `@` between two runs of printable ASCII, without the characters RFC 5322 reserves
// for address syntax, `()<>[]:;\,"`, so one value names one account.
const BARE_ADDRESS = /^[!#-'*+\-.\/0-9=?A-Z^_`a-z{|}~]+@[!#-'*+\-.\/0-9=?A-Z^_`a-z{|}~]+$/;
const DOMAIN_NAME = /^[A-Za-z0-9.-]+$/;
// The dots that end a fully qualified domain. The name is the same without them.
const TRAILING_DOTS = /\.+$/;
// One Drive file or folder ID, or an alias such as `root`.
const DRIVE_ID = /^[A-Za-z0-9_-]+$/;
// Drive comment and reply IDs (allows dots for legacy IDs, excluding `.` and `..`).
const COMMENT_RESOURCE_ID = /^[A-Za-z0-9._-]+$/;
const FILE_FIELDS = "id,name,mimeType,size,createdTime,modifiedTime,webViewLink,webContentLink,parents,trashed,starred,driveId,description";
const AUTHOR_FIELDS = "author(displayName,emailAddress,photoLink,me)";
const REPLY_FIELDS = "id,content,htmlContent,createdTime,modifiedTime,deleted,action," + AUTHOR_FIELDS;
const COMMENT_FIELDS = "id,content,htmlContent,createdTime,modifiedTime,deleted,resolved,anchor,quotedFileContent(mimeType,value)," + AUTHOR_FIELDS + ",replies(" + REPLY_FIELDS + ")";

/** A Google Drive API or file-transfer error with stable fields. */
export class DriveError extends Error {
    code: string;
    status: number;

    constructor(code: string, message: string, status: number) {
        super(message);
        this.name = "DriveError";
        this.code = code;
        this.status = status;
    }
}

/** Token pagination shared by Drive list methods. */
export interface PageOptions {
    /** Maximum items per page. */
    limit?: number;
    /** Continuation token from a previous page's `nextPageToken`. */
    pageToken?: string;
}

/** One page of values and an explicit continuation token. */
export interface Page<T> {
    /** Items on this page. */
    items: T[];
    /** Token for the next page; empty string when there are no more pages. */
    nextPageToken: string;
}

/** Curated Google Drive file metadata. */
export interface DriveFile {
    /** Stable Drive file id. */
    id: string;
    /** File name. */
    name: string;
    /** MIME type; native Google files use `application/vnd.google-apps.*`. */
    mimeType: string;
    /** Size in bytes; 0 for native Google files and folders. */
    size: number;
    /** Creation time, RFC 3339; empty string when absent. */
    createdTime: string;
    /** Last modification time, RFC 3339; empty string when absent. */
    modifiedTime: string;
    /** Browser URL for viewing the file in the Drive UI; empty string when absent. */
    webViewLink: string;
    /** Direct download URL for binary content; empty for native Google files. */
    webContentLink: string;
    /** Ids of parent folders; empty array when absent. */
    parents: string[];
    /** Whether the file is in the trash. */
    trashed: boolean;
    /** Whether the user starred the file. */
    starred: boolean;
    /** Id of the containing Shared Drive; empty string for My Drive files. */
    driveId: string;
    /** User-visible description; empty string when absent. */
    description: string;
}

interface ApiFile {
    id: string;
    name: string;
    mimeType: string;
    size?: string | null;
    createdTime?: string | null;
    modifiedTime?: string | null;
    webViewLink?: string | null;
    webContentLink?: string | null;
    parents?: string[] | null;
    trashed?: boolean | null;
    starred?: boolean | null;
    driveId?: string | null;
    description?: string | null;
}

interface FileListResponse {
    files?: ApiFile[];
    nextPageToken?: string;
}

interface UploadDestinationMetadata {
    mimeType: string;
    driveId?: string | null;
}

/** Structured and raw Drive file-search options. */
export interface SearchFilesOptions {
    /** Match files whose name contains this substring. */
    nameContains?: string;
    /** Match files with exactly this MIME type. */
    mimeType?: string;
    /** Match files whose parent folder has this id. */
    parentId?: string;
    /** Match by trashed state; when unset, trashed files are excluded. */
    trashed?: boolean;
    /** Match by starred state. */
    starred?: boolean;
    /** Extra Drive query-language clause, AND-ed with the structured filters. */
    rawQuery?: string;
    /** Restrict the search to this Shared Drive. */
    driveId?: string;
    /** Maximum files per page, 1-1000; default 20. */
    limit?: number;
    /** Continuation token from a previous page's `nextPageToken`. */
    pageToken?: string;
    /** Drive sort order, e.g. "modifiedTime desc" or "name". */
    orderBy?: string;
}

/** Recent-file listing options. */
export interface RecentFilesOptions {
    /** Restrict the listing to this Shared Drive. */
    driveId?: string;
    /** Maximum files per page, 1-100; default 20. */
    limit?: number;
    /** Continuation token from a previous page's `nextPageToken`. */
    pageToken?: string;
}

/** Download and export options. */
export interface FileDownloadOptions {
    /** MIME type to export a native Google file as; required for `application/vnd.google-apps.*` files. */
    exportMimeType?: string;
    /** Replace the destination VFS file if it already exists. */
    overwrite?: boolean;
    /** Non-negative integer byte limit; defaults to 50 MiB (52428800). The runtime tier limit still applies. */
    maxBytes?: number;
}

/** Resumable upload metadata and Shared Drive placement. */
export interface FileUploadOptions {
    /** Name for the uploaded file. */
    name: string;
    /** MIME type of the uploaded content. */
    mimeType: string;
    /** Id of the parent folder; uploads to My Drive root when unset. */
    parentId?: string;
    /** Set when uploading into a Shared Drive. */
    driveId?: string;
}

interface FileUploadMetadata {
    name: string;
    parents?: string[];
}

interface FileCreateBody {
    name: string;
    mimeType: string;
    parents?: string[];
}

interface FileCopyBody {
    name?: string;
    parents?: string[];
}

/** Options for copying a Drive file. */
export interface FileCopyOptions {
    /** Name for the copy; defaults to the source file's name. */
    name?: string;
    /** Id of the folder to place the copy in. */
    parentId?: string;
}

/** A Drive permission. */
export interface Permission {
    /** Permission id, used to remove the permission. */
    id: string;
    /** Principal kind: "user", "group", "domain", or "anyone". */
    type: string;
    /** Granted role, e.g. "owner", "writer", "commenter", "reader". */
    role: string;
    /** Email of the user or group principal; empty string otherwise. */
    emailAddress: string;
    /** Domain of a domain principal; empty string otherwise. */
    domain: string;
    /** Human-readable principal name; empty string when absent. */
    displayName: string;
    /** For domain/anyone permissions, whether the file appears in search results. */
    allowFileDiscovery: boolean;
    /** When the permission expires, RFC 3339; empty string if it does not expire. */
    expirationTime: string;
}

interface ApiPermission {
    id: string;
    type: string;
    role: string;
    emailAddress?: string | null;
    domain?: string | null;
    displayName?: string | null;
    allowFileDiscovery?: boolean | null;
    expirationTime?: string | null;
}

interface PermissionListResponse {
    permissions?: ApiPermission[];
}

/** Principal and role for a new Drive permission. */
export interface ShareFileInput {
    /** Principal kind: "user", "group", "domain", or "anyone". */
    type: string;
    /** Role to grant: "reader", "commenter", or "writer". */
    role: string;
    /** Email of the user or group principal; required for type "user"/"group". */
    emailAddress?: string;
    /** Domain to share with; required for type "domain". */
    domain?: string;
    /** For domain/anyone permissions, let the file appear in search results. */
    allowFileDiscovery?: boolean;
    /** Email a user or group about the share; defaults to true. Ignored for domain and anyone. */
    sendNotificationEmail?: boolean;
}

interface PermissionCreateBody {
    type: string;
    role: string;
    emailAddress?: string;
    domain?: string;
    allowFileDiscovery?: boolean;
}

/** Author of a Drive comment or reply. */
export interface CommentAuthor {
    /** Display name of the user; empty string when absent. */
    displayName: string;
    /** Email address of the user; empty string when omitted by Drive. */
    emailAddress: string;
    /** Profile photo URL; empty string when absent. */
    photoLink: string;
    /** Whether this user is the authenticated user. */
    me: boolean;
}

/** Snippet of file content quoted by a comment for context. */
export interface QuotedFileContent {
    /** MIME type of the quoted content (e.g. `"text/html"` or `"text/plain"`). */
    mimeType: string;
    /** Quoted content snippet. */
    value: string;
}

/** Action a comment reply can perform on its parent comment. */
export type ReplyAction = "resolve" | "reopen";

/** A reply on a Google Drive comment (Docs, Sheets, Slides, and Drive files). */
export interface CommentReply {
    /** Stable reply ID. */
    id: string;
    /** Plain-text content of the reply; may be empty for action-only resolve/reopen replies. */
    content: string;
    /** HTML-formatted content of the reply; empty string when absent. */
    htmlContent: string;
    /** Creation time, RFC 3339; empty string when absent. */
    createdTime: string;
    /** Last modification time, RFC 3339; empty string when absent. */
    modifiedTime: string;
    /** Whether the reply has been deleted. */
    deleted: boolean;
    /** Action performed on the parent comment (`"resolve"`, `"reopen"`, or `""`). */
    action: string;
    /** Author of the reply. */
    author: CommentAuthor;
}

/** A comment on a Google Drive file (including Google Docs, Sheets, and Slides). */
export interface DriveComment {
    /** Stable comment ID. */
    id: string;
    /** Plain-text content of the comment. */
    content: string;
    /** HTML-formatted content of the comment; empty string when absent. */
    htmlContent: string;
    /** Creation time, RFC 3339; empty string when absent. */
    createdTime: string;
    /** Last modification time, RFC 3339; empty string when absent. */
    modifiedTime: string;
    /** Whether the comment has been deleted. */
    deleted: boolean;
    /** Whether the comment has been resolved. */
    resolved: boolean;
    /** Opaque Drive region anchor string; empty string for unanchored comments. */
    anchor: string;
    /** Quoted file snippet for context, or `null` when absent. */
    quotedFileContent: QuotedFileContent | null;
    /** Author of the comment. */
    author: CommentAuthor;
    /** Replies to this comment in Drive order. */
    replies: CommentReply[];
}

/** Options for listing comments on a Drive file. */
export interface ListCommentsOptions {
    /** Include deleted comments (returned with `deleted: true`); defaults to `false`. */
    includeDeleted?: boolean;
    /** Minimum `modifiedTime` filter (RFC 3339 timestamp). */
    startModifiedTime?: string;
    /** Maximum comments per page, 1-100; default 20. */
    limit?: number;
    /** Continuation token from a previous page's `nextPageToken`. */
    pageToken?: string;
}

/** Options for fetching a single comment. */
export interface GetCommentOptions {
    /** Return the comment even if deleted; defaults to `false`. */
    includeDeleted?: boolean;
}

/** Input for creating a new comment on a Drive file. */
export interface CreateCommentInput {
    /** Plain-text content of the comment (must be non-empty). */
    content: string;
    /** Optional quoted snippet from the file for context. */
    quotedFileContent?: QuotedFileContent;
    /** Optional opaque Drive anchor string positioning the comment. */
    anchor?: string;
}

/** Input for replying to, resolving, or reopening a Drive comment. */
export interface CreateReplyInput {
    /** Plain-text reply body; required unless `action` is `"resolve"` or `"reopen"`. */
    content?: string;
    /** Optional action to `"resolve"` or `"reopen"` the parent comment. */
    action?: ReplyAction;
}

interface ApiCommentAuthor {
    displayName?: string | null;
    emailAddress?: string | null;
    photoLink?: string | null;
    me?: boolean | null;
}

interface ApiQuotedFileContent {
    mimeType?: string | null;
    value?: string | null;
}

interface ApiCommentReply {
    id: string;
    content?: string | null;
    htmlContent?: string | null;
    createdTime?: string | null;
    modifiedTime?: string | null;
    deleted?: boolean | null;
    action?: string | null;
    author?: ApiCommentAuthor | null;
}

interface ApiComment {
    id: string;
    content?: string | null;
    htmlContent?: string | null;
    createdTime?: string | null;
    modifiedTime?: string | null;
    deleted?: boolean | null;
    resolved?: boolean | null;
    anchor?: string | null;
    quotedFileContent?: ApiQuotedFileContent | null;
    author?: ApiCommentAuthor | null;
    replies?: ApiCommentReply[] | null;
}

interface CommentListResponse {
    comments?: ApiComment[];
    nextPageToken?: string;
}

interface CommentCreateBody {
    content: string;
    quotedFileContent?: QuotedFileContent;
    anchor?: string;
}

interface ContentUpdateBody {
    content: string;
}

interface ReplyCreateBody {
    content?: string;
    action?: ReplyAction;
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
 * Fetch one Drive file, returning null when absent.
  * @param fileId Drive file ID.
  * @returns The file's metadata, or `null` when it does not exist.
 * @capability submilli/google-drive.getFile { fileId: string }
 */
export function getFile(fileId: string): DriveFile | null {
    check("submilli/google-drive.getFile", { fileId: fileId });
    return fetchFile(fileId);
}

/**
 * Search Drive files with structured filters plus an optional raw Drive query.
 * Shared Drive searches set `driveId` and use `corpora=drive`.
  * @param options Optional name, MIME type, parent folder, trashed/starred filters, raw Drive query, Shared Drive, page size (1-1000, default 20), continuation token, and sort order; omit it to list non-trashed files with the defaults.
  * @returns One page of matching files; `items` is empty when nothing matches and `nextPageToken` is empty on the last page.
 * @capability submilli/google-drive.searchFiles {}
 */
export function searchFiles(options: Readonly<SearchFilesOptions> = {}): Page<DriveFile> {
    const { limit, pageToken, orderBy, nameContains, mimeType, parentId, starred, trashed, rawQuery, driveId } = options;
    check("submilli/google-drive.searchFiles", {});
    const query = new Map<string, string>();
    query.set("fields", "nextPageToken,files(" + FILE_FIELDS + ")");
    query.set("pageSize", bounded(limit, 20, 1, 1000).toString());
    const clauses: string[] = [];
    putQuery(query, "pageToken", pageToken);
    putQuery(query, "orderBy", orderBy);
    if (nameContains !== undefined) clauses.push("name contains '" + escapeQuery(nameContains) + "'");
    if (mimeType !== undefined) clauses.push("mimeType = '" + escapeQuery(mimeType) + "'");
    if (parentId !== undefined) clauses.push("'" + escapeQuery(parentId) + "' in parents");
    if (starred !== undefined) clauses.push("starred = " + (starred ? "true" : "false"));
    // Trashed files are left out unless the caller asks about them.
    clauses.push("trashed = " + (trashed === true ? "true" : "false"));
    if (rawQuery !== undefined && rawQuery.length > 0) clauses.push("(" + rawQuery + ")");
    applySharedDrive(query, driveId);
    if (clauses.length > 0) query.set("q", clauses.join(" and "));
    const data = driveGet("/files", query).json<FileListResponse>();
    return filePage(data);
}

/**
 * List recently modified, non-trashed files.
  * @param options Optional Shared Drive, page size (1-100, default 20), and continuation token; omit it to use the defaults.
  * @returns One page of files ordered by last modification, newest first; `nextPageToken` is empty on the last page.
 * @capability submilli/google-drive.listRecentFiles {}
 */
export function listRecentFiles(options: Readonly<RecentFilesOptions> = {}): Page<DriveFile> {
    const { limit, pageToken, driveId } = options;
    check("submilli/google-drive.listRecentFiles", {});
    return searchFiles({
        limit: bounded(limit, 20, 1, 100),
        orderBy: "modifiedTime desc",
        pageToken: pageToken,
        driveId: driveId,
    });
}

/**
 * Read a text file or export a Google Doc as UTF-8 text.
  * @param fileId Drive file ID of a text file (`text/*`, JSON, or XML) or a Google Doc.
  * @returns The file's text content; a Google Doc is exported as plain text. Throws `DriveError` `unsupported_mime_type` for other file types.
 * @capability submilli/google-drive.readText { fileId: string }
 */
export function readText(fileId: string): string {
    check("submilli/google-drive.readText", { fileId: fileId });
    const file = fetchFile(fileId);
    if (file === null) throw new DriveError("not_found", "Drive file was not found", 404);
    let path = "/files/" + encodeComponent(fileId);
    const query = new Map<string, string>();
    if (file.mimeType === "application/vnd.google-apps.document") {
        path += "/export";
        query.set("mimeType", "text/plain");
    } else if (file.mimeType.startsWith("text/") || file.mimeType === "application/json" || file.mimeType === "application/xml") {
        query.set("alt", "media");
    } else {
        throw new DriveError("unsupported_mime_type", "readText supports text files and Google Docs, not " + file.mimeType, 0);
    }
    return driveGet(path, query).body;
}

/**
 * Stream a Drive file or native-document export into the VFS.
 * The caller's `fs.write` rule checks the normalized destination and byte limit.
 * The package capability retains the caller's original `path` for compatibility.
  * @param fileId Drive file ID to download.
  * @param path Destination path in the session VFS.
  * @param options Optional export MIME type (required for native Google files), overwrite flag, and byte limit; omit it to download binary content without overwriting.
  * @returns The download result for the file saved at `path`; throws `DriveError` `download_failed` on a non-2xx response.
 * @capability submilli/google-drive.downloadFile { fileId: string, path: string }
 * @capability fs.write { path: string, max_bytes: number }
 */
export function downloadFile(fileId: string, path: string, options: Readonly<FileDownloadOptions> = {}): DownloadResult {
    const { exportMimeType, overwrite, maxBytes: requestedMaxBytes } = options;
    const maxBytes = requestedMaxBytes ?? DOWNLOAD_MAX_BYTES;
    if (!Number.isSafeInteger(maxBytes) || maxBytes < 0) {
        throw new RangeError("maxBytes must be a non-negative safe integer");
    }
    check("submilli/google-drive.downloadFile", { fileId: fileId, path: path });
    check("fs.write", { path: path, max_bytes: maxBytes });
    const file = fetchFile(fileId);
    if (file === null) throw new DriveError("not_found", "Drive file was not found", 404);
    let endpoint = "/files/" + encodeComponent(fileId);
    const query = new Map<string, string>();
    if (file.mimeType.startsWith("application/vnd.google-apps.")) {
        if (exportMimeType === undefined) {
            throw new DriveError("export_mime_type_required", "native Google files require exportMimeType", 0);
        }
        endpoint += "/export";
        query.set("mimeType", exportMimeType);
    } else {
        query.set("alt", "media");
    }
    const encoded = encodeQuery(query);
    const downloadOptions: DownloadOptions = { headers: authHeaders(), overwrite: overwrite, maxBytes: maxBytes };
    const result = download(API + endpoint + "?" + encoded, path, downloadOptions);
    if (result.status < 200 || result.status >= 300) {
        throw new DriveError("download_failed", "Drive download failed with HTTP " + result.status.toString(), result.status);
    }
    return result;
}

/**
 * Upload a VFS file using Google's resumable protocol and fixed 8 MiB chunks.
 * `parentId` in the check is the destination folder as the caller named it, or "" when the caller
 * names none and the file goes to My Drive root. The alias `root` names that folder too, so a rule
 * on `parentId` lists the folders it allows.
  * @param sourcePath Path of the VFS file to upload.
  * @param options Name and MIME type for the uploaded file, with optional parent folder ID and Shared Drive ID.
  * @returns The metadata of the created Drive file.
 * @capability submilli/google-drive.uploadFile { path: string, parentId: string, driveId: string }
 */
export function uploadFile(sourcePath: string, options: Readonly<FileUploadOptions>): DriveFile {
    const { name, mimeType, parentId: requestedParentId, driveId } = options;
    const parentId = destinationFolderId(requestedParentId);
    const destinationDrive = uploadDestinationDrive(parentId, driveId);
    check("submilli/google-drive.uploadFile", { path: sourcePath, parentId: parentId, driveId: destinationDrive });
    const source = exists(sourcePath) ? stat(sourcePath) : undefined;
    if (source === undefined || source.kind !== "file") throw new DriveError("source_not_found", "upload source is not a VFS file", 0);
    const sourceSize = source.size;
    const metadata: FileUploadMetadata = { name: name };
    if (parentId.length > 0) metadata.parents = [parentId];
    const query = new Map<string, string>();
    query.set("uploadType", "resumable");
    query.set("fields", FILE_FIELDS);
    query.set("supportsAllDrives", "true");
    const headers = authHeaders();
    headers.set("X-Upload-Content-Type", mimeType);
    headers.set("X-Upload-Content-Length", sourceSize.toString());
    const sessionResponse = post(UPLOAD_API + "/files?" + encodeQuery(query), metadata, headers);
    requireOk(sessionResponse);
    const location = sessionResponse.headers.get("location");
    if (location === undefined) throw new DriveError("missing_upload_location", "Drive did not return a resumable upload location", sessionResponse.status);
    const uploadLocation = validateUploadLocation(location);
    if (sourceSize === 0) {
        const emptyHeaders = authHeaders();
        emptyHeaders.set("Content-Type", mimeType);
        emptyHeaders.set("Content-Length", "0");
        const response = put(GOOGLE_API + uploadLocation, new Uint8Array([]), emptyHeaders);
        requireOk(response);
        return fileFrom(response.json<ApiFile>());
    }
    let offset = 0;
    while (offset < sourceSize) {
        const length = sourceSize - offset > CHUNK_SIZE ? CHUNK_SIZE : sourceSize - offset;
        const chunk = readBytes(sourcePath, offset, length);
        const end = offset + chunk.length - 1;
        const chunkHeaders = authHeaders();
        chunkHeaders.set("Content-Type", mimeType);
        chunkHeaders.set("Content-Length", chunk.length.toString());
        chunkHeaders.set("Content-Range", "bytes " + offset.toString() + "-" + end.toString() + "/" + sourceSize.toString());
        const response = put(GOOGLE_API + uploadLocation, chunk, chunkHeaders);
        if (response.status === 308) {
            offset += chunk.length;
        } else {
            requireOk(response);
            return fileFrom(response.json<ApiFile>());
        }
    }
    throw new DriveError("upload_incomplete", "Drive did not finalize the resumable upload", 0);
}

/**
 * Create a folder, optionally under a parent.
  * @param name Folder name.
  * @param parentId ID of the parent folder; the empty string creates the folder in My Drive root.
  * @returns The created folder's metadata.
 * @capability submilli/google-drive.createFolder { parentId: string }
 */
export function createFolder(name: string, parentId: string = ""): DriveFile {
    const folderId = destinationFolderId(parentId);
    check("submilli/google-drive.createFolder", { parentId: folderId });
    const body: FileCreateBody = {
        name: name,
        mimeType: "application/vnd.google-apps.folder",
    };
    if (folderId.length > 0) body.parents = [folderId];
    const query = new Map<string, string>();
    query.set("fields", FILE_FIELDS);
    query.set("supportsAllDrives", "true");
    const response = post(API + "/files?" + encodeQuery(query), body, authHeaders());
    requireOk(response);
    return fileFrom(response.json<ApiFile>());
}

/**
 * Copy a file with an optional new name or parent. `parentId` in the check is the destination
 * folder, or "" when the copy stays beside the source.
  * @param fileId ID of the file to copy.
  * @param options Optional name for the copy and destination folder ID; omit it to copy with the source's name beside the source.
  * @returns The metadata of the new copy.
 * @capability submilli/google-drive.copyFile { fileId: string, parentId: string }
 */
export function copyFile(fileId: string, options: Readonly<FileCopyOptions> = {}): DriveFile {
    const { name, parentId: requestedParentId } = options;
    const parentId = destinationFolderId(requestedParentId);
    check("submilli/google-drive.copyFile", { fileId: fileId, parentId: parentId });
    const body: FileCopyBody = { name: name };
    if (parentId.length > 0) body.parents = [parentId];
    const query = mutationQuery();
    const response = post(API + "/files/" + encodeComponent(fileId) + "/copy?" + encodeQuery(query), body, authHeaders());
    requireOk(response);
    return fileFrom(response.json<ApiFile>());
}

/**
 * Rename a file.
  * @param fileId ID of the file to rename.
  * @param name New file name.
  * @returns The file's metadata after the rename.
 * @capability submilli/google-drive.renameFile { fileId: string }
 */
export function renameFile(fileId: string, name: string): DriveFile {
    check("submilli/google-drive.renameFile", { fileId: fileId });
    return patchFile(fileId, { name: name });
}

/**
 * Move a file to one parent, removing its current parents.
  * @param fileId ID of the file to move.
  * @param parentId ID of the destination folder; must be non-empty.
  * @returns The file's metadata after the move.
 * @capability submilli/google-drive.moveFile { fileId: string, parentId: string }
 */
export function moveFile(fileId: string, parentId: string): DriveFile {
    const folderId = destinationFolderId(parentId);
    if (folderId.length === 0) throw new DriveError("invalid_parent", "moveFile requires a parent folder ID", 0);
    check("submilli/google-drive.moveFile", { fileId: fileId, parentId: folderId });
    const current = fetchFile(fileId);
    if (current === null) throw new DriveError("not_found", "Drive file was not found", 404);
    const query = mutationQuery();
    query.set("addParents", folderId);
    if (current.parents.length > 0) query.set("removeParents", current.parents.join(","));
    // ts-rust refuses a literal `{}` as the body (SUB-2906).
    const noChanges: object = {};
    const response = patch(API + "/files/" + encodeComponent(fileId) + "?" + encodeQuery(query), noChanges, authHeaders());
    requireOk(response);
    return fileFrom(response.json<ApiFile>());
}

/**
 * Move a file to trash. This package intentionally has no permanent-delete API for files.
  * @param fileId ID of the file to trash.
  * @returns The file's metadata, with `trashed` set to true.
 * @capability submilli/google-drive.trashFile { fileId: string }
 */
export function trashFile(fileId: string): DriveFile {
    check("submilli/google-drive.trashFile", { fileId: fileId });
    return patchFile(fileId, { trashed: true });
}

/**
 * Restore a trashed file.
  * @param fileId ID of the file to restore from the trash.
  * @returns The file's metadata, with `trashed` set to false.
 * @capability submilli/google-drive.restoreFile { fileId: string }
 */
export function restoreFile(fileId: string): DriveFile {
    check("submilli/google-drive.restoreFile", { fileId: fileId });
    return patchFile(fileId, { trashed: false });
}

/**
 * List permissions on a Drive file.
  * @param fileId ID of the file whose permissions are listed.
  * @returns The file's permissions; an empty array when none are returned.
 * @capability submilli/google-drive.listPermissions { fileId: string }
 */
export function listPermissions(fileId: string): Permission[] {
    check("submilli/google-drive.listPermissions", { fileId: fileId });
    const query = new Map<string, string>();
    query.set("fields", "permissions(id,type,role,emailAddress,domain,displayName,allowFileDiscovery,expirationTime)");
    query.set("supportsAllDrives", "true");
    const data = driveGet("/files/" + encodeComponent(fileId) + "/permissions", query).json<PermissionListResponse>();
    const permissions: Permission[] = [];
    const items = data.permissions;
    if (items !== undefined) for (const item of items) permissions.push(permissionFrom(item));
    return permissions;
}

/**
 * Share a file with exactly one user, group, domain, or anyone principal. `principal` is the
 * lowercased email address for "user" and "group", the lowercased domain for "domain", and
 * "anyone" for "anyone". An input that sets `emailAddress`, `domain`, or `allowFileDiscovery`
 * for a type that does not use it is refused. `sendNotificationEmail` is true for a user or
 * group unless set to false; for the other types, which Drive does not email, it is ignored and
 * false. `allowFileDiscovery` is false when unset.
  * @param fileId ID of the file to share.
  * @param input Principal type, role (`reader`, `commenter`, or `writer`), the matching email address or domain, and optional discovery and notification flags.
  * @returns The created permission, including its `id` for `removePermission`.
 * @capability submilli/google-drive.shareFile { fileId: string, principal: string, type: string, role: string, sendNotificationEmail: boolean, allowFileDiscovery: boolean }
 */
export function shareFile(fileId: string, input: Readonly<ShareFileInput>): Permission {
    const { type: principalType, role, emailAddress, domain, allowFileDiscovery, sendNotificationEmail } = input;
    const principal = sharePrincipal(principalType, emailAddress, domain);
    const byEmail = takesEmailAddress(principalType);
    if (role !== "reader" && role !== "commenter" && role !== "writer") {
        throw new DriveError("invalid_permission_role", "permission role must be reader, commenter, or writer", 0);
    }
    if (byEmail && allowFileDiscovery !== undefined) {
        throw new DriveError("invalid_permission_principal", principalType + " permission does not take allowFileDiscovery", 0);
    }
    const discoverable = allowFileDiscovery === true;
    // Drive emails only a user or a group, so no other share is reported or sent as notifying.
    const notify = byEmail && sendNotificationEmail !== false;
    check("submilli/google-drive.shareFile", {
        fileId: fileId, principal: principal, type: principalType, role: role,
        sendNotificationEmail: notify, allowFileDiscovery: discoverable,
    });
    const body: PermissionCreateBody = { type: principalType, role: role };
    const query = new Map<string, string>();
    query.set("fields", "id,type,role,emailAddress,domain,displayName,allowFileDiscovery,expirationTime");
    query.set("supportsAllDrives", "true");
    if (byEmail) {
        body.emailAddress = principal;
        query.set("sendNotificationEmail", notify ? "true" : "false");
    } else {
        body.allowFileDiscovery = discoverable;
    }
    if (principalType === "domain") body.domain = principal;
    const response = post(API + "/files/" + encodeComponent(fileId) + "/permissions?" + encodeQuery(query), body, authHeaders());
    requireOk(response);
    return permissionFrom(response.json<ApiPermission>());
}

// The one principal a permission of this type names, in the one spelling policy reads. A field
// the type does not use is refused rather than dropped: sent beside the checked principal, it
// would name a second one.
function sharePrincipal(principalType: string, emailAddress: string | undefined, domain: string | undefined): string {
    if (takesEmailAddress(principalType)) {
        if (domain !== undefined) throw invalidPrincipal(principalType + " permission does not take a domain");
        if (emailAddress === undefined || !BARE_ADDRESS.test(emailAddress)) {
            throw invalidPrincipal(principalType + " permission requires emailAddress, one bare address such as dana@example.com");
        }
        const address = oneSpelling(emailAddress);
        if (address.endsWith("@")) throw invalidPrincipal(principalType + " permission requires emailAddress with a domain");
        return address;
    }
    if (principalType === "domain") {
        if (emailAddress !== undefined) throw invalidPrincipal("domain permission does not take emailAddress");
        if (domain === undefined || !DOMAIN_NAME.test(domain)) throw invalidPrincipal("domain permission requires domain, such as example.com");
        const name = oneSpelling(domain);
        if (name.length === 0) throw invalidPrincipal("domain permission requires domain, such as example.com");
        return name;
    }
    if (principalType === "anyone") {
        if (emailAddress !== undefined || domain !== undefined) throw invalidPrincipal("anyone permission takes neither emailAddress nor domain");
        return "anyone";
    }
    throw new DriveError("invalid_permission_type", "permission type must be user, group, domain, or anyone", 0);
}

function takesEmailAddress(principalType: string): boolean {
    return principalType === "user" || principalType === "group";
}

// A name is the same whatever its case and whether or not a dot ends its domain, so a rule naming
// one spelling would let another past.
function oneSpelling(name: string): string {
    return name.toLowerCase().replace(TRAILING_DOTS, "");
}

function invalidPrincipal(message: string): DriveError {
    return new DriveError("invalid_permission_principal", message, 0);
}

/**
 * Remove a permission from a Drive file.
  * @param fileId ID of the file whose permission is removed.
  * @param permissionId Permission ID from `Permission.id`; a permission that is already absent is not an error.
 * @capability submilli/google-drive.removePermission { fileId: string }
 */
export function removePermission(fileId: string, permissionId: string): void {
    check("submilli/google-drive.removePermission", { fileId: fileId });
    const query = new Map<string, string>();
    query.set("supportsAllDrives", "true");
    const response = del(
        API + "/files/" + encodeComponent(fileId) + "/permissions/" + encodeComponent(permissionId) + "?" + encodeQuery(query),
        authHeaders(),
    );
    if (response.status !== 404) requireOk(response);
}

/**
 * List comments (and their replies) on a Drive file, including Google Docs, Sheets, and Slides.
 * @param fileId Drive file ID (same as a Google Docs `documentId` or Google Sheets `spreadsheetId`).
 * @param options Optional `includeDeleted`, `startModifiedTime` (RFC 3339), `limit` (1-100, default 20; values above 100 are clamped to 100), and `pageToken`.
 * @returns One page of comments with inline replies; `nextPageToken` is empty on the last page.
 * @capability submilli/google-drive.listComments { fileId: string }
 */
export function listComments(fileId: string, options: Readonly<ListCommentsOptions> = {}): Page<DriveComment> {
    requireFileId(fileId);
    const { includeDeleted, startModifiedTime, limit, pageToken } = options;
    if (limit !== undefined && (!Number.isSafeInteger(limit) || limit < 1)) {
        throw new DriveError("invalid_limit", "limit must be a positive integer", 0);
    }
    let normalizedStartTime: string | undefined = undefined;
    if (startModifiedTime !== undefined) {
        normalizedStartTime = startModifiedTime.trim();
        if (normalizedStartTime.length === 0) {
            throw new DriveError("invalid_input", "startModifiedTime must be an RFC 3339 timestamp", 0);
        }
    }
    check("submilli/google-drive.listComments", { fileId: fileId });
    const query = fieldsQuery("nextPageToken,comments(" + COMMENT_FIELDS + ")");
    query.set("pageSize", bounded(limit, 20, 1, 100).toString());
    if (includeDeleted === true) query.set("includeDeleted", "true");
    putQuery(query, "startModifiedTime", normalizedStartTime);
    putQuery(query, "pageToken", pageToken);
    const data = driveGet(commentPath(fileId), query).json<CommentListResponse>();
    return commentPage(data);
}

/**
 * Fetch one comment (and its replies) on a Drive file, or `null` when not found.
 * @param fileId Drive file ID (same as a Google Docs `documentId` or Google Sheets `spreadsheetId`).
 * @param commentId Comment ID from `DriveComment.id`.
 * @param options Optional `includeDeleted` flag.
 * @returns The comment with its replies, or `null` on HTTP 404.
 * @capability submilli/google-drive.getComment { fileId: string, commentId: string }
 */
export function getComment(fileId: string, commentId: string, options: Readonly<GetCommentOptions> = {}): DriveComment | null {
    requireFileId(fileId);
    requireCommentId(commentId, "commentId");
    const { includeDeleted } = options;
    check("submilli/google-drive.getComment", { fileId: fileId, commentId: commentId });
    const query = fieldsQuery(COMMENT_FIELDS);
    if (includeDeleted === true) query.set("includeDeleted", "true");
    const response = driveRawGet(commentPath(fileId, commentId), query);
    if (response.status === 404) return null;
    requireOk(response);
    return commentFrom(response.json<ApiComment>());
}

/**
 * Create a new comment on a Drive file (Google Slides, PDF, image, or binary Drive file).
 * Note: For Google Docs and Google Sheets, prefer `@submilli/google-docs` / `@submilli/google-sheets`'s
 * `addComment` for native text- and cell-anchored comments; Drive API comments on Docs/Sheets are
 * unanchored (file-level) and Google normalizes `quotedFileContent.mimeType` to `"text/html"` in responses.
 * @param fileId Drive file ID.
 * @param input Comment content and optional `quotedFileContent` / `anchor`.
 * @returns The created comment.
 * @capability submilli/google-drive.createComment { fileId: string }
 */
export function createComment(fileId: string, input: Readonly<CreateCommentInput>): DriveComment {
    requireFileId(fileId);
    const { content, quotedFileContent, anchor } = input;
    if (content.trim().length === 0) {
        throw new DriveError("invalid_comment", "comment content must be non-empty", 0);
    }
    const body: CommentCreateBody = { content: content };
    if (quotedFileContent !== undefined) {
        const { mimeType, value } = quotedFileContent;
        const trimmedMime = mimeType.trim();
        if (trimmedMime.length === 0 || value.length === 0) {
            throw new DriveError("invalid_comment", "quotedFileContent requires non-empty mimeType and value", 0);
        }
        body.quotedFileContent = { mimeType: trimmedMime, value: value };
    }
    if (anchor !== undefined) {
        if (anchor.trim().length === 0) {
            throw new DriveError("invalid_comment", "anchor must be non-empty when provided", 0);
        }
        body.anchor = anchor;
    }
    check("submilli/google-drive.createComment", { fileId: fileId });
    const response = post(
        API + commentPath(fileId) + "?" + encodeQuery(fieldsQuery(COMMENT_FIELDS)),
        body,
        authHeaders(),
    );
    requireOk(response);
    return commentFrom(response.json<ApiComment>());
}

/**
 * Update the text of an existing Drive comment.
 * @param fileId Drive file ID.
 * @param commentId Comment ID from `DriveComment.id`.
 * @param content Replacement plain-text content (must be non-empty).
 * @returns The updated comment.
 * @capability submilli/google-drive.updateComment { fileId: string, commentId: string }
 */
export function updateComment(fileId: string, commentId: string, content: string): DriveComment {
    requireFileId(fileId);
    requireCommentId(commentId, "commentId");
    if (content.trim().length === 0) {
        throw new DriveError("invalid_comment", "comment content must be non-empty", 0);
    }
    check("submilli/google-drive.updateComment", { fileId: fileId, commentId: commentId });
    const body: ContentUpdateBody = { content: content };
    const response = patch(
        API + commentPath(fileId, commentId) + "?" + encodeQuery(fieldsQuery(COMMENT_FIELDS)),
        body,
        authHeaders(),
    );
    requireOk(response);
    return commentFrom(response.json<ApiComment>());
}

/**
 * Delete a comment on a Drive file; an already-absent comment (HTTP 404) is not an error.
 * @param fileId Drive file ID.
 * @param commentId Comment ID from `DriveComment.id`.
 * @capability submilli/google-drive.deleteComment { fileId: string, commentId: string }
 */
export function deleteComment(fileId: string, commentId: string): void {
    requireFileId(fileId);
    requireCommentId(commentId, "commentId");
    check("submilli/google-drive.deleteComment", { fileId: fileId, commentId: commentId });
    const response = del(API + commentPath(fileId, commentId), authHeaders());
    if (response.status !== 404) requireOk(response);
}

/**
 * Create a reply on a Drive comment, optionally resolving or reopening the comment.
 * @param fileId Drive file ID.
 * @param commentId Parent comment ID.
 * @param input Reply `content` and/or `action` (`"resolve"` or `"reopen"`).
 * @returns The created reply.
 * @capability submilli/google-drive.createReply { fileId: string, commentId: string }
 */
export function createReply(fileId: string, commentId: string, input: Readonly<CreateReplyInput>): CommentReply {
    requireFileId(fileId);
    requireCommentId(commentId, "commentId");
    const { content, action } = input;
    if (action !== undefined && action !== "resolve" && action !== "reopen") {
        throw new DriveError("invalid_reply", "reply action must be resolve or reopen", 0);
    }
    if (content !== undefined && content.trim().length === 0) {
        throw new DriveError("invalid_reply", "reply content must be non-empty when provided", 0);
    }
    if (content === undefined && action === undefined) {
        throw new DriveError("invalid_reply", "reply requires content or an action (resolve or reopen)", 0);
    }
    check("submilli/google-drive.createReply", { fileId: fileId, commentId: commentId });
    const body: ReplyCreateBody = {};
    if (content !== undefined) body.content = content;
    if (action !== undefined) body.action = action;
    const response = post(
        API + replyPath(fileId, commentId) + "?" + encodeQuery(fieldsQuery(REPLY_FIELDS)),
        body,
        authHeaders(),
    );
    requireOk(response);
    return replyFrom(response.json<ApiCommentReply>());
}

/**
 * Update the text of an existing reply on a Drive comment.
 * @param fileId Drive file ID.
 * @param commentId Parent comment ID.
 * @param replyId Reply ID from `CommentReply.id`.
 * @param content Replacement plain-text content (must be non-empty).
 * @returns The updated reply.
 * @capability submilli/google-drive.updateReply { fileId: string, commentId: string, replyId: string }
 */
export function updateReply(fileId: string, commentId: string, replyId: string, content: string): CommentReply {
    requireFileId(fileId);
    requireCommentId(commentId, "commentId");
    requireCommentId(replyId, "replyId");
    if (content.trim().length === 0) {
        throw new DriveError("invalid_reply", "reply content must be non-empty", 0);
    }
    check("submilli/google-drive.updateReply", { fileId: fileId, commentId: commentId, replyId: replyId });
    const body: ContentUpdateBody = { content: content };
    const response = patch(
        API + replyPath(fileId, commentId, replyId) + "?" + encodeQuery(fieldsQuery(REPLY_FIELDS)),
        body,
        authHeaders(),
    );
    requireOk(response);
    return replyFrom(response.json<ApiCommentReply>());
}

/**
 * Delete a reply on a Drive comment; an already-absent reply (HTTP 404) is not an error.
 * @param fileId Drive file ID.
 * @param commentId Parent comment ID.
 * @param replyId Reply ID from `CommentReply.id`.
 * @capability submilli/google-drive.deleteReply { fileId: string, commentId: string, replyId: string }
 */
export function deleteReply(fileId: string, commentId: string, replyId: string): void {
    requireFileId(fileId);
    requireCommentId(commentId, "commentId");
    requireCommentId(replyId, "replyId");
    check("submilli/google-drive.deleteReply", { fileId: fileId, commentId: commentId, replyId: replyId });
    const response = del(API + replyPath(fileId, commentId, replyId), authHeaders());
    if (response.status !== 404) requireOk(response);
}

// The folder a file is placed in: one Drive ID, or "" when the caller names none. Drive reads
// `addParents` as a comma-separated list, so anything but one ID could name a folder the check
// never saw.
function destinationFolderId(parentId: string | undefined): string {
    if (parentId === undefined || parentId.length === 0) return "";
    if (!DRIVE_ID.test(parentId)) throw new DriveError("invalid_parent", "parent must be one Drive folder ID", 0);
    return parentId;
}

function uploadDestinationDrive(parentId: string, requestedDriveId: string | undefined): string | null {
    const query = new Map<string, string>();
    query.set("fields", "mimeType,driveId");
    query.set("supportsAllDrives", "true");
    const folderId = parentId.length === 0 ? "root" : parentId;
    const response = driveRawGet("/files/" + encodeComponent(folderId), query);
    if (response.status === 404) throw new DriveError("invalid_parent", "upload destination folder was not found", 404);
    requireOk(response);
    const folder = response.json<UploadDestinationMetadata>();
    if (folder.mimeType !== "application/vnd.google-apps.folder") {
        throw new DriveError("invalid_parent", "upload parent must be a folder", 0);
    }
    const driveId = folder.driveId ?? null;
    if (requestedDriveId !== undefined && requestedDriveId !== driveId) {
        throw new DriveError("invalid_drive", "driveId must match the destination folder's shared drive", 0);
    }
    return driveId;
}

function fetchFile(fileId: string): DriveFile | null {
    const query = new Map<string, string>();
    query.set("fields", FILE_FIELDS);
    query.set("supportsAllDrives", "true");
    const response = driveRawGet("/files/" + encodeComponent(fileId), query);
    if (response.status === 404) return null;
    requireOk(response);
    return fileFrom(response.json<ApiFile>());
}

function patchFile(fileId: string, body: object): DriveFile {
    const query = mutationQuery();
    const response = patch(API + "/files/" + encodeComponent(fileId) + "?" + encodeQuery(query), body, authHeaders());
    requireOk(response);
    return fileFrom(response.json<ApiFile>());
}

function mutationQuery(): Map<string, string> {
    const query = new Map<string, string>();
    query.set("fields", FILE_FIELDS);
    query.set("supportsAllDrives", "true");
    return query;
}

function filePage(data: FileListResponse): Page<DriveFile> {
    const items: DriveFile[] = [];
    const files = data.files;
    if (files !== undefined) for (const file of files) items.push(fileFrom(file));
    return { items: items, nextPageToken: data.nextPageToken ?? "" };
}

function fileFrom(file: ApiFile): DriveFile {
    let parents: string[] = [];
    if (file.parents) parents = file.parents;
    return {
        id: file.id,
        name: file.name,
        mimeType: file.mimeType,
        size: Number(file.size ?? "0"),
        createdTime: file.createdTime ?? "",
        modifiedTime: file.modifiedTime ?? "",
        webViewLink: file.webViewLink ?? "",
        webContentLink: file.webContentLink ?? "",
        parents: parents,
        trashed: file.trashed === true,
        starred: file.starred === true,
        driveId: file.driveId ?? "",
        description: file.description ?? "",
    };
}

function permissionFrom(item: ApiPermission): Permission {
    return {
        id: item.id,
        type: item.type,
        role: item.role,
        emailAddress: item.emailAddress ?? "",
        domain: item.domain ?? "",
        displayName: item.displayName ?? "",
        allowFileDiscovery: item.allowFileDiscovery === true,
        expirationTime: item.expirationTime ?? "",
    };
}

function commentPage(data: CommentListResponse): Page<DriveComment> {
    const items: DriveComment[] = [];
    const comments = data.comments;
    if (comments !== undefined) {
        for (const comment of comments) items.push(commentFrom(comment));
    }
    return { items: items, nextPageToken: data.nextPageToken ?? "" };
}

function commentFrom(item: ApiComment): DriveComment {
    const replies: CommentReply[] = [];
    const rawReplies = item.replies;
    if (rawReplies !== undefined && rawReplies !== null) {
        for (const reply of rawReplies) replies.push(replyFrom(reply));
    }
    const rawQuoted = item.quotedFileContent;
    const quotedFileContent: QuotedFileContent | null = rawQuoted !== undefined && rawQuoted !== null
        ? { mimeType: rawQuoted.mimeType ?? "", value: rawQuoted.value ?? "" }
        : null;
    return {
        id: item.id,
        content: item.content ?? "",
        htmlContent: item.htmlContent ?? "",
        createdTime: item.createdTime ?? "",
        modifiedTime: item.modifiedTime ?? "",
        deleted: item.deleted === true,
        resolved: item.resolved === true,
        anchor: item.anchor ?? "",
        quotedFileContent: quotedFileContent,
        author: authorFrom(item.author),
        replies: replies,
    };
}

function replyFrom(item: ApiCommentReply): CommentReply {
    return {
        id: item.id,
        content: item.content ?? "",
        htmlContent: item.htmlContent ?? "",
        createdTime: item.createdTime ?? "",
        modifiedTime: item.modifiedTime ?? "",
        deleted: item.deleted === true,
        action: item.action ?? "",
        author: authorFrom(item.author),
    };
}

function authorFrom(author: ApiCommentAuthor | null | undefined): CommentAuthor {
    if (author === undefined || author === null) {
        return { displayName: "", emailAddress: "", photoLink: "", me: false };
    }
    return {
        displayName: author.displayName ?? "",
        emailAddress: author.emailAddress ?? "",
        photoLink: author.photoLink ?? "",
        me: author.me === true,
    };
}

function requireFileId(fileId: string): void {
    if (!DRIVE_ID.test(fileId)) {
        throw new DriveError("invalid_id", "fileId must be a raw Drive file ID (letters, digits, _ or -)", 0);
    }
}

function requireCommentId(id: string, label: string): void {
    if (!COMMENT_RESOURCE_ID.test(id) || id === "." || id === "..") {
        throw new DriveError("invalid_id", label + " must be a valid Drive comment or reply ID", 0);
    }
}

function commentPath(fileId: string, commentId?: string): string {
    const base = "/files/" + encodeComponent(fileId) + "/comments";
    return commentId === undefined ? base : base + "/" + encodeComponent(commentId);
}

function replyPath(fileId: string, commentId: string, replyId?: string): string {
    const base = commentPath(fileId, commentId) + "/replies";
    return replyId === undefined ? base : base + "/" + encodeComponent(replyId);
}

function fieldsQuery(fields: string): Map<string, string> {
    const query = new Map<string, string>();
    query.set("fields", fields);
    return query;
}

function applySharedDrive(query: Map<string, string>, driveId: string | undefined): void {
    query.set("includeItemsFromAllDrives", "true");
    query.set("supportsAllDrives", "true");
    if (driveId !== undefined) {
        query.set("corpora", "drive");
        query.set("driveId", driveId);
    }
}

function driveGet(path: string, query: Map<string, string>): Response {
    return requireOk(driveRawGet(path, query));
}

function driveRawGet(path: string, query: Map<string, string>): Response {
    const encoded = encodeQuery(query);
    return get(API + path + (encoded.length > 0 ? "?" + encoded : ""), authHeaders());
}

function authHeaders(): Map<string, string> {
    const token = secrets.get("GOOGLE_ACCESS_TOKEN");
    if (token === undefined) throw new DriveError("missing_token", "GOOGLE_ACCESS_TOKEN is not bound", 0);
    const headers = new Map<string, string>();
    headers.set("Authorization", "Bearer " + token);
    return headers;
}

function requireOk(response: Response): Response {
    if (response.ok) return response;
    let code = response.status === 401 ? "unauthorized" : "http_error";
    let message = "Google Drive request failed: HTTP " + response.status.toString() + " " + response.statusText;
    if (response.body.startsWith("{")) {
        const envelope = response.json<GoogleErrorEnvelope>();
        const body = envelope.error;
        if (body !== undefined) {
            const errors = body.errors;
            const bodyStatus = body.status;
            const bodyMessage = body.message;
            if (errors !== undefined) {
                if (errors.length > 0) {
                    const reason = errors[0].reason;
                    if (reason !== undefined) code = reason;
                }
            } else {
                if (bodyStatus !== undefined) code = bodyStatus;
            }
            if (bodyMessage !== undefined) message = bodyMessage;
        }
    }
    throw new DriveError(code, message, response.status);
}

function validateUploadLocation(location: string): string {
    const url = parse(location);
    if (url.protocol !== "https" || url.host !== "www.googleapis.com" || url.port !== undefined || !location.startsWith(GOOGLE_API)) {
        throw new DriveError("invalid_upload_location", "Drive returned an untrusted resumable upload location", 0);
    }
    return location.slice(GOOGLE_API.length);
}

function escapeQuery(value: string): string {
    return value.replaceAll("\\", "\\\\").replaceAll("'", "\\'");
}

function putQuery(query: Map<string, string>, name: string, value: string | undefined): void {
    if (value !== undefined) query.set(name, value);
}

function bounded(value: number | undefined, fallback: number, min: number, max: number): number {
    const actual = value ?? fallback;
    if (!Number.isFinite(actual)) return fallback;
    const whole = Math.trunc(actual);
    if (whole < min) return min;
    if (whole > max) return max;
    return whole;
}
