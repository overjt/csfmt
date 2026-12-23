//! Typed `.editorconfig` formatting and syntactic style options for C#
//! (`dotnet format` whitespace / IDE0055, `using` directives, and syntactic style rules).

use std::collections::BTreeMap;

use crate::naming::{NamingConfig, NamingRule};

/// Official Roslyn default modifier order (`csharp_preferred_modifier_order` / IDE0036).
pub const DEFAULT_MODIFIER_ORDER: &[&str] = &[
    "public",
    "private",
    "protected",
    "internal",
    "file",
    "static",
    "extern",
    "new",
    "virtual",
    "abstract",
    "sealed",
    "override",
    "readonly",
    "unsafe",
    "required",
    "volatile",
    "async",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IndentStyle {
    Space,
    Tab,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EndOfLine {
    Preserve,
    Lf,
    CrLf,
    Cr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Charset {
    Preserve,
    Utf8,
    Utf8Bom,
    /// `latin1` (written with the Windows-1252 code page).
    Latin1,
    /// `utf-16le` (written with a byte order mark).
    Utf16Le,
    /// `utf-16be` (written with a byte order mark).
    Utf16Be,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LabelIndentation {
    FlushLeft,
    OneLessThanCurrent,
    NoChange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BinaryOperatorSpacing {
    BeforeAndAfter,
    None,
    Ignore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeclarationStatementSpacing {
    False,
    Ignore,
}

/// Diagnostic severity level from `.editorconfig` `:severity` suffix or
/// `dotnet_diagnostic.<RULE>.severity`.
///
/// Variants are declared from least to most severe so they can be compared
/// with `<` / `>=` when deciding whether a fix meets a `--severity` threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Severity {
    None,
    Silent,
    Suggestion,
    Warning,
    Error,
}

impl Severity {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "silent" | "refactoring" => Some(Self::Silent),
            "suggestion" | "hint" => Some(Self::Suggestion),
            "warning" => Some(Self::Warning),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
}

/// Option for `csharp_prefer_braces` (IDE0011).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreferBraces {
    WhenMultiline,
    True,
    False,
}

impl PreferBraces {
    pub fn parse(value: &str) -> Option<Self> {
        let (val, _) = split_value_and_severity(value);
        match val.to_ascii_lowercase().as_str() {
            "when_multiline" => Some(Self::WhenMultiline),
            "true" => Some(Self::True),
            "false" => Some(Self::False),
            _ => None,
        }
    }
}

/// Option for `csharp_style_namespace_declarations` (IDE0160 / IDE0161).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NamespaceDeclarationPreference {
    BlockScoped,
    FileScoped,
    Preserve,
}

impl NamespaceDeclarationPreference {
    pub fn parse(value: &str) -> Option<Self> {
        let (val, _) = split_value_and_severity(value);
        match val.to_ascii_lowercase().as_str() {
            "block_scoped" => Some(Self::BlockScoped),
            "file_scoped" => Some(Self::FileScoped),
            "preserve" | "unset" => Some(Self::Preserve),
            _ => None,
        }
    }
}

/// Option for `csharp_using_directive_placement` (IDE0065).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UsingDirectivePlacement {
    OutsideNamespace,
    InsideNamespace,
    Preserve,
}

impl UsingDirectivePlacement {
    pub fn parse(value: &str) -> Option<Self> {
        let (val, _) = split_value_and_severity(value);
        match val.to_ascii_lowercase().as_str() {
            "outside_namespace" => Some(Self::OutsideNamespace),
            "inside_namespace" => Some(Self::InsideNamespace),
            "preserve" | "unset" => Some(Self::Preserve),
            _ => None,
        }
    }
}

/// Option for `dotnet_style_require_accessibility_modifiers` (IDE0040).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AccessibilityModifierPreference {
    Never,
    Always,
    ForNonInterfaceMembers,
    OmitIfDefault,
    Preserve,
}

impl AccessibilityModifierPreference {
    pub fn parse(value: &str) -> Option<Self> {
        let (val, _) = split_value_and_severity(value);
        match val.to_ascii_lowercase().as_str() {
            "never" => Some(Self::Never),
            "always" => Some(Self::Always),
            "for_non_interface_members" => Some(Self::ForNonInterfaceMembers),
            "omit_if_default" => Some(Self::OmitIfDefault),
            "preserve" | "unset" => Some(Self::Preserve),
            _ => None,
        }
    }
}

/// Option for `csharp_style_expression_bodied_*` (IDE0022, IDE0025, IDE0027).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExpressionBodyPreference {
    WhenOnSingleLine,
    True,
    False,
    Preserve,
}

impl ExpressionBodyPreference {
    pub fn parse(value: &str) -> Option<Self> {
        let (val, _) = split_value_and_severity(value);
        match val.to_ascii_lowercase().as_str() {
            "when_on_single_line" => Some(Self::WhenOnSingleLine),
            "true" => Some(Self::True),
            "false" => Some(Self::False),
            "preserve" | "unset" => Some(Self::Preserve),
            _ => None,
        }
    }
}

/// Bitset-like flags for `csharp_new_line_before_open_brace`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NewLineBeforeOpenBrace {
    pub accessors: bool,
    pub anonymous_methods: bool,
    pub anonymous_types: bool,
    pub control_blocks: bool,
    pub events: bool,
    pub indexers: bool,
    pub lambdas: bool,
    pub local_functions: bool,
    pub methods: bool,
    pub object_collection_array_initializers: bool,
    pub properties: bool,
    pub types: bool,
}

impl NewLineBeforeOpenBrace {
    pub const fn all() -> Self {
        Self {
            accessors: true,
            anonymous_methods: true,
            anonymous_types: true,
            control_blocks: true,
            events: true,
            indexers: true,
            lambdas: true,
            local_functions: true,
            methods: true,
            object_collection_array_initializers: true,
            properties: true,
            types: true,
        }
    }

    pub const fn none() -> Self {
        Self {
            accessors: false,
            anonymous_methods: false,
            anonymous_types: false,
            control_blocks: false,
            events: false,
            indexers: false,
            lambdas: false,
            local_functions: false,
            methods: false,
            object_collection_array_initializers: false,
            properties: false,
            types: false,
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        let (trimmed, _) = split_value_and_severity(value);
        if trimmed.eq_ignore_ascii_case("all") {
            return Some(Self::all());
        }
        if trimmed.eq_ignore_ascii_case("none") {
            return Some(Self::none());
        }
        let mut flags = Self::none();
        let mut matched_any = false;
        for part in trimmed.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            matched_any = true;
            match part.to_ascii_lowercase().as_str() {
                "accessors" => flags.accessors = true,
                "anonymous_methods" => flags.anonymous_methods = true,
                "anonymous_types" => flags.anonymous_types = true,
                "control_blocks" => flags.control_blocks = true,
                "events" => flags.events = true,
                "indexers" => flags.indexers = true,
                "lambdas" => flags.lambdas = true,
                "local_functions" => flags.local_functions = true,
                "methods" => flags.methods = true,
                "object_collection_array_initializers" => {
                    flags.object_collection_array_initializers = true;
                }
                "properties" => flags.properties = true,
                "types" => flags.types = true,
                _ => return None,
            }
        }
        matched_any.then_some(flags)
    }
}

/// Flags for `csharp_space_between_parentheses`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ParenthesesSpacing {
    pub expressions: bool,
    pub type_casts: bool,
    pub control_flow_statements: bool,
}

impl ParenthesesSpacing {
    pub fn parse(value: &str) -> Option<Self> {
        let (trimmed, _) = split_value_and_severity(value);
        if trimmed.eq_ignore_ascii_case("false") || trimmed.eq_ignore_ascii_case("none") {
            return Some(Self::default());
        }
        let mut flags = Self::default();
        let mut matched_any = false;
        for part in trimmed.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            matched_any = true;
            match part.to_ascii_lowercase().as_str() {
                "expressions" => flags.expressions = true,
                "type_casts" => flags.type_casts = true,
                "control_flow_statements" => flags.control_flow_statements = true,
                _ => return None,
            }
        }
        matched_any.then_some(flags)
    }
}

/// Splits a raw `.editorconfig` property value such as `"true:warning"` into
/// its value part (`"true"`) and optional parsed [`Severity`].
pub fn split_value_and_severity(raw: &str) -> (&str, Option<Severity>) {
    match raw.split_once(':') {
        Some((val, sev)) => (val.trim(), Severity::parse(sev)),
        None => (raw.trim(), None),
    }
}

/// Complete typed representation of `.editorconfig` C# formatting & syntactic style options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatOptions {
    // --- Core EditorConfig ---
    pub indent_style: IndentStyle,
    pub indent_size: usize,
    pub tab_width: usize,
    pub end_of_line: EndOfLine,
    pub charset: Charset,
    pub trim_trailing_whitespace: bool,
    pub insert_final_newline: Option<bool>,
    pub max_line_length: Option<usize>,

    // --- C# New-Line & Wrapping ---
    pub new_line_before_open_brace: NewLineBeforeOpenBrace,
    pub new_line_before_else: bool,
    pub new_line_before_catch: bool,
    pub new_line_before_finally: bool,
    pub new_line_before_members_in_object_initializers: bool,
    pub new_line_before_members_in_anonymous_types: bool,
    pub new_line_between_query_expression_clauses: bool,
    pub preserve_single_line_blocks: bool,
    pub preserve_single_line_statements: bool,

    // --- C# Indentation ---
    pub indent_block_contents: bool,
    pub indent_braces: bool,
    pub indent_case_contents: bool,
    pub indent_case_contents_when_block: bool,
    pub indent_switch_labels: bool,
    pub indent_labels: LabelIndentation,

    // --- C# Spacing ---
    pub space_after_cast: bool,
    pub space_after_keywords_in_control_flow_statements: bool,
    pub space_between_method_declaration_parameter_list_parentheses: bool,
    pub space_between_method_declaration_empty_parameter_list_parentheses: bool,
    pub space_between_method_declaration_name_and_open_parenthesis: bool,
    pub space_between_method_call_parameter_list_parentheses: bool,
    pub space_between_method_call_empty_parameter_list_parentheses: bool,
    pub space_between_method_call_name_and_open_parenthesis: bool,
    pub space_between_parentheses: ParenthesesSpacing,
    pub space_before_colon_in_inheritance_clause: bool,
    pub space_after_colon_in_inheritance_clause: bool,
    pub space_around_binary_operators: BinaryOperatorSpacing,
    pub space_between_square_brackets: bool,
    pub space_before_open_square_brackets: bool,
    pub space_between_empty_square_brackets: bool,
    pub space_after_comma: bool,
    pub space_before_comma: bool,
    pub space_after_dot: bool,
    pub space_before_dot: bool,
    pub space_after_semicolon_in_for_statement: bool,
    pub space_before_semicolon_in_for_statement: bool,
    pub space_around_declaration_statements: DeclarationStatementSpacing,

    // --- .NET Using Directives ---
    pub sort_system_directives_first: bool,
    pub separate_import_directive_groups: bool,

    // --- C# / .NET Syntactic Style (`dotnet format style`) ---
    pub prefer_braces: PreferBraces,
    pub namespace_declarations: NamespaceDeclarationPreference,
    pub using_directive_placement: UsingDirectivePlacement,
    pub preferred_modifier_order: Vec<String>,
    pub require_accessibility_modifiers: AccessibilityModifierPreference,
    pub var_when_type_is_apparent: Option<bool>,
    pub var_for_built_in_types: Option<bool>,
    pub var_elsewhere: Option<bool>,
    pub inlined_variable_declaration: Option<bool>,
    pub throw_expression: Option<bool>,
    pub conditional_delegate_call: Option<bool>,
    pub predefined_type_for_locals_parameters_members: Option<bool>,
    pub predefined_type_for_member_access: Option<bool>,
    pub coalesce_expression: Option<bool>,
    pub null_propagation: Option<bool>,
    pub object_initializer: Option<bool>,
    pub collection_initializer: Option<bool>,
    pub pattern_matching_over_is_with_cast_check: Option<bool>,
    pub pattern_matching_over_as_with_null_check: Option<bool>,
    pub prefer_index_operator: Option<bool>,
    pub prefer_range_operator: Option<bool>,
    pub prefer_not_pattern: Option<bool>,
    pub prefer_compound_assignment: Option<bool>,
    pub prefer_switch_expression: Option<bool>,
    pub readonly_field: Option<bool>,
    pub explicit_tuple_names: Option<bool>,
    pub qualification_for_field: Option<bool>,
    pub qualification_for_property: Option<bool>,
    pub qualification_for_method: Option<bool>,
    pub qualification_for_event: Option<bool>,
    pub expression_bodied_methods: ExpressionBodyPreference,
    pub expression_bodied_constructors: ExpressionBodyPreference,
    pub expression_bodied_operators: ExpressionBodyPreference,
    pub expression_bodied_properties: ExpressionBodyPreference,
    pub expression_bodied_indexers: ExpressionBodyPreference,
    pub expression_bodied_accessors: ExpressionBodyPreference,

    // --- Naming Rules (`dotnet_naming_*`) ---
    pub naming: NamingConfig,

    // --- Diagnostics & Severities ---
    pub ide0055_severity: Option<Severity>,
    pub severities: BTreeMap<String, Severity>,

    /// `true` when `dotnet_sort_system_directives_first` or
    /// `dotnet_separate_import_directive_groups` is explicitly configured.
    /// `dotnet format` only organizes imports in that case.
    pub import_ordering_configured: bool,

    /// Minimum effective severity a code-style rule must have to be fixed
    /// (`dotnet format style --severity`, default `warn`).
    ///
    /// `None` selects the legacy "apply every configured preference unless its
    /// severity is `none`" behavior, which is only useful for unit tests that
    /// exercise a single rewrite in isolation.
    pub style_fix_threshold: Option<Severity>,

    /// `--diagnostics`: when non-empty, only these rule IDs are fixed.
    pub fix_only_diagnostics: Vec<String>,
    /// `--exclude-diagnostics`: rule IDs that are never fixed.
    pub fix_excluded_diagnostics: Vec<String>,

    /// `generated_code = true|false` from `.editorconfig`; overrides Roslyn's generated-code
    /// heuristics (file name patterns and `<auto-generated>` headers) when set.
    pub generated_code: Option<bool>,

    /// Preprocessor symbols to evaluate `#if` directives with. `Some` formats only the
    /// active branches and leaves inactive ones untouched, like Roslyn (`Some(vec![])` is
    /// what `dotnet format --folder` uses). `None` formats every branch.
    pub preprocessor_symbols: Option<Vec<String>>,

    /// Newline Roslyn uses when it rewrites whitespace and `end_of_line` is not set: the
    /// platform newline (`Environment.NewLine`). When `Some`, the line breaks of every
    /// whitespace span the formatter changes are written with it, so a CRLF file formatted
    /// on macOS/Linux gets the same mixed line endings as with `dotnet format`. `None` keeps
    /// the file's own line endings everywhere.
    pub rewritten_whitespace_newline: Option<&'static str>,
}

impl Default for FormatOptions {
    fn default() -> Self {
        Self {
            indent_style: IndentStyle::Space,
            indent_size: 4,
            tab_width: 4,
            end_of_line: EndOfLine::Preserve,
            charset: Charset::Preserve,
            trim_trailing_whitespace: false,
            insert_final_newline: None,
            max_line_length: None,

            new_line_before_open_brace: NewLineBeforeOpenBrace::all(),
            new_line_before_else: true,
            new_line_before_catch: true,
            new_line_before_finally: true,
            new_line_before_members_in_object_initializers: true,
            new_line_before_members_in_anonymous_types: true,
            new_line_between_query_expression_clauses: true,
            preserve_single_line_blocks: true,
            preserve_single_line_statements: true,

            indent_block_contents: true,
            indent_braces: false,
            indent_case_contents: true,
            indent_case_contents_when_block: true,
            indent_switch_labels: true,
            indent_labels: LabelIndentation::OneLessThanCurrent,

            space_after_cast: false,
            space_after_keywords_in_control_flow_statements: true,
            space_between_method_declaration_parameter_list_parentheses: false,
            space_between_method_declaration_empty_parameter_list_parentheses: false,
            space_between_method_declaration_name_and_open_parenthesis: false,
            space_between_method_call_parameter_list_parentheses: false,
            space_between_method_call_empty_parameter_list_parentheses: false,
            space_between_method_call_name_and_open_parenthesis: false,
            space_between_parentheses: ParenthesesSpacing::default(),
            space_before_colon_in_inheritance_clause: true,
            space_after_colon_in_inheritance_clause: true,
            space_around_binary_operators: BinaryOperatorSpacing::BeforeAndAfter,
            space_between_square_brackets: false,
            space_before_open_square_brackets: false,
            space_between_empty_square_brackets: false,
            space_after_comma: true,
            space_before_comma: false,
            space_after_dot: false,
            space_before_dot: false,
            space_after_semicolon_in_for_statement: true,
            space_before_semicolon_in_for_statement: false,
            space_around_declaration_statements: DeclarationStatementSpacing::False,

            sort_system_directives_first: true,
            separate_import_directive_groups: false,

            prefer_braces: PreferBraces::True,
            namespace_declarations: NamespaceDeclarationPreference::Preserve,
            using_directive_placement: UsingDirectivePlacement::Preserve,
            preferred_modifier_order: default_modifier_order(),
            require_accessibility_modifiers: AccessibilityModifierPreference::Preserve,
            var_when_type_is_apparent: None,
            var_for_built_in_types: None,
            var_elsewhere: None,
            inlined_variable_declaration: None,
            throw_expression: None,
            conditional_delegate_call: None,
            predefined_type_for_locals_parameters_members: None,
            predefined_type_for_member_access: None,
            coalesce_expression: None,
            null_propagation: None,
            object_initializer: None,
            collection_initializer: None,
            pattern_matching_over_is_with_cast_check: None,
            pattern_matching_over_as_with_null_check: None,
            prefer_index_operator: None,
            prefer_range_operator: None,
            prefer_not_pattern: None,
            prefer_compound_assignment: None,
            prefer_switch_expression: None,
            readonly_field: None,
            explicit_tuple_names: None,
            qualification_for_field: None,
            qualification_for_property: None,
            qualification_for_method: None,
            qualification_for_event: None,
            expression_bodied_methods: ExpressionBodyPreference::Preserve,
            expression_bodied_constructors: ExpressionBodyPreference::Preserve,
            expression_bodied_operators: ExpressionBodyPreference::Preserve,
            expression_bodied_properties: ExpressionBodyPreference::Preserve,
            expression_bodied_indexers: ExpressionBodyPreference::Preserve,
            expression_bodied_accessors: ExpressionBodyPreference::Preserve,

            naming: NamingConfig::default(),

            ide0055_severity: None,
            severities: BTreeMap::new(),
            import_ordering_configured: false,
            style_fix_threshold: Some(Severity::Warning),
            fix_only_diagnostics: Vec::new(),
            fix_excluded_diagnostics: Vec::new(),
            generated_code: None,
            preprocessor_symbols: None,
            rewritten_whitespace_newline: None,
        }
    }
}

impl FormatOptions {
    /// Returns one indentation unit (`"\t"` for tab style, or `indent_size` spaces).
    ///
    /// With `indent_style = tab`, the `indent_size` columns are emitted as tabs of
    /// `tab_width` columns (plus spaces for any remainder), exactly like Roslyn.
    pub fn indent_unit(&self) -> String {
        match self.indent_style {
            IndentStyle::Tab => {
                let tab_width = self.tab_width.max(1);
                let mut unit = "\t".repeat(self.indent_size / tab_width);
                unit.push_str(&" ".repeat(self.indent_size % tab_width));
                if unit.is_empty() { "\t".to_string() } else { unit }
            }
            IndentStyle::Space => " ".repeat(self.indent_size),
        }
    }

    /// Returns the explicit `:severity` configured for an `.editorconfig` key (case-insensitive).
    pub fn severity_for(&self, key: &str) -> Option<Severity> {
        self.severities.get(&key.trim().to_ascii_lowercase()).copied()
    }

    /// Returns the explicit severity configured via `dotnet_diagnostic.<RULE_ID>.severity`.
    pub fn diagnostic_severity(&self, rule_id: &str) -> Option<Severity> {
        let key = format!(
            "dotnet_diagnostic.{}.severity",
            rule_id.trim().to_ascii_lowercase()
        );
        self.severities.get(&key).copied()
    }

    /// Resolves the effective severity of a code-style rule the same way Roslyn does:
    ///
    /// 1. `dotnet_diagnostic.<RULE>.severity`
    /// 2. the `:severity` suffix on the rule's option (`csharp_prefer_braces = true:warning`)
    /// 3. `dotnet_analyzer_diagnostic.category-Style.severity`
    /// 4. `dotnet_analyzer_diagnostic.severity`
    /// 5. the rule's built-in default (see [`default_rule_severity`])
    pub fn effective_rule_severity(&self, rule_id: &str, option_key: Option<&str>) -> Severity {
        if let Some(sev) = self.diagnostic_severity(rule_id) {
            return sev;
        }
        if let Some(key) = option_key
            && let Some(sev) = self.severity_for(key)
        {
            return sev;
        }
        if let Some(sev) = self
            .severities
            .get("dotnet_analyzer_diagnostic.category-style.severity")
        {
            return *sev;
        }
        if let Some(sev) = self.severities.get("dotnet_analyzer_diagnostic.severity") {
            return *sev;
        }
        default_rule_severity(rule_id)
    }

    /// Returns `true` when a code-style rule must not be fixed.
    ///
    /// With a [`style_fix_threshold`](Self::style_fix_threshold) (the default), a rule is
    /// fixed only when its effective severity is at least the threshold, matching
    /// `dotnet format style --severity <info|warn|error>`. A severity of `none` always
    /// disables the rule.
    pub fn is_rule_disabled(&self, rule_id: &str, option_key: Option<&str>) -> bool {
        if !self.fix_only_diagnostics.is_empty()
            && !self
                .fix_only_diagnostics
                .iter()
                .any(|id| id.eq_ignore_ascii_case(rule_id))
        {
            return true;
        }
        if self
            .fix_excluded_diagnostics
            .iter()
            .any(|id| id.eq_ignore_ascii_case(rule_id))
        {
            return true;
        }
        let effective = self.effective_rule_severity(rule_id, option_key);
        if effective == Severity::None {
            return true;
        }
        match self.style_fix_threshold {
            Some(threshold) => effective < threshold,
            None => {
                // Legacy mode: only explicit `none` disables a rule.
                self.diagnostic_severity(rule_id) == Some(Severity::None)
                    || option_key.is_some_and(|k| self.severity_for(k) == Some(Severity::None))
            }
        }
    }

    /// Returns a copy where every unconfigured code-style preference takes Roslyn's
    /// default value, so a rule enabled only through `dotnet_diagnostic.<RULE>.severity`
    /// (or a category/global severity) behaves like it does in `dotnet format`.
    ///
    /// Legacy mode (`style_fix_threshold == None`) keeps the options untouched.
    pub fn with_roslyn_style_defaults(&self) -> FormatOptions {
        let mut o = self.clone();
        if o.style_fix_threshold.is_none() {
            return o;
        }
        fn fill(slot: &mut Option<bool>, value: bool) {
            if slot.is_none() {
                *slot = Some(value);
            }
        }
        if o.namespace_declarations == NamespaceDeclarationPreference::Preserve {
            o.namespace_declarations = NamespaceDeclarationPreference::BlockScoped;
        }
        if o.using_directive_placement == UsingDirectivePlacement::Preserve {
            o.using_directive_placement = UsingDirectivePlacement::OutsideNamespace;
        }
        if o.require_accessibility_modifiers == AccessibilityModifierPreference::Preserve {
            o.require_accessibility_modifiers = AccessibilityModifierPreference::ForNonInterfaceMembers;
        }
        fill(&mut o.var_when_type_is_apparent, false);
        fill(&mut o.var_for_built_in_types, false);
        fill(&mut o.var_elsewhere, false);
        fill(&mut o.inlined_variable_declaration, true);
        fill(&mut o.throw_expression, true);
        fill(&mut o.conditional_delegate_call, true);
        fill(&mut o.predefined_type_for_locals_parameters_members, true);
        fill(&mut o.predefined_type_for_member_access, true);
        fill(&mut o.coalesce_expression, true);
        fill(&mut o.null_propagation, true);
        fill(&mut o.object_initializer, true);
        fill(&mut o.collection_initializer, true);
        fill(&mut o.pattern_matching_over_is_with_cast_check, true);
        fill(&mut o.pattern_matching_over_as_with_null_check, true);
        fill(&mut o.prefer_index_operator, true);
        fill(&mut o.prefer_range_operator, true);
        fill(&mut o.prefer_not_pattern, true);
        fill(&mut o.prefer_compound_assignment, true);
        fill(&mut o.prefer_switch_expression, true);
        fill(&mut o.readonly_field, true);
        fill(&mut o.explicit_tuple_names, true);
        fill(&mut o.qualification_for_field, false);
        fill(&mut o.qualification_for_property, false);
        fill(&mut o.qualification_for_method, false);
        fill(&mut o.qualification_for_event, false);
        for (slot, default) in [
            (&mut o.expression_bodied_methods, ExpressionBodyPreference::False),
            (&mut o.expression_bodied_constructors, ExpressionBodyPreference::False),
            (&mut o.expression_bodied_operators, ExpressionBodyPreference::False),
            (&mut o.expression_bodied_properties, ExpressionBodyPreference::True),
            (&mut o.expression_bodied_indexers, ExpressionBodyPreference::True),
            (&mut o.expression_bodied_accessors, ExpressionBodyPreference::True),
        ] {
            if *slot == ExpressionBodyPreference::Preserve {
                *slot = default;
            }
        }
        o
    }

    /// Assembles all resolved `dotnet_naming_rule.*` rules in definition order
    /// by joining each rule with its symbol specification and naming style.
    pub fn naming_rules(&self) -> Vec<NamingRule> {
        self.naming.resolve_rules()
    }

    /// Applies a single raw `.editorconfig` key/value pair if recognized.
    pub fn apply_property(&mut self, key: &str, value: &str) {
        let key = key.trim().to_ascii_lowercase();

        // Handle `dotnet_naming_rule.*`, `dotnet_naming_symbols.*`, `dotnet_naming_style.*`
        // before splitting `:severity`, because naming properties preserve raw values
        // (including empty prefixes/suffixes and standalone severity keys).
        if key.starts_with("dotnet_naming_rule.")
            || key.starts_with("dotnet_naming_symbols.")
            || key.starts_with("dotnet_naming_style.")
        {
            let _ = self.naming.apply_property(&key, value);
            return;
        }

        let (val, severity) = split_value_and_severity(value);

        // Handle `dotnet_analyzer_diagnostic.severity` and
        // `dotnet_analyzer_diagnostic.category-<Category>.severity` entries.
        if key == "dotnet_analyzer_diagnostic.severity"
            || (key.starts_with("dotnet_analyzer_diagnostic.category-") && key.ends_with(".severity"))
        {
            match Severity::parse(val) {
                Some(sev) => {
                    self.severities.insert(key, sev);
                }
                None if val.eq_ignore_ascii_case("default") || val.eq_ignore_ascii_case("unset") => {
                    self.severities.remove(&key);
                }
                None => {}
            }
            return;
        }

        // Handle `dotnet_diagnostic.<RULE>.severity` entries.
        if let Some(rest) = key.strip_prefix("dotnet_diagnostic.")
            && let Some(rule_id) = rest.strip_suffix(".severity")
            && !rule_id.is_empty()
        {
            let parsed_sev = if val.eq_ignore_ascii_case("default")
                || val.eq_ignore_ascii_case("unset")
            {
                None
            } else {
                match Severity::parse(val) {
                    Some(sev) => Some(sev),
                    None => return,
                }
            };

            if let Some(sev) = parsed_sev {
                self.severities.insert(key.clone(), sev);
            } else {
                self.severities.remove(&key);
            }

            if rule_id == "ide0055" {
                self.ide0055_severity = parsed_sev;
            }
            return;
        }

        let mut matched = true;
        match key.as_str() {
            // --- Core EditorConfig ---
            "indent_style" => match val.to_ascii_lowercase().as_str() {
                "space" => self.indent_style = IndentStyle::Space,
                "tab" => self.indent_style = IndentStyle::Tab,
                "unset" => self.indent_style = IndentStyle::Space,
                _ => matched = false,
            },
            "indent_size" => {
                if val.eq_ignore_ascii_case("tab") {
                    // Roslyn cannot parse `tab` and uses its default (see
                    // `ROSLYN_INDENT_SIZE_FOR_TAB`).
                    self.indent_size = 4;
                } else if val.eq_ignore_ascii_case("unset") {
                    self.indent_size = 4;
                } else if let Ok(n) = val.parse::<usize>()
                    && n > 0
                {
                    self.indent_size = n;
                } else {
                    matched = false;
                }
            }
            "tab_width" => {
                if val.eq_ignore_ascii_case("unset") {
                    self.tab_width = 4;
                } else if let Ok(n) = val.parse::<usize>()
                    && n > 0
                {
                    self.tab_width = n;
                } else {
                    matched = false;
                }
            }
            "generated_code" => match val.to_ascii_lowercase().as_str() {
                "true" => self.generated_code = Some(true),
                "false" => self.generated_code = Some(false),
                "unset" => self.generated_code = None,
                _ => matched = false,
            },
            "end_of_line" => match val.to_ascii_lowercase().as_str() {
                "lf" => self.end_of_line = EndOfLine::Lf,
                "crlf" => self.end_of_line = EndOfLine::CrLf,
                "cr" => self.end_of_line = EndOfLine::Cr,
                // `dotnet format` treats any other value (`native`, typos, an empty value,
                // and `unset` too: the key is set, `EndOfLineFormatter.TryGetEndOfLine`) as
                // `Environment.NewLine` of the machine running the formatter.
                _ => {
                    self.end_of_line = if cfg!(windows) {
                        EndOfLine::CrLf
                    } else {
                        EndOfLine::Lf
                    };
                }
            },
            "charset" => match val.to_ascii_lowercase().as_str() {
                "utf-8" => self.charset = Charset::Utf8,
                "utf-8-bom" => self.charset = Charset::Utf8Bom,
                "latin1" => self.charset = Charset::Latin1,
                "utf-16le" => self.charset = Charset::Utf16Le,
                "utf-16be" => self.charset = Charset::Utf16Be,
                "unset" => self.charset = Charset::Preserve,
                _ => matched = false,
            },
            "trim_trailing_whitespace" => {
                if val.eq_ignore_ascii_case("unset") {
                    self.trim_trailing_whitespace = false;
                } else if let Some(b) = parse_bool(val) {
                    self.trim_trailing_whitespace = b;
                } else {
                    matched = false;
                }
            }
            "insert_final_newline" => {
                if val.eq_ignore_ascii_case("unset") {
                    self.insert_final_newline = None;
                } else if let Some(b) = parse_bool(val) {
                    self.insert_final_newline = Some(b);
                } else {
                    matched = false;
                }
            }
            "max_line_length" => {
                if val.eq_ignore_ascii_case("off") || val.eq_ignore_ascii_case("unset") {
                    self.max_line_length = None;
                } else if let Ok(n) = val.parse::<usize>()
                    && n > 0
                {
                    self.max_line_length = Some(n);
                } else {
                    matched = false;
                }
            }

            // --- C# New-Line & Wrapping ---
            "csharp_new_line_before_open_brace" => {
                if let Some(flags) = NewLineBeforeOpenBrace::parse(val) {
                    self.new_line_before_open_brace = flags;
                } else {
                    matched = false;
                }
            }
            "csharp_new_line_before_else" => {
                matched = assign_bool(&mut self.new_line_before_else, val);
            }
            "csharp_new_line_before_catch" => {
                matched = assign_bool(&mut self.new_line_before_catch, val);
            }
            "csharp_new_line_before_finally" => {
                matched = assign_bool(&mut self.new_line_before_finally, val);
            }
            "csharp_new_line_before_members_in_object_initializers" => {
                matched = assign_bool(
                    &mut self.new_line_before_members_in_object_initializers,
                    val,
                );
            }
            "csharp_new_line_before_members_in_anonymous_types" => {
                matched = assign_bool(&mut self.new_line_before_members_in_anonymous_types, val);
            }
            "csharp_new_line_between_query_expression_clauses" => {
                matched = assign_bool(&mut self.new_line_between_query_expression_clauses, val);
            }
            "csharp_preserve_single_line_blocks" => {
                matched = assign_bool(&mut self.preserve_single_line_blocks, val);
            }
            "csharp_preserve_single_line_statements" => {
                matched = assign_bool(&mut self.preserve_single_line_statements, val);
            }

            // --- C# Indentation ---
            "csharp_indent_block_contents" => {
                matched = assign_bool(&mut self.indent_block_contents, val);
            }
            "csharp_indent_braces" => {
                matched = assign_bool(&mut self.indent_braces, val);
            }
            "csharp_indent_case_contents" => {
                matched = assign_bool(&mut self.indent_case_contents, val);
            }
            "csharp_indent_case_contents_when_block" => {
                matched = assign_bool(&mut self.indent_case_contents_when_block, val);
            }
            "csharp_indent_switch_labels" => {
                matched = assign_bool(&mut self.indent_switch_labels, val);
            }
            "csharp_indent_labels" => match val.to_ascii_lowercase().as_str() {
                "flush_left" => self.indent_labels = LabelIndentation::FlushLeft,
                "one_less_than_current" => {
                    self.indent_labels = LabelIndentation::OneLessThanCurrent;
                }
                "no_change" => self.indent_labels = LabelIndentation::NoChange,
                _ => matched = false,
            },

            // --- C# Spacing ---
            "csharp_space_after_cast" => {
                matched = assign_bool(&mut self.space_after_cast, val);
            }
            "csharp_space_after_keywords_in_control_flow_statements" => {
                matched = assign_bool(
                    &mut self.space_after_keywords_in_control_flow_statements,
                    val,
                );
            }
            "csharp_space_between_method_declaration_parameter_list_parentheses" => {
                matched = assign_bool(
                    &mut self.space_between_method_declaration_parameter_list_parentheses,
                    val,
                );
            }
            "csharp_space_between_method_declaration_empty_parameter_list_parentheses" => {
                matched = assign_bool(
                    &mut self.space_between_method_declaration_empty_parameter_list_parentheses,
                    val,
                );
            }
            "csharp_space_between_method_declaration_name_and_open_parenthesis"
            | "csharp_space_between_method_declaration_name_and_opening_parenthesis" => {
                matched = assign_bool(
                    &mut self.space_between_method_declaration_name_and_open_parenthesis,
                    val,
                );
            }
            "csharp_space_between_method_call_parameter_list_parentheses" => {
                matched = assign_bool(
                    &mut self.space_between_method_call_parameter_list_parentheses,
                    val,
                );
            }
            "csharp_space_between_method_call_empty_parameter_list_parentheses" => {
                matched = assign_bool(
                    &mut self.space_between_method_call_empty_parameter_list_parentheses,
                    val,
                );
            }
            "csharp_space_between_method_call_name_and_open_parenthesis"
            | "csharp_space_between_method_call_name_and_opening_parenthesis" => {
                matched = assign_bool(
                    &mut self.space_between_method_call_name_and_open_parenthesis,
                    val,
                );
            }
            "csharp_space_between_parentheses" => {
                if let Some(flags) = ParenthesesSpacing::parse(val) {
                    self.space_between_parentheses = flags;
                } else {
                    matched = false;
                }
            }
            "csharp_space_before_colon_in_inheritance_clause" => {
                matched = assign_bool(&mut self.space_before_colon_in_inheritance_clause, val);
            }
            "csharp_space_after_colon_in_inheritance_clause" => {
                matched = assign_bool(&mut self.space_after_colon_in_inheritance_clause, val);
            }
            "csharp_space_around_binary_operators" => match val.to_ascii_lowercase().as_str() {
                "before_and_after" => {
                    self.space_around_binary_operators = BinaryOperatorSpacing::BeforeAndAfter;
                }
                "none" => self.space_around_binary_operators = BinaryOperatorSpacing::None,
                "ignore" => self.space_around_binary_operators = BinaryOperatorSpacing::Ignore,
                _ => matched = false,
            },
            "csharp_space_between_square_brackets" => {
                matched = assign_bool(&mut self.space_between_square_brackets, val);
            }
            "csharp_space_before_open_square_brackets" => {
                matched = assign_bool(&mut self.space_before_open_square_brackets, val);
            }
            "csharp_space_between_empty_square_brackets" => {
                matched = assign_bool(&mut self.space_between_empty_square_brackets, val);
            }
            "csharp_space_after_comma" => {
                matched = assign_bool(&mut self.space_after_comma, val);
            }
            "csharp_space_before_comma" => {
                matched = assign_bool(&mut self.space_before_comma, val);
            }
            "csharp_space_after_dot" => {
                matched = assign_bool(&mut self.space_after_dot, val);
            }
            "csharp_space_before_dot" => {
                matched = assign_bool(&mut self.space_before_dot, val);
            }
            "csharp_space_after_semicolon_in_for_statement" => {
                matched = assign_bool(&mut self.space_after_semicolon_in_for_statement, val);
            }
            "csharp_space_before_semicolon_in_for_statement" => {
                matched = assign_bool(&mut self.space_before_semicolon_in_for_statement, val);
            }
            "csharp_space_around_declaration_statements" => {
                match val.to_ascii_lowercase().as_str() {
                    "ignore" => {
                        self.space_around_declaration_statements =
                            DeclarationStatementSpacing::Ignore;
                    }
                    "false" => {
                        self.space_around_declaration_statements =
                            DeclarationStatementSpacing::False;
                    }
                    _ => matched = false,
                }
            }

            // --- .NET Using Directives ---
            "dotnet_sort_system_directives_first" => {
                matched = assign_bool(&mut self.sort_system_directives_first, val);
                self.import_ordering_configured |= matched;
            }
            "dotnet_separate_import_directive_groups" => {
                matched = assign_bool(&mut self.separate_import_directive_groups, val);
                self.import_ordering_configured |= matched;
            }

            // --- C# / .NET Syntactic Style (`dotnet format style`) ---
            "csharp_prefer_braces" => {
                if val.eq_ignore_ascii_case("unset") {
                    self.prefer_braces = PreferBraces::True;
                } else if let Some(pref) = PreferBraces::parse(val) {
                    self.prefer_braces = pref;
                } else {
                    matched = false;
                }
            }
            "csharp_style_namespace_declarations" => {
                if let Some(pref) = NamespaceDeclarationPreference::parse(val) {
                    self.namespace_declarations = pref;
                } else {
                    matched = false;
                }
            }
            "csharp_using_directive_placement" => {
                if let Some(pref) = UsingDirectivePlacement::parse(val) {
                    self.using_directive_placement = pref;
                } else {
                    matched = false;
                }
            }
            "csharp_preferred_modifier_order" => {
                if val.eq_ignore_ascii_case("unset") {
                    self.preferred_modifier_order = default_modifier_order();
                } else {
                    let list: Vec<String> = val
                        .split(',')
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| !s.is_empty())
                        .collect();
                    if !list.is_empty() {
                        self.preferred_modifier_order = list;
                    } else {
                        matched = false;
                    }
                }
            }
            "dotnet_style_require_accessibility_modifiers" => {
                if let Some(pref) = AccessibilityModifierPreference::parse(val) {
                    self.require_accessibility_modifiers = pref;
                } else {
                    matched = false;
                }
            }
            "csharp_style_var_when_type_is_apparent" => {
                matched = assign_opt_bool(&mut self.var_when_type_is_apparent, val);
            }
            "csharp_style_var_for_built_in_types" => {
                matched = assign_opt_bool(&mut self.var_for_built_in_types, val);
            }
            "csharp_style_var_elsewhere" => {
                matched = assign_opt_bool(&mut self.var_elsewhere, val);
            }
            "csharp_style_inlined_variable_declaration" => {
                matched = assign_opt_bool(&mut self.inlined_variable_declaration, val);
            }
            "csharp_style_throw_expression" => {
                matched = assign_opt_bool(&mut self.throw_expression, val);
            }
            "csharp_style_conditional_delegate_call" => {
                matched = assign_opt_bool(&mut self.conditional_delegate_call, val);
            }
            "dotnet_style_predefined_type_for_locals_parameters_members" => {
                matched = assign_opt_bool(
                    &mut self.predefined_type_for_locals_parameters_members,
                    val,
                );
            }
            "dotnet_style_predefined_type_for_member_access" => {
                matched = assign_opt_bool(&mut self.predefined_type_for_member_access, val);
            }
            "dotnet_style_coalesce_expression" => {
                matched = assign_opt_bool(&mut self.coalesce_expression, val);
            }
            "dotnet_style_null_propagation" => {
                matched = assign_opt_bool(&mut self.null_propagation, val);
            }
            "dotnet_style_object_initializer" => {
                matched = assign_opt_bool(&mut self.object_initializer, val);
            }
            "dotnet_style_collection_initializer" => {
                matched = assign_opt_bool(&mut self.collection_initializer, val);
            }
            "csharp_style_pattern_matching_over_is_with_cast_check" => {
                matched = assign_opt_bool(
                    &mut self.pattern_matching_over_is_with_cast_check,
                    val,
                );
            }
            "csharp_style_pattern_matching_over_as_with_null_check" => {
                matched = assign_opt_bool(
                    &mut self.pattern_matching_over_as_with_null_check,
                    val,
                );
            }
            "csharp_style_prefer_index_operator" => {
                matched = assign_opt_bool(&mut self.prefer_index_operator, val);
            }
            "csharp_style_prefer_range_operator" => {
                matched = assign_opt_bool(&mut self.prefer_range_operator, val);
            }
            "csharp_style_prefer_not_pattern" => {
                matched = assign_opt_bool(&mut self.prefer_not_pattern, val);
            }
            "csharp_style_prefer_compound_assignment" => {
                matched = assign_opt_bool(&mut self.prefer_compound_assignment, val);
            }
            "csharp_style_prefer_switch_expression" => {
                matched = assign_opt_bool(&mut self.prefer_switch_expression, val);
            }
            "dotnet_style_readonly_field" => {
                matched = assign_opt_bool(&mut self.readonly_field, val);
            }
            "dotnet_style_explicit_tuple_names" => {
                matched = assign_opt_bool(&mut self.explicit_tuple_names, val);
            }
            "dotnet_style_qualification_for_field" => {
                matched = assign_opt_bool(&mut self.qualification_for_field, val);
            }
            "dotnet_style_qualification_for_property" => {
                matched = assign_opt_bool(&mut self.qualification_for_property, val);
            }
            "dotnet_style_qualification_for_method" => {
                matched = assign_opt_bool(&mut self.qualification_for_method, val);
            }
            "dotnet_style_qualification_for_event" => {
                matched = assign_opt_bool(&mut self.qualification_for_event, val);
            }
            "csharp_style_expression_bodied_methods" => {
                if let Some(pref) = ExpressionBodyPreference::parse(val) {
                    self.expression_bodied_methods = pref;
                } else {
                    matched = false;
                }
            }
            "csharp_style_expression_bodied_constructors" => {
                if let Some(pref) = ExpressionBodyPreference::parse(val) {
                    self.expression_bodied_constructors = pref;
                } else {
                    matched = false;
                }
            }
            "csharp_style_expression_bodied_operators" => {
                if let Some(pref) = ExpressionBodyPreference::parse(val) {
                    self.expression_bodied_operators = pref;
                } else {
                    matched = false;
                }
            }
            "csharp_style_expression_bodied_properties" => {
                if let Some(pref) = ExpressionBodyPreference::parse(val) {
                    self.expression_bodied_properties = pref;
                } else {
                    matched = false;
                }
            }
            "csharp_style_expression_bodied_indexers" => {
                if let Some(pref) = ExpressionBodyPreference::parse(val) {
                    self.expression_bodied_indexers = pref;
                } else {
                    matched = false;
                }
            }
            "csharp_style_expression_bodied_accessors" => {
                if let Some(pref) = ExpressionBodyPreference::parse(val) {
                    self.expression_bodied_accessors = pref;
                } else {
                    matched = false;
                }
            }

            _ => matched = false,
        }

        if matched {
            if let Some(sev) = severity {
                self.severities.insert(key, sev);
            } else {
                self.severities.remove(&key);
            }
        }
    }
}

/// Built-in default severity of the code-style rules `csfmt` can fix, mirroring the
/// defaults Roslyn ships (`true:suggestion`, `false:silent`, ...). Unknown rules default
/// to `silent`, which is never fixed by `dotnet format` at its default `warn` threshold.
pub fn default_rule_severity(rule_id: &str) -> Severity {
    match rule_id.to_ascii_uppercase().as_str() {
        "IDE0016" | "IDE0017" | "IDE0018" | "IDE0019" | "IDE0020" | "IDE0028" | "IDE0029"
        | "IDE0030" | "IDE0031" | "IDE0033" | "IDE0038" | "IDE0044" | "IDE0054" | "IDE0056"
        | "IDE0057" | "IDE0066" | "IDE0074" | "IDE0083" | "IDE1005" => Severity::Suggestion,
        _ => Severity::Silent,
    }
}

fn default_modifier_order() -> Vec<String> {
    DEFAULT_MODIFIER_ORDER
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

fn parse_bool(value: &str) -> Option<bool> {
    if value.eq_ignore_ascii_case("true") {
        Some(true)
    } else if value.eq_ignore_ascii_case("false") {
        Some(false)
    } else {
        None
    }
}

fn assign_bool(slot: &mut bool, value: &str) -> bool {
    if let Some(b) = parse_bool(value) {
        *slot = b;
        true
    } else {
        false
    }
}

fn assign_opt_bool(slot: &mut Option<bool>, value: &str) -> bool {
    if value.eq_ignore_ascii_case("unset") || value.eq_ignore_ascii_case("preserve") {
        *slot = None;
        true
    } else if let Some(b) = parse_bool(value) {
        *slot = Some(b);
        true
    } else {
        false
    }
}
