// SUB-2694: when a call matches no overload only because of errors in its
// callback's own code, those errors are reported and the call keeps the type of
// the overload it was meant for, so its result causes no further errors. A
// callback whose annotated parameter does not match still reports the overloads.
// expect-error: expected `number`, got `string`
// expect-error: cannot read field `missingInFilter` on non-object type
// expect-error: cannot read field `missingInFind` on non-object type
// expect-error: cannot read field `missingInEvery` on non-object type
// expect-error: field `missingInPattern` does not exist
// expect-error: default value of type `string` is not assignable to parameter type
// expect-error: unknown type `MissingReturn`
// expect-error: a type predicate's type must be assignable to its parameter's type: `boolean` is not a `number | string`
// expect-error: a type predicate's type must be assignable to its parameter's type: `bigint` is not a `number | string`
// expect-error: type-guard return value does not narrow parameter `x` to `string`
// expect-error: no overload of method `filter` accepts these arguments
// expect-error-count: 11
function main(): void {
  const numbers: number[] = [1, 2];
  const mixed: (string | number)[] = ["a", 1];
  const records: { a: number }[] = [{ a: 1 }];

  const block: (string | number)[] = mixed.filter((x) => {
    const bad: number = "oops";
    return true;
  });
  const chained: number[] = numbers.filter((x) => x.missingInFilter).map((x) => x + 1);
  const found = numbers.find((x) => x.missingInFind);
  if (found !== undefined) {
    console.log(found.toFixed(1));
  }
  if (numbers.every((x) => x.missingInEvery)) {
    return;
  }
  numbers.push(3);

  const pattern = records.filter(({ missingInPattern }) => true);
  const defaulted = numbers.filter((x, i = "s") => true);
  const returned = numbers.filter((x): MissingReturn => true);

  const parenthesized = mixed.filter(((x): x is boolean => typeof x === "boolean"));
  const expression = mixed.filter(function (x): x is bigint {
    return typeof x === "bigint";
  });
  const unproven: string[] = mixed.filter((x): x is string => true);

  const mismatched = mixed.filter((x: boolean) => x);
}
