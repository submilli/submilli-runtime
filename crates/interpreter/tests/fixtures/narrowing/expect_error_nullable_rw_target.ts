// `+=` and `++` read and write one slot, and narrowing does not reach that
// target — so a guard around the statement does not help and the message must
// not suggest one. Class, interface, and structural receivers reach the operator
// through three different lookups and have to give the same answer.
//
// The rewrite names the operator the source actually used, the receiver the
// source actually named, and — for `++`/`--`, which mean exactly ±1 — the whole
// statement. A compound assignment's right-hand side stays elided, since it is
// whatever the caller wrote.
//
// expect-error: 'c.f' is possibly 'null'.
// expect-help: write the assignment out: `if (c.f !== null) { c.f = c.f + …; }`
// expect-error: 'i.f' is possibly 'null'.
// expect-help: write the assignment out: `if (i.f !== null) { i.f = i.f + …; }`
// expect-error: 's.f' is possibly 'null'.
// expect-error: 'o.f' is possibly 'undefined'.
// expect-help: write the assignment out: `if (o.f !== undefined) { o.f = o.f + 1; }`
// expect-error: 'c.n' is possibly 'null'.
// expect-help: write the assignment out: `if (c.n !== null) { c.n = c.n - 1; }`
// expect-error: 'c.b' is possibly 'null'.
// expect-help: write the assignment out: `if (c.b !== null) { c.b = c.b * …; }`
//
// A field whose non-null form has no `+=` at all is NOT a nullability problem —
// a guard would change nothing — so those fall through to the operator's own
// message rather than blaming the null.
// expect-error: 'flag' is possibly 'null'.
// expect-help: `+=` not defined for `boolean | null` and `boolean`
// Concatenation is valid, but its string result cannot be stored in a literal-only field.
// expect-error: Type 'string' is not assignable to type '"a" | "b" | null'.
// A numeric literal's arithmetic result widens to number, which cannot be stored
// back into a literal-only field — `lit = lit + 1` would not compile.
// expect-error: 'c.one' is possibly 'null'.
// expect-help: postfix `++` expects `number` or `bigint`, found `1 | null`
// expect-error: Type 'number' is not assignable to type '1 | null'.
class CBox {
  f: number | null = 1;
  n: number | null = 1;
  b: bigint | null = 1n;
  flag: boolean | null = true;
  lit: "a" | "b" | null = "a";
  one: 1 | null = 1;
}
interface IBox {
  f: number | null;
}
interface Opt {
  f?: number;
}

export function main(): string {
  const c = new CBox();
  if (c.f !== null) {
    c.f += 1;
  }

  const i: IBox = { f: 1 };
  if (i.f !== null) {
    i.f += 1;
  }

  const s = { f: 1 as number | null };
  if (s.f !== null) {
    s.f += 1;
  }

  const o: Opt = { f: 1 };
  o.f++;

  c.n--;
  c.b *= 2n;

  c.flag += true;
  c.lit += "b";
  c.one++;

  return "x";
}
