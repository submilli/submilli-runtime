// A function cast from `unknown` to an interface whose members are all optional
// passes, and its absent members read as `undefined`.
interface Sized { length?: number; label?: string }
function label(value: Sized): string | undefined { return value.label; }
function optionalLabel(value: Sized): string | undefined { return value?.label; }
function main(): void {
    const plainFunction: unknown = (n: number): number => n;
    assert(label(plainFunction as Sized) === undefined);
    assert(optionalLabel(plainFunction as Sized) === undefined);
}
