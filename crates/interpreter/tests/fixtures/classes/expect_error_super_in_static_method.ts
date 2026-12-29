// expect-error-count: 1
// expect-error: `super.method(...)` is not supported in a static member
// expect-help: name the parent class: `Parent.make(…)`
class Base { static make(): number { return 1; } }
class Derived extends Base { static other(): number { return super.make(); } }

function main(): void {}
