//! Resolve static Elixir aliases visible at a source location.
use crate::Result;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

#[derive(Default)]
pub(crate) struct AliasFacts<'tree> {
    // Build each lexical scope once, including scopes with no aliases.
    scopes: HashMap<usize, HashMap<String, Vec<Declaration<'tree>>>>,
    collisions: HashMap<usize, HashMap<String, bool>>,
}

#[derive(Clone, Copy)]
struct Declaration<'tree> {
    node: Node<'tree>,
    target: Node<'tree>,
    grouped_tail: Option<Node<'tree>>,
}

pub(crate) fn resolve<'tree, 'a>(
    position: Node<'tree>,
    text: &'a [u8],
    facts: &mut AliasFacts<'tree>,
    mut account: impl FnMut(usize) -> Result<()>,
) -> Result<Option<Cow<'a, str>>> {
    let Some(name) = alias_name(position, text) else {
        return Ok(None);
    };
    resolve_from(position, name, Vec::new(), text, facts, &mut account).map(Some)
}

fn resolve_from<'tree, 'a>(
    mut position: Node<'tree>,
    mut name: &'a str,
    mut suffixes: Vec<&'a str>,
    text: &'a [u8],
    facts: &mut AliasFacts<'tree>,
    account: &mut impl FnMut(usize) -> Result<()>,
) -> Result<Cow<'a, str>> {
    loop {
        account(name.len())?;
        let (first, suffix) = name.split_once('.').unwrap_or((name, ""));
        if first.trim() == "Elixir" && !suffix.is_empty() {
            name = suffix;
            break;
        }
        let Some(declaration) = lookup(position, text, first.trim(), facts, account)? else {
            break;
        };
        if !suffix.is_empty() {
            suffixes.push(suffix);
        }
        if let Some(tail) = declaration.grouped_tail {
            suffixes.push(alias_text(tail, text)?);
        }
        // The target of an alias is resolved at the declaration, before that
        // declaration is visible. Each step moves backward in the source.
        name = alias_text(declaration.target, text)?;
        position = declaration.node;
    }
    if suffixes.is_empty() {
        return Ok(normalize_alias(name));
    }
    let mut resolved = normalize_alias(name).into_owned();
    for suffix in suffixes.into_iter().rev() {
        resolved.push('.');
        resolved.push_str(&normalize_alias(suffix));
    }
    Ok(Cow::Owned(resolved))
}

impl<'tree> Declaration<'tree> {
    fn resolved<'text>(
        &self,
        text: &'text [u8],
        facts: &mut AliasFacts<'tree>,
        account: &mut impl FnMut(usize) -> Result<()>,
    ) -> Result<Cow<'text, str>> {
        resolve_from(
            self.node,
            alias_text(self.target, text)?,
            self.grouped_tail
                .map(|tail| alias_text(tail, text))
                .transpose()?
                .into_iter()
                .collect(),
            text,
            facts,
            account,
        )
    }
}

fn alias_text<'text>(node: Node, text: &'text [u8]) -> Result<&'text str> {
    node.utf8_text(text)
        .map_err(|_| "invalid alias text".into())
}

fn alias_name<'a>(node: Node, text: &'a [u8]) -> Option<&'a str> {
    if node.kind() != "alias" {
        return None;
    }
    node.utf8_text(text).ok()
}

fn normalize_alias(name: &str) -> Cow<'_, str> {
    if name.contains(char::is_whitespace) {
        Cow::Owned(name.split_whitespace().collect())
    } else {
        Cow::Borrowed(name)
    }
}

fn lookup<'tree>(
    mut position: Node<'tree>,
    text: &[u8],
    first: &str,
    facts: &mut AliasFacts<'tree>,
    account: &mut impl FnMut(usize) -> Result<()>,
) -> Result<Option<Declaration<'tree>>> {
    while let Some(parent) = position.parent() {
        account(1)?;
        let sibling_clause = matches!(
            position.kind(),
            "else_block" | "rescue_block" | "catch_block" | "after_block"
        );
        if !sibling_clause
            && matches!(
                parent.kind(),
                "source"
                    | "block"
                    | "body"
                    | "do_block"
                    | "else_block"
                    | "rescue_block"
                    | "catch_block"
                    | "after_block"
            )
        {
            let bindings = match facts.scopes.entry(parent.id()) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let mut bindings = HashMap::<String, Vec<Declaration>>::new();
                    for item in parent.named_children(&mut parent.walk()) {
                        account(1)?;
                        declarations(item, text, account, |short, binding| {
                            bindings.entry(short.to_owned()).or_default().push(binding);
                        })?;
                    }
                    entry.insert(bindings)
                }
            };
            if let Some(declarations) = bindings.get(first) {
                account(declarations.len().ilog2() as usize + 1)?;
                let index = declarations
                    .partition_point(|binding| binding.node.start_byte() < position.start_byte());
                if index > 0 {
                    return Ok(Some(declarations[index - 1]));
                }
            }
        }
        position = parent;
    }
    Ok(None)
}

fn declarations<'tree>(
    node: Node<'tree>,
    text: &[u8],
    account: &mut impl FnMut(usize) -> Result<()>,
    mut visit: impl FnMut(&str, Declaration<'tree>),
) -> Result<()> {
    if call_name(node, text) != Some("alias") {
        return Ok(());
    }
    account(node.byte_range().len())?;
    let Some(args) = alias_arguments(node) else {
        return Ok(());
    };
    let mut cursor = args.walk();
    let mut children = args
        .named_children(&mut cursor)
        .filter(|n| n.kind() != "comment");
    let Some(argument) = children.next() else {
        return Ok(());
    };
    if let Some(target) = alias_name(argument, text) {
        let short = children
            .next()
            .and_then(|options| explicit_binding(options, text))
            .and_then(|binding| alias_name(binding, text))
            .map(|name| match name.split_once('.') {
                Some((root, short)) if root.trim() == "Elixir" => short,
                _ => name,
            })
            .unwrap_or_else(|| target.rsplit('.').next().unwrap_or(target))
            .trim();
        visit(
            short,
            Declaration {
                node,
                target: argument,
                grouped_tail: None,
            },
        );
        return Ok(());
    }
    if let Some(target) = argument
        .child_by_field_name("left")
        .filter(|child| child.kind() == "alias")
        && let Some(members) = argument
            .child_by_field_name("right")
            .filter(|child| child.kind() == "tuple")
    {
        for member in members.named_children(&mut members.walk()) {
            if let Some(short) = alias_name(member, text).and_then(|name| name.rsplit('.').next()) {
                visit(
                    short.trim(),
                    Declaration {
                        node,
                        target,
                        grouped_tail: Some(member),
                    },
                );
            }
        }
    }
    Ok(())
}

fn alias_arguments(node: Node) -> Option<Node> {
    node.named_children(&mut node.walk())
        .find(|child| child.kind() == "arguments")
}

fn explicit_binding<'tree>(options: Node<'tree>, text: &[u8]) -> Option<Node<'tree>> {
    let options = match options.kind() {
        "keywords" => options,
        "list" => options
            .named_children(&mut options.walk())
            .find(|node| node.kind() == "keywords")?,
        _ => return None,
    };
    let mut cursor = options.walk();
    options.named_children(&mut cursor).find_map(|pair| {
        let key = pair.child_by_field_name("key")?;
        if crate::literal::value(key, text, true)?.as_ref() != "as" {
            return None;
        }
        pair.child_by_field_name("value")
            .filter(|node| node.kind() == "alias")
    })
}

pub(crate) fn can_shorten<'tree>(
    node: Node<'tree>,
    text: &[u8],
    facts: &mut AliasFacts<'tree>,
    mut account: impl FnMut(usize) -> Result<()>,
) -> Result<bool> {
    let Some(name) = alias_name(node, text) else {
        return Ok(false);
    };
    let name = normalize_alias(name);
    let Some((_, short)) = name.rsplit_once('.') else {
        return Ok(false);
    };
    let mut owner = node.parent();
    let mut scope = None;
    while let Some(ancestor) = owner {
        account(1)?;
        if call_name(ancestor, text) == Some("defmodule") {
            scope = Some(ancestor);
            break;
        }
        owner = ancestor.parent();
    }
    let Some(scope) = scope else {
        return Ok(false);
    };
    let bare = name.strip_prefix("Elixir.").unwrap_or(&name);
    let Some(resolved) = resolve(node, text, facts, &mut account)? else {
        return Ok(false);
    };
    if resolved != bare {
        return Ok(false);
    }
    if let Some(&safe) = facts
        .collisions
        .get(&scope.id())
        .and_then(|names| names.get(bare))
    {
        return Ok(safe);
    }
    let safe = collision_free(scope, short, bare, text, facts, &mut account)?;
    facts
        .collisions
        .entry(scope.id())
        .or_default()
        .insert(bare.to_owned(), safe);
    Ok(safe)
}

fn collision_free<'tree>(
    scope: Node<'tree>,
    short: &str,
    bare: &str,
    text: &[u8],
    facts: &mut AliasFacts<'tree>,
    account: &mut impl FnMut(usize) -> Result<()>,
) -> Result<bool> {
    if let Some(binding) = lookup(scope, text, short, facts, account)?
        && binding.resolved(text, facts, account)? != bare
    {
        return Ok(false);
    }
    let mut stack = vec![(scope, false)];
    let mut bindings = HashSet::new();
    while let Some((item, mut nested)) = stack.pop() {
        account(1)?;
        if bindings.remove(&item.id()) {
            continue;
        }
        let form = call_name(item, text);
        if item != scope && form == Some("defmodule") {
            if let Some(name) = alias_arguments(item).and_then(|args| {
                args.named_children(&mut args.walk())
                    .find(|node| node.kind() != "comment")
            }) {
                if !nested
                    && alias_name(name, text)
                        .is_some_and(|name| name.split('.').next().map(str::trim) == Some(short))
                {
                    return Ok(false);
                }
                // This node declares a module rather than referring to one.
                bindings.insert(name.id());
            }
            nested = true;
        }
        if let Some(access) = alias_name(item, text) {
            let access = normalize_alias(access);
            if !nested
                && let Some((_, leaf)) = access.rsplit_once('.')
                && leaf == short
                && access.strip_prefix("Elixir.").unwrap_or(&access) != bare
            {
                return Ok(false);
            }
            if access.split('.').next() == Some(short)
                && resolve_from(item, short, Vec::new(), text, facts, account)? != bare
            {
                return Ok(false);
            }
        }
        if !nested {
            let mut binding = None;
            declarations(item, text, account, |name, declaration| {
                if name == short {
                    binding = Some(declaration);
                }
            })?;
            if let Some(binding) = binding
                && binding.resolved(text, facts, account)? != bare
            {
                return Ok(false);
            }
        }
        if form == Some("alias")
            && let Some(args) = alias_arguments(item)
            && let Some(options) = args
                .named_children(&mut args.walk())
                .filter(|node| node.kind() != "comment")
                .nth(1)
            && let Some(binding) = explicit_binding(options, text)
        {
            bindings.insert(binding.id());
        }
        if form != Some("quote") {
            let mut cursor = item.walk();
            stack.extend(
                item.named_children(&mut cursor)
                    .map(|child| (child, nested)),
            );
        }
    }
    Ok(true)
}

fn call_name<'a>(node: Node, text: &'a [u8]) -> Option<&'a str> {
    if node.kind() != "call" {
        return None;
    }
    let target = node.child_by_field_name("target")?;
    if target.kind() != "identifier" {
        return None;
    }
    target.utf8_text(text).ok()
}
