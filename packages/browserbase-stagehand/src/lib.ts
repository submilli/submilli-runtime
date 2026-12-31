// Hosted Stagehand browser. The API key is read from the BROWSERBASE_API_KEY
// secret. Generated code never sees it, and this package never accepts or sends
// a project id. Connection URLs and signing keys are not returned.

import type { DismissCondition } from "submilli:human";
import { get, post, Response } from "submilli:http";
import secrets from "submilli:secrets";
import { check } from "submilli:security";
import * as kv from "submilli:session";
import { get as getVariable } from "submilli:variables";
import { encodeComponent } from "submilli:url";
import { ExchangeOptions, ExchangeResult, exchange } from "submilli:ws";
import {
    ActOptions,
    ActResult,
    CDP_AP_SOUTHEAST,
    CDP_EU_CENTRAL,
    CDP_US_EAST,
    CDP_US_WEST,
    ExtractOptions,
    ExtractResult,
    GotoOptions,
    ObserveOptions,
    ObservedAction,
    OpenTabOptions,
    OpenedTab,
    PageClearedCondition,
    ReplayOptions,
    STAGEHAND_AP_SOUTHEAST,
    STAGEHAND_EU_CENTRAL,
    STAGEHAND_US_EAST,
    STAGEHAND_US_WEST,
    StagehandOptions,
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
    scopeSelector,
    stagehandStart,
} from "./stagehand";
import {
    BASE,
    BrowserbaseError,
    LiveView,
    NamedVariable,
    Viewport,
    browserbaseHttpError,
    copyVariables,
    frameIdValue,
    pageTarget,
    liveQuery,
    normalizeLiveViewJson,
    normalizeSessionJson,
    resourceId,
    retryTransient,
} from "./internal";

export {
    BrowserbaseError,
    Viewport,
    NamedVariable,
    LivePage,
    LiveView,
} from "./internal";

/** Cleanup arguments registered for a Stagehand browser this package created. */
export interface BrowserCleanup {
    /** Browser id. The finalizer key is this id. */
    id: string;
    /** Region that selects the Stagehand host. `end` on the wrong host does not release it. */
    region: string;
}

/** The Stagehand browser stored for the current runtime session. */
export interface CurrentStagehand {
    /** Stagehand session id. */
    sessionId: string;
    /** Region stored with the id so a later execution calls the same host. */
    region: string;
}
export {
    StagehandOptions,
    OpenTabOptions,
    OpenedTab,
    PageClearedCondition,
    GotoOptions,
    WaitUntil,
    ObservedAction,
    ActOptions,
    ReplayOptions,
    ActResult,
    ObserveOptions,
    ExtractOptions,
    ExtractResult,
} from "./stagehand";

/**
 * One Stagehand cloud browser. Call `goto`, `act`, `observe`, `extract`, and `end`
 * on the instance. `current` reuses the browser stored for this runtime session.
 */
export class StagehandSession {
    /** Browser id. Also the Browserbase session id for live view. */
    readonly sessionId: string;
    /** Region that selects the Stagehand host. Default `us-west-2`. */
    readonly region: string;

    /**
     * Attach to an existing browser id. This does not start a browser.
     * Pass the region used to start it. The default host cannot drive another region.
     * @param sessionId Browser id from `open` or `current`.
     * @param region Region from `open` or `current`. Omitted means `us-west-2`.
     */
    constructor(sessionId: string, region: string = "us-west-2") {
        this.sessionId = sessionId;
        this.region = region;
    }

    /**
     * Start a browser and register cleanup. Prefer `current` when the next execution
     * should reuse it. Registration needs a session store. A catchable refusal ends
     * the browser and rethrows, so the caller does not receive a handle.
     * @param options Optional model, region, timeout, proxy, Verified, captcha, and context controls.
     * @returns The new browser. Connection URLs are not included.
     * @capability browserbase.com/stagehand.start { model: string, proxies: boolean, verified: boolean, solveCaptchas: boolean, keepAlive: boolean, region: string, timeoutSeconds: number, contextId: string, persistContext: boolean }
     */
    static open(options: Readonly<StagehandOptions> = {}): StagehandSession {
        const { model, selfHeal, domSettleTimeoutMs, region, timeoutSeconds, keepAlive, proxies, verified, solveCaptchas, persistContext, viewport } = options;
        let ownedViewport: Viewport | undefined = undefined;
        if (viewport !== undefined) {
            const width = viewport.width;
            const height = viewport.height;
            ownedViewport = { width: width, height: height };
        }
        const request = stagehandStart({
            model: model,
            selfHeal: selfHeal,
            domSettleTimeoutMs: domSettleTimeoutMs,
            region: region,
            timeoutSeconds: timeoutSeconds,
            keepAlive: keepAlive,
            proxies: proxies,
            verified: verified,
            solveCaptchas: solveCaptchas,
            persistContext: persistContext,
            viewport: ownedViewport,
        }, getVariable("BROWSERBASE_CONTEXT_ID"));
        check("browserbase.com/stagehand.start", {
            model: request.model,
            proxies: request.proxies,
            verified: request.verified,
            solveCaptchas: request.solveCaptchas,
            keepAlive: request.keepAlive,
            region: request.region,
            timeoutSeconds: request.timeoutSeconds,
            contextId: request.contextId,
            persistContext: request.persistContext,
        });
        const body = buildStartBody(request);
        const regionName = request.region;
        const sessionId = resourceId(normalizeStartJson(requireOk(stagehandPostOnce(regionName, "sessions/start", body))), "sessionId");
        const cleanup: BrowserCleanup = { id: sessionId, region: regionName };
        try {
            kv.registerFinalizer(sessionId, cleanup);
        } catch (error: Error) {
            try { endStagehandRemote(sessionId, regionName); } catch (ignored: Error) { /* keep the registration error */ }
            throw error;
        }
        return new StagehandSession(sessionId, regionName);
    }

    /**
     * Return the browser stored for this runtime session, or start one and store it.
     * Persists and reuses the same live browser across multiple `run` calls in one
     * agent session so active tabs, login state, and modals stay intact. Needs
     * `stagehand.start`, including when a stored browser is reused. A new browser
     * is started only when nothing reusable is stored. Closing the runtime session ends it.
     * @param options Options used only when a new browser is started. The start grant still sees them.
     * @returns The current browser.
     * @capability browserbase.com/stagehand.start { model: string, proxies: boolean, verified: boolean, solveCaptchas: boolean, keepAlive: boolean, region: string, timeoutSeconds: number, contextId: string, persistContext: boolean }
     */
    static current(options: Readonly<StagehandOptions> = {}): StagehandSession {
        const { model, selfHeal, domSettleTimeoutMs, region, timeoutSeconds, keepAlive, proxies, verified, solveCaptchas, persistContext, viewport } = options;
        let ownedViewport: Viewport | undefined = undefined;
        if (viewport !== undefined) {
            const width = viewport.width;
            const height = viewport.height;
            ownedViewport = { width: width, height: height };
        }
        const request = stagehandStart({
            model: model,
            selfHeal: selfHeal,
            domSettleTimeoutMs: domSettleTimeoutMs,
            region: region,
            timeoutSeconds: timeoutSeconds,
            keepAlive: keepAlive,
            proxies: proxies,
            verified: verified,
            solveCaptchas: solveCaptchas,
            persistContext: persistContext,
            viewport: ownedViewport,
        }, getVariable("BROWSERBASE_CONTEXT_ID"));
        check("browserbase.com/stagehand.start", {
            model: request.model,
            proxies: request.proxies,
            verified: request.verified,
            solveCaptchas: request.solveCaptchas,
            keepAlive: request.keepAlive,
            region: request.region,
            timeoutSeconds: request.timeoutSeconds,
            contextId: request.contextId,
            persistContext: request.persistContext,
        });
        const stored = kv.get<CurrentStagehand>("stagehand");
        if (stored !== undefined) {
            const sessionId = stored.sessionId;
            const regionName = stored.region;
            if (storedIdIsReusable(sessionId) && stagehandRegion(regionName) !== undefined) {
                if (stagehandAlive(sessionId)) return new StagehandSession(sessionId, regionName);
                const created = StagehandSession.open({
                    model: request.model,
                    selfHeal: request.selfHeal,
                    domSettleTimeoutMs: request.domSettleTimeoutMs,
                    region: request.region,
                    timeoutSeconds: request.timeoutSeconds,
                    keepAlive: request.keepAlive,
                    proxies: request.proxies,
                    verified: request.verified,
                    solveCaptchas: request.solveCaptchas,
                    persistContext: request.persistContext,
                    viewport: ownedViewport,
                });
                kv.unregisterFinalizer(sessionId);
                kv.set("stagehand", { sessionId: created.sessionId, region: created.region });
                return created;
            }
            kv.remove("stagehand");
        }
        const created = StagehandSession.open({
            model: request.model,
            selfHeal: request.selfHeal,
            domSettleTimeoutMs: request.domSettleTimeoutMs,
            region: request.region,
            timeoutSeconds: request.timeoutSeconds,
            keepAlive: request.keepAlive,
            proxies: request.proxies,
            verified: request.verified,
            solveCaptchas: request.solveCaptchas,
            persistContext: request.persistContext,
            viewport: ownedViewport,
        });
        kv.set("stagehand", { sessionId: created.sessionId, region: created.region });
        return created;
    }

    /**
     * Open a URL. The check covers the submitted host, path, and protocol, not redirects.
     * @param url Absolute HTTP or HTTPS URL, without credentials.
     * @param options Optional wait condition, timeout, and `frameId`. Omit it to wait for `domcontentloaded`.
     * @capability browserbase.com/navigate { host: string, path: string, protocol: string }
     */
    goto(url: string, options: Readonly<GotoOptions> = {}): void {
        const target = pageTarget(url);
        check("browserbase.com/navigate", {
            host: target.host,
            path: target.path,
            protocol: target.protocol,
        });
        const sessionId = resourceId(this.sessionId, "sessionId");
        const regionName = this.region;
        const { waitUntil, timeoutMs, frameId } = options;
        const settle = waitUntil ?? "domcontentloaded";
        const body = buildGotoBody(url, settle, timeoutMs, frameId);
        normalizeNavigateJson(requireOk(stagehandPostIdempotent(regionName, "sessions/" + encodeComponent(sessionId) + "/navigate", body)));
    }

    /**
     * Open a new browser tab at `url` and return its `frameId` handle.
     * The navigation check covers only the submitted URL, not redirects.
     * Returns as soon as the target is created without waiting for page load;
     * call `goto(url, { frameId })` afterward when load completion is needed.
     * Opening a foreground tab (`background` false/omitted) changes active-tab
     * focus, so pass `{ frameId }` explicitly on subsequent calls once multiple
     * tabs are open.
     * @param url Absolute HTTP or HTTPS URL, without credentials.
     * @param options Optional `background` flag and RPC timeout (1–60000 ms, default 15000).
     * @returns Handle carrying the new tab's `frameId` (matches `liveView().pages[i].id`).
     * @capability browserbase.com/navigate { host: string, path: string, protocol: string }
     */
    openTab(url: string, options: Readonly<OpenTabOptions> = {}): OpenedTab {
        const target = pageTarget(url);
        check("browserbase.com/navigate", {
            host: target.host,
            path: target.path,
            protocol: target.protocol,
        });
        const sessionId = resourceId(this.sessionId, "sessionId");
        const regionName = requireStagehandRegion(this.region);
        const { background, timeoutMs } = options;
        const rpcTimeout = checkedWsTimeout(timeoutMs ?? 15000);
        const payload = buildCreateTargetRequest(url, background ?? false);
        const key = apiKey();
        const reply = stagehandCdpExchange(regionName, key, sessionId, payload, rpcTimeout);
        const targetId = normalizeCreateTargetJson(reply);
        assertNoCredentialEcho(targetId, key);
        return { frameId: targetId };
    }

    /**
     * Close an open browser tab by its `frameId` (from `openTab` or `liveView().pages[i].id`).
     * @param frameId Tab/frame id to close.
     * @param timeoutMs Optional RPC timeout in milliseconds, 1–60000. Default 15000.
     * @returns Whether Browserbase reported the tab closed.
     * @capability browserbase.com/stagehand {}
     */
    closeTab(frameId: string, timeoutMs?: number): boolean {
        check("browserbase.com/stagehand", {});
        const sessionId = resourceId(this.sessionId, "sessionId");
        const regionName = requireStagehandRegion(this.region);
        const id = frameIdValue(frameId);
        const rpcTimeout = checkedWsTimeout(timeoutMs ?? 15000);
        const payload = buildCloseTargetRequest(id);
        const key = apiKey();
        const reply = stagehandCdpExchange(regionName, key, sessionId, payload, rpcTimeout);
        return normalizeCloseTargetJson(reply);
    }

    /**
     * Use the model to perform one browser action described in natural language,
     * such as "click the Sign in button". The instruction is not code or a CSS selector.
     * A false `success` flag is returned, not thrown. Use `replay` for an observed selector.
     * @param instruction Natural-language description of one action, 1–2000 characters. Split multi-step tasks into separate calls.
     * @param options Optional placeholders, timeout, and `frameId`.
     * @returns What Stagehand did.
     * @capability browserbase.com/stagehand {}
     */
    act(instruction: string, options: Readonly<ActOptions> = {}): ActResult {
        check("browserbase.com/stagehand", {});
        const sessionId = resourceId(this.sessionId, "sessionId");
        const regionName = this.region;
        const { variables, timeoutMs, frameId } = options;
        let ownedVariables: NamedVariable[] | undefined = undefined;
        if (variables !== undefined) {
            const copied: NamedVariable[] = [];
            for (const variable of variables) {
                const name = variable.name;
                const value = variable.value;
                const description = variable.description;
                const entry: NamedVariable = { name: name, value: value };
                if (description !== undefined) entry.description = description;
                copied.push(entry);
            }
            ownedVariables = copyVariables(copied);
        }
        const body = buildActBody(instruction, ownedVariables, timeoutMs, frameId);
        return normalizeActJson(requireOk(stagehandPostOnce(regionName, "sessions/" + encodeComponent(sessionId) + "/act", body)));
    }

    /**
     * Replay one action returned by `observe`. This does not call the model.
     * @param action Action previously returned by `observe`.
     * @param options Optional `{ timeoutMs, frameId }` bag (or legacy numeric `timeoutMs`, 1–120000).
     * @param frameId Optional target tab or frame id when `options` is numeric or omitted.
     * @returns What Stagehand did.
     * @capability browserbase.com/stagehand {}
     */
    replay(action: Readonly<ObservedAction>, options?: Readonly<ReplayOptions> | number, frameId?: string): ActResult {
        check("browserbase.com/stagehand", {});
        const sessionId = resourceId(this.sessionId, "sessionId");
        const regionName = this.region;
        const resolved = resolveReplayArgs(options, frameId);
        const selector = action.selector;
        const description = action.description;
        const method = action.method;
        const backendNodeId = action.backendNodeId;
        const args = action.arguments;
        const copiedArgs: string[] = [];
        for (const argument of args) copiedArgs.push(argument);
        const owned = copyAction({ selector: selector, description: description, method: method, arguments: copiedArgs, backendNodeId: backendNodeId });
        const body = buildReplayBody(owned, resolved.timeoutMs, resolved.frameId);
        return normalizeActJson(requireOk(stagehandPostOnce(regionName, "sessions/" + encodeComponent(sessionId) + "/act", body)));
    }

    /**
     * Use the model to find possible actions on the current page without performing them.
     * @param instruction Natural-language description of what to look for, such as "find the checkout button". Omit it to observe the page generally.
     * @param options Optional scope selectors, timeout, and `frameId`.
     * @returns Planned actions. Empty when nothing matched.
     * @capability browserbase.com/stagehand {}
     */
    observe(instruction?: string, options: Readonly<ObserveOptions> = {}): ObservedAction[] {
        check("browserbase.com/stagehand", {});
        const sessionId = resourceId(this.sessionId, "sessionId");
        const regionName = this.region;
        const { selector, ignoreSelectors, timeoutMs, frameId } = options;
        const scope = scopeSelector(selector);
        let ignored: string[] | undefined = undefined;
        if (ignoreSelectors !== undefined) {
            ignored = [];
            for (const item of ignoreSelectors) ignored.push(item);
        }
        const body = buildObserveBody(instruction, scope, ignored, timeoutMs, frameId);
        return normalizeObserveJson(requireOk(stagehandPostIdempotent(regionName, "sessions/" + encodeComponent(sessionId) + "/observe", body)));
    }

    /**
     * Use the model to read structured data from the current page. Does not click or navigate.
     * @param instruction Natural-language description of the data to read, such as "extract each product's name and price". Omit it to extract against `schema` alone.
     * @param schema JSON Schema text. Pass `JSON.stringify(schema)` so this method does not re-read a caller object. Omit it for an untyped result.
     * @param options Optional scope selectors, screenshot, timeout, and `frameId`.
     * @returns Extracted data and the provider action id.
     * @capability browserbase.com/stagehand {}
     */
    extract(instruction?: string, schema?: string, options: Readonly<ExtractOptions> = {}): ExtractResult {
        check("browserbase.com/stagehand", {});
        const sessionId = resourceId(this.sessionId, "sessionId");
        const regionName = this.region;
        const { selector, ignoreSelectors, screenshot, timeoutMs, frameId } = options;
        const scope = scopeSelector(selector);
        let ignored: string[] | undefined = undefined;
        if (ignoreSelectors !== undefined) {
            ignored = [];
            for (const item of ignoreSelectors) ignored.push(item);
        }
        const body = buildExtractBody(instruction, schema, scope, ignored, screenshot ?? false, timeoutMs, frameId);
        return normalizeExtractJson(requireOk(stagehandPostIdempotent(regionName, "sessions/" + encodeComponent(sessionId) + "/extract", body)));
    }

    /**
     * End this browser permanently and clear the stored session. A missing browser
     * is not an error. Do not call `end()` in a `finally` block at the end of
     * intermediate exploratory `run` calls (mid-login, mid-2FA, or mid-checkout),
     * because it destroys active tabs and modals and forces a cold restart on the
     * next `run` call. Call `end()` once when the whole task finishes or stops, or
     * in one outer `finally` when the entire end-to-end flow runs in a single program.
     * @capability browserbase.com/stagehand {}
     */
    end(): void {
        check("browserbase.com/stagehand", {});
        const sessionId = resourceId(this.sessionId, "sessionId");
        const regionName = this.region;
        endStagehandRemote(sessionId, regionName);
        kv.unregisterFinalizer(sessionId);
        forgetCurrent(sessionId);
    }

    /**
     * Live view links for this browser. Open `debuggerFullscreenUrl` to watch it.
     * @param expiresIn Optional URL lifetime in seconds, 60–21600.
     * @returns Debugger links and open pages. The CDP websocket URL is not returned.
     * @capability browserbase.com/liveView {}
     */
    liveView(expiresIn?: number): LiveView {
        check("browserbase.com/liveView", {});
        const sessionId = resourceId(this.sessionId, "sessionId");
        const query = expiresIn === undefined ? "" : liveQuery(expiresIn);
        return normalizeLiveViewJson(requireOk(browserbaseSessionGetIdempotent(encodeComponent(sessionId) + "/debug" + query)));
    }

    /**
     * Build a validated `dismissWhen` condition for `submilli:human`'s `ask()` that auto-dismisses
     * the question when the declared browser page blocker clears on its own, provided no human has
     * taken interactive control.
     * @param spec Sanitized URL, host, title, or browser-ended predicates.
     * @returns Condition ready to pass as `ask(question, { dismissWhen })`.
     */
    pageClearedCondition(spec: Readonly<PageClearedCondition>): DismissCondition {
        return buildPageClearedCondition(spec);
    }
}

/**
 * Release a browser this package created. Called by the runtime when the session closes.
 * Remote close is idempotent. This does not register or unregister finalizers.
 * @param key Local finalizer key, the browser id.
 * @param value Cleanup arguments stored at registration.
 */
export function finalizer(key: string, value: Readonly<BrowserCleanup>): void {
    const id = value.id;
    const regionName = value.region;
    if (id !== key) throw new BrowserbaseError("invalid_argument", "cleanup key does not match the browser id");
    endStagehandRemote(id, regionName);
}

function stagehandAlive(sessionId: string): boolean {
    const id = resourceId(sessionId, "sessionId");
    const response = browserbaseSessionGetIdempotent(encodeComponent(id));
    if (response.status === 404) return false;
    if (!response.ok) throw browserbaseHttpError(response.status, response.headers.get("retry-after") ?? null);
    const found = normalizeSessionJson(response.body);
    if (found.id !== id) throw new BrowserbaseError("invalid_response", "Browserbase returned a different session");
    return found.status === "RUNNING" || found.status === "PENDING";
}

function storedIdIsReusable(sessionId: string): boolean {
    try {
        resourceId(sessionId, "sessionId");
        return true;
    } catch (cause) {
        if (cause instanceof BrowserbaseError) return false;
        throw cause;
    }
}

function stagehandRegion(region: string): string | undefined {
    if (region === "us-west-2" || region === "us-east-1" || region === "eu-central-1" || region === "ap-southeast-1") return region;
    return undefined;
}

function requireStagehandRegion(region: string): string {
    const valid = stagehandRegion(region);
    if (valid === undefined) {
        throw new BrowserbaseError("invalid_argument", "region must be us-west-2, us-east-1, eu-central-1, or ap-southeast-1");
    }
    return valid;
}

function stagehandPostOnce(region: string, suffix: string, body: string | null): Response {
    const validRegion = requireStagehandRegion(region);
    const key = apiKey();
    return sendStagehandPost(validRegion, suffix, body, key);
}

function stagehandPostIdempotent(region: string, suffix: string, body: string | null): Response {
    const validRegion = requireStagehandRegion(region);
    const key = apiKey();
    return retryTransient(
        () => sendStagehandPost(validRegion, suffix, body, key),
        (response: Response) => response.status,
        (response: Response) => response.headers.get("retry-after") ?? null,
    );
}

function sendStagehandPost(validRegion: string, suffix: string, body: string | null, key: string): Response {
    const headers = authHeadersForKey(key);
    // Hosted Stagehand REST defaults to v2.5.9 without `x-sdk-version`, which ignores
    // `frameId` on `/navigate` and rejects v3 `/act` payloads.
    headers.set("x-sdk-version", "3.0.0");
    if (validRegion === "us-west-2") return post(STAGEHAND_US_WEST + suffix, body, headers);
    if (validRegion === "us-east-1") return post(STAGEHAND_US_EAST + suffix, body, headers);
    if (validRegion === "eu-central-1") return post(STAGEHAND_EU_CENTRAL + suffix, body, headers);
    return post(STAGEHAND_AP_SOUTHEAST + suffix, body, headers);
}

function browserbaseSessionGetIdempotent(suffix: string): Response {
    const key = apiKey();
    return retryTransient(
        () => get(BASE + "/v1/sessions/" + suffix, authHeadersForKey(key)),
        (response: Response) => response.status,
        (response: Response) => response.headers.get("retry-after") ?? null,
    );
}

function stagehandCdpExchange(region: string, key: string, sessionId: string, payload: string, timeoutMs: number): ExchangeResult {
    const validRegion = requireStagehandRegion(region);
    const query = "?apiKey=" + encodeComponent(key) + "&sessionId=" + encodeComponent(sessionId);
    const options: ExchangeOptions = { matchJson: { id: 1 }, timeoutMs: timeoutMs };
    try {
        if (validRegion === "us-west-2") return exchange(CDP_US_WEST + query, payload, options);
        if (validRegion === "us-east-1") return exchange(CDP_US_EAST + query, payload, options);
        if (validRegion === "eu-central-1") return exchange(CDP_EU_CENTRAL + query, payload, options);
        return exchange(CDP_AP_SOUTHEAST + query, payload, options);
    } catch (cause) {
        throw mapWsHandshakeError(cause);
    }
}

function endStagehandRemote(sessionId: string, region: string): void {
    const id = resourceId(sessionId, "sessionId");
    const response = stagehandPostIdempotent(region, "sessions/" + encodeComponent(id) + "/end", null);
    // 404 means the browser is already gone. 409 is a conflict, not a finished close;
    // treating it as done would drop the finalizer while the browser can still be running.
    if (response.status === 404) return;
    if (!response.ok) throw browserbaseHttpError(response.status, response.headers.get("retry-after") ?? null);
    normalizeEndJson(response.body);
}

function forgetCurrent(sessionId: string): void {
    const stored = kv.get<CurrentStagehand>("stagehand");
    const storedId = stored === undefined ? undefined : stored.sessionId;
    if (storedId === sessionId) kv.remove("stagehand");
}

function snapshotSchema(schema: unknown): unknown {
    if (schema === undefined) return undefined;
    return JSON.parse(schemaFragment(schema));
}

function schemaFragment(schema: unknown): string {
    const encoded = JSON.stringify(schema);
    if (encoded === undefined || !encoded.startsWith("{")) {
        throw new BrowserbaseError("invalid_argument", "schema must be a JSON object");
    }
    return encoded;
}

function apiKey(): string {
    const key = secrets.get("BROWSERBASE_API_KEY");
    if (key === undefined || key.trim().length === 0) {
        throw new BrowserbaseError("missing_credentials", "Bind BROWSERBASE_API_KEY in the blueprint before using Browserbase");
    }
    return key;
}

function authHeadersForKey(key: string): Map<string, string> {
    const headers = new Map<string, string>();
    headers.set("X-BB-API-Key", key);
    headers.set("Accept", "application/json");
    headers.set("Content-Type", "application/json");
    return headers;
}

function requireOk(response: Response): string {
    if (!response.ok) throw browserbaseHttpError(response.status, response.headers.get("retry-after") ?? null);
    return response.body;
}
