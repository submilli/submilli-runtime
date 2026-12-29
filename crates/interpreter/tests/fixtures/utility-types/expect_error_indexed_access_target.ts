// A value fits `T["a"]` only where every instantiation's property holds it,
// and a write may not contradict a bound naming another type parameter or a
// `readonly` property (TS2322, TS2540).
// expect-error: Type 'number' is not assignable to type 'T["a"]'.
// expect-error: Type 'number' is not assignable to type 'U'.
// expect-error: Cannot assign to 'a' because it is a read-only property.
// expect-help: cannot assign to readonly property `a`
// expect-error: Cannot assign to 'r' because it is a read-only property.
// expect-help: cannot assign to readonly property `r`
// expect-error: Cannot assign to 'g' because it is a read-only property.
// expect-help: cannot assign to readonly property `g`
// expect-error: Property 'a' does not exist on type 'Pick<T, K> & Pick<{ a: number; b: string }, never>'.
// expect-error: Type 'undefined' is not assignable to type 'number'.
// expect-error: Type 'Partial<T>' is not assignable to type 'string | number | bigint | boolean | null | undefined'.
// expect-help: template substitution must be string
function read<T extends { a: number }>(value: T): T["a"] { return 5; }
function nested<U extends string | number, T extends { a: U }>(value: T): void { value["a"] = 5; }
function frozen<T extends { readonly a: number }>(value: T): void { value["a"] = 5; }
class C { readonly r: number = 1; get g(): number { return 1; } }
function classField<T extends C>(value: T): void { value["r"] = 5; }
function getter<T extends C>(value: T): void { value["g"] = 5; }
function picked<T extends { a: number; b: string }, K extends "a" | "b">(value: Pick<T, K>): number { return value.a; }
function required<T extends { a?: number }>(value: Required<T>): void { value["a"] = undefined; }
type Bad<T> = `p_${Partial<T>}`;
function main(): void {}
