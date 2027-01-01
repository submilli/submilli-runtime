// `instanceof` narrows a caught error to a generic subclass, whose payload is
// then `unknown`.
class Wrapped<T> extends Error {
  payload: T;
  constructor(payload: T, message: string) {
    super(message);
    this.payload = payload;
  }
}

function main(): void {
  let seen = 0;
  try {
    throw new Wrapped(7, "bad");
  } catch (e) {
    if (e instanceof Wrapped) {
      const payload: unknown = e.payload;
      assert(payload === 7 && e.message === "bad", "fields of both classes");
      seen = seen + 1;
    }
  }
  assert(seen === 1, "the error is an instance");
}
