// expect-error: Argument of type '42' is not assignable to parameter of type 'string'.
interface Parent<T> { pick<U extends T>(value: U): U; }
interface Child extends Parent<string> {}
function bad(value: Child): void { value.pick(42); }
function main(): void {}
