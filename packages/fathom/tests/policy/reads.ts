// Run with --blueprint reads.yaml; no credentials or network are used.
import {
    downloadTranscript,
    FathomError,
    getSummary,
    getTranscript,
    listMeetings,
    listMeetingTypes,
    listTeamMembers,
    listTeams,
} from "@submilli/fathom";

function deniedAt(capability: string, caller: string, action: () => void): void {
    let matched = false;
    try {
        action();
    } catch (error) {
        matched = error.name === "PermissionDeniedError"
            && error.message.includes(capability)
            && error.message.includes(caller);
    }
    assert(matched, "expected " + caller + " denial at " + capability);
}

function main(): string {
    // Denied capabilities fail with PermissionDeniedError even on invalid arguments.
    deniedAt("fathom.ai/listMeetings", "main", () => {
        listMeetings({ includeTranscript: true, createdAfter: "not-a-date" });
    });
    // Trimmed and lowercased values are checked so padding or case variants cannot bypass deny rules.
    deniedAt("fathom.ai/listMeetings", "main", () => {
        listMeetings({ teams: [" HR "], includeTranscript: false });
    });
    deniedAt("fathom.ai/listMeetings", "main", () => {
        listMeetings({ recordedBy: [" CEO@Acme.com "], includeTranscript: false });
    });
    // Non-"all" domain filter is denied by the allow rule.
    deniedAt("fathom.ai/listMeetings", "main", () => {
        listMeetings({ calendarInviteesDomainsType: "only_internal", includeTranscript: false });
    });
    deniedAt("fathom.ai/getTranscript", "main", () => { getTranscript(-1); });
    deniedAt("fathom.ai/getSummary", "main", () => { getSummary(999); });
    deniedAt("fathom.ai/listTeams", "main", () => { listTeams({ cursor: "   " }); });
    deniedAt("fathom.ai/listTeamMembers", "main", () => { listTeamMembers({ team: " Engineering " }); });
    deniedAt("fathom.ai/listMeetingTypes", "main", () => { listMeetingTypes(); });

    // downloadTranscript checks both package capability and caller's fs.write rule before validating maxBytes.
    deniedAt("fathom.ai/downloadTranscript", "main", () => {
        downloadTranscript(999, "/transcript.md");
    });
    deniedAt("fs.write", "main", () => {
        downloadTranscript(123, "/forbidden/transcript.md");
    });
    deniedAt("fs.write", "main", () => {
        downloadTranscript(123, "/allowed-evil/transcript.md");
    });
    deniedAt("fs.write", "main", () => {
        downloadTranscript(123, "/allowed/../forbidden/transcript.md");
    });
    deniedAt("fs.write", "main", () => {
        downloadTranscript(123, "/allowed/transcript.md", { maxBytes: 10485761 });
    });
    deniedAt("fs.write", "main", () => {
        downloadTranscript(123, "/allowed/transcript.md", { maxBytes: 52428801 });
    });
    deniedAt("fs.write", "main", () => {
        downloadTranscript(123, "/forbidden/transcript.md", { maxBytes: -1 });
    });
    let invalidMaxBytesThrown = false;
    try {
        downloadTranscript(123, "/allowed/transcript.md", { maxBytes: -1 });
    } catch (error) {
        invalidMaxBytesThrown = error instanceof FathomError && error.code === "invalid_argument";
    }
    assert(invalidMaxBytesThrown, "invalid maxBytes on allowed path fails with invalid_argument before secrets.get");

    // Allowed calls proceed past main checks (including omitted domain filter -> "all" and trimmed team) and stop at secrets.get.
    deniedAt("secrets.get", "@submilli/fathom", () => {
        listMeetings({ teams: [" Sales "], includeSummary: true, includeTranscript: false });
    });
    deniedAt("secrets.get", "@submilli/fathom", () => {
        getTranscript(123);
    });
    deniedAt("secrets.get", "@submilli/fathom", () => {
        downloadTranscript(123, "/allowed/transcript.md");
    });
    deniedAt("secrets.get", "@submilli/fathom", () => {
        getSummary(123);
    });
    deniedAt("secrets.get", "@submilli/fathom", () => {
        listTeamMembers({ team: "  Sales  " });
    });
    return "Fathom read and download capability checks passed";
}
