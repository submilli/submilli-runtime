import { Point } from "@test/shapes2";

function main(): void {
  assert(Point.at(4).x === 4, "a static method builds the instance");
}
