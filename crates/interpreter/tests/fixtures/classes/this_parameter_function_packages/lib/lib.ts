export function reader(): () => number {
    return function(this: { value: number }): number { return this.value; };
}
