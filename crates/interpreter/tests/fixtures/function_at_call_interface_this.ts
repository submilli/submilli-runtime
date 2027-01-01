// A function expression with a `this` parameter, held at a call-signature
// interface: each call binds its receiver.
interface NumUnary {
  (n: number): number;
}

class CounterHolder {
  base: number = 10;
  fn: NumUnary;
  optFn: NumUnary | undefined;
  constructor(fn: NumUnary) {
    this.fn = fn;
    this.optFn = fn;
  }
}

function main(): void {
  // Receiver (`this`) binding across member, optional-chain, element, and detached calls.
  const inspectThis: NumUnary = function (this: unknown, x: number): number {
    const self = this;
    if (self instanceof CounterHolder) {
      return self.base + x;
    }
    if (Array.isArray(self)) {
      return 100 + self.length + x;
    }
    return self === undefined ? -x : -999;
  };
  const holder = new CounterHolder(inspectThis);
  const getHolder = (present: boolean): CounterHolder | null => (present ? holder : null);
  const detached = holder.fn;
  const fnArray: NumUnary[] = [inspectThis];
  assert(holder.fn(5) === 15);
  assert(getHolder(true)?.fn(5) === 15 && getHolder(false)?.fn(5) === undefined);
  assert(holder.optFn?.(5) === 15);
  assert(fnArray[0]!(5) === 106);
  let detachedThrew = false;
  try {
    detached(5);
  } catch (e) {
    detachedThrew = e instanceof TypeError;
  }
  assert(detachedThrew);

  // Direct call on a closure expecting non-undefined `this` throws `TypeError`.
  const checksThis: BooleanConstructor = function (this: { ok: boolean }, _v: unknown): boolean {
    return this.ok;
  };
  let unboundThisThrew = false;
  try {
    checksThis(1);
  } catch (e) {
    unboundThisThrew = e instanceof TypeError;
  }
  assert(unboundThisThrew);
}
