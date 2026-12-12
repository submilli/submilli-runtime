# TypeScript conformance

Tests from TypeScript's own conformance suite, ported to Submilli. Each case is
checked against what `tsc` says about it: the type it infers at every expression,
and the errors it reports. Run with:

```sh
SUBMILLI_TEST_NIGHTLY_ONLY=1 cargo test -p conformance --test typescript
```

PR CI runs it on every pull request; the nightly workflow also runs it on main.

This is the second half of the conformance crate. The test262 cases next door check
runtime behavior against the ECMAScript standard; these check the typechecker against
TypeScript.

## Layout

Each case is four files with the same base name:

| File | What it is |
|:-----|:-----------|
| `<case>.ts` | The upstream test, ported (see below). The directory mirrors `tests/cases/conformance/` in the TypeScript repository. |
| `<case>.types` | The type `tsc` infers at each expression and binding, line by line, in the format of TypeScript's own `.types` baselines. Generated. |
| `<case>.errors.txt` | The errors `tsc` reports, one per line. Generated, and absent when `tsc` reports none. |
| `<case>.divergences` | Every place we disagree with `tsc`. Written by the test, and committed. |
| `<case>.triage` | Why each divergence is expected (see [Explaining divergences](#explaining-divergences)). Written by hand, and absent while none is explained. |

Beside the cases are `unexplained.txt`, the divergences not yet explained, and
`EXCLUDED.md`, every upstream case in the directories the suite ports from that
isn't in it, and why. `written/` holds the few cases written for Submilli, where no
upstream case checks a form of a feature (see [Adapted and written
cases](#adapted-and-written-cases)).

The cases come from the TypeScript repository at
`5848bc5157b22ff7f4e3369f4645a514a433b15f`, and remain under TypeScript's Apache 2.0
license; see `../TYPESCRIPT-LICENSE`.

Most upstream cases use something we don't support somewhere, so the port prunes the
statements that do and keeps the rest (see [Pruning](#pruning)). A case is in the
suite when:

- it is about something we support. `typescript-baselines/port-suite.cjs` lists the
  directories about a feature we exclude or haven't built, such as `types/any` or
  `types/intersection`, and the case names about one elsewhere, such as index
  signatures, each with the feature;
- it is TypeScript, not JavaScript, and each of its files is a module we can check
  (see [Multi-file cases](#multi-file-cases));
- the port leaves it checking the same thing: once pruned, `tsc` reports no error
  on it the upstream baseline lacks (such as a redeclaration from `var` becoming
  `let`, or one from making a `@strict: false` case strict), other than for a class
  field with no initializer. Pruning takes out the statements holding such errors;
  a case is left out when one is outside every statement;
- it isn't a copy of another case after the mechanical port;
- when pruning cut something, it kept at least a third of the case's code lines, and
  at least five, not counting the values the port supplies; and
- it still checks something: `tsc` types compared, plus lines `tsc` rejects other
  than for a class field with no initializer (an error only because the port makes
  every case strict). A case pruning cut something from must check at least five
  such things, since what is left of one checking less is mostly the scaffolding of
  what was cut. A case pruning cut nothing from checks what upstream wrote it to,
  however little.

The cases ported before pruning existed are whole. Some of them reject a line where
Submilli differs from TypeScript by design (an array literal's elements must share
one type, for instance).

Every upstream case that fails one of these is in `EXCLUDED.md`, with one of these
reasons and a detail:

| Reason | Detail |
|:-------|:-------|
| not supported | The feature, for a listed directory or name, for JavaScript, or for a kind of file we can't check. For a case pruning cut too much of, our first error that lacked support and the code it was on. |
| the port changes what it checks | The errors `tsc` reports on the port and not upstream: those pruning couldn't take out, or, for a case pruning cut too much of with nothing we lack, those it took out. |
| duplicate | The case it is a copy of. |
| checks too little | How many things it checks, when pruning cut nothing. |
| porter failure | What went wrong. A bug in the porter, to fix. |

`port-suite.cjs` writes the file on every run, so it always covers every upstream
conformance case. Declaration files (`.d.ts`) aren't cases, and `.tsx` files aren't
read.

## Multi-file cases

An upstream case can hold several files, each starting at a `// @filename: <name>`
line. The port keeps such a case as one `.ts` file, so its baselines, `.divergences`
and `.triage` look like any other case's and name lines of the case.

`typescript-baselines/case-files.cjs` and `tests/support/case_files.rs` split a case
with two or more such lines the same way: each file is the whole case with every
line of the other files blanked to spaces, and lines before the first `@filename`
belong to the first file. A position in any file is then the same position in the
case, for `tsc` and for us. `tsc` checks the files as one program, with the case's
`@module` (its first value, or ESNext), since some module kinds reject `export =`
and `import x = require()` where others take them. We check them as the modules of one
package, the last file being its root, so each is checked whether or not another
imports it. A package can't declare `main`, so the port appends none.

A case is left out as not supported when:

- it is JavaScript: `@allowJs` or `@checkJs`, or a `.js`, `.jsx`, `.mjs` or `.cjs`
  file;
- a file is a declaration file (`.d.ts`), JSX (`.tsx`), JSON, `.mts` or `.cts`, or
  under `node_modules`;
- two files have one name, which upstream checks as two files; or
- its files share the global scope: a file with no `import` or `export` is a
  script, whose declarations every file sees, while each of our modules sees only
  what it imports. Such a case is left out when a file uses what another script
  declares, or two scripts declare the same name.

Upstream's multi-file cases are mostly about the module system, such as default
exports, `export =` and namespaces. Pruning removes what we don't support, as in
any case, and a case left checking too little is left out.

## What the test checks

The runner typechecks each case, pairs each `tsc` entry with our expression or binding
of the same source text on the same line, and compares the two types. It then compares
error lines: a line where `tsc` reports an error none of ours agrees with, and a line
where we report an error `tsc` doesn't share. Ours agrees with an error `tsc` reports
on the same line unless ours lacks support (a lexer/parser error or one naming a
feature we lack, judged from the diagnostic itself), or unless ours reports
`tsc`'s exact message. When `tsc` reports a syntax error in a case, semantic
`tsc` errors are not expected, since a script with a syntax error produces no
typed tree. `tests/support/case_errors.rs` has the lists, including errors that
name a feature we may lack, such as `unknown type`: those agree like type errors.
A type that is error recovery isn't compared: ours holding `<error>` on a line
where we report an error, which is recorded already, or matching `tsc`'s `any`
recovery in a program with `tsc` errors, and `tsc`'s `any` on a line where the
two errors agree. The result is written as the case's `.divergences`.

Parameter probes use the authored declaration type and the semantic type of body
reads. Synthetic incoming-argument loads and identity copies that establish runtime
initialization are excluded; real defaults and destructured bindings remain
eligible for comparison.

The test fails when a case's divergences differ from its committed `.divergences`, in
either direction. A newly fixed divergence fails it as surely as a new one, so every
change shows up in review. When the change is intended, rewrite the files and commit
them:

```sh
UPDATE_TYPESCRIPT_EXPECTED=1 SUBMILLI_TEST_NIGHTLY_ONLY=1 cargo test -p conformance --test typescript
```

`CONFORMANCE_FILTER=<path substring>` limits the run to matching cases.
`TYPESCRIPT_CASES=<absolute file>` selects exact `.ts` paths relative to this
directory; blank lines and `#` comments are ignored. Missing paths fail.
`TYPESCRIPT_CHECKS_OUT=<file>` writes every check the run makes, one per line, for
`coverage.cjs`.

The test also fails when a divergence isn't explained; see below.

The test also fails when a case has no `.types` file, since nothing would be compared,
and when a baseline, `.divergences` or `.triage` file has no case beside it. Update
mode removes such leftovers, except a `.triage`, which is written by hand.

### Explaining divergences

Every divergence needs a reason: a bug we have filed, a difference by design, or an
artifact of how the case was ported. A case's `.triage` gives it, one entry per line
of the case, for one kind of divergence on it:

```text
line 12 type: by-design spec §Excluded-Features there is no `any`, so an unannotated `let x = []` is `never[]`, where tsc makes it an evolving `any[]`
line 14, 17 missed: bug SUB-1358 `readonly` is accepted on a method
line 30 missed: artifact pruning removed the assignment that narrowed `x`
```

The kinds are `type`, a type we infer differently; `missed`, an error `tsc` reports
that none of ours agrees with; and `extra`, an error of ours that none of `tsc`'s
agrees with. The reason starts `bug SUB-<n>`, `by-design spec §<section>`, or
`artifact` followed by a note.

When a line diverges for more than one reason, the entry names each, joined by
`; also `:

```text
line 47 type: bug SUB-1204 a literal widens to its base type where tsc keeps the literal type; also by-design spec §1.6 …
```

So a reason itself never contains `; also `. Reuse the wording other entries give
the same issue or spec rule, with anything particular to the line in parentheses
after it, so that searching for it finds every line. A `bug SUB-1196 (<item>)`
reason names the item of that checklist issue it waits on.

The divergences not yet explained are listed in `unexplained.txt`, one
`<case> <line> <kind>` per line. The test fails when:

- a divergence is neither explained nor listed;
- an explanation names a line and kind that no longer diverges; or
- `unexplained.txt` lists a divergence that no longer diverges, or is now explained.

So the list can only shrink. Update mode drops what it lists that no longer applies,
and never adds to it: a compiler change that makes a new divergence needs an
explanation. It doesn't edit `.triage` files either: a stale explanation still
fails, and is removed by hand. The one exception is a case `port-suite.cjs` has just ported, whose
divergences it lists, through `TYPESCRIPT_PORTED_CASES=<file of case paths>`.

### How types are compared

`tsc` and we print some types differently, so `tsc`'s `.types` text and our
contract `Type` are both lowered into a canonical `ComparableType` and compared
as types rather than as formatted text:

- Union and intersection members and object fields are sorted; object property
  keys compare by unquoted name (`{ 0: number }` matches `{ "0": number }`),
  and bound type parameters are alpha-renamed by position.
- Parameter names are dropped: `tsc` prints `(value: number) => string`, we print
  `(arg0: number) => string`.
- Tuple element labels are dropped: `tsc` prints `[x: number, y: number]`, we print
  `[number, number]`. Labels are documentation and do not change the type.
- A method signature `m(): R` reads as the field `m: () => R`.
- `tsc`'s `Uint8Array<ArrayBuffer>` and `Uint8Array<ArrayBufferLike>` read as
  `Uint8Array`: the argument names the buffer behind the array, which ours has no
  choice of.
- `Record<string, V>` and `Record<number, V>` read as `{ [key: string]: V }`
  and `{ [key: number]: V }`; other `Record<K, V>` read as `{ [P in K]: V }`.
- `tsc`'s `ArrayIterator<T>` reads as our `Iterator<T>`.
- Optional properties discard a redundant undefined union member under Submilli's
  fixed strict options (`exactOptionalPropertyTypes` and `noUncheckedIndexedAccess`
  are off): `a?: T | undefined` is `a?: T`. An undefined-only optional field
  remains present in the type; `{ a?: undefined }` is not `{}`.
- Optional parameters discard redundant undefined union members, but remain
  distinct from required parameters whose type includes undefined.
- Null and undefined are always distinct, including inside unions and containers.
- A destructured parameter, which `tsc` prints by its pattern, reads like any
  other parameter: `([a, b]: number[]) => void` is `(number[]) => void`.
- A literal beside its own base type in a union is dropped: `string | "a"` is
  `string`. `tsc` prints the reduced union. A bigint literal is not a `number`.
- For the expression `this`, `tsc`'s polymorphic `this` type matches our class
  name. Submilli can't write `: this`, so the two can't be told apart. The rule
  needs the expression, since the type text alone doesn't name the class.

Two kinds of entry are skipped, because they are not comparable:

- **A literal written in the source,** signed or not (`-1`, `- 10`). `tsc` gives
  `1`, `"a"` and `true` their own literal types, and widens them where they are
  bound. We widen at the literal. Only the bound type is observable, and that is
  compared at the binding.
- **An entry whose text appears a different number of times on the line** in `tsc`'s
  entries and ours. Occurrences are paired in order, so a count mismatch would shift
  every pairing after it. This mostly drops names `tsc` reports that are not
  expressions for us, such as a function's name or a property's.

## Porting a case

`typescript-baselines/port-case.cjs` does the port. It is mechanical, and keeps each
line where it was:

1. `var` declarations become `let`. Undefined values and type annotations,
   property names, strings, comments, and template text are preserved.
   A `var` declared again where the `let` would share its scope, which upstream uses
   to check a type (`var x: T; var x = e;`), binds `x_2` instead of redeclaring `x`;
   later reads still name the first. A case where `tsc` checks that such repeats
   agree (TS2403) is left out, since the rename takes that check away.
2. A typed binding with no value, such as `let x: T;` or `declare const x: T;`, gets the
   value `null as unknown as (T)`.
3. A `declare function` gets a body that returns such a value.
4. A function declaration, class method or getter with no return type gets the one
   `tsc` infers for it, and so do a class field and a parameter with a default value
   that have no type. Where `tsc` infers `any`, or a type that can't be written there (a
   class expression's, or `this`), nothing is written, and a parameter with no
   default is left alone: its type comes from its context, which is what such a
   case tests. Submilli requires these types, so it infers none of them. The type
   is `tsc`'s, and the initializer's own type is still compared, but a case about
   how a field's type is inferred (`readonly c = 1` is `1`, `c = 1` is `number`)
   checks less once ported.
5. `// @strict: false` becomes `// @strict: true`. Submilli is always strict.
6. `function main(): void {}` is appended, except to a multi-file case.
7. In a multi-file case, an import or re-export naming another of its files names it
   by relative path with no extension (`"m1"` and `"./m1.js"` become `"./m1"`),
   since that is how our modules import each other. Each step above is made file by
   file.

`port-suite.cjs` runs the whole pipeline over every upstream case: port, prune,
baselines, `.divergences`. [Maintaining the suite](#maintaining-the-suite) says when to
run it.

The baselines are generated from the ported case, not copied from TypeScript's
recorded ones. A port changes what `tsc` infers: giving a variable a value where the
original left it unassigned changes how it narrows. Running the generator on the
original tests reproduces 1,223 of the 1,226 entries in TypeScript's own `.types`
baselines for them.

## Pruning

`typescript-baselines/prune-case.cjs` blanks the statement holding each of our errors
that lacks support, and each that may, where `tsc` accepts the line, and repeats
until none are left. It also blanks each statement where `tsc` reports an error
whose code upstream's baselines for the case lack: the port caused it, as when
`var` becoming `let` makes a hoisted read one before its declaration, or
strictness makes an unannotated parameter implicitly `any`, so that statement checks
the port rather than what the case is about. Our type errors stay, so where
we reject code `tsc` accepts, the runner records it. Blanking a declaration breaks its
uses, where `tsc` then reports errors the unpruned case didn't have; those statements
go on the next pass.

Only whole statements are pruned. Removing a member from a class, interface or type
would change what the declaration means while its uses stay, so the declaration goes
instead. A statement holding a `return` or `throw` takes its enclosing function with
it, or its top-level statement, since the code after it narrows by that jump; for a
method, that is the whole class or object. One holding a `break` or `continue` whose
loop, `switch` or label is outside it takes that statement instead. Two changes still
reach past the statement pruned: removing an assignment changes what a later read
narrows to, and removing a call to a function that never returns or that asserts
drops what the call proved. The baselines follow what is left, so the two sides still
describe the same program, but such a case can test less than its name says.

An error where `tsc`'s parse has no statement with code, such as one at `main` after
a statement our parser couldn't finish, or on a blank an earlier pass left, waits
while any other error is in a statement. When none is, it takes the comment it is on
(such as a `@ts-expect-error` whose statement pruning took), else the tokens `tsc`
skipped between the statements around it (a stray `\` or `}`, or the first line of an
unterminated comment, so that the rest of it, which holds the appended `main`, is
code again), else the statement before it, where a parser that couldn't finish one
reports the error. When that statement is a blank already, the error isn't its, and
the case is a porter failure, as is one where a pass changes nothing.

The blanked text starts with `/*pruned*/`, or `/**/` where that doesn't fit, then
`{}` where a statement is still required, such as the body of an `if` or the last
clause of a `switch`, and `;` elsewhere, so the statements either side can't run
together. A blanked comment leaves only the marker, since a statement in its place
could separate an overload from its implementation. Every other line stays where it
was, so line numbers still match the upstream case.

## Maintaining the suite

### The tools

All in `typescript-baselines/`, except the last:

| Tool | What it does |
|:-----|:-------------|
| `port-case.cjs` | Ports one upstream case (see [Porting a case](#porting-a-case)). |
| `prune-case.cjs` | Prunes one ported case (see [Pruning](#pruning)). |
| `write-baselines.cjs` | Writes `.types` and `.errors.txt`, optionally using a path substring or `--case-list FILE`. |
| `port-suite.cjs` | Picks the upstream cases that belong, runs the three above and the runner on each, and writes `EXCLUDED.md`. |
| `tsc-case.cjs` | What the others share: the `tsc` options a case is checked with, and its errors. |
| `coverage.cjs` | Writes `../COVERAGE.md`: for each supported feature, whether every upstream test about it has been dealt with, and what the suites check of it. |
| `../examples/typescript_case_errors.rs` | Prints our errors on a case for the pruner, classified by `../tests/support/case_errors.rs`, which the runner uses too. |

### Setting up

Once, from the repository root:

```sh
# TypeScript's conformance tests, at the commit the suite is ported from.
git init <TypeScript> && cd <TypeScript>
git remote add origin https://github.com/microsoft/TypeScript.git
git sparse-checkout set tests/cases/conformance tests/baselines/reference
git fetch --depth 1 --filter=blob:none origin 5848bc5157b22ff7f4e3369f4645a514a433b15f
git checkout FETCH_HEAD
cd -

(cd crates/conformance/typescript-baselines && npm ci)
cargo build --release -p conformance --example typescript_case_errors
```

`tests/baselines/reference` is only read, to tell an error the port caused from one
the upstream case has.

### After a change to the compiler

1. Run the suite. If it fails, a case's divergences changed: read the diff it prints.
2. When the change is intended, write the new divergences:

   ```sh
   UPDATE_TYPESCRIPT_EXPECTED=1 SUBMILLI_TEST_NIGHTLY_ONLY=1 cargo test -p conformance --test typescript
   ```

   Then edit the `.triage` files by hand:

   - Explain each new divergence in its case's `.triage`.
   - When the change fixes a bug, or an item of SUB-1196, find the lines that cite
     it with `grep -rnw --include='*.triage' "SUB-<n>" crates/conformance/typescript`,
     or by the item's wording. Remove the lines that no longer diverge from their
     entries, and an entry once it names none; the suite reports them as stale.
     Where a line names more than one reason, remove the fixed one too: the line
     still diverges for its other reasons, so the suite can't tell that one is out
     of date. For the same reason, a line that still diverges but cited only the
     fixed reason needs a new reason.

   Commit the divergences and the `.triage` edits with the change.

3. If the change adds support for something, such as a syntax or a library type, the
   pruned cases can keep more, and cases that were left out may now belong. Rebuild
   the example, since it reports what we support, then port again:

   ```sh
   cargo build --release -p conformance --example typescript_case_errors
   cd crates/conformance/typescript-baselines
   node port-suite.cjs --refresh <TypeScript> ../../../target/release/examples/typescript_case_errors
   ```

   Without `--refresh`, only cases not yet in the suite are ported. With it, each case
   pruning cut something from is ported again too, so what it cut comes back. Cases
   ported whole are never touched. Review the diff: a case can also leave the suite,
   when what's left no longer passes the criteria above. The divergences of the cases
   it ports are added to `unexplained.txt`, and `EXCLUDED.md` is rewritten. The suite
   must pass first; `port-suite.cjs` checks, and stops if it doesn't. A case with a
   `.triage` isn't ported again, since its explanations name lines of the case as it
   is; it's listed, to port by hand after its explanations are reviewed.

4. Regenerate the coverage map, `node coverage.cjs <TypeScript>` from
   `typescript-baselines/`, and commit `COVERAGE.md` with the change.

### After changing what counts as supported

The lists in `tests/support/case_errors.rs` decide which of our errors lack support,
and so what the runner reports and what pruning cuts. After editing them, rebuild the
example, update the divergences (step 2 above), and port again with `--refresh`
(step 3). The lists of excluded directories and case names are in `port-suite.cjs`, each with
the feature it is about; a change there only affects cases not yet in the suite, so
remove any case it now excludes by hand, then run it to rewrite `EXCLUDED.md`.

### Staging a semantic migration

The [undefined migration record](migrations/undefined.md) includes the reviewed
inventory, exact case lists and focused coverage for the null/undefined split.

When committed expectations encode the old semantics, do not run the normal
porter preflight first. Inventory affected syntax with `undefined-migration.cjs`
against the pinned checkout, and supply an explicit list of upstream case paths:

```sh
node port-suite.cjs --case-list /tmp/affected.txt --stage-dir /tmp/undefined-stage <TypeScript> /absolute/path/to/typescript_case_errors
node port-suite.cjs --apply-stage /tmp/undefined-stage --case-list /tmp/reviewed.txt
node write-baselines.cjs --case-list /tmp/reviewed.txt
```

Staging includes existing whole and triaged cases. It saves every existing source,
baseline and triage under `original/`, and generates proposed sources and baselines
under `cases/`. Omit the optional compiler binary to stage before the frontend is
ready; no pruning or compiler validation then occurs. Review adaptations before
applying, edit proposed sources as needed, and regenerate their TypeScript
baselines. Applying checks that all original files remain unchanged and leaves
hand-written triage and old divergences in place for reconciliation. It never
prunes, deduplicates, or deletes a committed case automatically.

Then run only the selected cases from the repository root:

```sh
SUBMILLI_SKIP_HTTP_TESTS=1 SUBMILLI_FULL_TEST=0 SUBMILLI_TEST_NIGHTLY_ONLY=1 TYPESCRIPT_CASES=/tmp/reviewed.txt TYPESCRIPT_PORTED_CASES=/tmp/reviewed.txt UPDATE_TYPESCRIPT_EXPECTED=1 cargo test -p conformance --test typescript
```

Review `.divergences`, reconcile `.triage` by hand, and repeat the focused check
without update mode. `TYPESCRIPT_PORTED_CASES` only allows listing new divergences;
it does not select cases or excuse stale triage. The ordinary suite gates still
apply after migration. `==` and `!=` against `null` or `undefined` are compile
errors, since they compare like `===`; record any resulting upstream mismatch explicitly.

### Moving to another TypeScript commit

Check out the new commit, change the hash here and in the setup above, and run
`port-suite.cjs` without `--refresh`: it adds the upstream cases the suite doesn't
have. Cases already in the suite keep the version they were ported from; to take an
upstream change to one, delete it and port again.

### Upgrading `tsc`

The baselines come from the `typescript` version in `typescript-baselines/package.json`,
not from the TypeScript commit above. After changing it, run `npm install`, then
`node write-baselines.cjs`, then update the divergences (step 2 above), and review the
diff: every case's baselines can change.

## String-index support ports

The following cases from the pinned upstream revision exercise the string-index
representation used by `Record<string, V>`. They use the mechanical port above;
where an upstream file mixes supported and unsupported features, only the listed
sections are retained. `/*pruned*/` marks omitted source. Baselines are generated
from the retained program.

| Case | Retained coverage | Omitted upstream sections |
|:-----|:------------------|:--------------------------|
| `expressions/propertyAccess/propertyAccessStringIndexSignature` | Dot/bracket reads through an interface indexer; missing members on an empty interface | None |
| `types/objectTypeLiteral/indexSignatures/stringIndexingResults` | Named and absent string-key reads through interface and object indexers | Class index signatures and numeric-key reads |
| `types/spread/objectSpreadIndexSignature` | Spreads with named fields, overlapping index values, and readonly-to-writable indexers | Numeric-key reads |
| `types/typeRelationships/typeInference/genericCallWithObjectTypeArgsAndStringIndexer` | Generic identity inference with string-indexed values | `Date` and constrained-generic examples |
| `types/typeRelationships/assignmentCompatibility/optionalPropertyAssignableToStringIndexSignature` | Optional string properties, undefined-only values, and generic optional properties assigned to dictionaries | Numeric indexers |
| `interfaces/interfaceDeclarations/interfaceWithStringIndexerHidingBaseTypeIndexer` | A narrowed inherited indexer rejects an incompatible named property | None |

These are typechecker comparisons, not runtime tests: declaration placeholders
are intentionally not executed. The executable Record regressions live in the
[interpreter fixtures](../../interpreter/tests/fixtures/records/).
The generic dictionary local uses `{}` instead of the usual placeholder cast,
because casting to an erased generic parameter is unsupported. Both compilers
retain its declared index value type `T`.

Open reads are `V` in Submilli, as in TypeScript's `--strict` (baselines are
generated with Submilli's fixed `strict: true` options at `ESNext`, ignoring
per-case boolean flags such as `@noUncheckedIndexedAccess` and
`@exactOptionalPropertyTypes`). Numeric/symbol keys, class index signatures, generic key
parameters, and general mapped types remain outside these ports.

The spread port records two substantive inference differences: Submilli retains
an open index when adding named fields, and includes a later spread's index value
in a potentially overwritten named field. These are not normalized away.
The inherited-indexer negative case is rejected by both compilers; its divergence
records that TypeScript points at the incompatible property while Submilli points
at the containing interface. It checks rejection diagnostics, with no expression
types compared. The runner excludes missing-member recovery expressions from
type comparisons and checks their rejection diagnostics instead.

## Adapted and written cases

`../COVERAGE.md` counts a feature done only when the suite checks every form of it
the spec's feature matrix names, such as each list a trailing comma is allowed in.
Where nearly every upstream case of a feature also uses something we exclude, the
port leaves none of them checking that form, so a case is made by hand. `tsc` still
decides what is right: its baselines are written by `write-baselines.cjs` as for any
case, and the case's divergences are explained or listed like any other.

- **Adapted** cases are upstream cases with what Submilli doesn't support taken out
  or rewritten by hand. They keep the upstream path, so `port-suite.cjs` leaves them
  alone and `EXCLUDED.md` doesn't list them, and they start with a comment saying
  what changed.
- **Written** cases, in `written/`, are for a form no upstream case Submilli can
  run checks, and start with a comment saying which.

To add one, write the case, then from `typescript-baselines/`:

```sh
node write-baselines.cjs <case path>
echo <case path relative to typescript/> > /tmp/ported.txt
cd ../../..
UPDATE_TYPESCRIPT_EXPECTED=1 TYPESCRIPT_PORTED_CASES=/tmp/ported.txt SUBMILLI_TEST_NIGHTLY_ONLY=1 cargo test -p conformance --test typescript
```

The list's path must be absolute: the test runs from the crate's directory.

Explain what diverges in its `.triage`, or leave it listed in `unexplained.txt`, then
regenerate `../COVERAGE.md`. For an adapted case, delete its line in `EXCLUDED.md`;
the next `port-suite.cjs` run leaves it out too.

| Case | Form it checks |
|:-----|:---------------|
| `es7/trailingCommasInFunctionParametersAndArguments` (adapted) | Trailing commas in parameters and arguments; a setter |
| `classes/members/privateNames/privateNameFieldAssignment` (adapted) | `-=`, `/=` and `%=` |
| `written/trailingCommasInTypeLists` | Trailing commas in type arguments, type parameters and function-type parameters |
| `written/tryFinally` | `finally` |
| `written/customErrorClasses` | A class extending `Error` |
| `written/staticReadonlyFields` | `static readonly` fields |
| `written/radixBigIntLiterals` | A radix prefix on a `bigint` |
| `written/numericSeparators` | Numeric separators in each digit run, and misplaced ones |
| `written/instanceofUint8Array` | `instanceof Uint8Array` |
| `written/gettersAndSetters` | Setters |
| `written/typeofBigint` | `typeof x === "bigint"` |
| `written/multipleDeclaratorsInFor` | Several declarators in a `for` head; several expressions in a `for` initializer and update |
