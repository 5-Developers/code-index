//! Reads what a shell command searches for and which files it prints, without running it.

const SEARCHERS: &[&str] = &["grep", "egrep", "fgrep", "rg"];
const PRINTERS: &[&str] = &["cat", "head", "tail", "sed", "less", "bat", "nl"];
/// Flags of grep and rg whose value is the next word.
const VALUE_FLAGS: &[&str] = &[
    "-A",
    "-B",
    "-C",
    "-m",
    "-f",
    "-g",
    "-t",
    "-T",
    "-j",
    "-d",
    "--include",
    "--exclude",
    "--exclude-dir",
    "--glob",
    "--type",
    "--type-not",
    "--max-count",
    "--max-depth",
    "--context",
    "--after-context",
    "--before-context",
];

#[derive(Debug, PartialEq)]
pub struct Grep {
    pub pattern: String,
    /// Where it searches, relative to the directory the command started in; empty means that directory.
    pub paths: Vec<String>,
}

#[derive(Debug, PartialEq)]
enum Word {
    Text(String),
    Pipe,
    Next,
}

fn split(command: &str) -> Vec<Word> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut chars = command.chars().peekable();
    let flush = |current: &mut String, started: &mut bool, words: &mut Vec<Word>| {
        if *started {
            words.push(Word::Text(std::mem::take(current)));
            *started = false;
        }
    };
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                started = true;
                current.extend(chars.by_ref().take_while(|c| *c != '\''));
            }
            '"' => {
                started = true;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' if matches!(chars.peek(), Some('"' | '\\' | '$' | '`')) => current.extend(chars.next()),
                        _ => current.push(c),
                    }
                }
            }
            '\\' => {
                started = true;
                current.extend(chars.next());
            }
            '|' | '&' | ';' | '\n' => {
                flush(&mut current, &mut started, &mut words);
                let doubled = chars.next_if_eq(&c).is_some();
                words.push(if c == '|' && !doubled { Word::Pipe } else { Word::Next });
            }
            c if c.is_whitespace() => flush(&mut current, &mut started, &mut words),
            _ => {
                started = true;
                current.push(c);
            }
        }
    }
    flush(&mut current, &mut started, &mut words);
    words
}

struct Segment {
    words: Vec<String>,
    piped: bool,
    /// Directory changes made by earlier `cd` segments.
    base: String,
}

fn segments(command: &str) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut base = String::new();
    let mut piped = false;
    let mut words: Vec<String> = Vec::new();
    let mut close = |words: &mut Vec<String>, piped: bool, base: &mut String| {
        let assignments = words
            .iter()
            .take_while(|w| w.contains('=') && !w.starts_with('-'))
            .count();
        let words: Vec<String> = words.drain(..).skip(assignments).collect();
        if words.first().is_some_and(|w| w == "cd") && words.len() == 2 {
            *base = join(base, &words[1]);
        } else if !words.is_empty() {
            out.push(Segment {
                words,
                piped,
                base: base.clone(),
            });
        }
    };
    for word in split(command) {
        match word {
            Word::Text(text) => words.push(text),
            Word::Pipe => {
                close(&mut words, piped, &mut base);
                piped = true;
            }
            Word::Next => {
                close(&mut words, piped, &mut base);
                piped = false;
            }
        }
    }
    close(&mut words, piped, &mut base);
    out
}

pub fn join(base: &str, path: &str) -> String {
    if path.starts_with('/') || base.is_empty() {
        return path.to_string();
    }
    format!("{}/{path}", base.trim_end_matches('/'))
}

/// The path a command names, made absolute against the directory it ran in, with `.` and `..` folded.
pub fn resolve(cwd: &str, path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let joined = join(cwd, path);
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()),
            _ => parts.push(part),
        }
    }
    let lead = if cwd.starts_with('/') || path.starts_with('/') {
        "/"
    } else {
        ""
    };
    format!("{lead}{}", parts.join("/"))
}

fn is_redirect(word: &str) -> bool {
    word.trim_start_matches(|c: char| c.is_ascii_digit() || c == '&')
        .starts_with('>')
}

/// The searches a command runs on files; a grep fed by a pipe filters output and is left out.
pub fn greps(command: &str) -> Vec<Grep> {
    let mut found = Vec::new();
    for segment in segments(command).iter().filter(|s| !s.piped) {
        let words = &segment.words;
        let args = match words[0].rsplit('/').next().unwrap_or("") {
            "git" if words.get(1).is_some_and(|w| w == "grep") => &words[2..],
            name if SEARCHERS.contains(&name) => &words[1..],
            _ => continue,
        };
        let mut pattern: Option<String> = None;
        let mut paths = Vec::new();
        let mut flags_done = false;
        let mut at = 0;
        while at < args.len() {
            let word = &args[at];
            at += 1;
            if is_redirect(word) {
                at += usize::from(word.ends_with('>'));
            } else if !flags_done && word == "--" {
                flags_done = true;
            } else if !flags_done && (word == "-e" || word == "--regexp") {
                pattern = args.get(at).cloned().or(pattern);
                at += 1;
            } else if !flags_done && word.starts_with('-') && word.len() > 1 {
                at += usize::from(VALUE_FLAGS.contains(&word.as_str()));
            } else if pattern.is_none() {
                pattern = Some(word.clone());
            } else {
                paths.push(join(&segment.base, word));
            }
        }
        if paths.is_empty() && !segment.base.is_empty() {
            paths.push(segment.base.clone());
        }
        if let Some(pattern) = pattern {
            found.push(Grep { pattern, paths });
        }
    }
    found
}

/// Paths a command prints in full or in part, so their content counts as seen.
pub fn printed_paths(command: &str) -> Vec<String> {
    let mut paths = Vec::new();
    for segment in segments(command).iter().filter(|s| !s.piped) {
        let name = segment.words[0].rsplit('/').next().unwrap_or("");
        if !PRINTERS.contains(&name) {
            continue;
        }
        let files = segment.words[1..]
            .iter()
            .filter(|w| !w.starts_with('-') && w.contains('.') && !is_redirect(w));
        paths.extend(files.map(|w| join(&segment.base, w)));
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grep(pattern: &str, paths: &[&str]) -> Grep {
        Grep {
            pattern: pattern.to_string(),
            paths: paths.iter().map(|p| p.to_string()).collect(),
        }
    }

    #[test]
    fn reads_pattern_and_paths() {
        assert_eq!(
            greps(r#"grep -rnE "(vat|VAT|moms)" firebase/functions/src --include=*.ts | head -20"#),
            vec![grep("(vat|VAT|moms)", &["firebase/functions/src"])]
        );
        assert_eq!(
            greps("rg -n 'style: .currency' -g '*.ts' app web 2>/dev/null"),
            vec![grep("style: .currency", &["app", "web"])]
        );
        assert_eq!(
            greps("cd app && git grep -n -e formatPrice -- src"),
            vec![grep("formatPrice", &["app/src"])]
        );
        assert_eq!(greps("cd web; rg slugify"), vec![grep("slugify", &["web"])]);
    }

    #[test]
    fn skips_filters_and_other_commands() {
        assert_eq!(greps("npm test 2>&1 | grep -i fail"), vec![]);
        assert_eq!(greps("ls src || echo grep"), vec![]);
    }

    #[test]
    fn reads_printed_files() {
        assert_eq!(
            printed_paths("cd app && sed -n '1,40p' src/util/price.ts && cat ../web/a.ts | head"),
            vec!["app/src/util/price.ts", "app/../web/a.ts"]
        );
        assert_eq!(printed_paths("git log | cat"), Vec::<String>::new());
    }
}
