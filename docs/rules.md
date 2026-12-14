# Writing rules

Fino rules are TOML data, not executable plugins. Start with
`fino skills rules` for the agent workflow and `fino schema rule` for the exact
fields supported by your installed binary. See [configuration](configuration.md)
for project setup.

For the experimental Elixir-shaped authoring layer, see
[patterns](patterns.md). Raw queries remain available for advanced cases.

## Static aliases in queries

`#alias-eq? @module "Library.Tool"` compares a captured alias after resolving
visible `alias` declarations. `#alias-any-of?` accepts several names. Resolution
uses declarations above the capture, supports `as:` and grouped aliases, and
does not leak declarations out of branches or functions. Explicit
`Elixir.` references bypass alias lookup. These predicates do not expand
macros, imports, or expressions such as `__MODULE__`.

`#alias-can-shorten? @module` checks whether the final component of a
qualified alias can serve as a shorter name in its owning module. It checks for
conflicting alias declarations, nested module names, and qualified references
without applying any rewrite.

`#option-true? @options "enabled"` matches an explicit `enabled: true` in
a literal map or list of key-value pairs, including a quoted key. A capture
may also be an argument list containing just that map or list. The predicate
does not check nested maps or evaluate the option value.

## Static SQL predicates

Use `#sql-create-table-missing-column? @sql "column_name"` to check whether a
literal string or `~s`/`~S` sigil contains a PostgreSQL `CREATE TABLE` without
the named column. It checks each statement and ignores SQL comments and
quoted values. The predicate does not resolve interpolation, variables, or
database state. It checks explicit column lists; it does not infer columns
from an inherited table or a query. Pass the exact stored column name: bare
SQL identifiers fold to lowercase, while double-quoted identifiers preserve
case. Unicode escape identifiers (`U&"..."`) are outside this check's scope.

## Module names and source paths

Use `[module_path]` with a query that captures an Elixir module alias as
`@finding`. The filter reports captures whose snake-case components do not match
the file path below its source directory (`lib`, `test`, and so on). The query
chooses which declarations to check; `include` and `exclude` select the files.

```toml
[module_path]
umbrella_dir = "apps"
allow_repeated_basename = true
acronyms = { GraphQL = "graphql" }
```

All settings are optional. `umbrella_dir` treats the application name and its
source directory as path prefixes. `allow_repeated_basename` also accepts
context files such as `lib/shop/cart/cart.ex` for `Shop.Cart`. `acronyms`
defines string replacements before case conversion. Dynamic module names are
not evaluated.

## Author and verify

1. State what should fail and the closest case that should pass.
2. Store one rule in `<rules_dir>/<id>.toml`. The filename must match its
   lowercase kebab-case `id`. Supply an actionable `message`; use `description`
   for the reason and suggested fix. Severity defaults to `error`; `warning`
   reports findings without failing checks.
3. Choose exactly one matcher:

   | Matcher            | Use for        | Finding location             |
   | ------------------ | -------------- | ---------------------------- |
   | `pattern`          | Code shapes    | Whole match or callee        |
   | `query`            | Elixir syntax  | Each `@finding` capture      |
   | `regex`            | Source text    | Each matched substring       |
   | `path_only = true` | File placement | Line 1 of each selected file |

4. Add embedded examples, then validate and test before scanning real code:

   ```sh
   fino validate .fino/rules/no-inspect.toml
   fino test .fino/rules/no-inspect.toml
   fino check lib/example.ex --json
   fino validate
   fino test
   ```

Selected rule paths refer to rule files, not source files. Use `--root` and
`--config` for a project outside the current directory.

## Syntax queries

Inspect the parser's actual tree before writing a query:

```sh
fino tree --code 'IO.inspect(value)'
fino tree lib/example.ex
```

```toml
id = "no-inspect"
message = "Remove the debug inspection."
description = "Debug output can expose values and clutter logs."
query = '''
((dot left: (alias) @_module right: (identifier) @finding)
 (#eq? @_module "IO") (#eq? @finding "inspect"))
'''

[[tests]]
name = "reports inspection"
code = "IO.inspect(value)\n"
expect = [1]

[[tests]]
name = "ignores text in strings"
code = '"IO.inspect(value)"'
expect = []
```

Capture the smallest useful span. Helper captures should start with `_`.
Pipes, calls without parentheses, and function captures have different tree
shapes: test each relevant form. Queries match syntax, not resolved names or
types; the query above does not resolve `alias IO, as: Output`.

Standard tree-sitter text predicates are supported, along with `#count-eq?`,
`#count-gt?`, and `#count-lt?` for named child counts excluding comments.
`(#line-span-gt? @node N)` checks whether the node spans more than `N` physical
line breaks, including blank and comment lines. It uses syntax positions and
works in outer queries, stages, and conditions.
`(#list-items-gt? @node N)` counts immediate items of a `list` or `keywords`
node. Trailing keyword pairs count separately, comments do not count, and
nested lists count as single items. It stops once the threshold is exceeded.
`(#preceding-count-eq? @node N)` and `(#following-count-eq? @node N)`
compare the number of named siblings in that direction, ignoring comments.
The captured node must be named; an anonymous punctuation token cannot match.
The engine indexes a sibling group lazily once per file and evaluation path,
with a work limit. Use these predicates for edge checks, such as the first or
last item of an argument list.
Use [scoped matching](query-stages.md) for per-capture `conditions`, ordered
root-rebased `stages`, and source-text `comparisons`. These are not semantic
analysis or arbitrary AST normalization. When a logical check needs different
pipelines for different syntax forms, keep it in one file with `[[branches]]`.
Each branch has its own query, stages, conditions and comparisons; metadata,
filters, suppressions and examples belong to the rule. Overlapping branches
report the same source range only once.

## Text and path matchers

Regex uses Rust syntax with look-around support. Literal TOML strings (`'...'`
or `'''...'''`) preserve backslashes. `scope = "line"` matches each physical
line separately; the default matches the whole file.

`mask` blanks or removes selected syntax before matching. Finding locations
and syntax scope filters still use the original source. Choose the policy
explicitly: a whitespace check may intentionally ignore literal content but
still check comments. `prefilter` is an optional fast regex on **raw** text,
before masking. It must accept every true match; a bad prefilter silently loses
findings. `match_length` bounds the length of a masked match in bytes, Unicode
scalars (default), or grapheme clusters; consult the rule schema for its shape.

For file placement, combine `path_only = true` with `include`/`exclude` or
`if_path = { regex = '...' }`. Rule filters narrow project selection; they
cannot include files excluded by the project.

## Filters and examples

| Field                           | Effect                                     |
| ------------------------------- | ------------------------------------------ |
| `include`, `exclude`, `if_path` | Narrow eligible root-relative paths        |
| `if_file`, `unless_file`        | Gate the whole file using regex or query   |
| `skip_lines`                    | Drop findings on selected lines            |
| `only_inside`                   | Keep findings inside captured syntax nodes |
| `skip_inside`                   | Drop findings inside captured syntax nodes |
| `limit = "first-per-file"`      | Keep the first match before suppression    |

`only_inside` and `skip_inside` are tree-sitter queries. They use captures
whose names do not start with `_`; `only_inside` requires at least one such
capture. A finding is inside when its start byte is
within a captured node's half-open range. `only_inside` runs first, then
`skip_inside`, then `limit`. Suppression comments apply after the limit.

Each `[[tests]]` needs `name`, valid Elixir `code`, and `expect`: the one-based
line of every finding, repeated for multiple findings on one line. `expect = []`
asserts no findings. `path` defaults to `lib/example.ex`; set it explicitly for
path-filter tests. Cover violations, clean code, near misses, and relevant
comments, literals, multiline forms, pipes, captures, and exclusions.

Avoid broad descendant queries and unbounded regex work when a specific pattern
will do. Compare `fino profile --runs 5` on unchanged files before and after an
optimization. Profiling does not fail on findings or change snapshots.

## Runnable examples

The [example policy](../examples/rules/.fino/config.toml) contains:

- [io-inspect](../examples/rules/.fino/rules/io-inspect.toml): syntax queries,
  argument counts, and a Credo suppression alias.
- [iex-pry](../examples/rules/.fino/rules/iex-pry.toml): a small structural query
  with call, capture, comment, and string examples.
- [trailing-whitespace](../examples/rules/.fino/rules/trailing-whitespace.toml):
  line regex, raw-text prefilter, and literal masking.
- [test-file-location](../examples/rules/.fino/rules/test-file-location.toml):
  path-only matching with explicit test paths.

Run from the repository root:

```sh
fino validate --root examples/rules
fino test --root examples/rules
```

These are generic, opt-in examples, not a bundled default policy. The debug
checks adapt generic Credo built-in migrations; they do not promise complete
Credo parity. In particular, `io-inspect` counts explicit arguments (pipe input
is not an explicit argument), and none of these queries resolves aliases.
The whitespace example checks ASCII spaces/tabs and ignores all supported
literal kinds, rather than reproducing Credo's precise whitespace policy.
