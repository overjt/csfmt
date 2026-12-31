//! Roslyn `.editorconfig` naming conventions (`dotnet_naming_rule.*`,
//! `dotnet_naming_symbols.*`, `dotnet_naming_style.*`) with matcher and
//! identifier suggestion helpers.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use crate::options::Severity;

/// Symbol kind targeted by `dotnet_naming_symbols.<group>.applicable_kinds`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SymbolKind {
    Namespace,
    Class,
    Struct,
    Interface,
    Enum,
    Property,
    Method,
    LocalFunction,
    Field,
    Event,
    Delegate,
    Parameter,
    TypeParameter,
    Local,
}

impl SymbolKind {
    /// What `*` (or no `applicable_kinds` at all) stands for.
    pub const ALL: [Self; 14] = [
        Self::Namespace,
        Self::Class,
        Self::Struct,
        Self::Interface,
        Self::Enum,
        Self::Property,
        Self::Method,
        Self::LocalFunction,
        Self::Field,
        Self::Event,
        Self::Delegate,
        Self::Parameter,
        Self::TypeParameter,
        Self::Local,
    ];

    fn parse(value: &str) -> Option<Self> {
        match value {
            "namespace" => Some(Self::Namespace),
            "class" => Some(Self::Class),
            "struct" => Some(Self::Struct),
            "interface" => Some(Self::Interface),
            "enum" => Some(Self::Enum),
            "property" => Some(Self::Property),
            "method" => Some(Self::Method),
            "local_function" => Some(Self::LocalFunction),
            "field" => Some(Self::Field),
            "event" => Some(Self::Event),
            "delegate" => Some(Self::Delegate),
            "parameter" => Some(Self::Parameter),
            "type_parameter" => Some(Self::TypeParameter),
            "local" => Some(Self::Local),
            _ => None,
        }
    }
}

/// Accessibility targeted by `dotnet_naming_symbols.<group>.applicable_accessibilities`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SymbolAccessibility {
    /// Roslyn's `NotApplicable`: locals, local functions and their parameters.
    Local,
    Public,
    Internal,
    Private,
    Protected,
    PrivateProtected,
    ProtectedInternal,
}

impl SymbolAccessibility {
    /// What `*` (or no `applicable_accessibilities` at all) stands for.
    pub const ALL: [Self; 7] = [
        Self::Local,
        Self::Public,
        Self::Internal,
        Self::Private,
        Self::Protected,
        Self::PrivateProtected,
        Self::ProtectedInternal,
    ];

    fn parse(value: &str) -> Option<Self> {
        match value {
            "public" => Some(Self::Public),
            "internal" | "friend" => Some(Self::Internal),
            "private" => Some(Self::Private),
            "protected" => Some(Self::Protected),
            "protected_internal" | "protected_friend" => Some(Self::ProtectedInternal),
            "private_protected" => Some(Self::PrivateProtected),
            "local" => Some(Self::Local),
            _ => None,
        }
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
}

impl SymbolModifier {
    /// What `*` stands for: a symbol must have every one of them.
    pub const ALL: [Self; 5] = [Self::Abstract, Self::Async, Self::Const, Self::ReadOnly, Self::Static];

    fn parse(value: &str) -> Option<Self> {
        match value {
            "abstract" | "must_inherit" => Some(Self::Abstract),
            "async" => Some(Self::Async),
            "const" => Some(Self::Const),
            "readonly" => Some(Self::ReadOnly),
            "static" | "shared" => Some(Self::Static),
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
    /// Roslyn reads any unknown value (also an empty one) as `pascal_case`.
    fn parse(value: &str) -> Self {
        match value {
            "camel_case" => Self::CamelCase,
            "first_word_upper" => Self::FirstWordUpper,
            "all_upper" => Self::AllUpper,
            "all_lower" => Self::AllLower,
            _ => Self::PascalCase,
        }
    }
}

/// Resolved symbol specification (`dotnet_naming_symbols.<group>.*`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamingSymbolSpec {
    pub name: String,
    /// The kinds the rule applies to: none when the list is empty.
    pub applicable_kinds: Vec<SymbolKind>,
    /// The accessibilities the rule applies to: none when the list is empty.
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
        self.applicable_kinds.contains(&kind)
            && self.applicable_accessibilities.contains(&accessibility)
            && self.required_modifiers.iter().all(|m| modifiers.contains(m))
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
        let words = words(rest, base.len(), &self.word_separator);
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
    /// naming style. Returns `ident` unchanged if it already complies.
    pub fn suggest(&self, ident: &str) -> String {
        let stripped_at = strip_verbatim_at(ident, &self.required_prefix);
        if self.failure_reason(stripped_at).is_none() {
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

/// The `dotnet_naming_*` properties that apply to a file, resolved into the [`NamingRule`]s
/// Roslyn's `EditorConfigNamingStyleParser` reads from them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NamingConfig {
    /// Values by lowercase key: keys (and so the names of rules, symbol groups and styles)
    /// are case-insensitive, values are not.
    entries: BTreeMap<String, String>,
}

impl NamingConfig {
    /// Records a property whose key starts with `dotnet_naming_`; the last value wins.
    pub(crate) fn apply_property(&mut self, key: &str, value: &str) {
        self.entries.insert(key.to_lowercase(), value.trim().to_string());
    }

    /// The naming rules in the order Roslyn evaluates them (the first one that applies to a
    /// symbol decides). Without a single complete rule these are Roslyn's default rules.
    pub(crate) fn resolve_rules(&self) -> Vec<NamingRule> {
        let mut rules: Vec<PrioritizedRule> =
            self.rule_titles().into_iter().filter_map(|title| self.resolve_rule(title)).collect();
        if rules.is_empty() {
            return default_rules();
        }
        crate::dotnet_sort::sort_by(&mut rules, compare_rules);
        rules.into_iter().map(|r| r.rule).collect()
    }

    /// The distinct titles of `dotnet_naming_rule.<title>.<property>` in the order Roslyn
    /// meets them. That is the order of an `ImmutableDictionary`: by the hash of the key. It
    /// only matters when [`compare_rules`] is cyclic.
    fn rule_titles(&self) -> Vec<&str> {
        let mut keys: Vec<(i32, &str)> = self
            .entries
            .keys()
            .filter(|key| key.starts_with("dotnet_naming_rule."))
            .filter_map(|key| {
                let mut parts = key.split('.').skip(1);
                let title = parts.next()?;
                parts.next()?;
                parts.next().is_none().then(|| (fnv_hash(key), title))
            })
            .collect();
        keys.sort_by_key(|&(hash, _)| hash);
        let mut titles = Vec::new();
        for (_, title) in keys {
            if !titles.contains(&title) {
                titles.push(title);
            }
        }
        titles
    }

    /// A rule needs its `symbols`, `style` and `severity` and the style's `capitalization`.
    /// Anything else has a default, even the whole symbol group.
    fn resolve_rule(&self, title: &str) -> Option<PrioritizedRule> {
        let entry = |group: &str, name: &str, property: &str| {
            self.entries
                .get(&format!("{group}.{}.{property}", name.to_lowercase()))
                .map(String::as_str)
        };
        let rule = |property| entry("dotnet_naming_rule", title, property);
        let symbols_name = rule("symbols")?;
        let style_name = rule("style")?;
        let severity = match rule("severity")? {
            "none" => Severity::None,
            "suggestion" => Severity::Suggestion,
            "warning" => Severity::Warning,
            "error" => Severity::Error,
            _ => Severity::Silent,
        };
        let priority = rule("priority").and_then(|p| p.parse().ok()).unwrap_or(0);
        let symbols = |property| entry("dotnet_naming_symbols", symbols_name, property);
        let style = |property| entry("dotnet_naming_style", style_name, property);
        let affix = |property| style(property).unwrap_or_default().to_string();
        Some(PrioritizedRule {
            priority,
            rule: NamingRule {
                name: title.to_string(),
                severity,
                symbols: NamingSymbolSpec {
                    name: symbols_name.to_string(),
                    applicable_kinds: symbols("applicable_kinds")
                        .map_or_else(|| SymbolKind::ALL.to_vec(), |v| parse_list(v, &SymbolKind::ALL, SymbolKind::parse)),
                    applicable_accessibilities: symbols("applicable_accessibilities").map_or_else(
                        || SymbolAccessibility::ALL.to_vec(),
                        |v| parse_list(v, &SymbolAccessibility::ALL, SymbolAccessibility::parse),
                    ),
                    required_modifiers: symbols("required_modifiers")
                        .map_or_else(Vec::new, |v| parse_list(v, &SymbolModifier::ALL, SymbolModifier::parse)),
                },
                style: NamingStyle {
                    name: style_name.to_string(),
                    capitalization: Capitalization::parse(style("capitalization")?),
                    required_prefix: affix("required_prefix"),
                    required_suffix: affix("required_suffix"),
                    word_separator: affix("word_separator"),
                },
            },
        })
    }
}

struct PrioritizedRule {
    priority: i32,
    rule: NamingRule,
}

/// Roslyn's rule order: `priority`, then the rule that matches a subset of what the other
/// matches, by modifiers, then accessibilities, then kinds; then the title. Two sets where
/// neither contains the other compare as equal, so this is not a total order.
fn compare_rules(x: &PrioritizedRule, y: &PrioritizedRule) -> Ordering {
    let (xs, ys) = (&x.rule.symbols, &y.rule.symbols);
    let (xt, yt) = (&x.rule.name, &y.rule.name);
    let ignoring_case = |t: &str| -> Vec<u16> { t.to_uppercase().encode_utf16().collect() };
    x.priority
        .cmp(&y.priority)
        .then_with(|| {
            subset_order(
                requires_all_of(&xs.required_modifiers, &ys.required_modifiers),
                requires_all_of(&ys.required_modifiers, &xs.required_modifiers),
            )
        })
        .then_with(|| compare_sets(&xs.applicable_accessibilities, &ys.applicable_accessibilities))
        .then_with(|| compare_sets(&xs.applicable_kinds, &ys.applicable_kinds))
        .then_with(|| ignoring_case(xt).cmp(&ignoring_case(yt)))
        .then_with(|| xt.encode_utf16().cmp(yt.encode_utf16()))
}

fn compare_sets<T: PartialEq>(x: &[T], y: &[T]) -> Ordering {
    let subset = |a: &[T], b: &[T]| a.iter().all(|item| b.contains(item));
    subset_order(subset(x, y), subset(y, x))
}

fn subset_order(first_is_subset: bool, second_is_subset: bool) -> Ordering {
    match (first_is_subset, second_is_subset) {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        _ => Ordering::Equal,
    }
}

/// Every modifier in `other` is also required by `modifiers`, where `const` implies
/// `readonly` and `static`.
fn requires_all_of(modifiers: &[SymbolModifier], other: &[SymbolModifier]) -> bool {
    other.iter().all(|m| {
        modifiers.contains(m)
            || (matches!(m, SymbolModifier::Static | SymbolModifier::ReadOnly)
                && modifiers.contains(&SymbolModifier::Const))
    })
}

/// `NamingStylePreferences.Default`: interfaces begin with `I`; types and members other than
/// fields are in Pascal case.
fn default_rules() -> Vec<NamingRule> {
    let rule = |name: &str, kinds: &[SymbolKind], prefix: &str| NamingRule {
        name: name.to_string(),
        severity: Severity::Suggestion,
        symbols: NamingSymbolSpec {
            name: name.to_string(),
            applicable_kinds: kinds.to_vec(),
            applicable_accessibilities: SymbolAccessibility::ALL
                .into_iter()
                .filter(|&a| a != SymbolAccessibility::Local)
                .collect(),
            required_modifiers: Vec::new(),
        },
        style: NamingStyle {
            name: "Pascal Case".to_string(),
            capitalization: Capitalization::PascalCase,
            required_prefix: prefix.to_string(),
            required_suffix: String::new(),
            word_separator: String::new(),
        },
    };
    vec![
        rule("Interface", &[SymbolKind::Interface], "I"),
        rule("Types", &[SymbolKind::Class, SymbolKind::Struct, SymbolKind::Interface, SymbolKind::Enum], ""),
        rule("Non-Field Members", &[SymbolKind::Property, SymbolKind::Event, SymbolKind::Method], ""),
    ]
}

/// A comma-separated list, unknown entries dropped; `*` only means `all` on its own.
fn parse_list<T: Copy>(value: &str, all: &[T], parse: fn(&str) -> Option<T>) -> Vec<T> {
    if value == "*" {
        return all.to_vec();
    }
    value.split(',').filter_map(|item| parse(item.trim())).collect()
}

/// The hash of a lowercase string in Roslyn's case-insensitive dictionaries (FNV-1a over
/// UTF-16 units).
fn fnv_hash(text: &str) -> i32 {
    text.encode_utf16()
        .fold(0x811C_9DC5_u32, |hash, unit| (hash ^ u32::from(unit)).wrapping_mul(16_777_619))
        .cast_signed()
}

/// The words of the first `end` bytes of `name` (Roslyn's `WordSpanEnumerator`). A separator
/// is also searched in the suffix that follows them.
fn words<'a>(name: &'a str, end: usize, separator: &str) -> Vec<&'a str> {
    if separator.is_empty() {
        return vec![&name[..end]];
    }
    let mut words = Vec::new();
    let mut position = 0;
    loop {
        let next = name[position..].find(separator).map(|i| position + i);
        if next == Some(position) {
            position += separator.len();
            continue;
        }
        let word_end = next.map_or(end, |n| n.min(end));
        if position >= word_end {
            return words;
        }
        words.push(&name[position..word_end]);
        position = word_end;
    }
}

/// `char.ToLower(c) != char.ToUpper(c)` over UTF-16 units: no surrogate pair has casing, and
/// neither has a letter whose only mapping has several characters (`ß`), except `İ`.
fn has_casing(c: char) -> bool {
    fn simple(mut mapped: impl ExactSizeIterator<Item = char>, c: char) -> char {
        if mapped.len() == 1 { mapped.next().unwrap_or(c) } else { c }
    }
    c == 'İ' || c <= '\u{FFFF}' && simple(c.to_lowercase(), c) != simple(c.to_uppercase(), c)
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
