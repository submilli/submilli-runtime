// A completion is a plain object, so an object literal of the same shape is
// one — and one of a different shape is not. The arms are checked as any
// declared interface is: a required field cannot be missing, an unknown field
// is refused, and each field's type holds.
// expect-error: Property 'retryable' is missing in type '{ message: string; ok: boolean; reason: string }' but required in type 'Failure'.
// expect-error: Object literal may only specify known properties, and 'extra' does not exist in type 'Completion<string>'.
// expect-error: Type 'number' is not assignable to type 'string'.
// expect-help: this is field `value`
// expect-error: Type '"nope"' is not assignable to type '"cancelled" | "content-filtered" | "incomplete" | "invalid-output" | "provider-unavailable" | "rate-limited" | "request-rejected" | "transport" | "truncated"'.
// expect-help: this is field `reason`
import llm from "submilli:llm";

function text(r: llm.Completion<string>): string {
  return r.ok ? r.value : "";
}

function main(): void {
  const missing: llm.Completion<string> = { ok: false, reason: "cancelled", message: "m" };
  const extra: llm.Completion<string> = { ok: true, value: "v", extra: 1 };
  const wrongValue: llm.Completion<string> = { ok: true, value: 42 };
  const wrongReason: llm.Completion<string> = { ok: false, reason: "nope", message: "m", retryable: false };

  assert(text(missing) === "", "unreachable — the literals above do not compile");
  assert(text(extra) === "", "unreachable");
  assert(text(wrongValue) === "", "unreachable");
  assert(text(wrongReason) === "", "unreachable");
}
