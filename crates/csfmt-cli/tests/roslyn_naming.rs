//! IDE1006 against `dotnet format`: Roslyn's `NamingStylesTests` and projects that probe the
//! symbols, rules, suppressions and interfaces the naming analyzer looks at.
//!
//! `tests/roslyn_naming/cases.txt` holds the projects: `=== name`, then a section `--- path` for
//! each file, and `--- expected` with the diagnostics `dotnet format style --verify-no-changes
//! --severity info --diagnostics IDE1006` reports (`file:line:column: severity IDE1006: message`). It is generated
//! by `csfmt-parity-tools/roslyn-style-tests/naming/build_cases.py`; do not edit it by hand.
//! A case passes when csfmt reports the same. The cases of `known_failures.txt` must fail.
//!
//! `CSFMT_NAMING_CASES=<file>` runs other cases, and only prints the differences.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;

const PROJECT: &str = r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <TargetFramework>net10.0</TargetFramework>
    <OutputType>Library</OutputType>
    <LangVersion>preview</LangVersion>
    <AllowUnsafeBlocks>true</AllowUnsafeBlocks>
  </PropertyGroup>
</Project>
"#;

/// The sections of every case, by path.
fn parse(text: &str) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut cases: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let (mut name, mut path) = (String::new(), String::new());
    for line in text.split_inclusive('\n') {
        if let Some(case) = line.strip_prefix("=== ") {
            name = case.trim_end().to_string();
            assert!(cases.insert(name.clone(), BTreeMap::new()).is_none(), "duplicate case {name}");
        } else if let Some(section) = line.strip_prefix("--- ") {
            path = section.trim_end().to_string();
            cases.get_mut(&name).unwrap().insert(path.clone(), String::new());
        } else {
            cases.get_mut(&name).unwrap().get_mut(&path).unwrap().push_str(line);
        }
    }
    cases
}

/// The diagnostics csfmt reports for each case, in the form of `expected`.
fn run(cases: &BTreeMap<String, BTreeMap<String, String>>, dir: &Path) -> BTreeMap<String, BTreeSet<String>> {
    let mut solution = String::from("<Solution>\n");
    for (name, sections) in cases {
        for (path, text) in sections.iter().filter(|(path, _)| *path != "expected") {
            let file = dir.join(name).join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        if !sections.contains_key("case.csproj") {
            fs::write(dir.join(name).join("case.csproj"), PROJECT).unwrap();
        }
        solution.push_str(&format!("  <Project Path=\"{name}/case.csproj\" />\n"));
    }
    solution.push_str("</Solution>\n");
    fs::write(dir.join("all.slnx"), solution).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_csfmt"))
        .args(["style", "all.slnx", "--verify-no-changes", "--severity", "info", "--diagnostics", "IDE1006"])
        .current_dir(dir)
        .output()
        .unwrap();
    let text = String::from_utf8(output.stdout).unwrap() + &String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(2), "{text}");
    let mut found: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    // Windows writes the same folder in several ways; its name is unique.
    let root = format!("{}/", dir.file_name().unwrap().to_string_lossy());
    for line in text.lines().filter(|l| l.contains(" IDE1006: ")) {
        // path(line,column): severity IDE1006: message [project]
        let line = line.replace('\\', "/");
        let line = line.split_once(&root).unwrap().1;
        let (location, rest) = line.split_once("): ").unwrap();
        let (path, position) = location.rsplit_once('(').unwrap();
        let (case, file) = path.split_once('/').unwrap();
        let message = rest.rsplit_once(" [").map_or(rest, |(message, _)| message);
        let diagnostic = format!("{file}:{}: {message}", position.replace(',', ":"));
        found.entry(case.to_string()).or_default().insert(diagnostic);
    }
    found
}

#[test]
fn naming_diagnostics_match_dotnet_format() {
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("roslyn_naming");
    let other = std::env::var_os("CSFMT_NAMING_CASES");
    let cases = parse(&fs::read_to_string(other.clone().map_or(corpus.join("cases.txt"), Into::into)).unwrap());
    let known: BTreeSet<String> = fs::read_to_string(corpus.join("known_failures.txt"))
        .unwrap()
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect();
    let dir = std::env::temp_dir().join(format!("csfmt_roslyn_naming_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let found = run(&cases, &dir);
    let _ = fs::remove_dir_all(&dir);

    let mut failing = BTreeSet::new();
    let mut differences = String::new();
    for (name, sections) in &cases {
        let expected: BTreeSet<String> = sections["expected"].lines().map(str::to_string).collect();
        let actual = found.get(name).cloned().unwrap_or_default();
        if expected != actual {
            failing.insert(name.clone());
            differences.push_str(&format!("=== {name}\n"));
            for line in expected.difference(&actual) {
                differences.push_str(&format!("  only dotnet: {line}\n"));
            }
            for line in actual.difference(&expected) {
                differences.push_str(&format!("  only csfmt: {line}\n"));
            }
        }
    }
    println!("IDE1006 cases: {} of {} match\n{differences}", cases.len() - failing.len(), cases.len());
    if other.is_none() {
        assert_eq!(failing, known, "failing cases (left) and known_failures.txt (right) differ\n{differences}");
    }
}
