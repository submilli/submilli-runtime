// expect-error: Type '{ id: number }' is not assignable to type 'T'.
function unsound<T extends { id: number }>(value: T): T { return { id: 1 }; }
function main(): void {}
