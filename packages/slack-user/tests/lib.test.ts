import { label } from "submilli:test";
import { SlackError, MessageRef, SearchOptions, SendMessageInput, getMessage, getThread, listChannels, listMessages, listUsers, search } from "@submilli/slack-user";

function main(): void {
    label("SlackError preserves stable machine-readable fields");
    const err = new SlackError("rate_limited", "Slack API error: rate_limited", 429);
    assert(err.code === "rate_limited", "error code is preserved");
    assert(err.status === 429, "HTTP status is preserved");
    assert(err.message.includes("rate_limited"), "message is actionable");

    label("public inputs serialize as plain structs");
    const ref: MessageRef = { channelId: "C1", ts: "123.456", threadTs: "123.000" };
    const searchOptions: SearchOptions = { limit: 10, contentTypes: ["messages", "files"] };
    const send: SendMessageInput = { channelId: "C1", text: "hello", threadTs: "123.000" };
    assert(JSON.stringify(ref).includes("threadTs"), "message refs carry an optional thread root");
    assert(searchOptions.limit === 10, "search options are typed");
    assert(send.text === "hello", "send input is typed");

    label("an unbound user token is reported before any request");
    let code = "none";
    try {
        search("quarterly plan");
    } catch (e) {
        if (e instanceof SlackError) code = e.code;
    }
    assert(code === "missing_token", "got " + code);

    label("a page size that is not a whole number of at least 1 is refused before the token");
    for (const limit of [0, -5, 1.5, Number.NaN, Number.POSITIVE_INFINITY]) {
        assert(codeOf(() => { listMessages("C1", { limit: limit }); }) === "invalid_limit", "listMessages limit " + limit.toString());
        assert(codeOf(() => { getThread("C1", "1712345678.123456", { limit: limit }); }) === "invalid_limit", "getThread limit " + limit.toString());
        assert(codeOf(() => { search("plan", { limit: limit }); }) === "invalid_limit", "search limit " + limit.toString());
        assert(codeOf(() => { listChannels({ limit: limit }); }) === "invalid_limit", "listChannels limit " + limit.toString());
        assert(codeOf(() => { listUsers({ limit: limit }); }) === "invalid_limit", "listUsers limit " + limit.toString());
    }
    assert(codeOf(() => { listMessages("C1", { limit: 1 }); }) === "missing_token", "limit 1 reaches the token");

    label("a timestamp in any spelling but Slack's is refused before the token");
    for (const bad of ["1.7e9", "1712345678.", ".5", "now", "", "1712345678.1234567", "1" + "0".repeat(400)]) {
        assert(codeOf(() => { listMessages("C1", { oldest: bad }); }) === "invalid_ts", "oldest " + bad);
        assert(codeOf(() => { listMessages("C1", { latest: bad }); }) === "invalid_ts", "latest " + bad);
        assert(codeOf(() => { getThread("C1", bad); }) === "invalid_ts", "threadTs " + bad);
        assert(codeOf(() => { getMessage({ channelId: "C1", ts: bad }); }) === "invalid_ts", "ts " + bad);
    }
    assert(codeOf(() => { listMessages("C1", { oldest: "1712345678", latest: "1712345678.123456" }); }) === "missing_token", "Slack timestamps reach the token");
    assert(codeOf(() => { listMessages("C1", { oldest: "0" }); }) === "missing_token", "the start of time reaches the token");
    assert(codeOf(() => { getThread("C1", "1712345678.123456", { cursor: "" }); }) === "missing_token", "an empty cursor reaches the token");
}

function codeOf(action: () => void): string {
    try {
        action();
    } catch (e) {
        if (e instanceof SlackError) return e.code;
        throw e;
    }
    return "none";
}
