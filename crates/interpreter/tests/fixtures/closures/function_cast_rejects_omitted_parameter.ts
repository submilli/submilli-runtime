// A cast of an erased function to a function type with fewer parameters throws
// when an omitted parameter's type doesn't accept `undefined`.
type StrictTree = { next?: StrictTree };

function takesObj(a: number, _b: object): number {
  return a;
}

function takesEmpty(a: number, _b: {}): number {
  return a;
}

function takesStrictTree(s: number, _t: StrictTree): string {
  return `${s}`;
}

function main(): void {
  // `object` and `{}` do NOT accept `undefined`: erased cast to fewer params rejects.
  let rejectedObj = false;
  try {
    const uObj: unknown = takesObj;
    const _f = uObj as (a: number) => number;
  } catch (e: TypeError) {
    rejectedObj = e.message.includes("type mismatch");
  }
  assert(rejectedObj, "object param is not treated as accepting undefined");
  let rejectedEmpty = false;
  try {
    const uEmpty: unknown = takesEmpty;
    const _f = uEmpty as (a: number) => number;
  } catch (e: TypeError) {
    rejectedEmpty = e.message.includes("type mismatch");
  }
  assert(rejectedEmpty, "empty object param is not treated as accepting undefined");

  // A recursive type alias that excludes `undefined`.
  let rejectedStrictTree = false;
  try {
    const uTree: unknown = takesStrictTree;
    const _f = uTree as (s: number) => string;
  } catch (e: TypeError) {
    rejectedStrictTree = e.message.includes("type mismatch");
  }
  assert(rejectedStrictTree, "recursive alias without undefined rejects omission");
}
