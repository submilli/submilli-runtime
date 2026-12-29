// expect-error: Interface 'BadOrder' cannot simultaneously extend types 'Wide' and 'Narrow'.
// expect-help: incompatible inherited index signatures for key
// expect-error: Index signature in type 'ReadonlyFirst' only permits reading.
// expect-error: Interface 'BadNested' cannot simultaneously extend types 'A' and 'B'.
// expect-error: Interface 'BadOverride' incorrectly extends interface 'StringField'.
// expect-help: incompatible inherited member
interface Wide { [key: string]: number | string; }
interface Narrow { [key: string]: number; }
interface BadOrder extends Wide, Narrow {}
interface ImmutableIndexBase { readonly [key: string]: number; }
interface Mutable { [key: string]: number; }
interface ReadonlyFirst extends ImmutableIndexBase, Mutable {}
interface A { [key: string]: unknown; data: ZNumber; }
interface B { [key: string]: unknown; data: ZString; }
interface BadNested extends A, B {}
interface ZNumber { value: number; }
interface ZString { value: string; }
interface NumberField { x: number; }
interface StringField { x: string; }
interface BadOverride extends NumberField, StringField { x: number; }
function main(): void {
  const readonly: ReadonlyFirst = {};
  readonly["other"] = 1;
}
