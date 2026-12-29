// Sibling of `expect_error_operator_narrowing_hint.ts` for the sites that emitted a
// bare diagnostic: compound assignment, unary arithmetic, the `for-of` source, and
// calling a nullable function value. Each needle names its own binding, so a hint
// that only said "closure boundary" would pin none of them.
//
// expect-error: 'v' is possibly 'null'.
// expect-help: `+=` not defined for `number | null` and `number`
// expect-help: narrowing on `v` was refused because a closure body reassigns `v`
// expect-help: Read it into a `const` and write back
// expect-error: 'u' is possibly 'null'.
// expect-help: unary `-` not defined for `number | null`
// expect-help: narrowing on `u` does not cross a closure boundary
// expect-error: 'a' is possibly 'null'.
// expect-help: `for-of` requires an array, tuple, string
// expect-help: narrowing on `a` does not cross a closure boundary
// expect-error: Cannot invoke an object which is possibly 'null'.
// expect-help: the called value has type `(() => number) | null`
// expect-help: narrowing on `c` does not cross a closure boundary
function main(): void {
  let v: number | null = 1;
  if (v !== null) {
    const f = (): void => {
      v += 1;
    };
    f();
  }

  let u: number | null = 1;
  if (u !== null) {
    const g = (): number => -u;
    u = null;
    console.log(`${g()}`);
  }

  let a: number[] | null = [1];
  if (a !== null) {
    const h = (): void => {
      for (const x of a) {
        console.log(`${x}`);
      }
    };
    a = null;
    h();
  }

  let c: (() => number) | null = (): number => 1;
  if (c !== null) {
    const i = (): number => c();
    c = null;
    console.log(`${i()}`);
  }
}
