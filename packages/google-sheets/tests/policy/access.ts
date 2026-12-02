// Policy check: run under tests/policy/access.yaml with no credentials or network.
// Each allowed call passes main's capability check and stops at `@submilli/google-sheets`
// denied at `secrets.get`; each disallowed call stops at `main` denied at the package capability.
import {
    addComment,
    appendValues,
    batchClearValues,
    batchGetValues,
    batchUpdate,
    batchUpdateValues,
    clearValues,
    createSpreadsheet,
    deleteComment,
    deleteCommentReply,
    getSpreadsheet,
    getValues,
    replyToComment,
    updateCommentPost,
    updateValues,
} from "@submilli/google-sheets";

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
    assert(outcome === expected, "expected `" + expected + "`, got `" + outcome + "`");
}

function main(): void {
    // Allowed spreadsheet ID (both raw ID and URL forms normalize to "sheet-allowed").
    deniedAt("secrets.get", "@submilli/google-sheets", () => { getSpreadsheet("sheet-allowed"); });
    deniedAt("secrets.get", "@submilli/google-sheets", () => {
        getSpreadsheet("https://docs.google.com/spreadsheets/d/sheet-allowed/edit#gid=0");
    });
    deniedAt("secrets.get", "@submilli/google-sheets", () => { getValues("sheet-allowed", "Sheet1!A1:B2"); });
    deniedAt("secrets.get", "@submilli/google-sheets", () => { batchGetValues("sheet-allowed", ["Sheet1!A1:B2"]); });
    deniedAt("secrets.get", "@submilli/google-sheets", () => { updateValues("sheet-allowed", "Sheet1!A1", [["hi"]]); });
    deniedAt("secrets.get", "@submilli/google-sheets", () => {
        batchUpdateValues("sheet-allowed", [{ range: "Sheet1!A1", values: [["hi"]] }]);
    });
    deniedAt("secrets.get", "@submilli/google-sheets", () => { appendValues("sheet-allowed", "Sheet1!A:A", [["row"]]); });
    deniedAt("secrets.get", "@submilli/google-sheets", () => { clearValues("sheet-allowed", "Sheet1!A1:B2"); });
    deniedAt("secrets.get", "@submilli/google-sheets", () => { batchClearValues("sheet-allowed", ["Sheet1!A1:B2"]); });
    deniedAt("secrets.get", "@submilli/google-sheets", () => {
        batchUpdate("sheet-allowed", [{ kind: "addSheet", title: "New" }]);
    });
    deniedAt("secrets.get", "@submilli/google-sheets", () => {
        addComment(
            "https://docs.google.com/spreadsheets/d/sheet-allowed/edit#gid=0",
            { sheetId: 0, rowIndex: 1, columnIndex: 2 },
            "Check this value",
        );
    });
    deniedAt("secrets.get", "@submilli/google-sheets", () => {
        replyToComment("sheet-allowed", "comment-1", { content: "Verified", commentAction: "RESOLVE" });
    });
    deniedAt("secrets.get", "@submilli/google-sheets", () => {
        updateCommentPost("https://docs.google.com/spreadsheets/d/sheet-allowed/edit#gid=0", "comment-1", "post-1", "Edited");
    });
    deniedAt("secrets.get", "@submilli/google-sheets", () => {
        deleteComment("sheet-allowed", "comment-1");
    });
    deniedAt("secrets.get", "@submilli/google-sheets", () => {
        deleteCommentReply("sheet-allowed", "comment-1", "post-2");
    });

    // Denied spreadsheet IDs must fail at main's capability check before reaching secrets.get.
    deniedAt("submilli/google-sheets.getSpreadsheet", "main", () => { getSpreadsheet("sheet-denied"); });
    deniedAt("submilli/google-sheets.getValues", "main", () => {
        getValues("https://docs.google.com/spreadsheets/d/sheet-denied/edit", "A1");
    });
    deniedAt("submilli/google-sheets.batchGetValues", "main", () => { batchGetValues("sheet-denied", ["A1"]); });
    deniedAt("submilli/google-sheets.updateValues", "main", () => { updateValues("sheet-denied", "A1", [["x"]]); });
    deniedAt("submilli/google-sheets.batchUpdateValues", "main", () => {
        batchUpdateValues("sheet-denied", [{ range: "A1", values: [["x"]] }]);
    });
    deniedAt("submilli/google-sheets.appendValues", "main", () => { appendValues("sheet-denied", "A:A", [["x"]]); });
    deniedAt("submilli/google-sheets.clearValues", "main", () => { clearValues("sheet-denied", "A1"); });
    deniedAt("submilli/google-sheets.batchClearValues", "main", () => { batchClearValues("sheet-denied", ["A1"]); });
    deniedAt("submilli/google-sheets.batchUpdate", "main", () => {
        batchUpdate("sheet-denied", [{ kind: "addSheet", title: "New" }]);
    });
    deniedAt("submilli/google-sheets.addComment", "main", () => {
        addComment("sheet-denied", { sheetId: 0, rowIndex: 0, columnIndex: 0 }, "Nope");
    });
    deniedAt("submilli/google-sheets.replyToComment", "main", () => {
        replyToComment("sheet-denied", "comment-1", { content: "Nope" });
    });
    deniedAt("submilli/google-sheets.updateCommentPost", "main", () => {
        updateCommentPost("sheet-denied", "comment-1", "post-1", "Nope");
    });
    deniedAt("submilli/google-sheets.deleteComment", "main", () => {
        deleteComment("sheet-denied", "comment-1");
    });
    deniedAt("submilli/google-sheets.deleteCommentReply", "main", () => {
        deleteCommentReply("sheet-denied", "comment-1", "post-2");
    });

    // createSpreadsheet is not granted in this blueprint (even with invalid args, check runs first).
    deniedAt("submilli/google-sheets.createSpreadsheet", "main", () => { createSpreadsheet("Unauthorized"); });
    deniedAt("submilli/google-sheets.createSpreadsheet", "main", () => { createSpreadsheet(""); });
}
