import { label } from "submilli:test";
import secrets from "submilli:secrets";
import { getDocument, toPlainText } from "@submilli/google-docs";

function main(): void {
    label("live Docs read when GOOGLE_ACCESS_TOKEN is available");
    if (secrets.get("GOOGLE_ACCESS_TOKEN") === undefined) return;

    const missing = getDocument("submilli_nonexistent_document_id_000000000000");
    assert(missing === null, "missing document returns null");

    const testDocId = secrets.get("GOOGLE_DOCS_TEST_DOCUMENT_ID");
    if (testDocId !== undefined && testDocId.length > 0) {
        const doc = getDocument(testDocId);
        assert(doc !== null, "configured test document exists");
        if (doc !== null) {
            assert(doc.documentId.length > 0, "documentId is populated");
            assert(doc.tabs.length > 0, "tabs are populated");
            assert(toPlainText(doc).length >= 0, "plain text renders");
        }
    }
}
