// expect-error: Interface 'ConcreteOverride' incorrectly extends interface 'Identity'.
// expect-error: Interface 'BadBases' cannot simultaneously extend types 'Identity' and 'Concrete'.
// expect-error: Interface 'UnusedMismatch' cannot simultaneously extend types 'Unused' and 'Concrete'.
// expect-error: Interface 'BadRelationship' incorrectly extends interface 'Independent'.
// expect-help: incompatible inherited member `id`
// expect-error: Interface 'ConcreteFactory' incorrectly extends interface 'Factory'.
// expect-help: incompatible inherited member `read`
// expect-error: Property 'identity' of type '(arg0: $method0) => $method0' is not assignable to 'string' index type '(arg0: number) => string'.
interface Identity { [key: string]: unknown; id<T>(value: T): T; }
interface ConcreteOverride extends Identity { id(value: number): number; }
interface Concrete { id(value: number): number; }
interface BadBases extends Identity, Concrete {}
interface Unused { id<T>(value: number): number; }
interface UnusedMismatch extends Unused, Concrete {}
interface Factory { [key: string]: unknown; read<T>(): T; }
interface ConcreteFactory extends Factory { read<T>(): number; }
interface Independent { id<T, U>(value: T): U; }
interface BadRelationship extends Independent { id<T>(value: T): T; }
function main(): void {}
// expect-error: property `identity`
interface BadIndex { [key: string]: (value: number) => string; identity<T>(value: T): T; }
