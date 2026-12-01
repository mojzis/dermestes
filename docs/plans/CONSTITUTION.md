# dermestes — project constitution

> Named after *Dermestes*, the hide beetles museums use to clean a specimen down to bare skeleton: everything that is not structure goes. Name was free on PyPI and crates.io as of 2026-09-18; not yet reserved.

## Purpose

dermestes finds abstractions in Python and Kotlin code that have not earned their keep, and reports them as deletion candidates an agent can act on.

It exists because agents write speculative generality quickly: interfaces with one implementation, wrappers with one caller, parameters nobody varies. These are countable, so a machine should count them.

## What it is not

- Not a complexity judge. It never says "too complex", only "this abstraction has N=1 users, here is the evidence".
- Not a refactoring tool. It never rewrites code.
- Not a reachability analyser, clone detector, or style linter. It flags only a repository function that production code never mentions by name: an abstraction kept alive by its tests, or by nothing.
- Not an LLM reviewer. It produces the ranked suspect list that a reviewer (human or agent) rules on.

## Principles

Ordered. When two conflict, the earlier one wins.

1. **Precision over recall.** A false positive costs trust; a miss costs nothing, because review still exists downstream. When resolution is uncertain, stay silent. Every check documents its known misses.
2. **A finding is a deletion candidate.** Each finding states what, where, the evidence (counts and locations), and the concrete simplification (inline, collapse to function, drop parameter). If no concrete action can be stated, it is not a finding.
3. **Diff first.** The primary question is "what did this change introduce?". Whole-repo audit is the secondary mode.
4. **Deterministic and offline.** Same input, same output, stable ordering. No network, no LLM, no importing or executing target code.
5. **Fast enough to gate a commit.** Targets, to be measured on a real monorepo and revised: diff mode under 1 s, full audit of 5k files under 5 s.
6. **Quiet when fine.** No findings means no output and exit 0. When there are findings, output is dense and token-aware: no banners, no colour off-TTY, no prose.
7. **Syntactic evidence decides; a type server only confirms.** Candidates come from AST plus import resolution. A type server (via ty-find) may later confirm candidates that syntax cannot resolve. Without it, those candidates are suppressed, not shown with a caveat.
8. **The tool obeys its own rules.** No trait with one implementation, no config key nobody asked for, no shared core crate extracted in advance. Copy from sibling tools first; factor out only when a second consumer needs the same change.

## Checks

Each check has a stable id used in output, config and suppression markers.

| Phase | id | Flags |
|---|---|---|
| 1 | `one-impl` | ABC or Protocol with exactly one production implementation |
| 2 | `const-param` | Parameter whose default is never overridden, or that receives the same literal, at every call site |
| 3 | `pass-through` | Function whose body only forwards its arguments to another repo function, a private one-line helper with one production call site, or a private helper that renames an outside call |
| 4 | `dead-code` | Function or method no production code mentions: only tests (`test-only`) or nothing (`unused`) |

Definitions:

- **one-impl.**
  - A Protocol's implementations are counted structurally, not by subclass. In the corpus
    all 3 Protocols with implementations had zero nominal subclasses.
  - A plain base class with no abstract methods and exactly one production subclass is
    deferred to "later candidates". It would also match exception hierarchies and mixins.
    It is a known miss.
  - An intermediate abstract class is never counted as an implementation. A class counts as
    abstract only while it has unimplemented abstract methods. An `ABC` with none is
    concrete.
- **const-param.** "Same value" means one of:
  - a literal (`True`, `None`, `0.5`, `"cr"`);
  - a module-level constant resolved to its definition;
  - the parameter omitted, so the default applies.

  Two arguments that merely read the same (`conn` at two sites) are never "the same
  value", and neither is a constant a test patches by string. One call site is
  enough for a default never overridden; a literal or constant passed explicitly
  needs at least 2 production call sites (amendment 6). `Class(...)` calls count as calls to `__init__`. An
  explicit literal equal to the default counts as not overriding it. A test call that
  passes a different value counts as variation, so the check stays silent.
- **pass-through.** Three forms (amendment 2 folded `one-caller` into this check;
  amendment 5 added `rename`):
  - **forward.** The body, excluding the docstring, is one `return f(...)`,
    `await f(...)` or `f(...)` statement where:
    - `f` resolves to a function defined in the repo;
    - every argument is a parameter name, `self`/`cls` attribute or short literal,
      or one `UPPER_CASE` bare name (a module constant by convention);
    - `f(...)` is the outermost node: no `bool(...)`, method chain or subscript around it.

    Any number of callers. A wrapper that binds a constant is reported only if it
    is private, binds nothing else, and has at most 2 production call sites. Bodies that are SQL, templates or dict literals are not
    delegation. A public wrapper of a private target is not reported: it is the
    private function's public name.
  - **single-use** (was `one-caller`). All of these hold:
    - the name is private (`_x`, not a dunder);
    - it is defined at module or class level, not nested in a function;
    - the body, excluding the docstring, is exactly one *simple* statement (an
      expression, `return`, assignment or `raise`; not `with`/`for`/`if`/`try`)
      spanning at most 2 lines;
    - the return annotation is not `bool`: a named predicate (`_is_truthy`) earns its name;
    - it has exactly one resolved production call site, no test caller and no decorator.

    Suggestion: inline at the call site, delete. Reason (corpus, 596 labelled
    one-caller rows): as first written, one-caller was 43 % precise; the ≤2-line
    and non-`bool` gates bring it to 82 % at 9/20 recall. The misses are
    multi-statement helpers nobody needs flagged.
  - **rename.** A helper with the single-use shape (private, not nested, no
    decorator, one ≤2-line simple statement, not `-> bool`, no `Any` parameter)
    whose body is one call, `g(...)` or `a.b.g(...)`, that does not resolve to a
    repo function, every argument a parameter or `self`/`cls` attribute, with
    exactly 2 production call sites and no test caller. With one site it is
    single-use. Suggestion: call `g(...)` directly at the sites, delete.
- **dead-code.** A module- or class-level function or method, not nested, whose
  bare name occurs nowhere in production code outside its own body. Two forms:
  `unused` (no occurrence at all) and `test-only` (only test code mentions it).
  - An *occurrence* is any of: a name or attribute (`f`, `obj.f`, `obj.f()`, with
    any receiver, resolved or not), an imported name, a string literal that spells
    the name (`"f"`, `"pkg.mod.f"`, `"pkg.mod:f"`), or the name as a whole word in
    any non-`.py` file the walk sees (templates, TOML, YAML, Markdown, `.mako`).
    Default-excluded paths count as production.
  - Unlike the other checks, it does not count resolved calls. Name occurrence
    over-counts uses, so it loses only recall. Reason (corpus round 6): of 60
    functions with 0 resolved production calls but a production occurrence of
    the name, 36 were traps (registries, `Depends`, `partial`, `Thread(target=…)`,
    Jinja globals, argparse `type=`).
  - A public name (no leading `_`) is flagged only outside a package that ships
    `py.typed`: in a typed package it may be API that callers outside the repo
    use. Reason: public names in the 6 corpus repos with `py.typed` were 20
    candidates, 37 debatable, 21 justified and 4 traps; "private, or outside a
    typed package" kept 46 candidates, 5 debatable, 0 justified, 0 traps.
  - Exempt, beyond the shared guards: `pyproject.toml` entry points;
    `upgrade`/`downgrade` in a module that assigns `revision` and `down_revision`
    at top level (Alembic); `_repr_*_` display hooks.

  Suggestion: `unused` → delete. `test-only` → delete it and the tests that only
  exercise it, or move it into the test file if the tests use it as setup; the
  test sites are listed. Known misses: a function whose only callers are
  themselves dead, a name mentioned only in prose or only in an application's
  `__all__`, a name that collides with another method, and any public name in a
  typed package.

Candidates for later, only after the above prove useful on real repos: class with `__init__` plus one method, `**kwargs` never populated, wrap-and-reraise handlers, field-by-field mirrored models.

Each phase must be usable on its own and validated before the next begins, against
the labelled corpus in `~/git/pp/dermestes/truth/` (precision on non-debatable rows, trap
hits, recall on candidates) and at least one repo with ≥5 abstractions of the check's kind.
Reason: `one-impl` has only 8 ABC/Protocol targets across `~/git`, and all of them are
correctly silent, so no repo there can validate its positive path.

## Precision guards

Always applied, in every check:

- **Framework entry points.** Decorated functions and methods are exempt from **every**
  check, not only caller counting: routes, fixtures, Typer commands, DI providers,
  registries and marimo cells otherwise produce pass-through and const-param noise. So is
  any function whose only call site is under `if __name__ == "__main__":`. Class
  decorators (`@runtime_checkable`, `@dataclass`) do not exempt a class, and
  `@staticmethod`, `@classmethod` and `@abstractmethod` do not exempt a
  function: they change how it binds, not who calls it. `ignore-decorators`
  narrows this: a listed decorator no longer exempts.
- Names in `__all__`, names re-exported from an `__init__.py`, and dunder methods are exempt.
- A name is exempt when it appears as a whole string argument to `getattr`, `setattr`,
  `hasattr`, `monkeypatch.setattr`, `patch`, `patch.object`, or as a key in a registry
  literal: a dict whose value at that key is a callable or class reference
  (`{"csv": CsvExporter}`, not `{"done": 3}`; amendment 1, disagreement 3). Docstrings, free text and string (forward-reference) type annotations
  (`"HasID"`, `bound="HasID"`) never count; those are static references. Reason: the broad
  form suppressed real candidates because the names are common words (`"done"`, `"fetch"`,
  a pandas column called `"annual_kwh"`).
- **A symbol referenced as a value anywhere is exempt from every caller-counting check.**
  That covers being passed as an argument, assigned, returned, put in a container, or
  registered (`Depends(f)`, `env.filters[...] = f`, `partial(f)`, `to_thread(f)`,
  `x is f`). Reason: a callback's call sites are invisible.
- **Calls are counted only after resolution.** A bare-name call counts only when the name
  resolves, through imports including `import x as y`, to the definition. An attribute
  call `obj.name(...)` counts only when `obj` resolves to the defining module or class.
  Anything else is unknown, and unknown means silent. Reason: `dict.update` counted as
  calls to a Typer command called `update`; `jobs.get` got 154 calls, all of them
  `dict.get`.
- **Test callers veto.** Pass-through, in both forms, stays silent when any test calls or
  patches the symbol, because that makes it a seam. In test code, a string literal equal
  to the bare name of a private repository function or method counts as a test
  reference to it (`patch(f"pkg.mod.{name}")` with the name as a `parametrize` value). For const-param, a test passing a
  different value counts as variation.
- **Overrides are exempt.** Methods that override a base-class method, with the base
  resolved or not, are exempt, except overrides whose body only calls `super()` with the
  same arguments. Those are pass-through candidates. So are methods a subclass
  overrides (`self.m()` may land on the override) and every method of a class
  with a base outside the repo, since that base's method names are unknown.
- Test code is never a target. Test usages are counted separately from production usages. A test usage vetoes a finding where the check says so, and is not printed otherwise.
- If a base class or callee cannot be resolved to a definition inside the repo, the hierarchy or call is unknown, and nothing depending on it is flagged.
- Inline suppression: `# dermestes: keep <reason>` on any line of the definition's header, from its first decorator to the line with the closing `:`. The reason is mandatory. (Amended: `ruff format` moves the comment to a wrapped header's `):` line.)

## Interface contract

```
dermestes                 # findings introduced by staged + unstaged changes vs HEAD
dermestes --base <ref>    # findings introduced since <ref>
dermestes --all           # full audit
dermestes --format json   # machine-readable, same content
dermestes guide           # agent-oriented usage instructions
```

Exit codes: `0` no findings, `1` findings, `2` usage or internal error.

Config lives in `[tool.dermestes]` in `pyproject.toml`, or as the same keys at the top level of `dermestes.toml` in the project root; both present is an error (amendment 7). Initial keys, nothing else until a real need appears: `exclude`, `test-paths`, `ignore-decorators`, `public` (globs treated as public API and exempt), `disable` (check ids).

`examples/**`, `docs/**` and `**/test/resources/**` are indexed but never reported: the explicit parameter is what an example teaches (11 % of findings on feast, 21 % on dlt), yet their calls and value references are still evidence. An explicit `exclude` means "never indexed", for vendored or broken code; it does not turn these defaults off.

Text output, one block per finding, sorted by path then line:

```
one-impl src/pay/gateway.py:12 PaymentGateway (ABC, 3 abstract methods)
  impl: src/pay/stripe.py:8 StripeGateway
  suggest: inline into StripeGateway, delete PaymentGateway
```

A function's `const-param` findings share one block, one line per parameter:

```
const-param bookmaker/images.py:62 compose_strips
  calls: 3 prod, 0 test
  gap: default 0 never overridden
  margin: default 0 never overridden
  suggest: drop gap, margin, use 0 inline
```

## Engineering rules

- Rust, tree-sitter-python and tree-sitter Kotlin, shipped as a Python wheel via maturin, runnable as `uvx dermestes@latest`, and as a standalone binary per platform attached to each GitHub release (amendment 7).
- Tests are fixture-driven. Each check has `fixtures/<id>/flag/` and `fixtures/<id>/no_flag/` Python and Kotlin (`kt_<case>`) cases with expected output. Every false positive found in the wild becomes a `no_flag` fixture before the fix is written.
- An unparseable file is skipped with a one-line note on stderr. It never fails the run.
- A generated file, one whose first 5 lines contain `Do not edit` or `DO NOT EDIT`, is skipped: it is fixed at its generator (litestar's `_sync.py`, generated from `_async.py`).
- Every dependency needs a one-line justification in the PR that adds it. No async runtime. Parallel parsing via rayon is fine.
- No feature, flag or config key is added speculatively. It is added when a real repo needed it, and the commit says which.

## Non-goals

Auto-fix. Languages other than Python and Kotlin (Java files are never targets). Editor or LSP integration. Complexity scores. Dashboards.

## Amendments

This document changes only in a commit that states the reason. If practice and constitution disagree, fix one of them in that commit.

### Amendment 2 (2026-09-19)

- **Retroactive record** of guard changes made during phase 2 and accepted by the
  user on 2026-09-19. They are already in the text above:
  - `@staticmethod`, `@classmethod` and `@abstractmethod` do not exempt;
  - `ignore-decorators` only narrows the decorator exemption;
  - methods a subclass overrides, and every method of a class with a base outside
    the repo, are exempt;
  - a constant a test patches by string is not "the same value";
  - `keep` works on any line of the definition's header.
- **`one-caller` is folded into `pass-through`** as its single-use form, gated to
  ≤2-line, non-`bool` bodies. The check table has three checks.
- **Default excludes** (`examples/`, `docs/`, `**/test/resources/**`) and the
  **generated-file rule**, from the phase-2 evaluation on feast, dlt and litestar.

### Amendment 3 (2026-09-29)

From the phase-3 evaluation (`~/git/pp/dermestes/history/2026-09-28-phase3-eval.md`).

- **`exclude` has two meanings.** The default excludes (`examples/`, `docs/`,
  `**/test/resources/**`) are indexed, and their calls and value references count as
  evidence, but they produce no findings. An explicit `exclude` stays "never indexed".
  Reason: dlt `rest_api_source` got 6 `const-param` findings once a value reference in
  `docs/education` stopped counting; each would drop a parameter from dlt's public API.
- **Test references include string literals** equal to a private repository function's
  name. Reason: dlt `_load_raw_text` is patched through
  `patch(f"dlt.helpers.marimo.utils.{fn}")` with the name as a `parametrize` value.
- **Forward `pass-through` is silent for a public wrapper of a private target.** Reason:
  introspect `refresh_status` and `session_cost_subquery_filtered` are the public names
  of private functions.
- **A function's `const-param` findings are grouped** into one text block. Reason: 108
  corpus findings are 85 functions; feast's 78 are 46.

### Amendment 4 (2026-10-14)

From the dead-code corpus (`~/git/pp/dermestes/summary.md` round 6: 247 labelled rows
in 16 repos, including dlt, feast and litestar).

- **"What it is not" no longer excludes dead code.** No sibling tool covers it
  (biston finds clones, gerenuk selects tests, tyreach snapshots reachability).
  Whole-program reachability still needs resolution dermestes lacks (principle 7),
  so the check is limited to "no production code mentions the name".
- **`dead-code` is added** as check 4, with the forms `unused` and `test-only`. It
  counts name occurrences, not resolved calls, and flags public names only outside
  a `py.typed` package.

### Amendment 5 (2026-10-14)

From the 2026-10-14 recall prototype (`~/git/pp/dermestes/recall-build-prompt.md`).

- **Rename form of `pass-through`.** A private function's body is one call to something that is not
  a repository function (unresolved, external, or an attribute call such as
  `date.fromisoformat(value)`). It is reported when every argument is one of the wrapper's own
  parameters or a receiver attribute (nothing bound), and it has 1–2 production call sites. The
  other single-use gates apply: no decorators, not nested, a ≤2-line simple body, not `-> bool`,
  no `Any` parameter. Reason: braindump `_require_date` is `date.fromisoformat` under another name.
  Public renames stay silent: on dlt and feast they are API vocabulary (`truncate_delta_table`,
  `pretty_format_exception`).
- **Forward may bind one module constant.** A forward wrapper may pass an `UPPER_CASE` module name
  in addition to its parameters, if the wrapper is private, the constant is the only value it binds
  (no literal as well), and there are ≤2 production call sites. Reason: libris `_extract_tool_input`
  binds `TOOL_NAME`. A constant bound at many sites (introspect `_get_read_connection`, 8 callers),
  with a literal as well (`_create_session_stats`), or by a public wrapper (dlt `generate_dlt_id`,
  which owns the ID-length convention) is a reasonable wrapper.

### Amendment 6 (2026-11-14)

From a hand-triaged `--all` run of 0.1.2 on a ~20-package private monorepo
(issue #12): 199 `const-param` findings, each applied or rejected with a reason.

- **`same-literal` needs 2 production call sites.** A value passed explicitly by
  exactly one production call site is that caller's decision, spelled there on
  purpose (a section name, a timeout its sibling helpers also take, a column
  name for a generic helper). Inlining it moves a caller's decision into the
  callee. Reason: single-caller `same-literal` was 10/64 useful (16 %) and about
  half of all rejections; `never-overridden` was 42 % with one caller and 85 %
  with 4+. `never-overridden` keeps "one call site is enough": the callee's own
  default is what every caller gets.
- **A call through an import that may be a repository module is a possible
  caller** (issue #11). A module outside the repository whose dotted path is a
  suffix of a repository module (`from jira import api`, run with `scripts/` on
  `sys.path`), and a name imported from two places (a `try`/`except ImportError`
  fallback), are unknown, not external. Already required by "unknown means
  silent"; recorded here because both cases produced breaking suggestions.

### Amendment 7 (2026-11-29)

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

Every Kotlin rule here is a first draft: no Kotlin corpus existed when it was written. A rule
changes only with a labelled row as its reason.

**Known misses** (also in `triage.md`): calls through a typed receiver (`repo.find()` where `repo`
is a constructor property), extension functions outside `dead-code`, overloaded names, anything a
Java file mentions, `sealed` hierarchies with one subclass.

**Later candidates, not built now:** `open` never overridden, a `sealed` type with one subclass, a
type parameter with one instantiation, resolving a receiver through its declared type.
