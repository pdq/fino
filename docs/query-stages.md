# Scoped matching

Tree-sitter queries match concrete syntax. A post-match predicate cannot recover
a node that the original structural query never captured. Stages address this
by capturing an expression slot first, then matching its selected root.

## Alternative pipelines in one rule

Use `[[branches]]` when different syntax forms need different pipelines. The rule
still has one id, message, severity, set of examples and suppression identity.

```toml
id = "marked-value"
message = "Use a different value."

[[branches]]
query = '((identifier) @finding (#eq? @finding "marker"))'

[[branches]]
query = '((call target: (identifier) @_target (arguments (_) @_value)) (#eq? @_target "emit"))'

[[branches.stages]]
from = "_value"
unwrap_singleton = ["block"]
query = '((identifier) @finding (#eq? @finding "marker"))'
export = ["finding"]

[[tests]]
name = "overlapping branches report one finding"
code = "emit(marker)"
expect = [1]
```

Each branch requires its own `query` and can have `stages`, `conditions` and
`comparisons`. Bindings cannot cross branches. Branches are alternatives: all
successful branches contribute findings, with identical ranges and messages
reported once. Different ranges on the same line remain separate. Branch order
does not select the first successful branch.

An optional branch `message` overrides the rule message. Findings at the same
range with different messages remain separate. In `[branches.suppressions]`,
map a configured suppression dialect to aliases for that branch only. These
waivers apply before deduplication and rule limits. Rule-level and native
suppressions still apply to every branch.

Do not combine `branches` with a top-level `query`, `regex`, `path_only`, `stages`,
`conditions` or `comparisons`. Keep shared file/path filters, `skip_lines`,
`only_inside`, `skip_inside`, `limit`, compatibility aliases and tests at rule level. They apply
to the union of branch findings. `first-per-file` is one finding across the whole
rule, not one per branch; limits still apply before suppression comments.

Validation checks every branch, including branches that never match. A branch
error fails the file rather than returning partial findings from its siblings.
Branches share the existing per-file query-work budgets and participate in the
same grouped traversal as ordinary query rules. Existing single-query files
keep their syntax and behavior.

## Root stages

```toml
id = "marked-argument"
message = "Use a different argument."
query = '''
((call target: (identifier) @_target
       (arguments (_) @_expression) @_args) @finding
 (#eq? @_target "emit") (#count-eq? @_args 1))
'''

[[stages]]
from = "_expression"
relation = "root"
unwrap_singleton = ["block"]
ignore_children = ["comment"]
query = '((identifier) @_leaf (#eq? @_leaf "marker"))'
export = ["_leaf"]
```

The stage repeatedly unwraps a listed node only when exactly one named child
remains after ignoring the specified child types. Empty and multiple-child
containers remain intact. This handles arbitrary wrapper depth without writing
one query alternative per depth. It is not general AST normalization: select
wrapper kinds deliberately.

The stage query must match the selected root, not an arbitrary descendant.
Captures inside that rooted pattern may refer to descendants or anonymous tokens.
Exports become available to later stages, comparisons and conditions. Unknown
bindings, forward references and name collisions fail validation.

An outer query may omit `@finding` if a stage exports `finding`. Its original
source span then determines the diagnostic. A stage cannot overwrite an existing
outer finding. Failed stages produce no finding; ambiguous multiple stage matches
are errors, not an arbitrary first result.

## Scoped conditions

```toml
[[conditions]]
capture = "_leaf"
relation = "root"
query = '((identifier) @value (#eq? @value "marker"))'
expect = "exists"
```

Conditions are ANDed after stages and comparisons. `relation` defaults to
`descendant-or-self`; `root` restricts matching to the captured node. `expect`
can be `exists` or `absent`. Condition captures stay local. The referenced scope
must contain exactly one binding; missing or repeated bindings reject the outer
match rather than making an absence test vacuously succeed.

`relation = "children"` matches the root of each immediate named child of the
scope. `min_matches` is a positive integer, defaulting to 1. Each child counts
at most once, even when several patterns match. `exists` requires at least the
threshold; `absent` requires fewer.

```toml
[[conditions]]
capture = "_scope"
relation = "children"
query = "(identifier)"
min_matches = 2
unwrap_singleton = ["block"]
expect = "exists"
```

`relation = "ancestors"` starts at the capture's parent and tests each
ancestor's root. `min_matches` counts matching ancestors, skipping intervening
nodes that do not match. An optional `stop_at` query ends the walk before the
first ancestor it matches, even if that ancestor also matches `query`.

`relation = "preceding-siblings"` walks earlier named siblings from nearest to
farthest. Each sibling counts at most once. Like `ancestors`, it accepts
`min_matches` and an optional `stop_at` query. For example, a rule can search
backward from `@doc` for `@impl` and stop at the first node outside the
annotation group. Comments are named siblings and can participate in either
query.

For each child, `unwrap_singleton` uses the same repeated singleton-wrapper
normalization as stages. `ignore_children` controls which named children are
ignored during unwrapping and defaults to `["comment"]`. The query still
matches only the resulting root, not arbitrary descendants. The unwrapping
options are only allowed for `children`.

## Decoded names and atoms

Do not enumerate Elixir escape spellings in a regular expression. Use:

```toml
query = '''
((call target: (dot right: (_) @_name) (arguments (_) @_value)) @finding
  (#name-eq? @_name "filter")
  (#atom-eq? @_value "false"))
'''
```

`name-eq?` matches identifiers and static quoted remote names, including hex and
Unicode escapes and escaped newlines. `name-any-of?` accepts several names.
`atom-eq?` matches atoms, booleans, nil and keyword keys; `atom-any-of?` accepts
several values. These predicates do not confuse a string with an atom.
Interpolated values and unsupported literal forms do not match. No source is
executed. Ordinary `eq?` still compares source text exactly.

Use TOML literal strings (`'...'` or `'''...'''`) for queries to avoid a second
layer of backslash escaping. Query-string and regex escaping still applies, so
prefer decoded predicates for semantic names.

## Cross-stage comparisons

```toml
[[comparisons]]
left = "_left"
right = "_right"
operator = "text-eq"
```

`text-not-eq` is also supported. These compare captured source text, not decoded
literal values or ASTs with metadata removed. Ordinary query `#eq?` predicates
continue to operate within their own query.

Use `nfc-eq` or `nfc-not-eq` to compare captured text after Unicode canonical
normalization (NFC), for example composed and decomposed spellings of an
identifier. This is opt-in: ordinary `text-eq` stays byte-exact. NFC comparison
does not fold case, apply compatibility normalization, decode literal escapes,
or compare ASTs. Normalization charges both captures' byte lengths against the
per-file predicate-work budget and fails closed on exhaustion.

Use `ascii-case-gt` for lexical order after ASCII lowercasing (not locale
collation). `next-line` checks whether the right capture starts one physical
line after the left capture ends. It does not imply syntax adjacency, and it
does not accept text prefixes.

Optional `left_prefix` and `right_prefix` strings prepend literal text to the
respective capture before comparison. This can relate names that use different
surface prefixes without enumerating the possible names. Prefixes work with text
operators and participate in NFC normalization as part of the complete
text, including composition across the prefix boundary. Prefixed comparisons
charge both prefixes and captures to the predicate-work budget; they stream the
comparison rather than allocating concatenated strings.

During each engine load, identical query text compiles once and is shared across
rules and branches. Parallel loaders share the same compilation, including
errors. Caller-specific requirements and branch bindings remain independent.
There is no global or persistent cache: the next load reads the current rules.
Wrapper resolution and scoped results are cached per scanned file.
Query overflow, work-budget exhaustion and ambiguous stages fail the file; they
never establish a successful negative condition. Rules without these features
retain the legacy matcher fast path.

Name the parent kind in auxiliary queries. Wildcard parents with children, such
as `(_ (identifier) @item)`, are explicitly unsupported because Tree-sitter can
optimize away their root. Leaf wildcards remain supported.

Auxiliary matching also has per-file candidate and predicate-work limits, cached
child counts, native progress cancellation, a two-second per-query deadline and
a five-second cumulative execution deadline. Exhaustion is an error, not a clean
match or a successful absence test.
