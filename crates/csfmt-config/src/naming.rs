//! Roslyn `.editorconfig` naming conventions (`dotnet_naming_rule.*`,
//! `dotnet_naming_symbols.*`, `dotnet_naming_style.*`) with matcher and
//! identifier suggestion helpers.

use std::collections::BTreeMap;

use crate::options::Severity;

/// Symbol kind targeted by `dotnet_naming_symbols.<group>.applicable_kinds`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SymbolKind {
    Class,
    Struct,
    Interface,
    Enum,
    Property,
    Method,
    Field,
    Event,
    Delegate,
    Parameter,
    TypeParameter,
    Local,
    LocalFunction,
    Namespace,
    All,
}

impl SymbolKind {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "class" => Some(Self::Class),
            "struct" => Some(Self::Struct),
            "interface" => Some(Self::Interface),
            "enum" => Some(Self::Enum),
            "property" => Some(Self::Property),
            "method" => Some(Self::Method),
            "field" => Some(Self::Field),
            "event" => Some(Self::Event),
            "delegate" => Some(Self::Delegate),
            "parameter" => Some(Self::Parameter),
            "type_parameter" => Some(Self::TypeParameter),
            "local" => Some(Self::Local),
            "local_function" => Some(Self::LocalFunction),
            "namespace" => Some(Self::Namespace),
            "*" => Some(Self::All),
            _ => None,
        }
    }

    pub fn matches(self, actual: Self) -> bool {
        self == Self::All || self == actual
    }
}

/// Accessibility targeted by `dotnet_naming_symbols.<group>.applicable_accessibilities`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SymbolAccessibility {
    Public,
    Internal,
    Private,
    Protected,
    ProtectedInternal,
    PrivateProtected,
    Local,
    All,
}

impl SymbolAccessibility {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "public" => Some(Self::Public),
            "internal" | "friend" => Some(Self::Internal),
            "private" => Some(Self::Private),
            "protected" => Some(Self::Protected),
            "protected_internal" | "protected_friend" => Some(Self::ProtectedInternal),
            "private_protected" => Some(Self::PrivateProtected),
            "local" => Some(Self::Local),
            "*" => Some(Self::All),
            _ => None,
        }
    }

    pub fn matches(self, actual: Self) -> bool {
        self == Self::All || self == actual
    }
}

/// Modifier targeted by `dotnet_naming_symbols.<group>.required_modifiers`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SymbolModifier {
    Abstract,
    Async,
    Const,
    ReadOnly,
    Static,
    All,
}

impl SymbolModifier {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "abstract" | "must_inherit" => Some(Self::Abstract),
            "async" => Some(Self::Async),
            "const" => Some(Self::Const),
            "readonly" => Some(Self::ReadOnly),
            "static" | "shared" => Some(Self::Static),
            "*" => Some(Self::All),
            _ => None,
        }
    }
}

/// Capitalization scheme for `dotnet_naming_style.<style>.capitalization`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Capitalization {
    PascalCase,
    CamelCase,
    FirstWordUpper,
    AllUpper,
    AllLower,
}

impl Capitalization {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "pascal_case" => Some(Self::PascalCase),
            "camel_case" => Some(Self::CamelCase),
            "first_word_upper" => Some(Self::FirstWordUpper),
            "all_upper" => Some(Self::AllUpper),
            "all_lower" => Some(Self::AllLower),
            _ => None,
        }
    }
}

/// Resolved symbol specification (`dotnet_naming_symbols.<group>.*`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamingSymbolSpec {
    pub name: String,
    pub applicable_kinds: Vec<SymbolKind>,
    pub applicable_accessibilities: Vec<SymbolAccessibility>,
    pub required_modifiers: Vec<SymbolModifier>,
}

impl NamingSymbolSpec {
    /// Returns `true` if a declaration with the given kind, accessibility, and
    /// modifiers satisfies this symbol specification.
    pub fn matches_symbol(
        &self,
        kind: SymbolKind,
        accessibility: SymbolAccessibility,
        modifiers: &[SymbolModifier],
    ) -> bool {
        let kind_ok = self.applicable_kinds.is_empty()
            || self.applicable_kinds.iter().any(|k| k.matches(kind));
        if !kind_ok {
            return false;
        }

        let acc_ok = self.applicable_accessibilities.is_empty()
            || self
                .applicable_accessibilities
                .iter()
                .any(|a| a.matches(accessibility));
        if !acc_ok {
            return false;
        }

        self.required_modifiers
            .iter()
            .all(|req| *req == SymbolModifier::All || modifiers.contains(req))
    }
}

/// Resolved naming style (`dotnet_naming_style.<style>.*`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamingStyle {
    pub name: String,
    pub capitalization: Capitalization,
    pub required_prefix: String,
    pub required_suffix: String,
    pub word_separator: String,
}

impl NamingStyle {
    /// Returns `true` if `ident` conforms to this naming style's prefix,
    /// suffix, word separator, and capitalization rules.
    pub fn matches(&self, ident: &str) -> bool {
        let ident = strip_verbatim_at(ident, &self.required_prefix);

        let Some(after_prefix) = ident.strip_prefix(&self.required_prefix) else {
            return false;
        };
        let Some(core) = after_prefix.strip_suffix(&self.required_suffix) else {
            return false;
        };
        if core.is_empty() {
            return false;
        }

        let words: Vec<&str> = if self.word_separator.is_empty() {
            vec![core]
        } else {
            if core.starts_with(&self.word_separator) || core.ends_with(&self.word_separator) {
                return false;
            }
            let parts: Vec<&str> = core.split(&self.word_separator).collect();
            if parts.iter().any(|w| w.is_empty()) {
                return false;
            }
            parts
        };

        match self.capitalization {
            Capitalization::PascalCase => words
                .iter()
                .all(|w| w.chars().next().is_some_and(char::is_uppercase)),
            Capitalization::CamelCase => {
                let first_ok = words[0].chars().next().is_some_and(char::is_lowercase);
                let rest_ok = words[1..]
                    .iter()
                    .all(|w| w.chars().next().is_some_and(char::is_uppercase));
                first_ok && rest_ok
            }
            Capitalization::FirstWordUpper => {
                let mut first_chars = words[0].chars();
                let first_ok = first_chars.next().is_some_and(char::is_uppercase)
                    && first_chars.all(|c| !c.is_uppercase());
                let rest_ok = words[1..].iter().all(|w| {
                    let mut chars = w.chars();
                    chars.next().is_some_and(char::is_lowercase)
                        && chars.all(|c| !c.is_uppercase())
                });
                first_ok && rest_ok
            }
            Capitalization::AllUpper => words.iter().all(|w| {
                w.chars()
                    .next()
                    .is_some_and(|c| c.is_uppercase() || c.is_ascii_digit())
                    && w.chars().all(|c| !c.is_lowercase())
            }),
            Capitalization::AllLower => words.iter().all(|w| {
                w.chars()
                    .next()
                    .is_some_and(|c| c.is_lowercase() || c.is_ascii_digit())
                    && w.chars().all(|c| !c.is_uppercase())
            }),
        }
    }

    /// Why `ident` breaks this style, in Roslyn's words (`NamingStyle.IsNameCompliant`, the
    /// text of IDE1006's "Naming rule violation: {0}"). `None` when Roslyn finds no fault.
    pub fn failure_reason(&self, ident: &str) -> Option<String> {
        let name = strip_verbatim_at(ident, &self.required_prefix);
        let (prefix, suffix) = (self.required_prefix.as_str(), self.required_suffix.as_str());
        if !name.starts_with(prefix) {
            return Some(format!("Missing prefix: '{prefix}'"));
        }
        if !name.ends_with(suffix) {
            return Some(format!("Missing suffix: '{suffix}'"));
        }
        let utf16_len = |s: &str| s.encode_utf16().count();
        if utf16_len(name) <= utf16_len(prefix) + utf16_len(suffix) {
            return None;
        }
        let (common, rest) = strip_common_prefixes(&name[prefix.len()..]);
        if !common.is_empty() {
            return Some(if prefix.is_empty() {
                format!("Prefix '{common}' is not expected")
            } else {
                format!("Prefix '{common}' does not match expected prefix '{prefix}'")
            });
        }
        let base = rest.strip_suffix(suffix).unwrap_or(rest);
        let words: Vec<&str> = if self.word_separator.is_empty() {
            vec![base]
        } else {
            base.split(self.word_separator.as_str()).filter(|w| !w.is_empty()).collect()
        };
        let has_casing = |c: char| c.to_lowercase().ne(c.to_uppercase());
        let first_lower = |w: &str| w.chars().next().is_none_or(|c| !has_casing(c) || c.is_lowercase());
        let first_upper = |w: &str| w.chars().next().is_none_or(|c| !has_casing(c) || c.is_uppercase());
        let all_upper = |w: &str| w.chars().all(|c| !has_casing(c) || c.is_uppercase());
        let all_lower = |w: &str| w.chars().all(|c| !has_casing(c) || c.is_lowercase());
        let all_words = |check: &dyn Fn(&str) -> bool, message: &str| {
            let bad: Vec<&str> = words.iter().copied().filter(|w| !check(w)).collect();
            (!bad.is_empty()).then(|| format!("{message}: {}", bad.join(", ")))
        };
        let first_and_rest = |first: &dyn Fn(&str) -> bool, rest: &dyn Fn(&str) -> bool, first_message: &str, rest_message: &str| {
            let mut reason = words
                .first()
                .filter(|w| !first(w))
                .map(|w| format!("The first word, '{w}', must begin with {first_message}"));
            let bad: Vec<&str> = words.iter().skip(1).copied().filter(|w| !rest(w)).collect();
            if !bad.is_empty() {
                let rest_reason = format!("These non-leading words must begin with {rest_message}: {}", bad.join(", "));
                reason = Some(match reason {
                    Some(first) => format!("{first}\n{rest_reason}"),
                    None => rest_reason,
                });
            }
            reason
        };
        match self.capitalization {
            Capitalization::PascalCase => all_words(&first_upper, "These words must begin with upper case characters"),
            Capitalization::AllUpper => all_words(&all_upper, "These words cannot contain lower case characters"),
            Capitalization::AllLower => all_words(&all_lower, "These words cannot contain upper case characters"),
            Capitalization::CamelCase => first_and_rest(
                &first_lower,
                &first_upper,
                "a lower case character",
                "an upper case letter",
            ),
            Capitalization::FirstWordUpper => first_and_rest(
                &first_upper,
                &first_lower,
                "an upper case character",
                "a lowercase letter",
            ),
        }
    }

    /// Produces a compliant identifier suggestion for `ident` according to this
    /// naming style. Returns `ident` unchanged if it already matches.
    pub fn suggest(&self, ident: &str) -> String {
        let stripped_at = strip_verbatim_at(ident, &self.required_prefix);
        if self.matches(stripped_at) {
            return stripped_at.to_string();
        }

        let mut core = stripped_at;

        // Strip required_prefix only when it is actually acting as a prefix
        // (e.g. do NOT strip "I" from "InternalService", where 'n' is lowercase).
        if !self.required_prefix.is_empty()
            && let Some(after) = core.strip_prefix(&self.required_prefix)
            && should_strip_prefix(&self.required_prefix, after)
        {
            core = after;
        }

        // Strip leading underscores / separator noise from the core.
        if !self.word_separator.is_empty() {
            while let Some(rest) = core.strip_prefix(&self.word_separator) {
                core = rest;
            }
            while let Some(rest) = core.strip_suffix(&self.word_separator) {
                core = rest;
            }
        }
        core = core.trim_matches('_');

        // Strip required_suffix if already present at the end.
        if !self.required_suffix.is_empty()
            && core.len() > self.required_suffix.len()
            && let Some(before) = core.strip_suffix(&self.required_suffix)
        {
            core = before.trim_end_matches('_');
        }

        let mut words = split_identifier_words(core, &self.word_separator);

        // Avoid doubling an existing suffix expressed in different casing (e.g. get_data_async + Async).
        if !self.required_suffix.is_empty()
            && words.len() > 1
            && words
                .last()
                .is_some_and(|w| w.eq_ignore_ascii_case(&self.required_suffix))
        {
            words.pop();
        }

        if words.is_empty() {
            return format!("{}{}{}", self.required_prefix, core, self.required_suffix);
        }

        let formatted: Vec<String> = match self.capitalization {
            Capitalization::PascalCase => words.iter().map(|w| to_pascal_word(w)).collect(),
            Capitalization::CamelCase => words
                .iter()
                .enumerate()
                .map(|(i, w)| {
                    if i == 0 {
                        w.to_lowercase()
                    } else {
                        to_pascal_word(w)
                    }
                })
                .collect(),
            Capitalization::FirstWordUpper => words
                .iter()
                .enumerate()
                .map(|(i, w)| {
                    if i == 0 {
                        to_pascal_word(w)
                    } else {
                        w.to_lowercase()
                    }
                })
                .collect(),
            Capitalization::AllUpper => words.iter().map(|w| w.to_uppercase()).collect(),
            Capitalization::AllLower => words.iter().map(|w| w.to_lowercase()).collect(),
        };

        let joined = formatted.join(&self.word_separator);
        format!("{}{}{}", self.required_prefix, joined, self.required_suffix)
    }
}

/// Fully assembled naming rule joining rule metadata, symbol specification, and style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamingRule {
    pub name: String,
    pub severity: Severity,
    pub symbols: NamingSymbolSpec,
    pub style: NamingStyle,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct RawRuleSpec {
    severity: Option<Severity>,
    symbols: Option<String>,
    style: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct RawSymbolSpec {
    applicable_kinds: Option<Vec<SymbolKind>>,
    applicable_accessibilities: Option<Vec<SymbolAccessibility>>,
    required_modifiers: Option<Vec<SymbolModifier>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct RawStyleSpec {
    capitalization: Option<Capitalization>,
    required_prefix: String,
    required_suffix: String,
    word_separator: String,
}

/// Accumulates raw `dotnet_naming_*` properties across hierarchical `.editorconfig`
/// files and resolves them into ordered [`NamingRule`]s.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NamingConfig {
    rule_order: Vec<String>,
    rules: BTreeMap<String, RawRuleSpec>,
    symbols: BTreeMap<String, RawSymbolSpec>,
    styles: BTreeMap<String, RawStyleSpec>,
}

impl NamingConfig {
    /// Applies a raw `.editorconfig` naming property if the key belongs to
    /// `dotnet_naming_rule.*`, `dotnet_naming_symbols.*`, or `dotnet_naming_style.*`.
    ///
    /// Returns `true` if the key was recognized as a naming property.
    pub fn apply_property(&mut self, key: &str, value: &str) -> bool {
        let key_lower = key.trim().to_ascii_lowercase();
        let val = value.trim();

        if let Some(rest) = key_lower.strip_prefix("dotnet_naming_rule.") {
            let Some((rule_name, prop)) = rest.rsplit_once('.') else {
                return false;
            };
            if rule_name.is_empty() {
                return false;
            }
            if !self.rules.contains_key(rule_name) {
                self.rule_order.push(rule_name.to_string());
            }
            let entry = self.rules.entry(rule_name.to_string()).or_default();
            match prop {
                "severity" => {
                    if val.eq_ignore_ascii_case("unset") || val.eq_ignore_ascii_case("default") {
                        entry.severity = None;
                    } else if let Some(sev) = Severity::parse(val) {
                        entry.severity = Some(sev);
                    } else {
                        return false;
                    }
                    true
                }
                "symbols" => {
                    if val.is_empty() || val.eq_ignore_ascii_case("unset") {
                        entry.symbols = None;
                    } else {
                        entry.symbols = Some(val.to_ascii_lowercase());
                    }
                    true
                }
                "style" => {
                    if val.is_empty() || val.eq_ignore_ascii_case("unset") {
                        entry.style = None;
                    } else {
                        entry.style = Some(val.to_ascii_lowercase());
                    }
                    true
                }
                _ => false,
            }
        } else if let Some(rest) = key_lower.strip_prefix("dotnet_naming_symbols.") {
            let Some((group_name, prop)) = rest.rsplit_once('.') else {
                return false;
            };
            if group_name.is_empty() {
                return false;
            }
            let entry = self.symbols.entry(group_name.to_string()).or_default();
            match prop {
                "applicable_kinds" => {
                    if val.eq_ignore_ascii_case("unset") {
                        entry.applicable_kinds = None;
                    } else {
                        let parsed = parse_list(val, SymbolKind::parse);
                        entry.applicable_kinds = Some(parsed);
                    }
                    true
                }
                "applicable_accessibilities" => {
                    if val.eq_ignore_ascii_case("unset") {
                        entry.applicable_accessibilities = None;
                    } else {
                        let parsed = parse_list(val, SymbolAccessibility::parse);
                        entry.applicable_accessibilities = Some(parsed);
                    }
                    true
                }
                "required_modifiers" => {
                    if val.eq_ignore_ascii_case("unset") {
                        entry.required_modifiers = None;
                    } else if val.is_empty() {
                        entry.required_modifiers = Some(Vec::new());
                    } else {
                        let parsed = parse_list(val, SymbolModifier::parse);
                        entry.required_modifiers = Some(parsed);
                    }
                    true
                }
                _ => false,
            }
        } else if let Some(rest) = key_lower.strip_prefix("dotnet_naming_style.") {
            let Some((style_name, prop)) = rest.rsplit_once('.') else {
                return false;
            };
            if style_name.is_empty() {
                return false;
            }
            let entry = self.styles.entry(style_name.to_string()).or_default();
            match prop {
                "capitalization" => {
                    if val.eq_ignore_ascii_case("unset") {
                        entry.capitalization = None;
                    } else if let Some(cap) = Capitalization::parse(val) {
                        entry.capitalization = Some(cap);
                    } else {
                        return false;
                    }
                    true
                }
                "required_prefix" => {
                    entry.required_prefix = if val.eq_ignore_ascii_case("unset") {
                        String::new()
                    } else {
                        val.to_string()
                    };
                    true
                }
                "required_suffix" => {
                    entry.required_suffix = if val.eq_ignore_ascii_case("unset") {
                        String::new()
                    } else {
                        val.to_string()
                    };
                    true
                }
                "word_separator" => {
                    entry.word_separator = if val.eq_ignore_ascii_case("unset") {
                        String::new()
                    } else {
                        val.to_string()
                    };
                    true
                }
                _ => false,
            }
        } else {
            false
        }
    }

    /// Assembles all complete naming rules in definition order by joining each
    /// rule with its referenced symbol group and style.
    pub fn resolve_rules(&self) -> Vec<NamingRule> {
        let mut resolved = Vec::new();
        for rule_name in &self.rule_order {
            let Some(raw_rule) = self.rules.get(rule_name) else {
                continue;
            };
            let Some(severity) = raw_rule.severity else {
                continue;
            };
            let Some(symbols_key) = raw_rule.symbols.as_deref() else {
                continue;
            };
            let Some(style_key) = raw_rule.style.as_deref() else {
                continue;
            };
            let Some(raw_symbols) = self.symbols.get(symbols_key) else {
                continue;
            };
            let Some(raw_style) = self.styles.get(style_key) else {
                continue;
            };
            let Some(capitalization) = raw_style.capitalization else {
                continue;
            };

            resolved.push(NamingRule {
                name: rule_name.clone(),
                severity,
                symbols: NamingSymbolSpec {
                    name: symbols_key.to_string(),
                    applicable_kinds: raw_symbols
                        .applicable_kinds
                        .clone()
                        .unwrap_or_else(|| vec![SymbolKind::All]),
                    applicable_accessibilities: raw_symbols
                        .applicable_accessibilities
                        .clone()
                        .unwrap_or_else(|| vec![SymbolAccessibility::All]),
                    required_modifiers: raw_symbols.required_modifiers.clone().unwrap_or_default(),
                },
                style: NamingStyle {
                    name: style_key.to_string(),
                    capitalization,
                    required_prefix: raw_style.required_prefix.clone(),
                    required_suffix: raw_style.required_suffix.clone(),
                    word_separator: raw_style.word_separator.clone(),
                },
            });
        }
        resolved
    }
}

fn parse_list<T>(val: &str, parser: fn(&str) -> Option<T>) -> Vec<T> {
    val.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(parser)
        .collect()
}

/// Roslyn's `NamingStyle.StripCommonPrefixes`: leading `m_`, `s_`, `t_` and `_` (not before
/// a digit). Returns the prefix and the rest.
fn strip_common_prefixes(name: &str) -> (&str, &str) {
    let bytes = name.as_bytes();
    let mut index = 0;
    while index + 1 < bytes.len() {
        match bytes[index].to_ascii_lowercase() {
            b'm' | b's' | b't' if index + 2 < bytes.len() && bytes[index + 1] == b'_' => index += 1,
            b'_' if !bytes[index + 1].is_ascii_digit() => index += 1,
            _ => break,
        }
    }
    name.split_at(index)
}

fn strip_verbatim_at<'a>(ident: &'a str, required_prefix: &str) -> &'a str {
    if !required_prefix.starts_with('@') {
        ident.strip_prefix('@').unwrap_or(ident)
    } else {
        ident
    }
}

fn should_strip_prefix(prefix: &str, after: &str) -> bool {
    if after.is_empty() {
        return false;
    }
    let Some(last) = prefix.chars().last() else {
        return false;
    };
    if !last.is_alphabetic() {
        // Non-alphabetic prefix boundaries like `_`, `s_`, `m_` are unambiguous.
        return true;
    }
    if last.is_uppercase() {
        // For prefixes like `I` or `T`, treat as prefix only if the next character
        // is not lowercase (e.g. `IFoo` or `I_foo`, NOT `InternalService`).
        !after.chars().next().is_some_and(char::is_lowercase)
    } else {
        true
    }
}

fn split_identifier_words(core: &str, word_separator: &str) -> Vec<String> {
    let mut chunks: Vec<&str> = Vec::new();
    if !word_separator.is_empty() {
        for part in core.split(word_separator) {
            for sub in part.split(|c: char| !c.is_alphanumeric()) {
                if !sub.is_empty() {
                    chunks.push(sub);
                }
            }
        }
    } else {
        for sub in core.split(|c: char| !c.is_alphanumeric()) {
            if !sub.is_empty() {
                chunks.push(sub);
            }
        }
    }

    let mut words = Vec::new();
    for chunk in chunks {
        let chars: Vec<char> = chunk.chars().collect();
        let mut start = 0usize;
        for i in 1..chars.len() {
            let prev = chars[i - 1];
            let curr = chars[i];
            let next = chars.get(i + 1).copied();

            let is_boundary = (prev.is_lowercase() && curr.is_uppercase())
                || (prev.is_ascii_digit() && curr.is_alphabetic())
                || (prev.is_uppercase()
                    && curr.is_uppercase()
                    && next.is_some_and(char::is_lowercase));

            if is_boundary {
                words.push(chars[start..i].iter().collect());
                start = i;
            }
        }
        if start < chars.len() {
            words.push(chars[start..].iter().collect());
        }
    }
    words
}

fn to_pascal_word(word: &str) -> String {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(word.len());
    for c in first.to_uppercase() {
        out.push(c);
    }
    for c in chars {
        for lc in c.to_lowercase() {
            out.push(lc);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(capitalization: Capitalization, prefix: &str, suffix: &str, separator: &str) -> NamingStyle {
        NamingStyle {
            name: "s".to_string(),
            capitalization,
            required_prefix: prefix.to_string(),
            required_suffix: suffix.to_string(),
            word_separator: separator.to_string(),
        }
    }

    #[test]
    fn failure_reasons_are_roslyns() {
        // `dotnet format style --verify-no-changes` (SDK 10.0.401) on `public int m()` with a
        // pascal_case method rule: "Naming rule violation: These words must begin with upper
        // case characters: m".
        let pascal = style(Capitalization::PascalCase, "", "", "");
        assert_eq!(
            pascal.failure_reason("m").as_deref(),
            Some("These words must begin with upper case characters: m")
        );
        assert_eq!(pascal.failure_reason("M"), None);
        assert_eq!(pascal.failure_reason("_badStatic").as_deref(), Some("Prefix '_' is not expected"));
        assert_eq!(pascal.failure_reason("m_value").as_deref(), Some("Prefix 'm_' is not expected"));

        let interface = style(Capitalization::PascalCase, "I", "", "");
        assert_eq!(interface.failure_reason("Policy").as_deref(), Some("Missing prefix: 'I'"));
        let field = style(Capitalization::CamelCase, "_", "", "");
        assert_eq!(field.failure_reason("BadArray").as_deref(), Some("Missing prefix: '_'"));
        assert_eq!(
            field.failure_reason("_BadArray").as_deref(),
            Some("The first word, 'BadArray', must begin with a lower case character")
        );
        let asynchronous = style(Capitalization::PascalCase, "", "Async", "");
        assert_eq!(asynchronous.failure_reason("Fetch").as_deref(), Some("Missing suffix: 'Async'"));

        let constants = style(Capitalization::AllUpper, "", "", "_");
        assert_eq!(
            constants.failure_reason("max_Retries").as_deref(),
            Some("These words cannot contain lower case characters: max, Retries")
        );
        let camel = style(Capitalization::CamelCase, "", "", "_");
        assert_eq!(
            camel.failure_reason("Big_small").as_deref(),
            Some("The first word, 'Big', must begin with a lower case character\nThese non-leading words must begin with an upper case letter: small")
        );
        let first_upper = style(Capitalization::FirstWordUpper, "", "", "_");
        assert_eq!(
            first_upper.failure_reason("big_Small").as_deref(),
            Some("The first word, 'big', must begin with an upper case character\nThese non-leading words must begin with a lowercase letter: Small")
        );
    }
}
