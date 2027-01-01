interface Empty {}
interface Length { length: number }
function length(value: Length): number { return value.length; }
function truth(value: Empty): boolean { return !!value; }
interface HasX { x: number }
function required(value: HasX): number { return value && 1; }
function empty(): Empty { return 0; }
interface Zero<A> { toFixed?(digits?: number): string; a?: A }
function zero<A>(): Zero<A> { return 0; }
interface Sized { length?: number; label?: string }
function label(value: Sized): string | undefined { return value.label; }
function optionalLabel(value: Sized): string | undefined { return value?.label; }
function main(): void {
    assert(label("abc") === undefined);
    assert(optionalLabel("abc") === undefined);
    assert(required({ x: 1 }) === 1);
    assert(JSON.stringify(empty() && { a: 1 }) === "0");
    const value = zero<number>() && { a: 1 };
    assert(JSON.stringify(value) === "0");
    assert(value.a === undefined);
    assert(value?.a === undefined);
    const nested = zero<{ b: number }>() && { a: { b: 3 } };
    assert(nested.a?.b === undefined);
    assert(nested?.a?.b === undefined);
    const callable = zero<() => number>() && { a: (): number => 3 };
    assert(callable.a?.() === undefined);
    assert(callable?.a?.() === undefined);
    assert((empty() || 7) === 7);
    assert(!truth(0));
    assert(!truth(false));
    assert(!truth(""));
    assert(truth(1));
    assert(truth("x"));
    assert(truth({}));
    assert(length("") === 0);
    assert(length("abc") === 3);
    assert(length({ length: 7 }) === 7);
}
