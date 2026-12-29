// SUB-2191: the declarations and a concrete shape difference disambiguate T.
// expect-error-count: 1
// expect-error: Argument of type 'T' is not assignable to parameter of type 'T'.
// expect-help: expected `T` declared at line 6, got `T` declared at line 8
// expect-help: missing field(s): `card_id`
interface T { card_id: string; }
function main(): void {
  interface T { other_id: string; }
  const local: T = { other_id: "x" };
  take(local);
}
function take(value: T): void {}
