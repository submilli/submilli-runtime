// SUB-2694: TypeScript-aligned prelude signatures for predicate overloads,
// Array.from, Array.isArray, Array#flat default depth, Object.assign overloads,
// and Set#intersection.
function isString(x: unknown): x is string {
  return typeof x === "string";
}

function isBoolean(x: unknown): x is boolean {
  return typeof x === "boolean";
}

function isStrOrNum(x: unknown): x is string | number {
  return typeof x === "string" || typeof x === "number";
}

function main(): void {
  // Predicate overloads on filter / find / findLast / every with a wider guard
  // `(x: unknown) => x is string` (unannotated inference) and fallback to plain
  // predicate when S does not extend T.
  const mixed: (string | number)[] = ["a", 1, "b", 2];
  const strings = mixed.filter(isString);
  const firstFromFilter: string = strings[0];
  assert(firstFromFilter === "a" && strings.join(",") === "a,b");

  const firstStr = mixed.find(isString);
  const checkedFirst: string | undefined = firstStr;
  assert(checkedFirst === "a");
  const lastStr = mixed.findLast(isString);
  const checkedLast: string | undefined = lastStr;
  assert(checkedLast === "b");

  // Explicit <S> type argument, tuple & variadic-tuple receivers, and optional-chain predicate calls.
  const explicitFilter: string[] = mixed.filter<string>(isString);
  assert(explicitFilter.join(",") === "a,b");
  const pair: [string | number, string | number] = ["p", 7];
  const pairStrings: string[] = pair.filter(isString);
  assert(pairStrings.length === 1 && pairStrings[0] === "p");
  type Box = { unusedField: number };
  const tupleBoxes: [Box, Box] = [{ unusedField: 1 }, { unusedField: 2 }];
  const keptBoxes: Box[] = tupleBoxes.filter(() => true);
  assert(keptBoxes.length === 2);
  const maybeMixed: (string | number)[] | undefined = ["c", 3, "d"];
  const optFiltered: string[] | undefined = maybeMixed?.filter(isString);
  const optFirst: string | undefined = maybeMixed?.find(isString);
  const optLast: string | undefined = maybeMixed?.findLast(isString);
  assert(optFiltered !== undefined && optFiltered.join(",") === "c,d");
  assert(optFirst === "c" && optLast === "d");

  // Non-subtype guard falls back to the plain boolean-predicate overload.
  const fallbackFilter: (string | number)[] = mixed.filter(isBoolean);
  assert(fallbackFilter.length === 0);
  const fallbackFind: string | number | undefined = mixed.find(isBoolean);
  assert(fallbackFind === undefined);
  const fallbackFindLast: string | number | undefined = mixed.findLast(isBoolean);
  assert(fallbackFindLast === undefined);
  assert(!mixed.every(isBoolean));

  // When S extends T fails on `every`, the plain overload wins (no narrowing to `never`).
  const emptyMixed: (string | number)[] = [];
  if (emptyMixed.every(isBoolean)) {
    emptyMixed.push("ok");
  }
  assert(emptyMixed.length === 1 && emptyMixed[0] === "ok");
  const onlyStrings: string[] = ["x"];
  if (!onlyStrings.every(isStrOrNum)) {
    assert(onlyStrings.length >= 0);
  }

  // Readonly array and readonly|mutable union narrowed by `every` preserve readonly.
  const ro: readonly (string | number)[] = ["hello", "world"];
  if (ro.every(isString)) {
    const narrowRo: readonly string[] = ro;
    assert(narrowRo[0].length === 5);
  } else {
    assert(false);
  }
  const roOrMut: readonly (string | number)[] | (string | number)[] = ["hi"];
  if (roOrMut.every(isString)) {
    assert(roOrMut[0].length === 2);
  } else {
    assert(false);
  }

  // Array.from unmapped, mapped, undefined, union-with-undefined, array-like, string, explicit <T>.
  const s = new Set<string>(["x", "yy"]);
  const copied: string[] = Array.from(s);
  assert(copied.join(":") === "x:yy");
  const explicitUndef: string[] = Array.from(s, undefined);
  assert(explicitUndef.join(":") === "x:yy");
  const lengths: number[] = Array.from(s, (v) => v.length);
  assert(lengths[0] === 1 && lengths[1] === 2);
  const maybeFn: ((v: string) => number) | undefined = (v) => v.length;
  const either: (string | number)[] = Array.from(s, maybeFn);
  assert(either.length === 2);
  const absentFn: ((v: string) => number) | undefined = undefined;
  const untouched: (string | number)[] = Array.from(s, absentFn);
  assert(untouched.length === 2 && untouched[0] === "x");
  const fromLike: number[] = Array.from({ length: 3 }, (_, i) => i * 2);
  assert(fromLike.join(",") === "0,2,4");
  const fromChars: string[] = Array.from("abc");
  assert(fromChars.join("-") === "a-b-c");
  const explicitT: string[] = Array.from<string>(s);
  const explicitTU: number[] = Array.from<string, number>(s, (v) => v.length);
  assert(explicitT.length === 2 && explicitTU[1] === 2);

  // Array.isArray narrows unknown and unions cleanly.
  const u: unknown = [10, 20];
  if (Array.isArray(u)) {
    const items: unknown[] = u;
    assert(items.length === 2);
  } else {
    assert(false);
  }
  const unionVal: number[] | string = [3, 4];
  if (Array.isArray(unionVal)) {
    const nums: number[] = unionVal;
    assert(nums[0] + nums[1] === 7);
  } else {
    assert(false);
  }

  // Set#intersection returns Set<T & U>, simplifying unions and provably disjoint pairs
  // while preserving overlapping template literals.
  const sn = new Set<number>([1, 2]);
  const ss = new Set<string>(["1", "2"]);
  const disjoint = sn.intersection(ss);
  for (const v of disjoint) {
    const impossible: never = v;
    assert(impossible);
  }
  assert(disjoint.size === 0);

  const primUnionDisjoint = ss.intersection(new Set<number | boolean>([1, true]));
  for (const v of primUnionDisjoint) {
    const impossible: never = v;
    assert(impossible);
  }
  assert(primUnionDisjoint.size === 0);

  const primArrDisjoint = ss.intersection(new Set<number[]>([[1]]));
  for (const v of primArrDisjoint) {
    const impossible: never = v;
    assert(impossible);
  }
  assert(primArrDisjoint.size === 0);

  const primUnionOverlap: Set<string> = ss.intersection(new Set<string | number>(["1", 1]));
  assert(primUnionOverlap.size === 1 && primUnionOverlap.has("1"));

  const s1 = new Set<string | number>(["a", 1]);
  const s2 = new Set<string | boolean>(["a", true]);
  const overlap: Set<string> = s1.intersection(s2);
  assert(overlap.size === 1 && overlap.has("a"));

  const tplA = new Set<`a${string}`>(["ab"]);
  const tplB = new Set<`${string}b`>(["ab"]);
  const tplOverlap = tplA.intersection(tplB);
  assert(tplOverlap.size === 1);
  let foundTpl = "";
  for (const v of tplOverlap) {
    foundTpl = v;
  }
  assert(foundTpl === "ab");

  // Object.assign 1..5 argument overloads and spread arguments.
  const t1 = Object.assign({ a: 1 });
  assert((t1 as { a: number }).a === 1);
  const t2 = Object.assign({ a: 1 }, { b: "ok" });
  assert(t2.a === 1 && t2.b === "ok");
  const t3 = Object.assign({ a: 1 }, { b: "ok" }, { c: true });
  assert(t3.a === 1 && t3.b === "ok" && t3.c === true);
  const t4 = Object.assign({ a: 1 }, { b: "ok" }, { c: true }, { d: 4 });
  assert(t4.a === 1 && t4.b === "ok" && t4.c === true && t4.d === 4);
  const t5 = Object.assign({ a: 1 }, { b: 2 }, { c: 3 }, { d: 4 }, { e: 5 });
  assert((t5 as { e: number }).e === 5);
  const extras: { x: number }[] = [{ x: 10 }, { x: 20 }];
  const tSpread = Object.assign({ a: 1 }, ...extras);
  assert((tSpread as { x: number }).x === 20);
  const tUndef = Object.assign({ a: 1 }, undefined);
  assert(tUndef.a === 1);
  const tOpt1 = Object.assign?.({ a: 7 });
  assert((tOpt1 as { a: number }).a === 7);
  const tOptSpread = Object.assign?.({ a: 1 }, ...extras);
  assert((tOptSpread as { x: number }).x === 20);

  // Array#flat with default depth D = 1 and explicit depth 2.
  const nested: number[][] = [[1, 2], [3]];
  const flat1: number[] = nested.flat();
  assert(flat1.join(",") === "1,2,3");
  const deep: number[][][] = [[[1]], [[2, 3]]];
  const flat2: number[] = deep.flat(2);
  assert(flat2.join(",") === "1,2,3");
}
