interface Named { name?: string; method(): number; }
class Empty implements Named { name?: string; method(): number { return 1; } }
class Absent { method(): number { return 1; } }
class Getter implements Named {
    calls: number = 0;
    get name(): string | undefined { this.calls++; return "name"; }
    set name(value: string | undefined) {}
    method(): number { return 1; }
}
function hasName(value: Named): boolean { return "name" in value; }
function hasNameOrAbsent(value: Named | Absent): boolean { return "name" in value; }
function hasUnknown(value: unknown): boolean { return typeof value === "object" && value !== null && "name" in value; }
function main(): void {
    assert(hasName(new Empty()), "declared optional class field counts as present");
    assert(!hasName({ method: (): number => 1 }), "undeclared optional interface field is absent");
    assert(!hasNameOrAbsent(new Absent()), "a class without the field is absent");
    const getter = new Getter();
    assert(hasName(getter), "accessor counts as present");
    assert(getter.calls === 0, "presence does not invoke getter");
    assert(hasUnknown(getter), "unknown accessor counts as present");
    assert(hasUnknown({name:null}), "required unknown null present");
    assert(!hasUnknown({}), "unknown absent field");
}
