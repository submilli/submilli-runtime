// A function that returns a value of another type than its function type says,
// reached through a wider view or a cast: using the value throws a catchable
// `TypeError`, never traps.
interface NumUnary {
  (n: number): number;
}

interface Callable<T> {
  (): T;
}

class CallableBox<T> {
  fn: Callable<T>;
  optFn: Callable<T> | undefined;
  constructor(fn: Callable<T>) {
    this.fn = fn;
    this.optFn = fn;
  }
}

function main(): void {
  // Stale narrowed return through generic `Callable<T>`: throws catchable `TypeError`, never traps.
  const numBox = new CallableBox<number>(() => 123);
  assert(numBox.fn() + 1 === 124 && (numBox.optFn?.() ?? 0) + 1 === 124);
  const erasedBox: CallableBox<unknown> = numBox;
  erasedBox.fn = (): unknown => "corrupted";
  erasedBox.optFn = (): unknown => "corrupted";
  assert(Number.isNaN(numBox.fn() - 1) && Number.isNaN((numBox.optFn?.() ?? 0) - 1));
  let badReturnThrew = false;
  try {
    const _s: string = numBox.fn().toFixed(2);
  } catch (e) {
    badReturnThrew = e instanceof TypeError;
  }
  assert(badReturnThrew);
  let badOptReturnThrew = false;
  try {
    const _s: string | undefined = numBox.optFn?.().toFixed(2);
  } catch (e) {
    badOptReturnThrew = e instanceof TypeError;
  }
  assert(badOptReturnThrew);

  // Widened optional-chain step returning stale `null` into a host `InterfaceRef` (`TextEncoder`)
  // or into a non-optional call-signature step throws catchable `TypeError` instead of Wasm trapping.
  const encBox = new CallableBox<TextEncoder>(() => new TextEncoder());
  assert(encBox.optFn?.().encode("ok").length === 2);
  const erasedEncBox: CallableBox<unknown> = encBox;
  erasedEncBox.optFn = (): unknown => null;
  let badEncReturnThrew = false;
  try {
    const _bytes = encBox.optFn?.().encode("ok");
  } catch (e) {
    badEncReturnThrew = e instanceof TypeError;
  }
  assert(badEncReturnThrew);

  const rawChainHolder = { fn: (n: number): number => n + 1 };
  const pickChainHolder = (present: boolean): { fn: NumUnary } | null =>
    present ? rawChainHolder : null;
  assert(pickChainHolder(true)?.fn(4) === 5 && pickChainHolder(false)?.fn(4) === undefined);
  const erasedChainHolder: { fn: unknown } = rawChainHolder;
  erasedChainHolder.fn = null;
  let nullChainCallThrew = false;
  try {
    const _bad = pickChainHolder(true)?.fn(4);
  } catch (e) {
    nullChainCallThrew = e instanceof TypeError;
  }
  assert(nullChainCallThrew);

  // Widened prelude optional-chain method calls (`getNotArr()?.at(0)`,
  // `getStringArr()?.at(0)?.toFixed(1)`, `getNotArr()?.push(...new Set([10, 20]))`)
  // validate live return types.
  const getNotArr: () => number[] | undefined = (() => 123) as unknown as () =>
    | number[]
    | undefined;
  let widenedAtThrew = false;
  try {
    getNotArr()?.at(0);
  } catch (e) {
    widenedAtThrew = e instanceof TypeError;
  }
  assert(widenedAtThrew);

  const getStringArr: () => number[] | undefined = (() => ["bad"]) as unknown as () =>
    | number[]
    | undefined;
  let widenedAtToFixedThrew = false;
  try {
    getStringArr()?.at(0)?.toFixed(1);
  } catch (e) {
    widenedAtToFixedThrew = e instanceof TypeError;
  }
  assert(widenedAtToFixedThrew);

  let widenedPushSetThrew = false;
  try {
    getNotArr()?.push(...new Set([10, 20]));
  } catch (e) {
    widenedPushSetThrew = e instanceof TypeError;
  }
  assert(widenedPushSetThrew);
}
