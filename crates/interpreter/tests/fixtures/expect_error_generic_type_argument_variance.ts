// A sink whose function-typed property takes a `number` is not a sink of
// `string | number`: handed a string, its `put` would fail at run time. tsc
// rejects each assignment below, measuring each type parameter's variance.
// expect-error: Type 'Sink<number>' is not assignable to type 'Sink<number | string>'.
// expect-error: Type 'Both<number>' is not assignable to type 'Both<number | string>'.
// expect-error: Type 'Both<number>' is not assignable to type 'Both<1>'.
// expect-error: Type 'Logger<number>' is not assignable to type 'Logger<string>'.
// expect-error: Type 'Handler<number>' is not assignable to type 'Handler<number | string>'.
// expect-error-count: 5
class Sink<A> {
  constructor(public put: (a: A) => string) {}
}

class Both<T> {
  constructor(
    public v: T,
    public f: (x: T) => void,
  ) {}
}

class Logger<T> {
  log(x: T): void {}
}

interface Handler<A> {
  handle: (a: A) => string;
}

function main(): void {
  const sinkNum: Sink<number> = new Sink((n: number) => n.toFixed(1));
  const s: Sink<string | number> = sinkNum;
  const both: Both<number> = new Both<number>(1, (x: number) => {});
  const wider: Both<string | number> = both;
  const narrower: Both<1> = both;
  const logger: Logger<string> = new Logger<number>();
  const handler: Handler<number> = { handle: (n: number) => n.toFixed(1) };
  const h: Handler<string | number> = handler;
}
