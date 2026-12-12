import { Base } from "@test/json-base";
class Child extends Base { name: string = "child"; }
function main(): void {
  assert(JSON.stringify(new Child()) === '{"held":4,"name":"child"}', "inherited own data fields are serialized while prototype getters stay omitted");
}
