import { Base } from "@test/base";
import { Child } from "@test/child";
interface Picker { pick(): string | number; }
function main(): void {
 const c = new Child();
 const b: Base = c;
 const i: Picker = c;
 c.x = null;
 const widened: number = c.n;
 assert(widened === -1, "imported widened setter");
 c.put(9);
 const mixed: number = c.n;
 assert(mixed === 9, "imported mixed parameter");
 b.put("abc");
 assert(c.n === 3, "imported base call");
 assert(c.pick() === 42, "direct narrow result");
 assert(b.pick() === 42, "base narrow result");
 assert(i.pick() === 42, "interface narrow result");
}
