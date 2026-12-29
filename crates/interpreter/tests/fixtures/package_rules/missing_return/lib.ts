// expect-error: Function lacks ending return statement and return type does not include 'undefined'.
// expect-help: function `pick` does not return a value on all paths
// expect-error-count: 1
function pick(flag: boolean): number {
  if (flag) {
    return 1;
  }
}
