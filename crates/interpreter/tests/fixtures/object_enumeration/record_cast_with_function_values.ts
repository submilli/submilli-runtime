// A record check whose values may be functions takes a field that holds a
// function and skips the class's methods, inherited and private ones too.

class Base {
    label: number = 7;
    private secret(): number {
        return this.label;
    }
    reveal(): number {
        return this.secret();
    }
}

class Derived extends Base {
    x: number = 1;
    twice: (n: number) => number = (n) => n * 2;
    move(): void {
        this.x += 1;
    }
}

function main(): void {
    const record = new Derived() as unknown as Record<string, number | ((n: number) => number)>;
    assert(Object.values(record).length === 3);
}
