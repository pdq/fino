//! Inspect static PostgreSQL CREATE TABLE statements without executing SQL.

#[derive(Clone, Copy)]
enum Token<'a> {
    Word(&'a str),
    Quoted(&'a str),
    Symbol(u8),
    Value,
}

impl Token<'_> {
    fn keyword(self, expected: &str) -> bool {
        matches!(self, Self::Word(word) if word.eq_ignore_ascii_case(expected))
    }

    fn column(self, expected: &str) -> bool {
        match self {
            Self::Word(word) => word
                .bytes()
                .map(|b| b.to_ascii_lowercase())
                .eq(expected.bytes()),
            Self::Quoted(name) if name.contains("\"\"") => name.replace("\"\"", "\"") == expected,
            Self::Quoted(name) => name == expected,
            _ => false,
        }
    }

    fn name(self) -> bool {
        matches!(self, Self::Word(_) | Self::Quoted(_))
    }
}

struct Tokens<'a>(&'a str);

fn sql_space(c: char) -> bool {
    c.is_ascii_whitespace() || c == '\x0b'
}

fn identifier_start(c: char) -> bool {
    c == '_' || c.is_ascii_alphabetic() || !c.is_ascii()
}

fn identifier_continue(c: char) -> bool {
    identifier_start(c) || c.is_ascii_digit()
}

impl<'a> Tokens<'a> {
    fn string(&mut self, backslash_escapes: bool) -> Option<Token<'a>> {
        loop {
            self.quoted(b'\'', backslash_escapes)?;
            let mut rest = self.0;
            while let Some(comment) = rest.trim_start_matches(sql_space).strip_prefix("--") {
                rest = comment
                    .find(['\r', '\n'])
                    .map_or("", |newline| &comment[newline..]);
                if rest.is_empty() {
                    break;
                }
            }
            let continuation = rest.trim_start_matches(sql_space);
            let separator = &self.0[..self.0.len() - continuation.len()];
            if !separator.contains(['\r', '\n']) || !continuation.starts_with('\'') {
                return Some(Token::Value);
            }
            self.0 = continuation;
        }
    }

    fn quoted(&mut self, delimiter: u8, backslash_escapes: bool) -> Option<&'a str> {
        let bytes = self.0.as_bytes();
        let mut end = 1;
        while end < bytes.len() {
            if bytes[end] == delimiter {
                if bytes.get(end + 1) != Some(&delimiter) {
                    let content = &self.0[1..end];
                    self.0 = &self.0[end + 1..];
                    return Some(content);
                }
                end += 2;
            } else if backslash_escapes && bytes[end] == b'\\' {
                end += 2;
            } else {
                end += 1;
            }
        }
        self.0 = "";
        None
    }

    fn block_comment(&mut self) {
        let mut depth = 1usize;
        let mut end = 2;
        let bytes = self.0.as_bytes();
        while end + 1 < bytes.len() {
            match &bytes[end..end + 2] {
                b"/*" => {
                    depth += 1;
                    end += 2;
                }
                b"*/" => {
                    depth -= 1;
                    end += 2;
                    if depth == 0 {
                        self.0 = &self.0[end..];
                        return;
                    }
                }
                _ => end += 1,
            }
        }
        self.0 = "";
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            self.0 = self.0.trim_start_matches(sql_space);
            if self.0.starts_with("--") {
                self.0 = self.0.split_once(['\r', '\n']).map_or("", |(_, rest)| rest);
            } else if self.0.starts_with("/*") {
                self.block_comment();
            } else {
                break;
            }
        }
        let first = self.0.chars().next()?;
        if first == '"' {
            return self.quoted(b'"', false).map(Token::Quoted);
        }
        if first == '\'' {
            return self.string(false);
        }
        if self.0.starts_with("E'") || self.0.starts_with("e'") {
            self.0 = &self.0[1..];
            return self.string(true);
        }
        if let Some(after_dollar) = self.0.strip_prefix('$')
            && let Some(tag_end) = after_dollar.find(|c| !identifier_continue(c))
            && after_dollar.as_bytes()[tag_end] == b'$'
            && (tag_end == 0 || after_dollar.starts_with(identifier_start))
        {
            let delimiter = &self.0[..tag_end + 2];
            let body = &self.0[tag_end + 2..];
            self.0 = body.split_once(delimiter).map_or("", |(_, rest)| rest);
            return Some(Token::Value);
        }
        if identifier_start(first) {
            let end = self
                .0
                .find(|c| c != '$' && !identifier_continue(c))
                .unwrap_or(self.0.len());
            let word = &self.0[..end];
            self.0 = &self.0[end..];
            return Some(Token::Word(word));
        }
        self.0 = &self.0[first.len_utf8()..];
        Some(Token::Symbol(first as u8))
    }
}

fn table_columns<'a>(
    first: Token<'a>,
    tokens: &mut std::iter::Peekable<Tokens<'a>>,
) -> Option<bool> {
    if !first.keyword("CREATE") {
        return None;
    }
    while tokens.peek().is_some_and(|token| {
        ["GLOBAL", "LOCAL", "TEMP", "TEMPORARY", "UNLOGGED"]
            .iter()
            .any(|modifier| token.keyword(modifier))
    }) {
        tokens.next();
    }
    tokens.next_if(|token| token.keyword("TABLE"))?;
    if tokens.next_if(|token| token.keyword("IF")).is_some() {
        tokens.next_if(|token| token.keyword("NOT"))?;
        tokens.next_if(|token| token.keyword("EXISTS"))?;
    }
    tokens.next_if(|token| token.name())?;
    while tokens
        .next_if(|token| matches!(token, Token::Symbol(b'.')))
        .is_some()
    {
        tokens.next_if(|token| token.name())?;
    }
    Some(
        tokens
            .next_if(|token| matches!(token, Token::Symbol(b'(')))
            .is_some(),
    )
}

pub(crate) fn creates_table_without_column(sql: &str, required: &str) -> bool {
    let mut tokens = Tokens(sql).peekable();
    while let Some(first) = tokens.next() {
        if matches!(first, Token::Symbol(b';')) {
            continue;
        }
        if let Some(column_list) = table_columns(first, &mut tokens) {
            if !column_list {
                return true;
            }
            let mut depth = 0usize;
            let mut brackets = 0usize;
            let mut column_start = true;
            let mut present = false;
            while let Some(token) = tokens.next() {
                if matches!(token, Token::Symbol(b')')) && depth == 0 {
                    break;
                }
                if column_start && token.column(required) {
                    let table_item = [
                        "CONSTRAINT",
                        "CHECK",
                        "UNIQUE",
                        "PRIMARY",
                        "FOREIGN",
                        "LIKE",
                    ]
                    .iter()
                    .any(|keyword| token.keyword(keyword))
                        || (token.keyword("EXCLUDE")
                            && tokens.peek().is_some_and(|next| {
                                next.keyword("USING") || matches!(next, Token::Symbol(b'('))
                            }));
                    present |= !table_item;
                }
                column_start = matches!(token, Token::Symbol(b',')) && depth == 0 && brackets == 0;
                match token {
                    Token::Symbol(b'(') => depth += 1,
                    Token::Symbol(b')') => depth -= 1,
                    Token::Symbol(b'[') => brackets += 1,
                    Token::Symbol(b']') => brackets = brackets.saturating_sub(1),
                    _ => {}
                }
            }
            if !present {
                return true;
            }
        }
        for token in tokens.by_ref() {
            if matches!(token, Token::Symbol(b';')) {
                break;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::creates_table_without_column as missing;

    #[test]
    fn recognizes_sql_whitespace_and_unicode_dollar_tags() {
        assert!(missing("CREATE\x0bTABLE x (id uuid)", "tenant_id"));
        let sql =
            "SELECT $💝$; CREATE TABLE fake (id int);$💝$; CREATE TABLE real (tenant_id uuid);";
        assert!(!missing(sql, "tenant_id"));
        assert!(missing(sql, "id"));
    }

    #[test]
    fn distinguishes_table_constraints_from_columns_with_the_same_name() {
        assert!(missing(
            "CREATE TABLE x (id int, CONSTRAINT c UNIQUE(id))",
            "constraint"
        ));
        assert!(!missing(
            r#"CREATE TABLE x ("constraint" int)"#,
            "constraint"
        ));
        assert!(missing(
            "CREATE TABLE x (id int, EXCLUDE USING gist (id WITH =))",
            "exclude"
        ));
        assert!(!missing("CREATE TABLE x (exclude int)", "exclude"));
    }

    #[test]
    fn folds_bare_columns_and_compares_full_identifiers() {
        assert!(!missing("CREATE TABLE x (TENANT_ID uuid)", "tenant_id"));
        assert!(missing("CREATE TABLE x (TENANT_ID uuid)", "TENANT_ID"));
        assert!(!missing(
            r#"CREATE TABLE x ("TENANT_ID" uuid)"#,
            "TENANT_ID"
        ));
        assert!(missing("CREATE TABLE x (tenant_id💝 uuid)", "tenant_id"));
    }

    #[test]
    fn preserves_the_escape_mode_of_continued_strings() {
        let sql = r"SELECT E'a'
'\'; CREATE TABLE fake (id uuid);';
CREATE TABLE real (tenant_id uuid);";
        assert!(!missing(sql, "tenant_id"));
        assert!(missing(sql, "id"));
    }

    #[test]
    fn distinguishes_quoted_names_and_column_boundaries() {
        assert!(!missing(
            r#"CREATE TABLE x ("tenant""id" uuid)"#,
            "tenant\"id"
        ));
        assert!(missing("-- note\rCREATE TABLE x (id uuid)", "tenant_id"));
        assert!(missing(
            "CREATE TABLE x (ids uuid[] DEFAULT ARRAY[NULL, tenant_id()])",
            "tenant_id"
        ));
        assert!(!missing(
            "CREATE TABLE x (ids uuid[] DEFAULT ARRAY[NULL, f()], tenant_id uuid)",
            "tenant_id"
        ));
    }

    #[test]
    fn checks_each_create_table_without_counting_comments_values_or_constraints() {
        assert!(!missing(
            "CREATE TABLE x (id int, organization_id text)",
            "organization_id"
        ));
        assert!(!missing("CREATE TABLE x (id int);", "id"));
        assert!(missing(
            "CREATE TABLE x (id int); CREATE UNLOGGED TABLE x (name text)",
            "id"
        ));
        assert!(missing(
            r#"CREATE TABLE "organization_id" (id text, CONSTRAINT organization_id UNIQUE (id));"#,
            "organization_id"
        ));
        assert!(missing(
            "/* CREATE TABLE x (id int) */ CREATE TABLE x (name text /* , id int */);",
            "id"
        ));
        assert!(missing(
            "CREATE TABLE x (value text DEFAULT $$, id int;$$)",
            "id"
        ));
        assert!(!missing(
            "DO $fn$ CREATE TABLE x (name text); $fn$; CREATE TABLE x (id int);",
            "id"
        ));
        assert!(!missing(
            "CREATE TABLE IF NOT EXISTS schema.x (tenant_id uuid, f numeric(3, 2));",
            "tenant_id"
        ));
    }
}
