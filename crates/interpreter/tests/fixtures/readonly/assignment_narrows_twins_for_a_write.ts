// A write narrows a binding declared as a union of members that accept the value
// equally well to one of them, so a field is writable after it.
type Twin = { readonly a: number[]; n: number };
interface TwinFace {
  readonly a: number[];
  n: number;
}
type OneOf = { readonly id: number; p: { a: number } };
type EitherOf = { readonly id: number; p: { a: number } | { a: number; b?: number } };

function main(): void {
  let twin: Twin | TwinFace | readonly string[] = [];
  twin = { a: [1], n: 1 };
  twin.n = 5;
  assert(twin.n === 5, "members with the same readonly narrow to one of them");

  let fields: OneOf | EitherOf = { id: 0, p: { a: 1 } };
  fields = { id: 1, p: { a: 1 } };
  fields.p = { a: 2 };
  assert(fields.p.a === 2, "a lone type meets a union of alternatives");
}
