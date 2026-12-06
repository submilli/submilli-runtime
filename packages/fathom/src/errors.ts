// FathomError and local error constructors. `src/lib.ts` re-exports FathomError.

/**
 * A Fathom API error (with the HTTP status returned by Fathom), or a local error
 * raised by the package (status 0): invalid arguments, missing credentials,
 * malformed provider JSON, or an oversized transcript download.
 */
export class FathomError extends Error {
    /**
     * Stable error code such as `invalid_argument`, `missing_credentials`,
     * `invalid_response`, `transcript_too_large`, `invalid_request`,
     * `unauthorized`, `forbidden`, `not_found`, `rate_limited`, or `http_error`.
     */
    code: string;
    /** HTTP status from Fathom, or 0 for errors raised locally before/after the request. */
    status: number;
    /**
     * True when Fathom did not satisfy the request and retrying later may succeed
     * (HTTP 429, 502, 503, 504). Programs cannot sleep, so stop and report rather
     * than retrying immediately.
     */
    retryable: boolean;
    /** Seconds Fathom asked the caller to wait (`Retry-After`), or null. */
    retryAfter: number | null;
    /** Per-field or provider diagnostic details when supplied; empty when none. */
    details: string[];

    constructor(
        code: string,
        message: string,
        status: number = 0,
        retryable: boolean = false,
        retryAfter: number | null = null,
        details: string[] = [],
    ) {
        super(message);
        this.name = "FathomError";
        this.code = code;
        this.status = status;
        this.retryable = retryable;
        this.retryAfter = retryAfter;
        this.details = details;
    }
}

export function invalidArgument(message: string): FathomError {
    return new FathomError("invalid_argument", message, 0, false, null, []);
}

export function missingCredentials(): FathomError {
    return new FathomError(
        "missing_credentials",
        "Bind FATHOM_API_KEY in the blueprint before using @submilli/fathom",
        0,
        false,
        null,
        [],
    );
}

export function invalidResponse(message: string): FathomError {
    return new FathomError("invalid_response", message, 0, false, null, []);
}

export function transcriptTooLarge(actualBytes: number, maxBytes: number): FathomError {
    return new FathomError(
        "transcript_too_large",
        "Formatted transcript (" + actualBytes.toString() + " bytes) exceeds maxBytes (" + maxBytes.toString() + ")",
        0,
        false,
        null,
        [],
    );
}
