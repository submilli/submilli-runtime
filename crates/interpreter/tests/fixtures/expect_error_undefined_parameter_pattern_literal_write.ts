// expect-error: Type '"C"' is not assignable to type '"A" | "B"'.
function invalid({ kind }: { kind: "A" | "B" }): void {
  kind = "C";
}
function main(): void {}
