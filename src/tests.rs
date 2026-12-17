use std::path::PathBuf;

use rusqlite::Connection;

use crate::config::{self, Config};
use crate::matcher::{self, Outcome, Request, Signal, TextKind};
use crate::search::{self, Search};
use crate::{db, indexer};

const CONFIG: &str = r#"
[[project]]
name = "dashboard"
root = "dashboard"
include = ["src/**"]

[[project]]
name = "backend"
root = "backend"
include = ["src/**"]

[concepts.generic]
format = ["format", "pretty", "show"]
currency = ["currency", "amount", "price"]
calculate = ["calculate", "total"]
percent = ["percent", "percentage"]

[concepts.domain]
tax = ["tax", "vat", "moms"]
menu = ["menu", "dish"]

prompt_ignore = ["show"]

[[fingerprint]]
name = "currency format"
hints = ["Intl.NumberFormat"]
search = ["NumberFormat"]
pattern = '''Intl\.NumberFormat\((?s:.{0,300}?)style:\s*['"]currency'''
"#;

const FILES: &[(&str, &str)] = &[
    (
        "dashboard/src/money.ts",
        "export const formatCurrency = (amount: number, currency: string) =>\n  new Intl.NumberFormat('sv-SE', { style: 'currency', currency }).format(amount / 100)\n",
    ),
    (
        "backend/src/money.ts",
        "const toMoney = (amount: number, currency: string) =>\n  new Intl.NumberFormat('en', { style: 'currency', currency }).format(amount)\n",
    ),
    (
        "backend/src/tax.ts",
        "export function getTaxByPercentage(priceWithTax: number, taxRate: number) {\n  return priceWithTax * taxRate\n}\nexport function calculateTax(order: Order): number {\n  return 0\n}\n",
    ),
    (
        "backend/src/menu.ts",
        "/** The menu a dish belongs to. */\nexport function menuOf(dish: string) {\n  return dish\n}\n",
    ),
    (
        "backend/src/html.ts",
        "export function escapeHtml(text: string) {\n  return text\n}\n",
    ),
];

/// A small repo under target/, indexed for one test.
fn fixture(name: &str) -> (Config, Connection) {
    fixture_of(name, CONFIG, FILES)
}

fn fixture_of(name: &str, config: &str, files: &[(&str, &str)]) -> (Config, Connection) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-fixtures")
        .join(name);
    let _ = std::fs::remove_dir_all(&root);
    let write = |path: &str, content: &str| {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    };
    write(config::CONFIG_PATH, config);
    for (path, content) in files {
        write(path, content);
    }
    let cfg = Config::load(&root).unwrap();
    cfg.check().unwrap();
    let mut conn = db::open(&cfg, true).unwrap();
    indexer::index_all(&cfg, &mut conn).unwrap();
    (cfg, conn)
}

fn code(cfg: &Config, conn: &Connection, target: &str, text: &str, seen: &[&str]) -> Outcome {
    let project = cfg.project_of(target).map(|(p, _)| p.name.as_str());
    let request = Request {
        text,
        kind: TextKind::Code,
        project,
        target_file: Some(target),
    };
    matcher::find(cfg, conn, &[], &request, &|file| seen.contains(&file)).unwrap()
}

fn prompt(cfg: &Config, conn: &Connection, text: &str) -> Outcome {
    let request = Request {
        text,
        kind: TextKind::Prompt,
        project: None,
        target_file: None,
    };
    matcher::find(cfg, conn, &[], &request, &|_| false).unwrap()
}

fn symbols(outcome: &Outcome) -> Vec<&str> {
    outcome.injected.iter().map(|h| h.symbol.as_str()).collect()
}

const NEW_FORMATTER: &str = "const prettyAmount = (v: number, c: string) =>\n  new Intl.NumberFormat('sv-SE', { style: 'currency', currency: c }).format(v)\n";

#[test]
fn platform_fingerprint_points_to_this_project_first_then_the_sibling() {
    let (cfg, conn) = fixture("platform");
    let outcome = code(&cfg, &conn, "dashboard/src/Total.tsx", NEW_FORMATTER, &[]);
    assert_eq!(symbols(&outcome), ["formatCurrency", "toMoney"]);
    assert!(outcome.injected.iter().all(|h| h.signal == Signal::Platform));
    let text = matcher::render(&cfg, &outcome.injected, Some("dashboard"));
    assert!(
        text.contains("- this project: formatCurrency(amount: number, currency: string) — dashboard/src/money.ts:1\n    = new Intl.NumberFormat('sv-SE', { style: 'currency', currency }).format(amount / 100)\n")
    );
    assert!(text.ends_with(
        "- project backend, not importable here: toMoney(amount: number, currency: string) — backend/src/money.ts:1\n    = new Intl.NumberFormat('en', { style: 'currency', currency }).format(amount)"
    ));
}

#[test]
fn two_generic_groups_in_a_declared_name_match_without_a_fingerprint() {
    let (cfg, conn) = fixture("groups");
    let outcome = code(
        &cfg,
        &conn,
        "backend/src/x.ts",
        "export const prettyAmount = (v: number) => v + ' kr'",
        &[],
    );
    assert_eq!(symbols(&outcome), ["formatCurrency"]);
    let single = code(
        &cfg,
        &conn,
        "backend/src/x.ts",
        "export const prettyLabel = (v: number) => String(v)",
        &[],
    );
    assert!(single.injected.is_empty());
}

#[test]
fn a_domain_word_in_a_parameter_counts_beside_a_second_group() {
    let (cfg, conn) = fixture("params");
    let text = "export function splitGrossPrice(gross: number, vatRatePercent: number) {\n  return gross\n}";
    let outcome = code(&cfg, &conn, "backend/src/vat.ts", text, &[]);
    assert_eq!(symbols(&outcome), ["getTaxByPercentage"]);
}

#[test]
fn a_function_declared_with_an_existing_name_is_pointed_to() {
    let (cfg, conn) = fixture("same-name");
    let text = "function escapeHtml(value: string) {\n  return value.replace(/</g, '&lt;')\n}";
    let outcome = code(&cfg, &conn, "dashboard/src/page.ts", text, &[]);
    assert_eq!(symbols(&outcome), ["escapeHtml"]);
    let calling = code(
        &cfg,
        &conn,
        "dashboard/src/page.ts",
        "const html = escapeHtml(input) + formatCurrency(1, 'SEK')",
        &[],
    );
    assert!(calling.injected.is_empty());
}

#[test]
fn seen_and_target_files_are_not_pointed_to_and_nothing_weaker_moves_up() {
    let (cfg, conn) = fixture("seen");
    let seen = code(
        &cfg,
        &conn,
        "dashboard/src/Total.tsx",
        NEW_FORMATTER,
        &["dashboard/src/money.ts"],
    );
    assert_eq!(symbols(&seen), ["toMoney"]);
    assert_eq!(
        seen.suppressed
            .iter()
            .map(|(h, reason)| (h.symbol.as_str(), *reason))
            .collect::<Vec<_>>(),
        [("formatCurrency", "seen")]
    );
    let own_file = code(
        &cfg,
        &conn,
        "dashboard/src/money.ts",
        NEW_FORMATTER,
        &["backend/src/money.ts"],
    );
    assert!(own_file.injected.is_empty());
}

#[test]
fn a_prompt_needs_a_domain_group_and_a_second_group_close_by() {
    let (cfg, conn) = fixture("prompt");
    assert_eq!(
        symbols(&prompt(&cfg, &conn, "add VAT to the invoice total")),
        ["calculateTax"]
    );
    assert!(
        prompt(&cfg, &conn, "how many dishes do we show now?")
            .injected
            .is_empty()
    );
    assert!(prompt(&cfg, &conn, "format the amount nicely").injected.is_empty());
    let far = format!("the vat is wrong {} what is the total", "and so on ".repeat(10));
    assert!(prompt(&cfg, &conn, &far).injected.is_empty());
}

#[test]
fn reindexing_picks_up_edits_and_removals() {
    let (cfg, mut conn) = fixture("reindex");
    std::fs::write(
        cfg.root.join("backend/src/html.ts"),
        "export function escapeMarkup(text: string) {\n  return text\n}\n",
    )
    .unwrap();
    assert!(indexer::index_file(&cfg, &mut conn, "backend/src/html.ts").unwrap());
    let text = "function escapeHtml(value: string) {\n  return value\n}";
    assert!(
        code(&cfg, &conn, "dashboard/src/page.ts", text, &[])
            .injected
            .is_empty()
    );
    std::fs::remove_file(cfg.root.join("backend/src/tax.ts")).unwrap();
    let stats = indexer::index_all(&cfg, &mut conn).unwrap();
    assert_eq!((stats.reindexed, stats.removed), (0, 1));
}

#[test]
fn hook_targets_are_source_files_but_not_tests() {
    assert!(config::is_hook_target("web/src/utilities/price.ts"));
    assert!(!config::is_hook_target("web/src/__test__/price.test.ts"));
    assert!(!config::is_hook_target("docs/notes.md"));
}

fn searched(cfg: &Config, conn: &Connection, pattern: &str, scope: &str, empty: bool) -> Outcome {
    let request = Search {
        pattern,
        scopes: &[scope.to_string()],
        empty,
    };
    search::for_pattern(cfg, conn, &request, &|_| false).unwrap()
}

#[test]
fn an_empty_search_is_pointed_to_the_same_name_in_another_package() {
    let (cfg, conn) = fixture("search-empty");
    let outcome = searched(&cfg, &conn, r"function escapeHtml\(", "dashboard/src", true);
    assert_eq!(symbols(&outcome), ["escapeHtml"]);
    assert!(symbols(&searched(&cfg, &conn, "escapeHtml", "dashboard/src", false)).is_empty());
    assert!(symbols(&searched(&cfg, &conn, "escapeHtml", "backend/src", true)).is_empty());
}

#[test]
fn a_list_of_synonyms_finds_what_goes_by_another_word() {
    let (cfg, conn) = fixture("search-synonyms");
    let outcome = searched(&cfg, &conn, "(vat|VAT|moms)", "backend/src", false);
    assert_eq!(symbols(&outcome), ["calculateTax", "getTaxByPercentage"]);
    let text = search::render(&cfg, &outcome.injected);
    assert!(text.ends_with("- project backend: backend/src/tax.ts — calculateTax, getTaxByPercentage"));
    assert!(symbols(&searched(&cfg, &conn, "vatRate", "backend/src", false)).is_empty());
}

#[test]
fn a_search_for_an_api_is_pointed_to_wrappers_outside_the_searched_paths() {
    let (cfg, conn) = fixture("search-api");
    let outcome = searched(
        &cfg,
        &conn,
        r"Intl\.NumberFormat|style: 'currency'",
        "dashboard/src",
        false,
    );
    assert_eq!(symbols(&outcome), ["toMoney"]);
    assert!(search::render(&cfg, &outcome.injected).contains(
        "- project backend, not exported: toMoney(amount: number, currency: string) — backend/src/money.ts:1"
    ));
    let one_file = searched(&cfg, &conn, "NumberFormat", "dashboard/src/money.ts", false);
    assert!(symbols(&one_file).is_empty());
}

#[test]
fn the_search_command_ranks_by_shared_concepts() {
    let (cfg, conn) = fixture("search-words");
    let text = search::by_words(&cfg, &conn, &[], "vat percentage", None).unwrap();
    assert!(text.starts_with(
        "- project backend: getTaxByPercentage(priceWithTax: number, taxRate: number) — backend/src/tax.ts:1"
    ));
}

#[test]
fn a_pointer_says_what_the_helper_does() {
    let (cfg, conn) = fixture("pointer-text");
    let text = search::by_words(&cfg, &conn, &[], "menu", None).unwrap();
    assert_eq!(
        text,
        "- project backend: menuOf(dish: string) — backend/src/menu.ts:2\n    The menu a dish belongs to.\n    = dish"
    );
}

#[test]
fn search_reads_parameters_and_says_what_can_be_imported() {
    let (cfg, conn) = fixture("search-for");
    let text = search::by_words(&cfg, &conn, &[], "order", Some("backend")).unwrap();
    assert!(text.starts_with("- this project: calculateTax(order: Order): number — backend/src/tax.ts:4"));
    let text = search::by_words(&cfg, &conn, &[], "currency amount", Some("backend")).unwrap();
    assert!(text.starts_with("- project dashboard, not importable here: formatCurrency("));
    let text = search::by_words(&cfg, &conn, &[], "money", Some("backend")).unwrap();
    assert!(text.starts_with("- this project, not exported: toMoney("));
}

#[test]
fn a_generated_description_makes_code_findable_by_words_it_does_not_use() {
    let (cfg, conn) = fixture("describe");
    assert_eq!(
        search::by_words(&cfg, &conn, &[], "sanitize markup", None).unwrap(),
        "(nothing in the index matches)"
    );
    let dir = cfg.state_dir().join("chunks");
    let written = crate::describe::export(&cfg, &conn, &dir, Some("backend"), 100).unwrap();
    assert_eq!((written.symbols, written.chunks), (5, 1));
    let page = std::fs::read_to_string(dir.join("chunk-01.md")).unwrap();
    let id = page
        .lines()
        .find(|l| l.contains("backend/src/html.ts"))
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap();
    let answer = format!(
        r#"{{"id":"{id}","description":"Escapes text for HTML.","phrases":["sanitize markup"]}}
{{"id":"f999","description":"Unknown id.","phrases":["x"]}}"#
    );
    std::fs::write(dir.join("chunk-01.out.jsonl"), answer).unwrap();
    let read = crate::describe::ingest(&conn, &dir).unwrap();
    assert_eq!((read.stored, read.invalid, read.missing[0].1.len()), (1, 1, 4));
    let text = search::by_words(&cfg, &conn, &[], "sanitize markup", None).unwrap();
    assert!(text.contains("escapeHtml(text: string) — backend/src/html.ts:1\n    Escapes text for HTML."));
    let again = crate::describe::export(&cfg, &conn, &dir, Some("backend"), 100).unwrap();
    assert_eq!(again.symbols, 4);
}

#[test]
fn a_repo_that_is_one_project_is_indexed_from_its_root() {
    let config = r#"
[[project]]
name = "site"
root = "."
include = ["src/**"]

[concepts.generic]
format = ["format", "pretty"]
currency = ["currency", "amount"]
"#;
    let files = [
        (
            "src/money.ts",
            "export const formatCurrency = (amount: number) => `${amount} kr`\n",
        ),
        (
            "scripts/build.ts",
            "export const formatAmount = (amount: number) => amount\n",
        ),
    ];
    let (cfg, conn) = fixture_of("single-project", config, &files);
    assert_eq!(
        cfg.project_of("src/money.ts")
            .map(|(p, inner)| (p.name.as_str(), inner)),
        Some(("site", "src/money.ts"))
    );
    assert!(!cfg.is_indexed("scripts/build.ts"));
    let outcome = code(
        &cfg,
        &conn,
        "src/cart.ts",
        "const prettyAmount = (v: number) => `${v}`\n",
        &[],
    );
    assert_eq!(symbols(&outcome), ["formatCurrency"]);
    let text = search::by_words(&cfg, &conn, &[], "format currency", Some("site")).unwrap();
    assert!(text.starts_with("- this project: formatCurrency(amount: number) — src/money.ts:1"));
    let said = search::announcement(&cfg);
    assert!(said.contains("search --for src/util/price.ts") && !said.contains("packages"));
}

#[test]
fn a_project_can_import_from_the_projects_its_config_lists() {
    let config = r#"
[[project]]
name = "app"
root = "packages/app"
include = ["src/**"]
imports = ["shared", "plain"]

[[project]]
name = "shared"
root = "packages/shared"
include = ["src/**"]
package = "@acme/shared"

[[project]]
name = "plain"
root = "packages/plain"
include = ["src/**"]

[[project]]
name = "admin"
root = "packages/admin"
include = ["src/**"]

[concepts.generic]
format = ["format", "pretty"]
currency = ["currency", "amount"]
date = ["date", "day"]
"#;
    let files = [
        (
            "packages/shared/src/money.ts",
            "export const formatCurrency = (amount: number) => `${amount} kr`\nconst formatAmount = (amount: number) => amount\n",
        ),
        (
            "packages/plain/src/date.ts",
            "export const formatDate = (date: Date) => date.toISOString()\n",
        ),
        (
            "packages/admin/src/money.ts",
            "export const prettyCurrency = (amount: number) => `${amount}`\n",
        ),
    ];
    let (cfg, conn) = fixture_of("workspace", config, &files);
    let from_app = search::by_words(&cfg, &conn, &[], "format currency", Some("app")).unwrap();
    assert!(from_app.starts_with(
        "- project shared, import from @acme/shared: formatCurrency(amount: number) — packages/shared/src/money.ts:1"
    ));
    assert!(from_app.contains("- project shared, not exported: formatAmount("));
    assert!(from_app.contains("- project admin, not importable here: prettyCurrency("));
    let dates = search::by_words(&cfg, &conn, &[], "format date", Some("app")).unwrap();
    assert!(dates.starts_with("- project plain, importable here: formatDate("));
    // The list is one-way: shared does not import from app, and admin lists nothing.
    let from_admin = search::by_words(&cfg, &conn, &[], "format currency", Some("admin")).unwrap();
    assert!(from_admin.starts_with("- this project: prettyCurrency("));
    assert!(from_admin.contains("- project shared, not importable here: formatCurrency("));
    let written = code(
        &cfg,
        &conn,
        "packages/app/src/cart.ts",
        "const prettyAmount = (v: number) => `${v}`\n",
        &[],
    );
    assert_eq!(written.injected[0].symbol, "formatCurrency");
    assert!(matcher::render(&cfg, &written.injected, Some("app")).contains("import from @acme/shared"));
}

#[test]
fn an_import_of_an_unknown_project_fails_the_config_check() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-fixtures/bad-imports");
    std::fs::create_dir_all(root.join(".claude")).unwrap();
    let config = "[[project]]\nname = \"app\"\nroot = \"app\"\ninclude = [\"src/**\"]\nimports = [\"shraed\"]\n";
    std::fs::write(root.join(config::CONFIG_PATH), config).unwrap();
    let error = Config::load(&root).unwrap().check().unwrap_err().to_string();
    assert_eq!(error, "project app: imports shraed, which is not a project");
}

const LINKING: &str = r#"
[[project]]
name = "shop"
root = "."
include = ["src/**"]

[concepts.generic]
format = ["format", "pretty"]
currency = ["currency", "amount", "price"]
date = ["date", "day"]

[[fingerprint]]
name = "currency format"
hints = ["Intl.NumberFormat"]
pattern = '''Intl\.NumberFormat\((?s:.{0,300}?)style:\s*['"]currency'''
"#;

const LINKED_FILES: &[(&str, &str)] = &[
    (
        "src/money.ts",
        "export const formatCurrency = (amount: number, currency: string) =>\n  new Intl.NumberFormat('sv-SE', { style: 'currency', currency }).format(amount / 100)\n",
    ),
    (
        "src/dates.ts",
        "const formatDay = (date: Date) => date.toISOString().slice(0, 10)\n",
    ),
];

/// A repo beside the fixtures that has no config of its own.
fn bare_repo(name: &str) -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-fixtures")
        .join(name);
    let _ = std::fs::remove_dir_all(&root);
    for (path, content) in LINKED_FILES {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, content).unwrap();
    }
    root
}

#[test]
fn a_linked_repo_is_searched_and_pointed_to_with_what_can_be_imported_from_it() {
    let kit = bare_repo("linked-kit");
    let config = format!("{LINKING}\n[[linked]]\nname = \"kit\"\npath = \"../linked-kit\"\npackage = \"@acme/kit\"\n");
    let own = (
        "src/cart.ts",
        "export const cartTotal = (lines: number[]) => lines.length\n",
    );
    let (cfg, conn) = fixture_of("linked-shop", &config, &[own]);
    for (name, outcome) in crate::linked::index(&cfg, &crate::linked::Fetch::Never) {
        assert_eq!(outcome.map(|s| s.scanned).map_err(|e| e.to_string()), Ok(2), "{name}");
    }
    assert!(!kit.join(".claude").exists(), "nothing is written into the linked repo");
    let links = crate::linked::open(&cfg);
    let kit = kit.canonicalize().unwrap();

    let text = search::by_words(&cfg, &conn, &links, "format currency", Some("shop")).unwrap();
    assert!(
        text.contains(&format!(
            "- repo kit, import from @acme/kit: formatCurrency(amount: number, currency: string) — {}:1",
            kit.join("src/money.ts").display()
        )),
        "{text}"
    );
    let text = search::by_words(&cfg, &conn, &links, "format date", Some("shop")).unwrap();
    assert!(
        text.contains("- repo kit, not exported: formatDay(date: Date)"),
        "{text}"
    );

    let request = Request {
        text: NEW_FORMATTER,
        kind: TextKind::Code,
        project: Some("shop"),
        target_file: Some("src/Total.tsx"),
    };
    let outcome = matcher::find(&cfg, &conn, &links, &request, &|_| false).unwrap();
    assert_eq!(symbols(&outcome), ["formatCurrency"]);
    let text = matcher::render(&cfg, &outcome.injected, Some("shop"));
    assert!(
        text.starts_with("Related code already in this repo or one linked to it"),
        "{text}"
    );
    assert!(
        text.contains("- repo kit, import from @acme/kit: formatCurrency"),
        "{text}"
    );
}

#[test]
fn a_linked_repo_without_a_package_name_is_not_importable() {
    bare_repo("linked-lib");
    let config = format!("{LINKING}\n[[linked]]\nname = \"lib\"\npath = \"../linked-lib\"\n");
    let (cfg, conn) = fixture_of("linked-plain", &config, &[]);
    crate::linked::index(&cfg, &crate::linked::Fetch::Never);
    let links = crate::linked::open(&cfg);
    let text = search::by_words(&cfg, &conn, &links, "format currency", Some("shop")).unwrap();
    assert!(
        text.contains("- repo lib, not importable here: formatCurrency"),
        "{text}"
    );
}

#[test]
fn a_git_link_is_fetched_into_the_cache_and_indexed_there() {
    let origin = bare_repo("linked-origin");
    let git = |args: &[&str]| {
        let identity = ["-c", "user.name=test", "-c", "user.email=test@example.com"];
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&origin)
            .args(identity)
            .args(args)
            .output()
            .unwrap()
            .status;
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "first"]);
    let config = format!(
        "{LINKING}\n[[linked]]\nname = \"origin\"\ngit = \"{}\"\npackage = \"@acme/origin\"\n",
        origin.display()
    );
    let (cfg, conn) = fixture_of("linked-git", &config, &[]);
    let _ = std::fs::remove_dir_all(crate::linked::root(&cfg, &cfg.links[0]));
    // Without fetching there is no checkout, and the search still answers from this repo alone.
    assert!(crate::linked::index(&cfg, &crate::linked::Fetch::Never)[0].1.is_err());
    assert!(crate::linked::open(&cfg).is_empty());
    let stats = crate::linked::index(&cfg, &crate::linked::Fetch::All)
        .remove(0)
        .1
        .unwrap();
    assert_eq!(stats.scanned, 2);
    let links = crate::linked::open(&cfg);
    let text = search::by_words(&cfg, &conn, &links, "format currency", Some("shop")).unwrap();
    assert!(
        text.contains("- repo origin, import from @acme/origin: formatCurrency"),
        "{text}"
    );
    assert!(text.contains("target/test-fixtures/cache/origin-"), "{text}");
}

#[test]
fn a_link_needs_a_path_or_a_git_url_and_a_name_of_its_own() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-fixtures/linked-check");
    let check = |linked: &str| {
        std::fs::create_dir_all(root.join(".claude")).unwrap();
        std::fs::write(root.join(config::CONFIG_PATH), format!("{LINKING}\n{linked}")).unwrap();
        Config::load(&root).unwrap().check().unwrap_err().to_string()
    };
    assert_eq!(
        check("[[linked]]\nname = \"kit\"\n"),
        "linked kit: give either path or git"
    );
    assert_eq!(
        check("[[linked]]\nname = \"shop\"\npath = \"../kit\"\n"),
        "linked shop: the name is already used"
    );
}

#[test]
fn setup_adds_its_hooks_beside_the_ones_already_there_and_replaces_its_own() {
    let before = serde_json::json!({
        "model": "opus",
        "hooks": {"PreToolUse": [
            {"matcher": "Bash", "hooks": [{"type": "command", "command": "lint.sh"}]},
            {"matcher": "Edit", "hooks": [{"type": "command", "command": "/old/code-index hook"}]},
        ]},
    });
    let after = crate::setup::with_hooks(before, "/new/code-index");
    assert_eq!(after["model"], "opus");
    let pre = after["hooks"]["PreToolUse"].as_array().unwrap();
    assert_eq!(pre.len(), 2);
    assert_eq!(pre[0]["hooks"][0]["command"], "lint.sh");
    assert_eq!(pre[1]["matcher"], "Edit|Write|MultiEdit");
    assert_eq!(
        pre[1]["hooks"][0]["command"],
        "b='/new/code-index'; [ -x \"$b\" ] || exit 0; exec \"$b\" hook"
    );
    assert_eq!(after["hooks"]["SessionStart"][0]["hooks"][0]["timeout"], 10);
    assert_eq!(crate::setup::with_hooks(after.clone(), "/new/code-index"), after);
}
