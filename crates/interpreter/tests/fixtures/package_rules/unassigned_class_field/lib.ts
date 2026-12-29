// expect-error: Property 'name' has no initializer and is not definitely assigned in the constructor.
// expect-error-count: 1
class Holder {
  name: string;
  constructor() {}
}
