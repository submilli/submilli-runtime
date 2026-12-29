// expect-error: Type 'Consumer<number>' is not assignable to type 'Consumer<unknown>'.
type Consumer<T> = { use: (value: T) => void; next: Consumer<Consumer<T>> | null };
function widen(c: Consumer<number>): Consumer<unknown> { return c; }
function main(): void { const c: Consumer<number> = { use: (n: number): void => { console.log(n); }, next: null }; widen(c); }
