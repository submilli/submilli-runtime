// expect-error: a definite assignment assertion (`name!: T`) is not supported
// expect-error: expected `:` and a type for the class field
// expect-help: `override` is read as the field's name
// expect-help: `accessor` is read as the field's name
// expect-error: Member 'untyped' implicitly has an 'any' type.
// tsc accepts all but the last, so the others keep Submilli's own wording.
class Assigned { x!: number; }
class Base { x: number = 1; }
class Derived extends Base { override x: number = 2; }
class Accessor { accessor z: number = 1; }
class Untyped { untyped; }

function main(): void {}
