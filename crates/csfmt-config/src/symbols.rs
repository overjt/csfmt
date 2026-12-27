//! Preprocessor symbols and properties the C# compiler sees for a project, as `dotnet
//! format` loads it.
//!
//! `dotnet format` opens a project through MSBuild with the default configuration
//! (`Debug|AnyCPU`). A multi-targeted project (`<TargetFrameworks>`) is opened once per
//! target framework (an inner build with `TargetFramework` as a global property); each
//! document is formatted with the parse options of the first build, in solution and
//! target framework order, that compiles it. The symbols of a build are:
//!
//! 1. `DEBUG;TRACE` from the SDK defaults (SDK-style projects),
//! 2. every `<DefineConstants>` assignment whose MSBuild conditions hold for that build
//!    (in evaluation order, honoring `$(DefineConstants)`, `<Choose>` branches, and string
//!    property functions such as `$(TargetFramework.StartsWith('net4'))`),
//! 3. the SDK's implicit target framework symbols (`NET8_0`, `NETSTANDARD2_0_OR_GREATER`,
//!    `NETFRAMEWORK`, ...), unless `DisableImplicitFrameworkDefines` is `true`.
//!
//! Folder workspaces (`--folder`) have no project, hence no symbols.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// One property assignment recorded while evaluating a project (outside targets), in
/// evaluation order, with every condition that guards it: its own `Condition`, its
/// enclosing groups', and for `<When>` / `<Otherwise>` branches of a `<Choose>` the
/// negation of the preceding branches' conditions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyAssignment {
    /// Lowercase property name.
    pub name: String,
    pub raw: String,
    pub conditions: Vec<String>,
    /// Directory of the file the assignment is in: relative `Exists(...)` paths and
    /// `$(MSBuildThisFileDirectory)` in its conditions refer to it.
    pub dir: PathBuf,
}

/// Negates an MSBuild condition (used for the branches of a `<Choose>` after the first).
pub(crate) fn negate_condition(cond: &str) -> String {
    format!("!({cond})")
}

/// Evaluates a list of conditions written in a file of directory `dir`: `Some(false)` if
/// one is false, `None` if none is false and one is not understood, `Some(true)` otherwise.
pub(crate) fn evaluate_conditions(
    conditions: &[String],
    props: &BTreeMap<String, String>,
    dir: &Path,
) -> Option<bool> {
    let with_this_file;
    let props = if conditions
        .iter()
        .any(|c| c.to_ascii_lowercase().contains("msbuildthisfile"))
    {
        let mut p = props.clone();
        p.insert(
            "msbuildthisfiledirectory".into(),
            format!(
                "{}/",
                std::path::absolute(dir)
                    .unwrap_or_else(|_| dir.to_path_buf())
                    .display()
                    .to_string()
                    .trim_end_matches('/')
            ),
        );
        with_this_file = p;
        &with_this_file
    } else {
        props
    };
    let mut known = true;
    for cond in conditions {
        match evaluate_condition_in(cond, props, Some(dir)) {
            Some(false) => return Some(false),
            None => known = false,
            Some(true) => {}
        }
    }
    known.then_some(true)
}

/// A parsed target framework moniker.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Tfm {
    /// `.NETCoreApp`, `.NETStandard`, or `.NETFramework`.
    identifier: &'static str,
    version: Vec<u32>,
    platform: Option<String>,
}

/// C# language version, as `major * 10 + minor` (`73` = C# 7.3, `100` = C# 10).
pub type LanguageVersion = u16;

/// The latest C# version the SDK 11.0.101 compiler supports (`latest`, `default`,
/// `latestMajor`, `_MaxAvailableLangVersion`): C# 15.
pub const LATEST_LANGUAGE_VERSION: LanguageVersion = 150;

/// `<LangVersion>preview</LangVersion>`: above every released version.
pub const PREVIEW_LANGUAGE_VERSION: LanguageVersion = u16::MAX;

/// The C# language version a project compiles with, like the SDK computes it: an explicit
/// `<LangVersion>`, else `_MaxSupportedLangVersion` of the target framework
/// (`Microsoft.CSharp.Core.targets`: 7.3 for .NET Framework, .NET Standard < 2.1,
/// .NET Core < 3.0 and any other framework; 8.0 for .NET Core 3.x and .NET Standard 2.1;
/// `9 + (major - 5)` for .NET 5+, capped at 15.0).
pub fn project_language_version(
    lang_version: Option<&str>,
    target_framework: Option<&str>,
) -> LanguageVersion {
    if let Some(explicit) = lang_version.and_then(parse_lang_version) {
        return explicit;
    }
    let Some(tfm) = target_framework.and_then(parse_tfm) else {
        return 73;
    };
    let major = tfm.version.first().copied().unwrap_or(0);
    let minor = tfm.version.get(1).copied().unwrap_or(0);
    match tfm.identifier {
        ".NETCoreApp" if major >= 5 => {
            let v = (9 + (major - 5)).min(15);
            (v * 10) as LanguageVersion
        }
        ".NETCoreApp" if major >= 3 => 80,
        ".NETStandard" if major == 2 && minor == 1 => 80,
        _ => 73,
    }
}

/// Parses a `<LangVersion>` value (`latest`, `preview`, `9`, `7.3`, `ISO-2`, ...).
fn parse_lang_version(raw: &str) -> Option<LanguageVersion> {
    let v = raw.trim().to_ascii_lowercase();
    match v.as_str() {
        "" => None,
        "latest" | "default" | "latestmajor" => Some(LATEST_LANGUAGE_VERSION),
        "preview" => Some(PREVIEW_LANGUAGE_VERSION),
        "iso-1" => Some(10),
        "iso-2" => Some(20),
        _ => {
            let (major, minor) = v.split_once('.').unwrap_or((v.as_str(), "0"));
            let major: u16 = major.parse().ok()?;
            let minor: u16 = minor.parse().ok()?;
            Some(major * 10 + minor)
        }
    }
}

fn parse_tfm(raw: &str) -> Option<Tfm> {
    let lower = raw.trim().to_ascii_lowercase();
    let (base, platform) = match lower.split_once('-') {
        Some((b, p)) => (b, Some(p.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.'))),
        None => (lower.as_str(), None),
    };
    let platform = platform.filter(|p| !p.is_empty()).map(str::to_string);
    let parse_dotted = |s: &str| -> Option<Vec<u32>> {
        s.split('.').map(|p| p.parse::<u32>().ok()).collect()
    };
    if let Some(v) = base.strip_prefix("netstandard") {
        return Some(Tfm {
            identifier: ".NETStandard",
            version: parse_dotted(v)?,
            platform: None,
        });
    }
    if let Some(v) = base.strip_prefix("netcoreapp") {
        return Some(Tfm {
            identifier: ".NETCoreApp",
            version: parse_dotted(v)?,
            platform: None,
        });
    }
    let v = base.strip_prefix("net")?;
    if v.contains('.') {
        let version = parse_dotted(v)?;
        if version.first().is_some_and(|&major| major >= 5) {
            return Some(Tfm {
                identifier: ".NETCoreApp",
                version,
                platform,
            });
        }
        return None;
    }
    if !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()) {
        // `net462` -> 4.6.2, `net48` -> 4.8, `net35` -> 3.5
        return Some(Tfm {
            identifier: ".NETFramework",
            version: v.chars().filter_map(|c| c.to_digit(10)).collect(),
            platform: None,
        });
    }
    None
}

fn version_le(a: &[u32], b: &[u32]) -> bool {
    let len = a.len().max(b.len());
    for i in 0..len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        if x != y {
            return x < y;
        }
    }
    true
}

fn join_version(v: &[u32], sep: &str) -> String {
    v.iter().map(u32::to_string).collect::<Vec<_>>().join(sep)
}

/// Implicit preprocessor symbols the .NET SDK defines for a target framework.
pub fn implicit_framework_symbols(tfm: &str) -> Vec<String> {
    let Some(tfm) = parse_tfm(tfm) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    match tfm.identifier {
        ".NETFramework" => {
            out.push("NETFRAMEWORK".to_string());
            out.push(format!("NET{}", join_version(&tfm.version, "")));
            const KNOWN: &[&[u32]] = &[
                &[2, 0],
                &[3, 0],
                &[3, 5],
                &[4, 0],
                &[4, 5],
                &[4, 5, 1],
                &[4, 5, 2],
                &[4, 6],
                &[4, 6, 1],
                &[4, 6, 2],
                &[4, 7],
                &[4, 7, 1],
                &[4, 7, 2],
                &[4, 8],
                &[4, 8, 1],
            ];
            for v in KNOWN.iter().filter(|v| version_le(v, &tfm.version)) {
                out.push(format!("NET{}_OR_GREATER", join_version(v, "")));
            }
        }
        ".NETStandard" => {
            out.push("NETSTANDARD".to_string());
            out.push(format!("NETSTANDARD{}", join_version(&tfm.version, "_")));
            const KNOWN: &[&[u32]] = &[
                &[1, 0],
                &[1, 1],
                &[1, 2],
                &[1, 3],
                &[1, 4],
                &[1, 5],
                &[1, 6],
                &[2, 0],
                &[2, 1],
            ];
            for v in KNOWN.iter().filter(|v| version_le(v, &tfm.version)) {
                out.push(format!("NETSTANDARD{}_OR_GREATER", join_version(v, "_")));
            }
        }
        _ => {
            const CORE: &[&[u32]] = &[
                &[1, 0],
                &[1, 1],
                &[2, 0],
                &[2, 1],
                &[2, 2],
                &[3, 0],
                &[3, 1],
            ];
            let major = tfm.version.first().copied().unwrap_or(0);
            out.push("NETCOREAPP".to_string());
            if major >= 5 {
                out.push("NET".to_string());
                out.push(format!("NET{}", join_version(&pad2(&tfm.version), "_")));
            } else {
                out.push(format!("NETCOREAPP{}", join_version(&pad2(&tfm.version), "_")));
            }
            for v in CORE.iter().filter(|v| version_le(v, &tfm.version)) {
                out.push(format!("NETCOREAPP{}_OR_GREATER", join_version(v, "_")));
            }
            for m in 5..=major {
                out.push(format!("NET{m}_0_OR_GREATER"));
            }
            if let Some(platform) = &tfm.platform {
                out.push(platform.to_ascii_uppercase());
            }
        }
    }
    out
}

fn pad2(v: &[u32]) -> Vec<u32> {
    let mut v = v.to_vec();
    while v.len() < 2 {
        v.push(0);
    }
    v
}

/// One build of a project as `dotnet format` opens it: `Debug|AnyCPU` and, for a
/// multi-targeted project (`<TargetFrameworks>`), one target framework passed as a global
/// property (one build per framework, like MSBuildWorkspace's inner builds).
pub(crate) struct BuildInput<'a> {
    pub sdk_style: bool,
    /// The build's target framework (the inner build's, or the project's only one).
    pub tfm: Option<&'a str>,
    /// `true` for an inner build of a multi-targeted project: `TargetFramework` is a global
    /// property, visible from the first imported file on and not overridable. Otherwise it is
    /// an ordinary property, empty until the project sets it.
    pub global_tfm: bool,
    pub assignments: &'a [PropertyAssignment],
    /// The project's directory (`$(MSBuildProjectDirectory)`).
    pub project_dir: &'a Path,
    /// Index of the first assignment that comes from the SDK targets phase
    /// (`Directory.Build.targets`): `TargetFrameworkIdentifier` / `TargetFrameworkVersion`
    /// are only defined from there on (the SDK infers them in its `.targets`).
    pub targets_at: usize,
    /// Properties of the flat (condition-blind) evaluation: kept for properties that are
    /// never assigned under a condition.
    pub flat_props: &'a BTreeMap<String, String>,
}

/// The properties and preprocessor symbols of one build.
pub(crate) struct BuildEvaluation {
    pub props: BTreeMap<String, String>,
    pub symbols: Vec<String>,
}

/// Replays the recorded property assignments in order for one build, evaluating their
/// conditions, and computes the preprocessor symbols the compiler sees.
pub(crate) fn evaluate_build(input: &BuildInput<'_>) -> BuildEvaluation {
    let mut props = input.flat_props.clone();
    // Properties assigned under a condition (and the ones whose value depends on the build)
    // are recomputed in order; the others keep their flat value.
    let mut replayed: BTreeSet<&str> = input
        .assignments
        .iter()
        .filter(|a| !a.conditions.is_empty())
        .map(|a| a.name.as_str())
        .collect();
    replayed.insert("defineconstants");
    // `$(NoWarn);IDE0063` appends to a property the flat evaluation cannot expand.
    replayed.insert("nowarn");
    // The flat evaluation merges both under each name.
    replayed.insert("targetframeworks");
    for name in &replayed {
        props.remove(*name);
    }
    for name in [
        "targetframework",
        "targetframeworkidentifier",
        "targetframeworkversion",
    ] {
        props.remove(name);
    }
    props.insert("configuration".into(), "Debug".into());
    props.insert("platform".into(), "AnyCPU".into());
    props
        .entry("msbuildprojectdirectory".into())
        .or_insert_with(|| {
            std::path::absolute(input.project_dir)
                .unwrap_or_else(|_| input.project_dir.to_path_buf())
                .display()
                .to_string()
        });
    // MSBuild's reserved `$(OS)`: the machine `dotnet format` runs on.
    props.insert(
        "os".into(),
        if cfg!(windows) { "Windows_NT" } else { "Unix" }.into(),
    );
    if input.global_tfm
        && let Some(tfm) = input.tfm
    {
        props.insert("targetframework".into(), tfm.to_string());
    }

    let mut acc: Vec<String> = if input.sdk_style {
        vec!["DEBUG".into(), "TRACE".into()]
    } else {
        Vec::new()
    };
    let define_framework_props = |props: &mut BTreeMap<String, String>| {
        if let Some(parsed) = input.tfm.and_then(parse_tfm) {
            props.insert("targetframeworkidentifier".into(), parsed.identifier.into());
            props.insert(
                "targetframeworkversion".into(),
                format!("v{}", join_version(&pad2(&parsed.version), ".")),
            );
        }
    };
    for (i, assignment) in input.assignments.iter().enumerate() {
        if i == input.targets_at {
            define_framework_props(&mut props);
        }
        let name = assignment.name.as_str();
        let is_define = name == "defineconstants";
        if name == "targetframework" {
            if input.global_tfm {
                continue;
            }
        } else if !is_define && !replayed.contains(name) {
            continue;
        }
        if is_define {
            props.insert("defineconstants".into(), acc.join(";"));
        }
        match evaluate_conditions(&assignment.conditions, &props, &assignment.dir) {
            Some(true) => {}
            // An assignment under a condition this evaluator does not understand: the flat
            // evaluation applied it, keep doing so except for symbols.
            None if !is_define => {}
            _ => continue,
        }
        let expanded = expand(&assignment.raw, &props);
        if is_define {
            let mut next = Vec::new();
            for item in expanded.split([';', ',']).map(str::trim) {
                if !item.is_empty() && !item.contains("$(") && !next.iter().any(|s| s == item) {
                    next.push(item.to_string());
                }
            }
            acc = next;
        } else {
            props.insert(name.to_string(), expanded.trim().to_string());
        }
    }
    if input.targets_at >= input.assignments.len() {
        define_framework_props(&mut props);
    }
    if !input.global_tfm && !props.contains_key("targetframework") {
        // The project's framework came from somewhere the replay does not see.
        if let Some(tfm) = input.tfm {
            props.insert("targetframework".into(), tfm.to_string());
        }
    }
    props.insert("defineconstants".into(), acc.join(";"));

    let implicit_disabled = props
        .get("disableimplicitframeworkdefines")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
    if input.sdk_style
        && !implicit_disabled
        && let Some(tfm) = input.tfm
    {
        for symbol in implicit_framework_symbols(tfm) {
            if !acc.contains(&symbol) {
                acc.push(symbol);
            }
        }
    }
    BuildEvaluation { props, symbols: acc }
}

/// Expands `$(Name)` references (unknown properties expand to the empty string, like
/// MSBuild), string property functions (`$(Name.StartsWith('x'))`) and the static
/// functions [`static_property_function`] knows. What cannot be evaluated is kept verbatim.
fn expand(raw: &str, props: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(idx) = rest.find("$(") {
        out.push_str(&rest[..idx]);
        let after = &rest[idx + 2..];
        match find_close_paren(after).and_then(|end| {
            property_expression(&after[..end], props).map(|value| (end, value))
        }) {
            Some((end, value)) => {
                out.push_str(&value);
                rest = &after[end + 1..];
            }
            None => {
                out.push_str("$(");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Like [`expand`], but `None` when a `$(...)` cannot be evaluated.
pub(crate) fn try_expand(raw: &str, props: &BTreeMap<String, String>) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(idx) = rest.find("$(") {
        out.push_str(&rest[..idx]);
        let after = &rest[idx + 2..];
        let end = find_close_paren(after)?;
        out.push_str(&property_expression(&after[..end], props)?);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

/// Index of the `)` closing a `$(` whose content starts `text` (quotes and nested
/// parentheses skipped).
fn find_close_paren(text: &str) -> Option<usize> {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    for (i, c) in text.char_indices() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' => quote = Some(c),
            '(' => depth += 1,
            ')' if depth == 0 => return Some(i),
            ')' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// Splits property function arguments at top-level commas.
fn split_args(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut start = 0;
    for (i, c) in text.char_indices() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' => quote = Some(c),
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                out.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if !text[start..].trim().is_empty() || !out.is_empty() {
        out.push(&text[start..]);
    }
    out
}

/// The value of a property function argument: quotes removed, properties expanded.
fn argument_value(raw: &str, props: &BTreeMap<String, String>) -> Option<String> {
    let t = raw.trim();
    let unquoted = ['\'', '"', '`']
        .iter()
        .find_map(|&q| t.strip_prefix(q).and_then(|s| s.strip_suffix(q)))
        .unwrap_or(t);
    try_expand(unquoted, props)
}

/// Evaluates the inside of `$( ... )`: a property name, optionally followed by string
/// members (`Name.Trim().StartsWith('net4')`), or a static function (`[MSBuild]::...`).
fn property_expression(inner: &str, props: &BTreeMap<String, String>) -> Option<String> {
    let inner = inner.trim();
    if inner.starts_with('[') {
        return static_property_function(inner, props);
    }
    let name_len = inner
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .unwrap_or(inner.len());
    if name_len == 0 {
        return None;
    }
    let mut value = props
        .get(&inner[..name_len].to_ascii_lowercase())
        .cloned()
        .unwrap_or_default();
    let mut rest = inner[name_len..].trim_start();
    while !rest.is_empty() {
        rest = rest.strip_prefix('.')?.trim_start();
        let member_len = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        let member = &rest[..member_len];
        rest = rest[member_len..].trim_start();
        let args: Vec<String> = if let Some(after) = rest.strip_prefix('(') {
            let end = find_close_paren(after)?;
            let args = split_args(&after[..end])
                .into_iter()
                .map(|a| argument_value(a, props))
                .collect::<Option<Vec<_>>>()?;
            rest = after[end + 1..].trim_start();
            args
        } else {
            Vec::new()
        };
        value = string_member(&value, member, &args)?;
    }
    Some(value)
}

fn msbuild_bool(b: bool) -> String {
    if b { "True" } else { "False" }.to_string()
}

/// The `System.String` members MSBuild allows on a property value.
fn string_member(value: &str, member: &str, args: &[String]) -> Option<String> {
    let arg = |i: usize| args.get(i).map(String::as_str);
    let index = |i: usize| arg(i).and_then(|a| a.trim().parse::<usize>().ok());
    let chars: Vec<char> = value.chars().collect();
    let char_index = |byte: Option<usize>| -> String {
        byte.map_or_else(|| "-1".to_string(), |b| value[..b].chars().count().to_string())
    };
    Some(match member.to_ascii_lowercase().as_str() {
        "startswith" => msbuild_bool(value.starts_with(arg(0)?)),
        "endswith" => msbuild_bool(value.ends_with(arg(0)?)),
        "contains" => msbuild_bool(value.contains(arg(0)?)),
        "equals" => msbuild_bool(value == arg(0)?),
        "tolower" | "tolowerinvariant" => value.to_lowercase(),
        "toupper" | "toupperinvariant" => value.to_uppercase(),
        "trim" if args.is_empty() => value.trim().to_string(),
        "trimstart" if args.is_empty() => value.trim_start().to_string(),
        "trimend" if args.is_empty() => value.trim_end().to_string(),
        "replace" => value.replace(arg(0)?, arg(1)?),
        "length" if args.is_empty() => chars.len().to_string(),
        "substring" => {
            let start = index(0)?;
            let len = match arg(1) {
                Some(_) => index(1)?,
                None => chars.len().checked_sub(start)?,
            };
            chars.get(start..start.checked_add(len)?)?.iter().collect()
        }
        "indexof" => char_index(value.find(arg(0)?)),
        "lastindexof" => char_index(value.rfind(arg(0)?)),
        _ => return None,
    })
}

/// Parses an MSBuild version (`v` prefix allowed, up to four parts).
fn parse_version(raw: &str) -> Option<Vec<u32>> {
    let t = raw.trim();
    let t = t.strip_prefix(['v', 'V']).unwrap_or(t);
    let parts: Vec<u32> = t.split('.').map(|p| p.trim().parse().ok()).collect::<Option<_>>()?;
    (!parts.is_empty() && parts.len() <= 4).then_some(parts)
}

fn compare_versions(a: &[u32], b: &[u32]) -> std::cmp::Ordering {
    let len = a.len().max(b.len());
    (0..len)
        .map(|i| a.get(i).copied().unwrap_or(0).cmp(&b.get(i).copied().unwrap_or(0)))
        .find(|o| o.is_ne())
        .unwrap_or(std::cmp::Ordering::Equal)
}

/// Static property functions commonly used in project conditions:
/// `$([MSBuild]::IsTargetFrameworkCompatible(...))`, the target framework helpers, the
/// version comparisons, and `[System.String]::IsNullOrEmpty`.
fn static_property_function(inner: &str, props: &BTreeMap<String, String>) -> Option<String> {
    let (class, call) = inner.split_once("::")?;
    let open = call.find('(')?;
    let name = call[..open].trim().to_ascii_lowercase();
    let after = &call[open + 1..];
    let end = find_close_paren(after)?;
    if !after[end + 1..].trim().is_empty() {
        return None;
    }
    let values = split_args(&after[..end])
        .into_iter()
        .map(|a| argument_value(a, props))
        .collect::<Option<Vec<_>>>()?;
    let class = class.trim().to_ascii_lowercase();
    if class == "[system.string]" {
        return match name.as_str() {
            "isnullorempty" => Some(msbuild_bool(values.first()?.is_empty())),
            "isnullorwhitespace" => Some(msbuild_bool(values.first()?.trim().is_empty())),
            "copy" => Some(values.first()?.clone()),
            _ => None,
        };
    }
    if class != "[msbuild]" {
        return None;
    }
    let version_cmp = |pred: fn(std::cmp::Ordering) -> bool| -> Option<String> {
        let a = parse_version(values.first()?)?;
        let b = parse_version(values.get(1)?)?;
        Some(msbuild_bool(pred(compare_versions(&a, &b))))
    };
    match name.as_str() {
        "istargetframeworkcompatible" => {
            let a = parse_tfm(values.first()?)?;
            let b = parse_tfm(values.get(1)?)?;
            Some(msbuild_bool(is_compatible(&a, &b)))
        }
        "gettargetframeworkidentifier" => Some(parse_tfm(values.first()?)?.identifier.to_string()),
        "gettargetframeworkversion" => {
            let tfm = parse_tfm(values.first()?)?;
            Some(join_version(&pad2(&tfm.version), "."))
        }
        "gettargetplatformidentifier" => {
            Some(parse_tfm(values.first()?)?.platform.unwrap_or_default())
        }
        "versionequals" => version_cmp(|o| o.is_eq()),
        "versionnotequals" => version_cmp(|o| o.is_ne()),
        "versiongreaterthan" => version_cmp(|o| o.is_gt()),
        "versiongreaterthanorequals" => version_cmp(|o| o.is_ge()),
        "versionlessthan" => version_cmp(|o| o.is_lt()),
        "versionlessthanorequals" => version_cmp(|o| o.is_le()),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq)]
enum CondToken {
    Str(String),
    Word(String),
    Op(&'static str),
    Open,
    Close,
    Comma,
}

/// Index just past the `)` closing the `$(` at `chars[i]` (quotes inside skipped).
fn skip_property_expression(chars: &[char], mut i: usize) -> usize {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' if depth > 0 => quote = Some(c),
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            _ => {}
        }
    }
    i
}

fn tokenize_condition(cond: &str) -> Option<Vec<CondToken>> {
    let chars: Vec<char> = cond.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            _ if c.is_whitespace() => i += 1,
            '\'' | '"' => {
                // A quoted string; a property expression inside it may hold quotes of its
                // own (`'$(TargetFramework.StartsWith('net4'))'`), like MSBuild's scanner.
                let quote = c;
                let start = i + 1;
                i = start;
                while i < chars.len() && chars[i] != quote {
                    if chars[i] == '$' && chars.get(i + 1) == Some(&'(') {
                        i = skip_property_expression(&chars, i);
                    } else {
                        i += 1;
                    }
                }
                if i >= chars.len() {
                    return None;
                }
                out.push(CondToken::Str(chars[start..i].iter().collect()));
                i += 1;
            }
            '(' => {
                out.push(CondToken::Open);
                i += 1;
            }
            ')' => {
                out.push(CondToken::Close);
                i += 1;
            }
            ',' => {
                out.push(CondToken::Comma);
                i += 1;
            }
            '=' if chars.get(i + 1) == Some(&'=') => {
                out.push(CondToken::Op("=="));
                i += 2;
            }
            '!' if chars.get(i + 1) == Some(&'=') => {
                out.push(CondToken::Op("!="));
                i += 2;
            }
            '<' | '>' => {
                let or_equal = chars.get(i + 1) == Some(&'=');
                out.push(CondToken::Op(match (c, or_equal) {
                    ('<', false) => "<",
                    ('<', true) => "<=",
                    (_, false) => ">",
                    (_, true) => ">=",
                }));
                i += if or_equal { 2 } else { 1 };
            }
            '!' => {
                out.push(CondToken::Op("!"));
                i += 1;
            }
            '$' if chars.get(i + 1) == Some(&'(') => {
                // `$(Prop)`, `$(Prop.Method('x'))` or `$([MSBuild]::Func(...))`: one word.
                let start = i;
                i = skip_property_expression(&chars, i);
                out.push(CondToken::Word(chars[start..i].iter().collect()));
            }
            _ => {
                let start = i;
                while i < chars.len()
                    && !chars[i].is_whitespace()
                    && !matches!(chars[i], '(' | ')' | ',' | '\'' | '"' | '=' | '!' | '<' | '>')
                {
                    i += 1;
                }
                if i == start {
                    return None;
                }
                out.push(CondToken::Word(chars[start..i].iter().collect()));
            }
        }
    }
    Some(out)
}

/// Evaluates an MSBuild condition. Returns `None` for constructs it does not understand.
#[cfg(test)]
pub(crate) fn evaluate_condition(cond: &str, props: &BTreeMap<String, String>) -> Option<bool> {
    evaluate_condition_in(cond, props, None)
}

/// Evaluates an MSBuild condition written in a file of directory `dir` (relative
/// `Exists(...)` paths are resolved against it; without it they are not understood).
pub(crate) fn evaluate_condition_in(
    cond: &str,
    props: &BTreeMap<String, String>,
    dir: Option<&Path>,
) -> Option<bool> {
    let tokens = tokenize_condition(cond)?;
    let mut parser = CondParser {
        tokens: &tokens,
        pos: 0,
        props,
        dir,
    };
    let value = parser.or()?;
    (parser.pos == tokens.len()).then_some(value)
}

struct CondParser<'a> {
    tokens: &'a [CondToken],
    pos: usize,
    props: &'a BTreeMap<String, String>,
    dir: Option<&'a Path>,
}

impl CondParser<'_> {
    fn peek_word(&self, word: &str) -> bool {
        matches!(self.tokens.get(self.pos), Some(CondToken::Word(w)) if w.eq_ignore_ascii_case(word))
    }

    fn or(&mut self) -> Option<bool> {
        let mut value = self.and()?;
        while self.peek_word("or") {
            self.pos += 1;
            let rhs = self.and()?;
            value = value || rhs;
        }
        Some(value)
    }

    fn and(&mut self) -> Option<bool> {
        let mut value = self.comparison()?;
        while self.peek_word("and") {
            self.pos += 1;
            let rhs = self.comparison()?;
            value = value && rhs;
        }
        Some(value)
    }

    fn comparison(&mut self) -> Option<bool> {
        if matches!(self.tokens.get(self.pos), Some(CondToken::Op("!"))) {
            self.pos += 1;
            return self.comparison().map(|v| !v);
        }
        if matches!(self.tokens.get(self.pos), Some(CondToken::Open)) {
            self.pos += 1;
            let value = self.or()?;
            if !matches!(self.tokens.get(self.pos), Some(CondToken::Close)) {
                return None;
            }
            self.pos += 1;
            return Some(value);
        }
        if self.peek_word("exists")
            && matches!(self.tokens.get(self.pos + 1), Some(CondToken::Open))
        {
            self.pos += 2;
            let arg = self.operand()?;
            if !matches!(self.tokens.get(self.pos), Some(CondToken::Close)) {
                return None;
            }
            self.pos += 1;
            return self.exists(&arg);
        }
        let lhs = self.operand()?;
        match self.tokens.get(self.pos) {
            Some(CondToken::Op(op @ ("==" | "!="))) => {
                let is_eq = *op == "==";
                self.pos += 1;
                let rhs = self.operand()?;
                let equal = lhs.trim().eq_ignore_ascii_case(rhs.trim());
                Some(if is_eq { equal } else { !equal })
            }
            Some(CondToken::Op(op @ ("<" | "<=" | ">" | ">="))) => {
                let op = *op;
                self.pos += 1;
                let rhs = self.operand()?;
                let ordering = match (lhs.trim().parse::<f64>(), rhs.trim().parse::<f64>()) {
                    (Ok(a), Ok(b)) => a.partial_cmp(&b)?,
                    _ => compare_versions(&parse_version(&lhs)?, &parse_version(&rhs)?),
                };
                Some(match op {
                    "<" => ordering.is_lt(),
                    "<=" => ordering.is_le(),
                    ">" => ordering.is_gt(),
                    _ => ordering.is_ge(),
                })
            }
            _ => match lhs.trim().to_ascii_lowercase().as_str() {
                "true" | "on" | "yes" => Some(true),
                "false" | "off" | "no" => Some(false),
                _ => None,
            },
        }
    }

    /// `Exists('path')`: a file or directory, relative paths from the condition's file.
    fn exists(&self, raw: &str) -> Option<bool> {
        let path = raw.trim().replace('\\', "/");
        if path.is_empty() {
            return Some(false);
        }
        if path.contains(['*', '?']) {
            return None;
        }
        let path = Path::new(&path);
        if path.is_absolute() {
            return Some(path.exists());
        }
        Some(self.dir?.join(path).exists())
    }

    fn operand(&mut self) -> Option<String> {
        let token = self.tokens.get(self.pos)?.clone();
        self.pos += 1;
        match token {
            CondToken::Str(s) => try_expand(&s, self.props),
            CondToken::Word(w) => {
                if w.contains("$(") {
                    try_expand(&w, self.props)
                } else if w.eq_ignore_ascii_case("exists")
                    || w.eq_ignore_ascii_case("hastrailingslash")
                {
                    // Functions depending on the file system layout: unknown.
                    None
                } else {
                    Some(w)
                }
            }
            _ => None,
        }
    }
}

/// `true` when a project targeting `a` can consume something built for `b`.
fn is_compatible(a: &Tfm, b: &Tfm) -> bool {
    if a.identifier == b.identifier {
        return version_le(&b.version, &a.version);
    }
    if b.identifier == ".NETStandard" {
        let supported: &[u32] = match a.identifier {
            ".NETCoreApp" if version_le(&[3, 0], &a.version) => &[2, 1],
            ".NETCoreApp" if version_le(&[2, 0], &a.version) => &[2, 0],
            ".NETCoreApp" => &[1, 6],
            ".NETFramework" if version_le(&[4, 6, 1], &a.version) => &[2, 0],
            ".NETFramework" if version_le(&[4, 5], &a.version) => &[1, 1],
            _ => return false,
        };
        return version_le(&b.version, supported);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn implicit_symbols_match_the_sdk() {
        let s = implicit_framework_symbols("net8.0");
        for expected in [
            "NET",
            "NET8_0",
            "NETCOREAPP",
            "NET5_0_OR_GREATER",
            "NET8_0_OR_GREATER",
            "NETCOREAPP3_1_OR_GREATER",
        ] {
            assert!(s.iter().any(|x| x == expected), "{expected} missing in {s:?}");
        }
        assert!(!s.iter().any(|x| x == "NET9_0_OR_GREATER"));

        let s = implicit_framework_symbols("netstandard2.0");
        assert!(s.contains(&"NETSTANDARD2_0".to_string()));
        assert!(s.contains(&"NETSTANDARD1_6_OR_GREATER".to_string()));
        assert!(!s.contains(&"NETSTANDARD2_1_OR_GREATER".to_string()));

        let s = implicit_framework_symbols("net462");
        assert!(s.contains(&"NETFRAMEWORK".to_string()));
        assert!(s.contains(&"NET462".to_string()));
        assert!(s.contains(&"NET461_OR_GREATER".to_string()));
        assert!(!s.contains(&"NET47_OR_GREATER".to_string()));

        let s = implicit_framework_symbols("net8.0-windows10.0.19041");
        assert!(s.contains(&"WINDOWS".to_string()));
        assert!(s.contains(&"NETCOREAPP3_1_OR_GREATER".to_string()));

        let s = implicit_framework_symbols("netcoreapp3.1");
        assert!(s.contains(&"NETCOREAPP3_1".to_string()));
        assert!(!s.contains(&"NET".to_string()));
    }

    #[test]
    fn conditions_cover_common_project_patterns() {
        let mut props = BTreeMap::new();
        props.insert("targetframework".to_string(), "netstandard2.0".to_string());
        props.insert("configuration".to_string(), "Debug".to_string());
        props.insert("platform".to_string(), "AnyCPU".to_string());
        let eval = |c: &str| evaluate_condition(c, &props);
        assert_eq!(eval("'$(TargetFramework)' == 'netstandard2.0'"), Some(true));
        assert_eq!(eval(" '$(Configuration)|$(Platform)' == 'Debug|AnyCPU' "), Some(true));
        assert_eq!(eval("'$(TargetFramework)' != 'net8.0' and '$(X)' == ''"), Some(true));
        assert_eq!(
            eval("'$(TargetFramework)' == 'net8.0' or ('$(Configuration)' == 'Release')"),
            Some(false)
        );
        assert_eq!(
            eval("$([MSBuild]::IsTargetFrameworkCompatible('$(TargetFramework)', 'net6.0'))"),
            Some(false)
        );
        assert_eq!(
            eval("'$([MSBuild]::GetTargetFrameworkIdentifier($(TargetFramework)))' == '.NETStandard'"),
            Some(true)
        );
        assert_eq!(eval("Exists('foo.props')"), None);
    }

    fn define(raw: &str, conditions: &[&str]) -> PropertyAssignment {
        assign("DefineConstants", raw, conditions)
    }

    fn assign(name: &str, raw: &str, conditions: &[&str]) -> PropertyAssignment {
        PropertyAssignment {
            name: name.to_ascii_lowercase(),
            raw: raw.into(),
            conditions: conditions.iter().map(|c| c.to_string()).collect(),
            dir: PathBuf::from("."),
        }
    }

    /// Symbols of an inner build (`TargetFramework` global) with no flat properties.
    fn inner_build_symbols(tfm: &str, assignments: &[PropertyAssignment]) -> Vec<String> {
        evaluate_build(&BuildInput {
            sdk_style: true,
            tfm: Some(tfm),
            global_tfm: true,
            assignments,
            project_dir: Path::new("."),
            targets_at: assignments.len(),
            flat_props: &BTreeMap::new(),
        })
        .symbols
    }

    #[test]
    fn language_version_follows_langversion_then_the_sdk_defaults_per_framework() {
        // `Microsoft.CSharp.Core.targets` of SDK 11.0.101 (`_MaxSupportedLangVersion`).
        assert_eq!(project_language_version(None, Some("net12.0")), 150);
        assert_eq!(project_language_version(None, Some("net11.0")), 150);
        assert_eq!(project_language_version(None, Some("net10.0")), 140);
        assert_eq!(project_language_version(None, Some("net8.0-windows")), 120);
        assert_eq!(project_language_version(None, Some("net6.0")), 100);
        assert_eq!(project_language_version(None, Some("net5.0")), 90);
        assert_eq!(project_language_version(None, Some("netcoreapp3.1")), 80);
        assert_eq!(project_language_version(None, Some("netstandard2.1")), 80);
        assert_eq!(project_language_version(None, Some("netstandard2.0")), 73);
        assert_eq!(project_language_version(None, Some("net472")), 73);
        assert_eq!(project_language_version(None, None), 73);
        assert_eq!(project_language_version(Some("latest"), Some("net472")), LATEST_LANGUAGE_VERSION);
        assert_eq!(project_language_version(Some("preview"), None), PREVIEW_LANGUAGE_VERSION);
        assert_eq!(project_language_version(Some("9"), Some("net10.0")), 90);
        assert_eq!(project_language_version(Some("7.3"), Some("net10.0")), 73);
    }

    #[test]
    fn project_symbols_follow_the_build_tfm_and_conditions() {
        let assignments = vec![
            define("$(DefineConstants);MYSYM", &[]),
            define("$(DefineConstants);HAVE_SPAN", &["'$(TargetFramework)' == 'net8.0'"]),
            define("$(DefineConstants);HAVE_LEGACY", &["'$(TargetFramework)' == 'netstandard2.0'"]),
            define("$(DefineConstants);RELEASE_ONLY", &["'$(Configuration)' == 'Release'"]),
        ];
        let s = inner_build_symbols("netstandard2.0", &assignments);
        for expected in ["DEBUG", "TRACE", "MYSYM", "HAVE_LEGACY", "NETSTANDARD2_0"] {
            assert!(s.iter().any(|x| x == expected), "{expected} missing in {s:?}");
        }
        assert!(!s.iter().any(|x| x == "HAVE_SPAN" || x == "RELEASE_ONLY"));

        // An assignment without `$(DefineConstants)` replaces DEBUG;TRACE, implicit
        // framework symbols are still added.
        let s = inner_build_symbols("net8.0", &[define("ONLY", &[])]);
        assert_eq!(s[0], "ONLY");
        assert!(!s.iter().any(|x| x == "DEBUG"));
        assert!(s.iter().any(|x| x == "NET8_0"));
    }

    #[test]
    fn string_property_functions_and_choose_branches() {
        // AutoFixture's Directory.Build.props: a `<Choose>` on
        // `$(TargetFramework.StartsWith('net4'))`; the `<Otherwise>` branch is the negation.
        let when = "$(TargetFramework.StartsWith('net4')) == 'false'";
        let assignments = vec![
            define("$(DefineConstants);MODERN", &[when]),
            define("$(DefineConstants);SERIALIZABLE_MEMBERINFO", &[&negate_condition(when)]),
        ];
        let s = inner_build_symbols("net462", &assignments);
        assert!(s.iter().any(|x| x == "SERIALIZABLE_MEMBERINFO"), "{s:?}");
        assert!(!s.iter().any(|x| x == "MODERN"), "{s:?}");
        let s = inner_build_symbols("net8.0", &assignments);
        assert!(s.iter().any(|x| x == "MODERN"), "{s:?}");
        assert!(!s.iter().any(|x| x == "SERIALIZABLE_MEMBERINFO"), "{s:?}");

        let mut props = BTreeMap::new();
        props.insert("targetframework".to_string(), "net10.0-windows".to_string());
        props.insert("v".to_string(), " A.b ".to_string());
        let eval = |c: &str| evaluate_condition(c, &props);
        assert_eq!(eval("$(TargetFramework.StartsWith('net1'))"), Some(true));
        assert_eq!(eval("'$(TargetFramework.EndsWith(\"windows\"))' == 'true'"), Some(true));
        assert_eq!(
            eval("$(TargetFramework.Contains('-')) And !$(TargetFramework.StartsWith('net4'))"),
            Some(true)
        );
        assert_eq!(eval("'$(V.Trim().ToLower())' == 'a.b'"), Some(true));
        assert_eq!(eval("$(TargetFramework.Substring(0, 5)) == 'net10'"), Some(true));
        assert_eq!(eval("$(TargetFramework.IndexOf('-')) == 7"), Some(true));
        assert_eq!(eval("$(TargetFramework.Length) > 10"), Some(true));
        assert_eq!(eval("$(TargetFramework.Replace('-windows', '')) == 'net10.0'"), Some(true));
        assert_eq!(eval("$([MSBuild]::VersionGreaterThanOrEquals('10.0', '8.0'))"), Some(true));
        assert_eq!(eval("$([MSBuild]::VersionLessThan('v4.6.2', '4.6'))"), Some(false));
        assert_eq!(eval("$([System.String]::IsNullOrEmpty('$(Missing)'))"), Some(true));
        assert_eq!(eval("$(TargetFramework.Frobnicate())"), None);
        assert_eq!(eval("!($(TargetFramework.StartsWith('net4')))"), Some(true));
    }

    #[test]
    fn single_target_framework_is_an_ordinary_property() {
        // A project with `<TargetFramework>` (one build, no global property):
        // `Directory.Build.props` sees `$(TargetFramework)` empty, the project body sees it
        // once set, `$(TargetFrameworkIdentifier)` exists only from the SDK targets on
        // (checked with dotnet format).
        const TFI_IS_CORE: &str = "'$(TargetFrameworkIdentifier)' == '.NETCoreApp'";
        let assignments = vec![
            define("$(DefineConstants);DBP_TF", &["'$(TargetFramework)' == 'net8.0'"]),
            assign("TargetFramework", "net8.0", &[]),
            define("$(DefineConstants);BODY_TFI", &[TFI_IS_CORE]),
            define("$(DefineConstants);BODY_TF", &["'$(TargetFramework)' == 'net8.0'"]),
            define("$(DefineConstants);DBT_TFI", &[TFI_IS_CORE]),
        ];
        let build = |global_tfm: bool| {
            evaluate_build(&BuildInput {
                sdk_style: true,
                tfm: Some("net8.0"),
                global_tfm,
                assignments: &assignments,
                project_dir: Path::new("."),
                targets_at: 4,
                flat_props: &BTreeMap::new(),
            })
            .symbols
        };
        let s = build(false);
        let single = [("DBP_TF", false), ("BODY_TFI", false), ("BODY_TF", true), ("DBT_TFI", true)];
        for (sym, expected) in single {
            assert_eq!(s.iter().any(|x| x == sym), expected, "{sym} in {s:?}");
        }
        // An inner build of `<TargetFrameworks>` has it from the start.
        let s = build(true);
        let inner = [("DBP_TF", true), ("BODY_TFI", false), ("BODY_TF", true), ("DBT_TFI", true)];
        for (sym, expected) in inner {
            assert_eq!(s.iter().any(|x| x == sym), expected, "{sym} in {s:?}");
        }
    }
}
