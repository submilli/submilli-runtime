enum Level { Low = 1, High }

// Mark the operands the test computes unconverted, in an operation typed
// `number` or `bigint`.
function num<T>(value: T): T { return value; }
function big<T>(value: T): T { return value; }

function all<T extends number>(a: T, b: T): string {
  return [
    num(a) + num(b), num(a) - num(b), num(a) * num(b), num(a) / num(b), num(a) % num(b), num(a) ** num(b),
  ].join();
}
function left<T extends number>(a: T, b: number): string {
  return [num(a) + b, num(a) - b, num(a) * b, num(a) / b, num(a) % b, num(a) ** b].join();
}
function right<T extends number>(a: number, b: T): string {
  return [a + num(b), a - num(b), a * num(b), a / num(b), a % num(b), a ** num(b)].join();
}
function allBig<T extends bigint>(a: T, b: T): string {
  return [
    big(a) + big(b), big(a) - big(b), big(a) * big(b), big(a) / big(b), big(a) % big(b), big(a) ** big(b),
  ].join();
}
function member<R extends { n: number }, K extends "n">(r: R, key: K): number {
  return num(r[key]) * num(r[key]) - 1;
}
function levels<T extends Level>(a: T, b: T): number { return num(a) + num(b); }
function used<T extends number>(a: T): string {
  const doubled = num(a) + num(a);
  let total = 1;
  total = total + num(a);
  return `${doubled} ${total} ${(num(a) - 0.5).toFixed(2)} ${num(a) + num(a) * num(a)}`;
}

function main(): string {
  return [
    all(7, 2),
    all(-7, 2),
    all(0.1, 0.2),
    all(0, 0),
    all(NaN, 1),
    all(1, Infinity),
    left(7, 2),
    right(7, 2),
    allBig<bigint>(7n, 2n),
    allBig<bigint>(-7n, 2n),
    member({ n: 3 }, "n"),
    levels(Level.Low, Level.High),
    used(3),
  ].join("|");
}
