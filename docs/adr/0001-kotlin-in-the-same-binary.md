# 0001: Kotlin in the same binary

Status: accepted (2026-11-29)

## Decision

The one `dermestes` binary reads Kotlin (`.kt`) as well as Python, with the
same four checks. It did not become a second tool, a workspace of crates, or a
`Language` trait with two implementations. The index picks an extractor by
file extension; the checks read the same `Index` types for both languages; a
repository with both languages gets one index per language and one sorted
list of findings. The rules are amendment 7 of the constitution.

Reason: the same over-abstraction turned up in the Kotlin services next to the
Python ones, and no Kotlin tool counts users this way. The checks never read a
syntax node, so a second language costs an extractor, not a second set of
checks.

## Cost

- A second extractor (tree-sitter Kotlin) and a per-package name table, since
  a Kotlin package is many files where a Python module is one.
- A second set of precision guards: every guard that names a Python construct
  needed a Kotlin counterpart, and Kotlin added its own (overloads, other JVM
  callers, extension functions).
- A second set of fixtures and labelled rows. The Kotlin rules started without
  a corpus, so their precision was unknown until the labelling gates.
- One more grammar to compile, in build time and binary size.
- Without a type server, a call through a typed receiver (`repo.find()`) does
  not resolve. In Kotlin that is most method calls, so recall is lower than
  in Python.

## Revisit when

- The checks stop sharing code: a check grows a `match` on the language in
  more than a guard or two, or a Kotlin fix keeps breaking Python fixtures.
- The Kotlin grammar's parse failures stay high (above about 1 % of files on
  real repositories), because a skipped file hides its callers.
- A third language is asked for. Two extractors behind a `match` is a choice;
  three is a pattern that may want a different shape.
