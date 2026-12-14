//! Static Elixir names and atoms. Decode syntax; never evaluate source.
use std::borrow::Cow;
use tree_sitter::Node;
use unicode_normalization::UnicodeNormalization;

pub(crate) const PREDICATES: [&str; 9] = [
    "name-eq?",
    "name-any-of?",
    "atom-eq?",
    "atom-any-of?",
    "alias-eq?",
    "alias-any-of?",
    "option-true?",
    "alias-can-shorten?",
    "sql-create-table-missing-column?",
];

pub(crate) fn unwrap_singleton(mut node: Node) -> Option<Node> {
    while node.kind() == "block" {
        let mut cursor = node.walk();
        let mut children = node
            .named_children(&mut cursor)
            .filter(|c| c.kind() != "comment");
        let first = children.next()?;
        if children.next().is_some() {
            return None;
        }
        node = first;
    }
    Some(node)
}

/// Names are identifiers or quoted remote-call names. Atoms are a distinct
/// category: a string containing "false" must not be treated as the atom false.
pub(crate) fn value<'a>(node: Node, source: &'a [u8], atom: bool) -> Option<Cow<'a, str>> {
    let node = unwrap_singleton(node)?;
    let text = std::str::from_utf8(source.get(node.byte_range())?).ok()?;
    // Elixir normalizes unquoted identifiers and atoms to NFC; quoted
    // atoms keep their written form.
    match (atom, node.kind()) {
        (false, "identifier") => Some(nfc(text)),
        // An unquoted operator in a remote call, such as `Kernel.+(a, b)`.
        (false, "operator_identifier") | (true, "boolean" | "nil") => Some(Cow::Borrowed(text)),
        (true, "atom") => text.strip_prefix(':').map(nfc),
        (true, "quoted_atom") => quoted(node, text.strip_prefix(':')?),
        (true, "keyword") => text.trim_end().strip_suffix(':').map(nfc),
        (true, "quoted_keyword") => quoted(node, text.trim_end().strip_suffix(':')?),
        (false, "string" | "charlist") => quoted(node, text),
        _ => None,
    }
}

fn nfc(text: &str) -> Cow<'_, str> {
    if text.is_ascii() {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(text.nfc().collect())
    }
}

fn quoted<'a>(node: Node, text: &'a str) -> Option<Cow<'a, str>> {
    // Only ordinary, static quoted names are supported. Heredocs have indentation
    // semantics and are not remote names. Interpolation is never executed.
    let quote = *text.as_bytes().first()?;
    if !matches!(quote, b'"' | b'\'')
        || text.as_bytes().last() != Some(&quote)
        || text.as_bytes().get(1..3) == Some(&[quote, quote])
    {
        return None;
    }
    let mut cursor = node.walk();
    if node
        .named_children(&mut cursor)
        .any(|child| child.kind() == "interpolation")
    {
        return None;
    }
    decode(text.get(1..text.len().checked_sub(1)?)?)
}

fn hex(chars: &mut std::str::Chars<'_>, digits: usize) -> Option<u32> {
    (0..digits).try_fold(0, |n, _| Some(n * 16 + chars.next()?.to_digit(16)?))
}

fn decode(text: &str) -> Option<Cow<'_, str>> {
    if !text.contains('\\') {
        return Some(Cow::Borrowed(text));
    }
    // Hex escapes represent bytes, not Unicode codepoints. Collect bytes and
    // validate UTF-8 after decoding so "\xC3\xA9" correctly becomes "é".
    let mut result = Vec::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        let value = if c != '\\' {
            c
        } else {
            match chars.next()? {
                '\n' => continue,
                '\r' => {
                    if chars.next()? != '\n' {
                        return None;
                    }
                    continue;
                }
                'a' => '\x07',
                'b' => '\x08',
                'd' => '\x7f',
                'e' => '\x1b',
                'f' => '\x0c',
                'n' => '\n',
                'r' => '\r',
                's' => ' ',
                't' => '\t',
                'v' => '\x0b',
                '0' => '\0',
                'x' => {
                    result.push(hex(&mut chars, 2)? as u8);
                    continue;
                }
                'u' => {
                    let codepoint = if chars.as_str().starts_with('{') {
                        chars.next();
                        let mut n = 0u32;
                        let mut digits = 0;
                        loop {
                            let c = chars.next()?;
                            if c == '}' {
                                if digits == 0 {
                                    return None;
                                }
                                break;
                            }
                            n = n.checked_mul(16)?.checked_add(c.to_digit(16)?)?;
                            digits += 1;
                        }
                        n
                    } else {
                        hex(&mut chars, 4)?
                    };
                    char::from_u32(codepoint)?
                }
                // Elixir drops the slash on unrecognized escapes, e.g. "\l".
                other => other,
            }
        };
        result.extend_from_slice(value.encode_utf8(&mut [0; 4]).as_bytes());
    }
    String::from_utf8(result).ok().map(Cow::Owned)
}

fn matches(
    operator: &str,
    node: Node,
    source: &[u8],
    expected: &[tree_sitter::QueryPredicateArg],
) -> bool {
    if operator == "option-true?" {
        let [tree_sitter::QueryPredicateArg::String(key)] = expected else {
            return false;
        };
        return crate::literal_options::contains_true(node, key, source);
    }
    if operator == "sql-create-table-missing-column?" {
        let [tree_sitter::QueryPredicateArg::String(column)] = expected else {
            return false;
        };
        return static_sql(node, source)
            .is_some_and(|sql| crate::sql::creates_table_without_column(&sql, column));
    }
    let Some(value) = value(node, source, operator.starts_with("atom-")) else {
        return false;
    };
    expected.iter().any(|arg| {
        matches!(arg, tree_sitter::QueryPredicateArg::String(text) if text.as_ref() == value.as_ref())
    })
}

fn static_sql<'a>(node: Node, source: &'a [u8]) -> Option<Cow<'a, str>> {
    let node = unwrap_singleton(node)?;
    let raw = match node.kind() {
        "string" => false,
        "sigil" => {
            let mut cursor = node.walk();
            let name = node
                .named_children(&mut cursor)
                .find(|n| n.kind() == "sigil_name")?;
            match source.get(name.byte_range())? {
                b"s" => false,
                b"S" => true,
                _ => return None,
            }
        }
        _ => return None,
    };
    let mut cursor = node.walk();
    if node
        .named_children(&mut cursor)
        .any(|child| matches!(child.kind(), "interpolation" | "sigil_modifiers"))
    {
        return None;
    }
    let start = node.child_by_field_name("quoted_start")?.end_byte();
    let closing = node.child_by_field_name("quoted_end")?;
    let end = closing.start_byte();
    let text = std::str::from_utf8(source.get(start..end)?).ok()?;
    let delimiter = closing.utf8_text(source).ok()?;
    let text = if matches!(delimiter, "\"\"\"" | "'''") {
        heredoc_contents(text)?
    } else {
        Cow::Borrowed(text)
    };
    if raw {
        let escaped = format!("\\{delimiter}");
        if text.contains(&escaped) {
            Some(Cow::Owned(text.replace(&escaped, delimiter)))
        } else {
            Some(text)
        }
    } else {
        match text {
            Cow::Borrowed(text) => decode(text),
            Cow::Owned(text) => decode(&text).map(|decoded| Cow::Owned(decoded.into_owned())),
        }
    }
}

fn heredoc_contents(text: &str) -> Option<Cow<'_, str>> {
    let (_, body) = text.split_once('\n')?;
    let indentation = body.rsplit('\n').next()?.len();
    if indentation == 0 {
        return Some(Cow::Borrowed(body));
    }
    let body = &body[..body.len() - indentation];
    let contents = body
        .split_inclusive('\n')
        .map(|line| {
            let prefix = line
                .bytes()
                .take(indentation)
                .take_while(|b| matches!(b, b' ' | b'\t'))
                .count();
            &line[prefix..]
        })
        .collect();
    Some(Cow::Owned(contents))
}

/// Shared predicate semantics. Scoped queries supply bounded accounting; the
/// ordinary scanner supplies an infallible callback.
pub(crate) fn predicate<'tree>(
    predicate: &tree_sitter::QueryPredicate,
    found: &tree_sitter::QueryMatch<'_, 'tree>,
    source: &[u8],
    aliases: &mut crate::aliases::AliasFacts<'tree>,
    mut account: impl FnMut(usize) -> crate::Result<()>,
) -> crate::Result<bool> {
    let Some(tree_sitter::QueryPredicateArg::Capture(index)) = predicate.args.first() else {
        return Ok(false);
    };
    account(found.captures.len())?;
    for arg in &predicate.args[1..] {
        if let tree_sitter::QueryPredicateArg::String(text) = arg {
            account(text.len())?;
        }
    }
    let mut present = false;
    for capture in found.captures.iter().filter(|c| c.index == *index) {
        present = true;
        account(capture.node.byte_range().len())?;
        let matched = if predicate.operator.as_ref() == "alias-can-shorten?" {
            crate::aliases::can_shorten(capture.node, source, aliases, &mut account)?
        } else if predicate.operator.starts_with("alias-") {
            crate::aliases::resolve(capture.node, source, aliases, &mut account)?.is_some_and(|resolved| {
                predicate.args[1..].iter().any(|arg| {
                    matches!(arg, tree_sitter::QueryPredicateArg::String(name) if name.as_ref() == resolved.as_ref())
                })
            })
        } else {
            matches(
                &predicate.operator,
                capture.node,
                source,
                &predicate.args[1..],
            )
        };
        if !matched {
            return Ok(false);
        }
    }
    Ok(present)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_elixir_escapes_without_evaluation() {
        for (source, expected) in [
            (r"f\x69lter", "filter"),
            (r"f\u0069lter", "filter"),
            (r"f\u{000069}lter", "filter"),
            (r"fi\lter", "filter"),
            ("fil\\\nter", "filter"),
            ("fil\\\r\nter", "filter"),
            (r"\xC3\xA9", "é"),
            (r"\u{1F600}", "😀"),
            (
                r"\0\a\b\d\e\f\n\r\s\t\v",
                "\0\x07\x08\x7f\x1b\x0c\n\r \t\x0b",
            ),
            (r#"\"\\\#"#, "\"\\#"),
        ] {
            assert_eq!(decode(source).as_deref(), Some(expected), "{source:?}");
        }
        for source in [
            r"\x",
            r"\xGG",
            r"\u{}",
            r"\uD800",
            r"\u{110000}",
            "\\",
            r"\xFF",
        ] {
            assert_eq!(decode(source), None, "{source:?}");
        }
    }
}
