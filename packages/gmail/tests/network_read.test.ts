import { label } from "submilli:test";
import secrets from "submilli:secrets";
import { getProfile, searchThreads } from "@submilli/gmail";

function main(): void {
    label("live Gmail reads when GOOGLE_ACCESS_TOKEN is available");
    if (secrets.get("GOOGLE_ACCESS_TOKEN") === undefined) return;
    const profile = getProfile();
    assert(profile.emailAddress.length > 0, "profile has an email address");
    const page = searchThreads("in:inbox", { limit: 2 });
    assert(page.items.length <= 2, "search respects the requested bound");
    for (const item of page.items) {
        assert(typeof item.subject === "string", "search result carries a subject string");
    }
}
