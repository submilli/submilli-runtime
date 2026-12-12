import { C } from "./a";
import { m as modACm } from "./a#C";
import { s as modS, m as modM } from "./a#C#static";
import { s as pctS } from "./a%23C%23static";

export function readModuleValues(): [number, number, number, string, string, string, string] {
    const inst = new C();
    return [C.s, modS, pctS, C.m(), modM(), inst.m(), modACm()];
}

export class MemberHost {
    "static#s"(): number {
        return 10;
    }

    static s(): number {
        return 20;
    }

    "static%23s"(): number {
        return 30;
    }

    static "a#b"(): number {
        return 40;
    }

    static "a%23b"(): number {
        return 50;
    }
}
