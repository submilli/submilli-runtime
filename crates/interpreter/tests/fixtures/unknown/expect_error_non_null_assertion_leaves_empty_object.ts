// expect-error: Property 'length' does not exist on type '{}'.

function main(): void {
  const x: unknown = "hello";
  const n = x!.length;
}
