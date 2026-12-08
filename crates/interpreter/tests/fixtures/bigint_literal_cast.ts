// SUB-2464: Checked casts to bigint literal types verify both the runtime
// `$bigint` tag and the exact signed magnitude.
function expectTypeError(fn: () => void, label: string): void {
  let caught = false;
  try {
    fn();
  } catch (e: Error) {
    caught = e instanceof TypeError;
  }
  assert(caught, label);
}

function main(): void {
  const u5: unknown = 5n;
  const v5: 5n = u5 as 5n;
  assert(Number(v5) === 5, "matches positive small bigint literal");

  const u0: unknown = 0n;
  const v0: 0n = u0 as 0n;
  assert(v0 === 0n, "matches zero bigint literal");

  const uneg0: unknown = -0n;
  const vneg0: 0n = uneg0 as 0n;
  assert(vneg0 === 0n, "matches -0n as 0n");

  const uneg: unknown = -5n;
  const vneg: -5n = uneg as -5n;
  assert(vneg === -5n, "matches negative small bigint literal");

  const ubig: unknown = 100000000000000000000000000n;
  const vbig: 100000000000000000000000000n = ubig as 100000000000000000000000000n;
  assert(vbig === 100000000000000000000000000n, "matches multi-limb positive bigint literal");

  const unegbig: unknown = -100000000000000000000000000n;
  const vnegbig: -100000000000000000000000000n = unegbig as -100000000000000000000000000n;
  assert(vnegbig === -100000000000000000000000000n, "matches multi-limb negative bigint literal");

  const unionOk: unknown = 2n;
  const vu: 1n | 2n = unionOk as 1n | 2n;
  assert(vu === 2n, "matches union of bigint literals");

  const objOk: unknown = { tag: 5n };
  const vo = objOk as { tag: 5n };
  assert(vo.tag === 5n, "matches bigint literal inside object shape");

  expectTypeError(() => {
    const u: unknown = 6n;
    const _v = u as 5n;
  }, "wrong small bigint throws TypeError");

  expectTypeError(() => {
    const u: unknown = -5n;
    const _v = u as 5n;
  }, "wrong sign throws TypeError");

  expectTypeError(() => {
    const u: unknown = 5;
    const _v = u as 5n;
  }, "number does not match bigint literal");

  expectTypeError(() => {
    const u: unknown = null;
    const _v = u as 0n;
  }, "null does not match 0n");

  expectTypeError(() => {
    const u: unknown = 0n;
    const _v = u as 1n;
  }, "0n does not match 1n");

  expectTypeError(() => {
    const u: unknown = 100000000000000000000000001n;
    const _v = u as 100000000000000000000000000n;
  }, "multi-limb mismatch in low limb throws TypeError");

  expectTypeError(() => {
    const u: unknown = 200000000000000000000000000n;
    const _v = u as 100000000000000000000000000n;
  }, "multi-limb mismatch in high limb throws TypeError");

  expectTypeError(() => {
    const u: unknown = 1n;
    const _v = u as 100000000000000000000000000n;
  }, "limb-count mismatch throws TypeError");

  expectTypeError(() => {
    const u: unknown = { tag: 6n };
    const _v = u as { tag: 5n };
  }, "mismatched bigint literal field throws TypeError");
}
