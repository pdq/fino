//! On-disk formats. These types are the single source of truth for parsing and
//! for the published JSON Schemas (`fino schema rule|config`).
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Project configuration, normally `.fino/config.toml`.
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectConfig {
    /// Root-relative globs of files to lint. Default: all `.ex` and `.exs` files.
    #[serde(default = "default_includes")]
    pub include: Vec<String>,
    /// Root-relative globs excluded from every rule. Directory globs also exclude their contents.
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Directory containing one rule per `<id>.toml` file, relative to this config file.
    #[serde(default = "default_rules_dir")]
    pub rules_dir: String,
    /// Committable violation snapshot, relative to this config file.
    #[serde(default = "default_snapshot_file")]
    pub snapshot_file: String,
    /// Compatibility switches for migrating from other linters.
    #[serde(default)]
    pub compat: ProjectCompat,
    /// External suppression syntax. Only suppresses rules declaring aliases for the dialect.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suppression_dialects: Vec<SuppressionDialect>,
}

/// Data-defined suppression syntax. Each regex must capture a nonempty `targets` group.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SuppressionDialect {
    #[schemars(regex(pattern = r"^[a-z0-9]+(-[a-z0-9]+)*$"))]
    pub id: String,
    /// Rust regex matching file-wide directives. Capture whitespace-separated targets as `targets`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// Regex matching directives that suppress the following physical line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_line: Option<String>,
    /// Explicit legacy mode: scan raw source lines, including strings, instead of comments.
    #[serde(default)]
    pub raw_text: bool,
    /// Normalize hyphens to underscores in both directive targets and rule aliases.
    #[serde(default)]
    pub normalize_hyphens: bool,
    /// Advance next-line directives over consecutive recognized next-line directives.
    #[serde(default)]
    pub advance_consecutive: bool,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectCompat {
    /// Honor `# credo:disable-for-this-file`, `-for-next-line`, `-for-previous-line` and
    /// `-for-lines:N` comments for rules that declare `compat.credo`.
    #[serde(default)]
    pub credo_directives: bool,
}

pub fn default_includes() -> Vec<String> {
    vec!["**/*.ex".into(), "**/*.exs".into()]
}
fn default_rules_dir() -> String {
    "rules".into()
}
fn default_snapshot_file() -> String {
    "snapshot.jsonl".into()
}

/// One lint rule. Store each rule in `<rules_dir>/<id>.toml`.
///
/// Exactly one matcher is required: `pattern`, `query`, `branches`, `regex` or `path_only`.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuleFile {
    /// Unique id: lowercase letters, digits and dashes. Must equal the file name without `.toml`.
    #[schemars(regex(pattern = r"^[a-z0-9]+(-[a-z0-9]+)*$"))]
    pub id: String,
    /// Message reported for each finding.
    pub message: String,
    /// Optional longer explanation: why the rule exists and how to fix findings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// New `error` findings fail checks; `warning` findings are only reported.
    #[serde(default)]
    pub severity: Severity,
    /// Only lint files matching these root-relative globs (default: every configured file).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<String>,
    /// Skip files matching these root-relative globs. Directory globs also exclude their contents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,

    /// Tree-sitter query over the Elixir syntax tree. Each `@finding` capture is one finding.
    /// Without an outer `@finding`, an ordered stage must export `finding` instead.
    /// Run `fino tree FILE` to see node kinds and field names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Experimental Elixir-shaped structural pattern, or alternative patterns.
    /// Named variables capture expressions; underscore-prefixed variables are wildcards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<Patterns>,
    /// Location to report for a pattern match. Only valid with `pattern`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<PatternReport>,
    /// Only match a pattern whose original expression has this result use.
    /// Unknown macro or scope semantics never count as discarded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<ResultUse>,
    /// Optional syntax constraints on named pattern captures.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub r#where: std::collections::BTreeMap<String, PatternCaptureKind>,
    /// Alternative query pipelines for one logical rule. Findings with the same
    /// source range and message are reported once when several branches match.
    /// Cannot be combined with top-level query, stages, conditions or comparisons.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branches: Vec<QueryBranch>,
    /// Regular expression (Rust syntax plus look-around). Each match is one finding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regex: Option<String>,
    /// Report one finding at line 1 of every selected file. Use with `include`/`exclude`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub path_only: bool,

    /// For a syntax query: report captured Elixir module names that do not
    /// match the source path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module_path: Option<crate::module_path::ModulePath>,

    /// For `regex`: an optional fast regex (no look-around) checked on the raw, unmasked line
    /// (`scope = "line"`) or file before masking and `regex` run. Purely an optimization:
    /// it must match the raw text whenever `regex` matches the masked text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefilter: Option<String>,
    /// For `regex`: inclusive length bounds on each matched substring after masking.
    /// Measures bytes, Unicode scalars (default), or extended grapheme clusters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_length: Option<crate::text_length::TextLength>,
    /// For `regex`: match the whole file (default) or each line separately.
    #[serde(default)]
    pub scope: Scope,
    /// For `regex`: blank or remove syntax (strings, comments, ...) before matching.
    /// One mask, or a list of masks applied in order (later masks win).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask: Option<Masks>,
    /// Drop findings on lines matching this condition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_lines: Option<Condition>,
    /// Keep findings whose start is inside a node captured by this tree-sitter query
    /// (captures not starting with `_`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub only_inside: Option<String>,
    /// Drop findings located inside nodes captured by this tree-sitter query
    /// (captures not starting with `_`), e.g. everything inside `quote do ... end`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_inside: Option<String>,
    /// Only lint files where this condition matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_file: Option<Condition>,
    /// Skip files where this condition matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unless_file: Option<Condition>,
    /// ANDed conditions on one capture of each outer query match. Query rules only.
    /// Missing or repeated outer captures reject the match. Auxiliary captures stay local.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<QueryCondition>,
    /// Ordered root-only queries over captured nodes. Exports feed later stages and conditions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stages: Vec<QueryStage>,
    /// ANDed source-text comparisons after stages. Missing or repeated bindings reject the match.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comparisons: Vec<BindingComparison>,
    /// Only lint root-relative paths matching this Rust regex (in addition to include/exclude globs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_path: Option<PathCondition>,
    /// Limit findings per file. Applied before suppression comments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<Limit>,
    /// Names this rule has in other linters, for suppression-comment compatibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compat: Option<RuleCompat>,

    /// Examples run by `fino test`. Include at least one finding and one clean case.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tests: Vec<RuleTest>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum Patterns {
    One(String),
    Many(Vec<String>),
}

impl Patterns {
    pub fn alternatives(&self) -> &[String] {
        match self {
            Self::One(pattern) => std::slice::from_ref(pattern),
            Self::Many(patterns) => patterns,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PatternReport {
    #[default]
    Match,
    /// The original function-name token of a local or remote call.
    Callee,
    /// The original unary/binary operator token. Only valid for operator-root patterns.
    Operator,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ResultUse {
    /// A non-returned statement in a recognized executable scope.
    Discarded,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PatternCaptureKind {
    /// A syntactic variable node, not proof of binding or purity.
    /// Elixir can resolve an otherwise unbound bare identifier as a zero-arity call.
    Variable,
    /// A static atom, including `true`, `false`, and `nil`.
    Atom,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    #[default]
    Error,
    Warning,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    #[default]
    File,
    Line,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Limit {
    /// Keep only the first finding in each file.
    FirstPerFile,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum Masks {
    One(Mask),
    Many(Vec<Mask>),
}

impl Masks {
    pub fn layers(&self) -> &[Mask] {
        match self {
            Masks::One(mask) => std::slice::from_ref(mask),
            Masks::Many(masks) => masks,
        }
    }
}

/// Replace syntax content before regex matching. Newlines are always kept, so line
/// numbers do not change. Delimiters (quotes, `~r/`, ...) are kept.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Mask {
    /// Syntax to mask.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<MaskNode>,
    /// Tree-sitter query selecting more nodes to mask (captures not starting with `_`).
    /// Quoted nodes (strings, sigils, ...) mask their content; other nodes mask entirely.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Replacement for each masked byte: one ASCII character, or "" to remove the content.
    #[serde(default = "default_mask_with")]
    pub with: String,
    /// Also put `with` on empty lines inside masked content, so they no longer look blank.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fill_blank_lines: bool,
}

fn default_mask_with() -> String {
    " ".into()
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum MaskNode {
    /// Content of "strings" and """heredocs""", including interpolations.
    String,
    /// Content of 'charlists' and '''charlist heredocs'''.
    Charlist,
    /// Content of sigils such as ~r/.../ and ~s(...).
    Sigil,
    /// Content of quoted atoms (:"a b") and quoted keyword keys ("a b": 1).
    QuotedAtom,
    /// Entire comments, including the `#`.
    Comment,
}

/// A condition matches when any given matcher matches. At least one is required.
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Condition {
    /// Regex. For `skip_lines` it runs on each (masked) line; otherwise on the raw file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regex: Option<String>,
    /// Tree-sitter query. For `skip_lines`, lines where a non-`_` capture starts match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
}

/// One alternative query pipeline. Bindings are local to this branch.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QueryBranch {
    pub query: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stages: Vec<QueryStage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<QueryCondition>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comparisons: Vec<BindingComparison>,
    /// Suppression targets that apply only to findings produced by this branch.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub suppressions: std::collections::BTreeMap<String, Vec<String>>,
    /// Override the rule's error message for this branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// A query evaluated inside exactly one captured node, without exporting captures.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QueryCondition {
    /// Outer capture or stage export name, without `@`.
    pub capture: String,
    /// Tree-sitter-recognized single-root patterns; no @finding capture is required.
    /// Optimized wildcard-parent roots with children are unsupported; name the parent kind.
    pub query: String,
    /// Search the capture's subtree (default), root, children, ancestors, or preceding siblings.
    #[serde(default)]
    pub relation: QueryRelation,
    /// Minimum matching nodes for children, ancestors, and preceding siblings.
    #[serde(default = "default_min_matches")]
    #[schemars(range(min = 1))]
    pub min_matches: usize,
    /// Stop before a matching node. Supported for ancestors and preceding siblings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_at: Option<String>,
    /// Singleton wrapper kinds to remove from each child root.
    #[serde(default)]
    pub unwrap_singleton: Vec<String>,
    /// Child kinds ignored when unwrapping. Defaults to comments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore_children: Option<Vec<String>>,
    /// Require a valid witness, or require exhaustive absence of witnesses.
    pub expect: QueryExpectation,
}

fn default_min_matches() -> usize {
    1
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum QueryRelation {
    #[default]
    DescendantOrSelf,
    Root,
    Children,
    Ancestors,
    PrecedingSiblings,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum QueryExpectation {
    Exists,
    Absent,
}

/// A root-only query after explicitly selected singleton wrappers are removed.
/// Zero matches rejects the outer match; multiple matches fail the file.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QueryStage {
    /// Exactly one outer capture or earlier stage export, without `@`.
    pub from: String,
    /// Tree-sitter-recognized single-root patterns. Every export occurs once per pattern.
    /// Optimized wildcard-parent roots with children are unsupported; name the parent kind.
    pub query: String,
    /// Only root matching is supported; this does not search arbitrary descendants.
    #[serde(default)]
    pub relation: StageRelation,
    /// Named node kinds to unwrap repeatedly when they have exactly one non-ignored named child.
    #[serde(default)]
    pub unwrap_singleton: Vec<String>,
    /// Named child kinds ignored during unwrapping only. Defaults to comments.
    #[serde(default = "default_ignored_children")]
    pub ignore_children: Vec<String>,
    /// Local capture names made available to later stages, comparisons, and conditions.
    /// Names cannot collide with outer captures or earlier exports. Export `finding` only
    /// when the outer query has none; its actual captured span becomes the finding.
    #[serde(default)]
    pub export: Vec<String>,
}

fn default_ignored_children() -> Vec<String> {
    vec!["comment".into()]
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum StageRelation {
    #[default]
    Root,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BindingComparison {
    /// Outer capture or stage export name, without `@`.
    pub left: String,
    /// Outer capture or stage export name, without `@`.
    pub right: String,
    /// Literal text prepended to the left capture before comparison.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub left_prefix: String,
    /// Literal text prepended to the right capture before comparison.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub right_prefix: String,
    pub operator: BindingOperator,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BindingOperator {
    TextEq,
    TextNotEq,
    /// Lexical source order after ASCII lowercasing. Does not use locale collation.
    AsciiCaseGt,
    /// The right node starts on the physical line after the left node ends.
    NextLine,
    // Compare captured source text after canonical Unicode composition (NFC).
    NfcEq,
    NfcNotEq,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuleCompat {
    /// Fully qualified Credo check name, e.g. `Credo.Check.Warning.IoInspect`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credo: Option<String>,
    /// Dialect id to accepted target aliases. Targets are whitespace-separated, not rule ids.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub suppressions: std::collections::BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PathCondition {
    pub regex: String,
}

/// An example source file and the lines where the rule must report findings.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuleTest {
    /// What the example demonstrates.
    pub name: String,
    /// Path the example pretends to have; matters for `include`/`exclude`.
    #[serde(default = "default_test_path")]
    pub path: String,
    /// Elixir source to lint.
    pub code: String,
    /// One-based line of every expected finding, repeated for several findings on one line.
    /// Use `[]` for a clean example.
    pub expect: Vec<usize>,
}

fn default_test_path() -> String {
    "lib/example.ex".into()
}
