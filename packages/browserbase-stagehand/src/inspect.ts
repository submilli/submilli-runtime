// Pure CDP DOM & Accessibility locator harvesting helpers.
// Builds read-only CDP requests (`Target.getTargets`, `Target.attachToTarget`,
// `DOM.describeNode`, `Accessibility.getPartialAXTree`, `Accessibility.getFullAXTree`),
// strictly strips `<input>` / AX `.value` fields and sensitive attributes so credentials
// and PII never leak, and synthesizes ranked portable locators.

import { ExchangeReply, ExchangeResult } from "submilli:ws";
import { BrowserbaseError, frameIdValue } from "./internal";

/** Options for `inspectNode` (single-element DOM + ARIA locator inspection). */
export interface InspectNodeOptions {
    /** Target tab or frame id (from `openTab` or `liveView().pages[i].id`). Omit to inspect the active page tab. */
    frameId?: string;
    /** WebSocket RPC timeout in milliseconds, 1–60000. Default 15000. */
    timeoutMs?: number;
}

/** Options for `inspectAccessibility` (bounded page accessibility tree summary). */
export interface InspectAccessibilityOptions {
    /** Target tab or frame id (from `openTab` or `liveView().pages[i].id`). Omit to inspect the active page tab. */
    frameId?: string;
    /** WebSocket RPC timeout in milliseconds, 1–60000. Default 15000. */
    timeoutMs?: number;
    /** Maximum high-signal nodes returned, 1–500. Default 200. */
    maxNodes?: number;
}

/** Strategy kind for a synthesized portable locator. */
export type PortableLocatorKind =
    | "testid"
    | "name"
    | "autocomplete"
    | "id"
    | "role"
    | "label"
    | "css";

/** One deterministic, credential-safe portable locator candidate. */
export interface PortableLocator {
    /** Locator strategy (`testid`, `name`, `autocomplete`, `id`, `role`, `label`, `css`). */
    kind: PortableLocatorKind;
    /** Portable CSS selector or ARIA/label target expression (never references `.value`). */
    selector: string;
    /** Attribute or ARIA role name when applicable (e.g. `data-testid`, `name`, `textbox`), or null. */
    attr: string | null;
    /** Target attribute value or accessible name matched by this locator. */
    match: string;
    /** Deterministic stability rank (`1` = highest priority). */
    rank: number;
}

/** One scrubbed HTML/ARIA attribute entry (`value` and sensitive attributes are always stripped). */
export interface NodeAttribute {
    /** Lowercased attribute name. */
    name: string;
    /** Scrubbed attribute value. */
    value: string;
}

/** Safe ARIA/HTML interaction states for an inspected element. */
export interface NodeStates {
    /** Whether the element is disabled. */
    disabled: boolean;
    /** Whether the element is required. */
    required: boolean;
    /** Whether the element is read-only. */
    readonly: boolean;
    /** Checked state (`true`/`false`), or null when not checkable. */
    checked: boolean | null;
    /** Expanded state (`true`/`false`), or null when not expandable. */
    expanded: boolean | null;
    /** Selected state (`true`/`false`), or null when not selectable. */
    selected: boolean | null;
    /** Whether the element is marked invalid (`aria-invalid`). */
    invalid: boolean;
}

/** Read-only DOM + ARIA locator bundle for one backend node. Input `.value` is never returned. */
export interface InspectedNode {
    /** Inspected CDP backend node id. */
    backendNodeId: number;
    /** Target tab/frame id that was inspected. */
    frameId: string;
    /** Lowercased HTML tag name (e.g. `input`, `button`, `a`). */
    tag: string;
    /** Computed or explicit ARIA role, or null when generic/absent. */
    role: string | null;
    /** Computed accessible name (e.g. button text or form field label), or null. */
    accessibleName: string | null;
    /** Associated `<label>`, `aria-label`, or placeholder text for form controls, or null. */
    label: string | null;
    /** Safe visible text for non-editable elements (always null on `<input>`, `<textarea>`, `<select>`, and `contenteditable`). */
    text: string | null;
    /** Scrubbed structural/ARIA attributes (`value` and sensitive attributes stripped). */
    attributes: NodeAttribute[];
    /** Shadow root type (`open`, `closed`, `user-agent`) when the node is or hosts a shadow root, or null. */
    shadowRootType: string | null;
    /** Shadow-host descriptors when shadow DOM hosts are detected (empty for light DOM). */
    shadowHosts: string[];
    /** Safe ARIA/HTML interaction states. */
    states: NodeStates;
    /** Ranked deterministic portable locators (`rank: 1` is highest priority). */
    locators: PortableLocator[];
}

/** One scrubbed high-signal node from the page accessibility tree. Input values are never included. */
export interface AccessibilityNodeSummary {
    /** CDP backend DOM node id when available (pass to `inspectNode`), or null. */
    backendNodeId: number | null;
    /** ARIA role (e.g. `button`, `textbox`, `link`, `heading`, `alert`, `dialog`). */
    role: string;
    /** Accessible name (label/text), capped at 200 characters, or null. */
    name: string | null;
    /** Accessible description, capped at 200 characters, or null. */
    description: string | null;
    /** Heading level (1–6) when `role === "heading"`, or null. */
    level: number | null;
    /** Whether the node is marked disabled. */
    disabled: boolean;
    /** Whether the node is marked required. */
    required: boolean;
    /** Whether the node is marked expanded (`true`/`false`), or null. */
    expanded: boolean | null;
    /** Whether the node is checked (`true`/`false`), or null. */
    checked: boolean | null;
}

/** Bounded, value-scrubbed accessibility tree summary for one browser tab/frame. */
export interface AccessibilitySummary {
    /** Target tab/frame id that was inspected. */
    frameId: string;
    /** Total high-signal nodes found before applying `maxNodes`. */
    totalNodes: number;
    /** Whether `nodes` was truncated by `maxNodes`. */
    truncated: boolean;
    /** Interactive controls, headings, landmarks, alerts, and dialogs (all `.value` fields stripped). */
    nodes: AccessibilityNodeSummary[];
}

const TEST_ID_ATTRS = [
    "data-testid",
    "data-test-id",
    "data-test",
    "data-cy",
    "data-qa",
    "data-automation-id",
    "data-automation",
    "data-e2e",
];

const SENSITIVE_ATTR_SUBSTRINGS = [
    "value",
    "secret",
    "token",
    "password",
    "passwd",
    "credential",
    "auth",
    "cookie",
    "csrf",
    "nonce",
    "ssn",
    "cvv",
    "cvc",
    "apikey",
    "api-key",
    "api_key",
    "jwt",
    "bearer",
    "signature",
    "private",
    "session",
];

const ALLOWED_EXACT_ATTRS = [
    "id",
    "name",
    "type",
    "role",
    "autocomplete",
    "placeholder",
    "title",
    "alt",
    "for",
    "method",
    "action",
    "href",
    "target",
    "rel",
    "disabled",
    "readonly",
    "required",
    "checked",
    "selected",
    "multiple",
    "hidden",
    "tabindex",
    "inputmode",
    "pattern",
    "min",
    "max",
    "minlength",
    "maxlength",
    "step",
    "accept",
    "class",
    "lang",
    "dir",
    "slot",
    "part",
    "form",
    "list",
    "contenteditable",
    "data-testid",
    "data-test-id",
    "data-test",
    "data-cy",
    "data-qa",
    "data-automation-id",
    "data-automation",
    "data-e2e",
    "data-component",
    "data-slot",
    "data-state",
    "data-field",
    "data-name",
    "data-action",
    "data-role",
    "data-id",
    "data-element",
];

const ALLOWED_ARIA_ATTRS = [
    "aria-label",
    "aria-labelledby",
    "aria-describedby",
    "aria-controls",
    "aria-expanded",
    "aria-selected",
    "aria-checked",
    "aria-pressed",
    "aria-disabled",
    "aria-required",
    "aria-invalid",
    "aria-haspopup",
    "aria-current",
    "aria-modal",
    "aria-live",
    "aria-hidden",
    "aria-autocomplete",
    "aria-multiselectable",
    "aria-orientation",
    "aria-level",
    "aria-placeholder",
    "aria-roledescription",
    "aria-keyshortcuts",
];

const TEXT_REDACTED_TAGS = ["input", "textarea", "select", "option", "script", "style", "noscript"];

const FORM_CONTROL_TAGS = ["input", "textarea", "select"];

const FORM_CONTROL_ROLES = [
    "textbox",
    "searchbox",
    "combobox",
    "checkbox",
    "radio",
    "switch",
    "spinbutton",
    "listbox",
    "slider",
];

const EDITABLE_AX_ROLES = ["textbox", "searchbox", "combobox", "spinbutton", "slider"];

const HIGH_SIGNAL_AX_ROLES = [
    "button",
    "link",
    "textbox",
    "searchbox",
    "combobox",
    "checkbox",
    "radio",
    "switch",
    "tab",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "option",
    "listbox",
    "spinbutton",
    "slider",
    "treeitem",
    "heading",
    "alert",
    "alertdialog",
    "dialog",
    "status",
    "navigation",
    "main",
    "form",
    "region",
    "banner",
    "complementary",
    "contentinfo",
];

const MEANINGFUL_LOCATOR_ROLES = [
    "button",
    "link",
    "textbox",
    "searchbox",
    "combobox",
    "checkbox",
    "radio",
    "switch",
    "tab",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "option",
    "listbox",
    "spinbutton",
    "slider",
    "heading",
    "dialog",
    "alertdialog",
    "alert",
];

const IGNORED_AUTOCOMPLETE_VALUES = ["off", "on", "false", "true", "nope", "none"];

const MAX_TEXT_LENGTH = 200;
const MAX_ATTR_VALUE_LENGTH = 300;
const MAX_AX_NODES_LIMIT = 500;

/**
 * Validate a CDP backend node id (positive 32-bit integer).
 * @param backendNodeId Backend node id from `ObservedAction.backendNodeId` or `inspectAccessibility`.
 * @returns The validated integer id.
 */
export function checkedBackendNodeId(backendNodeId: number): number {
    if (!Number.isFinite(backendNodeId) || backendNodeId !== Math.floor(backendNodeId) || backendNodeId < 1 || backendNodeId > 2147483647) {
        throw invalidArgument("backendNodeId must be an integer between 1 and 2147483647");
    }
    return backendNodeId;
}

/**
 * Validate `inspectAccessibility` maxNodes option (1–500).
 * @param maxNodes Maximum high-signal nodes to return.
 * @returns The validated integer count.
 */
export function checkedMaxAxNodes(maxNodes: number): number {
    if (!Number.isFinite(maxNodes) || maxNodes !== Math.floor(maxNodes) || maxNodes < 1 || maxNodes > MAX_AX_NODES_LIMIT) {
        throw invalidArgument("maxNodes must be an integer between 1 and 500");
    }
    return maxNodes;
}

/**
 * Build a CDP `Target.getTargets` request with JSON-RPC id 1.
 * @returns JSON-RPC request frame.
 */
export function buildGetTargetsRequest(): string {
    return '{"id":1,"method":"Target.getTargets","params":{}}';
}

/**
 * Build a CDP `Target.attachToTarget` (flatten mode) request with JSON-RPC id 1.
 * @param frameId Target tab or frame id.
 * @returns JSON-RPC request frame.
 */
export function buildAttachToTargetRequest(frameId: string): string {
    const id = frameIdValue(frameId);
    return '{"id":1,"method":"Target.attachToTarget","params":{"targetId":' + JSON.stringify(id) + ',"flatten":true}}';
}

/**
 * Build a CDP `DOM.describeNode` (depth 1, pierce true) request with JSON-RPC id 2.
 * @param backendNodeId Positive integer CDP backend node id.
 * @returns JSON-RPC request frame.
 */
export function buildDescribeNodeRequest(backendNodeId: number): string {
    const id = checkedBackendNodeId(backendNodeId);
    return '{"id":2,"method":"DOM.describeNode","params":{"backendNodeId":' + id.toString() + ',"depth":1,"pierce":true}}';
}

/**
 * Build a CDP `Accessibility.getPartialAXTree` request with JSON-RPC id 3.
 * @param backendNodeId Positive integer CDP backend node id.
 * @returns JSON-RPC request frame.
 */
export function buildGetPartialAXTreeRequest(backendNodeId: number): string {
    const id = checkedBackendNodeId(backendNodeId);
    return '{"id":3,"method":"Accessibility.getPartialAXTree","params":{"backendNodeId":' + id.toString() + ',"fetchRelatives":true}}';
}

/**
 * Build a CDP `Accessibility.getFullAXTree` request with JSON-RPC id 2.
 * @returns JSON-RPC request frame.
 */
export function buildGetFullAXTreeRequest(): string {
    return '{"id":2,"method":"Accessibility.getFullAXTree","params":{}}';
}

/**
 * Parse a CDP `Target.getTargets` reply and pick the active page target id.
 * Prefers the first `type === "page"` target whose URL is not `about:blank` or `devtools://`,
 * falling back to the first `type === "page"` target.
 * @param reply Single-shot `ws.exchange` reply.
 * @returns Validated page `targetId`.
 */
export function normalizeGetTargetsJson(reply: ExchangeResult): string {
    const result = cdpStepResult(reply.kind, reply.text, 1, "Target.getTargets");
    const infos = result.targetInfos;
    if (!Array.isArray(infos)) throw invalidResponse();
    let fallbackId: string | null = null;
    for (const item of infos) {
        if (item === null || typeof item !== "object" || Array.isArray(item)) continue;
        const info = item as Record<string, unknown>;
        if (info.type !== "page") continue;
        const targetId = info.targetId;
        if (typeof targetId !== "string") continue;
        let validated: string;
        try {
            validated = frameIdValue(targetId, "targetId");
        } catch (cause) {
            if (cause instanceof BrowserbaseError) continue;
            throw cause;
        }
        if (fallbackId === null) fallbackId = validated;
        const url = typeof info.url === "string" ? info.url : "";
        if (url.length > 0 && url !== "about:blank" && !url.startsWith("devtools://")) {
            return validated;
        }
    }
    if (fallbackId === null) {
        throw new BrowserbaseError("not_found", "No open page target found in Browserbase session");
    }
    return fallbackId;
}

/**
 * Parse a multi-step `inspectNode` exchange result (`Target.attachToTarget` -> `DOM.describeNode`
 * -> optional `Accessibility.getPartialAXTree`), strictly stripping `.value` and sensitive
 * attributes and synthesizing ranked portable locators.
 * @param reply Multi-step `ws.exchange` result with `replies`.
 * @param backendNodeId Requested backend node id.
 * @param frameId Target tab/frame id that was inspected.
 * @returns Scrubbed `InspectedNode` with ranked `PortableLocator[]`.
 */
export function normalizeInspectNodeReplies(reply: ExchangeResult, backendNodeId: number, frameId: string): InspectedNode {
    const expectedBackendId = checkedBackendNodeId(backendNodeId);
    const validFrameId = frameIdValue(frameId);
    const replies = reply.replies;
    if (replies === undefined || replies.length < 2) throw invalidResponse();
    const domReply = replies[1];
    const axReply: ExchangeReply | undefined = replies.length >= 3 ? replies[2] : undefined;
    return parseInspectedNodeFrames(domReply, axReply, expectedBackendId, validFrameId);
}

/**
 * Pure parser for `DOM.describeNode` + optional `Accessibility.getPartialAXTree` CDP frames.
 * Exposed for unit testing and reuse without live WebSockets.
 * @param domReply Step-2 `DOM.describeNode` reply frame.
 * @param axReply Optional step-3 `Accessibility.getPartialAXTree` reply frame.
 * @param backendNodeId Requested backend node id.
 * @param frameId Target tab or frame id.
 * @returns Scrubbed `InspectedNode` with ranked `PortableLocator[]`.
 */
export function parseInspectedNodeFrames(
    domReply: ExchangeReply,
    axReply: ExchangeReply | undefined,
    backendNodeId: number,
    frameId: string,
): InspectedNode {
    const expectedBackendId = checkedBackendNodeId(backendNodeId);
    const validFrameId = frameIdValue(frameId);
    const domResult = cdpStepResult(domReply.kind, domReply.text, 2, "DOM.describeNode");
    const rawNode = domResult.node;
    if (rawNode === null || rawNode === undefined || typeof rawNode !== "object" || Array.isArray(rawNode)) {
        throw invalidResponse();
    }
    const node = rawNode as Record<string, unknown>;
    const tag = normalizeTagName(node);
    const attrs = parseScrubbedAttributes(node.attributes);
    const attrMap = toAttributeLookup(attrs);

    const contentEditable = attrMap.get("contenteditable");
    const isEditable = TEXT_REDACTED_TAGS.includes(tag) || (contentEditable !== undefined && contentEditable.toLowerCase() !== "false");
    const safeText = isEditable ? null : extractSafeNodeText(node);

    const shadowInfo = extractShadowInfo(node, tag, attrMap);
    const resolvedFrameId = extractNodeFrameId(node, validFrameId);

    const axInfo = parsePartialAxInfo(axReply, expectedBackendId);
    const role = resolveRole(tag, attrMap, axInfo.role);
    const accessibleName = resolveAccessibleName(tag, role, attrMap, safeText, axInfo.name);
    const label = resolveLabel(tag, role, attrMap, axInfo.label, axInfo.name);
    const states = resolveStates(attrMap, axInfo);
    const locators = synthesizePortableLocators(tag, role, accessibleName, label, attrs, attrMap);

    const resolvedBackendId = typeof node.backendNodeId === "number" && Number.isFinite(node.backendNodeId) && node.backendNodeId >= 1
        ? Math.floor(node.backendNodeId)
        : expectedBackendId;

    return {
        backendNodeId: resolvedBackendId,
        frameId: resolvedFrameId,
        tag: tag,
        role: role,
        accessibleName: accessibleName,
        label: label,
        text: safeText,
        attributes: attrs,
        shadowRootType: shadowInfo.shadowRootType,
        shadowHosts: mergeUniqueStrings(shadowInfo.shadowHosts, axInfo.shadowHosts),
        states: states,
        locators: locators,
    };
}

/**
 * Parse a flat CDP DOM attributes array (`[k1, v1, k2, v2, ...]`), strictly dropping
 * `value`, `defaultvalue`, `aria-valuetext`, `aria-valuenow`, any attribute matching
 * sensitive patterns, and sanitizing URL-bearing attributes (`href`, `action`).
 * @param rawAttributes Flat CDP `attributes` array from `DOM.describeNode`.
 * @returns Deduplicated list of scrubbed structural/ARIA attributes.
 */
export function parseScrubbedAttributes(rawAttributes: unknown): NodeAttribute[] {
    if (rawAttributes === undefined || rawAttributes === null) return [];
    if (!Array.isArray(rawAttributes)) throw invalidResponse();
    const out: NodeAttribute[] = [];
    const seen = new Map<string, number>();
    for (let index = 0; index + 1 < rawAttributes.length; index = index + 2) {
        const rawName = rawAttributes[index];
        const rawValue = rawAttributes[index + 1];
        if (typeof rawName !== "string" || typeof rawValue !== "string") continue;
        const name = rawName.trim().toLowerCase();
        if (name.length === 0) continue;
        if (!isSafeAttributeName(name)) continue;
        const cleaned = sanitizeAttributeValue(name, rawValue);
        if (cleaned === null) continue;
        const existingIndex = seen.get(name);
        if (existingIndex !== undefined) {
            out[existingIndex] = { name: name, value: cleaned };
        } else {
            seen.set(name, out.length);
            out.push({ name: name, value: cleaned });
        }
    }
    return out;
}

/**
 * Synthesize a deterministic, ranked list of portable locators (`testid`, `name`,
 * `autocomplete`, `id`, `role`, `label`, `css`). Never references `.value`.
 * @param tag Lowercased HTML tag name.
 * @param role Computed or explicit ARIA role, or null.
 * @param accessibleName Computed accessible name, or null.
 * @param label Associated label text, or null.
 * @param attrs Scrubbed element attributes.
 * @param lookup Optional prebuilt attribute lookup map.
 * @returns Ranked portable locator candidates.
 */
export function synthesizePortableLocators(
    tag: string,
    role: string | null,
    accessibleName: string | null,
    label: string | null,
    attrs: NodeAttribute[],
    lookup?: Map<string, string>,
): PortableLocator[] {
    const attrMap = lookup ?? toAttributeLookup(attrs);
    const candidates: PortableLocator[] = [];
    const seenSelectors = new Map<string, boolean>();

    const push = (kind: PortableLocatorKind, selector: string, attr: string | null, match: string): void => {
        if (selector.length === 0 || match.length === 0) return;
        if (seenSelectors.has(selector)) return;
        seenSelectors.set(selector, true);
        candidates.push({
            kind: kind,
            selector: selector,
            attr: attr,
            match: match,
            rank: 0,
        });
    };

    // 1. Test IDs (highest portability across UI refactors)
    for (const testAttr of TEST_ID_ATTRS) {
        const val = attrMap.get(testAttr);
        if (val !== undefined && val.length > 0) {
            push("testid", "[" + testAttr + '="' + escapeCssString(val) + '"]', testAttr, val);
        }
    }

    // 2. Semantic HTML name attribute
    const nameAttr = attrMap.get("name");
    if (nameAttr !== undefined && nameAttr.length > 0) {
        const prefix = tag.length > 0 ? tag : "";
        push("name", prefix + '[name="' + escapeCssString(nameAttr) + '"]', "name", nameAttr);
    }

    // 3. Semantic HTML autocomplete token (e.g. username, current-password, one-time-code, cc-number)
    const autocompleteAttr = attrMap.get("autocomplete");
    if (autocompleteAttr !== undefined && isMeaningfulAutocomplete(autocompleteAttr)) {
        const prefix = tag.length > 0 ? tag : "";
        push("autocomplete", prefix + '[autocomplete="' + escapeCssString(autocompleteAttr) + '"]', "autocomplete", autocompleteAttr);
    }

    // 4. Stable HTML id (dynamic/autogenerated IDs are demoted below role & label)
    const idAttr = attrMap.get("id");
    const hasStableId = idAttr !== undefined && idAttr.length > 0 && !isLikelyDynamicId(idAttr);
    if (hasStableId && idAttr !== undefined) {
        push("id", formatIdSelector(idAttr), "id", idAttr);
    }

    // 5. ARIA role + accessible name
    if (role !== null && accessibleName !== null && MEANINGFUL_LOCATOR_ROLES.includes(role)) {
        push("role", "role=" + role + '[name="' + escapeCssString(accessibleName) + '"]', role, accessibleName);
    }

    // 6. Associated <label>, aria-label, or placeholder
    if (label !== null && label.length > 0) {
        const labelSource = attrMap.has("aria-label")
            ? "aria-label"
            : (attrMap.get("placeholder") === label ? "placeholder" : "label");
        push("label", 'label="' + escapeCssString(label) + '"', labelSource, label);
    }

    // 6b. Demoted dynamic ID (still better than bare tag CSS if nothing else matched)
    if (!hasStableId && idAttr !== undefined && idAttr.length > 0) {
        push("id", formatIdSelector(idAttr), "id", idAttr);
    }

    // 7. Deterministic value-free CSS fallback
    const cssFallback = buildCssFallback(tag, attrMap);
    if (cssFallback.length > 0) {
        push("css", cssFallback, null, cssFallback);
    }

    for (let index = 0; index < candidates.length; index++) {
        candidates[index].rank = index + 1;
    }
    return candidates;
}

/**
 * Parse a multi-step `inspectAccessibility` exchange result (`Target.attachToTarget` ->
 * `Accessibility.getFullAXTree`) into a bounded, value-scrubbed summary.
 * @param reply Multi-step `ws.exchange` result.
 * @param frameId Target tab or frame id.
 * @param maxNodes Maximum high-signal nodes returned, 1–500. Default 200.
 * @returns Bounded, value-scrubbed accessibility summary.
 */
export function normalizeAccessibilityTreeReply(
    reply: ExchangeResult,
    frameId: string,
    maxNodes: number = 200,
): AccessibilitySummary {
    const validFrameId = frameIdValue(frameId);
    const limit = checkedMaxAxNodes(maxNodes);
    const targetReply: ExchangeReply = reply.replies !== undefined && reply.replies.length >= 2
        ? reply.replies[1]
        : { kind: reply.kind, text: reply.text, bytes: reply.bytes, skippedFrames: reply.skippedFrames };
    return parseAccessibilityTreeFrame(targetReply, validFrameId, limit);
}

/**
 * Pure parser for a CDP `Accessibility.getFullAXTree` frame.
 * Strictly strips all `value` / `valuetext` / `valuenow` properties and drops every
 * descendant of editable/input controls so typed passwords or bank digits can never leak.
 * @param axReply Step-2 `Accessibility.getFullAXTree` reply frame.
 * @param frameId Target tab or frame id.
 * @param maxNodes Maximum high-signal nodes returned, 1–500. Default 200.
 * @returns Bounded, value-scrubbed accessibility summary.
 */
export function parseAccessibilityTreeFrame(
    axReply: ExchangeReply,
    frameId: string,
    maxNodes: number = 200,
): AccessibilitySummary {
    const validFrameId = frameIdValue(frameId);
    const limit = checkedMaxAxNodes(maxNodes);
    const result = cdpStepResult(axReply.kind, axReply.text, 2, "Accessibility.getFullAXTree");
    const rawNodes = result.nodes;
    if (!Array.isArray(rawNodes)) throw invalidResponse();

    // First pass: index nodes and mark editable controls so all their descendants are excluded.
    const byId = new Map<string, Record<string, unknown>>();
    const editableIds = new Map<string, boolean>();
    const orderedIds: string[] = [];

    for (const item of rawNodes) {
        if (item === null || typeof item !== "object" || Array.isArray(item)) continue;
        const node = item as Record<string, unknown>;
        const nodeId = typeof node.nodeId === "string" ? node.nodeId : "";
        if (nodeId.length === 0) continue;
        byId.set(nodeId, node);
        orderedIds.push(nodeId);
        if (isEditableAxNode(node)) {
            editableIds.set(nodeId, true);
        }
    }

    // Mark every descendant of an editable AX node as excluded (protects against
    // Chromium StaticText/InlineTextBox shadow children carrying typed input values).
    const excludedDescendants = new Map<string, boolean>();
    const stack: string[] = [];
    for (const [id] of editableIds) {
        const node = byId.get(id);
        if (node === undefined) continue;
        const childIds = node.childIds;
        if (Array.isArray(childIds)) {
            for (const childId of childIds) {
                if (typeof childId === "string" && !excludedDescendants.has(childId)) {
                    excludedDescendants.set(childId, true);
                    stack.push(childId);
                }
            }
        }
    }
    while (stack.length > 0) {
        const currentId = stack.pop();
        if (currentId === undefined) break;
        const node = byId.get(currentId);
        if (node === undefined) continue;
        const childIds = node.childIds;
        if (Array.isArray(childIds)) {
            for (const childId of childIds) {
                if (typeof childId === "string" && !excludedDescendants.has(childId)) {
                    excludedDescendants.set(childId, true);
                    stack.push(childId);
                }
            }
        }
    }

    const summaries: AccessibilityNodeSummary[] = [];
    let totalNodes = 0;

    for (const nodeId of orderedIds) {
        if (excludedDescendants.has(nodeId)) continue;
        const node = byId.get(nodeId);
        if (node === undefined) continue;
        if (node.ignored === true) continue;
        const role = extractAxStringValue(node.role);
        if (role === null) continue;
        const normalizedRole = role.toLowerCase();
        if (!HIGH_SIGNAL_AX_ROLES.includes(normalizedRole)) continue;

        const name = truncateClean(extractAxStringValue(node.name), MAX_TEXT_LENGTH);
        const description = truncateClean(extractAxStringValue(node.description), MAX_TEXT_LENGTH);
        const props = parseSafeAxProperties(node.properties);
        const backendNodeId = typeof node.backendDOMNodeId === "number" && Number.isFinite(node.backendDOMNodeId) && node.backendDOMNodeId >= 1
            ? Math.floor(node.backendDOMNodeId)
            : null;

        // Drop empty structural landmarks (e.g. unnamed region/form/navigation without backendNodeId)
        if (name === null && backendNodeId === null && (normalizedRole === "region" || normalizedRole === "form" || normalizedRole === "navigation")) {
            continue;
        }

        totalNodes = totalNodes + 1;
        if (summaries.length < limit) {
            summaries.push({
                backendNodeId: backendNodeId,
                role: normalizedRole,
                name: name,
                description: description,
                level: normalizedRole === "heading" ? props.level : null,
                disabled: props.disabled,
                required: props.required,
                expanded: props.expanded,
                checked: props.checked,
            });
        }
    }

    return {
        frameId: validFrameId,
        totalNodes: totalNodes,
        truncated: totalNodes > limit,
        nodes: summaries,
    };
}

interface ShadowInfo {
    shadowRootType: string | null;
    shadowHosts: string[];
}

interface PartialAxInfo {
    role: string | null;
    name: string | null;
    label: string | null;
    disabled: boolean;
    required: boolean;
    readonly: boolean;
    checked: boolean | null;
    expanded: boolean | null;
    selected: boolean | null;
    invalid: boolean;
    shadowHosts: string[];
}

interface SafeAxProperties {
    disabled: boolean;
    required: boolean;
    readonly: boolean;
    checked: boolean | null;
    expanded: boolean | null;
    selected: boolean | null;
    invalid: boolean;
    level: number | null;
    editable: boolean;
}

function isSafeAttributeName(lowerName: string): boolean {
    for (const sensitive of SENSITIVE_ATTR_SUBSTRINGS) {
        if (lowerName.includes(sensitive)) return false;
    }
    if (ALLOWED_EXACT_ATTRS.includes(lowerName)) return true;
    if (ALLOWED_ARIA_ATTRS.includes(lowerName)) return true;
    return false;
}

function sanitizeAttributeValue(lowerName: string, rawValue: string): string | null {
    if (lowerName === "href" || lowerName === "action") {
        return sanitizeUrlAttribute(rawValue);
    }
    const cleaned = collapseWhitespace(rawValue);
    if (cleaned.length > MAX_ATTR_VALUE_LENGTH) {
        return cleaned.slice(0, MAX_ATTR_VALUE_LENGTH);
    }
    return cleaned;
}

function sanitizeUrlAttribute(rawValue: string): string | null {
    const trimmed = rawValue.trim();
    if (trimmed.length === 0) return null;
    const lower = trimmed.toLowerCase();
    if (lower.startsWith("javascript:") || lower.startsWith("data:") || lower.startsWith("blob:")) {
        return null;
    }
    // Strip query strings and fragments so tokens/credentials in links never leak.
    let end = trimmed.length;
    const qIdx = trimmed.indexOf("?");
    if (qIdx >= 0 && qIdx < end) end = qIdx;
    const hashIdx = trimmed.indexOf("#");
    if (hashIdx >= 0 && hashIdx < end) end = hashIdx;
    const stripped = trimmed.slice(0, end);
    if (stripped.length === 0) return null;
    return stripped.length > MAX_ATTR_VALUE_LENGTH ? stripped.slice(0, MAX_ATTR_VALUE_LENGTH) : stripped;
}

function normalizeTagName(node: Record<string, unknown>): string {
    const localName = node.localName;
    if (typeof localName === "string" && localName.trim().length > 0) {
        return localName.trim().toLowerCase();
    }
    const nodeName = node.nodeName;
    if (typeof nodeName === "string" && nodeName.trim().length > 0) {
        return nodeName.trim().toLowerCase();
    }
    throw invalidResponse();
}

function extractSafeNodeText(node: Record<string, unknown>): string | null {
    const children = node.children;
    if (!Array.isArray(children)) return null;
    const parts: string[] = [];
    for (const child of children) {
        if (child === null || typeof child !== "object" || Array.isArray(child)) continue;
        const childObj = child as Record<string, unknown>;
        if (childObj.nodeType !== 3) continue;
        const nodeValue = childObj.nodeValue;
        if (typeof nodeValue !== "string") continue;
        const cleaned = collapseWhitespace(nodeValue);
        if (cleaned.length > 0) parts.push(cleaned);
    }
    if (parts.length === 0) return null;
    return truncateClean(parts.join(" "), MAX_TEXT_LENGTH);
}

function extractShadowInfo(node: Record<string, unknown>, tag: string, attrMap: Map<string, string>): ShadowInfo {
    let shadowRootType: string | null = null;
    const shadowHosts: string[] = [];

    if (typeof node.shadowRootType === "string" && node.shadowRootType.length > 0) {
        shadowRootType = node.shadowRootType;
    }
    const shadowRoots = node.shadowRoots;
    if (Array.isArray(shadowRoots) && shadowRoots.length > 0) {
        for (const root of shadowRoots) {
            if (root === null || typeof root !== "object" || Array.isArray(root)) continue;
            const rootObj = root as Record<string, unknown>;
            if (shadowRootType === null && typeof rootObj.shadowRootType === "string" && rootObj.shadowRootType.length > 0) {
                shadowRootType = rootObj.shadowRootType;
            }
        }
        shadowHosts.push(describeHostElement(tag, attrMap));
    }
    return { shadowRootType: shadowRootType, shadowHosts: shadowHosts };
}

function describeHostElement(tag: string, attrMap: Map<string, string>): string {
    const id = attrMap.get("id");
    if (id !== undefined && id.length > 0 && !isLikelyDynamicId(id)) {
        return tag + formatIdSelector(id);
    }
    for (const testAttr of TEST_ID_ATTRS) {
        const val = attrMap.get(testAttr);
        if (val !== undefined && val.length > 0) {
            return tag + "[" + testAttr + '="' + escapeCssString(val) + '"]';
        }
    }
    return tag;
}

function extractNodeFrameId(node: Record<string, unknown>, fallbackFrameId: string): string {
    if (typeof node.frameId === "string" && node.frameId.length > 0) {
        try {
            return frameIdValue(node.frameId);
        } catch (cause) {
            if (cause instanceof BrowserbaseError) return fallbackFrameId;
            throw cause;
        }
    }
    return fallbackFrameId;
}

function parsePartialAxInfo(axReply: ExchangeReply | undefined, backendNodeId: number): PartialAxInfo {
    const empty: PartialAxInfo = {
        role: null,
        name: null,
        label: null,
        disabled: false,
        required: false,
        readonly: false,
        checked: null,
        expanded: null,
        selected: null,
        invalid: false,
        shadowHosts: [],
    };
    if (axReply === undefined || axReply.kind !== "text" || axReply.text === undefined) return empty;
    let parsed: unknown;
    try {
        parsed = JSON.parse(axReply.text);
    } catch (cause) {
        return empty;
    }
    if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) return empty;
    const envelope = parsed as Record<string, unknown>;
    if (envelope.id !== 3) return empty;
    if (envelope.error !== undefined && envelope.error !== null) return empty;
    const result = envelope.result;
    if (result === null || result === undefined || typeof result !== "object" || Array.isArray(result)) return empty;
    const rawNodes = (result as Record<string, unknown>).nodes;
    if (!Array.isArray(rawNodes)) return empty;

    let matched: Record<string, unknown> | null = null;
    for (const item of rawNodes) {
        if (item === null || typeof item !== "object" || Array.isArray(item)) continue;
        const candidate = item as Record<string, unknown>;
        if (candidate.backendDOMNodeId === backendNodeId) {
            matched = candidate;
            break;
        }
    }
    if (matched === null) return empty;

    const rawRole = extractAxStringValue(matched.role);
    const normalizedRole = rawRole !== null ? rawRole.toLowerCase() : null;
    const role = normalizedRole !== null && normalizedRole !== "none" && normalizedRole !== "generic" && normalizedRole !== "ignored"
        ? normalizedRole
        : null;
    // Never read `matched.value`! Only read `matched.name` (the accessible label/name).
    const name = truncateClean(extractAxStringValue(matched.name), MAX_TEXT_LENGTH);
    const label = extractRelatedElementLabel(matched.name);
    const props = parseSafeAxProperties(matched.properties);

    return {
        role: role,
        name: name,
        label: label,
        disabled: props.disabled,
        required: props.required,
        readonly: props.readonly,
        checked: props.checked,
        expanded: props.expanded,
        selected: props.selected,
        invalid: props.invalid,
        shadowHosts: [],
    };
}

function extractRelatedElementLabel(nameField: unknown): string | null {
    if (nameField === null || nameField === undefined || typeof nameField !== "object" || Array.isArray(nameField)) {
        return null;
    }
    const obj = nameField as Record<string, unknown>;
    const sources = obj.sources;
    if (!Array.isArray(sources)) return null;
    for (const item of sources) {
        if (item === null || typeof item !== "object" || Array.isArray(item)) continue;
        const src = item as Record<string, unknown>;
        if (src.superseded === true || src.invalid === true) continue;
        const srcType = src.type;
        if (srcType === "relatedElement" || srcType === "attribute") {
            const val = truncateClean(extractAxStringValue(src.value), MAX_TEXT_LENGTH);
            if (val !== null) return val;
        }
    }
    return null;
}

function isEditableAxNode(node: Record<string, unknown>): boolean {
    const role = extractAxStringValue(node.role);
    if (role !== null && EDITABLE_AX_ROLES.includes(role.toLowerCase())) return true;
    const props = parseSafeAxProperties(node.properties);
    return props.editable;
}

function extractAxStringValue(field: unknown): string | null {
    if (field === null || field === undefined || typeof field !== "object" || Array.isArray(field)) {
        return null;
    }
    const obj = field as Record<string, unknown>;
    const val = obj.value;
    if (typeof val !== "string") return null;
    const cleaned = collapseWhitespace(val);
    return cleaned.length > 0 ? cleaned : null;
}

function parseSafeAxProperties(rawProps: unknown): SafeAxProperties {
    const out: SafeAxProperties = {
        disabled: false,
        required: false,
        readonly: false,
        checked: null,
        expanded: null,
        selected: null,
        invalid: false,
        level: null,
        editable: false,
    };
    if (!Array.isArray(rawProps)) return out;
    for (const item of rawProps) {
        if (item === null || typeof item !== "object" || Array.isArray(item)) continue;
        const prop = item as Record<string, unknown>;
        const name = typeof prop.name === "string" ? prop.name.toLowerCase() : "";
        if (name.length === 0) continue;
        // Strictly ignore any value-bearing property (`valuetext`, `valuenow`, `value`, etc.).
        if (name.includes("value")) continue;
        const valObj = prop.value;
        if (valObj === null || valObj === undefined || typeof valObj !== "object" || Array.isArray(valObj)) continue;
        const val = (valObj as Record<string, unknown>).value;
        if (name === "disabled" && typeof val === "boolean") out.disabled = val;
        else if (name === "required" && typeof val === "boolean") out.required = val;
        else if (name === "readonly" && typeof val === "boolean") out.readonly = val;
        else if (name === "expanded" && typeof val === "boolean") out.expanded = val;
        else if (name === "selected" && typeof val === "boolean") out.selected = val;
        else if (name === "checked") {
            if (val === "true" || val === true) out.checked = true;
            else if (val === "false" || val === false) out.checked = false;
        } else if (name === "invalid") {
            out.invalid = val === true || (typeof val === "string" && val !== "false");
        } else if (name === "level" && typeof val === "number" && Number.isFinite(val) && val >= 1 && val <= 6) {
            out.level = Math.floor(val);
        } else if (name === "editable") {
            out.editable = val === true || (typeof val === "string" && val.length > 0 && val !== "none" && val !== "false");
        }
    }
    return out;
}

function resolveRole(tag: string, attrMap: Map<string, string>, axRole: string | null): string | null {
    if (axRole !== null) return axRole;
    const explicit = attrMap.get("role");
    if (explicit !== undefined && explicit.length > 0) return explicit.toLowerCase();
    if (tag === "button") return "button";
    if (tag === "a" && attrMap.has("href")) return "link";
    if (tag === "textarea") return "textbox";
    if (tag === "select") return "combobox";
    if (tag === "input") {
        const inputType = (attrMap.get("type") ?? "text").toLowerCase();
        if (inputType === "button" || inputType === "submit" || inputType === "reset") return "button";
        if (inputType === "checkbox") return "checkbox";
        if (inputType === "radio") return "radio";
        if (inputType === "search") return "searchbox";
        if (inputType === "number") return "spinbutton";
        if (inputType === "range") return "slider";
        if (inputType === "hidden") return null;
        return "textbox";
    }
    if (tag === "h1" || tag === "h2" || tag === "h3" || tag === "h4" || tag === "h5" || tag === "h6") return "heading";
    if (tag === "nav") return "navigation";
    if (tag === "main") return "main";
    if (tag === "form") return "form";
    if (tag === "dialog") return "dialog";
    return null;
}

function resolveAccessibleName(
    tag: string,
    role: string | null,
    attrMap: Map<string, string>,
    safeText: string | null,
    axName: string | null,
): string | null {
    if (axName !== null) return axName;
    const ariaLabel = attrMap.get("aria-label");
    if (ariaLabel !== undefined && ariaLabel.length > 0) return truncateClean(ariaLabel, MAX_TEXT_LENGTH);
    if (safeText !== null) return safeText;
    const alt = attrMap.get("alt");
    if (alt !== undefined && alt.length > 0) return truncateClean(alt, MAX_TEXT_LENGTH);
    const title = attrMap.get("title");
    if (title !== undefined && title.length > 0) return truncateClean(title, MAX_TEXT_LENGTH);
    if (FORM_CONTROL_TAGS.includes(tag) || (role !== null && FORM_CONTROL_ROLES.includes(role))) {
        const placeholder = attrMap.get("placeholder");
        if (placeholder !== undefined && placeholder.length > 0) return truncateClean(placeholder, MAX_TEXT_LENGTH);
    }
    return null;
}

function resolveLabel(
    tag: string,
    role: string | null,
    attrMap: Map<string, string>,
    axLabel: string | null,
    axName: string | null,
): string | null {
    if (axLabel !== null) return axLabel;
    const ariaLabel = attrMap.get("aria-label");
    if (ariaLabel !== undefined && ariaLabel.length > 0) return truncateClean(ariaLabel, MAX_TEXT_LENGTH);
    const isFormControl = FORM_CONTROL_TAGS.includes(tag) || (role !== null && FORM_CONTROL_ROLES.includes(role));
    if (isFormControl && axName !== null) return axName;
    if (isFormControl) {
        const placeholder = attrMap.get("placeholder");
        if (placeholder !== undefined && placeholder.length > 0) return truncateClean(placeholder, MAX_TEXT_LENGTH);
    }
    return null;
}

function resolveStates(attrMap: Map<string, string>, ax: PartialAxInfo): NodeStates {
    const disabled = ax.disabled || attrMap.has("disabled") || attrMap.get("aria-disabled") === "true";
    const required = ax.required || attrMap.has("required") || attrMap.get("aria-required") === "true";
    const readonly = ax.readonly || attrMap.has("readonly");
    let checked = ax.checked;
    if (checked === null) {
        if (attrMap.has("checked") || attrMap.get("aria-checked") === "true") checked = true;
        else if (attrMap.get("aria-checked") === "false") checked = false;
    }
    let expanded = ax.expanded;
    if (expanded === null) {
        if (attrMap.get("aria-expanded") === "true") expanded = true;
        else if (attrMap.get("aria-expanded") === "false") expanded = false;
    }
    let selected = ax.selected;
    if (selected === null) {
        if (attrMap.has("selected") || attrMap.get("aria-selected") === "true") selected = true;
        else if (attrMap.get("aria-selected") === "false") selected = false;
    }
    const ariaInvalid = attrMap.get("aria-invalid");
    const invalid = ax.invalid || (ariaInvalid !== undefined && ariaInvalid.length > 0 && ariaInvalid !== "false");
    return {
        disabled: disabled,
        required: required,
        readonly: readonly,
        checked: checked,
        expanded: expanded,
        selected: selected,
        invalid: invalid,
    };
}

function buildCssFallback(tag: string, attrMap: Map<string, string>): string {
    if (tag.length === 0) return "";
    let selector = tag;
    const typeAttr = attrMap.get("type");
    if (typeAttr !== undefined && typeAttr.length > 0 && (tag === "input" || tag === "button")) {
        selector = selector + '[type="' + escapeCssString(typeAttr) + '"]';
    }
    const ariaLabel = attrMap.get("aria-label");
    if (ariaLabel !== undefined && ariaLabel.length > 0) {
        selector = selector + '[aria-label="' + escapeCssString(ariaLabel) + '"]';
        return selector;
    }
    const placeholder = attrMap.get("placeholder");
    if (placeholder !== undefined && placeholder.length > 0) {
        selector = selector + '[placeholder="' + escapeCssString(placeholder) + '"]';
        return selector;
    }
    const roleAttr = attrMap.get("role");
    if (roleAttr !== undefined && roleAttr.length > 0) {
        selector = selector + '[role="' + escapeCssString(roleAttr) + '"]';
    }
    const hrefAttr = attrMap.get("href");
    if (tag === "a" && hrefAttr !== undefined && hrefAttr.length > 0 && hrefAttr.length <= 120) {
        selector = selector + '[href="' + escapeCssString(hrefAttr) + '"]';
        return selector;
    }
    const classAttr = attrMap.get("class");
    if (classAttr !== undefined && classAttr.length > 0) {
        const tokens = classAttr.split(" ");
        let added = 0;
        for (const token of tokens) {
            if (token.length === 0 || isNoisyCssClass(token)) continue;
            if (/^[A-Za-z_-][A-Za-z0-9_-]{0,48}$/.test(token)) {
                selector = selector + "." + token;
                added = added + 1;
                if (added >= 2) break;
            }
        }
    }
    return selector;
}

function isMeaningfulAutocomplete(value: string): boolean {
    const lower = value.trim().toLowerCase();
    if (lower.length === 0) return false;
    return !IGNORED_AUTOCOMPLETE_VALUES.includes(lower);
}

/**
 * Detect framework-generated or ephemeral IDs (React `:r0:`, UUIDs, ember/mui/radix/downshift).
 * @param id Candidate HTML `id` attribute value.
 * @returns True when the id appears auto-generated and unstable across reloads.
 */
export function isLikelyDynamicId(id: string): boolean {
    if (id.startsWith(":")) return true;
    if (/^\d+$/.test(id)) return true;
    if (/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(id)) return true;
    if (/^(ember|mui-|radix-|headlessui-|downshift-|rc_select_|mat-input-|ng-|react-select-|aria-)\S*\d+/i.test(id)) return true;
    if (/[0-9a-f]{8,}$/i.test(id) && /\d/.test(id.slice(id.length - 8))) return true;
    return false;
}

function isNoisyCssClass(cls: string): boolean {
    if (cls.includes(":") || cls.includes("[") || cls.includes("/") || cls.includes("!")) return true;
    if (/^(css|sc|emotion|jsx|tw|chakra|MuiBox|MuiTypography)-[A-Za-z0-9_-]+$/.test(cls)) return true;
    if (/^[a-z]{1,3}-[0-9a-f]{6,}$/i.test(cls)) return true;
    return false;
}

function formatIdSelector(id: string): string {
    if (/^[A-Za-z_-][A-Za-z0-9_-]*$/.test(id)) return "#" + id;
    return '[id="' + escapeCssString(id) + '"]';
}

function escapeCssString(value: string): string {
    let out = "";
    for (let index = 0; index < value.length; index++) {
        const ch = value.charAt(index);
        if (ch === "\\" || ch === '"') out = out + "\\" + ch;
        else if (ch === "\n") out = out + "\\a ";
        else if (ch === "\r") out = out + "\\d ";
        else out = out + ch;
    }
    return out;
}

function toAttributeLookup(attrs: NodeAttribute[]): Map<string, string> {
    const map = new Map<string, string>();
    for (const entry of attrs) {
        map.set(entry.name, entry.value);
    }
    return map;
}

function collapseWhitespace(value: string): string {
    return value.replace(/\s+/g, " ").trim();
}

function truncateClean(value: string | null, maxLen: number): string | null {
    if (value === null) return null;
    const cleaned = collapseWhitespace(value);
    if (cleaned.length === 0) return null;
    if (cleaned.length <= maxLen) return cleaned;
    return cleaned.slice(0, maxLen);
}

function mergeUniqueStrings(first: string[], second: string[]): string[] {
    const out: string[] = [];
    for (const item of first) {
        if (!out.includes(item)) out.push(item);
    }
    for (const item of second) {
        if (!out.includes(item)) out.push(item);
    }
    return out;
}

function cdpStepResult(kind: "text" | "binary", text: string | undefined, expectedId: number, method: string): Record<string, unknown> {
    if (kind !== "text" || text === undefined) throw invalidResponse();
    let parsed: unknown;
    try {
        parsed = JSON.parse(text);
    } catch (cause) {
        throw invalidResponse();
    }
    if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
        throw invalidResponse();
    }
    const envelope = parsed as Record<string, unknown>;
    if (envelope.id !== expectedId) throw invalidResponse();
    const error = envelope.error;
    if (error !== undefined && error !== null) {
        if (typeof error !== "object" || Array.isArray(error)) throw invalidResponse();
        const errObj = error as Record<string, unknown>;
        const code = errObj.code;
        if (typeof code !== "number" || !Number.isFinite(code)) throw invalidResponse();
        throw new BrowserbaseError("cdp_error", "Browserbase CDP " + method + " failed (code " + code.toString() + ")");
    }
    const result = envelope.result;
    if (result === null || result === undefined || typeof result !== "object" || Array.isArray(result)) {
        throw invalidResponse();
    }
    return result as Record<string, unknown>;
}

function invalidArgument(message: string): BrowserbaseError {
    return new BrowserbaseError("invalid_argument", message);
}

function invalidResponse(): BrowserbaseError {
    return new BrowserbaseError("invalid_response", "Stagehand returned an invalid response");
}
