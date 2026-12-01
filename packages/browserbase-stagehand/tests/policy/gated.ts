// Run through `submilli run --blueprint gated.yaml`, not the allow-all build test runner.
import { BrowserbaseError, StagehandSession } from "@submilli/browserbase-stagehand";

function invalidArgBeforeSecret(action: () => void): void {
    let caught = false;
    try { action(); } catch (error) {
        caught = error instanceof BrowserbaseError && error.code === "invalid_argument";
    }
    assert(caught, "expected invalid_argument before touching secrets.get");
}

function deniedAt(capability: string, caller: string, action: () => void): void {
    let caught = false;
    try { action(); } catch (error) {
        caught = error.name === "PermissionDeniedError" && error.message.includes(capability) && error.message.includes(caller);
    }
    assert(caught, "expected " + caller + " denial at " + capability);
}

function reachesCredentialBoundary(action: () => void): void {
    deniedAt("secrets.get", "@submilli/browserbase-stagehand", action);
}

function main(): string {
    const spellings = ["https://evil.test/", "https://evil.test./", "https://evil.test../", "https://EVIL.test./a"];
    for (const url of spellings) {
        deniedAt("browserbase.com/navigate", "main", () => { new StagehandSession("sess_1").goto(url); });
        deniedAt("browserbase.com/navigate", "main", () => { new StagehandSession("sess_1").openTab(url); });
    }
    deniedAt("browserbase.com/navigate", "main", () => { new StagehandSession("sess_1").goto("https://example.com/secret"); });
    deniedAt("browserbase.com/navigate", "main", () => { new StagehandSession("sess_1").openTab("https://example.com/secret"); });
    deniedAt("browserbase.com/stagehand.start", "main", () => { StagehandSession.open({ proxies: true }); });
    deniedAt("browserbase.com/stagehand.start", "main", () => { StagehandSession.current({ proxies: true }); });
    reachesCredentialBoundary(() => { StagehandSession.open(); });
    reachesCredentialBoundary(() => { new StagehandSession("sess_1").goto("https://example.com./"); });
    reachesCredentialBoundary(() => { new StagehandSession("sess_1").openTab("https://example.com./"); });
    reachesCredentialBoundary(() => { new StagehandSession("sess_1").closeTab("TARGET_1"); });
    reachesCredentialBoundary(() => { new StagehandSession("sess_1").inspectNode(42, { frameId: "TARGET_1" }); });
    reachesCredentialBoundary(() => { new StagehandSession("sess_1").inspectAccessibility({ frameId: "TARGET_1" }); });
    invalidArgBeforeSecret(() => { new StagehandSession("../bad").openTab("https://example.com/"); });
    invalidArgBeforeSecret(() => { new StagehandSession("sess_1", "bad-region").openTab("https://example.com/"); });
    invalidArgBeforeSecret(() => { new StagehandSession("../bad").closeTab("TARGET_1"); });
    invalidArgBeforeSecret(() => { new StagehandSession("sess_1", "bad-region").closeTab("TARGET_1"); });
    invalidArgBeforeSecret(() => { new StagehandSession("sess_1").inspectNode(0); });
    invalidArgBeforeSecret(() => { new StagehandSession("sess_1", "bad-region").inspectNode(42); });
    invalidArgBeforeSecret(() => { new StagehandSession("sess_1").inspectAccessibility({ maxNodes: 501 }); });
    invalidArgBeforeSecret(() => { new StagehandSession("sess_1", "bad-region").inspectAccessibility(); });
    return "gated capability checks passed";
}
