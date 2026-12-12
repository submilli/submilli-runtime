import { readModuleValues, MemberHost } from "@test/mangle";

function main(): void {
    const [cs, modS, pctS, cm, modM, instM, modACm] = readModuleValues();
    assert(cs === 1, "C.s should stay distinct from a#C#static.s");
    assert(modS === 2, "a#C#static.s should be 2");
    assert(pctS === 3, "a%23C%23static.s should stay distinct from a#C#static.s");
    assert(cm === "C.m", "C.m() should stay distinct from a#C#static.m()");
    assert(modM === "mod.m", "a#C#static.m() should be mod.m");
    assert(instM === "C#m", "C.prototype.m() should stay distinct from a#C.m()");
    assert(modACm === "mod-aC.m", "a#C.m() should be mod-aC.m");

    const host = new MemberHost();
    assert(host["static#s"]() === 10, "instance method static#s should stay distinct from static s");
    assert(MemberHost.s() === 20, "static method s should be 20");
    assert(host["static%23s"]() === 30, "instance method static%23s should stay distinct");
    assert(MemberHost["a#b"]() === 40, "static method a#b should be 40");
    assert(MemberHost["a%23b"]() === 50, "static method a%23b should stay distinct from a#b");
}
