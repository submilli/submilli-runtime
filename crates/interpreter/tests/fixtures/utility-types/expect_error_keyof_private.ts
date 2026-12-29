// expect-error: Type '"secret"' is not assignable to type '"balance" | "owner"'.
class Account { owner: string = "o"; private secret: number = 1; balance(): number { return this.secret; } }
function main(): void { const key: keyof Account = "secret"; }
