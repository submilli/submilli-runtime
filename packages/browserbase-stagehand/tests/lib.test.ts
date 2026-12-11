import { label } from "submilli:test";
import { BrowserbaseError } from "@submilli/browserbase-stagehand";
import {
    MAX_TRANSIENT_RETRIES,
    browserbaseHttpError,
    fetchHost,
    frameIdValue,
    hasPositiveRetryAfter,
    isTransientHttpStatus,
    pageTarget,
    normalizeLiveViewJson,
    normalizeSessionJson,
    retryTransient,
    shouldRetryTransient,
} from "../src/internal";
import {
    assertNoCredentialEcho,
    buildActBody,
    buildCloseTargetRequest,
    buildCreateTargetRequest,
    buildExtractBody,
    buildGotoBody,
    buildObserveBody,
    buildPageClearedCondition,
    buildReplayBody,
    buildStartBody,
    checkedWsTimeout,
    copyAction,
    mapWsHandshakeError,
    normalizeActJson,
    normalizeCloseTargetJson,
    normalizeCreateTargetJson,
    normalizeEndJson,
    normalizeNavigateJson,
    normalizeExtractJson,
    normalizeObserveJson,
    normalizeStartJson,
    resolveReplayArgs,
    stagehandStart,
} from "../src/stagehand";

function expectCode(code: string, action: () => void): void {
    let matched = false;
    try { action(); } catch (cause) {
        if (cause instanceof BrowserbaseError) matched = cause.code === code && cause.status === 0;
    }
    assert(matched, "expected " + code);
}

function main(): void {
    label("goto host is normalized and credentials are rejected");
    assert(fetchHost("https://EXAMPLE.com./docs") === "example.com", "trailing dot is not part of the host");
    expectCode("invalid_argument", () => { fetchHost("https://user:secret@example.com/"); });
    expectCode("invalid_argument", () => { fetchHost("https:user:secret@example.com/"); });
    expectCode("invalid_argument", () => { fetchHost("https:/user:secret@example.com/"); });
    expectCode("invalid_argument", () => { fetchHost("https:\\\\user:secret@example.com/"); });
    expectCode("invalid_argument", () => { fetchHost("https:/\t/user:secret@example.com/"); });
    expectCode("invalid_argument", () => { fetchHost("\u0001https://user:secret@example.com/"); });
    assert(fetchHost("https://example.com/foo@bar") === "example.com", "an at sign in the path is not userinfo");
    const docs = pageTarget("https://EXAMPLE.com./docs/a");
    assert(docs.host === "example.com" && docs.path === "/docs/a" && docs.protocol === "https", "navigation grant fields");
    assert(fetchHost("https://example.com/?q=@") === "example.com", "an at sign in the query is not userinfo");
    expectCode("invalid_argument", () => { fetchHost("file:///etc/passwd"); });
    expectCode("invalid_argument", () => { fetchHost("https://example.com/ "); });

    label("connection secrets are dropped from session and live view payloads");
    const cleaned = normalizeSessionJson('{"id":"sess_1","createdAt":"t","updatedAt":"t","startedAt":"t","expiresAt":"t","status":"RUNNING","proxyBytes":0,"keepAlive":false,"region":"us-west-2","connectUrl":"wss://connect.browserbase.com?apiKey=bb_live_secret","signingKey":"secret","seleniumRemoteUrl":"https://connect.browserbase.com?apiKey=bb_live_secret"}');
    const encoded = JSON.stringify(cleaned);
    assert(cleaned.id === "sess_1" && !encoded.includes("apiKey") && !encoded.includes("signingKey") && !encoded.includes("connectUrl"), "session secrets dropped");
    expectCode("invalid_response", () => { normalizeLiveViewJson('{"debuggerUrl":"https://www.browserbase.com/sessions/1?apiKey=bb_live_secret","debuggerFullscreenUrl":"https://www.browserbase.com/sessions/1","pages":[],"wsUrl":"wss://connect.browserbase.com?signingKey=abc"}'); });
    expectCode("invalid_response", () => { normalizeLiveViewJson('{"debuggerUrl":"https://www.browserbase.com/devtools?signingKey=abc","debuggerFullscreenUrl":"https://www.browserbase.com/devtools","pages":[],"wsUrl":"wss://connect.browserbase.com"}'); });
    const pageUrl = normalizeLiveViewJson('{"debuggerUrl":"https://www.browserbase.com/devtools","debuggerFullscreenUrl":"https://www.browserbase.com/devtools","pages":[{"id":"p1","url":"https://example.com/docs?apiKey=pk_test_demo","title":"Docs","faviconUrl":"https://example.com/favicon.ico","debuggerUrl":"https://www.browserbase.com/devtools/page","debuggerFullscreenUrl":"https://www.browserbase.com/devtools/page/full"}]}');
    assert(pageUrl.pages[0].url.includes("apiKey=pk_test_demo"), "a page URL is not a connection secret");
    expectCode("invalid_response", () => { normalizeLiveViewJson('{"debuggerUrl":"https://www.browserbase.com/devtools?apiKey%3Dsecret","debuggerFullscreenUrl":"https://www.browserbase.com/devtools","pages":[],"wsUrl":"wss://connect.browserbase.com"}'); });
    expectCode("invalid_response", () => { normalizeLiveViewJson('{"debuggerUrl":"https://www.browserbase.com/devtools?api%4Bey=bb_live_secret","debuggerFullscreenUrl":"https://www.browserbase.com/devtools","pages":[],"wsUrl":"wss://connect.browserbase.com"}'); });
    expectCode("invalid_response", () => { normalizeLiveViewJson('{"debuggerUrl":"https://www.browserbase.com/devtools?signing%4Bey=abc","debuggerFullscreenUrl":"https://www.browserbase.com/devtools","pages":[],"wsUrl":"wss://connect.browserbase.com"}'); });
    expectCode("invalid_response", () => { normalizeLiveViewJson('{"debuggerUrl":"https://www.browserbase.com/devtools?api%4Bey=bb_live_secret#%","debuggerFullscreenUrl":"https://www.browserbase.com/devtools","pages":[]}'); });
    expectCode("invalid_response", () => { normalizeLiveViewJson('{"debuggerUrl":"https://www.browserbase.com/devtools?apiKey%3\tDsecret","debuggerFullscreenUrl":"https://www.browserbase.com/devtools","pages":[]}'); });
    expectCode("invalid_response", () => { normalizeLiveViewJson('{"debuggerUrl":"https://www.browserbase.com/devtools?api\tKey=bb_live_secret","debuggerFullscreenUrl":"https://www.browserbase.com/devtools","pages":[]}'); });
    const live = normalizeLiveViewJson('{"debuggerUrl":"https://www.browserbase.com/devtools/inspector.html?wss=connect.browserbase.com/debug/sess_1","debuggerFullscreenUrl":"https://www.browserbase.com/devtools-fullscreen/inspector.html?wss=connect.browserbase.com/debug/sess_1","pages":[{"id":"p1","url":"https://example.com","title":"Example","faviconUrl":"https://example.com/favicon.ico","debuggerUrl":"https://www.browserbase.com/devtools/page","debuggerFullscreenUrl":"https://www.browserbase.com/devtools/page/full"}],"wsUrl":"wss://connect.browserbase.com/debug/sess_1"}');
    assert(!JSON.stringify(live).includes("wsUrl") && live.pages.length === 1, "websocket URL omitted");

    label("stagehand start uses Model Gateway and does not return a CDP URL");
    const start = stagehandStart({});
    const startBody = buildStartBody(start);
    assert(start.model === "google/gemini-2.5-flash" && start.solveCaptchas === false && start.selfHeal === true, "stagehand defaults");
    assert(startBody.includes('"modelName":"google/gemini-2.5-flash"') && !startBody.includes("projectId") && !startBody.includes("apiKey") && !startBody.includes("cdpUrl"), "start body");
    const started = normalizeStartJson('{"success":true,"data":{"sessionId":"c4dbf3a9-9a58-4b22-8a1c-9f20f9f9e123","cdpUrl":"wss://connect.browserbase.com/?signingKey=abc123","available":true}}');
    assert(started === "c4dbf3a9-9a58-4b22-8a1c-9f20f9f9e123", "CDP URL dropped");
    expectCode("invalid_argument", () => { stagehandStart({ model: "not a model" }); });
    label("browser context comes from blueprint configuration, not caller options");
    const configured = stagehandStart({ persistContext: true }, "context_linkedin");
    const configuredBody = buildStartBody(configured);
    assert(configuredBody.includes('"context":{"id":"context_linkedin","persist":true}'), "bound context is persisted");
    assert(!startBody.includes('"context":'), "unbound browser has no saved context");
    expectCode("invalid_argument", () => { stagehandStart({}, ""); });
    expectCode("invalid_argument", () => { stagehandStart({}, "../other"); });
    const unbound = stagehandStart({ persistContext: true });
    assert(unbound.contextId === "" && !unbound.persistContext, "missing context disables persistence");
    assert(!buildStartBody(unbound).includes('"context":'), "missing context is omitted even when persistence was requested");
    expectCode("invalid_response", () => { normalizeStartJson('{"success":true,"data":{"sessionId":"wss://connect.browserbase.com?apiKey=bb_live_secret","available":true}}'); });
    expectCode("invalid_response", () => { normalizeStartJson('{"success":true,"data":{"sessionId":"..","available":true}}'); });
    expectCode("invalid_response", () => { normalizeStartJson('{"success":true,"data":{"sessionId":"../admin","available":true}}'); });

    label("goto, act, observe, and extract bodies stay atomic and omit provider keys");
    const gotoBody = buildGotoBody("https://example.com", "domcontentloaded", undefined);
    assert(gotoBody.includes('"waitUntil":"domcontentloaded"') && !gotoBody.includes("projectId"), "goto waits for DOM content");
    const actBody = buildActBody("click the Sign in button", undefined, undefined);
    assert(actBody.includes('"input":"click the Sign in button"') && !actBody.includes("apiKey"), "atomic act");
    const replay = buildReplayBody({ selector: "#login", description: "Sign in", method: "click", arguments: [], backendNodeId: null }, undefined);
    assert(replay.includes('"selector":"#login"') && replay.includes('"method":"click"'), "replay uses the observed selector");
    const observed = buildObserveBody("find the email input", undefined, undefined, undefined);
    assert(observed.includes('"instruction":"find the email input"'), "observe instruction");
    const extracted = buildExtractBody("extract the title", '{"type":"object"}', undefined, undefined, false, undefined);
    assert(extracted.includes('"schema":{"type":"object"}') && !extracted.includes("screenshot"), "extract schema without a screenshot");
    expectCode("invalid_argument", () => { buildExtractBody("title", '{"type":"object"},"options":{"model":{"apiKey":"sk-test"}}}', undefined, undefined, false, undefined); });
    expectCode("invalid_argument", () => { buildExtractBody("title", '{"type":"object"},"streamResponse":true}', undefined, undefined, false, undefined); });
    expectCode("invalid_argument", () => { buildExtractBody("title", "{", undefined, undefined, false, undefined); });
    expectCode("invalid_argument", () => { buildExtractBody("title", '["array"]', undefined, undefined, false, undefined); });
    expectCode("invalid_argument", () => { buildActBody("  ", undefined, undefined); });

    label("stagehand responses preserve action success and drop nothing required");
    const acted = normalizeActJson('{"success":true,"data":{"result":{"success":true,"message":"clicked","actionDescription":"Sign in","actions":[{"selector":"#login","description":"Sign in","method":"click","arguments":[]}]},"actionId":"act_1"}}');
    assert(acted.success && acted.actions[0].method === "click" && acted.actionId === "act_1", "act result");
    const planned = normalizeObserveJson('{"success":true,"data":{"result":[{"selector":"#email","description":"Email"}]}}');
    assert(planned.length === 1 && planned[0].method === null && planned[0].arguments.length === 0, "sparse observe action");
    const data = normalizeExtractJson('{"success":true,"data":{"result":{"title":"Example"},"actionId":"ex_1"}}');
    const title = data.data as { title: string };
    assert(title.title === "Example" && data.actionId === "ex_1", "extract data");
    normalizeEndJson('{"success":true}');
    normalizeNavigateJson('{"success":true,"data":{"url":"https://example.com"}}');
    expectCode("invalid_response", () => { normalizeEndJson('{"success":false}'); });
    expectCode("invalid_response", () => { normalizeNavigateJson('{"success":false,"data":{}}'); });
    expectCode("invalid_response", () => { normalizeActJson('{"success":false,"data":{}}'); });
    expectCode("invalid_argument", () => { copyAction({ selector: "", description: "x", method: null, arguments: [], backendNodeId: null }); });

    label("http errors name quota without calling the key invalid");
    const quota = browserbaseHttpError(402, null);
    assert(quota.code === "quota_exceeded" && quota.status === 402 && quota.message.includes("not an invalid API key"), "quota is not a bad key");
    assert(quota.message.includes("quota"), "quota message");
    const limited = browserbaseHttpError(429, "30");
    assert(limited.code === "rate_limited" && limited.retryAfter === "30", "retry after is preserved");

    label("rejectApiKey fails closed on deeply nested percent encoding");
    expectCode("invalid_response", () => {
        normalizeLiveViewJson('{"debuggerUrl":"https://www.browserbase.com/devtools?q=%25252525253D","debuggerFullscreenUrl":"https://www.browserbase.com/devtools","pages":[]}');
    });

    label("frameId validation and pass-through on Stagehand bodies");
    assert(frameIdValue("TARGET_01.a:b-c") === "TARGET_01.a:b-c", "valid frameId accepted");
    assert(frameIdValue("a".repeat(128)) === "a".repeat(128), "128-char frameId accepted");
    expectCode("invalid_argument", () => { frameIdValue(""); });
    expectCode("invalid_argument", () => { frameIdValue("bad/id"); });
    expectCode("invalid_argument", () => { frameIdValue("bad id"); });
    expectCode("invalid_argument", () => { frameIdValue("a".repeat(129)); });

    const gotoWithFrame = buildGotoBody("https://example.com", "domcontentloaded", undefined, "TAB_2");
    assert(gotoWithFrame.includes('"frameId":"TAB_2"'), "goto emits frameId");
    assert(!gotoBody.includes("frameId"), "goto omits frameId when absent");
    const actWithFrame = buildActBody("click Continue", undefined, undefined, "TAB_2");
    assert(actWithFrame.includes('"frameId":"TAB_2"'), "act emits frameId");
    assert(!actBody.includes("frameId"), "act omits frameId when absent");
    const replayWithFrame = buildReplayBody({ selector: "#login", description: "Sign in", method: "click", arguments: [], backendNodeId: null }, undefined, "TAB_2");
    assert(replayWithFrame.includes('"frameId":"TAB_2"'), "replay emits frameId");
    assert(!replay.includes("frameId"), "replay omits frameId when absent");
    const observeWithFrame = buildObserveBody("find button", undefined, undefined, undefined, "TAB_2");
    assert(observeWithFrame.includes('"frameId":"TAB_2"'), "observe emits frameId");
    assert(!observed.includes("frameId"), "observe omits frameId when absent");
    const extractWithFrame = buildExtractBody("extract title", '{"type":"object"}', undefined, undefined, false, undefined, "TAB_2");
    assert(extractWithFrame.includes('"frameId":"TAB_2"'), "extract emits frameId");
    assert(!extracted.includes("frameId"), "extract omits frameId when absent");
    expectCode("invalid_argument", () => { buildGotoBody("https://example.com", "domcontentloaded", undefined, "../bad"); });

    label("CDP Target.createTarget and Target.closeTarget builders and normalizers");
    assert(checkedWsTimeout(1) === 1, "min ws timeout");
    assert(checkedWsTimeout(15000) === 15000, "valid ws timeout");
    assert(checkedWsTimeout(60000) === 60000, "max ws timeout");
    expectCode("invalid_argument", () => { checkedWsTimeout(0); });
    expectCode("invalid_argument", () => { checkedWsTimeout(-1); });
    expectCode("invalid_argument", () => { checkedWsTimeout(60001); });
    expectCode("invalid_argument", () => { checkedWsTimeout(1.5); });
    expectCode("invalid_argument", () => { checkedWsTimeout(NaN); });
    expectCode("invalid_argument", () => { checkedWsTimeout(Infinity); });

    const createReq = buildCreateTargetRequest("https://example.com/tab", true);
    assert(createReq === '{"id":1,"method":"Target.createTarget","params":{"url":"https://example.com/tab","background":true}}', "createTarget payload");
    const closeReq = buildCloseTargetRequest("TAB_2");
    assert(closeReq === '{"id":1,"method":"Target.closeTarget","params":{"targetId":"TAB_2"}}', "closeTarget payload");
    expectCode("invalid_argument", () => { buildCloseTargetRequest("bad?id"); });

    assert(normalizeCreateTargetJson({ kind: "text", text: '{"id":1,"result":{"targetId":"TARGET_42"}}', skippedFrames: 2 }) === "TARGET_42", "createTarget normalizes targetId");
    assert(normalizeCreateTargetJson({ kind: "text", text: '{"id":1,"error":null,"result":{"targetId":"TARGET_43"}}', skippedFrames: 0 }) === "TARGET_43", "null error with valid result succeeds");
    assertNoCredentialEcho("TARGET_42", "  bb_live_secret  ");
    expectCode("invalid_response", () => { assertNoCredentialEcho("prefix_bb_live_secret_suffix", "  bb_live_secret  "); });
    expectCode("invalid_response", () => { normalizeCreateTargetJson({ kind: "binary", skippedFrames: 0 }); });
    expectCode("invalid_response", () => { normalizeCreateTargetJson({ kind: "text", text: "null", skippedFrames: 0 }); });
    expectCode("invalid_response", () => { normalizeCreateTargetJson({ kind: "text", text: "[]", skippedFrames: 0 }); });
    expectCode("invalid_response", () => { normalizeCreateTargetJson({ kind: "text", text: '{"id":1,"result":null}', skippedFrames: 0 }); });
    expectCode("invalid_response", () => { normalizeCreateTargetJson({ kind: "text", text: '{"id":1,"result":[]}', skippedFrames: 0 }); });
    expectCode("invalid_response", () => { normalizeCreateTargetJson({ kind: "text", text: '{"id":1,"error":"boom"}', skippedFrames: 0 }); });
    expectCode("invalid_response", () => { normalizeCreateTargetJson({ kind: "text", text: '{"id":1,"error":[]}', skippedFrames: 0 }); });
    expectCode("invalid_response", () => { normalizeCreateTargetJson({ kind: "text", text: '{"id":1,"error":{"code":null}}', skippedFrames: 0 }); });
    expectCode("invalid_response", () => { normalizeCreateTargetJson({ kind: "text", text: '{"id":2,"result":{"targetId":"TARGET_42"}}', skippedFrames: 0 }); });
    expectCode("invalid_response", () => { normalizeCreateTargetJson({ kind: "text", text: '{"id":1,"result":{"targetId":"../escape"}}', skippedFrames: 0 }); });

    let cdpMessage = "";
    try {
        normalizeCreateTargetJson({ kind: "text", text: '{"id":1,"error":{"code":-32602,"message":"secret_url_must_not_echo"}}', skippedFrames: 0 });
    } catch (cause) {
        if (cause instanceof BrowserbaseError && cause.code === "cdp_error") cdpMessage = cause.message;
    }
    assert(cdpMessage.includes("-32602") && !cdpMessage.includes("secret_url_must_not_echo"), "CDP error scrubs message and includes numeric code");
    expectCode("invalid_response", () => { normalizeCreateTargetJson({ kind: "text", text: '{"id":1,"error":{"code":"bad"}}', skippedFrames: 0 }); });

    assert(normalizeCloseTargetJson({ kind: "text", text: '{"id":1,"result":{"success":true}}', skippedFrames: 0 }) === true, "closeTarget boolean true");
    assert(normalizeCloseTargetJson({ kind: "text", text: '{"id":1,"result":{"success":false}}', skippedFrames: 0 }) === false, "closeTarget boolean false");
    assert(normalizeCloseTargetJson({ kind: "text", text: '{"id":1,"result":{}}', skippedFrames: 0 }) === true, "closeTarget empty object treated as true");
    expectCode("invalid_response", () => { normalizeCloseTargetJson({ kind: "text", text: '{"id":1,"result":{"success":"yes"}}', skippedFrames: 0 }); });
    expectCode("cdp_error", () => { normalizeCloseTargetJson({ kind: "text", text: '{"id":1,"error":{"code":-32000,"message":"No target"}}', skippedFrames: 0 }); });

    label("replay options overload and WebSocket HTTP handshake status mapping");
    const rBag = resolveReplayArgs({ frameId: "TAB_2", timeoutMs: 5000 }, undefined);
    assert(rBag.frameId === "TAB_2" && rBag.timeoutMs === 5000, "replay options bag");
    const rBagFrameOnly = resolveReplayArgs({ frameId: "TAB_2" }, undefined);
    assert(rBagFrameOnly.frameId === "TAB_2" && rBagFrameOnly.timeoutMs === undefined, "replay options frameId only");
    const rPositional = resolveReplayArgs(3000, "TAB_2");
    assert(rPositional.frameId === "TAB_2" && rPositional.timeoutMs === 3000, "replay positional args");
    expectCode("invalid_argument", () => { resolveReplayArgs({ timeoutMs: 1000 }, "TAB_2"); });

    const expectHttpStatus = (code: string, status: number, msg: string): void => {
        const mapped = mapWsHandshakeError(new Error(msg));
        assert(
            mapped instanceof BrowserbaseError && mapped.code === code && mapped.status === status,
            "expected " + code + " with status " + status.toString(),
        );
    };
    expectHttpStatus("unauthorized", 401, "WebSocket handshake rejected with HTTP 401");
    expectHttpStatus("quota_exceeded", 402, "WebSocket handshake rejected with HTTP 402");
    expectHttpStatus("forbidden", 403, "WebSocket handshake rejected with HTTP 403");
    expectHttpStatus("not_found", 404, "WebSocket handshake rejected with HTTP 404");
    expectHttpStatus("rate_limited", 429, "WebSocket handshake rejected with HTTP 429");
    const passthrough = mapWsHandshakeError(new Error("WebSocket exchange timed out"));
    assert(
        !(passthrough instanceof BrowserbaseError) && passthrough.message === "WebSocket exchange timed out",
        "non-HTTP WebSocket errors return unchanged",
    );

    label("pageClearedCondition validates predicates and strips query/fragment from URL prefixes");
    const cond = buildPageClearedCondition({
        frameId: "TAB_1",
        urlLeftPrefix: "https://PORTAL.example.com./login?next=/home#top",
        titleLeftAny: ["Just a moment", "Verify you are human"],
        settleSeconds: 3,
    });
    assert(cond.kind === "browser.page_cleared", "condition kind");
    assert(cond.settleSeconds === 3, "settleSeconds preserved");
    assert(cond.params["frame_id"] === "TAB_1", "frame_id preserved");
    assert(cond.params["url_left_prefix"] === "https://portal.example.com/login", "URL prefix normalized without query/fragment");
    const ported = buildPageClearedCondition({
        urlLeftPrefix: "https://portal.example.com:8443/login?next=/app",
        urlMatchesPrefix: "https://portal.example.com:443/home",
        hostLeft: "AUTH.example.com..",
        titleLeftAny: ["  Verify  "],
    });
    assert(ported.params["url_left_prefix"] === "https://portal.example.com:8443/login", "non-default port preserved");
    assert(ported.params["url_matches_prefix"] === "https://portal.example.com/home", "default https port omitted");
    assert(ported.params["host_left"] === "auth.example.com", "trailing dots stripped from host");
    expectCode("invalid_argument", () => { buildPageClearedCondition({}); });
    expectCode("invalid_argument", () => { buildPageClearedCondition({ urlLeftPrefix: "https://user:pass@example.com/login" }); });
    expectCode("invalid_argument", () => { buildPageClearedCondition({ titleLeftAny: [] }); });
    expectCode("invalid_argument", () => { buildPageClearedCondition({ titleLeftAny: ["bad\ntitle"] }); });
    expectCode("invalid_argument", () => { buildPageClearedCondition({ hostLeft: ".example.com" }); });
    expectCode("invalid_argument", () => { buildPageClearedCondition({ hostLeft: "a..b" }); });
    expectCode("invalid_argument", () => { buildPageClearedCondition({ hostLeft: "-example.com" }); });
    expectCode("invalid_argument", () => { buildPageClearedCondition({ hostLeft: "example.com", settleSeconds: 61 }); });

    label("transient HTTP retry policy classifies 502/503/504 and respects Retry-After");
    assert(MAX_TRANSIENT_RETRIES === 2, "bounded default max retries");
    assert(isTransientHttpStatus(502) && isTransientHttpStatus(503) && isTransientHttpStatus(504), "502/503/504 are transient");
    assert(!isTransientHttpStatus(200) && !isTransientHttpStatus(400) && !isTransientHttpStatus(401) && !isTransientHttpStatus(403) && !isTransientHttpStatus(404) && !isTransientHttpStatus(429) && !isTransientHttpStatus(500), "only 502/503/504 are transient");
    assert(!hasPositiveRetryAfter(null) && !hasPositiveRetryAfter("") && !hasPositiveRetryAfter("  ") && !hasPositiveRetryAfter("0") && !hasPositiveRetryAfter(" 00 "), "absent or zero Retry-After allows immediate retry");
    assert(hasPositiveRetryAfter("1") && hasPositiveRetryAfter("30") && hasPositiveRetryAfter("Wed, 21 Oct 2026 07:28:00 GMT") && hasPositiveRetryAfter("-1"), "positive or non-numeric Retry-After stops immediate retry");
    assert(shouldRetryTransient(502, null) && shouldRetryTransient(503, "0") && shouldRetryTransient(504, ""), "502/503/504 without positive Retry-After retry");
    assert(!shouldRetryTransient(502, "5") && !shouldRetryTransient(503, "Wed, 21 Oct 2026 07:28:00 GMT"), "502/503/504 with positive Retry-After do not retry");
    assert(!shouldRetryTransient(429, null) && !shouldRetryTransient(400, null) && !shouldRetryTransient(401, null) && !shouldRetryTransient(403, null) && !shouldRetryTransient(404, null) && !shouldRetryTransient(500, null), "4xx and 500 never retry");

    label("retryTransient recovers on retry and stops on exhaustion or non-retryable status");
    interface FakeResponse { status: number; retryAfter: string | null; body: string; }
    const runSequence = (responses: FakeResponse[]): { calls: number; final: FakeResponse } => {
        let calls = 0;
        const final = retryTransient(
            (): FakeResponse => {
                const index = calls < responses.length ? calls : responses.length - 1;
                calls = calls + 1;
                return responses[index];
            },
            (response: FakeResponse) => response.status,
            (response: FakeResponse) => response.retryAfter,
        );
        return { calls: calls, final: final };
    };
    const recovered = runSequence([
        { status: 502, retryAfter: null, body: "bad gateway" },
        { status: 503, retryAfter: "0", body: "unavailable" },
        { status: 200, retryAfter: null, body: "ok" },
    ]);
    assert(recovered.calls === 3 && recovered.final.status === 200 && recovered.final.body === "ok", "succeeds on second retry");

    const exhausted = runSequence([
        { status: 502, retryAfter: null, body: "1" },
        { status: 503, retryAfter: null, body: "2" },
        { status: 504, retryAfter: null, body: "3" },
        { status: 200, retryAfter: null, body: "never reached" },
    ]);
    assert(exhausted.calls === 3 && exhausted.final.status === 504 && exhausted.final.body === "3", "stops after MAX_TRANSIENT_RETRIES retries");

    const delayed = runSequence([
        { status: 503, retryAfter: "10", body: "wait" },
        { status: 200, retryAfter: null, body: "never reached" },
    ]);
    assert(delayed.calls === 1 && delayed.final.status === 503 && delayed.final.retryAfter === "10", "positive Retry-After stops immediately");

    const badReq = runSequence([
        { status: 400, retryAfter: null, body: "bad" },
        { status: 200, retryAfter: null, body: "never reached" },
    ]);
    assert(badReq.calls === 1 && badReq.final.status === 400, "4xx never retries");
    expectCode("invalid_argument", () => {
        retryTransient(() => ({ status: 200, retryAfter: null }), (r) => r.status, (r) => r.retryAfter, -1);
    });
}
