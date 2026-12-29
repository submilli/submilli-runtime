type Fields = { [key: string]: number };
type Point = { x: number; y: number };
type Name = string;
type Mixed = string | number | Fields;
type Rows = number[];
type Nullable<T> = T | null;
type Call = (n: number) => number;
type Count = number;
type Flag = boolean;
type Big = bigint;
type Bytes = Uint8Array;
class Box { n: number = 9; }
type Boxed = Box;

function fields(): Fields { return { a: 1, b: 2 }; }
function point(): Point { return { x: 1, y: 2 }; }
function name(): Name { return "ab"; }
function rows(): Rows { return [5, 6]; }
function maybe(present: boolean): Nullable<Fields> { return present ? { c: 3 } : null; }
function mixed(kind: number): Mixed {
    if (kind === 0) return "text";
    if (kind === 1) return 7;
    return { d: 4 };
}
function count(): Count { return 4; }
function flag(): Flag { return true; }
function big(): Big { return 4n; }
function bytes(): Bytes { return new Uint8Array([8]); }
function boxed(): Boxed { return new Box(); }
function call(): Nullable<Call> { return (n) => n + 1; }

function keys(value: Fields): string {
    let out = "";
    for (const key in value) out += key + value[key];
    return out;
}
function keysOfCall(): string {
    let out = "";
    for (const key in fields()) out += key;
    for (const key in point()) out += key;
    for (const key in rows()) out += key;
    for (const key in maybe(true)) out += key;
    for (const key in maybe(false)) out += key;
    return out;
}
function describe(value: Mixed): string {
    if (typeof value === "string") return "s" + value.length;
    if (typeof value === "number") return "n" + (value + 1);
    return "o" + Object.keys(value).join();
}
function describeName(value: Name): string {
    if (typeof value === "string") return value.toUpperCase();
    return "none";
}
function describeFields(value: Fields): string {
    if (typeof value === "object") return "o" + value["a"];
    return "none";
}
function describeCall(value: Nullable<Call>): string {
    if (typeof value === "function") return "f" + value(1);
    return "none";
}
function describeNull(value: Nullable<Fields>): string {
    if (value === null) return "null";
    return "v" + value["c"];
}

// A parameter's slot accepts any value. These bindings keep their alias's.
function locals(): string {
    const out: string[] = [];
    const f = fields();
    if (typeof f === "object") out.push("f" + f["a"]);
    const s = name();
    if (typeof s === "string") out.push(s.toUpperCase());
    let n = count();
    out.push(typeof n === "number" ? String(n + 1) : "none");
    n = 6;
    if (typeof n === "number") out.push(String(n + 1));
    n += 1;
    if (typeof n === "number" && n > 6) out.push(String(n));
    const b = flag();
    if (typeof b === "boolean") out.push(b ? "yes" : "no");
    const g = big();
    if (typeof g === "bigint") out.push(String(g + 1n));
    const r = rows();
    if (typeof r === "object") out.push(String(r.length));
    const u = bytes();
    if (typeof u === "object") out.push(String(u.length));
    const c = boxed();
    if (typeof c === "object") out.push(String(c.n));
    for (const key in c) out.push(key);
    for (const key in s) out.push(key);
    return out.join();
}

function main(): string {
    const local: Mixed = mixed(1);
    const size = typeof local === "number" ? local * 2 : 0;
    const held = mixed(0);
    const text = typeof held === "string" ? held.toUpperCase() : "";
    return [
        keys(fields()), keysOfCall(), describe(mixed(0)), describe(mixed(1)), describe(mixed(2)),
        describeName(name()), describeFields(fields()), describeCall(call()), describeCall(null),
        describeNull(maybe(true)), describeNull(maybe(false)), String(size), text, locals(),
    ].join("|");
}
