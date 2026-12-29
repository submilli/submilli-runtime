// expect-error-count: 9
// expect-error: Identifier expected. 'public' is a reserved word in strict mode. Modules are automatically in strict mode.
// expect-error: Identifier expected. 'yield' is a reserved word in strict mode. Modules are automatically in strict mode.
// expect-error: Identifier expected. 'private' is a reserved word in strict mode. Modules are automatically in strict mode.
// expect-error: Identifier expected. 'static' is a reserved word in strict mode. Modules are automatically in strict mode.
// expect-error: Identifier expected. 'package' is a reserved word in strict mode. Modules are automatically in strict mode.
// expect-error: Identifier expected. 'protected' is a reserved word in strict mode. Modules are automatically in strict mode.
// Strict mode reserves these words, so they can't name a binding or a type.
class C {
  constructor(public: number) {}
}
class D {
  constructor(readonly public: number) {}
}
function f(private: number, yield: number): void {}
const static = 1;
function package(): void {}
class protected {}
const { private } = { private: 2 };
type F = (yield: number) => void;
function main(): void {}
