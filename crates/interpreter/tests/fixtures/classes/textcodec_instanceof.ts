// `TextEncoder` and `TextDecoder` are classes, so `instanceof` tests them like
// any class: it narrows a union of the two, reads through `unknown`, and a
// subclass inherits their methods.
class TaggedEncoder extends TextEncoder {
  tag(): string {
    return "tagged";
  }
}

class LenientDecoder extends TextDecoder {
  constructor(readonly fallback: string) {
    super();
  }

  decodeOr(bytes: Uint8Array): string {
    return bytes.length === 0 ? this.fallback : this.decode(bytes);
  }
}

class CountingEncoder extends TextEncoder {
  calls: number = 0;

  encode(s: string): Uint8Array {
    this.calls = this.calls + 1;
    return super.encode(s.toUpperCase());
  }
}

class TrimmingDecoder extends TextDecoder {
  decode(bytes: Uint8Array): string {
    return super.decode(bytes).trim();
  }
}

function encodeWith(encoder: TextEncoder, text: string): Uint8Array {
  return encoder.encode(text);
}

function makeEncoder(codec: typeof TextEncoder): TextEncoder {
  return new codec();
}

function makeDecoder(codec: typeof TextDecoder): TextDecoder {
  return new codec();
}

function roundTrip(codec: TextEncoder | TextDecoder, text: string): string {
  if (codec instanceof TextEncoder) {
    return `bytes:${codec.encode(text).length}`;
  }
  return `text:${codec.decode(new TextEncoder().encode(text))}`;
}

function main(): void {
  const encoder = new TextEncoder();
  const decoder = new TextDecoder();
  assert(roundTrip(encoder, "hé") === "bytes:3", "narrows the union to the encoder");
  assert(roundTrip(decoder, "hé") === "text:hé", "narrows the union to the decoder");

  const values: unknown[] = [encoder, decoder, {}, "x", null, undefined, /x/];
  let encoders = 0;
  let decoders = 0;
  for (const value of values) {
    if (value instanceof TextEncoder) encoders = encoders + 1;
    if (value instanceof TextDecoder) decoders = decoders + 1;
  }
  assert(encoders === 1 && decoders === 1, "nothing else is an encoder or a decoder");

  const tagged = new TaggedEncoder();
  assert(tagged instanceof TaggedEncoder && tagged instanceof TextEncoder, "a subclass instance");
  assert(tagged.tag() === "tagged" && tagged.encode("ab").length === 2, "inherits encode");
  assert(roundTrip(tagged, "abc") === "bytes:3", "and narrows as an encoder");

  const lenient = new LenientDecoder("?");
  assert(lenient.decodeOr(new Uint8Array([0x68, 0x69])) === "hi", "inherits decode");
  assert(lenient.decodeOr(new Uint8Array(0)) === "?", "and its own method");
  assert(lenient instanceof TextDecoder && lenient.fallback === "?", "keeps its own field");

  const counting = new CountingEncoder();
  const upper = new TextDecoder().decode(encodeWith(counting, "ab"));
  const baseCalls: number = counting.calls;
  assert(upper === "AB" && baseCalls === 1, "an override runs through the base type");
  assert(roundTrip(counting, "abc") === "bytes:3" && counting.calls === 2, "and through the union");
  const trimming: TextDecoder = new TrimmingDecoder();
  assert(trimming.decode(encoder.encode("  x ")) === "x", "super.decode reaches the built-in");

  assert(makeEncoder(TextEncoder).encode("é").length === 2, "new through a TextEncoder value");
  assert(makeDecoder(TextDecoder) instanceof TextDecoder, "new through a TextDecoder value");

  assert(String(encoder) === "[object TextEncoder]", "String of an encoder");
  assert(String(decoder) === "[object TextDecoder]", "String of a decoder");
  assert(JSON.stringify(encoder) === "{}" && Object.keys(decoder).length === 0, "no own property shows");
  assert(encoder !== new TextEncoder(), "each construction is a new object");
}
