// SUB-2603: `toJson`, like `toString`, may take parameters that a caller can
// omit. `JSON.stringify` calls it without them.
class Money {
  constructor(readonly cents: number) {}

  toJson(digits: number = 2): string {
    return JSON.stringify((this.cents / 100).toFixed(digits));
  }
}

class Free extends Money {
  toJson(): string {
    return '"free"';
  }
}

function main(): void {
  const money = new Money(1250);
  assert(JSON.stringify(money) === '"12.50"', JSON.stringify(money));
  assert(money.toJson(1) === '"12.5"', money.toJson(1));
  const free: Money = new Free(0);
  assert(JSON.stringify([free]) === '["free"]', JSON.stringify([free]));
  assert(free.toJson(1) === '"free"', free.toJson(1));
}
