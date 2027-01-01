// SUB-2466: checked casts of a regex match array to user interfaces that
// RegExpExecArray / RegExpMatchArray satisfy must validate the match carrier's
// own fields rather than requiring `groups` on the target interface.
interface Hit {
    index: number;
    input: string;
}

interface HasIndex {
    index: number;
    length: number;
}

interface MatchLike {
    index?: number;
    input?: string;
}

type BaseProps = {
    a: number;
};

interface SubFromAlias extends BaseProps {
    b: string;
}

interface PickedHit extends Pick<{ index: number; extra: boolean }, "index"> {
    input: string;
}

interface BaseTagged {
    tag(): string;
}

interface SubTagged extends BaseTagged {
    id: number;
}

interface Pair {
    a: number;
    b: string;
}

interface KeyOfBox<T> {
    key: keyof T;
}

function isHit(value: unknown): value is Hit {
    return typeof value === "object" && value !== null
        && "index" in value && typeof value.index === "number"
        && "input" in value && typeof value.input === "string";
}

function describeTagged(value: SubTagged | { label: string }): string {
    if ("tag" in value) {
        return value.tag();
    }
    return value.label;
}

function failsHit(value: unknown): boolean {
    try {
        const h = value as Hit;
        return h.index < 0;
    } catch (e: TypeError) {
        return true;
    }
}

function failsMatchLike(value: unknown): boolean {
    try {
        const m = value as MatchLike;
        return m.index === -1;
    } catch (e: TypeError) {
        return true;
    }
}

function main(): void {
    const u: unknown = /b/.exec("abc");
    const h = u as Hit;
    assert(h.index + h.input.length === 4, "Hit cast reads index and input");

    const hi = u as HasIndex;
    assert(hi.index === 1 && hi.length === 1, "HasIndex cast reads index and Array length");

    const ml = u as MatchLike;
    assert(ml.index === 1 && ml.input === "abc", "MatchLike cast accepts exec result");

    // Non-exec global match satisfies RegExpMatchArray (`MatchLike`) without exec metadata,
    // while `Hit` (requiring `index`/`input`) rejects it.
    const globalMatch: unknown = "abc".match(/b/g);
    const gm = globalMatch as MatchLike;
    assert(
        gm.index === undefined && gm.input === undefined,
        "MatchLike cast accepts global match without exec metadata",
    );
    assert(failsHit(globalMatch), "Hit rejects global match without index/input");
    assert(failsMatchLike([]), "MatchLike rejects empty array");
    assert(failsMatchLike(["b", 123]), "MatchLike rejects non-string array element");

    const named: unknown = /(?<letter>b)/.exec("abc");
    const nh = named as Hit;
    assert(nh.index === 1 && nh.input === "abc", "named-group match satisfies Hit");

    const plainObj: unknown = { index: 2, input: "xy" };
    const ph = plainObj as Hit;
    assert(ph.index + ph.input.length === 4, "plain object satisfies Hit");

    const plainArr: unknown = ["b"];
    assert(failsHit(plainArr), "plain array does not satisfy Hit");

    // Mutated match arrays fail the carrier invariant check.
    const badElem = /b/.exec("abc")!;
    const wide = badElem as unknown[];
    wide[0] = 123;
    assert(failsHit(badElem), "mutated element fails Hit cast");

    const truncated = /b/.exec("abc")!;
    truncated.pop();
    assert(failsHit(truncated), "truncated match fails Hit cast");

    const badGroups = /(?<letter>b)/.exec("abc")!;
    const groups = badGroups.groups! as Record<string, unknown>;
    groups["letter"] = 123;
    assert(failsHit(badGroups), "mutated named groups fail Hit cast");
    assert(failsMatchLike(badGroups), "mutated named groups fail MatchLike cast");

    // Unmatched optional capture group leaves `undefined` at index 1.
    const optCap: unknown = /(a)?b/.exec("b");
    const oh = optCap as Hit;
    assert(oh.index === 0 && oh.input === "b", "unmatched optional capture satisfies Hit");

    // Anonymous object literal cast (including weak-type positive/negative cases),
    // nullable union cast, Pick-extended interface, and type guard.
    const anon = u as { index: number; input: string };
    assert(anon.index === 1 && anon.input === "abc", "anonymous object literal cast works");
    const weakMatch = u as { index?: number };
    assert(weakMatch.index === 1, "weak object cast sharing regex member accepts regex match array");
    let weakRejected = false;
    try {
        const badWeak = u as { extra?: number };
        assert(badWeak.extra === 0, "unreachable");
    } catch (e: TypeError) {
        weakRejected = true;
    }
    assert(weakRejected, "unrelated weak object cast rejects regex match array");
    const someHit = u as Hit | null;
    assert(someHit !== null && someHit.index === 1, "nullable union cast accepts exec result");
    const nullHit = (null as unknown) as Hit | null;
    assert(nullHit === null, "nullable union cast accepts null");
    const picked = u as PickedHit;
    assert(picked.index === 1 && picked.input === "abc", "Pick-extended interface accepts exec result");
    assert(isHit(u), "type guard over Hit accepts exec result");

    // Interface extending an object type alias does not misroute to prelude#Object.
    const subVal: unknown = { a: 7, b: "ok" };
    const sub = subVal as SubFromAlias;
    assert(sub.a === 7 && sub.b === "ok", "interface extending object alias casts cleanly");
    let subRejected = false;
    try {
        const bad = ({ b: "only" } as unknown) as SubFromAlias;
        assert(bad.a < 0, "unreachable");
    } catch (e: TypeError) {
        subRejected = true;
    }
    assert(subRejected, "missing inherited field from object alias fails cast");

    // Interface extending another interface with a method narrows cleanly via inherited method.
    const taggedVal: SubTagged = { id: 3, tag: () => "hi" };
    assert(describeTagged(taggedVal) === "hi", "inherited interface method narrows in union");
    assert(describeTagged({ label: "plain" }) === "plain", "other union arm narrows cleanly");

    // Generic data-only interface with normalized type-operator field (`keyof T`) keeps
    // runtime validation of the normalized `Type::Object` shape instead of bypassing it.
    const okKey = ({ key: "a" } as unknown) as KeyOfBox<Pair>;
    assert(okKey.key === "a", "normalized keyof field cast accepts valid key");
    let badKeyRejected = false;
    try {
        const badKey = ({ key: 12345 } as unknown) as KeyOfBox<Pair>;
        assert(badKey.key === "a", "unreachable");
    } catch (e: TypeError) {
        badKeyRejected = true;
    }
    assert(badKeyRejected, "normalized keyof field cast rejects invalid value");
}
