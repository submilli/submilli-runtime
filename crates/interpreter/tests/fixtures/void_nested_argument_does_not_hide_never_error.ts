// expect-error: `never` cannot be used as a type argument to `make` — use a value type
interface Sink<T> { emit(): T; }
function make<T>(): number { return 1; }
function main(): void { make<[Sink<void>, never]>(); }
