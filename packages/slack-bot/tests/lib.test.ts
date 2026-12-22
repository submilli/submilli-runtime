import { label } from "submilli:test";
import { SlackError, MessageRef, SendMessageInput, getMessage, getThread, listConversations, listMembers, listMessages, listUsers } from "@submilli/slack-bot";

function main(): void {
    label("SlackError preserves stable machine-readable fields");
    const err = new SlackError("not_in_channel", "Slack API error: not_in_channel", 200);
    assert(err.code === "not_in_channel", "error code is preserved");
    assert(err.status === 200, "Slack application errors retain the HTTP status");

    label("bot message inputs are plain structs");
    const ref: MessageRef = { channelId: "C1", ts: "123.456" };
    const send: SendMessageInput = { channelId: ref.channelId, text: "hello" };
    assert(send.channelId === "C1", "channel id passes through");
    assert(send.text === "hello", "message text passes through");

    label("an unbound bot token is reported before any request");
    let code = "none";
    try {
        listUsers();
    } catch (e) {
        if (e instanceof SlackError) code = e.code;
    }
    assert(code === "missing_token", "got " + code);

    label("a page size that is not a whole number of at least 1 is refused before the token");
    for (const limit of [0, -5, 1.5, Number.NaN, Number.POSITIVE_INFINITY]) {
        assert(codeOf(() => { listMessages("C1", { limit: limit }); }) === "invalid_limit", "listMessages limit " + limit.toString());
        assert(codeOf(() => { getThread("C1", "1712345678.123456", { limit: limit }); }) === "invalid_limit", "getThread limit " + limit.toString());
        assert(codeOf(() => { listConversations({ limit: limit }); }) === "invalid_limit", "listConversations limit " + limit.toString());
        assert(codeOf(() => { listMembers("C1", { limit: limit }); }) === "invalid_limit", "listMembers limit " + limit.toString());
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
