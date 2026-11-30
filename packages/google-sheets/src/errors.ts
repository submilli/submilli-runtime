import { Response } from "submilli:http";

/**
 * Error thrown by `@submilli/google-sheets` for validation failures, missing tokens,
 * and Google Sheets API HTTP errors.
 */
export class SheetsError extends Error {
    /** Machine-readable error code (e.g. `"missing_token"`, `"invalid_input"`, `"PERMISSION_DENIED"`). */
    readonly code: string;
    /** HTTP status code, or `0` for client-side validation and missing-token failures. */
    readonly status: number;

    constructor(code: string, message: string, status: number = 0) {
        super(message);
        this.name = "SheetsError";
        this.code = code;
        this.status = status;
    }
}

export function validationError(code: string, message: string): SheetsError {
    return new SheetsError(code, message, 0);
}

export function decodeGoogleError(response: Response): SheetsError {
    const body = response.body;
    const trimmed = body.trimStart();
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
                    return new SheetsError(errField, message, response.status);
                }
                const err = asObj(errField);
                if (err !== null) {
                    const detailReason = firstErrorReason(err["errors"]);
                    const statusStr = typeof err["status"] === "string" ? err["status"] : "";
                    const code = detailReason.length > 0
                        ? detailReason
                        : (statusStr.length > 0 ? statusStr : "http_" + response.status.toString());
                    const msgStr = typeof err["message"] === "string" ? err["message"] : "";
                    const message = msgStr.length > 0
                        ? msgStr
                        : "Google Sheets API error (" + response.status.toString() + ")";
                    return new SheetsError(code, message, response.status);
                }
            }
        } catch (_err) {
            // Fall through to generic HTTP error when the body is not a Google error envelope.
        }
    }
    const snippet = trimmed.trim();
    const fallback = snippet.length > 0
        ? "Google Sheets API error (" + response.status.toString() + "): " + snippet.slice(0, 200)
        : "Google Sheets API error (" + response.status.toString() + ")";
    return new SheetsError("http_error", fallback, response.status);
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
