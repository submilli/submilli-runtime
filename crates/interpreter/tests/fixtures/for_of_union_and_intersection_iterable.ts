// SUB-2456: `for-of` over unions whose members share no iterator interface and
// bounded generic iterables/iterators (intersections are covered in
// `typed_value_codegen::sub_2456_for_of_intersection_and_erased_mapped_bounds`).
class RangeIter implements Iterable<number> {
  private max: number;
  constructor(max: number) {
    this.max = max;
  }
  iterator(): Iterator<number> {
    let i = 0;
    const max = this.max;
    return {
      next(): IteratorResult<number> {
        if (i < max) {
          const value = i;
          i += 1;
          return { done: false, value };
        }
        const done: IteratorResult<number> = { done: true, value: undefined };
        return done;
      },
    };
  }
}

function collectGeneric<T extends Set<number>>(xs: T): number {
  let sum = 0;
  for (const v of xs) sum += v;
  return sum;
}

function collectGenericUnion<T extends number[] | Set<number>>(xs: T): number {
  let sum = 0;
  for (const v of xs) sum += v;
  return sum;
}

function collectGenericIterator<T extends Iterator<number>>(it: T): number {
  let sum = 0;
  for (const v of it) sum += v;
  return sum;
}

function main(): void {
  // Union of array and Set.
  const pickNum = (n: number): number[] | Set<number> =>
    n > 0 ? [1, 2] : new Set([3, 4]);
  let out = "";
  for (const v of pickNum(1)) out += v;
  for (const v of pickNum(0)) out += v;
  assert(out === "1234", `number[] | Set<number>: ${out}`);

  // Union of string and string[] (now handled uniformly by Iterable#iterator).
  const pickStrOrArr = (n: number): string | string[] =>
    n > 0 ? "x😀" : ["y", "z"];
  let strOrArr: string[] = [];
  for (const ch of pickStrOrArr(1)) strOrArr.push(ch);
  for (const ch of pickStrOrArr(0)) strOrArr.push(ch);
  assert(strOrArr.join("|") === "x|😀|y|z", `string | string[]: ${strOrArr.join("|")}`);

  // Union of string and Set<string> (including astral code point).
  const pickStr = (n: number): string | Set<string> =>
    n > 0 ? "a😀" : new Set(["b", "c"]);
  let chars: string[] = [];
  for (const ch of pickStr(1)) chars.push(ch);
  for (const ch of pickStr(0)) chars.push(ch);
  assert(chars.join("|") === "a|😀|b|c", `string | Set<string>: ${chars.join("|")}`);

  // Union of Uint8Array and Set<number>.
  const pickBytes = (n: number): Uint8Array | Set<number> =>
    n > 0 ? new Uint8Array([5, 6]) : new Set([7, 8]);
  let bytesSum = 0;
  for (const b of pickBytes(1)) bytesSum += b;
  for (const b of pickBytes(0)) bytesSum += b;
  assert(bytesSum === 26, "Uint8Array | Set<number>");

  // Union of Map and array of tuples.
  const pickPairs = (n: number): Map<string, number> | [string, number][] =>
    n > 0 ? new Map([["a", 1], ["b", 2]]) : [["c", 3]];
  let pairs = "";
  for (const [k, v] of pickPairs(1)) pairs += `${k}${v}`;
  for (const [k, v] of pickPairs(0)) pairs += `${k}${v}`;
  assert(pairs === "a1b2c3", `Map | tuple[]: ${pairs}`);

  // Union of user class Iterable and array.
  const pickCustom = (n: number): RangeIter | number[] =>
    n > 0 ? new RangeIter(3) : [10, 20];
  let custom = 0;
  for (const v of pickCustom(1)) custom += v;
  for (const v of pickCustom(0)) custom += v;
  assert(custom === 33, "custom Iterable | number[]");

  // Early break inside union for-of.
  let broken = 0;
  for (const v of pickNum(0)) {
    broken += v;
    if (v === 3) break;
  }
  assert(broken === 3, "break inside union for-of");

  // Union of string and tuple.
  const pickStrOrTuple = (n: number): string | [number, string] =>
    n > 0 ? "ab" : [7, "z"];
  let strOrTuple: string[] = [];
  for (const x of pickStrOrTuple(1)) strOrTuple.push(String(x));
  for (const x of pickStrOrTuple(0)) strOrTuple.push(String(x));
  assert(strOrTuple.join("|") === "a|b|7|z", `string | tuple: ${strOrTuple.join("|")}`);

  // Bounded generic iterables and iterators.
  assert(collectGeneric(new Set([10, 20])) === 30, "generic T extends Set<number>");
  assert(collectGenericUnion([1, 2, 3]) === 6, "generic union array arm");
  assert(collectGenericUnion(new Set([4, 5])) === 9, "generic union Set arm");
  assert(collectGenericIterator(new RangeIter(4).iterator()) === 6, "generic T extends Iterator<number>");
}
