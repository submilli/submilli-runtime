// A write a built-in object can't take throws a TypeError: a write naming a
// method of a `TextEncoder`, `TextDecoder`, `Map` or Temporal value, whose
// calls run through the class's vtable, which the write could not reach.
// `Object.assign` copies no class instance's methods onto a built-in, as in
// JavaScript, where they are prototype members.
interface LogField {
  log: (...values: unknown[]) => void;
}

interface EncodeField {
  encode: (s: string) => Uint8Array;
}

interface GetField {
  get: (key: string) => number | undefined;
}

interface CountField {
  count: number;
}

interface AddField {
  add: Temporal.PlainDate["add"];
}

interface DecodeField {
  decode: (bytes: Uint8Array) => string;
}

let replaced = 0;

class Encoder {
  encode(s: string): Uint8Array {
    replaced = replaced + 1;
    return new Uint8Array(0);
  }
}

class Getter {
  get(key: string): number | undefined {
    replaced = replaced + 1;
    return -1;
  }
}

class Counting extends TextEncoder {
  count: number = 0;
}

function refused(write: () => void): boolean {
  try {
    write();
  } catch (e) {
    return e instanceof TypeError;
  }
  return false;
}

function main(): void {
  const copy: LogField = { ...console };
  copy.log = (...values: unknown[]): void => {
    replaced = replaced + 1;
  };
  copy.log("x");
  assert(replaced === 1, "a copy of console is an ordinary object");
  replaced = 0;

  const encoder = new TextEncoder();
  const encodeView: EncodeField = encoder;
  assert(
    refused(() => {
      encodeView.encode = (s: string): Uint8Array => new Uint8Array(0);
    }),
    "a write over encode",
  );
  Object.assign(encoder, new Encoder());
  Object.assign(encoder, new TextEncoder());
  assert(
    encodeView.encode("ab").length === 2 && replaced === 0,
    "Object.assign copies no method onto an encoder",
  );

  const decodeView: DecodeField = new TextDecoder();
  assert(
    refused(() => {
      decodeView.decode = (bytes: Uint8Array): string => "";
    }),
    "a write over decode",
  );

  const counting = new Counting();
  const countingView: EncodeField = counting;
  assert(
    refused(() => {
      countingView.encode = (s: string): Uint8Array => new Uint8Array(0);
    }),
    "a write over a subclass's inherited encode",
  );
  const countView: CountField = counting;
  countView.count = 2;
  const viewCount: number = counting.count;
  assert(viewCount === 2, "a write through a view to a subclass's own field");
  Object.assign(counting, { count: 3 });
  assert(counting.count === 3, "a subclass's own field stays writable");

  const map = new Map<string, number>([["a", 1]]);
  Object.assign(map, new Map<string, number>());
  Object.assign(map, new Getter());
  const getView: GetField = map;
  assert(
    getView.get("a") === 1 && map.size === 1 && replaced === 0,
    "Object.assign copies no method onto a map",
  );

  const date = Temporal.PlainDate.from("2024-01-01");
  const addView: AddField = date;
  assert(
    refused(() => {
      addView.add = (): Temporal.PlainDate => date;
    }),
    "a write over a Temporal method",
  );
}
