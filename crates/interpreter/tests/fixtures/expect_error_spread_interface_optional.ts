// expect-error: Type 'string | undefined' is not assignable to type 'string'.
interface Profile {
  name?: string;
}

function copy(profile: Profile): string {
  const result = { ...profile };
  return result.name;
}

function main(): void {}
