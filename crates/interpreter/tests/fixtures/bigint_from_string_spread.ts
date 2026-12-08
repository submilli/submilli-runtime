// SUB-2431: `BigInt.fromString(...t)` with a spread argument coerces the
// element read to `$string` before extracting its raw UTF-16 backing array.
function main(): void {
  const t: [string] = ["12"];
  assert(String(BigInt.fromString(...t)) === "12", "tuple spread");

  const neg: [string] = ["-987654321098765432109876543210"];
  assert(
    String(BigInt.fromString(...neg)) === "-987654321098765432109876543210",
    "large negative tuple spread",
  );

  const xs: string[] = ["0", "42"];
  assert(String(BigInt.fromString(xs[0])) === "0", "array element zero");
  assert(String(BigInt.fromString(xs[1])) === "42", "array element positive");

  let badThrew = false;
  try {
    const bad: [string] = ["not-a-bigint"];
    BigInt.fromString(...bad);
  } catch (e: Error) {
    badThrew = e instanceof SyntaxError;
  }
  assert(badThrew, "invalid spread string throws SyntaxError");
}
