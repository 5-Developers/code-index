use crate::config::{Config, GroupId};

/// Splits an identifier on camelCase, PascalCase, snake_case and digits, lowercased.
pub fn split_ident(ident: &str) -> Vec<String> {
    let chars: Vec<char> = ident.chars().collect();
    let mut tokens = Vec::new();
    let mut current = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if !c.is_alphanumeric() {
            flush(&mut current, &mut tokens);
            continue;
        }
        let prev = if i > 0 { chars[i - 1] } else { ' ' };
        let next = chars.get(i + 1).copied().unwrap_or(' ');
        let starts_word = c.is_uppercase() && (prev.is_lowercase() || prev.is_numeric());
        let ends_acronym = c.is_uppercase() && prev.is_uppercase() && next.is_lowercase();
        let digit_edge = c.is_numeric() != prev.is_numeric() && prev.is_alphanumeric();
        if starts_word || ends_acronym || digit_edge {
            flush(&mut current, &mut tokens);
        }
        current.extend(c.to_lowercase());
    }
    flush(&mut current, &mut tokens);
    tokens
}

fn flush(current: &mut String, tokens: &mut Vec<String>) {
    if !current.is_empty() {
        tokens.push(std::mem::take(current));
    }
}

pub fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .flat_map(split_ident)
        .collect()
}

pub fn groups_of(cfg: &Config, tokens: &[String]) -> Vec<GroupId> {
    let mut groups = Vec::new();
    for token in tokens {
        if let Some(id) = cfg.group_of(token)
            && !groups.contains(&id)
        {
            groups.push(id);
        }
    }
    groups
}

/// Tokens stored in and queried against the FTS name_tokens column: the raw tokens plus one per concept group.
pub fn expanded(cfg: &Config, tokens: &[String]) -> String {
    let mut out: Vec<String> = tokens.to_vec();
    out.extend(groups_of(cfg, tokens).into_iter().map(|g| cfg.group_token(g)));
    out.join(" ")
}

const STOPWORDS: &[&str] = &[
    "the",
    "and",
    "for",
    "that",
    "this",
    "with",
    "from",
    "have",
    "has",
    "are",
    "was",
    "but",
    "not",
    "you",
    "can",
    "should",
    "would",
    "could",
    "will",
    "when",
    "what",
    "which",
    "where",
    "there",
    "their",
    "then",
    "than",
    "them",
    "they",
    "into",
    "also",
    "its",
    "our",
    "out",
    "all",
    "any",
    "some",
    "how",
    "why",
    "use",
    "used",
    "using",
    "want",
    "need",
    "make",
    "add",
    "new",
    "get",
    "set",
    "let",
    "const",
    "function",
    "return",
    "import",
    "export",
    "await",
    "async",
    "true",
    "false",
    "null",
    "undefined",
    "string",
    "number",
    "boolean",
    "type",
    "interface",
    "void",
    "if",
    "else",
    "of",
    "in",
    "on",
    "to",
    "is",
    "it",
    "be",
    "as",
    "at",
    "by",
    "or",
    "an",
    "we",
    "do",
    "so",
    "no",
    "up",
];

pub fn is_stopword(token: &str) -> bool {
    token.len() < 3 || STOPWORDS.contains(&token)
}

const NAME_FILLER: &[&str] = &[
    "get",
    "set",
    "has",
    "use",
    "handle",
    "with",
    "for",
    "from",
    "create",
    "make",
    "build",
    "run",
    "fetch",
    "load",
    "list",
    "find",
    "update",
    "delete",
    "remove",
    "add",
    "new",
    "data",
    "info",
    "item",
    "items",
    "value",
    "values",
    "type",
    "types",
    "all",
    "one",
    "many",
    "default",
    "util",
    "helper",
    "result",
    "options",
    "props",
    "state",
    "schema",
    "row",
    "rows",
    "fallback",
    "config",
    "doc",
    "docs",
    "card",
    "cards",
    "ids",
    "key",
    "keys",
    "map",
    "count",
    "error",
    "name",
    "names",
    "table",
    "params",
    "input",
    "output",
    "response",
    "request",
    "service",
    "repository",
    "hook",
    "context",
    "handler",
    "client",
    "query",
    "status",
    "page",
    "index",
    "main",
    "test",
];

/// Whether a name token says something about what the symbol does, beyond the verb every accessor shares.
pub fn is_telling(token: &str) -> bool {
    !is_stopword(token) && !NAME_FILLER.contains(&token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_identifiers() {
        assert_eq!(split_ident("formatCurrency"), ["format", "currency"]);
        assert_eq!(split_ident("getVATRate"), ["get", "vat", "rate"]);
        assert_eq!(split_ident("MAX_MENU_FILES"), ["max", "menu", "files"]);
        assert_eq!(split_ident("toE164Phone"), ["to", "e", "164", "phone"]);
    }
}
