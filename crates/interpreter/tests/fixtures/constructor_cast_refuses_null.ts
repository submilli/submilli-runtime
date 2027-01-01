// A null or undefined value passed to `BigInt` through a cast to a wider call
// signature.
function main(): void {
  // A value the constructor refuses, reachable only through a cast, throws a
  // catchable TypeError, as in JavaScript.
  const big: unknown = BigInt;
  for (const value of [null, undefined]) {
    let refused = false;
    try {
      (big as (v: unknown) => bigint)(value);
    } catch (e) {
      refused = e instanceof TypeError;
    }
    assert(refused);
  }
}
