export class C {
    static s: number = 1;

    m(): string {
        return "C#m";
    }

    static m(): string {
        return "C.m";
    }
}
