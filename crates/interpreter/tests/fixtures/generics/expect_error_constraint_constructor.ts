// expect-error: Argument of type '"bad"' is not assignable to parameter of type 'number'.
class Box<T extends number> { constructor(value: T) {} }
function main(): void { new Box("bad"); }
