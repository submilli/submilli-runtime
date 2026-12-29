// SUB-2102, SUB-2189: null and objects remain outside Number's accepted inputs.
// Their JavaScript conversions are an established Submilli deviation.
// expect-error-count: 2
// expect-error: Argument of type 'null' is not assignable to parameter of type 'number | bigint | string | boolean | undefined'.
// expect-error: Argument of type 'number[]' is not assignable to parameter of type 'number | bigint | string | boolean | undefined'.
function main(): void {
  console.log(Number(null), Number([1]));
}
