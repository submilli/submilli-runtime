// expect-error: Property 'byteLength' does not exist on type 'Uint8Array | string[]'.
function missing(value: string[] | Uint8Array): number {
  return value.byteLength;
}
function main(): void {}
