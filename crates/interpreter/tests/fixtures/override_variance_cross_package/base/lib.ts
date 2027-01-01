export class Base { n: number = 0; pick(): string | number { return "base"; } get x(): number { return this.n; } set x(v: number) { this.n = v; } put(v: string): void { this.n = v.length; } }
