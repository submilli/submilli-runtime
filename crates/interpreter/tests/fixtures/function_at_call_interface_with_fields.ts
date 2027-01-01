// Interfaces that hold a call signature and fields, their own or a weak
// super-interface's: a function or an `Object.assign` hybrid held at one is
// called, its fields are read, and it passes wherever the super-interface does.
interface LabeledCallable {
  (n: number): number;
  label: string;
}

interface WeakMeta {
  tag?: string;
}

interface TaggedAction extends WeakMeta {
  (n: number): number;
}

interface WeakBox<T> {
  value?: T;
}

interface CallableWeakBox<T> extends WeakBox<T> {
  (v: T): T;
}

interface WeakNode {
  tag?: string;
  next?: WeakNode;
}

interface CallableNode extends WeakNode {
  (n: number): number;
}

class BaseWeakBox<T> {
  box: unknown = {};
}

class SubWeakBox<T> extends BaseWeakBox<T> {
  box: WeakBox<T> = {};
}

class BaseWeakNode {
  node: unknown = {};
}

class SubWeakNode extends BaseWeakNode {
  node: WeakNode = {};
}

type GrowingWeakChain<T> = {
  box: WeakBox<T>;
  next: GrowingWeakChain<T[]> | null;
};

class GrowingWeakParent {
  chain: unknown = null;
  reset(v: unknown): void {
    this.chain = v;
  }
}

class GrowingWeakChild extends GrowingWeakParent {
  chain: GrowingWeakChain<number> = { box: {}, next: null };
}

interface PairTaggedCallable<A, B> {
  (a: A, b: B): A;
  first: A;
  second: B;
}

type GrowingPairCallChain<UniquePairElem> = {
  pair: PairTaggedCallable<UniquePairElem, UniquePairElem>;
  next: GrowingPairCallChain<UniquePairElem[]> | null;
};

class GrowingPairParent {
  chain: unknown = null;
  reset(v: unknown): void {
    this.chain = v;
  }
}

class GrowingPairChild extends GrowingPairParent {
  chain: GrowingPairCallChain<number> | null = null;
}

class HeteroPairChild extends GrowingPairParent {
  chain: PairTaggedCallable<string, number> | null = null;
}

class BaseHolder {
  meta: unknown = {};
}

class SubHolder extends BaseHolder {
  meta: WeakMeta = {};
}

function main(): void {
  // Weak super-interface holding a function: typeof and JSON.stringify.
  const tagged: TaggedAction = (n) => n * 2;
  const taggedJson: string | undefined = JSON.stringify(tagged);
  assert(typeof tagged === "function" && taggedJson === undefined && tagged(6) === 12);

  // Spreading a hybrid yields only its properties.
  const labeledObj: LabeledCallable = Object.assign((n: number): number => n + 1, {
    label: "kept",
  });
  const spreadLabeled: { label: string } = { ...labeledObj };
  assert(spreadLabeled.label === "kept" && labeledObj(1) === 2);

  // Weak super-interface (`WeakMeta`) accepts function carriers across upcast `as`, checked `as`,
  // narrowed class fields, and `===` / `!==` comparisons.
  const rawTaggedFn = (n: number): number => n * 3;
  const taggedFromRaw: TaggedAction = rawTaggedFn;
  const upcastWeak = tagged as WeakMeta;
  const upcastFromRaw: WeakMeta = taggedFromRaw;
  assert(typeof upcastWeak === "function" && JSON.stringify(upcastWeak) === undefined);
  assert(upcastFromRaw === rawTaggedFn && rawTaggedFn === upcastFromRaw && upcastWeak !== rawTaggedFn);
  const weakAsFn = (tagged as unknown) as WeakMeta;
  assert(typeof weakAsFn === "function" && JSON.stringify(weakAsFn) === undefined);
  const sub = new SubHolder();
  const base: BaseHolder = sub;
  base.meta = tagged;
  assert(typeof sub.meta === "function" && JSON.stringify(sub.meta) === undefined);

  // Generic and recursive weak interfaces preserve `$Closure` carriers in generated validators.
  const fnWeakBox: CallableWeakBox<number> = (v: number): number => v + 1;
  const subWeakBox = new SubWeakBox<number>();
  const baseWeakBox: BaseWeakBox<number> = subWeakBox;
  baseWeakBox.box = fnWeakBox;
  const readWeakBox: WeakBox<number> = subWeakBox.box;
  assert(readWeakBox === fnWeakBox && typeof readWeakBox === "function");
  const nestedWeakBox = ({ box: fnWeakBox } as unknown) as { box: WeakBox<number> };
  assert(nestedWeakBox.box === fnWeakBox);

  const fnNode: CallableNode = (n: number): number => n * 2;
  const subWeakNode = new SubWeakNode();
  const baseWeakNode: BaseWeakNode = subWeakNode;
  baseWeakNode.node = { next: { next: fnNode } };
  const recWeakOk: WeakNode = subWeakNode.node;
  assert(recWeakOk.next?.next === fnNode);

  // Polymorphic recursive alias containing a weak interface with callable sub-interface values.
  const callableBox0: CallableWeakBox<number> = (v: number) => v + 1;
  const callableBox1: CallableWeakBox<number[]> = (vs: number[]) => vs;
  const callableBox2: CallableWeakBox<number[][]> = (vss: number[][]) => vss;
  const growingWeak = new GrowingWeakChild();
  growingWeak.reset({
    box: callableBox0,
    next: { box: callableBox1, next: { box: callableBox2, next: null } },
  });
  assert(
    typeof growingWeak.chain.box === "function" &&
      growingWeak.chain.next !== null &&
      typeof growingWeak.chain.next.box === "function" &&
      growingWeak.chain.next.next !== null &&
      typeof growingWeak.chain.next.next.box === "function",
  );

  // Repeated type-parameter instantiation inside a polymorphic recursive alias coexists
  // with distinct concrete instantiations of the same multi-parameter callable interface.
  const pairObj0: PairTaggedCallable<number, number> = Object.assign((a: number, _b: number): number => a, {
    first: 10,
    second: 20,
  });
  const pairObj1: PairTaggedCallable<number[], number[]> = Object.assign((a: number[], _b: number[]): number[] => a, {
    first: [1],
    second: [2],
  });
  const pairObj2: PairTaggedCallable<number[][], number[][]> = Object.assign((a: number[][], _b: number[][]): number[][] => a, {
    first: [[3]],
    second: [[4]],
  });
  const pairChild = new GrowingPairChild();
  pairChild.reset({
    pair: pairObj0,
    next: { pair: pairObj1, next: { pair: pairObj2, next: null } },
  });
  assert(
    pairChild.chain !== null &&
      pairChild.chain.next !== null &&
      pairChild.chain.next.next !== null &&
      pairChild.chain.next.next.pair([[9]], [[8]])[0]![0] === 9,
  );
  const heteroChild = new HeteroPairChild();
  heteroChild.reset(Object.assign((a: string, _b: number): string => a, { first: "ok", second: 42 }));
  assert(heteroChild.chain !== null && heteroChild.chain("hi", 1) === "hi");
  heteroChild.reset(
    Object.assign((a: string, _b: number): string => a, {
      first: "ok",
      second: "wrong-not-number",
    }),
  );
  let heteroPairCaught = false;
  try {
    const invalidPair = heteroChild.chain;
    assert(invalidPair === null || invalidPair("x", 1).length >= 0);
  } catch (e) {
    heteroPairCaught = e instanceof TypeError;
  }
  assert(heteroPairCaught);

  // A plain function at a prelude constructor interface with a static method.
  const BI: BigIntConstructor = (_v: bigint | boolean | number | string): bigint => 99n;
  assert(BI(1) === 99n && BI("2") === 99n && BigInt(1) === 1n);
}
