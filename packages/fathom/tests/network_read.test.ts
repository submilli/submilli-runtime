import { label } from "submilli:test";
import secrets from "submilli:secrets";
import { exists, readText } from "submilli:fs";
import {
    downloadTranscript,
    getSummary,
    getTranscript,
    listMeetings,
    listMeetingTypes,
    listTeamMembers,
    listTeams,
} from "@submilli/fathom";

function main(): void {
    const key = secrets.get("FATHOM_API_KEY");
    if (key === undefined || key.trim().length === 0) {
        label("skip: FATHOM_API_KEY is not bound");
        return;
    }

    label("list one bounded page of meetings");
    const page = listMeetings({ includeSummary: true, includeActionItems: true, includeCrmMatches: true });
    assert(Array.isArray(page.items), "items array returned");

    label("list teams, team members, and meeting types");
    assert(Array.isArray(listTeams().items), "teams array returned");
    assert(Array.isArray(listTeamMembers().items), "team members array returned");
    assert(Array.isArray(listMeetingTypes().items), "meeting types array returned");

    if (page.items.length === 0) {
        return;
    }

    const recordingId = page.items[0].recordingId;
    label("fetch summary and transcript for the most recent recording");
    const summary = getSummary(recordingId);
    assert(
        summary === null || summary.markdownFormatted === null || typeof summary.markdownFormatted === "string",
        "summary decoded or null",
    );

    const entries = getTranscript(recordingId);
    assert(Array.isArray(entries), "transcript entries decoded");

    label("download transcript directly to a workspace file");
    const saved = downloadTranscript(recordingId, "/live-fathom-transcript.md", { format: "markdown" });
    assert(saved.path === "/live-fathom-transcript.md" && saved.entries === entries.length, "download metadata matches");
    assert(exists(saved.path), "transcript file written to VFS");
    const text = readText(saved.path);
    assert(new TextEncoder().encode(text).length === saved.bytes, "written byte count matches");
}
