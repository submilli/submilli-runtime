import { Response } from "submilli:http";

/** A Google Docs API or input-validation error with stable fields. */
export class DocsError extends Error {
    code: string;
    status: number;

    constructor(code: string, message: string, status: number) {
        super(message);
        this.name = "DocsError";
        this.code = code;
        this.status = status;
    }
}

export function validationError(code: string, message: string): DocsError {
    return new DocsError(code, message, 0);
}

interface GoogleErrorDetail {
    reason?: string;
    message?: string;
}

interface GoogleErrorBody {
    code?: number;
    message?: string;
    status?: string;
    errors?: GoogleErrorDetail[];
}

interface GoogleErrorEnvelope {
    error?: GoogleErrorBody;
}

export function decodeGoogleError(response: Response): DocsError {
    let code = response.status === 401 ? "unauthorized" : "http_error";
    let message = "Google Docs request failed: HTTP " + response.status.toString() + " " + response.statusText;
    const trimmed = response.body.trim();
    if (trimmed.startsWith("{")) {
        try {
            const envelope = JSON.parse(trimmed) as GoogleErrorEnvelope;
            const body = envelope.error;
            if (body !== undefined) {
                const errors = body.errors;
                const reason = errors !== undefined && errors.length > 0 ? errors[0].reason : undefined;
                if (reason !== undefined && reason.length > 0) {
                    code = reason;
                } else if (body.status !== undefined && body.status.length > 0) {
                    code = body.status;
                }
                if (body.message !== undefined && body.message.length > 0) {
                    message = body.message;
                }
            }
        } catch (_err) {
            // Keep the default HTTP status message when the error body is not JSON.
        }
    }
    return new DocsError(code, message, response.status);
}
