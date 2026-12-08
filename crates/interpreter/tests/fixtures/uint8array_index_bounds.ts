// A `Uint8Array` index out of range throws `MissingValueError` on a read,
// while an out-of-range write is ignored (matching JavaScript typed arrays).
function main(): void {
  const u = Uint8Array.alloc(2);

  let readMessage = "";
  try {
    const x: number = u[5];
    assert(false, "an out-of-range read should not return");
  } catch (e) {
    readMessage = e.message;
  }
  assert(readMessage === "index 5 is out of range for `u` (length 2); use `u[5] ?? …` or `u.at(5)`", "the read throws MissingValueError");

  u[9] = 3;
  assert(u.length === 2 && u[0] === 0 && u[1] === 0, "an out-of-range write is ignored");

  try {
    const y: number = u[5];
    assert(false, "unreachable");
  } catch (e: MissingValueError) {
    assert(e.name === "MissingValueError", "catchable by the MissingValueError class");
  }

  const arr: number[] = [1, 2];
  let arrayMessage = "";
  try {
    const z: number = arr[5];
    assert(false, "unreachable");
  } catch (e) {
    arrayMessage = e.message;
  }
  assert(arrayMessage === "index 5 is out of range for `arr` (length 2); use `arr[5] ?? …` or `arr.at(5)`", "same details as the Uint8Array path, with its own receiver name");

  u[0] = 7;
  u[1] = 255;
  assert(u[0] === 7, "in-range write then read");
  assert(u[1] === 255, "the last in-range slot is reachable");
  assert(u[u[0] - 7] === 7, "a nested index expression");

  // A zero-length array has no reachable slot at all.
  const empty = Uint8Array.alloc(0);
  let emptyRead = "";
  try {
    const z: number = empty[0];
    assert(false, "unreachable");
  } catch (e) {
    emptyRead = e.message;
  }
  assert(emptyRead === "index 0 is out of range for `empty` (length 0); use `empty[0] ?? …` or `empty.at(0)`", "slot 0 of an empty array is out of range");

  // Left-to-right evaluation still runs the index expression and the RHS even
  // when the index is out of range and the write is ignored.
  order = "";
  u[outOfRangeIndex()] = sideEffectingValue();
  assert(order === "iv", "index, then RHS, then no-op write");
}

let order: string = "";

function outOfRangeIndex(): number {
  order = order + "i";
  return 99;
}

function sideEffectingValue(): number {
  order = order + "v";
  return 3;
}
