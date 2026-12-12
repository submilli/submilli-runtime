// SUB-2653: `Map` and `Set` carry default type arguments (`unknown`), so
// `class C extends Map {}` and `class D extends Set {}` typecheck and run.
class C extends Map {}
class D extends Set {}
class PartialMap extends Map<string> {}

function main(): void {
  const c = new C();
  c.set("a", 1);
  assert(c instanceof Map, "C instance is instanceof Map");
  assert(c instanceof C, "C instance is instanceof C");
  assert(c.size === 1, "C.size reflects inserted entry");
  assert(c.get("a") === 1, "C.get returns inserted value");

  const d = new D();
  d.add("x");
  assert(d instanceof Set, "D instance is instanceof Set");
  assert(d instanceof D, "D instance is instanceof D");
  assert(d.size === 1, "D.size reflects inserted value");
  assert(d.has("x"), "D.has finds inserted value");

  const pm = new PartialMap();
  pm.set("k", true);
  assert(pm.size === 1 && pm.get("k") === true, "partial type args fill trailing default");

  const bareMap: Map = new Map();
  bareMap.set(1, "one");
  const bareSet: Set = new Set();
  bareSet.add(42);
  assert(bareMap.size + bareSet.size === 2, "bare Map and Set annotations work");

  const partialNew = new Map<string>();
  partialNew.set("p", 123);
  assert(
    partialNew.size === 1 && partialNew.get("p") === 123,
    "new Map<string>() fills trailing default",
  );
}
