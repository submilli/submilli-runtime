// expect-error: Type '{ length: number }' must have a '[Symbol.iterator]()' method that returns an iterator.
// expect-help: a spread element takes an array or another iterable
function main(): void {
  const values = [...{ length: 2 }];
}
