import { patch } from "submilli:http";
import * as secrets from "submilli:secrets";
import { label } from "submilli:test";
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
    findCells,
    getCommentLocation,
    getSheet,
    getSpreadsheet,
    getValues,
    replyToComment,
    SheetUpdate,
    toMarkdown,
    toRecords,
    updateCommentPost,
    updateValues,
} from "@submilli/google-sheets";

function trashViaDrive(fileId: string, token: string): void {
    const headers = new Map<string, string>();
    headers.set("Authorization", "Bearer " + token);
    headers.set("Accept", "application/json");
    patch("https://www.googleapis.com/drive/v3/files/" + fileId, { trashed: true }, headers);
}

function main(): void {
    label("live Google Sheets create, values, records, batchUpdate formatting/tabs/rules, and readback");
    const token = secrets.get("GOOGLE_ACCESS_TOKEN");
    const runMutations = secrets.get("GOOGLE_LIVE_MUTATIONS");
    if (token === undefined || runMutations !== "true") {
        console.log("skipped: set GOOGLE_ACCESS_TOKEN and GOOGLE_LIVE_MUTATIONS=true to run live mutation tests");
        return;
    }

    const created = createSpreadsheet("Submilli Live Smoke Test Sheet", {
        timeZone: "UTC",
        sheets: [
            {
                title: "Deals",
                headers: ["Account", "Stage", "Amount"],
                rows: [
                    ["Acme Corp", "Proposal", 42000],
                    ["Globex", "Closed Won", 18500],
                ],
                freezeHeaderRow: true,
                headerBackground: "#e8f0fe",
                autoResizeColumns: true,
                tabColor: "#1a73e8",
            },
        ],
    });
    const spreadsheetId = created.spreadsheetId;
    assert(spreadsheetId.length > 0, "created spreadsheetId");
    assert(created.sheets.length === 1 && created.sheets[0].properties.title === "Deals", "initial Deals tab");

    try {
        const dealsSheetId = created.sheets[0].properties.sheetId;

        // 1. Append a row with a formula and read back via URL reference.
        const appended = appendValues(
            "https://docs.google.com/spreadsheets/d/" + spreadsheetId + "/edit#gid=" + dealsSheetId.toString(),
            "Deals!A:C",
            [["Total", "", "=SUM(C2:C3)"]],
        );
        assert(appended.updates.updatedRows === 1, "appended 1 row");

        const values = getValues(spreadsheetId, "Deals!A1:C4", { valueRenderOption: "UNFORMATTED_VALUE" });
        assert(values.values.length === 4, "4 rows read");
        assert(values.values[3][2] === 60500, "SUM formula evaluated to 60500");

        const records = toRecords(values.values);
        assert(records.length === 3 && records[0]["Account"] === "Acme Corp", "toRecords mapped header keys");
        const hits = findCells(values.values, "Globex", { sheetName: "Deals", exactMatch: true });
        assert(hits.length === 1 && hits[0].a1 === "Deals!A3", "findCells located Globex at Deals!A3");
        assert(toMarkdown(values.values).includes("| Account | Stage | Amount |"), "toMarkdown rendered table");

        // 2. Single updateValues + batchUpdateValues + batchGetValues.
        const upd = updateValues(spreadsheetId, "Deals!B2", [["Negotiation"]]);
        assert(upd.updatedCells === 1, "updated 1 cell");

        const batchVal = batchUpdateValues(spreadsheetId, [
            { range: "Deals!C2", values: [[45000]] },
            { range: "Deals!B3", values: [["Closed Won"]] },
        ]);
        assert(batchVal.totalUpdatedCells === 2, "batchUpdateValues updated 2 cells");

        const multiGet = batchGetValues(spreadsheetId, ["Deals!A2:C2", "Deals!C4"], { valueRenderOption: "UNFORMATTED_VALUE" });
        assert(multiGet.length === 2 && multiGet[0].values[0][1] === "Negotiation" && multiGet[1].values[0][0] === 63500, "batchGetValues reflects updated SUM");

        // 3. Strongly-typed batchUpdate: format currency, sort, add named range, add tab, findReplace, delete tab.
        const updates: SheetUpdate[] = [
            {
                kind: "repeatCell",
                range: { sheetId: dealsSheetId, startRowIndex: 1, endRowIndex: 4, startColumnIndex: 2, endColumnIndex: 3 },
                cell: {
                    format: {
                        numberFormat: { type: "CURRENCY", pattern: "$#,##0" },
                        horizontalAlignment: "RIGHT",
                    },
                },
            },
            {
                kind: "addNamedRange",
                name: "DealAmounts",
                range: { sheetId: dealsSheetId, startRowIndex: 1, endRowIndex: 3, startColumnIndex: 2, endColumnIndex: 3 },
            },
            {
                kind: "addSheet",
                title: "Notes",
                tabColor: "#34a853",
            },
            {
                kind: "findReplace",
                find: "Globex",
                replacement: "Globex Corp",
                sheetId: dealsSheetId,
            },
        ];
        const batchRes = batchUpdate(spreadsheetId, updates, { includeSpreadsheetInResponse: true });
        assert(batchRes.replies.length === 4, "4 replies returned");
        assert(batchRes.replies[1].kind === "addNamedRange", "addNamedRange reply");
        assert(batchRes.replies[2].kind === "addSheet", "addSheet reply");
        assert(batchRes.replies[3].kind === "findReplace" && batchRes.replies[3].occurrencesChanged === 1, "findReplace changed 1 cell");

        const notesSheetId = batchRes.replies[2].kind === "addSheet" ? batchRes.replies[2].properties.sheetId : -1;
        assert(notesSheetId >= 0, "new tab sheetId");

        // 4. Native cell-anchored comment: add, readback + anchor location, reply/resolve, delete.
        const createdComment = addComment(
            spreadsheetId,
            { sheetId: dealsSheetId, rowIndex: 1, columnIndex: 2 },
            "Live anchored comment check",
        );
        assert(createdComment.commentId.length > 0, "created comment has commentId");
        assert(createdComment.anchorId.length > 0, "created comment has non-empty anchorId");

        const withComments = getSpreadsheet(spreadsheetId, { includeComments: true });
        assert(withComments !== null, "re-read spreadsheet with comments");
        if (withComments !== null) {
            const matched = withComments.comments.find((c) => c.commentId === createdComment.commentId);
            assert(matched !== undefined, "created comment appears in spreadsheet.comments");
            if (matched !== undefined) {
                assert(
                    matched.location !== undefined
                        && matched.location.sheetId === dealsSheetId
                        && matched.location.a1 === "Deals!C2",
                    "comment.location pre-populated on live anchor",
                );
                const loc = getCommentLocation(withComments, matched);
                assert(loc !== null && loc.sheetId === dealsSheetId && loc.a1 === "Deals!C2", "getCommentLocation resolves live anchor");
            }
        }
        updateCommentPost(spreadsheetId, createdComment.commentId, createdComment.headPost.postId, "Edited live cell comment check");
        const tempReply = replyToComment(spreadsheetId, createdComment.commentId, { content: "Temporary reply" });
        assert(tempReply.postId.length > 0, "temporary comment reply created");
        deleteCommentReply(spreadsheetId, createdComment.commentId, tempReply.postId);
        const afterEdit = getSpreadsheet(spreadsheetId, { includeComments: true });
        assert(afterEdit !== null, "re-read spreadsheet after comment post update");
        if (afterEdit !== null) {
            const editedThread = afterEdit.comments.find((c) => c.commentId === createdComment.commentId);
            assert(editedThread !== undefined && editedThread.headPost.content === "Edited live cell comment check", "edited head post persisted");
            if (editedThread !== undefined) {
                const deletedTempReply = editedThread.replies.find((r) => r.postId === tempReply.postId);
                assert(
                    deletedTempReply === undefined || deletedTempReply.deleted === true,
                    "deleted reply removed or marked deleted",
                );
            }
        }
        const reply = replyToComment(spreadsheetId, createdComment.commentId, { content: "Verified", commentAction: "RESOLVE" });
        assert(reply.postId.length > 0, "comment reply created");
        deleteComment(spreadsheetId, createdComment.commentId);

        // 5. Clear values + delete temp tab + readback with grid data.
        const cleared = clearValues(spreadsheetId, "Deals!B4");
        assert(cleared.clearedRange.length > 0, "clearValues succeeded");
        const batchCleared = batchClearValues(spreadsheetId, ["Deals!B4"]);
        assert(batchCleared.clearedRanges.length === 1, "batchClearValues succeeded");

        batchUpdate(spreadsheetId, [{ kind: "deleteSheet", sheetId: notesSheetId }]);

        const finalDoc = getSpreadsheet(spreadsheetId, { includeGridData: true, ranges: ["Deals!A1:C4"] });
        if (finalDoc === null) {
            throw new Error("final readback returned null");
        }
        assert(getSheet(finalDoc, "Deals") !== null, "final readback found Deals");
        assert(getSheet(finalDoc, "Notes") === null, "Notes tab deleted");
        assert(finalDoc.namedRanges.length === 1 && finalDoc.namedRanges[0].name === "DealAmounts", "named range persisted");
    } finally {
        trashViaDrive(spreadsheetId, token);
    }
}
