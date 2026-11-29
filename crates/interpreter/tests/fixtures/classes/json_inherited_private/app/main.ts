import { Base } from "@test/json-base";
class Child extends Base { name: string = "child"; }
function main(): void {
  assert(JSON.stringify(new Child()) === '{"held":4,"name":"child","value":4}', "inherited private field is serialized while private getter stays omitted");
}
