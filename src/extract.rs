use tree_sitter::{Language, Node, Parser};

pub struct Symbol {
    pub name: String,
    pub kind: &'static str,
    pub exported: bool,
    pub line: usize,
    pub lines: usize,
    pub signature: String,
    pub doc: String,
    pub body: String,
    /// What a function of a few lines does, on one line; empty for anything longer.
    pub excerpt: String,
}

fn language(path: &str) -> Language {
    if path.ends_with(".tsx") || path.ends_with(".jsx") {
        tree_sitter_typescript::LANGUAGE_TSX.into()
    } else if path.ends_with(".ts") {
        tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()
    } else {
        tree_sitter_javascript::LANGUAGE.into()
    }
}

pub fn extract(path: &str, source: &str) -> Vec<Symbol> {
    let mut parser = Parser::new();
    if parser.set_language(&language(path)).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(source, None) else {
        return Vec::new();
    };
    let root = tree.root_node();
    let mut symbols = Vec::new();
    let mut cursor = root.walk();
    for statement in root.named_children(&mut cursor) {
        let declaration = match statement.kind() {
            "export_statement" => statement.child_by_field_name("declaration"),
            _ => Some(statement),
        };
        if let Some(declaration) = declaration {
            collect(declaration, statement, source, &mut symbols);
        }
    }
    let listed = export_lists(source);
    for symbol in &mut symbols {
        symbol.exported |= listed.iter().any(|name| name == &symbol.name);
    }
    symbols
}

/// Names exported apart from their declaration: `export { a, b as c }` and `export default a`.
fn export_lists(source: &str) -> Vec<String> {
    let re = regex::Regex::new(r"export\s*\{([^}]*)\}|export\s+default\s+([A-Za-z_$][\w$]*)\s*;?\s*$").unwrap();
    let mut names = Vec::new();
    for capture in re.captures_iter(source) {
        if let Some(list) = capture.get(1) {
            names.extend(
                list.as_str()
                    .split(',')
                    .filter_map(|item| item.split_whitespace().next())
                    .map(String::from),
            );
        }
        names.extend(capture.get(2).map(|m| m.as_str().to_string()));
    }
    names
}

fn text<'a>(node: Node, source: &'a str) -> &'a str {
    node.utf8_text(source.as_bytes()).unwrap_or("")
}

fn one_line(s: &str, max: usize) -> String {
    let joined = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() <= max {
        return joined;
    }
    let cut: String = joined.chars().take(max).collect();
    format!("{cut}…")
}

const EXCERPT_LINES: usize = 5;

fn excerpt(function: Node, source: &str) -> String {
    let Some(body) = function.child_by_field_name("body") else {
        return String::new();
    };
    if body.end_position().row - body.start_position().row >= EXCERPT_LINES {
        return String::new();
    }
    let line = one_line(text(body, source), 160);
    let returned = line.strip_prefix("{ return ").and_then(|l| l.strip_suffix(" }"));
    match returned {
        Some(expression) if !expression.contains("; ") => expression.trim_end_matches(';').to_string(),
        _ => line,
    }
}

fn collect(declaration: Node, statement: Node, source: &str, out: &mut Vec<Symbol>) {
    let doc = doc_comment(statement, source);
    let body = text(statement, source).to_string();
    let lines = statement.end_position().row - statement.start_position().row + 1;
    let exported = statement.kind() == "export_statement";
    let mut push = |name_node: Node, kind: &'static str, signature: String, function: Option<Node>| {
        out.push(Symbol {
            name: text(name_node, source).to_string(),
            kind,
            exported,
            line: name_node.start_position().row + 1,
            lines,
            signature: one_line(&signature, 200),
            doc: doc.clone(),
            body: body.clone(),
            excerpt: function.map_or(String::new(), |f| excerpt(f, source)),
        });
    };
    match declaration.kind() {
        "function_declaration" | "generator_function_declaration" => {
            if let Some(name) = declaration.child_by_field_name("name") {
                push(
                    name,
                    "function",
                    function_signature(text(name, source), declaration, source),
                    Some(declaration),
                );
            }
        }
        "class_declaration" | "abstract_class_declaration" => {
            if let Some(name) = declaration.child_by_field_name("name") {
                let end = declaration
                    .child_by_field_name("body")
                    .map_or(declaration.end_byte(), |b| b.start_byte());
                push(name, "class", source[declaration.start_byte()..end].to_string(), None);
            }
        }
        "lexical_declaration" | "variable_declaration" => {
            let mut cursor = declaration.walk();
            for declarator in declaration.named_children(&mut cursor) {
                let Some(name) = declarator.child_by_field_name("name") else {
                    continue;
                };
                if declarator.kind() != "variable_declarator" || name.kind() != "identifier" {
                    continue;
                }
                let value = declarator.child_by_field_name("value");
                let is_function =
                    value.is_some_and(|v| matches!(v.kind(), "arrow_function" | "function_expression" | "function"));
                if let (true, Some(value)) = (is_function, value) {
                    push(
                        name,
                        "function",
                        function_signature(text(name, source), value, source),
                        Some(value),
                    );
                } else {
                    push(
                        name,
                        "constant",
                        constant_signature(name, declarator, value, source),
                        None,
                    );
                }
            }
        }
        _ => {}
    }
}

fn function_signature(name: &str, function: Node, source: &str) -> String {
    let params = function
        .child_by_field_name("parameters")
        .map(|p| text(p, source).to_string())
        .or_else(|| {
            function
                .child_by_field_name("parameter")
                .map(|p| format!("({})", text(p, source)))
        })
        .unwrap_or_else(|| "()".to_string());
    let returns = function
        .child_by_field_name("return_type")
        .map_or("", |r| text(r, source));
    format!("{name}{params}{returns}")
}

fn constant_signature(name: Node, declarator: Node, value: Option<Node>, source: &str) -> String {
    let name = text(name, source);
    if let Some(annotation) = declarator.child_by_field_name("type") {
        return format!("{name}{}", text(annotation, source));
    }
    match value {
        Some(value) => format!("{name} = {}", one_line(text(value, source), 60)),
        None => name.to_string(),
    }
}

fn doc_comment(statement: Node, source: &str) -> String {
    let Some(previous) = statement.prev_sibling() else {
        return String::new();
    };
    if previous.kind() != "comment" || statement.start_position().row > previous.end_position().row + 1 {
        return String::new();
    }
    let cleaned: Vec<&str> = text(previous, source)
        .lines()
        .map(|l| {
            l.trim()
                .trim_start_matches("/**")
                .trim_start_matches("//")
                .trim_start_matches('*')
        })
        .map(|l| l.trim_end_matches("*/").trim())
        .filter(|l| !l.is_empty() && !l.starts_with('@') && !l.starts_with("eslint"))
        .collect();
    let joined = cleaned.join(" ");
    let sentence = joined.split_inclusive(". ").next().unwrap_or("").trim();
    one_line(sentence, 160)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_functions_constants_and_classes() {
        let source = "// Formats minor units. More text.\nexport const formatCurrency = (amount: number, currency?: string): string =>\n  String(amount)\n\nfunction helper(a: number) { return a }\nexport const RATE = 0.25\nexport class Money extends Base { }\n";
        let symbols = extract("x.ts", source);
        let names: Vec<_> = symbols.iter().map(|s| (s.name.as_str(), s.kind)).collect();
        assert_eq!(
            names,
            [
                ("formatCurrency", "function"),
                ("helper", "function"),
                ("RATE", "constant"),
                ("Money", "class")
            ]
        );
        assert_eq!(
            symbols[0].signature,
            "formatCurrency(amount: number, currency?: string): string"
        );
        assert_eq!(symbols[0].doc, "Formats minor units.");
        assert_eq!(symbols[2].signature, "RATE = 0.25");
        assert_eq!(symbols[3].signature, "class Money extends Base");
        let exported: Vec<_> = symbols.iter().map(|s| s.exported).collect();
        assert_eq!(exported, [true, false, true, true]);
    }

    #[test]
    fn export_lists_count_as_exported() {
        let symbols = extract(
            "x.ts",
            "const a = () => 1\nconst b = 2\nfunction c() {}\nexport { a, c as d }\n",
        );
        let exported: Vec<_> = symbols.iter().map(|s| (s.name.as_str(), s.exported)).collect();
        assert_eq!(exported, [("a", true), ("b", false), ("c", true)]);
    }
}
