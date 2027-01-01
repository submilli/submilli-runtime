// A hybrid that `Object.assign` makes of a function fits an interface that
// declares a call signature and the properties, and stays callable there.
interface Tagged {
  (n: number): number;
  label: string;
}
interface WithMethod {
  m(n: number): number;
}
class Holder {
  n: number = 1;
  constructor(public t: Tagged) {}
}
function apply(f: (n: number) => number, v: number): number {
  return f(v);
}
function id<T>(x: T): T {
  return x;
}
function main(): void {
  const h = Object.assign((n: number): number => n + 1, { label: "x" });
  const label: string = h.label;
  const t: Tagged = h;
  assert(t(2) === 3 && t.label.length === 1);
  assert(apply(t, 3) === 4);
  const g: (n: number) => number = t;
  assert(g(5) === 6 && g.length === 1);
  assert(id(t)(6) === 7 && id(t).label === label);
  const all: Tagged[] = [t];
  assert(all[0]!(7) === 8);

  t.label = "y";
  assert(h.label === "y");

  // Containers, identity and method slots treat it as the function it is.
  assert(JSON.stringify(new Holder(t)) === '{"n":1}');
  const byFunction = new Map<Tagged, number>([[t, 1]]);
  assert(byFunction.get(t) === 1 && new Set<Tagged>([t, t]).size === 1);
  const methods: WithMethod = { m: t };
  assert(methods.m(1) === 2);
  const maybe: Tagged | undefined = label.length > 0 ? h : undefined;
  assert(maybe !== undefined && maybe(2) === 3);

  // Assigning onto an interface-typed hybrid keeps its members.
  const counted = Object.assign(t, { count: 3 });
  assert(counted.label === "y" && counted.count === 3 && counted(3) === 4);

  // Narrowing by `typeof` keeps it on the function side.
  const either: Tagged | string = t;
  if (typeof either === "function") {
    assert(either(10) === 11);
  } else {
    assert(false);
  }
}
