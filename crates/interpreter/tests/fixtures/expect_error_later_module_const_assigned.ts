// A later module-level `const` can't be assigned from a function above it.
// expect-error: Cannot assign to 'limit' because it is a constant.
// expect-error-count: 1
const reset = (): void => {
  limit = 2;
};
const limit = 1;
function main(): void {}
