// SUB-2459: `case null` and `case undefined` in a `switch` whose discriminant
// is an unboxed primitive (number, boolean, numeric enum, or narrowed local).
enum NumEnum {
  Zero = 0,
  One = 1,
}

enum StrEnum {
  A = "a",
  B = "b",
}

type NumAlias = number;

function switchNumber(x: number): number {
  switch (x) {
    case null:
      return 1;
    case undefined:
      return 2;
    case 1:
      return 10;
    default:
      return 20;
  }
}

function switchBoolean(b: boolean): number {
  switch (b) {
    case null:
      return 1;
    case undefined:
      return 2;
    case true:
      return 3;
    default:
      return 4;
  }
}

function switchEnum(e: NumEnum): number {
  switch (e) {
    case null:
      return 1;
    case undefined:
      return 2;
    case NumEnum.One:
      return 5;
    default:
      return 6;
  }
}

function switchNarrowedNumber(): number {
  let x: string | number | null = 2;
  switch (x) {
    case null:
      return 1;
    case undefined:
      return 2;
    case 2:
      return 3;
    default:
      return 4;
  }
}

function switchNarrowedBoolean(init: boolean): number {
  let b: boolean | null | undefined = init;
  switch (b) {
    case null:
      return 1;
    case undefined:
      return 2;
    case true:
      return 3;
    default:
      return 4;
  }
}

function switchStrEnum(e: StrEnum): number {
  switch (e) {
    case null:
      return 1;
    case undefined:
      return 2;
    case StrEnum.B:
      return 7;
    default:
      return 8;
  }
}

function switchNumAlias(x: NumAlias): number {
  switch (x) {
    case null:
      return 1;
    case undefined:
      return 2;
    case 0:
      return 9;
    default:
      return 10;
  }
}

function main(): void {
  assert(switchNumber(1) === 10, "number switch matches number");
  assert(switchNumber(9) === 20, "number switch hits default past null/undefined");
  assert(switchNumber(NaN) === 20, "NaN hits default past null/undefined");
  assert(switchNumber(-0) === 20, "-0 hits default past null/undefined");
  assert(switchBoolean(true) === 3, "boolean switch matches true");
  assert(switchBoolean(false) === 4, "boolean switch hits default past null/undefined");
  assert(switchEnum(NumEnum.One) === 5, "numeric enum matches member");
  assert(switchEnum(NumEnum.Zero) === 6, "numeric enum hits default past null/undefined");
  assert(switchStrEnum(StrEnum.B) === 7, "string enum matches member");
  assert(switchStrEnum(StrEnum.A) === 8, "string enum hits default past null/undefined");
  assert(switchNumAlias(-0) === 9, "aliased number matches -0 === 0");
  assert(switchNumAlias(NaN) === 10, "aliased NaN hits default");
  assert(switchNarrowedNumber() === 3, "narrowed number switch");
  assert(switchNarrowedBoolean(false) === 4, "narrowed boolean switch");
  assert(switchNarrowedBoolean(true) === 3, "narrowed boolean switch true");
}
