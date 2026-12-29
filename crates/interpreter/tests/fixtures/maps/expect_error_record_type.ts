// expect-error: Type 'Map<string, number>' is not assignable to type '{ [key: string]: number }'.

function main(): void {
  const results: Record<string, number> = new Map<string, number>();
}
