import { label } from "submilli:test";
import { ExchangeReply } from "submilli:ws";
import { BrowserbaseError } from "@submilli/browserbase-stagehand";
import {
    browserbaseHttpError,
    fetchHost,
    frameIdValue,
    pageTarget,
    normalizeLiveViewJson,
    normalizeSessionJson,
} from "../src/internal";
import {
    assertNoCredentialEcho,
    buildActBody,
    buildCloseTargetRequest,
    buildCreateTargetRequest,
    buildExtractBody,
    buildGotoBody,
    buildObserveBody,
    buildReplayBody,
    buildStartBody,
    checkedWsTimeout,
    copyAction,
    normalizeActJson,
    normalizeCloseTargetJson,
    normalizeCreateTargetJson,
    normalizeEndJson,
    normalizeNavigateJson,
    normalizeExtractJson,
    normalizeObserveJson,
    normalizeStartJson,
    stagehandStart,
} from "../src/stagehand";
import {
    buildAttachToTargetRequest,
    buildDescribeNodeRequest,
    buildGetFullAXTreeRequest,
    buildGetPartialAXTreeRequest,
    buildGetTargetsRequest,
    checkedBackendNodeId,
    checkedMaxAxNodes,
    isLikelyDynamicId,
    normalizeAccessibilityTreeReply,
    normalizeGetTargetsJson,
    normalizeInspectNodeReplies,
    parseAccessibilityTreeFrame,
    parseInspectedNodeFrames,
    parseScrubbedAttributes,
} from "../src/inspect";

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

    label("CDP inspectNode and inspectAccessibility request builders and target resolution");
    assert(checkedBackendNodeId(1) === 1 && checkedBackendNodeId(42) === 42, "valid backendNodeId");
    expectCode("invalid_argument", () => { checkedBackendNodeId(0); });
    expectCode("invalid_argument", () => { checkedBackendNodeId(-5); });
    expectCode("invalid_argument", () => { checkedBackendNodeId(1.5); });
    expectCode("invalid_argument", () => { checkedBackendNodeId(NaN); });
    expectCode("invalid_argument", () => { checkedBackendNodeId(Infinity); });
    assert(checkedMaxAxNodes(1) === 1 && checkedMaxAxNodes(200) === 200 && checkedMaxAxNodes(500) === 500, "valid maxNodes");
    expectCode("invalid_argument", () => { checkedMaxAxNodes(0); });
    expectCode("invalid_argument", () => { checkedMaxAxNodes(501); });
    expectCode("invalid_argument", () => { checkedMaxAxNodes(2.5); });

    assert(buildGetTargetsRequest() === '{"id":1,"method":"Target.getTargets","params":{}}', "getTargets payload");
    assert(buildAttachToTargetRequest("TAB_7") === '{"id":1,"method":"Target.attachToTarget","params":{"targetId":"TAB_7","flatten":true}}', "attachToTarget payload");
    assert(buildDescribeNodeRequest(42) === '{"id":2,"method":"DOM.describeNode","params":{"backendNodeId":42,"depth":1,"pierce":true}}', "describeNode payload");
    assert(buildGetPartialAXTreeRequest(42) === '{"id":3,"method":"Accessibility.getPartialAXTree","params":{"backendNodeId":42,"fetchRelatives":true}}', "getPartialAXTree payload");
    assert(buildGetFullAXTreeRequest() === '{"id":2,"method":"Accessibility.getFullAXTree","params":{}}', "getFullAXTree payload");

    const resolvedTarget = normalizeGetTargetsJson({
        kind: "text",
        text: '{"id":1,"result":{"targetInfos":[{"targetId":"SW_1","type":"service_worker","url":"https://example.com/sw.js"},{"targetId":"BLANK_1","type":"page","url":"about:blank"},{"targetId":"PAGE_2","type":"page","url":"https://app.example.com/login"}]}}',
        skippedFrames: 0,
    });
    assert(resolvedTarget === "PAGE_2", "prefers active non-blank page target");
    const blankFallback = normalizeGetTargetsJson({
        kind: "text",
        text: '{"id":1,"result":{"targetInfos":[{"targetId":"BLANK_1","type":"page","url":"about:blank"}]}}',
        skippedFrames: 0,
    });
    assert(blankFallback === "BLANK_1", "falls back to about:blank page when only blank page exists");
    expectCode("not_found", () => {
        normalizeGetTargetsJson({ kind: "text", text: '{"id":1,"result":{"targetInfos":[{"targetId":"SW_1","type":"service_worker"}]}}', skippedFrames: 0 });
    });

    label("DOM.describeNode strips input .value, sensitive attributes, editable text, and URL queries");
    const domInputReply: ExchangeReply = {
        kind: "text",
        text: JSON.stringify({
            id: 2,
            result: {
                node: {
                    backendNodeId: 42,
                    nodeType: 1,
                    nodeName: "INPUT",
                    localName: "input",
                    attributes: [
                        "type", "password",
                        "name", "password",
                        "id", "login-password",
                        "autocomplete", "current-password",
                        "data-testid", "pw-input",
                        "value", "SuperSecretPassword123!",
                        "defaultValue", "OldSecretPassword!",
                        "aria-valuetext", "SuperSecretPassword123!",
                        "data-csrf-token", "csrf_secret_999",
                        "data-session-id", "sess_secret_888",
                        "nonce", "nonce_777",
                        "placeholder", "Enter your password",
                        "required", "",
                    ],
                },
            },
        }),
        skippedFrames: 0,
    };
    const axInputReply: ExchangeReply = {
        kind: "text",
        text: JSON.stringify({
            id: 3,
            result: {
                nodes: [
                    {
                        nodeId: "ax1",
                        backendDOMNodeId: 42,
                        role: { type: "role", value: "textbox" },
                        name: {
                            type: "computedString",
                            value: "Account Password",
                            sources: [
                                { type: "relatedElement", value: { type: "computedString", value: "Account Password" } },
                            ],
                        },
                        value: { type: "string", value: "SuperSecretPassword123!" },
                        properties: [
                            { name: "required", value: { type: "boolean", value: true } },
                            { name: "valuetext", value: { type: "string", value: "SuperSecretPassword123!" } },
                        ],
                    },
                ],
            },
        }),
        skippedFrames: 0,
    };
    const inspectedInput = normalizeInspectNodeReplies(
        {
            kind: "text",
            text: axInputReply.text,
            skippedFrames: 0,
            replies: [
                { kind: "text", text: '{"id":1,"result":{"sessionId":"S1"}}', skippedFrames: 0 },
                domInputReply,
                axInputReply,
            ],
        },
        42,
        "PAGE_2",
    );
    const inspectedJson = JSON.stringify(inspectedInput);
    assert(!inspectedJson.includes("SuperSecretPassword123!"), "input value never leaks");
    assert(!inspectedJson.includes("OldSecretPassword!"), "defaultValue never leaks");
    assert(!inspectedJson.includes("csrf_secret_999"), "csrf token attribute dropped");
    assert(!inspectedJson.includes("sess_secret_888"), "session attribute dropped");
    assert(!inspectedJson.includes("nonce_777"), "nonce attribute dropped");
    assert(inspectedInput.tag === "input" && inspectedInput.role === "textbox", "tag and role extracted");
    assert(inspectedInput.accessibleName === "Account Password" && inspectedInput.label === "Account Password", "label and accessibleName extracted");
    assert(inspectedInput.text === null && inspectedInput.states.required === true, "input text is null and required state preserved");
    const attrNames = inspectedInput.attributes.map((a) => a.name);
    assert(attrNames.includes("type") && attrNames.includes("name") && attrNames.includes("autocomplete") && attrNames.includes("data-testid"), "locator attrs kept");
    assert(!attrNames.includes("value") && !attrNames.includes("defaultvalue") && !attrNames.includes("aria-valuetext"), "value attrs stripped");

    label("ranked portable locator synthesis orders testid > name > autocomplete > stable id > role > label > css");
    const kinds = inspectedInput.locators.map((l) => l.kind);
    assert(
        kinds.join(",") === "testid,name,autocomplete,id,role,label,css",
        "expected exact locator ranking, got: " + kinds.join(","),
    );
    assert(inspectedInput.locators[0].selector === '[data-testid="pw-input"]' && inspectedInput.locators[0].rank === 1, "rank 1 testid");
    assert(inspectedInput.locators[1].selector === 'input[name="password"]' && inspectedInput.locators[1].rank === 2, "rank 2 name");
    assert(inspectedInput.locators[2].selector === 'input[autocomplete="current-password"]' && inspectedInput.locators[2].rank === 3, "rank 3 autocomplete");
    assert(inspectedInput.locators[3].selector === "#login-password" && inspectedInput.locators[3].rank === 4, "rank 4 stable id");
    assert(inspectedInput.locators[4].selector === 'role=textbox[name="Account Password"]' && inspectedInput.locators[4].rank === 5, "rank 5 role");
    assert(inspectedInput.locators[5].selector === 'label="Account Password"' && inspectedInput.locators[5].rank === 6, "rank 6 label");
    assert(inspectedInput.locators[6].rank === 7 && !inspectedInput.locators[6].selector.includes("value"), "rank 7 value-free css");

    label("dynamic ids are demoted below role and label, and textarea/contenteditable text is redacted");
    assert(isLikelyDynamicId(":r0:") && isLikelyDynamicId("mui-12345") && isLikelyDynamicId("550e8400-e29b-41d4-a716-446655440000"), "dynamic id detection");
    assert(!isLikelyDynamicId("routing-number") && !isLikelyDynamicId("login_submit"), "stable id detection");

    const textareaNode = parseInspectedNodeFrames(
        {
            kind: "text",
            text: JSON.stringify({
                id: 2,
                result: {
                    node: {
                        backendNodeId: 55,
                        localName: "textarea",
                        attributes: ["id", ":r12:", "aria-label", "Bank routing notes", "autocomplete", "off"],
                        children: [{ nodeType: 3, nodeValue: "021000021 private bank note" }],
                    },
                },
            }),
            skippedFrames: 0,
        },
        { kind: "text", text: '{"id":3,"error":{"code":-32000,"message":"AX unavailable"}}', skippedFrames: 0 },
        55,
        "PAGE_2",
    );
    assert(textareaNode.text === null && !JSON.stringify(textareaNode).includes("021000021"), "textarea child text redacted and AX error degrades gracefully");
    const taKinds = textareaNode.locators.map((l) => l.kind);
    assert(taKinds.indexOf("role") < taKinds.indexOf("id") && taKinds.indexOf("label") < taKinds.indexOf("id"), "dynamic id demoted below role and label");
    assert(!taKinds.includes("autocomplete"), "autocomplete=off ignored");

    const scrubbedUrlAttrs = parseScrubbedAttributes([
        "href", "https://bank.example.com/reset?token=secret_tok#frag",
        "action", "javascript:alert(1)",
        "class", "css-1a2b3c hover:bg-blue-500 submit-btn",
    ]);
    assert(scrubbedUrlAttrs.length === 2, "javascript: action dropped");
    assert(scrubbedUrlAttrs[0].name === "href" && scrubbedUrlAttrs[0].value === "https://bank.example.com/reset", "href query and fragment stripped");

    label("shadow DOM hosts and clean button CSS fallback");
    const shadowHostNode = parseInspectedNodeFrames(
        {
            kind: "text",
            text: JSON.stringify({
                id: 2,
                result: {
                    node: {
                        backendNodeId: 77,
                        localName: "my-bank-input",
                        attributes: ["id", "routing-host", "class", "css-abcdef12 hover:ring-2 bank-field"],
                        shadowRoots: [{ shadowRootType: "open", localName: "#document-fragment" }],
                        children: [{ nodeType: 3, nodeValue: "Continue to transfer" }],
                    },
                },
            }),
            skippedFrames: 0,
        },
        undefined,
        77,
        "PAGE_2",
    );
    assert(shadowHostNode.shadowRootType === "open", "shadowRootType captured");
    assert(shadowHostNode.shadowHosts.length === 1 && shadowHostNode.shadowHosts[0] === "my-bank-input#routing-host", "shadow host descriptor captured");
    assert(shadowHostNode.text === "Continue to transfer", "non-editable text captured");
    const cssLoc = shadowHostNode.locators.find((l) => l.kind === "css");
    assert(cssLoc !== undefined && cssLoc.selector === "my-bank-input.bank-field", "noisy css classes skipped in fallback");

    label("Accessibility.getFullAXTree strictly strips .value and editable StaticText descendants");
    const fullAxReply: ExchangeReply = {
        kind: "text",
        text: JSON.stringify({
            id: 2,
            result: {
                nodes: [
                    { nodeId: "root", role: { value: "RootWebArea" }, name: { value: "Bank Login" }, childIds: ["h1", "input1", "btn1", "alert1", "ignored1"] },
                    { nodeId: "h1", backendDOMNodeId: 10, role: { value: "heading" }, name: { value: "Add External Bank" }, properties: [{ name: "level", value: { value: 2 } }] },
                    {
                        nodeId: "input1",
                        backendDOMNodeId: 42,
                        role: { value: "textbox" },
                        name: { value: "Routing Number" },
                        description: { value: "9-digit ABA" },
                        value: { value: "021000021" },
                        properties: [
                            { name: "editable", value: { value: "plaintext" } },
                            { name: "required", value: { value: true } },
                            { name: "valuetext", value: { value: "021000021" } },
                        ],
                        childIds: ["input1_gen"],
                    },
                    { nodeId: "input1_gen", role: { value: "generic" }, childIds: ["input1_text"] },
                    { nodeId: "input1_text", role: { value: "StaticText" }, name: { value: "021000021" }, childIds: ["input1_inline"] },
                    { nodeId: "input1_inline", role: { value: "InlineTextBox" }, name: { value: "021000021" } },
                    { nodeId: "btn1", backendDOMNodeId: 43, role: { value: "button" }, name: { value: "Verify Account" }, properties: [{ name: "disabled", value: { value: false } }] },
                    { nodeId: "alert1", backendDOMNodeId: 44, role: { value: "alert" }, name: { value: "Invalid routing number" } },
                    { nodeId: "ignored1", ignored: true, backendDOMNodeId: 45, role: { value: "button" }, name: { value: "Hidden" } },
                ],
            },
        }),
        skippedFrames: 0,
    };
    const axSummary = normalizeAccessibilityTreeReply(
        {
            kind: "text",
            text: fullAxReply.text,
            skippedFrames: 0,
            replies: [
                { kind: "text", text: '{"id":1,"result":{"sessionId":"S1"}}', skippedFrames: 0 },
                fullAxReply,
            ],
        },
        "PAGE_2",
        200,
    );
    const axSummaryJson = JSON.stringify(axSummary);
    assert(!axSummaryJson.includes("021000021"), "typed textbox value and StaticText descendants never leak in AX summary");
    assert(axSummary.totalNodes === 4 && !axSummary.truncated && axSummary.nodes.length === 4, "4 high-signal non-ignored nodes");
    assert(axSummary.nodes[0].role === "heading" && axSummary.nodes[0].level === 2, "heading level preserved");
    assert(axSummary.nodes[1].role === "textbox" && axSummary.nodes[1].name === "Routing Number" && axSummary.nodes[1].required === true && axSummary.nodes[1].backendNodeId === 42, "textbox label and metadata preserved");
    assert(axSummary.nodes[2].role === "button" && axSummary.nodes[2].name === "Verify Account", "button preserved");
    assert(axSummary.nodes[3].role === "alert" && axSummary.nodes[3].name === "Invalid routing number", "alert preserved");

    const truncatedAx = parseAccessibilityTreeFrame(fullAxReply, "PAGE_2", 2);
    assert(truncatedAx.totalNodes === 4 && truncatedAx.truncated === true && truncatedAx.nodes.length === 2, "maxNodes truncation works");
}
