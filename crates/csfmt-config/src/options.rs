//! Typed `.editorconfig` formatting and syntactic style options for C#
//! (`dotnet format` whitespace / IDE0055, `using` directives, and syntactic style rules).

use std::collections::BTreeMap;

use crate::roslyn_rules::{ROSLYN_RULES, RoslynRule};
use std::sync::LazyLock;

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

    /// Parses `csharp_new_line_before_open_brace` like Roslyn's
    /// `ParseNewLineBeforeOpenBracePlacement`: the raw value is split on `,` and each part
    /// trimmed; a part equal to `all` wins, then one equal to `none`, otherwise the known
    /// (case-sensitive) flags are combined and unknown parts, including `kind:severity`,
    /// are ignored. An empty or unrecognized value therefore means `none`.
    pub fn parse(value: &str) -> Self {
        let parts: Vec<&str> = value.split(',').map(str::trim).collect();
        if parts.contains(&"all") {
            return Self::all();
        }
        let mut flags = Self::none();
        if parts.contains(&"none") {
            return flags;
        }
        for part in parts {
            match part {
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
                _ => {}
            }
        }
        flags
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
    /// Parses `csharp_space_between_parentheses` like Roslyn's
    /// `ParseSpacingWithinParenthesesList`: the known (case-sensitive) kinds among the
    /// `,`-separated, trimmed parts are combined; anything else (`false`, `none`,
    /// `kind:severity`, typos) is ignored.
    pub fn parse(value: &str) -> Self {
        let mut flags = Self::default();
        for part in value.split(',').map(str::trim) {
            match part {
                "expressions" => flags.expressions = true,
                "type_casts" => flags.type_casts = true,
                "control_flow_statements" => flags.control_flow_statements = true,
                _ => {}
            }
        }
        flags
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
    /// `csharp_prefer_simple_using_statement` (IDE0063).
    pub prefer_simple_using_statement: Option<bool>,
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
    /// `csharp_style_expression_bodied_local_functions` (IDE0061).
    pub expression_bodied_local_functions: ExpressionBodyPreference,

    // --- Naming Rules (`dotnet_naming_*`) ---
    pub naming: NamingConfig,

    // --- Diagnostics & Severities ---
    pub ide0055_severity: Option<Severity>,
    pub severities: BTreeMap<String, Severity>,
    /// The value (without `:severity`) of every code-style option, keyed by its lowercase
    /// name: what decides whether a Roslyn rule csfmt does not apply asks for a fix.
    pub style_values: BTreeMap<String, String>,

    /// `true` when `dotnet_sort_system_directives_first` or
    /// `dotnet_separate_import_directive_groups` is explicitly configured.
    /// `dotnet format` only organizes imports in that case.
    pub import_ordering_configured: bool,

    /// Minimum effective severity a code-style rule must have to be fixed
    /// (`dotnet format style --severity`, default `warn`).
    pub style_fix_threshold: Severity,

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

    /// `dotnet format style` on a multi-target project: the preprocessor symbols of the
    /// target frameworks whose fixes were applied before this pass. dotnet fixes each
    /// target's document from the same text and merges the changes; IDE0011 leaves the
    /// statements active under these symbols, which it analyzed there.
    pub fixed_target_symbols: Vec<Vec<String>>,

    /// Newline Roslyn uses when it rewrites whitespace and `end_of_line` is not set: the
    /// platform newline (`Environment.NewLine`). When `Some`, the line breaks of every
    /// whitespace span the formatter changes are written with it, so a CRLF file formatted
    /// on macOS/Linux gets the same mixed line endings as with `dotnet format`. `None` keeps
    /// the file's own line endings everywhere.
    pub rewritten_whitespace_newline: Option<&'static str>,

    /// C# language version of the owning project (`major * 10 + minor`, see
    /// [`crate::project_language_version`]). Code-style rules whose fix needs a newer
    /// version (file-scoped namespaces need C# 10) do not run below it, like Roslyn's
    /// analyzers. `None` (folder workspaces, loose files): the latest version.
    pub language_version: Option<u16>,

    /// Diagnostic ids the owning project suppresses (`<NoWarn>`): `dotnet format style`
    /// does not fix them, whatever their configured severity.
    pub suppressed_diagnostics: Vec<String>,
    /// The accessibility the parts of each partial type of the owning project declare
    /// (qualified name with arities, as `csfmt_format::declared_partial_type_accessibilities`
    /// writes it, to its keywords). IDE0040's fix gives a partial type part without one the
    /// accessibility of the merged symbol. `None` when the project's files are not known.
    pub partial_type_accessibility: Option<std::sync::Arc<BTreeMap<String, String>>>,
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
            prefer_simple_using_statement: None,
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
            expression_bodied_local_functions: ExpressionBodyPreference::Preserve,

            naming: NamingConfig::default(),

            ide0055_severity: None,
            severities: BTreeMap::new(),
            style_values: BTreeMap::new(),
            import_ordering_configured: false,
            style_fix_threshold: Severity::Warning,
            fix_only_diagnostics: Vec::new(),
            fix_excluded_diagnostics: Vec::new(),
            generated_code: None,
            preprocessor_symbols: None,
            fixed_target_symbols: Vec::new(),
            rewritten_whitespace_newline: None,
            language_version: None,
            suppressed_diagnostics: Vec::new(),
            partial_type_accessibility: None,
        }
    }
}

impl FormatOptions {
    /// `true` when the project's C# version is at least `version` (`major * 10 + minor`).
    pub fn language_at_least(&self, version: u16) -> bool {
        self.language_version.is_none_or(|v| v >= version)
    }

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
    /// A rule is fixed only when its effective severity is at least the threshold, matching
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
            .chain(&self.suppressed_diagnostics)
            .any(|id| id.eq_ignore_ascii_case(rule_id))
        {
            return true;
        }
        let effective = self.effective_rule_severity(rule_id, option_key);
        if effective == Severity::None {
            return true;
        }
        effective < self.style_fix_threshold
    }

    /// The diagnostics `dotnet format` would fix in this document that csfmt does not:
    ///
    /// - Roslyn's C# code-style rules with a code fix ([`ROSLYN_RULES`]) outside `applied`,
    ///   whose effective severity reaches [`style_fix_threshold`](Self::style_fix_threshold)
    ///   and whose preference asks for the fix (`dotnet_style_coalesce_expression = false`
    ///   reports nothing);
    /// - with `analyzers` (`dotnet format` without a subcommand, `dotnet format analyzers`),
    ///   the other analyzers' diagnostics set at or above the threshold with
    ///   `dotnet_diagnostic.<ID>.severity`.
    ///
    /// `--diagnostics` and `--exclude-diagnostics` filter both. Ids are uppercase and sorted.
    pub fn unapplied_enabled_diagnostics(&self, applied: &[&str], analyzers: bool) -> Vec<String> {
        // IDE0055 is the whitespace formatter; csfmt removes unnecessary usings (IDE0005) and
        // reports naming violations (IDE1006) itself.
        const HANDLED: &[&str] = &["IDE0005", "IDE0055", "IDE1006"];
        let filtered_out = |id: &str| {
            (!self.fix_only_diagnostics.is_empty()
                && !self.fix_only_diagnostics.iter().any(|d| d.eq_ignore_ascii_case(id)))
                || self
                    .fix_excluded_diagnostics
                    .iter()
                    .chain(&self.suppressed_diagnostics)
                    .any(|d| d.eq_ignore_ascii_case(id))
        };
        let mut out: Vec<String> = ROSLYN_RULES
            .iter()
            .filter(|r| r.fixable && !applied.contains(&r.id) && !HANDLED.contains(&r.id))
            .filter(|r| !filtered_out(r.id))
            .filter(|r| self.roslyn_rule_enabled(r))
            .map(|r| r.id.to_string())
            .collect();
        if analyzers {
            for (key, sev) in &self.severities {
                if let Some(id) = key.strip_prefix("dotnet_diagnostic.").and_then(|k| k.strip_suffix(".severity"))
                    && !id.starts_with("ide")
                    && *sev != Severity::None
                    && *sev >= self.style_fix_threshold
                    && !filtered_out(id)
                {
                    out.push(id.to_ascii_uppercase());
                }
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// Whether a Roslyn rule reports at or above the threshold. A rule with options reports
    /// for an option whose value asks for the fix, at that option's severity: Roslyn's
    /// analyzers take the notification of the option that applies to each case
    /// (`csharp_style_var_for_built_in_types = true:error` leaves IDE0008 at the default
    /// `silent` of `csharp_style_var_elsewhere`).
    fn roslyn_rule_enabled(&self, rule: &RoslynRule) -> bool {
        let reaches = |sev: Severity| sev != Severity::None && sev >= self.style_fix_threshold;
        if rule.options.is_empty() {
            return reaches(self.roslyn_rule_severity(rule, None));
        }
        if rule.id == "IDE0073" {
            let template = self.style_values.get("file_header_template").is_some_and(|v| !v.is_empty());
            return template && reaches(self.roslyn_rule_severity(rule, None));
        }
        rule.options
            .iter()
            .any(|o| self.option_asks_for_fix(rule.id, o) && reaches(self.roslyn_rule_severity(rule, Some(o))))
    }

    /// A Roslyn rule's effective severity for one of its options: `dotnet_diagnostic.<ID>.
    /// severity`, else the option's `:severity` suffix, else the bulk settings of the rule's
    /// category and of every analyzer, else the default.
    fn roslyn_rule_severity(&self, rule: &RoslynRule, option: Option<&str>) -> Severity {
        if let Some(sev) = self.diagnostic_severity(rule.id) {
            return sev;
        }
        if let Some(sev) = option.and_then(|o| self.severity_for(o)) {
            return sev;
        }
        let category = format!("dotnet_analyzer_diagnostic.category-{}.severity", rule.category.to_ascii_lowercase());
        if let Some(sev) = self.severities.get(&category) {
            return *sev;
        }
        if let Some(sev) = self.severities.get("dotnet_analyzer_diagnostic.severity") {
            return *sev;
        }
        rule.default_severity
    }

    /// Whether option `option` of rule `id` asks for the rule's fix. Unset options take
    /// Roslyn's defaults.
    fn option_asks_for_fix(&self, id: &str, option: &str) -> bool {
        let value = self.style_values.get(option).map(|v| v.to_ascii_lowercase());
        let is = |default: &str, wanted: &str| value.as_deref().unwrap_or(default) == wanted;
        match id {
            // `this.` qualification: IDE0003 removes it (`false`, the default), IDE0009 adds it.
            "IDE0003" => is("false", "false"),
            "IDE0009" => is("false", "true"),
            // `var`: IDE0007 uses it (`true`), IDE0008 spells the type (`false`, the default).
            "IDE0007" => is("false", "true"),
            "IDE0008" => is("false", "false"),
            // Parentheses: IDE0047 removes them, IDE0048 adds them for clarity (the default).
            "IDE0047" => is("always_for_clarity", "never_if_unnecessary"),
            "IDE0048" => is("always_for_clarity", "always_for_clarity"),
            // The experimental blank-line rules report what their option disallows.
            id if id.starts_with("IDE200") => is("true", "false"),
            _ => value.as_deref() != Some("false"),
        }
    }

    /// Returns a copy where every unconfigured code-style preference takes Roslyn's
    /// default value, so a rule enabled only through `dotnet_diagnostic.<RULE>.severity`
    /// (or a category/global severity) behaves like it does in `dotnet format`.
    pub fn with_roslyn_style_defaults(&self) -> FormatOptions {
        let mut o = self.clone();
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
        fill(&mut o.prefer_simple_using_statement, true);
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
            (&mut o.expression_bodied_local_functions, ExpressionBodyPreference::False),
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

        // Formatting options are plain `Option2` values: Roslyn parses the whole raw value
        // (no `:severity` suffix), and a value it cannot parse yields the option's default
        // (or the parser's own fallback), overriding any earlier valid value (Roslyn merges
        // the raw strings first, later wins).
        if self.apply_formatting_property(&key, value.trim()) {
            self.severities.remove(&key);
            return;
        }

        if key.starts_with("dotnet_") || key.starts_with("csharp_") || key == "file_header_template" {
            if val.eq_ignore_ascii_case("unset") {
                self.style_values.remove(&key);
            } else {
                self.style_values.insert(key.clone(), val.to_string());
            }
        }
        let mut matched = true;
        match key.as_str() {
            // --- .NET Using Directives ---
            // Plain `Option2<bool>`s too (`GenerationOptions`), which the whitespace
            // formatter reads (`TokenBasedFormattingRule` separates using groups): the whole
            // value goes through `bool.TryParse`, the default otherwise.
            "dotnet_sort_system_directives_first" | "dotnet_separate_import_directive_groups" => {
                let (slot, default) = if key == "dotnet_sort_system_directives_first" {
                    (&mut self.sort_system_directives_first, true)
                } else {
                    (&mut self.separate_import_directive_groups, false)
                };
                *slot = parse_bool(value.trim()).unwrap_or(default);
                // csfmt's own switch for organizing imports in style mode.
                self.import_ordering_configured |= parse_bool(val).is_some();
                self.severities.remove(&key);
                return;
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
            "dotnet_style_prefer_compound_assignment" => {
                matched = assign_opt_bool(&mut self.prefer_compound_assignment, val);
            }
            "csharp_style_prefer_switch_expression" => {
                matched = assign_opt_bool(&mut self.prefer_switch_expression, val);
            }
            "csharp_prefer_simple_using_statement" => {
                matched = assign_opt_bool(&mut self.prefer_simple_using_statement, val);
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
            "csharp_style_expression_bodied_local_functions" => {
                if let Some(pref) = ExpressionBodyPreference::parse(val) {
                    self.expression_bodied_local_functions = pref;
                } else {
                    matched = false;
                }
            }

            // Options of rules csfmt does not apply: their severity still counts.
            _ => {}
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

impl FormatOptions {
    /// Applies a formatting option (an `Option2` Roslyn reads through its
    /// `EditorConfigValueSerializer`, or a property `dotnet format` reads itself) from its
    /// trimmed raw value. Returns `false` when `key` is not one of them.
    ///
    /// These options take no `:severity` suffix: Roslyn parses the whole value, so
    /// `csharp_preserve_single_line_statements = false:none` is not `false`. A value that
    /// does not parse gives what Roslyn gets on a parse failure: the option's default for
    /// booleans (`bool.TryParse`, case-insensitive) and sizes (`int.TryParse`), the
    /// serializer's fallback for the enum and list options. Roslyn merges the raw strings
    /// of every matching section first (the last one wins) and parses only the result, so
    /// an unparsable value also overrides an earlier valid one: it resets the field here.
    fn apply_formatting_property(&mut self, key: &str, raw: &str) -> bool {
        static DEFAULTS: LazyLock<FormatOptions> = LazyLock::new(FormatOptions::default);
        let d = &*DEFAULTS;
        let (slot, default) = match key {
            "csharp_new_line_before_else" => (&mut self.new_line_before_else, d.new_line_before_else),
            "csharp_new_line_before_catch" => (&mut self.new_line_before_catch, d.new_line_before_catch),
            "csharp_new_line_before_finally" => (&mut self.new_line_before_finally, d.new_line_before_finally),
            "csharp_new_line_before_members_in_object_initializers" => (&mut self.new_line_before_members_in_object_initializers, d.new_line_before_members_in_object_initializers),
            "csharp_new_line_before_members_in_anonymous_types" => (&mut self.new_line_before_members_in_anonymous_types, d.new_line_before_members_in_anonymous_types),
            "csharp_new_line_between_query_expression_clauses" => (&mut self.new_line_between_query_expression_clauses, d.new_line_between_query_expression_clauses),
            "csharp_preserve_single_line_blocks" => (&mut self.preserve_single_line_blocks, d.preserve_single_line_blocks),
            "csharp_preserve_single_line_statements" => (&mut self.preserve_single_line_statements, d.preserve_single_line_statements),
            "csharp_indent_block_contents" => (&mut self.indent_block_contents, d.indent_block_contents),
            "csharp_indent_braces" => (&mut self.indent_braces, d.indent_braces),
            "csharp_indent_case_contents" => (&mut self.indent_case_contents, d.indent_case_contents),
            "csharp_indent_case_contents_when_block" => (&mut self.indent_case_contents_when_block, d.indent_case_contents_when_block),
            "csharp_indent_switch_labels" => (&mut self.indent_switch_labels, d.indent_switch_labels),
            "csharp_space_after_cast" => (&mut self.space_after_cast, d.space_after_cast),
            "csharp_space_after_keywords_in_control_flow_statements" => (&mut self.space_after_keywords_in_control_flow_statements, d.space_after_keywords_in_control_flow_statements),
            "csharp_space_between_method_declaration_parameter_list_parentheses" => (&mut self.space_between_method_declaration_parameter_list_parentheses, d.space_between_method_declaration_parameter_list_parentheses),
            "csharp_space_between_method_declaration_empty_parameter_list_parentheses" => (&mut self.space_between_method_declaration_empty_parameter_list_parentheses, d.space_between_method_declaration_empty_parameter_list_parentheses),
            "csharp_space_between_method_declaration_name_and_open_parenthesis" => (&mut self.space_between_method_declaration_name_and_open_parenthesis, d.space_between_method_declaration_name_and_open_parenthesis),
            "csharp_space_between_method_call_parameter_list_parentheses" => (&mut self.space_between_method_call_parameter_list_parentheses, d.space_between_method_call_parameter_list_parentheses),
            "csharp_space_between_method_call_empty_parameter_list_parentheses" => (&mut self.space_between_method_call_empty_parameter_list_parentheses, d.space_between_method_call_empty_parameter_list_parentheses),
            "csharp_space_between_method_call_name_and_opening_parenthesis" => (&mut self.space_between_method_call_name_and_open_parenthesis, d.space_between_method_call_name_and_open_parenthesis),
            "csharp_space_before_colon_in_inheritance_clause" => (&mut self.space_before_colon_in_inheritance_clause, d.space_before_colon_in_inheritance_clause),
            "csharp_space_after_colon_in_inheritance_clause" => (&mut self.space_after_colon_in_inheritance_clause, d.space_after_colon_in_inheritance_clause),
            "csharp_space_between_square_brackets" => (&mut self.space_between_square_brackets, d.space_between_square_brackets),
            "csharp_space_before_open_square_brackets" => (&mut self.space_before_open_square_brackets, d.space_before_open_square_brackets),
            "csharp_space_between_empty_square_brackets" => (&mut self.space_between_empty_square_brackets, d.space_between_empty_square_brackets),
            "csharp_space_after_comma" => (&mut self.space_after_comma, d.space_after_comma),
            "csharp_space_before_comma" => (&mut self.space_before_comma, d.space_before_comma),
            "csharp_space_after_dot" => (&mut self.space_after_dot, d.space_after_dot),
            "csharp_space_before_dot" => (&mut self.space_before_dot, d.space_before_dot),
            "csharp_space_after_semicolon_in_for_statement" => (&mut self.space_after_semicolon_in_for_statement, d.space_after_semicolon_in_for_statement),
            "csharp_space_before_semicolon_in_for_statement" => (&mut self.space_before_semicolon_in_for_statement, d.space_before_semicolon_in_for_statement),
            "trim_trailing_whitespace" => (&mut self.trim_trailing_whitespace, d.trim_trailing_whitespace),
            _ => return self.apply_formatting_enum_property(key, raw, d),
        };
        *slot = parse_bool(raw).unwrap_or(default);
        true
    }

    fn apply_formatting_enum_property(&mut self, key: &str, raw: &str, d: &FormatOptions) -> bool {
        let lower = raw.to_ascii_lowercase();
        match key {
            // `AnalyzerConfig` lower-cases the values of the reserved EditorConfig keys.
            // `FormattingOptions2.UseTabs`: `tab` means tabs, anything else spaces.
            "indent_style" => {
                self.indent_style = if lower == "tab" {
                    IndentStyle::Tab
                } else {
                    IndentStyle::Space
                };
            }
            // `int.TryParse`; `tab` does not parse either (see `ROSLYN_INDENT_SIZE_FOR_TAB`).
            // Roslyn takes 0 and negative sizes too (and may then throw); csfmt keeps the
            // earlier value for those.
            "indent_size" => match parse_int(raw) {
                Some(n) if n > 0 => self.indent_size = n.unsigned_abs() as usize,
                Some(_) => {}
                None => self.indent_size = d.indent_size,
            },
            "tab_width" => match parse_int(raw) {
                Some(n) if n > 0 => self.tab_width = n.unsigned_abs() as usize,
                Some(_) => {}
                None => self.tab_width = d.tab_width,
            },
            "end_of_line" => {
                self.end_of_line = match lower.as_str() {
                    "lf" => EndOfLine::Lf,
                    "crlf" => EndOfLine::CrLf,
                    "cr" => EndOfLine::Cr,
                    // `dotnet format` treats any other value (`native`, typos, an empty value,
                    // and `unset` too: the key is set, `EndOfLineFormatter.TryGetEndOfLine`) as
                    // `Environment.NewLine` of the machine running the formatter.
                    _ if cfg!(windows) => EndOfLine::CrLf,
                    _ => EndOfLine::Lf,
                };
            }
            // `dotnet format`'s `CharsetFormatter.GetCharset`: an unknown value (`"utf-8-bom"`
            // in quotes, `utf-8-bom:none`, empty) is UTF-8 without BOM; only `unset` leaves
            // the file's encoding alone.
            "charset" => {
                self.charset = match lower.as_str() {
                    "utf-8-bom" => Charset::Utf8Bom,
                    "latin1" => Charset::Latin1,
                    "utf-16le" => Charset::Utf16Le,
                    "utf-16be" => Charset::Utf16Be,
                    "unset" => Charset::Preserve,
                    _ => Charset::Utf8,
                };
            }
            // `FinalNewlineFormatter`: no `bool.TryParse`-able value, no change.
            "insert_final_newline" => self.insert_final_newline = parse_bool(raw),
            // `GeneratedCodeUtilities`: `bool.TryParse`, otherwise detect from the file.
            "generated_code" => self.generated_code = parse_bool(raw),
            "max_line_length" => {
                if lower == "off" || lower == "unset" {
                    self.max_line_length = None;
                } else if let Some(n) = parse_int(raw)
                    && n > 0
                {
                    self.max_line_length = Some(n.unsigned_abs() as usize);
                }
            }
            "csharp_new_line_before_open_brace" => {
                self.new_line_before_open_brace = NewLineBeforeOpenBrace::parse(raw);
            }
            "csharp_space_between_parentheses" => {
                self.space_between_parentheses = ParenthesesSpacing::parse(raw);
            }
            // `ParseEditorConfigLabelPositioning`: case-sensitive, `no_change` otherwise.
            "csharp_indent_labels" => {
                self.indent_labels = match raw {
                    "flush_left" => LabelIndentation::FlushLeft,
                    "one_less_than_current" => LabelIndentation::OneLessThanCurrent,
                    _ => LabelIndentation::NoChange,
                };
            }
            // `ParseEditorConfigSpacingAroundBinaryOperator`: case-sensitive,
            // `before_and_after` otherwise.
            "csharp_space_around_binary_operators" => {
                self.space_around_binary_operators = match raw {
                    "none" => BinaryOperatorSpacing::None,
                    "ignore" => BinaryOperatorSpacing::Ignore,
                    _ => BinaryOperatorSpacing::BeforeAndAfter,
                };
            }
            // Only `ignore` (case-sensitive) ignores the spacing around declarations.
            "csharp_space_around_declaration_statements" => {
                self.space_around_declaration_statements = if raw == "ignore" {
                    DeclarationStatementSpacing::Ignore
                } else {
                    DeclarationStatementSpacing::False
                };
            }
            _ => return false,
        }
        true
    }
}

/// `int.TryParse` (32-bit, invariant culture): an optional sign and ASCII digits.
fn parse_int(value: &str) -> Option<i32> {
    value.parse::<i32>().ok()
}

/// The default severity of a Roslyn code-style rule ([`ROSLYN_RULES`]): `silent` for unknown
/// ids, which `dotnet format` never fixes at its default `warn` threshold.
pub fn default_rule_severity(rule_id: &str) -> Severity {
    ROSLYN_RULES
        .iter()
        .find(|r| r.id.eq_ignore_ascii_case(rule_id))
        .map_or(Severity::Silent, |r| r.default_severity)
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
