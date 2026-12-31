function numbers(values: (number | undefined)[]): string {
  for (let value of values) {
    value = 5;
    const read = () => value;
    return String(read() ?? 4);
  }
  return "";
}

function booleans(values: (boolean | undefined)[]): string {
  for (let value of values) {
    value = true;
    const read = () => value;
    return String(read() ?? 4);
  }
  return "";
}

function strings(values: (string | undefined)[]): string {
  for (let value of values) {
    value = "5";
    const read = () => value;
    return String(read() ?? 4);
  }
  return "";
}

// The closures share the variable of their iteration, whichever writes it.
function collection(values: Set<string | undefined>): string {
  let out = "";
  for (let value of values) {
    const before = () => value;
    value = "n";
    const read = () => value;
    out += (before() ?? "u") + (read() ?? "u");
    value = undefined;
    out += read() ?? "u";
  }
  return out;
}

function perIteration(values: (number | null)[]): string {
  const reads: (() => number | null)[] = [];
  for (let value of values) {
    if (value !== null) { value++; }
    reads.push(() => value);
    value = value === null ? 0 : value;
  }
  return reads.map((read) => String(read())).join();
}

function destructured(values: [number | undefined, string][]): string {
  let out = "";
  for (let [n, s] of values) {
    n = 5;
    const read = () => n;
    out += String(read() ?? 4) + s;
  }
  return out;
}

function writtenByClosure(values: (number | undefined)[]): string {
  let out = "";
  for (let value of values) {
    const write = () => { value = 8; };
    value = 1;
    write();
    out += String(value);
  }
  return out;
}

function main(): void {
  assert(numbers([undefined]) === "5", "number");
  assert(booleans([undefined]) === "true", "boolean");
  assert(strings([undefined]) === "5", "string");
  assert(collection(new Set(["a", undefined])) === "nnunnu", "Set");
  assert(perIteration([1, null]) === "2,0", "a variable per iteration");
  assert(destructured([[undefined, "x"]]) === "5x", "destructured");
  assert(writtenByClosure([undefined, 2]) === "88", "written by a closure");
}
