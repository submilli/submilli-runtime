import { Response } from "submilli:http";

/**
 * Error thrown by `@submilli/google-slides` for validation failures, missing tokens,
 * and Google Slides API HTTP errors.
 */
export class SlidesError extends Error {
    /** Machine-readable error code (e.g. `"missing_token"`, `"invalid_input"`, `"PERMISSION_DENIED"`). */
    readonly code: string;
    /** HTTP status code, or `0` for client-side validation and missing-token failures. */
    readonly status: number;

    constructor(code: string, message: string, status: number = 0) {
        super(message);
        this.name = "SlidesError";
        this.code = code;
        this.status = status;
    }
}

export function validationError(code: string, message: string): SlidesError {
    return new SlidesError(code, message, 0);
}

export function decodeGoogleError(response: Response): SlidesError {
    const trimmed = response.body.trimStart();
    if (trimmed.startsWith("{")) {
        try {
            const parsed: unknown = JSON.parse(trimmed);
            const root = asObj(parsed);
            if (root !== null) {
                const errField = root["error"];
                // Standard OAuth 2.0 error envelope: `{"error": "invalid_grant", "error_description": "..."}`.
                if (typeof errField === "string" && errField.length > 0) {
                    const desc = root["error_description"];
                    const message = typeof desc === "string" && desc.length > 0 ? desc : errField;
                    return new SlidesError(errField, message, response.status);
                }
                const err = asObj(errField);
                if (err !== null) {
                    const detailReason = firstErrorReason(err["errors"]);
                    const statusStr = typeof err["status"] === "string" ? err["status"] : "";
                    const code = detailReason.length > 0
                        ? detailReason
                        : (statusStr.length > 0 ? statusStr : (response.status === 401 ? "unauthorized" : "http_error"));
                    const msgStr = typeof err["message"] === "string" ? err["message"] : "";
                    const message = msgStr.length > 0
                        ? msgStr
                        : "Google Slides request failed: HTTP " + response.status.toString() + " " + response.statusText;
                    return new SlidesError(code, message, response.status);
                }
            }
        } catch (_err) {
            // Keep the default HTTP status message when the error body is not JSON.
        }
    }
    const defaultCode = response.status === 401 ? "unauthorized" : "http_error";
    const snippet = trimmed.trim();
    const fallback = snippet.length > 0
        ? "Google Slides request failed: HTTP " + response.status.toString() + " " + response.statusText + ": " + snippet.slice(0, 200)
        : "Google Slides request failed: HTTP " + response.status.toString() + " " + response.statusText;
    return new SlidesError(defaultCode, fallback, response.status);
}

function firstErrorReason(raw: unknown): string {
    if (!Array.isArray(raw) || raw.length === 0) return "";
    const first = asObj(raw[0]);
    if (first === null) return "";
    const reason = first["reason"];
    return typeof reason === "string" ? reason : "";
}

function asObj(v: unknown): Record<string, unknown> | null {
    if (v === null || v === undefined || typeof v !== "object" || Array.isArray(v)) return null;
    return v as Record<string, unknown>;
}
