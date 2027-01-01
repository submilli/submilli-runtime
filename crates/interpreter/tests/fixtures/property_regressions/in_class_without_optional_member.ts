// A class may leave out an optional field of the interface it implements, and
// `in` then doesn't find it on an instance held at the interface.
interface Named { name?: string; method(): number; }
class Absent implements Named { method(): number { return 1; } }
function hasName(value: Named): boolean { return "name" in value; }

function main(): void {
  assert(!hasName(new Absent()));
}
