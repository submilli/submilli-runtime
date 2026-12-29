// An error in an arrow's body doesn't hide that the arrow doesn't fit its slot.
// expect-error: Cannot find name 'bogus'.
// expect-error: Type '(arg0: number) => number' is not assignable to type 'number'.
// expect-error-count: 2
function main(): void {
  const n: number = (a: number) => {
    bogus();
    return a;
  };
}
