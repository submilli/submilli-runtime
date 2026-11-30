import { label } from "submilli:test";
import {
    DriveError,
    SearchFilesOptions,
    FileUploadOptions,
    FileDownloadOptions,
    ShareFileInput,
    ListCommentsOptions,
    CreateCommentInput,
    CreateReplyInput,
    getFile,
    listComments,
    getComment,
    createComment,
    updateComment,
    createReply,
    updateReply,
} from "@submilli/google-drive";

function main(): void {
    label("DriveError preserves stable fields");
    const error = new DriveError("storageQuotaExceeded", "quota", 403);
    assert(error.code === "storageQuotaExceeded", "code is preserved");
    assert(error.status === 403, "status is preserved");

    label("public inputs model Shared Drives and VFS workflows");
    const search: SearchFilesOptions = {
        nameContains: "report",
        parentId: "folder1",
        driveId: "shared1",
        limit: 20,
    };
    const upload: FileUploadOptions = {
        name: "report.pdf",
        mimeType: "application/pdf",
        parentId: "folder1",
        driveId: "shared1",
    };
    const download: FileDownloadOptions = { overwrite: false, maxBytes: 1048576 };
    const share: ShareFileInput = { type: "user", role: "reader", emailAddress: "person@example.com" };
    assert(search.driveId === "shared1", "Shared Drive search is first-class");
    assert(upload.parentId === "folder1", "upload placement is explicit");
    assert(download.overwrite === false, "overwrite behavior is explicit");
    assert(share.emailAddress === "person@example.com", "one sharing principal is represented");

    label("comment and reply inputs validate before network");
    const listOpts: ListCommentsOptions = { includeDeleted: false, limit: 50 };
    const newComment: CreateCommentInput = {
        content: "Clarify Q4 target",
        quotedFileContent: { mimeType: "text/plain", value: "Q4 target" },
    };
    const resolveReply: CreateReplyInput = { action: "resolve" };
    assert(listOpts.limit === 50, "listComments options preserve limit");
    assert(newComment.content.length > 0, "createComment content preserved");
    assert(resolveReply.action === "resolve", "resolve reply action typed");
    assert(failure(() => { listComments(""); }) === "invalid_id", "empty fileId rejected");
    assert(failure(() => { listComments("."); }) === "invalid_id", "dot fileId rejected");
    assert(failure(() => { listComments(".."); }) === "invalid_id", "dot-dot fileId rejected");
    assert(failure(() => { listComments("https://docs.google.com/document/d/1abc/edit"); }) === "invalid_id", "URL fileId rejected");
    assert(failure(() => { listComments("a/b"); }) === "invalid_id", "slash fileId rejected");
    assert(failure(() => { listComments("a b"); }) === "invalid_id", "internal whitespace fileId rejected");
    assert(failure(() => { listComments("\0"); }) === "invalid_id", "control char fileId rejected");
    assert(failure(() => { listComments("f1", { limit: 0 }); }) === "invalid_limit", "zero limit rejected");
    assert(failure(() => { listComments("f1", { limit: -5 }); }) === "invalid_limit", "negative limit rejected");
    assert(failure(() => { listComments("f1", { limit: 1.5 }); }) === "invalid_limit", "fractional limit rejected");
    assert(failure(() => { listComments("f1", { limit: NaN }); }) === "invalid_limit", "NaN limit rejected");
    assert(failure(() => { listComments("f1", { limit: Infinity }); }) === "invalid_limit", "Infinity limit rejected");
    assert(failure(() => { listComments("f1", { startModifiedTime: "   " }); }) === "invalid_input", "blank startModifiedTime rejected");
    assert(failure(() => { getComment("f1", " "); }) === "invalid_id", "blank commentId rejected");
    assert(failure(() => { getComment("f1", "."); }) === "invalid_id", "dot commentId rejected");
    assert(failure(() => { getComment("f1", "a/b"); }) === "invalid_id", "slash commentId rejected");
    assert(failure(() => { createComment("f1", { content: "  " }); }) === "invalid_comment", "blank comment content rejected");
    assert(
        failure(() => { createComment("f1", { content: "hi", quotedFileContent: { mimeType: "", value: "x" } }); }) === "invalid_comment",
        "empty quotedFileContent mimeType rejected",
    );
    assert(
        failure(() => { createComment("f1", { content: "hi", quotedFileContent: { mimeType: "   ", value: "x" } }); }) === "invalid_comment",
        "blank quotedFileContent mimeType rejected",
    );
    assert(
        failure(() => { createComment("f1", { content: "hi", quotedFileContent: { mimeType: "text/plain", value: "" } }); }) === "invalid_comment",
        "empty quotedFileContent value rejected",
    );
    assert(failure(() => { createComment("f1", { content: "hi", anchor: "" }); }) === "invalid_comment", "empty anchor rejected");
    assert(failure(() => { createComment("f1", { content: "hi", anchor: "  " }); }) === "invalid_comment", "blank anchor rejected");
    assert(failure(() => { updateComment("f1", "c1", ""); }) === "invalid_comment", "empty updateComment content rejected");
    assert(failure(() => { createReply("f1", "c1", {}); }) === "invalid_reply", "empty reply without action rejected");
    assert(failure(() => { createReply("f1", "c1", { content: "  ", action: "resolve" }); }) === "invalid_reply", "blank reply content with action rejected");
    assert(failure(() => { updateReply("f1", "c1", "r1", " "); }) === "invalid_reply", "blank updateReply content rejected");

    label("an unbound access token is reported before any request");
    assert(failure(() => { getFile("file1"); }) === "missing_token", "no token");
    assert(failure(() => { listComments("file1"); }) === "missing_token", "no token on listComments");
}

function failure(call: () => void): string {
    try {
        call();
    } catch (e) {
        if (e instanceof DriveError) return e.code;
        return "unexpected";
    }
    return "none";
}
