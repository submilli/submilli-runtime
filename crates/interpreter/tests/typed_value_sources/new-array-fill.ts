// Each `newArray<T>(n)` call stands for a `new Array<T>(n)`; the test replaces
// it with a call of the prelude's `ArrayConstructor#withLength`.
function newArray<T>(length: number): T[] {
  return [];
}

let calls: string[] = [];

function traced<T>(name: string, value: T): T {
  calls.push(name);
  return value;
}

function thrown(run: () => unknown): string {
  calls = [];
  try {
    run();
    return "returned";
  } catch (e) {
    const name = e instanceof RangeError ? "RangeError" : "other";
    return name + ":" + (e as Error).message + ":" + calls.join();
  }
}

function filled<T>(length: number, value: T): T[] {
  return newArray<T>(length).fill(value);
}

function main(): string {
  const out: string[] = [];

  const counts = newArray<number>(12).fill(0);
  counts[3] += 1;
  out.push(JSON.stringify(counts));

  // One evaluation of the length, then one of the value.
  calls = [];
  const rows = newArray<number[]>(traced("n", 3)).fill(traced<number[]>("v", []));
  rows[0].push(7);
  out.push(calls.join() + ":" + JSON.stringify(rows) + ":" + (rows[0] === rows[2]));

  out.push(JSON.stringify(newArray<string>(0).fill("x")));
  out.push(JSON.stringify(newArray<string>(-0).fill("x")));
  out.push(JSON.stringify(newArray<boolean>(2).fill(true)));
  out.push(JSON.stringify(newArray<string | null>(2).fill(null)));
  out.push(String(newArray<number | undefined>(2).fill(undefined).length));
  out.push(JSON.stringify(filled(2, { a: 1 })));

  // An ordinary array: it grows, and no missing element shows.
  const grown = newArray<string>(2).fill("x");
  grown.push("y");
  out.push(grown.join() + ":" + grown.length + ":" + grown.includes("x"));
  out.push(newArray<number>(3).fill(2).map((x, i) => x * i).join());

  // An invalid length throws before the value is evaluated.
  for (const length of [-1, 1.5, 2 ** 32, NaN, Infinity, -Infinity]) {
    out.push(thrown(() => newArray<number>(traced("n", length)).fill(traced("v", 0))));
  }
  return out.join("|");
}
