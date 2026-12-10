interface Value { a?: string | null }
class Holder { a?: string | null; }
class OptCause { cause?: unknown; }
class OptMethod { fn?(): number; }
class OrderBefore {
    seen: boolean = "a" in this;
    a?: number;
}
class OrderAfter {
    a?: number;
    seen: boolean = "a" in this;
}
class OptParam { constructor(public x?: number) {} }
function main(): void {
    const missing: Value = {};
    const present: { a?: string | null } = { a: null };
    assert(!("a" in missing), "missing key");
    assert("a" in present, "present null key");
    assert(JSON.stringify(present) === '{"a":null}', "serialize null");
    assert(JSON.stringify(missing) === '{}', "omit absent key");
    const spread: Value = { a: "old", ...present };
    assert(spread.a === null, "present null overwrites spread");
    missing.a = null;
    assert("a" in missing, "null assignment creates key");
    assert(JSON.stringify(missing) === '{"a":null}', "serialize assigned null");
    assert(Object.keys(missing).length === 1, "enumerate present null");
    assert(Object.hasOwn(missing, "a"), "has own null");
    assert(JSON.stringify(spread) === '{"a":null}', "serialize spread null");
    const blank: { a?: string | null } = {};
    const copied = { ...blank };
    copied.a = null;
    assert("a" in copied, "write spread null");
    assert(!("a" in blank), "spread presence is independent");
    const holder = new Holder();
    assert("a" in holder, "declared optional class field is present");
    assert(Object.hasOwn(holder, "a"), "has own declared class field");
    assert(Object.keys(holder).length === 1, "enumerate declared class field");
    assert(JSON.stringify(holder) === '{}', "undefined class field omitted from JSON");
    const holderView: Value = holder;
    const spreadHolder = { a: "old", ...holderView };
    assert("a" in spreadHolder && spreadHolder.a === undefined, "spread of uninitialized class field overwrites with undefined");
    const err = new Error("x", new OptCause());
    assert("cause" in err && Object.hasOwn(err, "cause") && err.cause === undefined, "ErrorOptions sees declared optional class field");
    assert(!("fn" in new OptMethod()), "bodyless optional method signature emits no property");
    assert(!new OrderBefore().seen, "uninitialized field not yet present before its declaration");
    assert("a" in new OrderBefore(), "uninitialized field present after construction");
    assert(new OrderAfter().seen, "uninitialized field present for later field initializers");
    const optParam = new OptParam();
    assert("x" in optParam && optParam.x === undefined, "omitted optional parameter property is present with undefined");
    holder.a = null;
    assert("a" in holder, "class write null");
    assert(JSON.stringify(holder) === '{"a":null}', "class null JSON");
    const untouched: Value = {};
    assert(Object.keys(untouched).length === 0, "enumerate absent");
    assert(!Object.hasOwn(untouched, "a"), "has own absent");
    assert(!("a" in untouched), "presence is per instance");
}
