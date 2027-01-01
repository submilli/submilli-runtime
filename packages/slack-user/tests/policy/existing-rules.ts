// Run through `submilli run --blueprint existing-rules.yaml`, not the allow-all build test runner.
// Rules that name only the fields reads reported before keep their outcomes, whatever the new fields hold.
import {
    downloadFile, getFile, getMessage, getThread, listChannels, listMessages, listUsers, search,
} from "@submilli/slack-user";

const ALLOWED = "C0123456789";
const OTHER = "C0OTHER0000";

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

function allowed(action: () => void): void {
    deniedAt("secrets.get", "@submilli/slack-user", action);
}

function denied(capability: string, action: () => void): void {
    deniedAt(capability, "main", action);
}

function main(): string {
    // A channel rule allows its channel with any page options and still denies other channels.
    allowed(() => { listMessages(ALLOWED); });
    allowed(() => { listMessages(ALLOWED, { limit: 999, cursor: "bmV4dA==", oldest: "0", latest: "1900000000.000001", inclusive: true }); });
    denied("slack.com/user/listMessages", () => { listMessages(OTHER); });
    denied("slack.com/user/listMessages", () => { listMessages(OTHER, { limit: 1 }); });
    allowed(() => { getThread(ALLOWED, "1750000000.000100"); });
    allowed(() => { getThread(ALLOWED, "1750000000.000100", { limit: 1000, cursor: "bmV4dA==" }); });
    denied("slack.com/user/getThread", () => { getThread(OTHER, "1750000000.000100"); });
    allowed(() => { getMessage({ channelId: ALLOWED, ts: "1750000000.000100" }); });
    allowed(() => { getMessage({ channelId: ALLOWED, ts: "1750000001.000200", threadTs: "1750000000.000100" }); });
    denied("slack.com/user/getMessage", () => { getMessage({ channelId: OTHER, ts: "1750000000.000100" }); });

    // A rule with no filter allows every call, with or without the new fields set.
    allowed(() => { listChannels(); });
    allowed(() => { listChannels({ limit: 1000, cursor: "bmV4dA==" }); });
    allowed(() => { listUsers(); });
    allowed(() => { listUsers({ limit: 1000, cursor: "bmV4dA==" }); });
    allowed(() => { search("anything"); });
    allowed(() => { search("anything", { limit: 20, cursor: "bmV4dA==", contentTypes: ["messages", "files"], before: 1900000000, after: 0 }); });
    allowed(() => { getFile("F012ABCDEF"); });

    // A path rule keeps deciding downloads for every file ID.
    allowed(() => { downloadFile("F012ABCDEF", "/downloads/report.pdf"); });
    denied("slack.com/user/downloadFile", () => { downloadFile("F012ABCDEF", "/elsewhere/report.pdf"); });
    return "existing rule checks passed";
}
