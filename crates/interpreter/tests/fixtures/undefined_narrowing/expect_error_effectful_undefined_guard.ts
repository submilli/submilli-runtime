// expect-error: Type 'undefined' is not assignable to type 'number'.
function read(box: { value: number | undefined }): number {
  if (box.value !== void (box.value = undefined)) {
    return box.value;
  }
  return 0;
}
function main(): void { read({ value: 1 }); }
