import * as secrets from "submilli:secrets";
import { label } from "submilli:test";
import { getSpreadsheet } from "@submilli/google-sheets";

function main(): void {
    label("live Sheets read when GOOGLE_ACCESS_TOKEN is available");
    if (secrets.get("GOOGLE_ACCESS_TOKEN") === undefined) {
        console.log("skipped: GOOGLE_ACCESS_TOKEN is not bound");
        return;
    }

    const missing = getSpreadsheet("submilli_nonexistent_spreadsheet_id_000000000000");
    assert(missing === null, "missing spreadsheet returns null");
}
