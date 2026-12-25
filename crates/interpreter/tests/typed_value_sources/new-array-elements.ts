// Each `newArray(…)` call stands for a `new Array(…)`, and each
// `construct(C, …)` for a `new C(…)` of a `C` that holds `Array`; the test
// replaces them with constructs.
function newArray<T>(...items: T[]): T[] {
  return [];
}

function construct(C: typeof Array, ...items: unknown[]): unknown[] {
  return [];
}

function main(): string {
  const out: string[] = [];

  out.push(JSON.stringify(newArray(1, 2, 3)));
  out.push(JSON.stringify(newArray("a")));
  out.push(JSON.stringify(newArray<string>()));
  out.push(JSON.stringify(newArray<number | string>("a", 1)));
  out.push(JSON.stringify(newArray([7])));
  out.push(JSON.stringify(newArray(null)));
  out.push(String(newArray(undefined).length));
  out.push(JSON.stringify(newArray(true)));

  // An ordinary array, new each time.
  const grown = newArray("x", "y");
  grown.push("z");
  out.push(grown.join() + ":" + grown.length + ":" + Array.isArray(grown));

  // `Array` as a value.
  const C = Array;
  out.push(JSON.stringify(construct(C, 1, "b")));
  out.push(JSON.stringify(construct(C, "b")));
  out.push(JSON.stringify(construct(C)));

  // A single number is a length: 0 makes no hole.
  out.push(JSON.stringify(construct(C, 0)));
  for (const length of [-1, 1.5, NaN]) {
    try {
      out.push(String(construct(C, length).length));
    } catch (e) {
      out.push((e as Error).name + ":" + (e as Error).message);
    }
  }
  return out.join("|");
}
