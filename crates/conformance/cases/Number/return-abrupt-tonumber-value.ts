// test262: test/built-ins/Number/return-abrupt-tonumber-value.js
// The `new Number(obj)` arms are dropped: no primitive wrapper objects.

function main(): void {
  const obj1 = {
    valueOf(): number {
      throw new Error("valueOf");
    },
  };
  const obj2 = {
    toString(): string {
      throw new Error("toString");
    },
  };

  assertThrows((): void => {
    Number(obj1);
  }, "NewTarget is undefined, {}.valueOf");

  assertThrows((): void => {
    Number(obj2);
  }, "NewTarget is undefined, {}.toString");
}
