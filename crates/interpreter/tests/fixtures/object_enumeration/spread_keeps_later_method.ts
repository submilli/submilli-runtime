// In a spread of two class instances, a later method replaces an earlier one
// of the same name, as the result's type says.

class Named {
    name(): string {
        return "named";
    }
}

class Numbered {
    name(): number {
        return 1;
    }
}

function main(): void {
    const numbered: { name(): number } = new Numbered();
    const named: { name(): string } = new Named();
    const both = { ...numbered, ...named };
    assert(both.name() === "named");
}
