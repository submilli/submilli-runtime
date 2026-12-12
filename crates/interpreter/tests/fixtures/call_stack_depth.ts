// SUB-2430: Deep recursion for script functions, closures, and host-method
// re-entry, with catchable `RangeError: Maximum call stack size exceeded` at
// the limit instead of trapping.

function recFn(n: number): number {
  return n <= 0 ? 0 : 1 + recFn(n - 1);
}

function infFn(n: number): number {
  return 1 + infFn(n + 1);
}

// Frame larger than MIN_FRAME_BYTES: Wasm allocates all locals on entry even
// when their declarations sit in an untaken branch, so this tests exact
// above-minimum frame accounting without burning debug interpreter time.
function recHeavyFrame(n: number): number {
  if (n < 0) {
    const a01 = n, a02 = n, a03 = n, a04 = n, a05 = n, a06 = n, a07 = n, a08 = n;
    const a09 = n, a10 = n, a11 = n, a12 = n, a13 = n, a14 = n, a15 = n, a16 = n;
    const a17 = n, a18 = n, a19 = n, a20 = n, a21 = n, a22 = n, a23 = n, a24 = n;
    const a25 = n, a26 = n, a27 = n, a28 = n, a29 = n, a30 = n, a31 = n, a32 = n;
    const a33 = n, a34 = n, a35 = n, a36 = n, a37 = n, a38 = n, a39 = n, a40 = n;
    const a41 = n, a42 = n, a43 = n, a44 = n, a45 = n, a46 = n, a47 = n, a48 = n;
    const a49 = n, a50 = n, a51 = n, a52 = n, a53 = n, a54 = n, a55 = n, a56 = n;
    const a57 = n, a58 = n, a59 = n, a60 = n, a61 = n, a62 = n, a63 = n, a64 = n;
    const a65 = n, a66 = n, a67 = n, a68 = n, a69 = n, a70 = n, a71 = n, a72 = n;
    return a01 + a02 + a03 + a04 + a05 + a06 + a07 + a08 + a09 + a10 + a11 + a12
      + a13 + a14 + a15 + a16 + a17 + a18 + a19 + a20 + a21 + a22 + a23 + a24
      + a25 + a26 + a27 + a28 + a29 + a30 + a31 + a32 + a33 + a34 + a35 + a36
      + a37 + a38 + a39 + a40 + a41 + a42 + a43 + a44 + a45 + a46 + a47 + a48
      + a49 + a50 + a51 + a52 + a53 + a54 + a55 + a56 + a57 + a58 + a59 + a60
      + a61 + a62 + a63 + a64 + a65 + a66 + a67 + a68 + a69 + a70 + a71 + a72;
  }
  return 1 + recHeavyFrame(n + 1);
}

function recTryInside(n: number): number {
  try {
    return 1 + recTryInside(n + 1);
  } catch (e) {
    if (e instanceof RangeError && e.message === "Maximum call stack size exceeded") {
      return 0;
    }
    throw e;
  }
}

function recSeqExpr(n: number): number {
  let t = 0;
  return (t = n) + ((t = n + 1) + ((t = n + 2) + recSeqExpr(n + 1)));
}

class BaseRest {
  step(n: number): number {
    return n;
  }
}

class SubRest extends BaseRest {
  step(...args: number[]): number {
    const base: BaseRest = this;
    return 1 + base.step(args[0] + 1);
  }
}

const recursiveToString: { toString(): string } = {
  toString(): string {
    return `${recursiveToString}`;
  },
};

function assertRangeOverflow(fn: () => void, label: string): void {
  let caught = false;
  let caughtTyped = false;
  try {
    fn();
  } catch (e: RangeError) {
    caughtTyped = true;
    caught = e instanceof Error && e instanceof RangeError && e.name === "RangeError" && e.message === "Maximum call stack size exceeded";
  }
  assert(caughtTyped, label + " should match typed catch (e: RangeError)");
  assert(caught, label + " should throw RangeError('Maximum call stack size exceeded')");
}

function main(): void {
  // 1. Script functions reach 2,000 and 9,000 frames.
  assert(recFn(2000) === 2000, "script function reaches 2,000 frames");
  assert(recFn(9000) === 9000, "script function reaches 9,000 frames");

  // 2. Recursive closures reach 2,000 and 9,000 frames.
  let recClosure: (n: number) => number = (_n) => 0;
  recClosure = (n: number): number => (n <= 0 ? 0 : 1 + recClosure(n - 1));
  assert(recClosure(2000) === 2000, "recursive closure reaches 2,000 frames");
  assert(recClosure(9000) === 9000, "recursive closure reaches 9,000 frames");

  // 3. Re-entry through host methods works past the old 90-frame ceiling and
  // throws a catchable RangeError when it reaches the limit.
  let recHost: (n: number) => number = (_n) => 0;
  recHost = (n: number): number => (n <= 0 ? 0 : 1 + [n].map((m) => recHost(m - 1))[0]);
  assert(recHost(100) === 100, "host method re-entry reaches 100 frames in debug and 1000+ in release");

  // 4. Unbounded recursion on all three forms throws a catchable RangeError.
  assertRangeOverflow(() => {
    infFn(0);
  }, "unbounded script function");

  let infClosure: (n: number) => number = (_n) => 0;
  infClosure = (n: number): number => 1 + infClosure(n + 1);
  assertRangeOverflow(() => {
    infClosure(0);
  }, "unbounded closure");

  let infHost: (n: number) => number = (_n) => 0;
  infHost = (n: number): number => 1 + [n].map((m) => infHost(m + 1))[0];
  assertRangeOverflow(() => {
    infHost(0);
  }, "unbounded host method re-entry");

  // 5. Large-frame recursion still hits the soft RangeError instead of trapping.
  assertRangeOverflow(() => {
    recHeavyFrame(0);
  }, "heavy frame recursion");

  // 5b. Sequence expressions, rest-parameter vtable thunks, and object-literal
  // toString conversion overrides all unwind with catchable RangeError.
  assertRangeOverflow(() => {
    recSeqExpr(0);
  }, "sequence expression recursion");

  const baseRest: BaseRest = new SubRest();
  assertRangeOverflow(() => {
    baseRest.step(0);
  }, "vtable rest-parameter thunk recursion");

  assertRangeOverflow(() => {
    const _s = `${recursiveToString}`;
  }, "object literal toString override recursion");

  // 6. try/finally runs cleanup with a restored stack budget, and mismatched
  // typed catches rethrow to an enclosing RangeError handler.
  let finallyRan = false;
  let finallyDeepSum = 0;
  assertRangeOverflow(() => {
    try {
      infClosure(0);
    } finally {
      finallyRan = true;
      finallyDeepSum = recFn(5000);
    }
  }, "unbounded closure with finally");
  assert(finallyRan, "finally block ran during stack-overflow unwind");
  assert(finallyDeepSum === 5000, "finally block has restored stack budget");

  let caughtOuter = false;
  try {
    try {
      infFn(0);
    } catch (e: TypeError) {
      assert(false, "RangeError must not match typed catch (e: TypeError)");
    }
  } catch (e: RangeError) {
    caughtOuter = e.message === "Maximum call stack size exceeded";
  }
  assert(caughtOuter, "mismatched typed catch rethrows stack overflow to outer RangeError handler");

  // 7. Catching right at the limit inside the recursive function unwinds cleanly.
  const deepest = recTryInside(0);
  assert(deepest > 2000, "inner try/catch catches at deep recursion limit");

  // 8. After catching stack overflows, the full budget is restored and the run continues.
  assert(recFn(9000) === 9000, "script function reaches 9,000 frames after recovery");
  assert(recClosure(9000) === 9000, "recursive closure reaches 9,000 frames after recovery");
  assert(recHost(100) === 100, "host method re-entry recovers after overflow");
}
