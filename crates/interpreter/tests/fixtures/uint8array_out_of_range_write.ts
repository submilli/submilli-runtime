// SUB-2343: Out-of-range and non-integer indexed writes on a `Uint8Array` are
// ignored without throwing, matching JavaScript typed arrays.
let sideEffects: number = 0;

function nextValue(v: number): number {
  sideEffects = sideEffects + 1;
  return v;
}

function writeGeneric<T extends {}, K extends keyof T>(value: T, key: K, next: T[K]): void {
  value[key] = next;
}

// Reads a value as a plain `number`. In TypeScript, `assert(x === 1)` narrows `x`
// to `1`, so a later `assert(x === 2)` would not compile.
function current(value: number): number {
  return value;
}

function main(): void {
  const u = new Uint8Array(2);
  u[5] = 3;
  u[-1] = 4;
  u[1.5] = 5;
  u[NaN] = 6;
  u[Infinity] = 7;
  u[-Infinity] = 8;
  assert(u.length === 2 && u[0] === 0 && u[1] === 0, "invalid indices leave bytes unchanged");

  // Assignment expression still evaluates RHS and yields its value.
  const assigned = (u[5] = nextValue(99));
  assert(sideEffects === 1, "RHS runs even when index is out of range");
  assert(assigned === 99, "assignment expression yields RHS value");
  assert(u.length === 2 && u[0] === 0 && u[1] === 0, "array remains unchanged");

  // `-0` normalizes to index `0` in JavaScript.
  const negZero = -0;
  u[negZero] = 7;
  assert(u[0] === 7 && u[1] === 0, "-0 writes slot 0");

  // Zero-length Uint8Array ignores slot 0 write.
  const empty = new Uint8Array(0);
  empty[0] = 1;
  assert(empty.length === 0, "zero-length write ignored");

  // Dynamic writes via generic `o[k] = v` (`ObjectConstructor#setField`) follow
  // the same rules.
  writeGeneric(u, 5, 11);
  writeGeneric(u, -1, 12);
  writeGeneric(u, 1.5, 13);
  writeGeneric(u, NaN, 15);
  writeGeneric(u, Infinity, 16);
  assert(u[0] === 7 && current(u[1]) === 0, "dynamic out-of-range writes ignored");
  writeGeneric(u, 1, 258);
  assert(current(u[1]) === 2, "dynamic in-range write wraps modulo 256");

  // Non-number values written through a generic `o[k] = v` coerce via JS
  // ToNumber rather than failing to unbox a number struct.
  writeGeneric<Uint8Array, number | "toString">(u, 5, () => "hi");
  assert(u[0] === 7 && current(u[1]) === 2, "dynamic non-number out-of-range write ignored");
  writeGeneric<Uint8Array, number | "toString">(u, 1, () => "hi");
  assert(u[1] === 0, "dynamic non-number in-range write coerces NaN to 0");

  // Postfix update wraps within byte range and returns the previous value.
  u[0] = 255;
  assert(u[0]++ === 255 && u[0] === 0, "postfix increment wraps 255 to 0");
  assert(u[0]-- === 0 && u[0] === 255, "postfix decrement wraps 0 to 255");
}
