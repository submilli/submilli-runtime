// expect-error: Argument of type 'number' is not assignable to parameter of type 'string | undefined'.
function main(): void {
  new RegExp("abc", 1);
}
