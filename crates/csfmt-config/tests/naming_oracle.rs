//! Naming rule parsing, ordering and name checks against Roslyn's own answers.
//!
//! The data in `tests/data/naming_*.txt` was written by
//! `csfmt-parity-tools/roslyn-style-tests/naming/oracle_data.py`, which asks the assemblies of
//! `dotnet format` (SDK 10.0.401) by reflection: `EditorConfigNamingStyleParser` for random
//! configurations (with cyclic orders, odd values, up to 45 rules) and
//! `NamingStyle.IsNameCompliant` for random names. `CSFMT_NAMING_ORACLE` names another
//! directory with a larger set.

use std::path::{Path, PathBuf};

use csfmt_config::{Capitalization, ConfigFs, NamingRule, NamingStyle, resolve_options};

struct OneConfig<'a>(&'a str);

impl ConfigFs for OneConfig<'_> {
    fn read_to_string(&self, path: &Path) -> Option<String> {
        (path == Path::new("/r/.editorconfig")).then(|| self.0.to_string())
    }
}

fn data(name: &str) -> String {
    let dir = std::env::var_os("CSFMT_NAMING_ORACLE")
        .map_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data"), PathBuf::from);
    std::fs::read_to_string(dir.join(name)).expect("oracle data")
}

fn describe(rule: &NamingRule) -> String {
    fn list<T: std::fmt::Debug>(items: &[T]) -> String {
        items.iter().map(|i| format!("{i:?}")).collect::<Vec<_>>().join(",")
    }
    let (symbols, style) = (&rule.symbols, &rule.style);
    [
        symbols.name.clone(),
        style.name.clone(),
        format!("{:?}", rule.severity),
        list(&symbols.applicable_kinds),
        list(&symbols.applicable_accessibilities),
        list(&symbols.required_modifiers),
        style.required_prefix.clone(),
        style.required_suffix.clone(),
        style.word_separator.clone(),
        format!("{:?}", style.capitalization),
    ]
    .join("|")
}

#[test]
fn rules_are_parsed_and_ordered_like_roslyn() {
    check_rules(&data("naming_rules.txt"));
}

/// Roslyn's `EditorConfigNamingStyleParserTests`, as data (`parser_tests.py`, beside
/// `oracle_data.py`).
#[test]
fn roslyn_parser_tests() {
    check_rules(include_str!("data/naming_roslyn_tests.txt"));
}

fn check_rules(data: &str) {
    let mut failures = Vec::new();
    let mut total = 0;
    for case in data.split("### config\n").skip(1) {
        let (config, expected) = case.split_once("### rules\n").expect("rules section");
        total += 1;
        let rules = resolve_options(Path::new("/r/A.cs"), &OneConfig(config)).naming_rules();
        let actual: String = rules.iter().map(|r| describe(r) + "\n").collect();
        let defaults = rules.first().is_some_and(|r| r.style.name == "Pascal Case");
        if if expected.is_empty() { !defaults } else { actual != expected } {
            failures.push(format!("{config}--- expected\n{expected}--- actual\n{actual}"));
        }
    }
    assert!(failures.is_empty(), "{} of {total} differ, first:\n{}", failures.len(), failures[0]);
    assert!(total >= 60);
}

#[test]
fn names_are_checked_like_roslyn() {
    let data = data("naming_names.txt");
    let mut failures = Vec::new();
    let mut total = 0;
    for case in data.split("### style ").skip(1) {
        let mut lines = case.lines();
        let spec: Vec<&str> = lines.next().expect("style").split('|').collect();
        let style = NamingStyle {
            name: String::new(),
            required_prefix: spec[0].to_string(),
            required_suffix: spec[1].to_string(),
            word_separator: spec[2].to_string(),
            capitalization: match spec[3] {
                "PascalCase" => Capitalization::PascalCase,
                "CamelCase" => Capitalization::CamelCase,
                "FirstWordUpper" => Capitalization::FirstWordUpper,
                "AllUpper" => Capitalization::AllUpper,
                "AllLower" => Capitalization::AllLower,
                other => panic!("{other}"),
            },
        };
        for line in lines {
            let (name, expected) = line.split_once('|').expect("name|reason");
            total += 1;
            let actual = style.failure_reason(name).unwrap_or_default().replace('\n', "\\n");
            if actual != expected {
                failures.push(format!("{spec:?} {name}: expected {expected:?}, actual {actual:?}"));
            }
        }
    }
    assert!(failures.is_empty(), "{} of {total} differ:\n{}", failures.len(), failures[..failures.len().min(30)].join("\n"));
    assert!(total >= 2000);
}
