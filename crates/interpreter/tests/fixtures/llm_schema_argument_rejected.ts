// `call<T>` takes a model, a prompt and optional files, `batch<T>` a model
// and prompts (each a string or a `Prompt` with its files): nothing else. The JSON Schema a typed call
// sends and the check it runs travel in the type descriptor of `T` — part of
// how a generic function is
// called, built by the compiler — so a program that writes a schema or a
// check as an argument hits the ordinary arity error: it is not surface, and
// there is no slot for it to land in.
//
// This is a soundness boundary, not a style rule. The host decides a value is
// a `T` by the descriptor the compiler built and trusts its predicate to be
// the structural test of `T`; a hand-written schema or check would let raw
// parsed JSON reach the guest wearing the declared type. The text forms take
// no schema either: they return text, and structured output is `call<T>`.
// expect-error: Expected 2-3 arguments, but got 4.
// expect-help: function llm.call<T>(model: string, prompt: string, files?: readonly string[]): Completion<T>
// expect-help: function llm.text(model: string, prompt: string, files?: readonly string[]): Completion<string>
// expect-error: Expected 2-3 arguments, but got 5.
// expect-error: Expected 2 arguments, but got 3.
// expect-help: function llm.batch<T>(model: string, prompts: readonly (string | Prompt)[]): Completion<T>[]
import llm from "submilli:llm";

interface Severity {
  level: string;
  rationale: string;
}

function main(): void {
  // Typed with a hand-written schema after the files: the compiler emits its own.
  const typed = llm.call<Severity>("m", "classify this", [], "{}");

  // The same through `batch`.
  const batched = llm.batch<Severity>("m", ["classify this"], "{}");

  // A hand-written check is refused for the same reason.
  const checked = llm.call<Severity>("m", "classify this", [], "{}", (v: unknown): unknown => v);

  // The text form takes files and nothing beyond them: no schema.
  const text = llm.text("m", "classify this", [], "{}");

  assert(typed.ok, "unreachable — the calls above do not compile");
  assert(batched.length === 1, "unreachable");
  assert(checked.ok, "unreachable");
  assert(text.ok, "unreachable");
}
