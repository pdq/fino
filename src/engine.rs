//! Loads the project configuration and rule files and compiles them.
use crate::Result;
use crate::model::{
    Condition, Limit, ProjectConfig, ResultUse, RuleFile, RuleTest, Scope, Severity,
};
use crate::query_cache::QueryCompiler;
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tree_sitter::{Language, Query};

pub(crate) enum Matcher {
    /// `query` is compiled for strict loads (validate/test); fast loads compile it in a group.
    Query {
        query: Option<Arc<Query>>,
        capture: Option<u32>,
    },
    Regex(fancy_regex::Regex),
    PathOnly,
}

pub(crate) struct MaskLayer {
    pub nodes: Vec<crate::model::MaskNode>,
    pub query: Option<Arc<Query>>,
    /// Replacement byte; `None` removes masked content.
    pub with: Option<u8>,
    pub fill: bool,
}

pub(crate) struct Cond {
    pub regex: Option<fancy_regex::Regex>,
    pub query: Option<Arc<Query>>,
}

pub struct Rule {
    pub id: String,
    pub message: String,
    pub severity: Severity,
    pub file: PathBuf,
    pub tests: Vec<RuleTest>,
    pub(crate) credo: Option<String>,
    pub(crate) suppressions: std::collections::BTreeMap<String, Vec<String>>,
    pub(crate) if_path: Option<regex::Regex>,
    pub(crate) include: GlobSet,
    pub(crate) exclude: GlobSet,
    pub(crate) matcher: Matcher,
    pub(crate) pattern: Option<crate::pattern::Pattern>,
    pub(crate) result: Option<ResultUse>,
    pub(crate) query_text: Option<String>,
    pub(crate) prefilter: Option<regex::Regex>,
    pub(crate) match_length: Option<crate::text_length::CompiledTextLength>,
    pub(crate) module_path: Option<crate::module_path::ModulePath>,
    pub(crate) scope: Scope,
    pub(crate) masks: Vec<MaskLayer>,
    pub(crate) skip_lines: Option<Cond>,
    pub(crate) only_inside: Option<Arc<Query>>,
    pub(crate) skip_inside: Option<Arc<Query>>,
    pub(crate) if_file: Option<Cond>,
    pub(crate) unless_file: Option<Cond>,
    pub(crate) branches: Vec<Branch>,
    pub(crate) limit: Option<Limit>,
}

pub(crate) struct Branch {
    /// Start byte of this branch's outer query in the rule's combined query text.
    pub start: usize,
    pub pipeline: crate::query_conditions::Pipeline,
    pub suppressions: std::collections::BTreeMap<String, Vec<String>>,
    pub message: Option<String>,
}

impl Rule {
    pub(crate) fn message_for(&self, branch: Option<usize>) -> &str {
        branch
            .and_then(|index| self.branches[index].message.as_deref())
            .unwrap_or(&self.message)
    }

    pub(crate) fn branch_at(&self, offset: usize) -> usize {
        self.branches
            .partition_point(|branch| branch.start <= offset)
            - 1
    }
}

/// Several query rules compiled as one query, so each file is traversed once per group.
pub(crate) struct Group {
    pub query: Arc<Query>,
    pub pattern_rule: Vec<usize>,
    pub pattern_branch: Vec<usize>,
    pub capture: Option<u32>,
}

pub struct Engine {
    pub rules: Vec<Rule>,
    pub(crate) groups: Vec<Group>,
    /// All pattern rules share one candidate traversal, in both loading modes.
    pub(crate) pattern_candidates: Option<Arc<Query>>,
    pub(crate) pattern_routes: crate::pattern_routes::Index,
    /// Cumulative nanoseconds: one slot per rule, then parse, then the combined query pass.
    pub(crate) timings: Vec<std::sync::atomic::AtomicU64>,
    pub config_path: PathBuf,
    pub snapshot_path: PathBuf,
    pub(crate) include: GlobSet,
    pub(crate) exclude: GlobSet,
    pub(crate) credo_directives: bool,
    pub(crate) suppression_dialects: Vec<crate::directives::Dialect>,
}

/// Problems found while compiling one rule file. Warnings never block a run.
#[derive(Debug, Default, serde::Serialize)]
pub struct Problems {
    pub file: String,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

pub(crate) fn language() -> Language {
    tree_sitter_elixir::LANGUAGE.into()
}

pub(crate) fn globs(patterns: &[String]) -> std::result::Result<GlobSet, String> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        builder.add(
            GlobBuilder::new(pattern)
                .literal_separator(true)
                .build()
                .map_err(|e| format!("invalid path glob {pattern:?}: {e}"))?,
        );
    }
    builder.build().map_err(|e| e.to_string())
}

/// Engine predicates on top of tree-sitter's text predicates. Each counts the named,
/// non-comment children of a capture: `(#count-eq? @args 2)`.
pub(crate) const COUNT_PREDICATES: [&str; 3] = ["count-eq?", "count-gt?", "count-lt?"];

#[cfg(test)]
pub(crate) fn compile_query(
    text: &str,
    finding: bool,
) -> std::result::Result<(Arc<Query>, Option<u32>), String> {
    QueryCompiler::default().compile(text, finding)
}

fn compile_regex(text: &str) -> std::result::Result<fancy_regex::Regex, String> {
    fancy_regex::Regex::new(text).map_err(|e| format!("invalid regex {text:?}: {e}"))
}

fn compile_cond(
    name: &str,
    cond: &Option<Condition>,
    errors: &mut Vec<String>,
    compiler: &QueryCompiler,
) -> Option<Cond> {
    let cond = cond.as_ref()?;
    if cond.regex.is_none() && cond.query.is_none() {
        errors.push(format!("{name} needs regex or query"));
        return None;
    }
    let regex = cond.regex.as_deref().and_then(|r| {
        compile_regex(r)
            .map_err(|e| errors.push(format!("{name}: {e}")))
            .ok()
    });
    let query = cond.query.as_deref().and_then(|q| {
        compiler
            .compile(q, false)
            .map(|(q, _)| q)
            .map_err(|e| errors.push(format!("{name}: {e}")))
            .ok()
    });
    Some(Cond { regex, query })
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

/// Parse and compile one rule file, collecting every problem.
pub fn compile_rule(path: &Path) -> (Option<Rule>, Problems) {
    compile_rule_with(path, true, &QueryCompiler::default())
}

/// `strict` compiles each rule's own query; otherwise query rules are compiled later in groups.
pub(crate) fn compile_rule_with(
    path: &Path,
    strict: bool,
    compiler: &QueryCompiler,
) -> (Option<Rule>, Problems) {
    let mut problems = Problems {
        file: path.display().to_string(),
        ..Problems::default()
    };
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) => {
            problems.errors.push(format!("cannot read: {e}"));
            return (None, problems);
        }
    };
    let spec: RuleFile = match toml::from_str(&text) {
        Ok(spec) => spec,
        Err(e) => {
            problems.errors.push(e.to_string().trim().to_string());
            return (None, problems);
        }
    };
    let rule = compile_spec(spec, path, &mut problems, strict, compiler);
    (
        if problems.errors.is_empty() {
            rule
        } else {
            None
        },
        problems,
    )
}

fn compile_spec(
    mut spec: RuleFile,
    path: &Path,
    problems: &mut Problems,
    strict: bool,
    compiler: &QueryCompiler,
) -> Option<Rule> {
    let errors = &mut problems.errors;
    if !valid_id(&spec.id) {
        errors.push(format!(
            "id {:?} must be lowercase letters, digits and single dashes",
            spec.id
        ));
    }
    if path.file_stem().and_then(|s| s.to_str()) != Some(spec.id.as_str()) {
        errors.push(format!("file name must be {}.toml", spec.id));
    }
    if spec.message.trim().is_empty() {
        errors.push("message must not be empty".into());
    }
    let matchers = [
        spec.query.is_some(),
        spec.pattern.is_some(),
        !spec.branches.is_empty(),
        spec.regex.is_some(),
        spec.path_only,
    ]
    .iter()
    .filter(|m| **m)
    .count();
    if matchers != 1 {
        errors.push("set exactly one of pattern, query, branches, regex or path_only".into());
    }
    if spec.report.is_some() && spec.pattern.is_none() {
        errors.push("report only applies to pattern rules".into());
    }
    if spec.result.is_some() && spec.pattern.is_none() {
        errors.push("result only applies to pattern rules".into());
    }
    if !spec.r#where.is_empty() && spec.pattern.is_none() {
        errors.push("where only applies to pattern rules".into());
    }
    if spec.pattern.is_some()
        && (!spec.stages.is_empty() || !spec.conditions.is_empty() || !spec.comparisons.is_empty())
    {
        errors.push("pattern rules cannot use query stages, conditions or comparisons".into());
    }
    let pattern = spec.pattern.as_ref().and_then(|patterns| {
        crate::pattern::Pattern::compile(patterns, spec.report.unwrap_or_default(), &spec.r#where)
            .map_err(|error| errors.push(format!("pattern: {error}")))
            .ok()
    });
    if pattern.is_some() {
        spec.query = Some(crate::pattern::CANDIDATE_QUERY.into());
    }
    if !spec.branches.is_empty()
        && (!spec.stages.is_empty() || !spec.conditions.is_empty() || !spec.comparisons.is_empty())
    {
        errors.push(
            "with branches, put stages, conditions and comparisons inside each branch".into(),
        );
    }
    if spec.regex.is_none()
        && (spec.scope == Scope::Line || spec.mask.is_some() || spec.prefilter.is_some())
    {
        errors.push("scope, mask and prefilter only apply to regex rules".into());
    }
    if spec.regex.is_none() && spec.match_length.is_some() {
        errors.push("match_length only applies to regex rules".into());
    }
    let match_length = spec.match_length.as_ref().and_then(|length| {
        crate::text_length::compile(length)
            .map_err(|error| errors.push(format!("match_length: {error}")))
            .ok()
    });
    let mut masks = Vec::new();
    for (n, mask) in spec.mask.iter().flat_map(|m| m.layers()).enumerate() {
        if mask.nodes.is_empty() && mask.query.is_none() {
            errors.push(format!("mask[{n}] needs nodes or query"));
        }
        if !(mask.with.is_empty()
            || (mask.with.len() == 1 && mask.with.is_ascii() && mask.with != "\n"))
        {
            errors.push(format!(
                "mask[{n}].with must be one ASCII character or \"\""
            ));
        }
        if mask.fill_blank_lines && mask.with.is_empty() {
            errors.push(format!(
                "mask[{n}].fill_blank_lines needs a non-empty `with`"
            ));
        }
        let query = mask.query.as_deref().and_then(|q| {
            compiler
                .compile(q, false)
                .map(|(q, _)| q)
                .map_err(|e| errors.push(format!("mask[{n}]: {e}")))
                .ok()
        });
        masks.push(MaskLayer {
            nodes: mask.nodes.clone(),
            query,
            with: mask.with.as_bytes().first().copied(),
            fill: mask.fill_blank_lines,
        });
    }
    let mut branches = Vec::new();
    if let Some(module_path) = &spec.module_path {
        if spec.pattern.is_some() || (spec.query.is_none() && spec.branches.is_empty()) {
            errors.push("module_path requires query or branches".into());
        }
        if !module_path.valid() {
            errors.push(
                "module_path acronyms and umbrella_dir must be nonempty path components".into(),
            );
        }
    }
    let mut query_text = if pattern.is_some() {
        None
    } else {
        spec.query.clone()
    };
    let matcher = if pattern.is_some() {
        // Source matching is routed through the engine's shared candidate pass.
        Some(Matcher::Query {
            query: None,
            capture: None,
        })
    } else if !spec.branches.is_empty() {
        let mut text = String::new();
        use rayon::prelude::*;
        let compile_branch = |branch: &crate::model::QueryBranch| {
            let mut branch_errors = Vec::new();
            let has_pipeline = !branch.stages.is_empty()
                || !branch.conditions.is_empty()
                || !branch.comparisons.is_empty();
            let mut pipeline = crate::query_conditions::Pipeline::default();
            // Validate boundaries independently: two incomplete branch queries
            // must not repair each other when concatenated for grouped matching.
            match compiler.compile(&branch.query, branch.stages.is_empty()) {
                Ok((query, _)) if has_pipeline => {
                    pipeline = crate::query_conditions::compile(
                        &branch.conditions,
                        &branch.stages,
                        &branch.comparisons,
                        &query,
                        &mut branch_errors,
                        compiler,
                    );
                }
                Ok(_) => {}
                Err(error) => branch_errors.push(error),
            }
            if branch
                .message
                .as_ref()
                .is_some_and(|message| message.trim().is_empty())
            {
                branch_errors.push("message must not be blank".into());
            }
            (pipeline, branch_errors)
        };
        let compiled: Vec<_> = if spec.branches.len() >= 4 {
            spec.branches.par_iter().map(compile_branch).collect()
        } else {
            spec.branches.iter().map(compile_branch).collect()
        };
        for (index, (branch, (pipeline, branch_errors))) in
            spec.branches.iter().zip(compiled).enumerate()
        {
            branches.push(Branch {
                start: text.len(),
                pipeline,
                suppressions: branch.suppressions.clone(),
                message: branch.message.clone(),
            });
            text.push_str(&branch.query);
            text.push('\n');
            errors.extend(
                branch_errors
                    .into_iter()
                    .map(|error| format!("branches[{index}]: {error}")),
            );
        }
        let matcher = if strict {
            compiler
                .compile(&text, false)
                .map(|(query, capture)| Matcher::Query {
                    query: Some(query),
                    capture,
                })
                .map_err(|error| errors.push(error))
                .ok()
        } else {
            Some(Matcher::Query {
                query: None,
                capture: None,
            })
        };
        query_text = Some(text);
        matcher
    } else if let Some(text) = &spec.query {
        if strict
            || !spec.conditions.is_empty()
            || !spec.stages.is_empty()
            || !spec.comparisons.is_empty()
        {
            compiler
                .compile(text, spec.stages.is_empty())
                .map(|(query, capture)| Matcher::Query {
                    query: Some(query),
                    capture,
                })
                .map_err(|e| errors.push(e))
                .ok()
        } else {
            Some(Matcher::Query {
                query: None,
                capture: None,
            })
        }
    } else if let Some(text) = &spec.regex {
        compile_regex(text)
            .map(Matcher::Regex)
            .map_err(|e| errors.push(e))
            .ok()
    } else {
        Some(Matcher::PathOnly)
    };
    let prefilter = spec.prefilter.as_deref().and_then(|p| {
        regex::Regex::new(p)
            .map_err(|e| errors.push(format!("prefilter must be a plain regex: {e}")))
            .ok()
    });
    let include = globs(&spec.include).map_err(|e| errors.push(e)).ok();
    let exclude = globs(&spec.exclude).map_err(|e| errors.push(e)).ok();
    let skip_lines = compile_cond("skip_lines", &spec.skip_lines, errors, compiler);
    let only_inside = spec.only_inside.as_deref().and_then(|q| {
        compiler
            .compile(q, false)
            .and_then(|(query, _)| {
                if query
                    .capture_names()
                    .iter()
                    .all(|name| name.starts_with('_'))
                {
                    return Err("query needs a scope capture without a leading `_`".into());
                }
                Ok(query)
            })
            .map_err(|e| errors.push(format!("only_inside: {e}")))
            .ok()
    });
    let skip_inside = spec.skip_inside.as_deref().and_then(|q| {
        compiler
            .compile(q, false)
            .map(|(q, _)| q)
            .map_err(|e| errors.push(format!("skip_inside: {e}")))
            .ok()
    });
    let if_file = compile_cond("if_file", &spec.if_file, errors, compiler);
    let unless_file = compile_cond("unless_file", &spec.unless_file, errors, compiler);
    let pipeline = if !spec.branches.is_empty()
        || (spec.conditions.is_empty() && spec.stages.is_empty() && spec.comparisons.is_empty())
    {
        crate::query_conditions::Pipeline::default()
    } else if let Some(Matcher::Query {
        query: Some(query), ..
    }) = &matcher
    {
        crate::query_conditions::compile(
            &spec.conditions,
            &spec.stages,
            &spec.comparisons,
            query,
            errors,
            compiler,
        )
    } else {
        errors.push(if !spec.conditions.is_empty() {
            "conditions require a valid outer query".into()
        } else {
            "stages and comparisons require a valid outer query".into()
        });
        crate::query_conditions::Pipeline::default()
    };
    if spec.branches.is_empty() && spec.query.is_some() {
        branches.push(Branch {
            start: 0,
            pipeline,
            suppressions: Default::default(),
            message: None,
        });
    }
    let if_path = spec.if_path.as_ref().and_then(|condition| {
        if condition.regex.trim().is_empty() {
            errors.push("if_path.regex must not be empty".into());
            return None;
        }
        regex::Regex::new(&condition.regex)
            .map_err(|e| errors.push(format!("if_path.regex: {e}")))
            .ok()
    });
    for suppressions in spec
        .compat
        .iter()
        .map(|compat| &compat.suppressions)
        .chain(spec.branches.iter().map(|branch| &branch.suppressions))
    {
        for (dialect, aliases) in suppressions {
            if !valid_id(dialect)
                || aliases.is_empty()
                || aliases
                    .iter()
                    .any(|alias| alias.is_empty() || alias.chars().any(char::is_whitespace))
            {
                errors.push(
                    "suppression aliases need a valid dialect id and nonempty single-token targets"
                        .into(),
                );
            }
        }
    }
    for (n, test) in spec.tests.iter().enumerate() {
        if test.expect.contains(&0) {
            errors.push(format!(
                "tests[{n}] ({}): expect uses one-based lines",
                test.name
            ));
        }
        if crate::snapshot::valid_relative_path(&test.path).not() {
            errors.push(format!("tests[{n}] ({}): path must be relative", test.name));
        }
    }
    if spec.tests.is_empty() {
        problems
            .warnings
            .push("no tests; add [[tests]] with a finding and a clean example".into());
    } else {
        if spec.tests.iter().all(|t| t.expect.is_empty()) {
            problems.warnings.push("no test expects a finding".into());
        }
        if spec.tests.iter().all(|t| !t.expect.is_empty()) {
            problems.warnings.push("no clean (expect = []) test".into());
        }
    }
    if !problems.errors.is_empty() {
        return None;
    }
    Some(Rule {
        id: spec.id,
        message: spec.message,
        severity: spec.severity,
        file: path.to_path_buf(),
        tests: spec.tests,
        credo: spec.compat.as_ref().and_then(|c| c.credo.clone()),
        suppressions: spec.compat.map(|c| c.suppressions).unwrap_or_default(),
        if_path,
        include: include?,
        exclude: exclude?,
        matcher: matcher?,
        pattern,
        result: spec.result,
        query_text,
        prefilter,
        match_length,
        module_path: spec.module_path,
        scope: spec.scope,
        masks,
        skip_lines,
        only_inside,
        skip_inside,
        if_file,
        unless_file,
        branches,
        limit: spec.limit,
    })
}

use std::ops::Not;

/// Every `*.toml` file in the rules directory, sorted.
pub fn rule_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files: Vec<_> = fs::read_dir(dir)
        .map_err(|e| format!("cannot read rules directory {}: {e}", dir.display()))?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "toml"))
        .collect();
    files.sort();
    Ok(files)
}

pub fn load_config(path: &Path) -> Result<ProjectConfig> {
    let text =
        fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    toml::from_str(&text)
        .map_err(|e| format!("invalid {}: {}", path.display(), e.to_string().trim()))
}

impl Engine {
    /// Load configuration and compile rules. `only` restricts loading to these rule files.
    /// Strict: every rule's own query is compiled (validate, test).
    pub fn load(
        config_path: &Path,
        only: Option<&[PathBuf]>,
    ) -> std::result::Result<(Self, Vec<Problems>), String> {
        Self::load_with(config_path, only, true)
    }

    /// For linting: query rules are compiled only in parallel groups.
    pub fn load_fast(config_path: &Path) -> std::result::Result<(Self, Vec<Problems>), String> {
        Self::load_with(config_path, None, false)
    }

    fn load_with(
        config_path: &Path,
        only: Option<&[PathBuf]>,
        strict: bool,
    ) -> std::result::Result<(Self, Vec<Problems>), String> {
        let config = load_config(config_path)?;
        let mut dialect_ids = BTreeSet::new();
        let mut suppression_dialects = Vec::new();
        for dialect in &config.suppression_dialects {
            if !valid_id(&dialect.id) || !dialect_ids.insert(dialect.id.as_str()) {
                return Err("suppression dialect ids must be valid and unique".into());
            }
            suppression_dialects.push(crate::directives::Dialect::compile(dialect)?);
        }
        let dir = config_path.parent().unwrap_or_else(|| Path::new("."));
        let files = match only {
            Some(files) => files.to_vec(),
            None => rule_files(&dir.join(&config.rules_dir))?,
        };
        let mut rules = Vec::new();
        let mut problems = Vec::new();
        let mut ids = BTreeSet::new();
        use rayon::prelude::*;
        let compiler = if files.len() > 1 {
            QueryCompiler::with_shared_grammar()
        } else {
            QueryCompiler::default()
        };
        let compiled: Vec<_> = files
            .par_iter()
            .map(|file| compile_rule_with(file, strict, &compiler))
            .collect();
        for (rule, mut found) in compiled {
            if let Some(rule) = rule {
                for dialect in rule.suppressions.keys().chain(
                    rule.branches
                        .iter()
                        .flat_map(|branch| branch.suppressions.keys()),
                ) {
                    if !dialect_ids.contains(dialect.as_str()) {
                        found
                            .errors
                            .push(format!("unknown suppression dialect {dialect:?}"));
                    }
                }
                if !found.errors.is_empty() {
                    problems.push(found);
                    continue;
                }
                if ids.insert(rule.id.clone()) {
                    rules.push(rule);
                } else {
                    found.errors.push(format!("duplicate rule id {}", rule.id));
                }
            }
            problems.push(found);
        }
        if problems.iter().all(|p| p.errors.is_empty()) && config.include.is_empty() {
            return Err("config include must not be empty".into());
        }
        let groups = if strict {
            Vec::new()
        } else {
            group_queries(&rules, &mut problems, &compiler)
        };
        let pattern_candidates = if rules.iter().any(|rule| rule.pattern.is_some()) {
            let query = crate::pattern::Pattern::candidate_query(
                rules.iter().filter_map(|rule| rule.pattern.as_ref()),
            );
            Some(compiler.compile(&query, true)?.0)
        } else {
            None
        };
        let mut pattern_routes = crate::pattern_routes::Index::default();
        for (index, rule) in rules.iter().enumerate() {
            if let Some(pattern) = &rule.pattern {
                for signature in pattern.signatures() {
                    pattern_routes.add(signature, index);
                }
            }
        }
        let timings = (0..rules.len() + 2)
            .map(|_| std::sync::atomic::AtomicU64::new(0))
            .collect();
        let engine = Self {
            rules,
            groups,
            pattern_candidates,
            pattern_routes,
            timings,
            config_path: config_path.to_path_buf(),
            snapshot_path: dir.join(&config.snapshot_file),
            include: globs(&config.include)?,
            exclude: globs(&config.exclude)?,
            credo_directives: config.compat.credo_directives,
            suppression_dialects,
        };
        Ok((engine, problems))
    }

    /// Cumulative time per rule, plus parsing and the shared query pass, slowest first.
    pub fn timings(&self) -> Vec<(String, std::time::Duration)> {
        use std::sync::atomic::Ordering::Relaxed;
        let names = self
            .rules
            .iter()
            .map(|r| r.id.clone())
            .chain(["(parse)".into(), "(query pass)".into()]);
        let mut rows: Vec<_> = names
            .zip(&self.timings)
            .map(|(name, nanos)| (name, std::time::Duration::from_nanos(nanos.load(Relaxed))))
            .collect();
        rows.sort_by_key(|row| std::cmp::Reverse(row.1));
        rows
    }

    pub fn rule_ids(&self) -> impl Iterator<Item = &str> {
        self.rules.iter().map(|r| r.id.as_str())
    }
}

/// Compile query rules in a few groups, in parallel. A group that fails is recompiled
/// rule by rule so errors point at the right file.
fn group_queries(
    rules: &[Rule],
    problems: &mut [Problems],
    compiler: &QueryCompiler,
) -> Vec<Group> {
    use rayon::prelude::*;
    let query_rules: Vec<usize> = (0..rules.len())
        .filter(|&i| rules[i].query_text.is_some())
        .collect();
    if query_rules.is_empty() {
        return Vec::new();
    }
    let count = rayon::current_num_threads()
        .clamp(1, 8)
        .min(query_rules.len());
    // Balance groups by query length, a rough proxy for compile cost.
    let mut bins: Vec<(usize, Vec<usize>)> = vec![(0, Vec::new()); count];
    let mut by_size = query_rules.clone();
    by_size
        .sort_by_key(|&i| std::cmp::Reverse(rules[i].query_text.as_ref().map_or(0, String::len)));
    for i in by_size {
        let bin = bins.iter_mut().min_by_key(|b| b.0).expect("non-empty");
        bin.0 += rules[i].query_text.as_ref().map_or(0, String::len);
        bin.1.push(i);
    }
    let compiled: Vec<std::result::Result<Group, Vec<usize>>> = bins
        .into_par_iter()
        .map(|(_, members)| compile_group(rules, &members, compiler).ok_or(members))
        .collect();
    let mut groups = Vec::new();
    for result in compiled {
        match result {
            Ok(group) => groups.push(group),
            Err(members) => {
                for i in members {
                    // A bad member must not make valid neighbors look invalid.
                    if let Some(group) = compile_group(rules, &[i], compiler) {
                        groups.push(group);
                        continue;
                    }
                    let text = rules[i].query_text.as_deref().unwrap_or_default();
                    let error = compiler
                        .compile(text, true)
                        .err()
                        .unwrap_or_else(|| "query could not be grouped".into());
                    if let Some(found) = problems
                        .iter_mut()
                        .find(|p| Path::new(&p.file) == rules[i].file)
                    {
                        found.errors.push(error);
                    }
                }
            }
        }
    }
    groups
}

fn compile_group(rules: &[Rule], members: &[usize], compiler: &QueryCompiler) -> Option<Group> {
    let mut text = String::new();
    let mut spans = Vec::new();
    for &i in members {
        let start = text.len();
        text.push_str(rules[i].query_text.as_deref()?);
        text.push('\n');
        spans.push((start, text.len(), i));
    }
    let (query, capture) = compiler.compile(&text, false).ok()?;
    let mut pattern_rule = Vec::with_capacity(query.pattern_count());
    let mut pattern_branch = Vec::with_capacity(query.pattern_count());
    let mut has_finding = BTreeSet::new();
    for pattern in 0..query.pattern_count() {
        let offset = query.start_byte_for_pattern(pattern);
        let &(start, _, rule) = spans.iter().find(|(s, e, _)| (*s..*e).contains(&offset))?;
        let branch = rules[rule].branch_at(offset - start);
        if capture.is_some_and(|capture| {
            query.capture_quantifiers(pattern)[capture as usize]
                != tree_sitter::CaptureQuantifier::Zero
        }) {
            has_finding.insert((rule, branch));
        }
        pattern_rule.push(rule);
        pattern_branch.push(branch);
    }
    // Every rule needs an outer @finding or a validated stage-created finding.
    members
        .iter()
        .all(|&i| {
            rules[i]
                .branches
                .iter()
                .enumerate()
                .all(|(branch, b)| has_finding.contains(&(i, branch)) || b.pipeline.stage_finding)
        })
        .then_some(Group {
            query,
            pattern_rule,
            pattern_branch,
            capture,
        })
}
