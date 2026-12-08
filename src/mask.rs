//! Blank or remove syntax content (strings, comments, ...) using the parse tree.
use crate::model::MaskNode;
use std::collections::BTreeMap;
use std::ops::Range;
use tree_sitter::{Node, Tree};

/// Byte ranges of the preset mask nodes, collected once per file.
#[derive(Default)]
pub(crate) struct Regions {
    ranges: BTreeMap<MaskNode, Vec<Range<usize>>>,
}

/// Content between `quoted_start` and `quoted_end`, or the whole node otherwise.
/// Heredoc content starts on the line after the opening delimiter: anything left on
/// the opening line (such as trailing whitespace) is not part of the value.
pub(crate) fn content_range(node: Node, text: &[u8]) -> Range<usize> {
    match (
        node.child_by_field_name("quoted_start"),
        node.child_by_field_name("quoted_end"),
    ) {
        (Some(open), Some(close)) if open.end_byte() <= close.start_byte() => {
            let (start, end) = (open.end_byte(), close.start_byte());
            let heredoc = matches!(&text[open.byte_range()], b"\"\"\"" | b"'''");
            match text[start..end].iter().position(|&b| b == b'\n') {
                Some(newline) if heredoc => start + newline..end,
                _ => start..end,
            }
        }
        _ => node.byte_range(),
    }
}

impl Regions {
    pub fn collect(tree: &Tree, text: &[u8]) -> Self {
        let mut regions = Self::default();
        let mut stack = vec![tree.root_node()];
        while let Some(node) = stack.pop() {
            let kind = match node.kind() {
                "string" => Some(MaskNode::String),
                "charlist" => Some(MaskNode::Charlist),
                "sigil" => Some(MaskNode::Sigil),
                "quoted_atom" | "quoted_keyword" => Some(MaskNode::QuotedAtom),
                "comment" => Some(MaskNode::Comment),
                _ => None,
            };
            if let Some(kind) = kind {
                regions
                    .ranges
                    .entry(kind)
                    .or_default()
                    .push(content_range(node, text));
            }
            let mut walk = node.walk();
            stack.extend(node.children(&mut walk));
        }
        regions
    }

    pub fn get(&self, node: MaskNode) -> &[Range<usize>] {
        self.ranges.get(&node).map_or(&[], Vec::as_slice)
    }
}

pub(crate) struct Layer {
    pub ranges: Vec<Range<usize>>,
    pub with: Option<u8>,
    pub fill: bool,
}

pub(crate) struct Masked {
    pub text: String,
    edits: Vec<OffsetEdit>,
}

struct OffsetEdit {
    masked: usize,
    before: usize,
    after: usize,
}

impl Masked {
    pub fn source_range(&self, range: Range<usize>) -> Range<usize> {
        let start = self.source_offset(range.start, true);
        let end = if range.is_empty() {
            start
        } else {
            self.source_offset(range.end, false)
        };
        start..end
    }

    fn source_offset(&self, offset: usize, is_start: bool) -> usize {
        let index = self.edits.partition_point(|edit| edit.masked <= offset);
        let Some(edit) = index.checked_sub(1).map(|index| &self.edits[index]) else {
            return offset;
        };
        // At a deletion, a match ending here stops before the removed bytes,
        // while a match starting here begins after them.
        if !is_start && offset == edit.masked {
            edit.before
        } else {
            edit.after + (offset - edit.masked)
        }
    }
}

/// Apply mask layers in order; a later layer wins where layers overlap.
/// Newlines are always kept, so line numbers never change.
pub(crate) fn apply(text: &str, layers: &[Layer]) -> Masked {
    let bytes = text.as_bytes();
    let mut owner = vec![0u16; bytes.len()];
    for (index, layer) in layers.iter().enumerate() {
        for range in &layer.ranges {
            owner[range.clone()].fill(index as u16 + 1);
        }
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut edits: Vec<OffsetEdit> = Vec::new();
    for (i, &b) in bytes.iter().enumerate() {
        let Some(layer) = owner[i].checked_sub(1).map(|o| &layers[o as usize]) else {
            out.push(b);
            continue;
        };
        if b == b'\n' {
            if layer.fill
                && let Some(w) = layer.with
                && i > 0
                && bytes[i - 1] == b'\n'
                && owner[i - 1] != 0
            {
                out.push(w);
                edits.push(OffsetEdit {
                    masked: out.len(),
                    before: i,
                    after: i,
                });
            }
            out.push(b'\n');
        } else if let Some(w) = layer.with {
            out.push(w);
        } else if let Some(edit) = edits.last_mut().filter(|edit| edit.masked == out.len()) {
            edit.after = i + 1;
        } else {
            edits.push(OffsetEdit {
                masked: out.len(),
                before: i,
                after: i + 1,
            });
        }
    }
    // Ranges come from node boundaries and replacements are ASCII.
    Masked {
        text: String::from_utf8(out).expect("masking keeps UTF-8 valid"),
        edits,
    }
}
