// expect-error: Property 'value' of type 'number' is not assignable to 'string' index type 'T'.
// expect-error: Interface 'Child' incorrectly extends interface 'Base<T>'.
// expect-error: Interface 'Different' cannot simultaneously extend types 'Base<T>' and 'Other<U>'.
// expect-error: Interface 'Narrow' incorrectly extends interface 'Base<T>'.
// expect-help: incompatible inherited member
// expect-help: incompatible inherited index signatures for key
// expect-error: Property 'value' of type 'U' is not assignable to 'string' index type 'T'.
interface Invalid<T> { [key: string]: T; value: number; }
type InvalidAlias<T> = { [key: string]: T; value: number };
interface Base<T> { [key: string]: T; value: T; }
interface Child<T> extends Base<T> { value: number; }
interface Other<U> { [key: string]: U; value: U; }
interface Different<T, U> extends Base<T>, Other<U> {}
interface Narrow<T> extends Base<T> { [key: string]: number; value: number; }
function main(): void {}
