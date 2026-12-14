//! Compare a literal Elixir module alias against a project-relative path.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModulePath {
    /// Replace these strings in alias components before converting to snake_case.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    acronyms: BTreeMap<String, String>,
    /// Directory containing umbrella applications, for example "apps".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    umbrella_dir: Option<String>,
    /// Also allow a context file such as lib/shop/cart/cart.ex.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    allow_repeated_basename: bool,
}

impl ModulePath {
    pub(crate) fn valid(&self) -> bool {
        fn component(name: &str) -> bool {
            !name.is_empty() && !name.contains(['/', '\\']) && !matches!(name, "." | "..")
        }
        self.umbrella_dir.as_deref().is_none_or(component)
            && self
                .acronyms
                .iter()
                .all(|(from, to)| component(from) && component(to))
    }

    pub(crate) fn mismatch(&self, name: &str, file: &str) -> bool {
        let mut expected = Vec::new();
        let mut components = name.split('.').map(str::trim).peekable();
        if name.contains('.') && components.peek() == Some(&"Elixir") {
            components.next();
        }
        for component in components {
            if !component.starts_with(char::is_uppercase)
                || !component.chars().all(|c| c == '_' || c.is_alphanumeric())
            {
                return false;
            }
            let mut name = component.to_owned();
            for (from, to) in &self.acronyms {
                name = name.replace(from, to);
            }
            expected.push(snake_case(&name));
        }

        let Some((stem, "ex" | "exs")) = file.rsplit_once('.') else {
            return false;
        };
        let mut components = stem.split('/');
        if components.next() == self.umbrella_dir.as_deref() {
            components.next(); // application name
            components.next(); // source directory
        }
        let actual = components.collect::<Vec<_>>();
        if actual == expected {
            return false;
        }
        if self.allow_repeated_basename {
            let last = expected.len() - 1;
            let component = expected[last]
                .strip_suffix("_test")
                .unwrap_or(&expected[last]);
            expected.insert(last, component.to_owned());
        }
        actual != expected
    }
}

fn snake_case(name: &str) -> String {
    let mut output = String::with_capacity(name.len());
    let mut previous: Option<char> = None;
    let mut chars = name.chars().peekable();
    while let Some(current) = chars.next() {
        if current.is_uppercase()
            && previous.is_some_and(|prev| {
                prev.is_lowercase()
                    || prev.is_numeric()
                    || ((prev.is_uppercase() || prev == '_')
                        && chars.peek().is_some_and(|next| next.is_lowercase()))
            })
        {
            output.push('_');
        }
        output.extend(current.to_lowercase());
        previous = Some(current);
    }
    output
}
