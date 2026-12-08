// SUB-2601: interface methods named `equals` or `hash` dispatch by name
// rather than hitting the universal `$VTable` string-dispatch path.
interface Eq {
    equals(o: string): boolean;
}

interface Hasher {
    hash(): number;
}

interface DateEq {
    equals(other: Temporal.PlainDate | string): boolean;
}

interface StdToString {
    toString(): string;
    toJson(): string;
}

interface Plain {
    x: number;
}

interface Equatable<T> {
    equals(other: T): boolean;
}

class FieldFnEq implements Eq {
    equals: (o: string) => boolean;
    constructor(target: string) {
        this.equals = (o: string) => o === target;
    }
}

class BoxEq implements Eq, Hasher {
    private readonly value: string;
    constructor(value: string) {
        this.value = value;
    }
    equals(o: string): boolean {
        return this.value === o;
    }
    hash(): number {
        return this.value.length * 10;
    }
}

function optEquals(e: Eq | null, s: string): boolean | undefined {
    return e?.equals(s);
}

class FieldToString {
    label: string;
    constructor(label: string) {
        this.label = label;
    }
    toString(): string {
        return this.label;
    }
}

function optPlainToString(value: Plain | null | undefined): string | undefined {
    return value?.toString?.();
}

function optStdToString(value: StdToString | null | undefined): string | undefined {
    return value?.toString?.();
}

function main(): void {
    const objEq: Eq = { equals: (o: string) => o === "a" };
    assert(objEq.equals("a") === true, "object literal equals match");
    assert(objEq.equals("b") === false, "object literal equals mismatch");

    const objHash: Hasher = { hash: () => 42 };
    assert(objHash.hash() === 42, "object literal hash");

    const cls = new BoxEq("hello");
    const clsEq: Eq = cls;
    const clsHash: Hasher = cls;
    assert(clsEq.equals("hello") === true, "class equals match");
    assert(clsEq.equals("world") === false, "class equals mismatch");
    assert(clsHash.hash() === 50, "class hash");

    const d: DateEq = Temporal.PlainDate.from("2026-01-02");
    assert(d.equals("2026-01-02") === true, "Temporal.PlainDate equals string match");
    assert(d.equals("2026-01-03") === false, "Temporal.PlainDate equals string mismatch");
    assert(
        d.equals(Temporal.PlainDate.from("2026-01-02")) === true,
        "Temporal.PlainDate equals instance match",
    );

    const stdStr: StdToString = { toString: () => "custom", toJson: () => "\"custom\"" };
    assert(stdStr.toString() === "custom", "standard toString still uses universal slot");
    assert(stdStr.toJson() === "\"custom\"", "standard toJson still uses universal slot");

    const plain: Plain = { x: 1 };
    assert(plain.toString() === "[object Object]", "undeclared interface toString still works");

    // Optional chaining over interface `equals`.
    assert(optEquals(objEq, "a") === true, "optional chain equals match");
    assert(optEquals(null, "a") === undefined, "optional chain equals on null");

    // Generic interface and union of class/interface instances.
    const genEq: Equatable<string> = cls;
    assert(genEq.equals("hello") === true, "generic Equatable equals");
    const unionEq: Equatable<string> | BoxEq = new BoxEq("z");
    assert(unionEq.equals("z") === true, "union interface/class equals");

    // Class storing `equals` as an own function field.
    const fieldEq: Eq = new FieldFnEq("own");
    assert(fieldEq.equals("own") === true, "class own-field equals match");
    assert(fieldEq.equals("no") === false, "class own-field equals mismatch");

    // Universal `toString` on interfaces stays on vtable slot 0 even when another
    // class's `toString` widens `Place::Method("toString")` or optional chaining
    // widens the return to `string | undefined`.
    const widened = new FieldToString("widened");
    assert(widened.toString() === "widened", "field-reading class toString works");
    assert(optPlainToString(plain) === "[object Object]", "optional chain plain interface toString works");
    assert(optPlainToString(null) === undefined, "optional chain plain interface toString on null");
    assert(optStdToString(stdStr) === "custom", "optional chain declared interface toString works");
    assert(optStdToString(null) === undefined, "optional chain declared interface toString on null");
}
