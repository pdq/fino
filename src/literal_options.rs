//! Inspect options in static Elixir maps and keyword lists without evaluating values.
use tree_sitter::Node;

pub(crate) fn contains_true(mut node: Node, key: &str, text: &[u8]) -> bool {
    while matches!(node.kind(), "block" | "arguments" | "map") {
        let mut cursor = node.walk();
        let mut items = node
            .named_children(&mut cursor)
            .filter(|n| n.kind() != "comment");
        let Some(inner) = items.next() else {
            return false;
        };
        if items.next().is_some() {
            return false;
        }
        node = inner;
    }
    match node.kind() {
        "list" | "map_content" | "keywords" => entries_contain_true(node, key, text),
        _ => false,
    }
}

fn entries_contain_true(node: Node, key: &str, text: &[u8]) -> bool {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .any(|entry| match entry.kind() {
            "keywords" => entries_contain_true(entry, key, text),
            "pair" => pair_matches(
                entry.child_by_field_name("key"),
                entry.child_by_field_name("value"),
                key,
                text,
            ),
            "binary_operator" if node.kind() == "map_content" => {
                let operator = entry.child_by_field_name("operator");
                operator.is_some_and(|op| op.kind() == "=>")
                    && pair_matches(
                        entry.child_by_field_name("left"),
                        entry.child_by_field_name("right"),
                        key,
                        text,
                    )
            }
            "tuple" if node.kind() == "list" => {
                let mut cursor = entry.walk();
                let mut items = entry
                    .named_children(&mut cursor)
                    .filter(|n| n.kind() != "comment");
                let name = items.next();
                let value = items.next();
                items.next().is_none() && pair_matches(name, value, key, text)
            }
            _ => false,
        })
}

fn pair_matches(name: Option<Node>, value: Option<Node>, key: &str, text: &[u8]) -> bool {
    use crate::literal::unwrap_singleton;
    value
        .and_then(unwrap_singleton)
        .is_some_and(|node| node.kind() == "boolean" && node.utf8_text(text) == Ok("true"))
        && name.and_then(unwrap_singleton).is_some_and(|node| {
            let atom = node.kind() != "string";
            crate::literal::value(node, text, atom).as_deref() == Some(key)
        })
}
