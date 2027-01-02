class NotFound extends TypeError {
    constructor(key: string) {
        super(`no ${key}`, { cause: key });
    }
}

function fail(): never {
    throw new Error("x");
}

function main(): string {
    const lines: string[] = [];
    try {
        fail();
    } catch (e) {
        lines.push(`${e.name}:${e.message}:${String(e instanceof Error)}:${String(e instanceof TypeError)}`);
    }
    const inner = new Error("inner");
    const outer = new Error("outer", { cause: inner });
    lines.push(`${String(outer.cause === inner)}:${String("cause" in outer)}:${String("cause" in inner)}`);
    const empty = new Error();
    lines.push(`[${empty.message}]:${empty.name}`);
    const all: Error[] = [
        new TypeError("t"),
        new RangeError("r", { cause: 1 }),
        new SyntaxError("s"),
        new ReferenceError("f"),
        new URIError("u"),
    ];
    lines.push(all.map((e) => `${String(e)}:${String(e.cause)}`).join(","));
    lines.push(
        `${String(all[0] instanceof TypeError)}:${String(all[1] instanceof RangeError)}:${String(all[1] instanceof TypeError)}:${String(Error.isError(all[2]))}`,
    );
    const own = new NotFound("key");
    lines.push(`${own.message}:${String(own.cause)}:${own.name}:${String(own instanceof TypeError)}`);
    return lines.join("|");
}
