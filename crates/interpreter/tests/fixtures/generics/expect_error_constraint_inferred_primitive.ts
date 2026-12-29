// expect-error: Argument of type 'string' is not assignable to parameter of type '{ id: number }'.
function getId<T extends { id: number }>(value: T): number { return value.id; }
function main(): void { getId("x"); }
