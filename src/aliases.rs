//! Resolve static Elixir aliases visible at a source location.
use crate::Result;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

// File-local results keyed by enclosing module and proposed target. Lexical
// resolution at the use site still runs before each cache lookup.
pub(crate) type CollisionCache = HashMap<usize, HashMap<String, bool>>;

struct Declaration<'tree, 'text> {
    node: Node<'tree>,
    target: &'text str,
    grouped_tail: Option<&'text str>,
}

pub(crate) fn resolve<'a>(
    position: Node,
    text: &'a [u8],
    mut account: impl FnMut(usize) -> Result<()>,
) -> Result<Option<Cow<'a, str>>> {
    let Some(name) = alias_name(position, text) else {
        return Ok(None);
    };
    resolve_from(position, name, Vec::new(), text, &mut account).map(Some)
}

fn resolve_from<'a>(
    mut position: Node,
    mut name: &'a str,
    mut suffixes: Vec<&'a str>,
    text: &'a [u8],
    account: &mut impl FnMut(usize) -> Result<()>,
) -> Result<Cow<'a, str>> {
    loop {
        account(name.len())?;
        let (first, suffix) = name.split_once('.').unwrap_or((name, ""));
        if first.trim() == "Elixir" && !suffix.is_empty() {
            name = suffix;
            break;
        }
        let Some(declaration) = lookup(position, text, first.trim(), account)? else {
            break;
        };
        if !suffix.is_empty() {
            suffixes.push(suffix);
        }
        if let Some(tail) = declaration.grouped_tail {
            suffixes.push(tail);
        }
        // The target of an alias is resolved at the declaration, before that
        // declaration is visible. Each step moves backward in the source.
        name = declaration.target;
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

impl<'text> Declaration<'_, 'text> {
    fn resolved(
        &self,
        text: &'text [u8],
        account: &mut impl FnMut(usize) -> Result<()>,
    ) -> Result<Cow<'text, str>> {
        resolve_from(
            self.node,
            self.target,
            self.grouped_tail.into_iter().collect(),
            text,
            account,
        )
    }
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

fn lookup<'tree, 'text>(
    mut position: Node<'tree>,
    text: &'text [u8],
    first: &str,
    account: &mut impl FnMut(usize) -> Result<()>,
) -> Result<Option<Declaration<'tree, 'text>>> {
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
            let mut cursor = parent.walk();
            let mut latest = None;
            for item in parent.named_children(&mut cursor) {
                account(1)?;
                if item.id() == position.id() {
                    break;
                }
                if let Some(binding) = declaration(item, text, first, account)? {
                    latest = Some(binding);
                }
            }
            if latest.is_some() {
                return Ok(latest);
            }
        }
        position = parent;
    }
    Ok(None)
}

fn declaration<'tree, 'text>(
    node: Node<'tree>,
    text: &'text [u8],
    first: &str,
    account: &mut impl FnMut(usize) -> Result<()>,
) -> Result<Option<Declaration<'tree, 'text>>> {
    if call_name(node, text) != Some("alias") {
        return Ok(None);
    }
    account(node.byte_range().len())?;
    let Some(args) = alias_arguments(node) else {
        return Ok(None);
    };
    let mut cursor = args.walk();
    let mut children = args
        .named_children(&mut cursor)
        .filter(|n| n.kind() != "comment");
    let Some(argument) = children.next() else {
        return Ok(None);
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
        return Ok((first == short).then_some(Declaration {
            node,
            target,
            grouped_tail: None,
        }));
    }
    let grouped = || {
        let prefix = alias_name(argument.child_by_field_name("left")?, text)?;
        let members = argument
            .child_by_field_name("right")
            .filter(|child| child.kind() == "tuple")?;
        let mut cursor = members.walk();
        let member = members
            .named_children(&mut cursor)
            .filter_map(|item| alias_name(item, text))
            .filter(|name| name.rsplit('.').next().map(str::trim) == Some(first))
            .last()?;
        Some(Declaration {
            node,
            target: prefix,
            grouped_tail: Some(member),
        })
    };
    Ok(grouped())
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

pub(crate) fn can_shorten(
    node: Node,
    text: &[u8],
    collisions: &mut CollisionCache,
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
    let Some(resolved) = resolve(node, text, &mut account)? else {
        return Ok(false);
    };
    if resolved != bare {
        return Ok(false);
    }
    let names = collisions.entry(scope.id()).or_default();
    if let Some(&safe) = names.get(bare) {
        return Ok(safe);
    }
    let safe = collision_free(scope, short, bare, text, &mut account)?;
    names.insert(bare.to_owned(), safe);
    Ok(safe)
}

fn collision_free(
    scope: Node,
    short: &str,
    bare: &str,
    text: &[u8],
    account: &mut impl FnMut(usize) -> Result<()>,
) -> Result<bool> {
    if let Some(binding) = lookup(scope, text, short, account)?
        && binding.resolved(text, account)? != bare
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
                && resolve_from(item, short, Vec::new(), text, account)? != bare
            {
                return Ok(false);
            }
        }
        if !nested
            && let Some(binding) = declaration(item, text, short, account)?
            && binding.resolved(text, account)? != bare
        {
            return Ok(false);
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
