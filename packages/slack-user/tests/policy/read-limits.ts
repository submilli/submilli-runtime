// Run through `submilli run --blueprint read-limits.yaml`, not the allow-all build test runner.
import {
    SearchOptions, SlackError, downloadFile, getFile, getMessage, getThread, listChannels, listMessages, listUsers, search,
} from "@submilli/slack-user";

const CHANNEL = "C0123456789";
const IN_WINDOW = "1750000000.000100";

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
    // This denial proves the read rule allowed the call, without reading a token or calling Slack.
    deniedAt("secrets.get", "@submilli/slack-user", action);
}

function denied(capability: string, action: () => void): void {
    deniedAt(capability, "main", action);
}

function rejected(code: string, action: () => void): void {
    let outcome = "no error";
    try {
        action();
    } catch (error: SlackError) {
        outcome = error.code;
    } catch (error) {
        outcome = error.name + ": " + error.message;
    }
    assert(outcome === code, "expected " + code + ", got " + outcome);
}

function pageSizeIsCapped(): void {
    const history = "slack.com/user/listMessages";
    allowed(() => { listMessages(CHANNEL, { limit: 20, oldest: IN_WINDOW, latest: "1760000000" }); });
    denied(history, () => { listMessages(CHANNEL, { limit: 21, oldest: IN_WINDOW, latest: "1760000000" }); });
    // An omitted limit is null, so Slack's own default page size cannot slip past the cap.
    denied(history, () => { listMessages(CHANNEL, { oldest: IN_WINDOW, latest: "1760000000" }); });
    denied(history, () => { listMessages(CHANNEL); });
    denied(history, () => { listMessages(CHANNEL, { limit: 20, cursor: "bmV4dA==", oldest: IN_WINDOW, latest: "1760000000" }); });
    // Slack reads 0 as "no limit" on some methods; the package refuses it before the check.
    for (const limit of [0, -1, 2.5]) {
        rejected("invalid_limit", () => { listMessages(CHANNEL, { limit: limit, oldest: IN_WINDOW, latest: "1760000000" }); });
    }
    allowed(() => { listUsers({ limit: 200 }); });
    denied("slack.com/user/listUsers", () => { listUsers({ limit: 200, cursor: "dXNlcjpVMDYxTkZUVDI=" }); });
    denied("slack.com/user/listUsers", () => { listUsers({ limit: 201 }); });
    denied("slack.com/user/listUsers", () => { listUsers(); });
}

function cursorIsGated(): void {
    const thread = "slack.com/user/getThread";
    allowed(() => { getThread(CHANNEL, IN_WINDOW, { limit: 50 }); });
    // Slack reads an empty cursor as the first page, and so does the check.
    allowed(() => { getThread(CHANNEL, IN_WINDOW, { limit: 50, cursor: "" }); });
    denied(thread, () => { getThread(CHANNEL, IN_WINDOW, { limit: 50, cursor: "bmV4dF90czoxNzUwMDAwMDAx" }); });
    denied(thread, () => { getThread(CHANNEL, IN_WINDOW, { limit: 51 }); });
    denied(thread, () => { getThread(CHANNEL, "1600000000.000100", { limit: 50 }); });
    allowed(() => { listChannels({ limit: 100 }); });
    denied("slack.com/user/listChannels", () => { listChannels({ limit: 100, cursor: "dGVhbTpDMDYxRkE1UEI=" }); });
}

function timeWindowIsBounded(): void {
    const history = "slack.com/user/listMessages";
    // Before the window, after it, and open-ended on either side.
    denied(history, () => { listMessages(CHANNEL, { limit: 10, oldest: "1600000000", latest: "1760000000" }); });
    denied(history, () => { listMessages(CHANNEL, { limit: 10, oldest: IN_WINDOW, latest: "1900000000.000001" }); });
    denied(history, () => { listMessages(CHANNEL, { limit: 10, latest: "1760000000" }); });
    denied(history, () => { listMessages(CHANNEL, { limit: 10, oldest: IN_WINDOW }); });
    // Bounds are compared as seconds, so the fraction counts.
    denied(history, () => { listMessages(CHANNEL, { limit: 10, oldest: "1699999999.999999", latest: "1760000000" }); });
    allowed(() => { listMessages(CHANNEL, { limit: 10, oldest: "1700000000.000000", latest: "1800000000" }); });
    // Only Slack's own timestamp spelling reaches the check: up to ten digits and six decimals.
    for (const bad of ["1.7e9", " 1750000000", "1750000000.", "", "-1", "1750000000.0000001", "17500000000"]) {
        rejected("invalid_ts", () => { listMessages(CHANNEL, { limit: 10, oldest: bad, latest: "1760000000" }); });
    }
    allowed(() => { getMessage({ channelId: CHANNEL, ts: IN_WINDOW }); });
    allowed(() => { getMessage({ channelId: CHANNEL, ts: "1750000001.000200", threadTs: IN_WINDOW }); });
    denied("slack.com/user/getMessage", () => { getMessage({ channelId: CHANNEL, ts: "1600000000.000100" }); });
    denied("slack.com/user/getMessage", () => { getMessage({ channelId: CHANNEL, ts: IN_WINDOW, threadTs: "1600000000.000100" }); });
    rejected("invalid_ts", () => { getMessage({ channelId: CHANNEL, ts: IN_WINDOW, threadTs: "root" }); });
    rejected("invalid_ts", () => { getMessage({ channelId: CHANNEL, ts: "latest" }); });
    rejected("invalid_ts", () => { getThread(CHANNEL, "", { limit: 10 }); });
}

function searchIsScoped(): void {
    const capability = "slack.com/user/search";
    const scoped: SearchOptions = { limit: 10, after: 1700000000, contentTypes: ["messages"] };
    allowed(() => { search("atlas launch notes", scoped); });
    denied(capability, () => { search("salary bands", scoped); });
    denied(capability, () => { search("atlas launch notes", { limit: 11, after: 1700000000, contentTypes: ["messages"] }); });
    denied(capability, () => { search("atlas launch notes", { limit: 10, after: 1600000000, contentTypes: ["messages"] }); });
    denied(capability, () => { search("atlas launch notes", { limit: 10, after: 1700000000, contentTypes: ["messages", "files"] }); });
    // Omitted content types are null and leave the choice to Slack, so the positive condition denies them.
    denied(capability, () => { search("atlas launch notes", { limit: 10, after: 1700000000 }); });
    denied(capability, () => { search("atlas launch notes", { limit: 10, after: 1700000000, contentTypes: [] }); });
    denied(capability, () => { search("atlas launch notes"); });
    // Each remaining option reaches the check under its own name.
    const messages: string[] = ["messages"];
    denied(capability, () => { search("atlas launch notes", { limit: 10, after: 1700000000, contentTypes: messages, cursor: "bmV4dA==" }); });
    allowed(() => { search("atlas launch notes", { limit: 10, after: 1700000000, before: 1750000000, contentTypes: messages }); });
    denied(capability, () => { search("atlas launch notes", { limit: 10, after: 1700000000, before: 1900000000, contentTypes: messages }); });
    allowed(() => { search("atlas launch notes", { limit: 10, after: 1700000000, contentTypes: messages, channelTypes: ["public_channel"] }); });
    denied(capability, () => { search("atlas launch notes", { limit: 10, after: 1700000000, contentTypes: messages, channelTypes: ["public_channel", "im"] }); });
    denied(capability, () => { search("atlas launch notes", { limit: 10, after: 1700000000, contentTypes: messages, contextChannelId: "C0123456789" }); });
    allowed(() => { search("atlas launch notes", { limit: 10, after: 1700000000, contentTypes: messages, includeContextMessages: false }); });
    denied(capability, () => { search("atlas launch notes", { limit: 10, after: 1700000000, contentTypes: messages, includeContextMessages: true }); });
    // A time bound that is not whole Unix seconds in Slack's timestamp range is refused.
    for (const bad of [-1, 1700000000.5, 10000000000, Number.NaN, Number.POSITIVE_INFINITY]) {
        rejected("invalid_ts", () => { search("atlas launch notes", { limit: 10, after: bad, contentTypes: messages }); });
        rejected("invalid_ts", () => { search("atlas launch notes", { limit: 10, after: 1700000000, before: bad, contentTypes: messages }); });
    }
}

function filesAreScopedById(): void {
    allowed(() => { getFile("F0ALLOWED"); });
    denied("slack.com/user/getFile", () => { getFile("F0OTHER"); });
    allowed(() => { downloadFile("F0ALLOWED", "/downloads/report.pdf"); });
    denied("slack.com/user/downloadFile", () => { downloadFile("F0OTHER", "/downloads/report.pdf"); });
    // The destination rule still applies to an allowed file ID.
    denied("fs.write", () => { downloadFile("F0ALLOWED", "/elsewhere/report.pdf"); });
}

function main(): string {
    pageSizeIsCapped();
    cursorIsGated();
    timeWindowIsBounded();
    searchIsScoped();
    filesAreScopedById();
    return "read limit checks passed";
}
