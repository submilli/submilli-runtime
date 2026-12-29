// expect-error: Interface 'BadTypes' cannot simultaneously extend types 'A' and 'B'.
// expect-error: Interface 'BadReadonly' cannot simultaneously extend types 'Mutable' and 'Immutable'.
// expect-error: Interface 'BadReverse' cannot simultaneously extend types 'Immutable' and 'Mutable'.
// expect-error: Interface 'BadKinds' cannot simultaneously extend types 'MethodBase' and 'ScalarBase'.
// expect-error: Interface 'BadOverride' incorrectly extends interface 'MethodBase'.
// expect-help: incompatible inherited member
interface A { [key: string]: number; x: 1; }
interface B { [key: string]: number; x: number; }
interface BadTypes extends A, B {}
interface Mutable { [key: string]: number; x: number; }
interface Immutable { [key: string]: number; readonly x: number; }
interface BadReadonly extends Mutable, Immutable {}
interface BadReverse extends Immutable, Mutable {}
interface MethodBase { [key: string]: unknown; read(): number; }
interface ScalarBase { [key: string]: unknown; read: number; }
interface BadKinds extends MethodBase, ScalarBase {}
interface BadOverride extends MethodBase { read: number; }
function main(): void {}
