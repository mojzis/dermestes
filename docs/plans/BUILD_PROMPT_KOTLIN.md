# Build prompt: Kotlin support and standalone binaries

Paste this into Claude Code at the root of `~/git/dermestes`. Written 2026-11-29 against `43d2e4e`
(v0.1.6). First step: copy this file to `docs/plans/BUILD_PROMPT_KOTLIN.md` in the first commit.

**Fill in before pasting.** Kotlin repositories to label against, at least one of them an
application (not a library) with dependency injection:

```
KOTLIN_REPOS = <absolute paths, one per line>
```

> **How this run differed (2026-11-29, cloud session).** `KOTLIN_REPOS` was left blank; the user
> asked for public repositories to be picked, and the gate A report names them. The work is on the
> session branch `claude/focused-brahmagupta-splruc`, pushed, instead of an unpushed `kotlin`
> branch. `~/git/pp` and `~/git/tyftest` were not available, so the Python guard was the fixture
> suite only: **run `score.py` and the dlt/feast/litestar counts locally before merging.**

---

dermestes reads Python only. This round makes the same binary read Kotlin (`.kt`) with the same four
checks, and publishes it as a standalone binary next to the wheel, so a Kotlin repository can run it
without Python tooling. Read `docs/plans/CONSTITUTION.md`, `CLAUDE.md` and
`docs/dev/ARCHITECTURE.md` first. The constitution is binding, and principle 8 applies to your own
code.

**Branching:** if the working tree is dirty, or the current branch is not `main`, stop and ask.
Otherwise branch `kotlin` from `main`. Commits are logical and unpushed. Never run `cargo release`.

**No upfront plan.** The stages below are the plan. Start with stage 0. Stop only at the gates
marked **STOP**, or when a stage 0 claim turns out false.

**No Kotlin corpus exists yet.** Every Kotlin rule below is a first draft. The labelling gates in
stage 3 decide what stays. A rule changes only with a labelled row as its reason, and each false
positive becomes a `no_flag` fixture before its fix.

## Stage 0: check these claims, then carry on

Each claim was read from the source at `43d2e4e`. Check each one. If one is false and that changes a
stage's design, stop and say so in at most 5 lines. Otherwise do not report on them.

1. tree-sitter is used only in `src/index.rs` and `src/calls.rs`. The four checks, `callers.rs` and
   `resolve.rs` read the `Index` and never a syntax node.
2. The Python-only rules outside those two files are few and can be listed: the private-name test
   (`pass_through.rs`, `private()`), dunder names, `__all__` and `__init__.py` re-exports
   (`is_init`), `py.typed`, `ABC`/`Protocol` in `resolve.rs` (`well_known`), `self`/`cls` callees,
   `under_main`, and the `pyproject.toml` entry points.
3. `resolve.rs` assumes one module is one file (`FileInfo.modules`, `FileInfo.top`). A Kotlin
   package is many files, so Kotlin needs a per-package table of top-level names. A name declared
   twice in a package resolves to nothing, as `Index::add` already does for a file.
4. `tests/fixtures.rs` runs every directory under `fixtures/<check>/{flag,no_flag}/`. It turns
   `dead-code` off for the other checks' cases by writing `pyproject.toml` into the copy. A case
   holding `.kt` files needs no harness change if `pyproject.toml` stays a valid config location.
5. A tree-sitter Kotlin grammar builds against `tree-sitter` 0.27. Candidates:
   `tree-sitter-kotlin-ng` and `tree-sitter-kotlin`. Pick by parse failures on `KOTLIN_REPOS`
   (stage 2), and check the licence passes `cargo deny check`.

Before changing anything, record the current Python numbers. You compare against them at every gate:

- `python3 ~/git/pp/dermestes/harness/score.py <check> --list` for all four checks;
- `--all` finding counts and wall-clock on `~/git/tyftest/repos/{dlt,feast,litestar}-src` (feast
  from `sdk/python`).

## Stage 1: amendment 7 and the first ADR (one commit, no code)

Apply the amendment below under the next free number. If anything in it contradicts the
constitution in a way the amendment does not name, stop and ask.

Add `docs/adr/0001-kotlin-in-the-same-binary.md`: one binary reads both languages; the cost is a
second extractor and a second set of guards, fixtures and labelled rows; revisit if the checks stop
sharing code or the Kotlin grammar's parse failures stay high.

### Amendment 7

Reason: the same over-abstraction appears in the Kotlin services next to our Python ones, and no
Kotlin tool counts users this way (dead code is covered elsewhere; a parameter nobody varies, a
forwarding wrapper and a test-only function are not).

- **Purpose and non-goals.** "Python code" becomes "Python and Kotlin code". The non-goal becomes
  "Languages other than Python and Kotlin". Java stays a non-goal: Java files are never targets.
- **Engineering rules.** Add tree-sitter Kotlin. The wheel stays; a standalone binary per platform
  is attached to each GitHub release.
- **Principle 8 still binds.** No `Language` trait and no workspace split. The index picks an
  extractor by file extension with a `match`. Code moves into a shared function only when the Kotlin
  extractor needs the same lines the Python one has.
- **One index per language.** A repository with both gets two indexes and one sorted list of
  findings. Names never resolve across languages. A file of another language is text: its words
  count as mentions, like a template's.
- **Config.** `[tool.dermestes]` in `pyproject.toml`, or the same five keys at the top level of
  `dermestes.toml` in the project root. Both present is an error (exit 2). No new key:
  `ignore-decorators` also names Kotlin annotations. Reason: a Kotlin repository has no
  `pyproject.toml`.
- **Project root.** After `.git` and `pyproject.toml`, also `settings.gradle.kts` or
  `settings.gradle`.
- **Suppression.** `// dermestes: keep <reason>` on any header line of a Kotlin definition, from its
  first annotation to the line holding the `{` or `=` that opens the body.

**Shared guards in Kotlin.** Everything under "Precision guards" applies. Where a guard names a
Python construct, the Kotlin one is:

| Python | Kotlin |
|---|---|
| private name (`_x`) | the `private` modifier. `internal` counts as public for now. |
| dunder method | an `operator` function, and `main` |
| decorated function | annotated function. These do not exempt, because they change binding and not who calls: `@JvmStatic`, `@Suppress`, `@Deprecated`, `@Throws`, `@OptIn`, `@Synchronized`, `@VisibleForTesting`. |
| class decorator does not exempt | a class annotation exempts the class's constructors (a framework may call them) and nothing else |
| `__all__`, `__init__` re-export | no equivalent |
| package with `py.typed` | library module: the nearest ancestor directory with a `build.gradle(.kts)` whose text contains `maven-publish` or `explicitApi` |
| name used as a value | a callable reference: `::f`, `Type::f`, `obj::f` |
| string in `getattr`/`patch` | a string literal that is exactly the name, as an annotation argument or as an argument to a call |
| override of a base method | the `override` modifier. Kotlin spells every override, so a class with a supertype outside the repository exempts only its `override` members, not all of them. |
| method a subclass overrides | an `open`, `abstract` or interface member that some `override` in the repository matches by name |
| `if __name__ == "__main__":` | a call inside `fun main` |
| default test paths | `**/src/test/**`, `**/src/*Test/**`, `**/src/testFixtures/**` |

Kotlin-only guards:

- **Overloads are unknown.** If a class, or a package's top level, declares a function name more
  than once, calls to that name do not resolve and none of those functions is a target of
  `const-param` or `pass-through`.
- **Other JVM callers.** A name that appears as a word in any `.java`, `.groovy`, `.scala` or `.kts`
  file is a possible caller: the caller-counting checks stay silent on it.
- **Extension functions** (`fun Type.f()`) are targets of `dead-code` only. Their call sites have an
  unresolved receiver.
- **Receivers.** `obj.m(...)` resolves when `obj` is `this`, `super`, an implicit `this` (a bare
  call inside a class tries the class and its resolved supertypes, then enclosing scopes, then the
  package and imports), a repository `object`, or a class name with a companion. Any other receiver
  is a possible call by name, as in Python.
- **Never targets:** `expect`/`actual` and `external` declarations, and anything in a file with
  `@file:JvmName` or `@file:JvmMultifileClass`.
- Imports resolve through `package` declarations and `import a.b.C [as D]`. A file with a star
  import whose package is a repository package makes every unqualified name in it unknown, unless
  the file itself or its own package declares the name.

**The checks in Kotlin.**

- **one-impl.** Target: an `interface`, or an `abstract class` with at least one abstract member,
  whose own supertypes all resolve inside the repository. Not a `fun interface` (a lambda can
  implement it invisibly), not `sealed`, not annotated. Implementations are counted by declaration:
  a class, `object`, enum, anonymous `object : T`, or delegation with `by`. An implementation in
  test code is a fake and vetoes the finding, as for a Protocol. Output kind: `interface` or
  `abstract class`.
- **const-param.** As in Python. A default argument counts as the default. "Module constant" means a
  `const val`, or an `UPPER_CASE` `val` at top level or in an `object`. A primary or secondary
  constructor is the `__init__` case. Never targets: constructors of a `data class` (`copy` and
  deserialisers set them), parameters of an `open`, `abstract`, `override` or interface function,
  `vararg` parameters, and functions with `@JvmOverloads`.
- **pass-through.** The body is one statement: an expression body (`fun f(a) = g(a)`) or a block
  holding one `return g(a)` or `g(a)`. The three forms and their gates are unchanged. "`-> bool`"
  means a declared `Boolean` return type; "`Any` parameter" means `Any` or `Any?`.
- **dead-code.** A function or method, not local, whose name no production line outside its own
  body mentions. A public name is flagged only outside a library module (table above).

**Known misses** (also in `triage.md`): calls through a typed receiver (`repo.find()` where `repo`
is a constructor property), extension functions outside `dead-code`, overloaded names, anything a
Java file mentions, `sealed` hierarchies with one subclass.

**Later candidates, not built now:** `open` never overridden, a `sealed` type with one subclass, a
type parameter with one instantiation, resolving a receiver through its declared type.

## Stage 2: read Kotlin (no check reports yet)

Budget: about 1,800 lines of Rust, excluding fixtures and tests. If you pass 2,300, stop and say
why.

1. `discovery.rs`: `.kt` files are source. `.kts` and `.java` stay text.
2. `config.rs`: `dermestes.toml`, the both-present error, and per-language default `test-paths`.
   `cli.rs`: the root markers. `guide.rs`: "configured" means either config location.
3. A Kotlin extractor that fills the same `Index` types the Python one fills. Put it in its own
   module or modules. Extend `Class`, `Function`, `Call` and `Callee` only where Kotlin has a fact
   Python lacks, and say which fact in the commit.
4. The per-package name table (claim 3) and the receiver rules above.
5. `git.rs`: the base side of a changed `.kt` file goes through the Kotlin extractor.
6. Unit tests for extraction, written first: packages and imports with aliases, a class with a
   primary constructor and defaults, companion and `object` members, an extension function, an
   overloaded name, named and trailing-lambda arguments, `override`, a callable reference, a string
   template mentioning a name, a `keep` comment on a wrapped header.

Measure on each `KOTLIN_REPOS` entry, using an ignored test or a file under `examples/`. Do not add
a CLI flag or an environment variable for it:

- files parsed, and files skipped as unparseable, per grammar candidate;
- calls: resolved, kept as possible calls, dropped;
- of the unresolved calls, how many have a receiver that is a constructor property or parameter
  with a declared repository type;
- `--all` wall-clock.

**STOP (gate A).** Report those four numbers per repository, the grammar you chose and why, and the
Python numbers from stage 0 against now. They must not have moved, and every existing fixture must
pass unchanged. If more than 1 % of files fail to parse, say which syntax breaks, because a skipped
file hides its callers.

## Stage 3: the checks, one at a time

Order: `dead-code` (needs mentions only, so it tests the extractor), `one-impl`, `const-param`,
`pass-through`. Budget: about 150 lines of Rust per check. Most of the work is fixtures.

For each check:

1. Fixtures first, in `fixtures/<check>/{flag,no_flag}/kt_<case>/`. One `flag` case per form the
   amendment defines. One `no_flag` case per Kotlin guard above that the check depends on, including:
   an annotated function, a class annotation with a varied constructor, an overloaded name, a name a
   `.java` file mentions, a callable reference, an `override`, a `data class` constructor
   (`const-param`), a `fun interface` and a test fake (`one-impl`), a public function in a library
   module (`dead-code`).
2. Make them pass. Python fixtures must not change.
3. Run `--all --format json` on each `KOTLIN_REPOS` entry. Write
   `target/kotlin-probe/<repo>.<check>.jsonl`: one row per finding, with the JSON fields plus
   `verdict` (`candidate`, `debatable`, `justified` or `trap`) and a one-line `why`, both yours.
   Read the code before giving a verdict. Sample 40 rows per repository if there are more.
4. **STOP (gate B, once per check).** Report per repository: finding count, your verdict counts,
   precision on non-debatable rows, and every trap with the guard you propose for it. Say so if a
   repository has fewer than 5 targets of the check's kind. I label the rows and copy them into
   `~/git/pp/dermestes/truth/`. Do not write to `~/git/pp`.
5. After my labels: each false positive becomes a `no_flag` fixture, then the guard, then the
   amendment text changes in the same commit with the row as its reason.

Indicative target: at least 80 % precise on non-debatable rows and 0 traps. I decide at the gate.

Questions the labels should answer. Report the counts that bear on each:

- Does a class annotation (`@Singleton`, `@Controller`) need to exempt more than the constructor?
- Does `internal` behave like private in practice?
- Is the library-module test right, or do applications also need a public gate for `dead-code`?
- Does a test mock (`mockk<T>()`) justify an interface with one implementation?
- How many `const-param` and `pass-through` candidates are lost to typed receivers? If most are,
  resolving a receiver through its declared type becomes the next prompt.

## Stage 4: standalone binaries and docs

1. `.github/workflows/release.yml`: one more job that builds the release binary for the three
   platforms the wheels already cover: `x86_64-unknown-linux-musl`, `aarch64-apple-darwin`,
   `x86_64-pc-windows-msvc`. Archive name `dermestes-<target>.tar.gz` (`.zip` on Windows), holding
   the binary and `LICENSE`, plus a `.sha256` file each. `create-release` attaches them. No
   `cargo-dist`: `cargo release` and the existing workflow already own releases. No other target
   until someone needs one.
2. Check the workflow with `actionlint` if it is installed. Do not push a tag to test it.
3. Docs, under `docs/src/`, added to `SUMMARY.md`:
   - an install page: `uvx dermestes@latest` (needs only `uv`, not a Python project), the release
     archive, a version manager that installs from GitHub releases (check the exact `mise` command
     by running it; leave it out if you cannot), and a Gradle `Exec` task that calls the binary;
   - `how-it-works.md`: how Kotlin files are resolved, and the known misses;
   - `docs/src/guide/`: `setup` covers a repository with no `pyproject.toml`; `triage` and `tune`
     cover the Kotlin wording. Each page stays at 60 lines or fewer and ends with one `next: run`
     line.
4. Shared prose in `docs/shared/` (then `docs/inject-shared.sh`), and the description and keywords
   in `Cargo.toml` and `pyproject.toml`: Python and Kotlin.
5. `release-notes/`: one file for Kotlin support, one for the binaries (`kind: added`). Run
   `relnotes guide` first and `relnotes check` after.
6. `docs/dev/ARCHITECTURE.md`: the new modules, the per-package table, the two indexes.

## Out of scope

Java as a target. A type server or the Kotlin Analysis API. A Gradle plugin. A detekt rule set.
The later candidates in amendment 7. New config keys. Publishing to crates.io, Homebrew or npm.
Auto-fix.

## Done when

`make review-quick` passes. `make wheel` runs via `uvx` on one Python and one Kotlin repository.
Every gate report is given. The Python score lines, finding counts and timings match stage 0. You
have listed each amendment change made after labelling, with its reason. Nothing is pushed.
