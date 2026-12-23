//! Preprocessor symbols the C# compiler sees for a project, as `dotnet format` loads it.
//!
//! `dotnet format` opens a project through MSBuild with the default configuration
//! (`Debug|AnyCPU`) and, for multi-targeted projects, formats each document with the
//! parse options of the **first** target framework only. The symbols are therefore:
//!
//! 1. `DEBUG;TRACE` from the SDK defaults (SDK-style projects),
//! 2. every `<DefineConstants>` assignment whose MSBuild conditions hold for that target
//!    framework and configuration (in evaluation order, honoring `$(DefineConstants)`),
//! 3. the SDK's implicit target framework symbols (`NET8_0`, `NETSTANDARD2_0_OR_GREATER`,
//!    `NETFRAMEWORK`, ...), unless `DisableImplicitFrameworkDefines` is `true`.
//!
//! Folder workspaces (`--folder`) have no project, hence no symbols.

use std::collections::BTreeMap;

/// One `<DefineConstants>` assignment recorded while evaluating a project, with every
/// `Condition` attribute that guards it (its own and its enclosing groups').
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DefineConstantsAssignment {
    pub raw: String,
    pub conditions: Vec<String>,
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

/// The latest C# version the SDK 10.0.401 compiler supports (`latest`, `default`,
/// `latestMajor`): C# 14.
pub const LATEST_LANGUAGE_VERSION: LanguageVersion = 140;

/// `<LangVersion>preview</LangVersion>`: above every released version.
pub const PREVIEW_LANGUAGE_VERSION: LanguageVersion = u16::MAX;

/// The C# language version a project compiles with, like the SDK computes it: an explicit
/// `<LangVersion>`, else `_MaxSupportedLangVersion` of the target framework
/// (`Microsoft.CSharp.Core.targets`: 7.3 for .NET Framework, .NET Standard < 2.1,
/// .NET Core < 3.0 and any other framework; 8.0 for .NET Core 3.x and .NET Standard 2.1;
/// `9 + (major - 5)` for .NET 5+, capped at 14.0).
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
            let v = (9 + (major - 5)).min(14);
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

/// Computes the preprocessor symbols for a project evaluated for `tfm` in `Debug|AnyCPU`.
pub(crate) fn project_symbols(
    sdk_style: bool,
    tfm: Option<&str>,
    assignments: &[DefineConstantsAssignment],
    props: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut props = props.clone();
    props.insert("configuration".into(), "Debug".into());
    props.insert("platform".into(), "AnyCPU".into());
    if let Some(tfm) = tfm {
        props.insert("targetframework".into(), tfm.to_string());
        if let Some(parsed) = parse_tfm(tfm) {
            props.insert("targetframeworkidentifier".into(), parsed.identifier.into());
            props.insert(
                "targetframeworkversion".into(),
                format!("v{}", join_version(&pad2(&parsed.version), ".")),
            );
        }
    }

    let mut acc: Vec<String> = if sdk_style {
        vec!["DEBUG".into(), "TRACE".into()]
    } else {
        Vec::new()
    };
    for assignment in assignments {
        props.insert("defineconstants".into(), acc.join(";"));
        if !assignment
            .conditions
            .iter()
            .all(|c| evaluate_condition(c, &props) == Some(true))
        {
            continue;
        }
        let expanded = expand(&assignment.raw, &props);
        let mut next = Vec::new();
        for item in expanded.split([';', ',']).map(str::trim) {
            if !item.is_empty() && !item.contains("$(") && !next.iter().any(|s| s == item) {
                next.push(item.to_string());
            }
        }
        acc = next;
    }

    let implicit_disabled = props
        .get("disableimplicitframeworkdefines")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
    if sdk_style
        && !implicit_disabled
        && let Some(tfm) = tfm
    {
        for symbol in implicit_framework_symbols(tfm) {
            if !acc.contains(&symbol) {
                acc.push(symbol);
            }
        }
    }
    acc
}

/// Expands `$(Name)` references (unknown properties expand to the empty string, like MSBuild).
fn expand(raw: &str, props: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(idx) = rest.find("$(") {
        out.push_str(&rest[..idx]);
        let after = &rest[idx + 2..];
        let name_len = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        if name_len > 0 && after[name_len..].starts_with(')') {
            let key = after[..name_len].to_ascii_lowercase();
            if let Some(value) = props.get(&key) {
                out.push_str(value);
            }
            rest = &after[name_len + 1..];
        } else {
            // Property functions and malformed references are kept verbatim.
            out.push_str("$(");
            rest = after;
        }
    }
    out.push_str(rest);
    out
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

fn tokenize_condition(cond: &str) -> Option<Vec<CondToken>> {
    let chars: Vec<char> = cond.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            _ if c.is_whitespace() => i += 1,
            '\'' | '"' => {
                let quote = c;
                let start = i + 1;
                i = start;
                while i < chars.len() && chars[i] != quote {
                    i += 1;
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
            '!' => {
                out.push(CondToken::Op("!"));
                i += 1;
            }
            '$' if chars.get(i + 1) == Some(&'(') => {
                // `$(Prop)` or a property function `$([MSBuild]::Func(...))`: keep the
                // balanced text as one word.
                let start = i;
                let mut depth = 0i32;
                while i < chars.len() {
                    match chars[i] {
                        '(' => depth += 1,
                        ')' => {
                            depth -= 1;
                            if depth == 0 {
                                i += 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                out.push(CondToken::Word(chars[start..i].iter().collect()));
            }
            _ => {
                let start = i;
                while i < chars.len()
                    && !chars[i].is_whitespace()
                    && !matches!(chars[i], '(' | ')' | ',' | '\'' | '"' | '=' | '!')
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
pub(crate) fn evaluate_condition(cond: &str, props: &BTreeMap<String, String>) -> Option<bool> {
    let tokens = tokenize_condition(cond)?;
    let mut parser = CondParser {
        tokens: &tokens,
        pos: 0,
        props,
    };
    let value = parser.or()?;
    (parser.pos == tokens.len()).then_some(value)
}

struct CondParser<'a> {
    tokens: &'a [CondToken],
    pos: usize,
    props: &'a BTreeMap<String, String>,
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
        let lhs = self.operand()?;
        match self.tokens.get(self.pos) {
            Some(CondToken::Op(op @ ("==" | "!="))) => {
                let is_eq = *op == "==";
                self.pos += 1;
                let rhs = self.operand()?;
                let equal = lhs.trim().eq_ignore_ascii_case(rhs.trim());
                Some(if is_eq { equal } else { !equal })
            }
            _ => match lhs.trim().to_ascii_lowercase().as_str() {
                "true" => Some(true),
                "false" => Some(false),
                _ => None,
            },
        }
    }

    fn operand(&mut self) -> Option<String> {
        let token = self.tokens.get(self.pos)?.clone();
        self.pos += 1;
        match token {
            CondToken::Str(s) => self.expand_value(&s),
            CondToken::Word(w) => {
                if w.starts_with("$([") {
                    self.property_function(&w)
                } else if w.contains("$(") {
                    Some(expand(&w, self.props))
                } else if w.eq_ignore_ascii_case("exists") {
                    // `Exists('path')` depends on the file system layout: unknown.
                    None
                } else {
                    Some(w)
                }
            }
            _ => None,
        }
    }

    fn expand_value(&self, s: &str) -> Option<String> {
        if s.contains("$([") {
            // A property function inside a string literal, e.g. `'$([MSBuild]::...)'`.
            let start = s.find("$([")?;
            let mut depth = 0i32;
            let mut end = None;
            for (i, c) in s[start..].char_indices() {
                match c {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(start + i + 1);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let end = end?;
            let value = self.property_function(&s[start..end])?;
            return Some(format!(
                "{}{}{}",
                expand(&s[..start], self.props),
                value,
                expand(&s[end..], self.props)
            ));
        }
        Some(expand(s, self.props))
    }

    /// Supports the target framework helpers commonly used in project conditions.
    fn property_function(&self, text: &str) -> Option<String> {
        let inner = text.strip_prefix("$(")?.strip_suffix(')')?;
        let (func, args) = inner.split_once("::")?;
        if !func.eq_ignore_ascii_case("[MSBuild]") {
            return None;
        }
        let open = args.find('(')?;
        let name = args[..open].trim().to_ascii_lowercase();
        let arg_text = args[open + 1..].strip_suffix(')')?;
        let values: Vec<String> = arg_text
            .split(',')
            .map(|a| expand(a.trim().trim_matches(|c| c == '\'' || c == '"'), self.props))
            .collect();
        match name.as_str() {
            "istargetframeworkcompatible" => {
                let a = parse_tfm(values.first()?)?;
                let b = parse_tfm(values.get(1)?)?;
                Some(is_compatible(&a, &b).to_string())
            }
            "gettargetframeworkidentifier" => {
                Some(parse_tfm(values.first()?)?.identifier.to_string())
            }
            "gettargetframeworkversion" => {
                let tfm = parse_tfm(values.first()?)?;
                Some(join_version(&pad2(&tfm.version), "."))
            }
            "gettargetplatformidentifier" => Some(
                parse_tfm(values.first()?)?
                    .platform
                    .unwrap_or_default(),
            ),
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

    #[test]
    fn language_version_follows_langversion_then_the_sdk_defaults_per_framework() {
        // `Microsoft.CSharp.Core.targets` of SDK 10.0.401 (`_MaxSupportedLangVersion`).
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
    fn project_symbols_follow_first_tfm_and_conditions() {
        let assignments = vec![
            DefineConstantsAssignment {
                raw: "$(DefineConstants);MYSYM".into(),
                conditions: vec![],
            },
            DefineConstantsAssignment {
                raw: "$(DefineConstants);HAVE_SPAN".into(),
                conditions: vec!["'$(TargetFramework)' == 'net8.0'".into()],
            },
            DefineConstantsAssignment {
                raw: "$(DefineConstants);HAVE_LEGACY".into(),
                conditions: vec!["'$(TargetFramework)' == 'netstandard2.0'".into()],
            },
            DefineConstantsAssignment {
                raw: "$(DefineConstants);RELEASE_ONLY".into(),
                conditions: vec!["'$(Configuration)' == 'Release'".into()],
            },
        ];
        let s = project_symbols(true, Some("netstandard2.0"), &assignments, &BTreeMap::new());
        for expected in ["DEBUG", "TRACE", "MYSYM", "HAVE_LEGACY", "NETSTANDARD2_0"] {
            assert!(s.iter().any(|x| x == expected), "{expected} missing in {s:?}");
        }
        assert!(!s.iter().any(|x| x == "HAVE_SPAN" || x == "RELEASE_ONLY"));

        // An assignment without `$(DefineConstants)` replaces DEBUG;TRACE, implicit
        // framework symbols are still added.
        let replace = vec![DefineConstantsAssignment {
            raw: "ONLY".into(),
            conditions: vec![],
        }];
        let s = project_symbols(true, Some("net8.0"), &replace, &BTreeMap::new());
        assert_eq!(s[0], "ONLY");
        assert!(!s.iter().any(|x| x == "DEBUG"));
        assert!(s.iter().any(|x| x == "NET8_0"));
    }
}
