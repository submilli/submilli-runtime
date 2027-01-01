import { Tagged } from "@test/shapes3";

function main(): void {
  assert(new Tagged(5).tag() === "x=5", "a subclass from the class's module constructs");
}
