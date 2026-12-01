// Run through `submilli run --blueprint access.yaml`, not the allow-all build test runner.
import {
    DocsError,
    addComment,
    appendBlocks,
    batchUpdate,
    createDocument,
    deleteComment,
    deleteCommentReply,
    getDocument,
    insertBlocks,
    replaceAllText,
    replyToComment,
    updateCommentPost,
} from "@submilli/google-docs";

function deniedAt(capability: string, caller: string, action: () => void): void {
    let outcome = "no error";
    try {
        action();
    } catch (error: PermissionDeniedError) {
        outcome = error.caller + " denied at " + error.capability;
    } catch (error) {
        outcome = error.name + ": " + error.message;
    }
    const expected = caller + " denied at " + capability;
    assert(outcome === expected, "expected " + expected + ", got " + outcome);
}

function reachesCredentialBoundary(action: () => void): void {
    deniedAt("secrets.get", "@submilli/google-docs", action);
}

function rejectedAs(code: string, action: () => void): void {
    let outcome = "no error";
    try {
        action();
    } catch (error: DocsError) {
        outcome = error.code;
    } catch (error) {
        outcome = error.name + ": " + error.message;
    }
    assert(outcome === code, "expected " + code + ", got " + outcome);
}

function main(): string {
    // Raw ID and Docs URLs normalize to the same canonical documentId for policy checks.
    reachesCredentialBoundary(() => { getDocument("allowedDoc123"); });
    reachesCredentialBoundary(() => { getDocument("https://docs.google.com/document/d/allowedDoc123/edit?tab=t.0"); });
    reachesCredentialBoundary(() => { getDocument("HTTPS://docs.google.com/document/u/0/d/allowedDoc123/view"); });

    // Disallowed document IDs (raw or URL) are denied at main before touching credentials.
    deniedAt("submilli/google-docs.getDocument", "main", () => { getDocument("otherDoc999"); });
    deniedAt("submilli/google-docs.getDocument", "main", () => {
        getDocument("https://docs.google.com/document/d/otherDoc999/edit");
    });

    // Write capabilities enforce canonical documentId too.
    reachesCredentialBoundary(() => {
        batchUpdate("https://docs.google.com/document/d/allowedDoc123/edit", [
            { kind: "insertText", location: { index: 1 }, text: "hi" },
        ]);
    });
    deniedAt("submilli/google-docs.batchUpdate", "main", () => {
        batchUpdate("otherDoc999", [{ kind: "insertText", location: { index: 1 }, text: "hi" }]);
    });

    reachesCredentialBoundary(() => {
        appendBlocks("allowedDoc123", [{ kind: "paragraph", content: "hello" }]);
    });
    deniedAt("submilli/google-docs.appendBlocks", "main", () => {
        appendBlocks("otherDoc999", [{ kind: "paragraph", content: "hello" }]);
    });

    reachesCredentialBoundary(() => {
        insertBlocks("allowedDoc123", { index: 1 }, [{ kind: "paragraph", content: "hello" }]);
    });
    deniedAt("submilli/google-docs.insertBlocks", "main", () => {
        insertBlocks("otherDoc999", { index: 1 }, [{ kind: "paragraph", content: "hello" }]);
    });

    reachesCredentialBoundary(() => {
        replaceAllText("allowedDoc123", [{ find: "a", replace: "b" }]);
    });
    deniedAt("submilli/google-docs.replaceAllText", "main", () => {
        replaceAllText("otherDoc999", [{ find: "a", replace: "b" }]);
    });

    reachesCredentialBoundary(() => {
        addComment("https://docs.google.com/document/d/allowedDoc123/edit", { startIndex: 1, endIndex: 5 }, "Check this");
    });
    deniedAt("submilli/google-docs.addComment", "main", () => {
        addComment("otherDoc999", { startIndex: 1, endIndex: 5 }, "Check this");
    });

    reachesCredentialBoundary(() => {
        replyToComment("allowedDoc123", "comment-1", { content: "Done", commentAction: "RESOLVE" });
    });
    deniedAt("submilli/google-docs.replyToComment", "main", () => {
        replyToComment("otherDoc999", "comment-1", { content: "Done" });
    });

    reachesCredentialBoundary(() => {
        updateCommentPost("https://docs.google.com/document/d/allowedDoc123/edit", "comment-1", "post-1", "Edited");
    });
    deniedAt("submilli/google-docs.updateCommentPost", "main", () => {
        updateCommentPost("otherDoc999", "comment-1", "post-1", "Edited");
    });

    reachesCredentialBoundary(() => {
        deleteComment("allowedDoc123", "comment-1");
    });
    deniedAt("submilli/google-docs.deleteComment", "main", () => {
        deleteComment("otherDoc999", "comment-1");
    });

    reachesCredentialBoundary(() => {
        deleteCommentReply("allowedDoc123", "comment-1", "post-2");
    });
    deniedAt("submilli/google-docs.deleteCommentReply", "main", () => {
        deleteCommentReply("otherDoc999", "comment-1", "post-2");
    });

    reachesCredentialBoundary(() => { createDocument("My Doc"); });

    // Malformed IDs and untrusted URLs are rejected before capability checks.
    rejectedAs("invalid_document_id", () => { getDocument("https://example.com/document/d/allowedDoc123/edit"); });
    rejectedAs("invalid_document_id", () => { getDocument("https://docs.google.com:8443/document/d/allowedDoc123/edit"); });
    rejectedAs("invalid_document_id", () => { getDocument("https://docs.google.com/document/d/e/2PACX-1vPub/pub"); });
    rejectedAs("invalid_document_id", () => { getDocument("https://"); });
    rejectedAs("invalid_document_id", () => { getDocument("allowedDoc123/../../other"); });
    rejectedAs("invalid_document_id", () => { getDocument(""); });

    return "ok";
}
