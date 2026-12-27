//! `.editorconfig` / `.globalconfig` parser, glob matcher, naming conventions,
//! hierarchical cached resolver, and `.sln`/`.slnx`/`.csproj` workspace discovery
//! for C# (`dotnet format` whitespace / IDE0055, `using` directives, syntactic style,
//! and naming rules).
//!
//! Deep module contract:
//! - `FormatOptions::default()` matches official Roslyn / Visual Studio defaults.
//! - `resolve_options(path, &fs)`, `resolve_options_with_sources(path, &fs)`, and
//!   `resolve_options_with_globals(path, global_configs, &fs)` walk parent directories
//!   up to `root = true` via the `ConfigFs` seam (disk in production, in-memory in tests).
//! - `EditorConfigCache` provides lock-striped thread-safe directory caching across
//!   thousands of files.
//! - `WorkspaceTarget::discover(path)` discovers `.sln`, `.slnx`, `.csproj`, and
//!   folder workspaces with zero external dependencies.
//! - Zero external dependencies and `#![forbid(unsafe_code)]` via workspace lints.

pub mod glob;
pub mod naming;
pub mod options;
mod package_sources;
pub mod project;
pub mod references;
pub mod roslyn_rules;
pub mod symbols;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

pub use glob::{GlobPattern, editorconfig_section_match, glob_match};
pub use naming::{
    Capitalization, NamingConfig, NamingRule, NamingStyle, NamingSymbolSpec, SymbolAccessibility,
    SymbolKind, SymbolModifier,
};
pub use options::{
    AccessibilityModifierPreference, BinaryOperatorSpacing, Charset, DEFAULT_MODIFIER_ORDER,
    DeclarationStatementSpacing, EndOfLine, ExpressionBodyPreference, FormatOptions, IndentStyle,
    LabelIndentation, NamespaceDeclarationPreference, NewLineBeforeOpenBrace, ParenthesesSpacing,
    PreferBraces, Severity, UsingDirectivePlacement, default_rule_severity,
    split_value_and_severity,
};
pub use project::{
    CompileItem, ProjectError, ProjectInfo, SlnProjectEntry, WorkspaceDiscovery, WorkspaceKind,
    WorkspaceTarget, find_directory_build_files, normalize_path, parse_csproj, parse_sln,
    parse_slnx, resolve_project_files,
};
pub use symbols::{
    LATEST_LANGUAGE_VERSION, LanguageVersion, PREVIEW_LANGUAGE_VERSION, project_language_version,
};
pub use roslyn_rules::{ROSLYN_RULES, RoslynRule};
pub use references::{
    ReferenceDiscovery, discover_dotnet_sdk_dlls, discover_project_references,
    discover_workspace_references, find_dotnet_sdk_root, is_managed_dll, parse_project_assets_json,
};

/// Parsed representation of a single `.editorconfig` or `.globalconfig` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorConfig {
    pub root: bool,
    pub is_global: bool,
    pub global_level: i32,
    pub global_properties: Vec<(String, String)>,
    pub sections: Vec<EditorConfigSection>,
}

/// A `[pattern]` section and its ordered key/value properties inside an `.editorconfig`
/// or `.globalconfig` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorConfigSection {
    pub pattern: String,
    pub properties: Vec<(String, String)>,
}

/// Roslyn's `AnalyzerConfig` section line, `^\s*\[(([^#;]|\\#|\\;)+)\]\s*([#;].*)?$`: the
/// pattern between `[` and the last `]` before an optional `#`/`;` comment. The pattern holds
/// no `#` or `;` unless escaped with `\`.
fn section_header(line: &str) -> Option<&str> {
    let rest = line.strip_prefix('[')?;
    let bytes = rest.as_bytes();
    // The first unescaped `#` or `;` starts the comment (or ends the line).
    let mut limit = bytes.len();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if matches!(bytes.get(i + 1), Some(b'#' | b';')) => i += 2,
            b'#' | b';' => {
                limit = i;
                break;
            }
            _ => i += 1,
        }
    }
    let head = rest[..limit].trim_end();
    let pattern = head.strip_suffix(']')?;
    (!pattern.is_empty()).then_some(pattern)
}

/// Roslyn's `AnalyzerConfig` property line, `^\s*([\w\.\-_]+)\s*[=:]\s*(.*?)\s*([#;].*)?$`: a
/// key of word characters, `.` and `-`, then `=` or `:`, then the value up to the first `#`
/// or `;` (a trailing comment), trimmed.
fn property_line(line: &str) -> Option<(&str, &str)> {
    let key_end = line
        .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '.' | '-')))
        .unwrap_or(line.len());
    let key = &line[..key_end];
    let rest = line[key_end..].trim_start();
    let rest = rest.strip_prefix(['=', ':'])?;
    if key.is_empty() {
        return None;
    }
    let value = rest.find(['#', ';']).map_or(rest, |end| &rest[..end]);
    Some((key, value.trim()))
}

impl EditorConfig {
    /// Parses the text contents of an `.editorconfig` or `.globalconfig` file
    /// according to the official EditorConfig / Roslyn AnalyzerConfig syntax.
    pub fn parse(content: &str) -> Self {
        let content = content.strip_prefix('\u{feff}').unwrap_or(content);
        let mut root = false;
        let mut is_global = false;
        let mut global_level = 0i32;
        let mut global_properties = Vec::new();
        let mut sections = Vec::new();
        let mut current_section: Option<EditorConfigSection> = None;

        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if let Some(pattern) = section_header(line) {
                if let Some(section) = current_section.take() {
                    sections.push(section);
                }
                current_section = Some(EditorConfigSection {
                    pattern: pattern.to_string(),
                    properties: Vec::new(),
                });
                continue;
            }
            if let Some((key, value)) = property_line(line) {
                if let Some(section) = current_section.as_mut() {
                    section.properties.push((key.to_string(), value.to_string()));
                } else if key.eq_ignore_ascii_case("root") {
                    if value.eq_ignore_ascii_case("true") {
                        root = true;
                    } else if value.eq_ignore_ascii_case("false") {
                        root = false;
                    }
                } else if key.eq_ignore_ascii_case("is_global") {
                    if value.eq_ignore_ascii_case("true") {
                        is_global = true;
                    } else if value.eq_ignore_ascii_case("false") {
                        is_global = false;
                    }
                } else if key.eq_ignore_ascii_case("global_level") {
                    if let Ok(level) = value.parse::<i32>() {
                        global_level = level;
                    }
                } else {
                    global_properties.push((key.to_string(), value.to_string()));
                }
            }
        }

        if let Some(section) = current_section {
            sections.push(section);
        }

        Self {
            root,
            is_global,
            global_level,
            global_properties,
            sections,
        }
    }
}

/// Seam for reading `.editorconfig` files without coupling to disk I/O.
pub trait ConfigFs {
    fn read_to_string(&self, path: &Path) -> Option<String>;
}

/// Production disk adapter for `ConfigFs`.
#[derive(Debug, Default)]
pub struct DiskConfigFs;

impl ConfigFs for DiskConfigFs {
    fn read_to_string(&self, path: &Path) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }
}

/// In-memory adapter for unit tests.
#[derive(Debug, Default)]
pub struct MemoryConfigFs {
    files: HashMap<PathBuf, String>,
}

impl MemoryConfigFs {
    pub fn insert(&mut self, path: impl Into<PathBuf>, content: impl Into<String>) {
        self.files.insert(path.into(), content.into());
    }
}

impl ConfigFs for MemoryConfigFs {
    fn read_to_string(&self, path: &Path) -> Option<String> {
        self.files.get(path).cloned()
    }
}

/// Resolved formatting options along with the ordered list of `.globalconfig`
/// and `.editorconfig` file paths applied (lowest precedence first).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedConfig {
    pub options: FormatOptions,
    pub sources: Vec<PathBuf>,
}

/// Resolves effective [`FormatOptions`] for `file_path` by walking ancestor directories
/// up to `root = true` and applying matching sections from root down to nearest file.
pub fn resolve_options(file_path: &Path, fs: &impl ConfigFs) -> FormatOptions {
    resolve_options_with_sources(file_path, fs).options
}

/// Resolves effective [`FormatOptions`] and returns the ordered list of `.editorconfig`
/// files applied (from root-most ancestor down to nearest directory).
pub fn resolve_options_with_sources(file_path: &Path, fs: &impl ConfigFs) -> ResolvedConfig {
    resolve_options_with_globals_and_sources(file_path, &[], fs)
}

/// Resolves effective [`FormatOptions`] for `file_path`, applying `.globalconfig`
/// files (`is_global = true`, ordered by `global_level` ascending) first and then
/// hierarchical `.editorconfig` files (which take precedence over `.globalconfig`).
pub fn resolve_options_with_globals(
    file_path: &Path,
    global_configs: &[PathBuf],
    fs: &impl ConfigFs,
) -> FormatOptions {
    resolve_options_with_globals_and_sources(file_path, global_configs, fs).options
}

/// Resolves effective [`FormatOptions`] with `.globalconfig` support and returns
/// the ordered list of all config files applied.
pub fn resolve_options_with_globals_and_sources(
    file_path: &Path,
    global_configs: &[PathBuf],
    fs: &impl ConfigFs,
) -> ResolvedConfig {
    let mut parsed_globals: Vec<(PathBuf, EditorConfig)> = Vec::new();
    for path in global_configs {
        if let Some(content) = fs.read_to_string(path) {
            let parsed = EditorConfig::parse(&content);
            if parsed.is_global {
                parsed_globals.push((path.clone(), parsed));
            }
        }
    }
    let mut chain: Vec<(PathBuf, PathBuf, EditorConfig)> = Vec::new();
    let mut dir = file_path.parent();

    while let Some(current_dir) = dir {
        let candidate = current_dir.join(".editorconfig");
        if let Some(content) = fs.read_to_string(&candidate) {
            let parsed = EditorConfig::parse(&content);
            // Roslyn reads `is_global` from any analyzer config: such an `.editorconfig`
            // is a global config, not a section-matched one.
            if parsed.is_global {
                parsed_globals.push((candidate, parsed));
                dir = current_dir.parent();
                continue;
            }
            let is_root = parsed.root;
            chain.push((current_dir.to_path_buf(), candidate, parsed));
            if is_root {
                break;
            }
        }
        dir = current_dir.parent();
    }
    parsed_globals.sort_by_key(|(_, cfg)| cfg.global_level);

    let mut options = FormatOptions::default();
    let mut sources = Vec::with_capacity(parsed_globals.len() + chain.len());
    let mut indent_size_is_tab = false;

    for (global_path, config) in &parsed_globals {
        sources.push(global_path.clone());
        apply_global_config(
            file_path,
            global_path,
            config,
            &mut options,
            &mut indent_size_is_tab,
        );
    }

    for (config_dir, config_path, config) in chain.into_iter().rev() {
        sources.push(config_path);
        apply_editorconfig(
            file_path,
            &config_dir,
            &config,
            &mut options,
            &mut indent_size_is_tab,
        );
    }

    if indent_size_is_tab {
        options.indent_size = ROSLYN_INDENT_SIZE_FOR_TAB;
        options.indent_size_is_tab = true;
    }

    ResolvedConfig { options, sources }
}

/// Thread-safe directory cache for parsed `.editorconfig` and `.globalconfig` files.
///
/// Allows callers (such as `csfmt-cli` formatting thousands of files in parallel)
/// to resolve options without re-reading or re-parsing `.editorconfig` files for
/// every source file.
#[derive(Debug, Default)]
pub struct EditorConfigCache {
    dir_configs: RwLock<HashMap<PathBuf, Option<Arc<EditorConfig>>>>,
    global_configs: RwLock<HashMap<PathBuf, Option<Arc<EditorConfig>>>>,
}

impl EditorConfigCache {
    /// Creates an empty [`EditorConfigCache`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of cached directory entries (including negative cache hits).
    pub fn len(&self) -> usize {
        self.dir_configs
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    /// Returns `true` if no directories have been cached yet.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Clears all cached `.editorconfig` and `.globalconfig` entries.
    pub fn clear(&self) {
        self.dir_configs
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.global_configs
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Removes a single directory from the `.editorconfig` cache.
    pub fn invalidate_dir(&self, dir: &Path) {
        self.dir_configs
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(dir);
    }

    /// Fetches (or loads and caches) the `.editorconfig` directly inside `dir`.
    pub fn get_dir_config(&self, dir: &Path, fs: &impl ConfigFs) -> Option<Arc<EditorConfig>> {
        {
            let guard = self.dir_configs.read().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.get(dir) {
                return entry.clone();
            }
        }

        let candidate = dir.join(".editorconfig");
        let parsed = fs
            .read_to_string(&candidate)
            .map(|content| Arc::new(EditorConfig::parse(&content)));

        let mut guard = self.dir_configs.write().unwrap_or_else(|e| e.into_inner());
        guard.insert(dir.to_path_buf(), parsed.clone());
        parsed
    }

    /// Fetches (or loads and caches) a `.globalconfig` file at `path`.
    pub fn get_global_config(&self, path: &Path, fs: &impl ConfigFs) -> Option<Arc<EditorConfig>> {
        {
            let guard = self
                .global_configs
                .read()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.get(path) {
                return entry.clone();
            }
        }

        let parsed = fs
            .read_to_string(path)
            .map(|content| Arc::new(EditorConfig::parse(&content)));

        let mut guard = self
            .global_configs
            .write()
            .unwrap_or_else(|e| e.into_inner());
        guard.insert(path.to_path_buf(), parsed.clone());
        parsed
    }

    /// Resolves effective [`FormatOptions`] for `file_path` using the cache.
    pub fn resolve_options(&self, file_path: &Path, fs: &impl ConfigFs) -> FormatOptions {
        self.resolve_options_with_sources(file_path, fs).options
    }

    /// Resolves effective [`FormatOptions`] and applied config sources using the cache.
    pub fn resolve_options_with_sources(
        &self,
        file_path: &Path,
        fs: &impl ConfigFs,
    ) -> ResolvedConfig {
        self.resolve_options_with_globals_and_sources(file_path, &[], fs)
    }

    /// Resolves effective [`FormatOptions`] with `.globalconfig` support using the cache.
    pub fn resolve_options_with_globals(
        &self,
        file_path: &Path,
        global_configs: &[PathBuf],
        fs: &impl ConfigFs,
    ) -> FormatOptions {
        self.resolve_options_with_globals_and_sources(file_path, global_configs, fs)
            .options
    }

    /// Resolves effective [`FormatOptions`] and sources with `.globalconfig` support using the cache.
    pub fn resolve_options_with_globals_and_sources(
        &self,
        file_path: &Path,
        global_configs: &[PathBuf],
        fs: &impl ConfigFs,
    ) -> ResolvedConfig {
        let mut parsed_globals: Vec<(PathBuf, Arc<EditorConfig>)> = Vec::new();
        for path in global_configs {
            if let Some(cfg) = self.get_global_config(path, fs)
                && cfg.is_global
            {
                parsed_globals.push((path.clone(), cfg));
            }
        }
        let mut chain: Vec<(PathBuf, PathBuf, Arc<EditorConfig>)> = Vec::new();
        let mut dir = file_path.parent();
        while let Some(current_dir) = dir {
            if let Some(cfg) = self.get_dir_config(current_dir, fs) {
                // An `.editorconfig` with `is_global = true` is a global config to Roslyn.
                if cfg.is_global {
                    parsed_globals.push((current_dir.join(".editorconfig"), cfg));
                    dir = current_dir.parent();
                    continue;
                }
                let is_root = cfg.root;
                chain.push((
                    current_dir.to_path_buf(),
                    current_dir.join(".editorconfig"),
                    cfg,
                ));
                if is_root {
                    break;
                }
            }
            dir = current_dir.parent();
        }
        parsed_globals.sort_by_key(|(_, cfg)| cfg.global_level);

        let mut options = FormatOptions::default();
        let mut sources = Vec::with_capacity(parsed_globals.len() + chain.len());
        let mut indent_size_is_tab = false;

        for (global_path, config) in &parsed_globals {
            sources.push(global_path.clone());
            apply_global_config(
                file_path,
                global_path,
                config,
                &mut options,
                &mut indent_size_is_tab,
            );
        }

        for (config_dir, config_path, config) in chain.into_iter().rev() {
            sources.push(config_path);
            apply_editorconfig(
                file_path,
                &config_dir,
                &config,
                &mut options,
                &mut indent_size_is_tab,
            );
        }

        if indent_size_is_tab {
            options.indent_size = ROSLYN_INDENT_SIZE_FOR_TAB;
            options.indent_size_is_tab = true;
        }

        ResolvedConfig { options, sources }
    }
}

/// Indentation size Roslyn (and therefore `dotnet format`) uses for `indent_size = tab`.
///
/// The EditorConfig spec says `tab` means "use `tab_width`", but Roslyn cannot parse the
/// value and falls back to its default of 4 columns on every platform (with `tab_width = 2`
/// that yields two tabs per level). `csfmt` matches `dotnet format` byte-for-byte here.
pub const ROSLYN_INDENT_SIZE_FOR_TAB: usize = 4;

fn apply_property_tracked(
    key: &str,
    value: &str,
    options: &mut FormatOptions,
    indent_size_is_tab: &mut bool,
) {
    if key.trim().eq_ignore_ascii_case("indent_size") {
        // The last `indent_size` wins, whatever its value (no `:severity` suffix).
        *indent_size_is_tab = value.trim().eq_ignore_ascii_case("tab");
    }
    options.apply_property(key, value);
}

fn apply_editorconfig(
    file_path: &Path,
    config_dir: &Path,
    config: &EditorConfig,
    options: &mut FormatOptions,
    indent_size_is_tab: &mut bool,
) {
    let rel = file_path
        .strip_prefix(config_dir)
        .unwrap_or(file_path)
        .to_string_lossy()
        .replace('\\', "/");
    for section in &config.sections {
        if editorconfig_section_match(&section.pattern, &rel) {
            for (k, v) in &section.properties {
                apply_property_tracked(k, v, options, indent_size_is_tab);
            }
        }
    }
}

fn apply_global_config(
    file_path: &Path,
    global_path: &Path,
    config: &EditorConfig,
    options: &mut FormatOptions,
    indent_size_is_tab: &mut bool,
) {
    for (k, v) in &config.global_properties {
        apply_property_tracked(k, v, options, indent_size_is_tab);
    }

    let full_norm = file_path.to_string_lossy().replace('\\', "/");
    let rel_norm = global_path
        .parent()
        .and_then(|dir| file_path.strip_prefix(dir).ok())
        .map(|p| p.to_string_lossy().replace('\\', "/"));

    for section in &config.sections {
        let pat_norm = section.pattern.replace('\\', "/");
        let matches = pat_norm == full_norm
            || glob_match(&pat_norm, &full_norm)
            || rel_norm
                .as_deref()
                .is_some_and(|rel| pat_norm == rel || glob_match(&pat_norm, rel));
        if matches {
            for (k, v) in &section.properties {
                apply_property_tracked(k, v, options, indent_size_is_tab);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // =========================================================================
    // 1. EditorConfig Glob Matching Tests
    // =========================================================================

    #[test]
    fn glob_single_star_does_not_cross_slash() {
        assert!(glob_match("*.cs", "Program.cs"));
        assert!(glob_match("*.cs", "src/Program.cs"));
        assert!(glob_match("*.cs", "a/b/c/Program.cs"));
        assert!(!glob_match("*.cs", "Program.csx"));
        assert!(!glob_match("*.cs", "Program.cs/extra"));

        assert!(glob_match("src/*.cs", "src/Program.cs"));
        assert!(!glob_match("src/*.cs", "src/sub/Program.cs"));
        assert!(!glob_match("src/*.cs", "other/src/Program.cs"));
    }

    #[test]
    fn glob_double_star_matches_across_directories() {
        assert!(glob_match("**", "Program.cs"));
        assert!(glob_match("**", "a/b/c/Program.cs"));

        assert!(glob_match("**/*.cs", "Program.cs"));
        assert!(glob_match("**/*.cs", "a/Program.cs"));
        assert!(glob_match("**/*.cs", "a/b/c/Program.cs"));

        assert!(glob_match("src/**/*.cs", "src/Program.cs"));
        assert!(glob_match("src/**/*.cs", "src/a/Program.cs"));
        assert!(glob_match("src/**/*.cs", "src/a/b/Program.cs"));
        assert!(!glob_match("src/**/*.cs", "src2/Program.cs"));
        assert!(!glob_match("src/**/*.cs", "other/src/Program.cs"));

        // Ensure `**/b.cs` does NOT falsely match `xb.cs`!
        assert!(glob_match("**/b.cs", "b.cs"));
        assert!(glob_match("**/b.cs", "a/b.cs"));
        assert!(!glob_match("**/b.cs", "xb.cs"));
        assert!(!glob_match("a/**/b.cs", "a/xb.cs"));
        assert!(glob_match("a/**/b.cs", "a/b.cs"));
        assert!(glob_match("a/**/b.cs", "a/x/y/b.cs"));

        // `**` embedded inside a segment without `/`
        assert!(glob_match("foo**bar.cs", "foobar.cs"));
        assert!(glob_match("foo**bar.cs", "foo/mid/bar.cs"));
        assert!(glob_match("foo**bar.cs", "dir/foo/mid/bar.cs"));
    }

    #[test]
    fn glob_question_mark_matches_single_non_slash_char() {
        assert!(glob_match("a?c.cs", "abc.cs"));
        assert!(glob_match("a?c.cs", "dir/a1c.cs"));
        assert!(!glob_match("a?c.cs", "ac.cs"));
        assert!(!glob_match("a?c.cs", "abbc.cs"));
        assert!(!glob_match("a?c.cs", "a/c.cs"));
    }

    #[test]
    fn glob_char_classes_and_ranges() {
        assert!(glob_match("[abc].cs", "a.cs"));
        assert!(glob_match("[abc].cs", "b.cs"));
        assert!(glob_match("[abc].cs", "sub/c.cs"));
        assert!(!glob_match("[abc].cs", "d.cs"));
        assert!(!glob_match("[abc].cs", "ab.cs"));

        assert!(glob_match("[a-z][0-9].cs", "m7.cs"));
        assert!(!glob_match("[a-z][0-9].cs", "M7.cs"));
        assert!(!glob_match("[a-z][0-9].cs", "mA.cs"));

        // Literal `-` at start/end and escaped `\-`, `\]`
        assert!(glob_match("[-a].cs", "-.cs"));
        assert!(glob_match("[-a].cs", "a.cs"));
        assert!(glob_match("[a-].cs", "-.cs"));
        assert!(glob_match("[a\\-z].cs", "-.cs"));
        assert!(!glob_match("[a\\-z].cs", "m.cs"));
        assert!(glob_match("[\\]a].cs", "].cs"));

        // Unclosed `[` is treated literally
        assert!(glob_match("[abc.cs", "[abc.cs"));
        assert!(!glob_match("[abc.cs", "a.cs"));
    }

    #[test]
    fn glob_negated_char_classes_never_match_slash() {
        assert!(glob_match("[!0-9].cs", "a.cs"));
        assert!(glob_match("[!0-9].cs", "_.cs"));
        assert!(!glob_match("[!0-9].cs", "5.cs"));
        assert!(!glob_match("a[!b]c.cs", "a/c.cs"));
        assert!(glob_match("a[!b]c.cs", "axc.cs"));
        assert!(!glob_match("a[!b]c.cs", "abc.cs"));
    }

    #[test]
    fn glob_brace_alternatives_and_nesting() {
        assert!(glob_match("*.{cs,csx}", "Program.cs"));
        assert!(glob_match("*.{cs,csx}", "dir/Script.csx"));
        assert!(!glob_match("*.{cs,csx}", "Module.vb"));

        // Nested braces
        assert!(glob_match("{a,{b,c}}.cs", "a.cs"));
        assert!(glob_match("{a,{b,c}}.cs", "b.cs"));
        assert!(glob_match("{a,{b,c}}.cs", "c.cs"));
        assert!(!glob_match("{a,{b,c}}.cs", "d.cs"));

        // Empty alternative
        assert!(glob_match("File{,.g,.designer}.cs", "File.cs"));
        assert!(glob_match("File{,.g,.designer}.cs", "File.g.cs"));
        assert!(glob_match("File{,.g,.designer}.cs", "File.designer.cs"));

        // Braces with directory prefix
        assert!(glob_match("{src,tests}/**/*.{cs,csx}", "src/A.cs"));
        assert!(glob_match("{src,tests}/**/*.{cs,csx}", "tests/sub/B.csx"));
        assert!(!glob_match("{src,tests}/**/*.{cs,csx}", "docs/A.cs"));

        // A brace group without comma or range is still a choice, as in Roslyn (orleans uses
        // `[*.{received,verified}.{cs}]`); an empty group matches the empty string.
        assert!(glob_match("{single}.cs", "single.cs"));
        assert!(!glob_match("{single}.cs", "{single}.cs"));
        assert!(glob_match("*.{received,verified}.{cs}", "a/X.verified.cs"));
        assert!(glob_match("*.c{}s", "a.cs"));
        assert!(glob_match("*.{c}s", "a.cs"));
        assert!(glob_match("*.{{cs}}", "a.cs"));
        assert!(glob_match("*.{c{s}}", "a.cs"));

        // Unclosed brace is literal
        assert!(glob_match("{a,b.cs", "{a,b.cs"));
    }

    #[test]
    fn glob_numeric_ranges_positive_and_negative() {
        assert!(glob_match("file{1..12}.cs", "file1.cs"));
        assert!(glob_match("file{1..12}.cs", "file7.cs"));
        assert!(glob_match("file{1..12}.cs", "file12.cs"));
        assert!(!glob_match("file{1..12}.cs", "file0.cs"));
        assert!(!glob_match("file{1..12}.cs", "file13.cs"));
        assert!(!glob_match("file{1..12}.cs", "file01.cs"));
        assert!(!glob_match("file{1..12}.cs", "file-1.cs"));

        // Negative ranges
        assert!(glob_match("n{-3..3}.cs", "n-3.cs"));
        assert!(glob_match("n{-3..3}.cs", "n0.cs"));
        assert!(glob_match("n{-3..3}.cs", "n3.cs"));
        assert!(!glob_match("n{-3..3}.cs", "n-4.cs"));
        assert!(!glob_match("n{-3..3}.cs", "n4.cs"));
        assert!(!glob_match("n{-3..3}.cs", "n-0.cs"));
        assert!(!glob_match("n{-3..3}.cs", "n+1.cs"));

        assert!(glob_match("neg{-10..-5}.cs", "neg-10.cs"));
        assert!(glob_match("neg{-10..-5}.cs", "neg-7.cs"));
        assert!(glob_match("neg{-10..-5}.cs", "neg-5.cs"));
        assert!(!glob_match("neg{-10..-5}.cs", "neg-4.cs"));
        assert!(!glob_match("neg{-10..-5}.cs", "neg5.cs"));

        // Backtracking across ambiguous digit boundaries: `10` in 1..12 + trailing `0`
        assert!(glob_match("x{1..12}0.cs", "x100.cs"));
        assert!(glob_match("x{1..12}0.cs", "x10.cs"));
        assert!(!glob_match("x{1..12}0.cs", "x130.cs"));
    }

    #[test]
    fn glob_backslash_escapes() {
        assert!(glob_match("\\*foo.cs", "*foo.cs"));
        assert!(!glob_match("\\*foo.cs", "barfoo.cs"));

        assert!(glob_match("\\?foo.cs", "?foo.cs"));
        assert!(!glob_match("\\?foo.cs", "afoo.cs"));

        assert!(glob_match("\\[a\\].cs", "[a].cs"));
        assert!(!glob_match("\\[a\\].cs", "a.cs"));

        assert!(glob_match("\\{a,b\\}.cs", "{a,b}.cs"));
        assert!(!glob_match("\\{a,b\\}.cs", "a.cs"));

        assert!(glob_match("a{b\\,c,d}.cs", "ab,c.cs"));
        assert!(glob_match("a{b\\,c,d}.cs", "ad.cs"));
        assert!(!glob_match("a{b\\,c,d}.cs", "ab.cs"));
    }

    #[test]
    fn glob_leading_slash_anchors_to_editorconfig_dir() {
        assert!(glob_match("/Program.cs", "Program.cs"));
        assert!(!glob_match("/Program.cs", "src/Program.cs"));

        assert!(glob_match("/*.cs", "Program.cs"));
        assert!(!glob_match("/*.cs", "src/Program.cs"));

        assert!(glob_match("/src/*.cs", "src/Program.cs"));
        assert!(!glob_match("/src/*.cs", "a/src/Program.cs"));
    }

    #[test]
    fn glob_pathological_stars_do_not_hang() {
        let pattern = "a*a*a*a*a*a*a*a*a*a*a*a*b";
        let input = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaac";
        assert!(!glob_match(pattern, input));
    }

    // =========================================================================
    // 2. Roslyn Defaults & Core Helper Tests
    // =========================================================================

    #[test]
    fn default_options_match_official_roslyn_defaults() {
        let opts = FormatOptions::default();

        // Core
        assert_eq!(opts.indent_style, IndentStyle::Space);
        assert_eq!(opts.indent_size, 4);
        assert_eq!(opts.tab_width, 4);
        assert_eq!(opts.end_of_line, EndOfLine::Preserve);
        assert_eq!(opts.charset, Charset::Preserve);
        assert!(!opts.trim_trailing_whitespace);
        assert_eq!(opts.insert_final_newline, None);
        assert_eq!(opts.max_line_length, None);

        // New lines
        assert_eq!(
            opts.new_line_before_open_brace,
            NewLineBeforeOpenBrace::all()
        );
        assert!(opts.new_line_before_else);
        assert!(opts.new_line_before_catch);
        assert!(opts.new_line_before_finally);
        assert!(opts.new_line_before_members_in_object_initializers);
        assert!(opts.new_line_before_members_in_anonymous_types);
        assert!(opts.new_line_between_query_expression_clauses);
        assert!(opts.preserve_single_line_blocks);
        assert!(opts.preserve_single_line_statements);

        // Indentation
        assert!(opts.indent_block_contents);
        assert!(!opts.indent_braces);
        assert!(opts.indent_case_contents);
        assert!(opts.indent_case_contents_when_block);
        assert!(opts.indent_switch_labels);
        assert_eq!(opts.indent_labels, LabelIndentation::OneLessThanCurrent);

        // Spacing
        assert!(!opts.space_after_cast);
        assert!(opts.space_after_keywords_in_control_flow_statements);
        assert!(!opts.space_between_method_declaration_parameter_list_parentheses);
        assert!(!opts.space_between_method_declaration_empty_parameter_list_parentheses);
        assert!(!opts.space_between_method_declaration_name_and_open_parenthesis);
        assert!(!opts.space_between_method_call_parameter_list_parentheses);
        assert!(!opts.space_between_method_call_empty_parameter_list_parentheses);
        assert!(!opts.space_between_method_call_name_and_open_parenthesis);
        assert_eq!(opts.space_between_parentheses, ParenthesesSpacing::default());
        assert!(opts.space_before_colon_in_inheritance_clause);
        assert!(opts.space_after_colon_in_inheritance_clause);
        assert_eq!(
            opts.space_around_binary_operators,
            BinaryOperatorSpacing::BeforeAndAfter
        );
        assert!(!opts.space_between_square_brackets);
        assert!(!opts.space_before_open_square_brackets);
        assert!(!opts.space_between_empty_square_brackets);
        assert!(opts.space_after_comma);
        assert!(!opts.space_before_comma);
        assert!(!opts.space_after_dot);
        assert!(!opts.space_before_dot);
        assert!(opts.space_after_semicolon_in_for_statement);
        assert!(!opts.space_before_semicolon_in_for_statement);
        assert_eq!(
            opts.space_around_declaration_statements,
            DeclarationStatementSpacing::False
        );

        // Usings
        assert!(opts.sort_system_directives_first);
        assert!(!opts.separate_import_directive_groups);

        // Style defaults
        assert_eq!(opts.prefer_braces, PreferBraces::True);
        assert_eq!(
            opts.namespace_declarations,
            NamespaceDeclarationPreference::Preserve
        );
        assert_eq!(
            opts.using_directive_placement,
            UsingDirectivePlacement::Preserve
        );
        assert_eq!(
            opts.preferred_modifier_order,
            DEFAULT_MODIFIER_ORDER
                .iter()
                .map(|s| (*s).to_string())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            opts.require_accessibility_modifiers,
            AccessibilityModifierPreference::Preserve
        );
        assert_eq!(
            opts.expression_bodied_methods,
            ExpressionBodyPreference::Preserve
        );
        assert_eq!(
            opts.expression_bodied_properties,
            ExpressionBodyPreference::Preserve
        );
        assert_eq!(
            opts.expression_bodied_accessors,
            ExpressionBodyPreference::Preserve
        );
        assert_eq!(opts.ide0055_severity, None);
    }

    #[test]
    fn indent_unit_returns_tabs_or_spaces() {
        let mut opts = FormatOptions::default();
        assert_eq!(opts.indent_unit(), "    ");

        opts.indent_size = 2;
        assert_eq!(opts.indent_unit(), "  ");

        // Tab style: `indent_size` columns rendered with `tab_width`-wide tabs.
        opts.indent_style = IndentStyle::Tab;
        opts.indent_size = 4;
        assert_eq!(opts.indent_unit(), "\t");
        opts.tab_width = 2;
        assert_eq!(opts.indent_unit(), "\t\t");
        opts.indent_size = 2;
        opts.tab_width = 4;
        assert_eq!(opts.indent_unit(), "  ");
    }

    #[test]
    fn indent_size_tab_matches_roslyn_default() {
        // Roslyn cannot parse `indent_size = tab` and falls back to 4 columns.
        let mut opts = FormatOptions::default();
        opts.apply_property("tab_width", "2");
        opts.apply_property("indent_size", "tab");
        assert_eq!(opts.indent_size, ROSLYN_INDENT_SIZE_FOR_TAB);
        assert!(opts.indent_size_is_tab);
        assert_eq!(opts.indent_unit(), "    ");
    }

    #[test]
    fn max_line_length_supports_number_and_off() {
        let mut opts = FormatOptions::default();
        assert_eq!(opts.max_line_length, None);

        opts.apply_property("max_line_length", "120");
        assert_eq!(opts.max_line_length, Some(120));

        opts.apply_property("max_line_length", "off");
        assert_eq!(opts.max_line_length, None);

        opts.apply_property("max_line_length", "100");
        opts.apply_property("max_line_length", "unset");
        assert_eq!(opts.max_line_length, None);

        // Zero or invalid values are ignored
        opts.apply_property("max_line_length", "80");
        opts.apply_property("max_line_length", "0");
        opts.apply_property("max_line_length", "invalid");
        assert_eq!(opts.max_line_length, Some(80));
    }

    // =========================================================================
    // 3. Severity & Syntactic Style Options Tests
    // =========================================================================

    #[test]
    fn severity_parsing_handles_all_levels_and_aliases() {
        assert_eq!(Severity::parse("none"), Some(Severity::None));
        assert_eq!(Severity::parse("silent"), Some(Severity::Silent));
        assert_eq!(Severity::parse("refactoring"), Some(Severity::Silent));
        assert_eq!(Severity::parse("suggestion"), Some(Severity::Suggestion));
        assert_eq!(Severity::parse("warning"), Some(Severity::Warning));
        assert_eq!(Severity::parse("ERROR"), Some(Severity::Error));
        assert_eq!(Severity::parse("unknown"), None);

        assert_eq!(
            split_value_and_severity("true:warning"),
            ("true", Some(Severity::Warning))
        );
        assert_eq!(
            split_value_and_severity("file_scoped : error"),
            ("file_scoped", Some(Severity::Error))
        );
        assert_eq!(
            split_value_and_severity("when_multiline:none"),
            ("when_multiline", Some(Severity::None))
        );
        assert_eq!(split_value_and_severity("true"), ("true", None));
    }

    #[test]
    fn parses_dotnet_diagnostic_ide0055_severity_and_generic_diagnostics() {
        let mut opts = FormatOptions::default();
        opts.apply_property("dotnet_diagnostic.IDE0055.severity", "warning");
        assert_eq!(opts.ide0055_severity, Some(Severity::Warning));
        assert_eq!(opts.diagnostic_severity("IDE0055"), Some(Severity::Warning));
        assert_eq!(opts.diagnostic_severity("ide0055"), Some(Severity::Warning));

        opts.apply_property("dotnet_diagnostic.ide0055.severity", "error");
        assert_eq!(opts.ide0055_severity, Some(Severity::Error));

        opts.apply_property("dotnet_diagnostic.IDE0011.severity", "suggestion");
        assert_eq!(
            opts.diagnostic_severity("IDE0011"),
            Some(Severity::Suggestion)
        );

        opts.apply_property("dotnet_diagnostic.IDE0055.severity", "none");
        assert_eq!(opts.ide0055_severity, Some(Severity::None));

        opts.apply_property("dotnet_diagnostic.IDE0055.severity", "default");
        assert_eq!(opts.ide0055_severity, None);
    }

    #[test]
    fn parses_all_syntactic_style_options_with_severities() {
        let mut fs = MemoryConfigFs::default();
        fs.insert(
            "/repo/.editorconfig",
            r#"
root = true

[*.cs]
csharp_prefer_braces = when_multiline:warning
csharp_style_namespace_declarations = file_scoped:error
csharp_using_directive_placement = inside_namespace:suggestion
csharp_preferred_modifier_order = public, private, static, readonly, async:silent
dotnet_style_require_accessibility_modifiers = for_non_interface_members:warning
csharp_style_expression_bodied_methods = when_on_single_line:none
csharp_style_expression_bodied_properties = true:suggestion
csharp_style_expression_bodied_accessors = false:error
dotnet_diagnostic.IDE0055.severity = warning
max_line_length = 100
"#,
        );

        let opts = resolve_options(Path::new("/repo/Program.cs"), &fs);

        assert_eq!(opts.prefer_braces, PreferBraces::WhenMultiline);
        assert_eq!(
            opts.severity_for("csharp_prefer_braces"),
            Some(Severity::Warning)
        );

        assert_eq!(
            opts.namespace_declarations,
            NamespaceDeclarationPreference::FileScoped
        );
        assert_eq!(
            opts.severity_for("csharp_style_namespace_declarations"),
            Some(Severity::Error)
        );

        assert_eq!(
            opts.using_directive_placement,
            UsingDirectivePlacement::InsideNamespace
        );
        assert_eq!(
            opts.severity_for("csharp_using_directive_placement"),
            Some(Severity::Suggestion)
        );

        assert_eq!(
            opts.preferred_modifier_order,
            vec!["public", "private", "static", "readonly", "async"]
        );
        assert_eq!(
            opts.severity_for("csharp_preferred_modifier_order"),
            Some(Severity::Silent)
        );

        assert_eq!(
            opts.require_accessibility_modifiers,
            AccessibilityModifierPreference::ForNonInterfaceMembers
        );
        assert_eq!(
            opts.severity_for("dotnet_style_require_accessibility_modifiers"),
            Some(Severity::Warning)
        );

        assert_eq!(
            opts.expression_bodied_methods,
            ExpressionBodyPreference::WhenOnSingleLine
        );
        assert_eq!(
            opts.severity_for("csharp_style_expression_bodied_methods"),
            Some(Severity::None)
        );

        assert_eq!(
            opts.expression_bodied_properties,
            ExpressionBodyPreference::True
        );
        assert_eq!(
            opts.severity_for("csharp_style_expression_bodied_properties"),
            Some(Severity::Suggestion)
        );

        assert_eq!(
            opts.expression_bodied_accessors,
            ExpressionBodyPreference::False
        );
        assert_eq!(
            opts.severity_for("csharp_style_expression_bodied_accessors"),
            Some(Severity::Error)
        );

        assert_eq!(opts.ide0055_severity, Some(Severity::Warning));
        assert_eq!(opts.max_line_length, Some(100));
    }

    #[test]
    fn parses_accessibility_and_namespace_and_using_variants() {
        let mut opts = FormatOptions::default();

        opts.apply_property("dotnet_style_require_accessibility_modifiers", "never");
        assert_eq!(
            opts.require_accessibility_modifiers,
            AccessibilityModifierPreference::Never
        );
        opts.apply_property("dotnet_style_require_accessibility_modifiers", "always");
        assert_eq!(
            opts.require_accessibility_modifiers,
            AccessibilityModifierPreference::Always
        );
        opts.apply_property(
            "dotnet_style_require_accessibility_modifiers",
            "omit_if_default",
        );
        assert_eq!(
            opts.require_accessibility_modifiers,
            AccessibilityModifierPreference::OmitIfDefault
        );

        opts.apply_property("csharp_style_namespace_declarations", "block_scoped");
        assert_eq!(
            opts.namespace_declarations,
            NamespaceDeclarationPreference::BlockScoped
        );

        opts.apply_property("csharp_using_directive_placement", "outside_namespace");
        assert_eq!(
            opts.using_directive_placement,
            UsingDirectivePlacement::OutsideNamespace
        );

        opts.apply_property("csharp_prefer_braces", "false:none");
        assert_eq!(opts.prefer_braces, PreferBraces::False);
        assert_eq!(
            opts.severity_for("csharp_prefer_braces"),
            Some(Severity::None)
        );
    }

    // =========================================================================
    // 4. Hierarchy, Precedence, Parser & Sources Tests
    // =========================================================================

    #[test]
    fn resolves_hierarchical_editorconfig_up_to_root_and_reports_sources() {
        let mut fs = MemoryConfigFs::default();
        fs.insert("/outside/.editorconfig", "[*.cs]\nindent_size = 8\n");
        fs.insert(
            "/repo/.editorconfig",
            r#"
root = true

[*]
end_of_line = lf
insert_final_newline = true

[*.{cs,csx}]
indent_style = space
indent_size = 4
csharp_new_line_before_open_brace = methods, types
csharp_space_after_cast = true
"#,
        );
        fs.insert(
            "/repo/src/.editorconfig",
            "[*.cs]\nindent_size = 2\ncsharp_new_line_before_else = false\n",
        );

        let resolved = resolve_options_with_sources(Path::new("/repo/src/Program.cs"), &fs);
        assert_eq!(
            resolved.sources,
            vec![
                PathBuf::from("/repo/.editorconfig"),
                PathBuf::from("/repo/src/.editorconfig"),
            ]
        );

        let opts = resolved.options;
        assert_eq!(opts.indent_style, IndentStyle::Space);
        assert_eq!(opts.indent_size, 2);
        assert_eq!(opts.end_of_line, EndOfLine::Lf);
        assert_eq!(opts.insert_final_newline, Some(true));
        assert!(opts.new_line_before_open_brace.methods);
        assert!(opts.new_line_before_open_brace.types);
        assert!(!opts.new_line_before_open_brace.control_blocks);
        assert!(!opts.new_line_before_else);
        assert!(opts.space_after_cast);
    }

    #[test]
    fn multi_level_inheritance_stops_at_nearest_root_true() {
        let mut fs = MemoryConfigFs::default();
        fs.insert("/a/.editorconfig", "[*.cs]\ntab_width = 8\nindent_size = 8\n");
        fs.insert(
            "/a/b/.editorconfig",
            "root = true\n[*.cs]\nindent_size = 4\nend_of_line = lf\n",
        );
        fs.insert(
            "/a/b/c/.editorconfig",
            "[*.cs]\nend_of_line = crlf\ncharset = utf-8-bom\n",
        );
        fs.insert(
            "/a/b/c/d/.editorconfig",
            "[*.cs]\nindent_style = tab\n",
        );

        let resolved = resolve_options_with_sources(Path::new("/a/b/c/d/App.cs"), &fs);
        assert_eq!(
            resolved.sources,
            vec![
                PathBuf::from("/a/b/.editorconfig"),
                PathBuf::from("/a/b/c/.editorconfig"),
                PathBuf::from("/a/b/c/d/.editorconfig"),
            ]
        );

        // `/a/.editorconfig` was NOT loaded due to `root = true` in `/a/b/.editorconfig`.
        assert_eq!(resolved.options.tab_width, 4);
        assert_eq!(resolved.options.indent_size, 4);
        assert_eq!(resolved.options.end_of_line, EndOfLine::CrLf);
        assert_eq!(resolved.options.charset, Charset::Utf8Bom);
        assert_eq!(resolved.options.indent_style, IndentStyle::Tab);
        assert_eq!(resolved.options.indent_unit(), "\t");
    }

    #[test]
    fn later_sections_override_earlier_sections_in_same_file() {
        let mut fs = MemoryConfigFs::default();
        fs.insert(
            "/repo/.editorconfig",
            r#"
root = true

[*]
indent_size = 4
end_of_line = lf
csharp_prefer_braces = true:warning

[*.cs]
indent_size = 2
csharp_prefer_braces = when_multiline:suggestion

[src/Generated/*.cs]
indent_size = 8
csharp_prefer_braces = false:none
"#,
        );

        let regular = resolve_options(Path::new("/repo/src/Program.cs"), &fs);
        assert_eq!(regular.indent_size, 2);
        assert_eq!(regular.end_of_line, EndOfLine::Lf);
        assert_eq!(regular.prefer_braces, PreferBraces::WhenMultiline);
        assert_eq!(
            regular.severity_for("csharp_prefer_braces"),
            Some(Severity::Suggestion)
        );

        let generated = resolve_options(Path::new("/repo/src/Generated/Model.cs"), &fs);
        assert_eq!(generated.indent_size, 8);
        assert_eq!(generated.prefer_braces, PreferBraces::False);
        assert_eq!(
            generated.severity_for("csharp_prefer_braces"),
            Some(Severity::None)
        );
    }

    #[test]
    fn parser_handles_utf8_bom_comments_and_ignores_root_inside_sections() {
        let content = "\u{feff}# Top comment\n; Semicolon comment\nroot = true\n\n[*.cs]\nroot = false\nindent_size = 2\n";
        let parsed = EditorConfig::parse(content);
        assert!(parsed.root);
        assert_eq!(parsed.sections.len(), 1);
        assert_eq!(parsed.sections[0].pattern, "*.cs");
        assert_eq!(
            parsed.sections[0].properties,
            vec![
                ("root".to_string(), "false".to_string()),
                ("indent_size".to_string(), "2".to_string()),
            ]
        );
    }

    #[test]
    fn parser_strips_trailing_comments_and_accepts_colon_like_roslyn() {
        // Roslyn's AnalyzerConfig grammar (checked with dotnet format): a value ends at the
        // first `#` or `;`, `:` separates like `=`, a section header may be followed by a
        // comment, and lines that match neither (a key with a space, a `#` in a pattern)
        // are ignored.
        let content = "[*.cs] # C# files\n\
            csharp_new_line_before_members_in_object_initializers = false # does not work\n\
            csharp_new_line_before_open_brace = types, methods;x\n\
            indent_size: 2\n\
            indent size = 8\n\
            [*.c#]\n\
            tab_width = 3\n\
            [*.\\#x]  ; escaped\n";
        let parsed = EditorConfig::parse(content);
        assert_eq!(parsed.sections.len(), 2);
        assert_eq!(parsed.sections[0].pattern, "*.cs");
        assert_eq!(
            parsed.sections[0].properties,
            vec![
                (
                    "csharp_new_line_before_members_in_object_initializers".to_string(),
                    "false".to_string()
                ),
                ("csharp_new_line_before_open_brace".to_string(), "types, methods".to_string()),
                ("indent_size".to_string(), "2".to_string()),
                ("tab_width".to_string(), "3".to_string()),
            ]
        );
        assert_eq!(parsed.sections[1].pattern, "*.\\#x");
    }

    #[test]
    fn child_config_can_unset_parent_properties_and_reset_severity() {
        let mut fs = MemoryConfigFs::default();
        fs.insert(
            "/repo/.editorconfig",
            r#"
root = true
[*.cs]
end_of_line = crlf
max_line_length = 120
csharp_prefer_braces = true:error
csharp_style_namespace_declarations = file_scoped:warning
"#,
        );
        fs.insert(
            "/repo/sub/.editorconfig",
            r#"
[*.cs]
end_of_line = unset
max_line_length = off
csharp_prefer_braces = when_multiline
csharp_style_namespace_declarations = unset
"#,
        );

        let opts = resolve_options(Path::new("/repo/sub/Test.cs"), &fs);
        // (`end_of_line = unset` is no reset for dotnet format: an unknown value, the
        // platform newline.)
        let platform = if cfg!(windows) { EndOfLine::CrLf } else { EndOfLine::Lf };
        assert_eq!(opts.end_of_line, platform);
        assert_eq!(opts.max_line_length, None);
        assert_eq!(opts.prefer_braces, PreferBraces::WhenMultiline);
        assert_eq!(opts.severity_for("csharp_prefer_braces"), None);
        assert_eq!(
            opts.namespace_declarations,
            NamespaceDeclarationPreference::Preserve
        );
        assert_eq!(
            opts.severity_for("csharp_style_namespace_declarations"),
            None
        );
    }

    #[test]
    fn parses_parentheses_spacing_and_all_brace_newline_flags() {
        let mut opts = FormatOptions::default();

        opts.apply_property(
            "csharp_space_between_parentheses",
            "expressions, type_casts, control_flow_statements",
        );
        assert!(opts.space_between_parentheses.expressions);
        assert!(opts.space_between_parentheses.type_casts);
        assert!(opts.space_between_parentheses.control_flow_statements);

        opts.apply_property("csharp_space_between_parentheses", "false");
        assert_eq!(opts.space_between_parentheses, ParenthesesSpacing::default());

        opts.apply_property("csharp_new_line_before_open_brace", "none");
        assert_eq!(
            opts.new_line_before_open_brace,
            NewLineBeforeOpenBrace::none()
        );

        opts.apply_property(
            "csharp_new_line_before_open_brace",
            "accessors, lambdas, local_functions, object_collection_array_initializers",
        );
        assert!(opts.new_line_before_open_brace.accessors);
        assert!(opts.new_line_before_open_brace.lambdas);
        assert!(opts.new_line_before_open_brace.local_functions);
        assert!(
            opts.new_line_before_open_brace
                .object_collection_array_initializers
        );
        assert!(!opts.new_line_before_open_brace.methods);
    }

    #[test]
    fn resolves_numeric_range_and_char_class_sections_in_editorconfig() {
        let mut fs = MemoryConfigFs::default();
        fs.insert(
            "/repo/.editorconfig",
            r#"
root = true

[Shard{1..10}.cs]
indent_size = 2

[Shard[!0-9].cs]
indent_size = 6
"#,
        );

        let shard5 = resolve_options(Path::new("/repo/src/Shard5.cs"), &fs);
        assert_eq!(shard5.indent_size, 2);

        let shard11 = resolve_options(Path::new("/repo/src/Shard11.cs"), &fs);
        assert_eq!(shard11.indent_size, 4);

        let shard_a = resolve_options(Path::new("/repo/src/ShardA.cs"), &fs);
        assert_eq!(shard_a.indent_size, 6);
    }

    // =========================================================================
    // 5. Additional Style Options & Historical Roslyn Aliases
    // =========================================================================

    #[test]
    fn parses_additional_dotnet_format_style_options_and_aliases() {
        let mut fs = MemoryConfigFs::default();
        fs.insert(
            "/repo/.editorconfig",
            r#"
root = true

[*.cs]
trim_trailing_whitespace = true
csharp_style_var_when_type_is_apparent = true:suggestion
csharp_style_var_for_built_in_types = false:warning
csharp_style_var_elsewhere = true:none
csharp_style_inlined_variable_declaration = true:suggestion
csharp_style_throw_expression = true:error
csharp_style_conditional_delegate_call = false:silent
csharp_style_expression_bodied_constructors = true:warning
csharp_style_expression_bodied_operators = when_on_single_line:suggestion
csharp_style_expression_bodied_indexers = false:error
csharp_space_between_method_call_name_and_opening_parenthesis = true
"#,
        );

        let opts = resolve_options(Path::new("/repo/App.cs"), &fs);
        assert!(opts.trim_trailing_whitespace);
        assert_eq!(opts.style_values.get("csharp_style_var_when_type_is_apparent").map(String::as_str), Some("true"));
        assert_eq!(
            opts.severity_for("csharp_style_var_when_type_is_apparent"),
            Some(Severity::Suggestion)
        );
        assert_eq!(opts.style_values.get("csharp_style_var_for_built_in_types").map(String::as_str), Some("false"));
        assert_eq!(
            opts.severity_for("csharp_style_var_for_built_in_types"),
            Some(Severity::Warning)
        );
        assert_eq!(opts.style_values.get("csharp_style_var_elsewhere").map(String::as_str), Some("true"));
        assert_eq!(
            opts.severity_for("csharp_style_var_elsewhere"),
            Some(Severity::None)
        );
        assert_eq!(opts.style_values.get("csharp_style_inlined_variable_declaration").map(String::as_str), Some("true"));
        assert_eq!(opts.style_values.get("csharp_style_throw_expression").map(String::as_str), Some("true"));
        assert_eq!(
            opts.severity_for("csharp_style_throw_expression"),
            Some(Severity::Error)
        );
        assert_eq!(opts.style_values.get("csharp_style_conditional_delegate_call").map(String::as_str), Some("false"));
        assert_eq!(
            opts.severity_for("csharp_style_conditional_delegate_call"),
            Some(Severity::Silent)
        );
        assert_eq!(
            opts.expression_bodied_constructors,
            ExpressionBodyPreference::True
        );
        assert_eq!(
            opts.expression_bodied_operators,
            ExpressionBodyPreference::WhenOnSingleLine
        );
        assert_eq!(
            opts.expression_bodied_indexers,
            ExpressionBodyPreference::False
        );
        assert!(opts.space_between_method_call_name_and_open_parenthesis);

        // Verify `unset` resets `trim_trailing_whitespace` to `false` and `Option<bool>` to `None`.
        let mut reset = opts;
        reset.apply_property("trim_trailing_whitespace", "unset");
        reset.apply_property("csharp_style_var_when_type_is_apparent", "unset");
        assert!(!reset.trim_trailing_whitespace);
        assert_eq!(reset.style_values.get("csharp_style_var_when_type_is_apparent").map(String::as_str), None);
        assert_eq!(
            reset.severity_for("csharp_style_var_when_type_is_apparent"),
            None
        );
    }

    // =========================================================================
    // 6. Naming Rules (`dotnet_naming_rule.*`) Tests
    // =========================================================================

    #[test]
    fn parses_and_resolves_dotnet_naming_rules_including_polly_rule() {
        let mut fs = MemoryConfigFs::default();
        fs.insert(
            "/repo/.editorconfig",
            r#"
root = true

[*.cs]
# Polly's real static field naming rule
dotnet_naming_rule.static_fields_should_have_prefix.severity = warning
dotnet_naming_rule.static_fields_should_have_prefix.symbols  = static_fields
dotnet_naming_rule.static_fields_should_have_prefix.style    = static_prefix_style
dotnet_naming_symbols.static_fields.applicable_kinds   = field
dotnet_naming_symbols.static_fields.required_modifiers = static
dotnet_naming_symbols.static_fields.applicable_accessibilities = private, internal, private_protected
dotnet_naming_style.static_prefix_style.required_prefix =
dotnet_naming_style.static_prefix_style.capitalization = pascal_case

# Interfaces must start with I
dotnet_naming_rule.interface_should_be_begins_with_i.severity = error
dotnet_naming_rule.interface_should_be_begins_with_i.symbols = interface_symbols
dotnet_naming_rule.interface_should_be_begins_with_i.style = begins_with_i
dotnet_naming_symbols.interface_symbols.applicable_kinds = interface
dotnet_naming_symbols.interface_symbols.applicable_accessibilities = *
dotnet_naming_style.begins_with_i.required_prefix = I
dotnet_naming_style.begins_with_i.capitalization = pascal_case

# Async methods must end with Async
dotnet_naming_rule.async_methods_end_in_async.severity = suggestion
dotnet_naming_rule.async_methods_end_in_async.symbols = async_methods
dotnet_naming_rule.async_methods_end_in_async.style = end_in_async
dotnet_naming_symbols.async_methods.applicable_kinds = method, local_function
dotnet_naming_symbols.async_methods.applicable_accessibilities = public, internal, private, protected, protected_internal, private_protected, local
dotnet_naming_symbols.async_methods.required_modifiers = async
dotnet_naming_style.end_in_async.required_suffix = Async
dotnet_naming_style.end_in_async.capitalization = pascal_case
"#,
        );

        let opts = resolve_options(Path::new("/repo/src/Policy.cs"), &fs);
        let rules = opts.naming_rules();
        assert_eq!(rules.len(), 3);

        // Rule 1: Polly static fields
        let r0 = &rules[0];
        assert_eq!(r0.name, "static_fields_should_have_prefix");
        assert_eq!(r0.severity, Severity::Warning);
        assert_eq!(r0.symbols.applicable_kinds, vec![SymbolKind::Field]);
        assert_eq!(
            r0.symbols.applicable_accessibilities,
            vec![
                SymbolAccessibility::Private,
                SymbolAccessibility::Internal,
                SymbolAccessibility::PrivateProtected,
            ]
        );
        assert_eq!(r0.symbols.required_modifiers, vec![SymbolModifier::Static]);
        assert_eq!(r0.style.required_prefix, "");
        assert_eq!(r0.style.capitalization, Capitalization::PascalCase);
        assert!(r0.symbols.matches_symbol(
            SymbolKind::Field,
            SymbolAccessibility::Private,
            &[SymbolModifier::Static, SymbolModifier::ReadOnly]
        ));
        assert!(!r0.symbols.matches_symbol(
            SymbolKind::Field,
            SymbolAccessibility::Public,
            &[SymbolModifier::Static]
        ));
        assert!(!r0.symbols.matches_symbol(
            SymbolKind::Field,
            SymbolAccessibility::Private,
            &[SymbolModifier::ReadOnly]
        ));
        assert!(r0.style.matches("DefaultTimeout"));
        assert!(!r0.style.matches("_defaultTimeout"));
        assert!(!r0.style.matches("defaultTimeout"));
        assert_eq!(r0.style.suggest("_defaultTimeout"), "DefaultTimeout");
        assert_eq!(r0.style.suggest("default_timeout"), "DefaultTimeout");

        // Rule 2: Interfaces
        let r1 = &rules[1];
        assert_eq!(r1.severity, Severity::Error);
        assert!(r1.style.matches("IPolicy"));
        assert!(!r1.style.matches("Policy"));
        assert!(!r1.style.matches("InternalPolicy"));
        assert_eq!(r1.style.suggest("Policy"), "IPolicy");
        assert_eq!(r1.style.suggest("InternalPolicy"), "IInternalPolicy");
        assert_eq!(r1.style.suggest("IPolicy"), "IPolicy");

        // Rule 3: Async methods
        let r2 = &rules[2];
        assert_eq!(r2.severity, Severity::Suggestion);
        assert!(r2.style.matches("ExecuteAsync"));
        assert!(!r2.style.matches("Execute"));
        assert_eq!(r2.style.suggest("Execute"), "ExecuteAsync");
        assert_eq!(r2.style.suggest("execute_data_async"), "ExecuteDataAsync");
    }

    #[test]
    fn naming_style_matches_and_suggest_all_capitalizations_and_separators() {
        let camel_private = NamingStyle {
            name: "private_field".to_string(),
            capitalization: Capitalization::CamelCase,
            required_prefix: "_".to_string(),
            required_suffix: String::new(),
            word_separator: String::new(),
        };
        assert!(camel_private.matches("_myField"));
        assert!(!camel_private.matches("myField"));
        assert!(!camel_private.matches("_MyField"));
        assert!(!camel_private.matches("__myField"));
        assert_eq!(camel_private.suggest("MyField"), "_myField");
        assert_eq!(camel_private.suggest("_MyField"), "_myField");
        assert_eq!(camel_private.suggest("MY_FIELD"), "_myField");
        assert_eq!(camel_private.suggest("HTTPServer"), "_httpServer");

        let all_upper_const = NamingStyle {
            name: "const_upper".to_string(),
            capitalization: Capitalization::AllUpper,
            required_prefix: String::new(),
            required_suffix: String::new(),
            word_separator: "_".to_string(),
        };
        assert!(all_upper_const.matches("MAX_RETRY_COUNT"));
        assert!(!all_upper_const.matches("MaxRetryCount"));
        assert!(!all_upper_const.matches("_MAX"));
        assert_eq!(all_upper_const.suggest("maxRetryCount"), "MAX_RETRY_COUNT");
        assert_eq!(all_upper_const.suggest("MaxRetryCount"), "MAX_RETRY_COUNT");

        let all_lower_snake = NamingStyle {
            name: "snake_lower".to_string(),
            capitalization: Capitalization::AllLower,
            required_prefix: String::new(),
            required_suffix: String::new(),
            word_separator: "_".to_string(),
        };
        assert!(all_lower_snake.matches("local_value"));
        assert!(!all_lower_snake.matches("localValue"));
        assert_eq!(all_lower_snake.suggest("LocalValue"), "local_value");

        let first_upper = NamingStyle {
            name: "first_upper".to_string(),
            capitalization: Capitalization::FirstWordUpper,
            required_prefix: String::new(),
            required_suffix: String::new(),
            word_separator: "_".to_string(),
        };
        assert!(first_upper.matches("First_word_only"));
        assert!(!first_upper.matches("First_Word_Only"));
        assert_eq!(first_upper.suggest("firstWordOnly"), "First_word_only");
    }

    #[test]
    fn naming_symbols_parse_all_documented_kinds_accessibilities_and_modifiers() {
        for (raw, expected) in [
            ("class", SymbolKind::Class),
            ("struct", SymbolKind::Struct),
            ("interface", SymbolKind::Interface),
            ("enum", SymbolKind::Enum),
            ("property", SymbolKind::Property),
            ("method", SymbolKind::Method),
            ("field", SymbolKind::Field),
            ("event", SymbolKind::Event),
            ("delegate", SymbolKind::Delegate),
            ("parameter", SymbolKind::Parameter),
            ("type_parameter", SymbolKind::TypeParameter),
            ("local", SymbolKind::Local),
            ("local_function", SymbolKind::LocalFunction),
            ("*", SymbolKind::All),
        ] {
            assert_eq!(SymbolKind::parse(raw), Some(expected));
        }

        for (raw, expected) in [
            ("public", SymbolAccessibility::Public),
            ("internal", SymbolAccessibility::Internal),
            ("private", SymbolAccessibility::Private),
            ("protected", SymbolAccessibility::Protected),
            ("protected_internal", SymbolAccessibility::ProtectedInternal),
            ("private_protected", SymbolAccessibility::PrivateProtected),
            ("local", SymbolAccessibility::Local),
            ("*", SymbolAccessibility::All),
        ] {
            assert_eq!(SymbolAccessibility::parse(raw), Some(expected));
        }

        for (raw, expected) in [
            ("abstract", SymbolModifier::Abstract),
            ("async", SymbolModifier::Async),
            ("const", SymbolModifier::Const),
            ("readonly", SymbolModifier::ReadOnly),
            ("static", SymbolModifier::Static),
            ("*", SymbolModifier::All),
        ] {
            assert_eq!(SymbolModifier::parse(raw), Some(expected));
        }
    }

    // =========================================================================
    // 7. `.globalconfig` Support Tests
    // =========================================================================

    #[test]
    fn resolves_globalconfig_with_levels_sections_and_editorconfig_precedence() {
        let mut fs = MemoryConfigFs::default();
        fs.insert(
            "/repo/low.globalconfig",
            r#"
is_global = true
global_level = -10
indent_size = 2
dotnet_diagnostic.CA1000.severity = error
dotnet_diagnostic.IDE0055.severity = warning
csharp_style_var_elsewhere = true:suggestion
"#,
        );
        fs.insert(
            "/repo/high.globalconfig",
            r#"
is_global = true
global_level = 5
dotnet_diagnostic.CA1000.severity = warning

[/repo/src/Special.cs]
indent_size = 8
"#,
        );
        fs.insert(
            "/repo/ignored.globalconfig",
            "indent_size = 16\n", // missing `is_global = true`
        );
        fs.insert(
            "/repo/.editorconfig",
            r#"
root = true

[*.cs]
dotnet_diagnostic.IDE0055.severity = error
"#,
        );

        let globals = vec![
            PathBuf::from("/repo/high.globalconfig"),
            PathBuf::from("/repo/ignored.globalconfig"),
            PathBuf::from("/repo/low.globalconfig"),
        ];

        let normal =
            resolve_options_with_globals_and_sources(Path::new("/repo/src/Program.cs"), &globals, &fs);
        assert_eq!(
            normal.sources,
            vec![
                PathBuf::from("/repo/low.globalconfig"),
                PathBuf::from("/repo/high.globalconfig"),
                PathBuf::from("/repo/.editorconfig"),
            ]
        );
        // `low.globalconfig` set `indent_size = 2`, `.editorconfig` did not override it.
        assert_eq!(normal.options.indent_size, 2);
        // `high.globalconfig` (level 5) overrode `low.globalconfig` (level -10) for CA1000.
        assert_eq!(
            normal.options.diagnostic_severity("CA1000"),
            Some(Severity::Warning)
        );
        // `.editorconfig` overrode `.globalconfig` for IDE0055.
        assert_eq!(normal.options.ide0055_severity, Some(Severity::Error));
        assert_eq!(normal.options.style_values.get("csharp_style_var_elsewhere").map(String::as_str), Some("true"));

        let special =
            resolve_options_with_globals(Path::new("/repo/src/Special.cs"), &globals, &fs);
        assert_eq!(special.indent_size, 8);
    }

    // =========================================================================
    // 8. Thread-Safe `EditorConfigCache` Tests
    // =========================================================================

    #[test]
    fn editorconfig_cache_avoids_rereading_and_supports_multithreaded_access() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingFs {
            inner: MemoryConfigFs,
            reads: AtomicUsize,
        }

        impl ConfigFs for CountingFs {
            fn read_to_string(&self, path: &Path) -> Option<String> {
                self.reads.fetch_add(1, Ordering::SeqCst);
                self.inner.read_to_string(path)
            }
        }

        let mut inner = MemoryConfigFs::default();
        inner.insert(
            "/repo/.editorconfig",
            "root = true\n[*.cs]\nindent_size = 2\nend_of_line = lf\n",
        );
        inner.insert(
            "/repo/global.globalconfig",
            "is_global = true\ndotnet_diagnostic.CA1000.severity = warning\n",
        );

        let fs = CountingFs {
            inner,
            reads: AtomicUsize::new(0),
        };
        let cache = EditorConfigCache::new();
        let globals = vec![PathBuf::from("/repo/global.globalconfig")];

        // First file populates cache for `/repo/src/sub`, `/repo/src`, `/repo` (stops at root=true)
        // plus `/repo/global.globalconfig` = 4 reads total.
        let opts1 = cache.resolve_options_with_globals(
            Path::new("/repo/src/sub/File1.cs"),
            &globals,
            &fs,
        );
        assert_eq!(opts1.indent_size, 2);
        assert_eq!(opts1.diagnostic_severity("CA1000"), Some(Severity::Warning));
        let reads_after_first = fs.reads.load(Ordering::SeqCst);
        assert_eq!(reads_after_first, 4);
        assert_eq!(cache.len(), 3);

        // Resolving 100 more files in parallel across threads should cause 0 additional reads!
        std::thread::scope(|s| {
            for t in 0..4 {
                let cache_ref = &cache;
                let fs_ref = &fs;
                let globals_ref = &globals;
                s.spawn(move || {
                    for i in 0..25 {
                        let p = PathBuf::from(format!("/repo/src/sub/File_{t}_{i}.cs"));
                        let resolved = cache_ref.resolve_options_with_globals(&p, globals_ref, fs_ref);
                        assert_eq!(resolved.indent_size, 2);
                        assert_eq!(resolved.end_of_line, EndOfLine::Lf);
                    }
                });
            }
        });
        assert_eq!(fs.reads.load(Ordering::SeqCst), reads_after_first);

        // Invalidating a directory forces a re-read of that directory.
        cache.invalidate_dir(Path::new("/repo"));
        let _ = cache.resolve_options(Path::new("/repo/src/sub/File1.cs"), &fs);
        assert_eq!(fs.reads.load(Ordering::SeqCst), reads_after_first + 1);

        cache.clear();
        assert!(cache.is_empty());
    }

    // =========================================================================
    // 9. `.sln`, `.slnx`, `.csproj` & Folder Discovery Tests
    // =========================================================================

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "csfmt_config_test_{}_{}",
                std::process::id(),
                label
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp test dir");
            Self(dir)
        }

        fn write(&self, rel: &str, content: &str) -> PathBuf {
            let path = self.0.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("create parent dirs");
            }
            std::fs::write(&path, content).expect("write test file");
            path
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parses_sln_filters_solution_folders_and_normalizes_separators() {
        let sln = r#"
Microsoft Visual Studio Solution File, Format Version 12.00
Project("{2150E333-8FDC-42A3-9474-1A3956D46DE8}") = "Solution Items", "Solution Items", "{11111111-1111-1111-1111-111111111111}"
EndProject
Project("{9A19103F-16F7-4668-BE54-9A1E7A4F7556}") = "Core", "src\Core\Core.csproj", "{22222222-2222-2222-2222-222222222222}"
EndProject
Project("{FAE04EC0-301F-11D3-BF4B-00C04F79EFBC}") = "Tests", "test\Core.Tests\Core.Tests.csproj", "{33333333-3333-3333-3333-333333333333}"
EndProject
Project("{F184B08F-C81C-45F6-A57F-5ABD9991F28F}") = "LegacyVb", "vb\Legacy.vbproj", "{44444444-4444-4444-4444-444444444444}"
EndProject
"#;

        let entries = parse_sln(sln);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "Core");
        assert_eq!(entries[0].relative_path, "src/Core/Core.csproj");
        assert_eq!(entries[1].name, "Tests");
        assert_eq!(entries[1].relative_path, "test/Core.Tests/Core.Tests.csproj");
    }

    #[test]
    fn parses_slnx_xml_and_skips_comments() {
        let slnx = r#"
<Solution>
  <!-- <Project Path="ignored/Ignored.csproj" /> -->
  <Folder Name="/src/">
    <Project Path="src\App\App.csproj" />
    <File Path=".editorconfig" />
  </Folder>
  <Project Path="tests/App.Tests/App.Tests.csproj" />
</Solution>
"#;
        let projects = parse_slnx(slnx).expect("parse slnx");
        assert_eq!(
            projects,
            vec!["src/App/App.csproj", "tests/App.Tests/App.Tests.csproj"]
        );
    }

    #[test]
    fn no_warn_ids_are_read_per_build() {
        // MimeKit's UnitTests.csproj has IDE0063 in `<NoWarn>`: the compilation suppresses
        // it, so `dotnet format style` does not fix it even at `warning` in `.editorconfig`.
        let tmp = TempDirGuard::new("no_warn");
        tmp.write(
            "Directory.Build.props",
            "<Project><PropertyGroup><NoWarn>$(NoWarn);CS1591</NoWarn></PropertyGroup></Project>",
        );
        tmp.write("A.cs", "class A {}");
        tmp.write(
            "App.csproj",
            "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><TargetFramework>net10.0</TargetFramework><NoWarn>$(NoWarn);1701;IDE0063,ide0011</NoWarn></PropertyGroup></Project>",
        );
        let discovery = WorkspaceTarget::discover(&tmp.0.join("App.csproj")).expect("discover");
        let build = &discovery.projects[0].builds[0];
        assert_eq!(build.no_warn, ["CS1591", "CS1701", "IDE0063", "IDE0011"]);
    }

    #[test]
    fn imports_through_this_file_directory_resolve_for_relative_workspace_paths() {
        // MiniProfiler: `samples/Directory.Build.props` imports
        // `$(MSBuildThisFileDirectory)..\Directory.Build.props`, which sets `LangVersion`
        // and `DefineConstants`. Given as a relative path (`csfmt style MiniProfiler.sln`),
        // the import was joined to `samples/` twice and missed.
        // A directory under the current one, so the path is relative without `..`.
        let rel_root = PathBuf::from(format!("csfmt_config_test_{}_relative_imports", std::process::id()));
        let _ = std::fs::remove_dir_all(&rel_root);
        let tmp = TempDirGuard(std::env::current_dir().expect("cwd").join(&rel_root));
        tmp.write(
            "Directory.Build.props",
            "<Project><PropertyGroup><LangVersion>latest</LangVersion><DefineConstants>$(DefineConstants);ROOT_PROPS</DefineConstants></PropertyGroup></Project>",
        );
        tmp.write(
            "samples/Directory.Build.props",
            "<Project><Import Project=\"$(MSBuildThisFileDirectory)..\\Directory.Build.props\" /></Project>",
        );
        tmp.write("samples/App/A.cs", "class A {}");
        tmp.write(
            "samples/App/App.csproj",
            "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><TargetFramework>net472</TargetFramework></PropertyGroup></Project>",
        );
        let abs = tmp.0.join("samples/App/App.csproj");
        let relative = rel_root.join("samples/App/App.csproj");
        for path in [abs.clone(), relative] {
            let discovery = WorkspaceTarget::discover(&path).expect("discover");
            let proj = &discovery.projects[0];
            assert_eq!(proj.language_version, LATEST_LANGUAGE_VERSION, "{}", path.display());
            assert!(
                proj.preprocessor_symbols.iter().any(|s| s == "ROOT_PROPS"),
                "{}: {:?}",
                path.display(),
                proj.preprocessor_symbols
            );
        }
    }

    #[test]
    fn discovers_sdk_csproj_with_compile_remove_excludes_globals_and_metadata() {
        let tmp = TempDirGuard::new("sdk_csproj");
        tmp.write("Shared/SharedUtil.cs", "class SharedUtil {}");
        tmp.write("App/Program.cs", "class Program {}");
        tmp.write("App/Services/Worker.cs", "class Worker {}");
        tmp.write("App/Generated/Auto.cs", "class Auto {}");
        tmp.write("App/ExcludedDir/Skip.cs", "class Skip {}");
        tmp.write("App/bin/Debug/BinFile.cs", "class BinFile {}");
        tmp.write("App/obj/Debug/ObjFile.cs", "class ObjFile {}");
        tmp.write("App/.git/GitFile.cs", "class GitFile {}");
        tmp.write("App/analyzers.globalconfig", "is_global = true\n");
        let csproj = tmp.write(
            "App/App.csproj",
            r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <TargetFrameworks>net8.0;net10.0</TargetFrameworks>
    <Nullable>enable</Nullable>
    <ImplicitUsings>enable</ImplicitUsings>
    <DefineConstants>$(DefineConstants);TRACE;CUSTOM_FLAG</DefineConstants>
    <DefaultItemExcludes>$(DefaultItemExcludes);ExcludedDir\**</DefaultItemExcludes>
  </PropertyGroup>
  <ItemGroup>
    <Compile Remove="Generated\**\*.cs" />
    <Compile Include="..\Shared\SharedUtil.cs" />
    <Compile Update="Program.cs" CopyToOutputDirectory="Never" />
    <GlobalAnalyzerConfigFiles Include="analyzers.globalconfig" />
  </ItemGroup>
</Project>"#,
        );

        let discovery = WorkspaceTarget::discover(&csproj).expect("discover sdk csproj");
        assert_eq!(discovery.kind, WorkspaceKind::Project);
        assert_eq!(discovery.projects.len(), 1);
        let proj = &discovery.projects[0];
        assert!(proj.sdk_style);
        assert!(proj.enable_default_compile_items);
        assert_eq!(proj.target_frameworks, vec!["net8.0", "net10.0"]);
        assert_eq!(proj.nullable.as_deref(), Some("enable"));
        assert_eq!(proj.implicit_usings.as_deref(), Some("enable"));
        assert_eq!(proj.define_constants, vec!["TRACE", "CUSTOM_FLAG"]);
        assert_eq!(proj.compile_updates, vec!["Program.cs"]);
        assert_eq!(
            discovery.global_configs,
            vec![tmp.0.join("App/analyzers.globalconfig")]
        );
        assert_eq!(
            discovery.files,
            vec![
                tmp.0.join("App/Program.cs"),
                tmp.0.join("App/Services/Worker.cs"),
                tmp.0.join("Shared/SharedUtil.cs"),
            ]
        );
    }

    /// File names (relative to `root`) of a build's files.
    fn build_files(root: &Path, files: &[PathBuf]) -> Vec<String> {
        files
            .iter()
            .map(|f| f.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"))
            .collect()
    }

    #[test]
    fn compile_items_apply_in_order_per_target_framework() {
        // Checked with dotnet format: items are evaluated in document order with each
        // build's properties; an `Include` after a `Remove` brings the file back; a `Remove`
        // in Directory.Build.props precedes the SDK's default glob and has no effect.
        let tmp = TempDirGuard::new("ordered_items");
        tmp.write("Directory.Build.props", r#"<Project>
  <ItemGroup><Compile Remove="DbpRemoved.cs" /></ItemGroup>
</Project>"#);
        for f in ["Later", "RemovedFirst", "ReAdded", "ReRemoved", "DbpRemoved", "Plain"] {
            tmp.write(&format!("A/{f}.cs"), "class C {}");
        }
        tmp.write("Shared/Linked.cs", "class L {}");
        let csproj = tmp.write(
            "A/A.csproj",
            r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup><TargetFrameworks>net8.0;net10.0</TargetFrameworks></PropertyGroup>
  <ItemGroup>
    <Compile Remove="Later.cs" />
    <Compile Include="Later.cs" Condition="$(TargetFramework.StartsWith('net10'))" />
    <Compile Remove="RemovedFirst.cs" Condition="'$(TargetFramework)' == 'net8.0'" />
    <Compile Remove="ReAdded.cs" />
    <Compile Include="ReAdded.cs" />
    <Compile Include="ReRemoved.cs" />
  </ItemGroup>
  <ItemGroup Condition="'$(TargetFramework)' == 'net8.0'">
    <Compile Remove="ReRemoved.cs" />
  </ItemGroup>
  <ItemGroup>
    <Compile Include="../Shared/Linked.cs" />
  </ItemGroup>
</Project>"#,
        );
        let discovery = WorkspaceTarget::discover(&csproj).expect("discover");
        let proj = &discovery.projects[0];
        assert_eq!(proj.builds.len(), 2);
        assert_eq!(proj.builds[0].target_framework.as_deref(), Some("net8.0"));
        assert_eq!(
            build_files(&tmp.0, &proj.builds[0].files),
            ["A/DbpRemoved.cs", "A/Plain.cs", "A/ReAdded.cs", "Shared/Linked.cs"]
        );
        assert_eq!(
            build_files(&tmp.0, &proj.builds[1].files),
            [
                "A/DbpRemoved.cs",
                "A/Later.cs",
                "A/Plain.cs",
                "A/ReAdded.cs",
                "A/ReRemoved.cs",
                "A/RemovedFirst.cs",
                "Shared/Linked.cs"
            ]
        );
        assert!(proj.builds[0].preprocessor_symbols.iter().any(|s| s == "NET8_0"));
        assert!(proj.builds[1].preprocessor_symbols.iter().any(|s| s == "NET10_0"));
        assert_eq!(
            build_files(&tmp.0, &discovery.files),
            build_files(&tmp.0, &proj.builds[1].files)
        );
    }

    #[test]
    fn choose_otherwise_and_conditional_target_frameworks() {
        // AutoFixture's Directory.Build.props: `<Choose>` on
        // `$(TargetFramework.StartsWith('net4'))`; serilog's `<TargetFrameworks
        // Condition="'$(OS)' == 'Windows_NT'">`.
        let tmp = TempDirGuard::new("choose_otherwise");
        tmp.write("Directory.Build.props", r#"<Project>
  <Choose>
    <When Condition="$(TargetFramework.StartsWith('net4')) == 'false'">
      <PropertyGroup><DefineConstants>$(DefineConstants);MODERN</DefineConstants></PropertyGroup>
    </When>
    <Otherwise>
      <PropertyGroup><DefineConstants>$(DefineConstants);SERIALIZABLE_MEMBERINFO</DefineConstants></PropertyGroup>
    </Otherwise>
  </Choose>
</Project>"#);
        tmp.write("A/A.cs", "class A {}");
        let csproj = tmp.write(
            "A/A.csproj",
            r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <TargetFrameworks Condition=" '$(OS)' == 'NoSuchOS'">net48</TargetFrameworks>
    <TargetFrameworks>$(TargetFrameworks);net462;net8.0</TargetFrameworks>
  </PropertyGroup>
</Project>"#,
        );
        let discovery = WorkspaceTarget::discover(&csproj).expect("discover");
        let proj = &discovery.projects[0];
        assert_eq!(proj.target_frameworks, ["net462", "net8.0"]);
        let has = |i: usize, sym: &str| {
            proj.builds[i].preprocessor_symbols.iter().any(|s| s == sym)
        };
        assert!(has(0, "SERIALIZABLE_MEMBERINFO") && !has(0, "MODERN") && has(0, "NET462"));
        assert!(has(1, "MODERN") && !has(1, "SERIALIZABLE_MEMBERINFO") && has(1, "NET8_0"));
        assert_eq!(proj.preprocessor_symbols, proj.builds[0].preprocessor_symbols);
    }

    #[test]
    fn solution_skips_missing_and_malformed_projects_with_warnings() {
        // dotnet format logs a warning for a solution project it cannot load and formats
        // the others (MailKit's missing git submodule project); exit code unchanged.
        let tmp = TempDirGuard::new("missing_projects");
        tmp.write(
            "A/A.csproj",
            r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup><TargetFramework>net8.0</TargetFramework></PropertyGroup>
</Project>"#,
        );
        tmp.write("A/A.cs", "class A {}");
        // `<PropertyGroup>` not closed.
        tmp.write(
            "B/B.csproj",
            r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup><TargetFramework>net8.0</TargetFramework>
</Project>"#,
        );
        tmp.write("B/B.cs", "class B {}");
        tmp.write("C/C.csproj", "");
        tmp.write("C/C.cs", "class C {}");
        tmp.write("D/D.csproj", r#"<Project Sdk="Microsoft.NET.Sdk"><propertygroup /></Project>"#);
        tmp.write("D/D.cs", "class D {}");
        let mut sln = String::from("Microsoft Visual Studio Solution File, Format Version 12.00\n");
        for (i, p) in ["M\\M", "A\\A", "B\\B", "C\\C", "D\\D"].iter().enumerate() {
            sln.push_str(&format!(
                "Project(\"{{9A19103F-16F7-4668-BE54-9A1E7A4F7556}}\") = \"P{i}\", \"{p}.csproj\", \
                 \"{{00000000-0000-0000-0000-00000000000{i}}}\"\nEndProject\n"
            ));
        }
        let sln_path = tmp.write("s.sln", &sln);
        let discovery =
            WorkspaceTarget::discover(&sln_path).expect("a missing project is not an error");
        assert_eq!(build_files(&tmp.0, &discovery.files), ["A/A.cs"]);
        assert_eq!(discovery.warnings.len(), 4, "{:?}", discovery.warnings);
        assert!(discovery.warnings[0].starts_with("Project file not found: '"));
        assert!(discovery.warnings[0].ends_with("M.csproj'"));
        for w in &discovery.warnings[1..] {
            assert!(w.starts_with("Msbuild failed when processing the file '"), "{w}");
        }
        assert!(discovery.warnings[2].contains("Root element is missing"));
        assert!(discovery.warnings[3].contains("<propertygroup>"));

        // The malformed project as the workspace itself: a warning, nothing to format.
        let only_b = WorkspaceTarget::discover(&tmp.0.join("B/B.csproj")).expect("not an error");
        assert!(only_b.files.is_empty() && only_b.projects.is_empty());
        assert_eq!(only_b.warnings.len(), 1);
    }

    #[test]
    fn discovers_legacy_csproj_without_sdk_uses_only_explicit_compile_includes() {
        let tmp = TempDirGuard::new("legacy_csproj");
        tmp.write("Legacy/Included.cs", "class Included {}");
        tmp.write("Legacy/Orphan.cs", "class Orphan {}");
        let csproj = tmp.write(
            "Legacy/Legacy.csproj",
            r#"<?xml version="1.0" encoding="utf-8"?>
<Project ToolsVersion="15.0" xmlns="http://schemas.microsoft.com/developer/msbuild/2003">
  <PropertyGroup>
    <TargetFramework>net472</TargetFramework>
    <DefineConstants>DEBUG;NET472</DefineConstants>
  </PropertyGroup>
  <ItemGroup>
    <Compile Include="Included.cs" />
  </ItemGroup>
</Project>"#,
        );

        let discovery = WorkspaceTarget::discover(&csproj).expect("discover legacy csproj");
        let proj = &discovery.projects[0];
        assert!(!proj.sdk_style);
        assert!(!proj.enable_default_compile_items);
        assert_eq!(proj.target_frameworks, vec!["net472"]);
        assert_eq!(proj.define_constants, vec!["DEBUG", "NET472"]);
        assert_eq!(discovery.files, vec![tmp.0.join("Legacy/Included.cs")]);
    }

    #[test]
    fn discovers_directory_auto_solution_ambiguous_and_folder_modes() {
        let tmp = TempDirGuard::new("dir_modes");
        tmp.write("src/A/A.csproj", r#"<Project Sdk="Microsoft.NET.Sdk" />"#);
        tmp.write("src/A/Foo.cs", "class Foo {}");
        tmp.write("src/A/obj/Gen.cs", "class Gen {}");
        tmp.write(
            "App.slnx",
            r#"<Solution><Project Path="src/A/A.csproj" /></Solution>"#,
        );

        // Single `.slnx` in root dir is auto-discovered.
        let discovered = WorkspaceTarget::discover(&tmp.0).expect("discover dir with slnx");
        assert_eq!(discovered.kind, WorkspaceKind::SolutionXml);
        assert_eq!(discovered.projects.len(), 1);
        assert_eq!(discovered.files, vec![tmp.0.join("src/A/Foo.cs")]);

        // Explicit folder mode skips solution/project files and scans `.cs` directly.
        let folder = WorkspaceTarget::discover_folder(&tmp.0).expect("discover folder");
        assert_eq!(folder.kind, WorkspaceKind::Folder);
        assert!(folder.projects.is_empty());
        assert_eq!(folder.files, vec![tmp.0.join("src/A/Foo.cs")]);

        // Adding a second solution makes directory discovery ambiguous.
        tmp.write("Other.sln", "Microsoft Visual Studio Solution File");
        let err = WorkspaceTarget::discover(&tmp.0).unwrap_err();
        assert!(matches!(err, ProjectError::AmbiguousWorkspace { .. }));
    }

    // =========================================================================
    // 10. Conditional Integration Tests Against Real Repositories
    // =========================================================================

    #[test]
    fn integration_real_repos_sln_slnx_csproj_editorconfig_and_globalconfig() {
        let repos_root = Path::new("/tmp/csfmt_real_repos");
        if !repos_root.is_dir() {
            return;
        }

        let cache = EditorConfigCache::new();
        let disk = DiskConfigFs;

        // 1. Dapper (.slnx + .editorconfig without trim_trailing_whitespace)
        let dapper_slnx = repos_root.join("Dapper/Dapper.slnx");
        if dapper_slnx.is_file() {
            let ws = WorkspaceTarget::discover(&dapper_slnx).expect("discover Dapper.slnx");
            assert_eq!(ws.kind, WorkspaceKind::SolutionXml);
            assert_eq!(ws.projects.len(), 10);
            assert!(!ws.files.is_empty());

            let dapper_proj = ws
                .projects
                .iter()
                .find(|p| p.name == "Dapper")
                .expect("Dapper project present");
            assert!(dapper_proj.sdk_style);
            assert_eq!(dapper_proj.nullable.as_deref(), Some("enable"));
            assert!(dapper_proj.target_frameworks.iter().any(|t| t == "net8.0"));

            let opts = cache.resolve_options(&repos_root.join("Dapper/Dapper/SqlMapper.cs"), &disk);
            assert!(!opts.trim_trailing_whitespace);
            assert_eq!(opts.style_values.get("csharp_style_inlined_variable_declaration").map(String::as_str), Some("true"));
            assert_eq!(opts.style_values.get("csharp_style_throw_expression").map(String::as_str), Some("true"));
            assert_eq!(opts.style_values.get("csharp_style_conditional_delegate_call").map(String::as_str), Some("true"));
            assert_eq!(
                opts.expression_bodied_constructors,
                ExpressionBodyPreference::True
            );
            assert_eq!(
                opts.expression_bodied_operators,
                ExpressionBodyPreference::True
            );
            assert_eq!(
                opts.expression_bodied_indexers,
                ExpressionBodyPreference::True
            );
        }

        // 2. Serilog (classic .sln with 74 projects + historical `opening_parenthesis` alias)
        let serilog_sln = repos_root.join("serilog/Serilog.sln");
        if serilog_sln.is_file() {
            let ws = WorkspaceTarget::discover(&serilog_sln).expect("discover Serilog.sln");
            assert_eq!(ws.kind, WorkspaceKind::Solution);
            assert_eq!(ws.projects.len(), 74);
            assert!(!ws.files.is_empty());

            let opts =
                cache.resolve_options(&repos_root.join("serilog/src/Serilog/Log.cs"), &disk);
            assert!(opts.trim_trailing_whitespace);
            assert_eq!(opts.end_of_line, EndOfLine::Lf);
            assert_eq!(opts.charset, Charset::Utf8);
            assert_eq!(opts.insert_final_newline, Some(true));

            // Serilog's `.editorconfig` uses the historical Roslyn key
            // `csharp_space_between_method_call_name_and_opening_parenthesis`
            // (placed under `[*.{cmd, bat}]` upstream); verify our parser handles it cleanly.
            let raw_ec = std::fs::read_to_string(repos_root.join("serilog/.editorconfig"))
                .expect("read serilog/.editorconfig");
            let parsed_ec = EditorConfig::parse(&raw_ec);
            assert!(parsed_ec.sections.iter().any(|sec| {
                sec.properties.iter().any(|(k, _)| {
                    k == "csharp_space_between_method_call_name_and_opening_parenthesis"
                })
            }));
            let mut applied = FormatOptions {
                space_between_method_call_name_and_open_parenthesis: true,
                ..Default::default()
            };
            for sec in &parsed_ec.sections {
                for (k, v) in &sec.properties {
                    applied.apply_property(k, v);
                }
            }
            assert!(!applied.space_between_method_call_name_and_open_parenthesis);
            assert_eq!(
                applied.namespace_declarations,
                NamespaceDeclarationPreference::FileScoped
            );
        }

        // 3. Newtonsoft.Json (.slnx + multi-TFM DefineConstants)
        let newtonsoft_slnx = repos_root.join("Newtonsoft.Json/Src/Newtonsoft.Json.slnx");
        if newtonsoft_slnx.is_file() {
            let ws =
                WorkspaceTarget::discover(&newtonsoft_slnx).expect("discover Newtonsoft.Json.slnx");
            assert_eq!(ws.kind, WorkspaceKind::SolutionXml);
            assert_eq!(ws.projects.len(), 4);
            let lib = ws
                .projects
                .iter()
                .find(|p| p.name == "Newtonsoft.Json")
                .expect("Newtonsoft.Json project present");
            assert!(lib.define_constants.iter().any(|c| c == "HAVE_ASYNC"));
            assert!(!lib.files.is_empty());
        }

        // 4. Polly (.slnx + real naming rule in .editorconfig + real Library.globalconfig)
        let polly_slnx = repos_root.join("Polly/Polly.slnx");
        if polly_slnx.is_file() {
            let ws = WorkspaceTarget::discover(&polly_slnx).expect("discover Polly.slnx");
            assert_eq!(ws.kind, WorkspaceKind::SolutionXml);
            assert_eq!(ws.projects.len(), 15);
            assert!(!ws.files.is_empty());

            let globals = vec![repos_root.join("Polly/eng/analyzers/Library.globalconfig")];
            let opts = cache.resolve_options_with_globals(
                &repos_root.join("Polly/src/Polly.Core/ResiliencePipeline.cs"),
                &globals,
                &disk,
            );
            assert!(opts.trim_trailing_whitespace);
            assert_eq!(
                opts.diagnostic_severity("CA1000"),
                Some(Severity::Warning)
            );
            assert_eq!(
                opts.diagnostic_severity("S2094"),
                Some(Severity::Suggestion)
            );
            assert_eq!(
                opts.expression_bodied_constructors,
                ExpressionBodyPreference::True
            );
            assert_eq!(
                opts.severity_for("csharp_style_expression_bodied_constructors"),
                Some(Severity::Error)
            );

            let naming_rules = opts.naming_rules();
            assert_eq!(naming_rules.len(), 1);
            assert_eq!(naming_rules[0].name, "static_fields_should_have_prefix");
            assert_eq!(naming_rules[0].severity, Severity::Warning);
            assert!(naming_rules[0].style.matches("DefaultOptions"));
            assert!(!naming_rules[0].style.matches("_defaultOptions"));
            assert_eq!(
                naming_rules[0].style.suggest("_defaultOptions"),
                "DefaultOptions"
            );
        }

        // 5. Dapper/.editorconfig new options & `:none` rule disabling
        let dapper_ec_target = repos_root.join("Dapper/Dapper/SqlMapper.cs");
        if dapper_ec_target.is_file() {
            let opts = cache.resolve_options(&dapper_ec_target, &disk);
            assert_eq!(opts.style_values.get("dotnet_style_qualification_for_field").map(String::as_str), Some("false"));
            assert_eq!(opts.style_values.get("dotnet_style_qualification_for_property").map(String::as_str), Some("false"));
            assert_eq!(opts.style_values.get("dotnet_style_qualification_for_method").map(String::as_str), Some("false"));
            assert_eq!(opts.style_values.get("dotnet_style_qualification_for_event").map(String::as_str), Some("false"));
            assert_eq!(opts.style_values.get("dotnet_style_predefined_type_for_locals_parameters_members").map(String::as_str), Some("true"));
            assert_eq!(opts.style_values.get("dotnet_style_predefined_type_for_member_access").map(String::as_str), Some("true"));
            assert_eq!(opts.style_values.get("dotnet_style_object_initializer").map(String::as_str), Some("true"));
            assert_eq!(opts.style_values.get("dotnet_style_collection_initializer").map(String::as_str), Some("true"));
            assert_eq!(opts.style_values.get("dotnet_style_coalesce_expression").map(String::as_str), Some("true"));
            assert_eq!(opts.style_values.get("dotnet_style_null_propagation").map(String::as_str), Some("true"));
            assert_eq!(opts.style_values.get("csharp_style_pattern_matching_over_is_with_cast_check").map(String::as_str), Some("true"));
            assert_eq!(opts.style_values.get("csharp_style_pattern_matching_over_as_with_null_check").map(String::as_str), Some("true"));
            assert!(opts.is_rule_disabled(
                "IDE0022",
                Some("csharp_style_expression_bodied_methods")
            ));
            assert!(opts.is_rule_disabled(
                "IDE0021",
                Some("csharp_style_expression_bodied_constructors")
            ));
            // `true:suggestion` is below `dotnet format`'s default `warn` threshold.
            assert!(opts.is_rule_disabled(
                "IDE0017",
                Some("dotnet_style_object_initializer")
            ));
            let mut info = opts.clone();
            info.style_fix_threshold = Severity::Suggestion;
            assert!(!info.is_rule_disabled(
                "IDE0017",
                Some("dotnet_style_object_initializer")
            ));
        }

        // 6. FluentValidation/.editorconfig (`:hint` severity alias + `indent_size = tab` + `tab_width = 2`)
        let fv_ec = repos_root.join("FluentValidation/.editorconfig");
        if fv_ec.is_file() {
            let fv_file = repos_root.join("FluentValidation/src/FluentValidation/AbstractValidator.cs");
            let opts = cache.resolve_options(&fv_file, &disk);
            assert_eq!(opts.indent_style, IndentStyle::Tab);
            assert_eq!(opts.tab_width, 2);
            assert_eq!(opts.indent_size, ROSLYN_INDENT_SIZE_FOR_TAB);
            assert_eq!(opts.end_of_line, EndOfLine::CrLf);
            assert_eq!(opts.style_values.get("csharp_style_var_elsewhere").map(String::as_str), Some("true"));
            assert_eq!(
                opts.severity_for("csharp_style_var_elsewhere"),
                Some(Severity::Suggestion)
            );
            assert_eq!(opts.style_values.get("dotnet_style_predefined_type_for_locals_parameters_members").map(String::as_str), Some("true"));
            assert_eq!(
                opts.severity_for("dotnet_style_predefined_type_for_locals_parameters_members"),
                Some(Severity::Suggestion)
            );
            assert_eq!(opts.style_values.get("dotnet_style_predefined_type_for_member_access").map(String::as_str), Some("true"));
            assert_eq!(
                opts.severity_for("dotnet_style_predefined_type_for_member_access"),
                Some(Severity::Suggestion)
            );
            assert_eq!(opts.style_values.get("dotnet_style_qualification_for_field").map(String::as_str), Some("false"));
            assert_eq!(
                opts.severity_for("dotnet_style_qualification_for_field"),
                Some(Severity::Warning)
            );
            assert_eq!(
                opts.severity_for("dotnet_style_require_accessibility_modifiers"),
                Some(Severity::Suggestion)
            );
        }
    }

    // =========================================================================
    // 11. 15 New `dotnet format style` Options, `:hint`, `is_rule_disabled`,
    //     and `indent_size = tab` Tests
    // =========================================================================

    #[test]
    fn parses_all_15_new_style_options_hint_severity_and_unset() {
        let defaults = FormatOptions::default();
        assert_eq!(defaults.style_values.get("dotnet_style_predefined_type_for_locals_parameters_members").map(String::as_str), None);
        assert_eq!(defaults.style_values.get("dotnet_style_predefined_type_for_member_access").map(String::as_str), None);
        assert_eq!(defaults.style_values.get("dotnet_style_coalesce_expression").map(String::as_str), None);
        assert_eq!(defaults.style_values.get("dotnet_style_null_propagation").map(String::as_str), None);
        assert_eq!(defaults.style_values.get("dotnet_style_object_initializer").map(String::as_str), None);
        assert_eq!(defaults.style_values.get("dotnet_style_collection_initializer").map(String::as_str), None);
        assert_eq!(defaults.style_values.get("csharp_style_pattern_matching_over_is_with_cast_check").map(String::as_str), None);
        assert_eq!(defaults.style_values.get("csharp_style_pattern_matching_over_as_with_null_check").map(String::as_str), None);
        assert_eq!(defaults.style_values.get("csharp_style_prefer_index_operator").map(String::as_str), None);
        assert_eq!(defaults.style_values.get("csharp_style_prefer_range_operator").map(String::as_str), None);
        assert_eq!(defaults.style_values.get("csharp_style_prefer_not_pattern").map(String::as_str), None);
        assert_eq!(defaults.style_values.get("dotnet_style_qualification_for_field").map(String::as_str), None);
        assert_eq!(defaults.style_values.get("dotnet_style_qualification_for_property").map(String::as_str), None);
        assert_eq!(defaults.style_values.get("dotnet_style_qualification_for_method").map(String::as_str), None);
        assert_eq!(defaults.style_values.get("dotnet_style_qualification_for_event").map(String::as_str), None);

        assert_eq!(Severity::parse("hint"), Some(Severity::Suggestion));
        assert_eq!(Severity::parse("HINT"), Some(Severity::Suggestion));
        assert_eq!(
            split_value_and_severity("true:hint"),
            ("true", Some(Severity::Suggestion))
        );

        let mut fs = MemoryConfigFs::default();
        fs.insert(
            "/repo/.editorconfig",
            r#"
root = true

[*.cs]
dotnet_style_predefined_type_for_locals_parameters_members = true:hint
dotnet_style_predefined_type_for_member_access = true:suggestion
dotnet_style_coalesce_expression = true:warning
dotnet_style_null_propagation = true:error
dotnet_style_object_initializer = false:none
dotnet_style_collection_initializer = true:silent
csharp_style_pattern_matching_over_is_with_cast_check = true:suggestion
csharp_style_pattern_matching_over_as_with_null_check = false:hint
csharp_style_prefer_index_operator = true:warning
csharp_style_prefer_range_operator = true:suggestion
csharp_style_prefer_not_pattern = true:error
dotnet_style_qualification_for_field = false:warning
dotnet_style_qualification_for_property = false:hint
dotnet_style_qualification_for_method = true:none
dotnet_style_qualification_for_event = false:suggestion
"#,
        );

        let opts = resolve_options(Path::new("/repo/App.cs"), &fs);
        assert_eq!(opts.style_values.get("dotnet_style_predefined_type_for_locals_parameters_members").map(String::as_str), Some("true"));
        assert_eq!(
            opts.severity_for("dotnet_style_predefined_type_for_locals_parameters_members"),
            Some(Severity::Suggestion)
        );
        assert_eq!(opts.style_values.get("dotnet_style_predefined_type_for_member_access").map(String::as_str), Some("true"));
        assert_eq!(opts.style_values.get("dotnet_style_coalesce_expression").map(String::as_str), Some("true"));
        assert_eq!(
            opts.severity_for("dotnet_style_coalesce_expression"),
            Some(Severity::Warning)
        );
        assert_eq!(opts.style_values.get("dotnet_style_null_propagation").map(String::as_str), Some("true"));
        assert_eq!(
            opts.severity_for("dotnet_style_null_propagation"),
            Some(Severity::Error)
        );
        assert_eq!(opts.style_values.get("dotnet_style_object_initializer").map(String::as_str), Some("false"));
        assert_eq!(
            opts.severity_for("dotnet_style_object_initializer"),
            Some(Severity::None)
        );
        assert_eq!(opts.style_values.get("dotnet_style_collection_initializer").map(String::as_str), Some("true"));
        assert_eq!(
            opts.severity_for("dotnet_style_collection_initializer"),
            Some(Severity::Silent)
        );
        assert_eq!(opts.style_values.get("csharp_style_pattern_matching_over_is_with_cast_check").map(String::as_str), Some("true"));
        assert_eq!(opts.style_values.get("csharp_style_pattern_matching_over_as_with_null_check").map(String::as_str), Some("false"));
        assert_eq!(
            opts.severity_for("csharp_style_pattern_matching_over_as_with_null_check"),
            Some(Severity::Suggestion)
        );
        assert_eq!(opts.style_values.get("csharp_style_prefer_index_operator").map(String::as_str), Some("true"));
        assert_eq!(opts.style_values.get("csharp_style_prefer_range_operator").map(String::as_str), Some("true"));
        assert_eq!(opts.style_values.get("csharp_style_prefer_not_pattern").map(String::as_str), Some("true"));
        assert_eq!(opts.style_values.get("dotnet_style_qualification_for_field").map(String::as_str), Some("false"));
        assert_eq!(opts.style_values.get("dotnet_style_qualification_for_property").map(String::as_str), Some("false"));
        assert_eq!(opts.style_values.get("dotnet_style_qualification_for_method").map(String::as_str), Some("true"));
        assert_eq!(opts.style_values.get("dotnet_style_qualification_for_event").map(String::as_str), Some("false"));

        // Verify `unset` resets every option and clears severity.
        let mut reset = opts;
        for key in [
            "dotnet_style_predefined_type_for_locals_parameters_members",
            "dotnet_style_predefined_type_for_member_access",
            "dotnet_style_coalesce_expression",
            "dotnet_style_null_propagation",
            "dotnet_style_object_initializer",
            "dotnet_style_collection_initializer",
            "csharp_style_pattern_matching_over_is_with_cast_check",
            "csharp_style_pattern_matching_over_as_with_null_check",
            "csharp_style_prefer_index_operator",
            "csharp_style_prefer_range_operator",
            "csharp_style_prefer_not_pattern",
            "dotnet_style_qualification_for_field",
            "dotnet_style_qualification_for_property",
            "dotnet_style_qualification_for_method",
            "dotnet_style_qualification_for_event",
        ] {
            reset.apply_property(key, "unset");
            assert_eq!(reset.severity_for(key), None);
        }
        assert_eq!(reset.style_values.get("dotnet_style_predefined_type_for_locals_parameters_members").map(String::as_str), None);
        assert_eq!(reset.style_values.get("dotnet_style_predefined_type_for_member_access").map(String::as_str), None);
        assert_eq!(reset.style_values.get("dotnet_style_coalesce_expression").map(String::as_str), None);
        assert_eq!(reset.style_values.get("dotnet_style_null_propagation").map(String::as_str), None);
        assert_eq!(reset.style_values.get("dotnet_style_object_initializer").map(String::as_str), None);
        assert_eq!(reset.style_values.get("dotnet_style_collection_initializer").map(String::as_str), None);
        assert_eq!(reset.style_values.get("csharp_style_pattern_matching_over_is_with_cast_check").map(String::as_str), None);
        assert_eq!(reset.style_values.get("csharp_style_pattern_matching_over_as_with_null_check").map(String::as_str), None);
        assert_eq!(reset.style_values.get("csharp_style_prefer_index_operator").map(String::as_str), None);
        assert_eq!(reset.style_values.get("csharp_style_prefer_range_operator").map(String::as_str), None);
        assert_eq!(reset.style_values.get("csharp_style_prefer_not_pattern").map(String::as_str), None);
        assert_eq!(reset.style_values.get("dotnet_style_qualification_for_field").map(String::as_str), None);
        assert_eq!(reset.style_values.get("dotnet_style_qualification_for_property").map(String::as_str), None);
        assert_eq!(reset.style_values.get("dotnet_style_qualification_for_method").map(String::as_str), None);
        assert_eq!(reset.style_values.get("dotnet_style_qualification_for_event").map(String::as_str), None);
    }

    #[test]
    fn is_rule_disabled_checks_diagnostic_and_option_severities() {
        let mut fs = MemoryConfigFs::default();
        fs.insert(
            "/repo/.editorconfig",
            r#"
root = true

[*.cs]
csharp_style_expression_bodied_methods = true:none
dotnet_style_object_initializer = true:suggestion
dotnet_diagnostic.IDE0017.severity = none
dotnet_diagnostic.IDE0056.severity = warning
csharp_style_prefer_index_operator = true:hint
"#,
        );

        let opts = resolve_options(Path::new("/repo/Program.cs"), &fs);

        // Disabled via option `:none` (Dapper style)
        assert!(opts.is_rule_disabled(
            "IDE0022",
            Some("csharp_style_expression_bodied_methods")
        ));
        // Without option key, IDE0022 falls back to its `silent` default: below `warn`.
        assert!(opts.is_rule_disabled("IDE0022", None));

        // Disabled via `dotnet_diagnostic.IDE0017.severity = none`
        assert!(opts.is_rule_disabled("IDE0017", None));
        assert!(opts.is_rule_disabled("ide0017", Some("dotnet_style_object_initializer")));

        // `dotnet_diagnostic.IDE0056.severity = warning` wins over the `:hint` suffix.
        assert!(!opts.is_rule_disabled("IDE0056", Some("csharp_style_prefer_index_operator")));
        assert_eq!(
            opts.effective_rule_severity("IDE0056", Some("csharp_style_prefer_index_operator")),
            Severity::Warning
        );
        // Unknown rules default to `silent`.
        assert!(opts.is_rule_disabled("IDE0099", None));

        // `--severity info` lowers the threshold; explicit `none` stays disabled.
        let mut info = opts.clone();
        info.style_fix_threshold = Severity::Suggestion;
        assert!(info.is_rule_disabled("IDE0017", Some("dotnet_style_object_initializer")));
        assert!(!info.is_rule_disabled("IDE0019", None));

    }

    #[test]
    fn unapplied_enabled_diagnostics_follow_roslyn_severities_and_preferences() {
        let opts = |lines: &[(&str, &str)]| {
            let mut o = FormatOptions::default();
            for (k, v) in lines {
                o.apply_property(k, v);
            }
            o
        };
        let applied = ["IDE0011", "IDE0040"];
        // Defaults: nothing reaches `warning`.
        assert!(opts(&[]).unapplied_enabled_diagnostics(&applied, true).is_empty());
        // The option's `:severity`, a `dotnet_diagnostic` entry, and the preference's value.
        let o = opts(&[
            ("dotnet_style_coalesce_expression", "true:warning"),
            ("dotnet_style_null_propagation", "false:warning"),
            ("csharp_style_var_for_built_in_types", "true:error"),
            ("dotnet_diagnostic.IDE0090.severity", "warning"),
            ("csharp_prefer_braces", "true:warning"),
            ("dotnet_diagnostic.CA1822.severity", "warning"),
            ("dotnet_diagnostic.CA2000.severity", "suggestion"),
        ]);
        assert_eq!(
            o.unapplied_enabled_diagnostics(&applied, false),
            ["IDE0007", "IDE0029", "IDE0030", "IDE0090", "IDE0270"]
        );
        assert_eq!(
            o.unapplied_enabled_diagnostics(&applied, true),
            ["CA1822", "IDE0007", "IDE0029", "IDE0030", "IDE0090", "IDE0270"]
        );
        // `--severity info` also reaches the rules whose default is `suggestion` (IDE0034);
        // `--exclude-diagnostics` and `--diagnostics` filter.
        let mut info = o.clone();
        info.style_fix_threshold = Severity::Suggestion;
        info.fix_excluded_diagnostics = vec!["IDE0270".to_string(), "CA1822".to_string()];
        let ids = info.unapplied_enabled_diagnostics(&applied, true);
        assert!(["CA2000", "IDE0007", "IDE0034", "IDE0090"].iter().all(|id| ids.contains(&id.to_string())));
        assert!(!ids.contains(&"IDE0270".to_string()) && !ids.contains(&"CA1822".to_string()));
        assert!(!ids.contains(&"IDE0031".to_string()), "dotnet_style_null_propagation = false");
        info.fix_only_diagnostics = vec!["IDE0090".to_string()];
        assert_eq!(info.unapplied_enabled_diagnostics(&applied, true), ["IDE0090"]);
        // A category setting enables every rule of the category at its default preference.
        let bulk = opts(&[("dotnet_analyzer_diagnostic.category-Style.severity", "warning")]);
        let ids = bulk.unapplied_enabled_diagnostics(&applied, false);
        assert!(ids.contains(&"IDE0003".to_string()) && !ids.contains(&"IDE0009".to_string()));
        assert!(ids.contains(&"IDE0008".to_string()) && !ids.contains(&"IDE0007".to_string()));
        assert!(!ids.contains(&"IDE0011".to_string()) && !ids.contains(&"IDE0073".to_string()));
        assert!(!ids.contains(&"IDE0064".to_string()), "IDE0064 is CodeQuality");
        assert!(!ids.contains(&"IDE2000".to_string()));
    }

    #[test]
    fn analyzer_category_and_global_severities_apply_after_rule_settings() {
        let mut fs = MemoryConfigFs::default();
        fs.insert(
            "/repo/.editorconfig",
            r#"
root = true

[*.cs]
dotnet_analyzer_diagnostic.severity = suggestion
dotnet_analyzer_diagnostic.category-Style.severity = warning
csharp_prefer_braces = true:silent
dotnet_sort_system_directives_first = true
"#,
        );
        let opts = resolve_options(Path::new("/repo/Program.cs"), &fs);
        assert!(opts.import_ordering_configured);
        // Option suffix wins over the category severity.
        assert!(opts.is_rule_disabled("IDE0011", Some("csharp_prefer_braces")));
        // Category severity wins over the global severity and the rule default.
        assert_eq!(opts.effective_rule_severity("IDE0019", None), Severity::Warning);
        assert!(!opts.is_rule_disabled("IDE0019", None));
    }

    #[test]
    fn indent_size_tab_is_order_independent() {
        // Order 1: FluentValidation style (`tab_width` before `indent_size = tab`)
        let mut fs = MemoryConfigFs::default();
        fs.insert(
            "/repo/.editorconfig",
            r#"
root = true

[*]
indent_style = space
indent_size = 2

[*.cs]
indent_style = tab
tab_width = 2
indent_size = tab
"#,
        );
        let opts1 = resolve_options(Path::new("/repo/Validator.cs"), &fs);
        assert_eq!(opts1.indent_style, IndentStyle::Tab);
        assert_eq!(opts1.tab_width, 2);
        // Matches `dotnet format`: two 2-column tabs per indentation level.
        assert_eq!(opts1.indent_size, ROSLYN_INDENT_SIZE_FOR_TAB);
        assert_eq!(opts1.indent_unit(), "\t\t");

        // Order 2: `indent_size = tab` before `tab_width = 2`
        let mut fs2 = MemoryConfigFs::default();
        fs2.insert(
            "/repo/.editorconfig",
            r#"
root = true

[*.cs]
indent_style = tab
indent_size = tab
tab_width = 2
"#,
        );
        let opts2 = resolve_options(Path::new("/repo/Validator.cs"), &fs2);
        assert_eq!(opts2.indent_style, IndentStyle::Tab);
        assert_eq!(opts2.tab_width, 2);
        assert_eq!(opts2.indent_size, ROSLYN_INDENT_SIZE_FOR_TAB);
        assert_eq!(opts2.indent_unit(), "\t\t");

        // Order 3: child overrides `indent_size` back to explicit integer
        fs2.insert("/repo/sub/.editorconfig", "[*.cs]\nindent_size = 6\n");
        let opts3 = resolve_options(Path::new("/repo/sub/Validator.cs"), &fs2);
        assert_eq!(opts3.tab_width, 2);
        assert_eq!(opts3.indent_size, 6);
    }

    // =========================================================================
    // 12. Cross-Platform Windows Path Tests (`project.rs` & `glob.rs`)
    // =========================================================================

    #[test]
    fn windows_paths_normalize_cleanly_in_project_and_glob() {
        // `normalize_path` with Windows drive prefixes, backslashes, and `..`
        assert_eq!(
            normalize_path(Path::new(r"C:\src\App.csproj")),
            PathBuf::from("C:/src/App.csproj")
        );
        assert_eq!(
            normalize_path(Path::new(r"C:\src\App\..\Shared\Foo.cs")),
            PathBuf::from("C:/src/Shared/Foo.cs")
        );
        assert_eq!(
            normalize_path(Path::new(r"C:\..\Foo.cs")),
            PathBuf::from("C:/Foo.cs")
        );
        assert_eq!(
            normalize_path(Path::new(r"..\Shared\Foo.cs")),
            PathBuf::from("../Shared/Foo.cs")
        );
        assert_eq!(
            normalize_path(Path::new(r"src\Core\.\Sub\..\File.cs")),
            PathBuf::from("src/Core/File.cs")
        );

        // `parse_csproj` on a Windows-style path
        let proj = parse_csproj(
            Path::new(r"C:\src\MyApp\MyApp.csproj"),
            r#"<Project Sdk="Microsoft.NET.Sdk">
  <ItemGroup>
    <Compile Include="..\Shared\Foo.cs" />
    <GlobalAnalyzerConfigFiles Include="$(MSBuildThisFileDirectory)\rules.globalconfig" />
  </ItemGroup>
</Project>"#,
        )
        .expect("parse windows csproj");
        assert_eq!(proj.name, "MyApp");
        assert_eq!(proj.path, PathBuf::from("C:/src/MyApp/MyApp.csproj"));
        assert_eq!(proj.dir, PathBuf::from("C:/src/MyApp"));
        assert_eq!(
            proj.global_analyzer_config_files,
            vec![PathBuf::from("C:/src/MyApp/rules.globalconfig")]
        );

        // `glob_match` with Windows backslash relative & absolute paths
        assert!(glob_match("src/*.cs", r"src\Program.cs"));
        assert!(glob_match("src/**/*.cs", r"src\Sub\Deep\Foo.cs"));
        assert!(glob_match("Program.cs", r"src\Program.cs"));
        assert!(glob_match("/Program.cs", r"\Program.cs"));
        assert!(!glob_match("/*.cs", r"src\Program.cs"));
        assert!(glob_match("C:/src/**/*.cs", r"C:\src\App\Program.cs"));
    }

    // =========================================================================
    // 13. Auto-Reference Discovery (`references.rs`) Tests
    // =========================================================================

    /// Builds a minimal synthetic PE32+ binary (with or without a CLR metadata directory entry).
    fn make_synthetic_pe(is_managed: bool) -> Vec<u8> {
        let mut buf = vec![0u8; 512];
        // DOS header: "MZ" + e_lfanew = 0x80
        buf[0] = b'M';
        buf[1] = b'Z';
        buf[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());

        // PE signature at 0x80
        let pe = 0x80usize;
        buf[pe..pe + 4].copy_from_slice(b"PE\0\0");
        // SizeOfOptionalHeader = 240 (PE32+ with 16 data directories)
        buf[pe + 20..pe + 22].copy_from_slice(&240u16.to_le_bytes());

        // Optional header (PE32+ magic = 0x020B)
        let opt = pe + 24;
        buf[opt..opt + 2].copy_from_slice(&0x020Bu16.to_le_bytes());
        // NumberOfRvaAndSizes = 16
        buf[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes());

        if is_managed {
            // DataDirectory[14] (CLR Runtime Header): RVA = 0x2008, Size = 0x48
            let clr = opt + 112 + 14 * 8;
            buf[clr..clr + 4].copy_from_slice(&0x2008u32.to_le_bytes());
            buf[clr + 4..clr + 8].copy_from_slice(&0x48u32.to_le_bytes());
        }
        buf
    }

    #[test]
    fn parses_synthetic_project_assets_json_with_multiple_folders_and_targets() {
        let tmp = TempDirGuard::new("assets_json");

        let pkg1_dll = tmp.write(
            "nuget1/newtonsoft.json/13.0.3/lib/net6.0/Newtonsoft.Json.dll",
            "fake-dll",
        );
        let pkg2_ref_dll = tmp.write(
            "nuget2/system.text.json/8.0.0/ref/net8.0/System.Text.Json.dll",
            "fake-ref-dll",
        );
        let pkg3_dll = tmp.write(
            "nuget2/mycustom.pkg/2.1.0/lib/net10.0/MyCustom.Pkg.dll",
            "fake-custom-dll",
        );

        let folder1_str = tmp
            .0
            .join("nuget1")
            .to_string_lossy()
            .replace('\\', "/")
            + "/";
        // Use Windows-style backslashes for the second folder key to test normalization.
        let folder2_str = tmp
            .0
            .join("nuget2")
            .to_string_lossy()
            .replace('/', "\\")
            + "\\";

        let json_folder1 = folder1_str.replace('\\', "\\\\");
        let json_folder2 = folder2_str.replace('\\', "\\\\");

        let assets_json = format!(
            r#"{{
  "version": 3,
  "targets": {{
    "net8.0": {{
      "Newtonsoft.Json/13.0.3": {{
        "type": "package",
        "compile": {{
          "lib/net6.0/Newtonsoft.Json.dll": {{}}
        }}
      }},
      "System.Text.Json/8.0.0": {{
        "type": "package",
        "compile": {{
          "ref\\net8.0\\System.Text.Json.dll": {{}},
          "lib/net8.0/_._": {{}}
        }}
      }},
      "Missing.Pkg/1.0.0": {{
        "type": "package",
        "compile": {{
          "lib/net8.0/Missing.Pkg.dll": {{}}
        }}
      }}
    }},
    "net10.0": {{
      "Newtonsoft.Json/13.0.3": {{
        "type": "package",
        "compile": {{
          "lib/net6.0/Newtonsoft.Json.dll": {{}}
        }}
      }},
      "MyCustom.Pkg/2.1.0": {{
        "type": "package",
        "compile": {{
          "lib/net10.0/MyCustom.Pkg.dll": {{}}
        }}
      }}
    }}
  }},
  "libraries": {{
    "Newtonsoft.Json/13.0.3": {{
      "type": "package",
      "path": "newtonsoft.json/13.0.3"
    }},
    "System.Text.Json/8.0.0": {{
      "type": "package",
      "path": "system.text.json/8.0.0"
    }}
  }},
  "packageFolders": {{
    "C:\\NonExistent\\.nuget\\packages\\": {{}},
    "{json_folder1}": {{}},
    "{json_folder2}": {{}}
  }}
}}"#
        );

        let dlls = parse_project_assets_json(&assets_json);
        let mut expected = vec![
            normalize_path(&pkg1_dll),
            normalize_path(&pkg2_ref_dll),
            normalize_path(&pkg3_dll),
        ];
        expected.sort();
        assert_eq!(dlls, expected);
    }

    #[test]
    fn sdk_discovery_prefers_ref_pack_matches_tfm_and_falls_back_to_managed_shared_dlls() {
        let tmp = TempDirGuard::new("synthetic_sdk");
        let sdk_root = tmp.0.join("dotnet_full");

        // Populate two ref pack versions (8.0.11 and 10.0.12) and a shared runtime.
        let net8_ref = tmp.write(
            "dotnet_full/packs/Microsoft.NETCore.App.Ref/8.0.11/ref/net8.0/System.Runtime.dll",
            "ref8",
        );
        let net10_ref = tmp.write(
            "dotnet_full/packs/Microsoft.NETCore.App.Ref/10.0.12/ref/net10.0/System.Runtime.dll",
            "ref10",
        );
        let _net10_pre = tmp.write(
            "dotnet_full/packs/Microsoft.NETCore.App.Ref/10.0.12-preview.1/ref/net10.0/System.Runtime.dll",
            "ref10-pre",
        );

        // Exact TFM match -> net8.0 selects 8.0.11
        let disc8 =
            references::discover_sdk_in_roots(std::slice::from_ref(&sdk_root), Some("net8.0-windows"));
        assert_eq!(disc8.sdk_root, Some(normalize_path(&sdk_root)));
        assert_eq!(disc8.dll_paths, vec![normalize_path(&net8_ref)]);

        // Unmatched TFM (`netstandard2.0`) or `None` -> picks highest stable (10.0.12)
        let disc_latest =
            references::discover_sdk_in_roots(std::slice::from_ref(&sdk_root), Some("netstandard2.0"));
        assert_eq!(disc_latest.dll_paths, vec![normalize_path(&net10_ref)]);

        // Shared runtime fallback: only managed PE DLLs are returned; native PE DLLs are excluded.
        let shared_root = tmp.0.join("dotnet_shared_only");
        let shared_ver = shared_root.join("shared/Microsoft.NETCore.App/10.0.12");
        std::fs::create_dir_all(&shared_ver).expect("create shared dir");
        let managed_dll = shared_ver.join("System.Runtime.dll");
        let native_dll = shared_ver.join("coreclr.dll");
        std::fs::write(&managed_dll, make_synthetic_pe(true)).expect("write managed pe");
        std::fs::write(&native_dll, make_synthetic_pe(false)).expect("write native pe");

        assert!(is_managed_dll(&managed_dll));
        assert!(!is_managed_dll(&native_dll));

        let disc_shared =
            references::discover_sdk_in_roots(std::slice::from_ref(&shared_root), Some("net10.0"));
        assert_eq!(disc_shared.sdk_root, Some(normalize_path(&shared_root)));
        assert_eq!(disc_shared.ref_pack_dir, Some(normalize_path(&shared_ver)));
        assert_eq!(disc_shared.dll_paths, vec![normalize_path(&managed_dll)]);

        // Workspace discovery (project with obj/project.assets.json + folder fallback)
        let pkg_dll = tmp.write("nuget/foo/1.0.0/lib/net10.0/Foo.dll", "foo-dll");
        let nuget_dir = tmp.0.join("nuget").to_string_lossy().replace('\\', "/");
        let csproj = tmp.write(
            "App/App.csproj",
            r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup><TargetFramework>net10.0</TargetFramework></PropertyGroup>
</Project>"#,
        );
        let assets = tmp.write(
            "App/obj/project.assets.json",
            &format!(
                r#"{{
  "version": 3,
  "targets": {{
    "net10.0": {{
      "Foo/1.0.0": {{
        "compile": {{ "lib/net10.0/Foo.dll": {{}} }}
      }}
    }}
  }},
  "packageFolders": {{ "{nuget_dir}/": {{}} }}
}}"#
            ),
        );
        tmp.write("App/Program.cs", "class Program {}");

        let ws = WorkspaceTarget::discover(&csproj).expect("discover app");
        let ws_refs =
            references::discover_workspace_references_with_roots(&ws, std::slice::from_ref(&sdk_root));
        assert_eq!(ws_refs.assets_files, vec![normalize_path(&assets)]);
        assert!(ws_refs.dll_paths.contains(&normalize_path(&net10_ref)));
        assert!(ws_refs.dll_paths.contains(&normalize_path(&pkg_dll)));

        // Folder mode fallback gets SDK DLLs automatically
        let folder_ws = WorkspaceTarget::discover_folder(&tmp.0.join("App")).expect("folder ws");
        let folder_refs = references::discover_workspace_references_with_roots(
            &folder_ws,
            std::slice::from_ref(&sdk_root),
        );
        assert_eq!(folder_refs.dll_paths, vec![normalize_path(&net10_ref)]);
    }

    #[test]
    fn discovers_real_installed_dotnet_sdk_assemblies() {
        let Some(sdk_root) = find_dotnet_sdk_root() else {
            // Skip gracefully on machines without .NET installed.
            return;
        };
        assert!(sdk_root.is_dir());

        let dlls = discover_dotnet_sdk_dlls(Some("net10.0"));
        assert!(
            !dlls.is_empty(),
            "expected installed .NET SDK to yield reference assemblies under {}",
            sdk_root.display()
        );
        assert!(
            dlls.iter()
                .any(|p| p.file_name().and_then(|n| n.to_str()) == Some("System.Runtime.dll")),
            "expected System.Runtime.dll in discovered SDK assemblies"
        );
        // Deterministic, sorted, deduplicated
        let mut sorted = dlls.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(dlls, sorted);

        // Verify real System.Runtime.dll is detected as a managed PE assembly.
        let sys_runtime = dlls
            .iter()
            .find(|p| p.file_name().and_then(|n| n.to_str()) == Some("System.Runtime.dll"))
            .expect("System.Runtime.dll present");
        assert!(is_managed_dll(sys_runtime));

        // Folder-mode workspace discovery auto-populates SDK references
        let tmp = TempDirGuard::new("real_sdk_folder");
        tmp.write("Program.cs", "class Program {}");
        let csproj = tmp.write(
            "Sample.csproj",
            r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup><TargetFramework>net10.0</TargetFramework></PropertyGroup>
</Project>"#,
        );
        let proj_refs = discover_project_references(&csproj);
        assert_eq!(proj_refs.sdk_root, Some(normalize_path(&sdk_root)));
        assert!(proj_refs.ref_pack_dir.is_some());
        assert!(proj_refs.dll_paths.len() >= 100);

        let folder = WorkspaceTarget::discover_folder(&tmp.0).expect("discover folder");
        let refs = discover_workspace_references(&folder);
        assert!(refs.sdk_root.is_some());
        assert!(refs.ref_pack_dir.is_some());
        assert!(!refs.dll_paths.is_empty());
    }

    // =========================================================================
    // 14. Directory.Build.props & Directory.Build.targets Inheritance Tests
    // =========================================================================

    #[test]
    fn find_directory_build_files_stops_at_first_match_and_is_case_insensitive() {
        let tmp = TempDirGuard::new("dir_build_first_match");
        let root_props = tmp.write(
            "Directory.Build.props",
            r#"<Project>
  <PropertyGroup>
    <Nullable>enable</Nullable>
    <ImplicitUsings>enable</ImplicitUsings>
    <TargetFramework>net8.0</TargetFramework>
    <DefineConstants>ROOT_FLAG</DefineConstants>
  </PropertyGroup>
</Project>"#,
        );
        // Subdirectory props does NOT import parent -> MSBuild stops here.
        let sub_props = tmp.write(
            "src/directory.build.props",
            r#"<Project>
  <PropertyGroup>
    <Nullable>disable</Nullable>
  </PropertyGroup>
</Project>"#,
        );
        let app_csproj = tmp.write(
            "src/App/App.csproj",
            r#"<Project Sdk="Microsoft.NET.Sdk" />"#,
        );
        tmp.write("src/App/Program.cs", "class Program {}");

        let lib_csproj = tmp.write(
            "other/Lib/Lib.csproj",
            r#"<Project Sdk="Microsoft.NET.Sdk" />"#,
        );
        tmp.write("other/Lib/Lib.cs", "class Lib {}");

        let found_app = find_directory_build_files(&tmp.0.join("src/App"), "Directory.Build.props");
        assert_eq!(found_app, vec![normalize_path(&sub_props)]);

        let found_lib =
            find_directory_build_files(&tmp.0.join("other/Lib"), "Directory.Build.props");
        assert_eq!(found_lib, vec![normalize_path(&root_props)]);

        // App stops at src/directory.build.props and does NOT inherit root's ImplicitUsings.
        let app_ws = WorkspaceTarget::discover(&app_csproj).expect("discover app");
        let app = &app_ws.projects[0];
        assert_eq!(app.props_files, vec![normalize_path(&sub_props)]);
        assert_eq!(app.nullable.as_deref(), Some("disable"));
        assert_eq!(app.implicit_usings, None);
        assert!(app.define_constants.is_empty());

        // Lib inherits root/Directory.Build.props cleanly.
        let lib_ws = WorkspaceTarget::discover(&lib_csproj).expect("discover lib");
        let lib = &lib_ws.projects[0];
        assert_eq!(lib.props_files, vec![normalize_path(&root_props)]);
        assert_eq!(lib.nullable.as_deref(), Some("enable"));
        assert_eq!(lib.implicit_usings.as_deref(), Some("enable"));
        assert_eq!(lib.target_frameworks, vec!["net8.0"]);
        assert_eq!(lib.define_constants, vec!["ROOT_FLAG"]);
    }

    #[test]
    fn directory_build_props_follows_chained_imports_getpathoffileabove_and_prevents_cycles() {
        let tmp = TempDirGuard::new("dir_build_chain");
        let root_props = tmp.write(
            "Directory.Build.props",
            r#"<Project>
  <PropertyGroup>
    <TargetFrameworks>net8.0</TargetFrameworks>
    <Nullable>enable</Nullable>
    <DefineConstants>LEVEL_ROOT</DefineConstants>
  </PropertyGroup>
</Project>"#,
        );
        let mid_props = tmp.write(
            "mid/Directory.Build.props",
            r#"<Project>
  <Import Project="$([MSBuild]::GetPathOfFileAbove('Directory.Build.props', '$(MSBuildThisFileDirectory)../'))" />
  <PropertyGroup>
    <TargetFrameworks>$(TargetFrameworks);net9.0</TargetFrameworks>
    <DefineConstants>$(DefineConstants);LEVEL_MID</DefineConstants>
  </PropertyGroup>
</Project>"#,
        );
        let leaf_props = tmp.write(
            "mid/leaf/Directory.Build.props",
            r#"<Project>
  <Import Project="..\Directory.Build.props" />
  <PropertyGroup>
    <TargetFrameworks>$(TargetFrameworks);net10.0</TargetFrameworks>
    <Nullable>warnings</Nullable>
    <DefineConstants>$(DefineConstants);LEVEL_LEAF</DefineConstants>
  </PropertyGroup>
</Project>"#,
        );
        let app_csproj = tmp.write(
            "mid/leaf/App/App.csproj",
            r#"<Project Sdk="Microsoft.NET.Sdk" />"#,
        );
        tmp.write("mid/leaf/App/Program.cs", "class Program {}");

        // Verify pure helper returns highest ancestor first, down to closest last.
        let chain =
            find_directory_build_files(&tmp.0.join("mid/leaf/App"), "Directory.Build.props");
        assert_eq!(
            chain,
            vec![
                normalize_path(&root_props),
                normalize_path(&mid_props),
                normalize_path(&leaf_props),
            ]
        );

        let ws = WorkspaceTarget::discover(&app_csproj).expect("discover chained app");
        let proj = &ws.projects[0];
        assert_eq!(proj.props_files, chain);
        assert_eq!(proj.target_frameworks, vec!["net8.0", "net9.0", "net10.0"]);
        assert_eq!(proj.nullable.as_deref(), Some("warnings"));
        assert_eq!(
            proj.define_constants,
            vec!["LEVEL_ROOT", "LEVEL_MID", "LEVEL_LEAF"]
        );

        // Also test GetDirectoryNameOfFileAbove idiom.
        let alt_props = tmp.write(
            "alt/Directory.Build.props",
            r#"<Project>
  <Import Project="$([MSBuild]::GetDirectoryNameOfFileAbove($(MSBuildThisFileDirectory).., Directory.Build.props))\Directory.Build.props" />
  <PropertyGroup>
    <DefineConstants>$(DefineConstants);LEVEL_ALT</DefineConstants>
  </PropertyGroup>
</Project>"#,
        );
        let alt_chain = find_directory_build_files(&tmp.0.join("alt"), "Directory.Build.props");
        assert_eq!(
            alt_chain,
            vec![normalize_path(&root_props), normalize_path(&alt_props)]
        );

        // Cycle protection: A imports B, B imports A.
        let cyc_a = tmp.write(
            "cycle/a/Directory.Build.props",
            r#"<Project>
  <Import Project="../b/Directory.Build.props" />
</Project>"#,
        );
        let cyc_b = tmp.write(
            "cycle/b/Directory.Build.props",
            r#"<Project>
  <Import Project="../a/Directory.Build.props" />
</Project>"#,
        );
        let cyc_chain = find_directory_build_files(&tmp.0.join("cycle/a"), "Directory.Build.props");
        assert_eq!(
            cyc_chain,
            vec![normalize_path(&cyc_b), normalize_path(&cyc_a)]
        );
    }

    #[test]
    fn msbuild_precedence_props_csproj_targets_and_this_file_directory_items() {
        let tmp = TempDirGuard::new("dir_build_precedence");
        let shared_props_cs = tmp.write("Shared/FromProps.cs", "class FromProps {}");
        let shared_targets_cs = tmp.write("TargetsShared/FromTargets.cs", "class FromTargets {}");
        let props_global = tmp.write(
            "props.globalconfig",
            "is_global = true\ndotnet_diagnostic.CA1000.severity = warning\n",
        );
        let targets_global = tmp.write(
            "targets.globalconfig",
            "is_global = true\ndotnet_diagnostic.CA2000.severity = error\n",
        );
        let root_props = tmp.write(
            "Directory.Build.props",
            r#"<Project>
  <PropertyGroup>
    <Nullable>enable</Nullable>
    <ImplicitUsings>enable</ImplicitUsings>
    <TargetFramework>net8.0</TargetFramework>
    <EnableDefaultCompileItems>true</EnableDefaultCompileItems>
    <DefineConstants>FROM_PROPS</DefineConstants>
    <DefaultItemExcludes>$(DefaultItemExcludes);PropsExcluded\**</DefaultItemExcludes>
  </PropertyGroup>
  <ItemGroup>
    <Compile Include="$(MSBuildThisFileDirectory)Shared\*.cs" />
    <GlobalAnalyzerConfigFiles Include="$(MSBuildThisFileDirectory)props.globalconfig" />
  </ItemGroup>
</Project>"#,
        );
        let root_targets = tmp.write(
            "Directory.Build.targets",
            r#"<Project>
  <PropertyGroup>
    <Nullable>annotations</Nullable>
    <DefineConstants>$(DefineConstants);FROM_TARGETS</DefineConstants>
  </PropertyGroup>
  <ItemGroup>
    <Compile Include="$(MSBuildThisFileDirectory)TargetsShared\FromTargets.cs" />
    <Compile Remove="RemovedByTargets\*.cs" />
    <GlobalAnalyzerConfigFiles Include="$(MSBuildThisFileDirectory)targets.globalconfig" />
  </ItemGroup>
</Project>"#,
        );

        let app_program = tmp.write("src/App/Program.cs", "class Program {}");
        tmp.write("src/App/PropsExcluded/Skip1.cs", "class Skip1 {}");
        tmp.write("src/App/Generated/Skip2.cs", "class Skip2 {}");
        tmp.write("src/App/RemovedByTargets/Skip3.cs", "class Skip3 {}");
        let app_csproj = tmp.write(
            "src/App/App.csproj",
            r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <Nullable>disable</Nullable>
    <TargetFramework>net10.0</TargetFramework>
    <DefineConstants>$(DefineConstants);FROM_CSPROJ</DefineConstants>
  </PropertyGroup>
  <ItemGroup>
    <Compile Remove="Generated\*.cs" />
  </ItemGroup>
</Project>"#,
        );

        let ws = WorkspaceTarget::discover(&app_csproj).expect("discover app with props/targets");
        let proj = &ws.projects[0];

        assert_eq!(
            proj.props_files,
            vec![normalize_path(&root_props), normalize_path(&root_targets)]
        );
        // Precedence: props (enable) -> csproj (disable) -> targets (annotations)
        assert_eq!(proj.nullable.as_deref(), Some("annotations"));
        // Preserved from props
        assert_eq!(proj.implicit_usings.as_deref(), Some("enable"));
        assert!(proj.enable_default_compile_items);
        // Csproj scalar overrides props
        assert_eq!(proj.target_frameworks, vec!["net10.0"]);
        // Lists accumulate in evaluation order
        assert_eq!(
            proj.define_constants,
            vec!["FROM_PROPS", "FROM_CSPROJ", "FROM_TARGETS"]
        );

        let mut expected_globals = vec![
            normalize_path(&props_global),
            normalize_path(&targets_global),
        ];
        expected_globals.sort();
        assert_eq!(proj.global_analyzer_config_files, expected_globals);
        assert_eq!(ws.global_configs, expected_globals);

        let mut expected_files = vec![
            normalize_path(&app_program),
            normalize_path(&shared_props_cs),
            normalize_path(&shared_targets_cs),
        ];
        expected_files.sort();
        assert_eq!(proj.files, expected_files);

        // Verify inherited globalconfig files work end-to-end with option resolution.
        let resolved = resolve_options_with_globals(&app_program, &ws.global_configs, &DiskConfigFs);
        assert_eq!(
            resolved.diagnostic_severity("CA1000"),
            Some(Severity::Warning)
        );
        assert_eq!(resolved.diagnostic_severity("CA2000"), Some(Severity::Error));
    }

    // =========================================================================
    // 15. 4 New Roslyn Style Options Tests (`options.rs`)
    // =========================================================================

    #[test]
    fn parses_4_new_roslyn_style_options_with_severities_and_unset() {
        let defaults = FormatOptions::default();
        assert_eq!(defaults.prefer_compound_assignment, None);
        assert_eq!(defaults.style_values.get("csharp_style_prefer_switch_expression").map(String::as_str), None);
        assert_eq!(defaults.style_values.get("dotnet_style_readonly_field").map(String::as_str), None);
        assert_eq!(defaults.style_values.get("dotnet_style_explicit_tuple_names").map(String::as_str), None);

        let mut fs = MemoryConfigFs::default();
        fs.insert(
            "/repo/.editorconfig",
            r#"
root = true

[*.cs]
dotnet_style_prefer_compound_assignment = true:suggestion
csharp_style_prefer_switch_expression = true:warning
dotnet_style_readonly_field = true:error
dotnet_style_explicit_tuple_names = false:none
"#,
        );

        let opts = resolve_options(Path::new("/repo/Program.cs"), &fs);
        assert_eq!(opts.prefer_compound_assignment, Some(true));
        assert_eq!(
            opts.severity_for("dotnet_style_prefer_compound_assignment"),
            Some(Severity::Suggestion)
        );
        assert_eq!(opts.style_values.get("csharp_style_prefer_switch_expression").map(String::as_str), Some("true"));
        assert_eq!(
            opts.severity_for("csharp_style_prefer_switch_expression"),
            Some(Severity::Warning)
        );
        assert_eq!(opts.style_values.get("dotnet_style_readonly_field").map(String::as_str), Some("true"));
        assert_eq!(
            opts.severity_for("dotnet_style_readonly_field"),
            Some(Severity::Error)
        );
        assert_eq!(opts.style_values.get("dotnet_style_explicit_tuple_names").map(String::as_str), Some("false"));
        assert_eq!(
            opts.severity_for("dotnet_style_explicit_tuple_names"),
            Some(Severity::None)
        );
        assert!(opts.is_rule_disabled(
            "IDE0033",
            Some("dotnet_style_explicit_tuple_names")
        ));
        assert!(!opts.is_rule_disabled("IDE0044", Some("dotnet_style_readonly_field")));

        // Verify `unset` resets each option to `None` and clears its severity.
        let mut reset = opts;
        for key in [
            "dotnet_style_prefer_compound_assignment",
            "csharp_style_prefer_switch_expression",
            "dotnet_style_readonly_field",
            "dotnet_style_explicit_tuple_names",
        ] {
            reset.apply_property(key, "unset");
            assert_eq!(reset.severity_for(key), None);
        }
        assert_eq!(reset.prefer_compound_assignment, None);
        assert_eq!(reset.style_values.get("csharp_style_prefer_switch_expression").map(String::as_str), None);
        assert_eq!(reset.style_values.get("dotnet_style_readonly_field").map(String::as_str), None);
        assert_eq!(reset.style_values.get("dotnet_style_explicit_tuple_names").map(String::as_str), None);
    }

    // =========================================================================
    // 16. Conditional Real-Repo Integration Tests for Directory.Build Inheritance
    // =========================================================================

    #[test]
    fn integration_real_repos_directory_build_props_and_targets_inheritance() {
        let repos_root = Path::new("/tmp/csfmt_real_repos");
        if !repos_root.is_dir() {
            return;
        }

        // 1. Polly (`Polly.slnx`): chained Directory.Build.props -> eng/Common.props,
        //    Directory.Build.targets -> eng/Common.targets -> eng/Analyzers.targets & eng/$(ProjectType).targets
        let polly_slnx = repos_root.join("Polly/Polly.slnx");
        if polly_slnx.is_file() {
            let polly_root = normalize_path(&repos_root.join("Polly"));
            let polly_core_dir = polly_root.join("src/Polly.Core");

            let found_props =
                find_directory_build_files(&polly_core_dir, "Directory.Build.props");
            assert_eq!(
                found_props,
                vec![
                    polly_root.join("eng/Common.props"),
                    polly_root.join("Directory.Build.props"),
                ]
            );

            let found_targets =
                find_directory_build_files(&polly_core_dir, "Directory.Build.targets");
            assert_eq!(
                found_targets,
                vec![
                    polly_root.join("eng/Analyzers.targets"),
                    polly_root.join("eng/Common.targets"),
                    polly_root.join("Directory.Build.targets"),
                ]
            );

            let ws = WorkspaceTarget::discover(&polly_slnx).expect("discover Polly.slnx");
            let core = ws
                .projects
                .iter()
                .find(|p| p.name == "Polly.Core")
                .expect("Polly.Core present");

            // Inherited from eng/Common.props via Directory.Build.props
            assert_eq!(core.implicit_usings.as_deref(), Some("enable"));
            assert_eq!(core.nullable.as_deref(), Some("enable"));
            // Inherited globalconfigs from eng/Analyzers.targets (with $(ProjectType)=Library)
            assert!(core
                .global_analyzer_config_files
                .contains(&polly_root.join("eng/analyzers/Stylecop.globalconfig")));
            assert!(core
                .global_analyzer_config_files
                .contains(&polly_root.join("eng/analyzers/Library.globalconfig")));
            // Inherited <Compile Include="$(MSBuildThisFileDirectory)..\src\LegacySupport\*.cs" />
            assert!(core
                .files
                .contains(&polly_root.join("src/LegacySupport/IsExternalInit.cs")));
            // Recorded props_files include both props and targets chains + $(ProjectType).targets
            assert!(core.props_files.contains(&polly_root.join("eng/Common.props")));
            assert!(core
                .props_files
                .contains(&polly_root.join("Directory.Build.props")));
            assert!(core
                .props_files
                .contains(&polly_root.join("eng/Analyzers.targets")));
            assert!(core
                .props_files
                .contains(&polly_root.join("eng/Library.targets")));
            assert!(core
                .props_files
                .contains(&polly_root.join("Directory.Build.targets")));

            // Solution-level global_configs automatically aggregates Library/Test/Benchmark/Stylecop
            assert!(ws
                .global_configs
                .contains(&polly_root.join("eng/analyzers/Stylecop.globalconfig")));
            assert!(ws
                .global_configs
                .contains(&polly_root.join("eng/analyzers/Library.globalconfig")));
            assert!(ws
                .global_configs
                .contains(&polly_root.join("eng/analyzers/Test.globalconfig")));
        }

        // 2. Humanizer (`Humanizer.slnx`): Nullable & ImplicitUsings inherited from Directory.Build.props,
        //    plus local <Import Project="Humanizer.Analyzers.props" /> and new Roslyn style options in .editorconfig
        let humanizer_slnx = repos_root.join("Humanizer/Humanizer.slnx");
        if humanizer_slnx.is_file() {
            let hum_root = normalize_path(&repos_root.join("Humanizer"));
            let ws = WorkspaceTarget::discover(&humanizer_slnx).expect("discover Humanizer.slnx");
            assert_eq!(ws.kind, WorkspaceKind::SolutionXml);
            assert!(!ws.projects.is_empty());

            let lib = ws
                .projects
                .iter()
                .find(|p| p.name == "Humanizer")
                .expect("Humanizer project present");
            assert_eq!(lib.nullable.as_deref(), Some("enable"));
            assert_eq!(lib.implicit_usings.as_deref(), Some("enable"));
            assert_eq!(
                lib.props_files,
                vec![
                    hum_root.join("Directory.Build.props"),
                    hum_root.join("Directory.Build.targets"),
                ]
            );

            // Humanizer.Analyzers.Roslyn414 imports Humanizer.Analyzers.props for TargetFramework
            let analyzer = ws
                .projects
                .iter()
                .find(|p| p.name == "Humanizer.Analyzers.Roslyn414")
                .expect("Humanizer.Analyzers.Roslyn414 present");
            assert!(analyzer
                .target_frameworks
                .iter()
                .any(|t| t == "netstandard2.0"));
            assert!(analyzer
                .define_constants
                .iter()
                .any(|c| c == "ROSLYN_4_14_OR_GREATER"));

            // Verify new Roslyn style options parsed from Humanizer/.editorconfig
            let opts = resolve_options(
                &hum_root.join("src/Humanizer/StringHumanizeExtensions.cs"),
                &DiskConfigFs,
            );
            assert_eq!(opts.style_values.get("dotnet_style_explicit_tuple_names").map(String::as_str), Some("true"));
            assert_eq!(opts.style_values.get("dotnet_style_readonly_field").map(String::as_str), Some("true"));
            assert_eq!(opts.style_values.get("csharp_style_prefer_switch_expression").map(String::as_str), Some("true"));
        }
    }

    // =========================================================================
    // Formatting option values, parsed like Roslyn (checked with probe.sh)
    // =========================================================================

    fn with(key: &str, value: &str) -> FormatOptions {
        let mut opts = FormatOptions::default();
        opts.apply_property(key, value);
        opts
    }

    #[test]
    fn formatting_bools_take_no_severity_suffix() {
        // `bool.TryParse` of the whole value: case-insensitive, but `false:none` (the
        // rabbitmq-dotnet-client setting) does not parse and gives the default.
        for (key, default) in [
            ("csharp_preserve_single_line_statements", true),
            ("csharp_new_line_before_else", true),
            ("csharp_indent_switch_labels", true),
            ("csharp_space_after_comma", true),
            ("csharp_space_after_cast", false),
            ("csharp_indent_braces", false),
            ("csharp_space_before_dot", false),
        ] {
            let field = |o: &FormatOptions| match key {
                "csharp_preserve_single_line_statements" => o.preserve_single_line_statements,
                "csharp_new_line_before_else" => o.new_line_before_else,
                "csharp_indent_switch_labels" => o.indent_switch_labels,
                "csharp_space_after_comma" => o.space_after_comma,
                "csharp_space_after_cast" => o.space_after_cast,
                "csharp_indent_braces" => o.indent_braces,
                _ => o.space_before_dot,
            };
            let other = if default { "false" } else { "true" };
            assert_eq!(field(&with(key, other)), !default, "{key} = {other}");
            for upper in [other.to_ascii_uppercase(), format!("{}{}", other[..1].to_ascii_uppercase(), &other[1..])] {
                assert_eq!(field(&with(key, &upper)), !default, "{key} = {upper}");
            }
            for bad in [":none", ":warning", " : none", ":"] {
                let value = format!("{other}{bad}");
                assert_eq!(field(&with(key, &value)), default, "{key} = {value}");
            }
            for bad in ["bogus", "unset", "", "\"false\"", "0", "yes"] {
                assert_eq!(field(&with(key, bad)), default, "{key} = {bad}");
            }
        }
        // No severity is recorded for a formatting option.
        assert_eq!(with("csharp_space_after_cast", "true:warning").severity_for("csharp_space_after_cast"), None);
    }

    #[test]
    fn unparsable_formatting_value_overrides_an_earlier_valid_one() {
        // Roslyn merges the raw strings (last wins) before parsing: a later `bogus`,
        // `unset`, empty or `value:severity` value means the default, whether it comes from
        // a later section, a duplicate key or a nested .editorconfig.
        for bad in ["bogus", "unset", "", "false:none"] {
            let mut fs = MemoryConfigFs::default();
            fs.insert(
                "/r/.editorconfig",
                "root = true\n[*.cs]\ncsharp_new_line_before_else = false\nindent_size = 2\ncsharp_indent_labels = flush_left\n",
            );
            fs.insert(
                "/r/sub/.editorconfig",
                format!("[*.cs]\ncsharp_new_line_before_else = {bad}\nindent_size = {bad}\ncsharp_indent_labels = {bad}\n"),
            );
            let opts = resolve_options(Path::new("/r/sub/A.cs"), &fs);
            assert!(opts.new_line_before_else, "{bad}");
            assert_eq!(opts.indent_size, 4, "{bad}");
            assert_eq!(opts.indent_labels, LabelIndentation::NoChange, "{bad}");

            let mut fs = MemoryConfigFs::default();
            fs.insert(
                "/r/.editorconfig",
                format!("root = true\n[*.cs]\ncsharp_space_after_cast = true\n[*.cs]\ncsharp_space_after_cast = {bad}\n"),
            );
            assert!(!resolve_options(Path::new("/r/A.cs"), &fs).space_after_cast, "{bad}");
        }
    }

    #[test]
    fn core_editorconfig_values_take_no_severity_suffix() {
        assert_eq!(with("indent_style", "tab").indent_style, IndentStyle::Tab);
        assert_eq!(with("indent_style", "TAB").indent_style, IndentStyle::Tab);
        for bad in ["tab:none", "tabs", "bogus", ""] {
            let mut opts = with("indent_style", "tab");
            opts.apply_property("indent_style", bad);
            assert_eq!(opts.indent_style, IndentStyle::Space, "{bad}");
        }
        for (value, size) in [("2", 2), ("+2", 2), ("02", 2), ("1000", 1000), ("2:none", 4), ("2.0", 4), ("tab", 4), ("bogus", 4)] {
            let mut opts = with("indent_size", "8");
            opts.apply_property("indent_size", value);
            assert_eq!(opts.indent_size, size, "indent_size = {value}");
            let mut opts = with("tab_width", "8");
            opts.apply_property("tab_width", value);
            assert_eq!(opts.tab_width, size, "tab_width = {value}");
        }
        // `crlf:none` is no line ending dotnet format knows: `Environment.NewLine`.
        let native = if cfg!(windows) { EndOfLine::CrLf } else { EndOfLine::Lf };
        assert_eq!(with("end_of_line", "crlf:none").end_of_line, native);
        assert_eq!(with("end_of_line", "CRLF").end_of_line, EndOfLine::CrLf);
        // An unknown charset is UTF-8 without BOM (orleans' `charset = "utf-8-bom"`), `unset`
        // leaves the file alone; an unknown final-newline value changes nothing.
        assert_eq!(with("charset", "utf-8-bom").charset, Charset::Utf8Bom);
        for value in ["utf-8-bom:none", "\"utf-8-bom\"", "bogus", ""] {
            let mut opts = with("charset", "utf-8-bom");
            opts.apply_property("charset", value);
            assert_eq!(opts.charset, Charset::Utf8, "{value}");
        }
        let mut opts = with("charset", "utf-8-bom");
        opts.apply_property("charset", "unset");
        assert_eq!(opts.charset, Charset::Preserve);
        let mut opts = with("insert_final_newline", "true");
        opts.apply_property("insert_final_newline", "true:none");
        assert_eq!(opts.insert_final_newline, None);
    }

    #[test]
    fn open_brace_list_is_parsed_like_roslyn() {
        let parse = NewLineBeforeOpenBrace::parse;
        let mut methods = NewLineBeforeOpenBrace::none();
        methods.methods = true;
        let mut types = NewLineBeforeOpenBrace::none();
        types.types = true;
        let mut both = methods;
        both.types = true;
        // Parts are trimmed and case-sensitive; unknown ones (`kind:severity`, `ALL`,
        // typos) are ignored, so a value with no known part means `none`.
        assert_eq!(parse("methods, types:none"), methods);
        assert_eq!(parse("methods:none, types"), types);
        assert_eq!(parse(" methods ,types "), both);
        assert_eq!(parse("methods,,types"), both);
        assert_eq!(parse("methods, bogus"), methods);
        assert_eq!(parse("methods , ALL"), methods);
        for none in ["all:none", "ALL", "Methods", "bogus", "unset", "", "true", "false", "methods types", "control_blocks:warning"] {
            assert_eq!(parse(none), NewLineBeforeOpenBrace::none(), "{none}");
        }
        // `all` wins over everything, then `none`.
        for all in ["all", "all, none", "none, all", "bogus, all", "methods,all"] {
            assert_eq!(parse(all), NewLineBeforeOpenBrace::all(), "{all}");
        }
        assert_eq!(parse("none, methods"), NewLineBeforeOpenBrace::none());
        assert_eq!(parse("methods, none"), NewLineBeforeOpenBrace::none());
        // Through apply_property, `methods, types:none` keeps `methods` only.
        assert_eq!(with("csharp_new_line_before_open_brace", "methods, types:none").new_line_before_open_brace, methods);
    }

    #[test]
    fn parentheses_spacing_list_is_parsed_like_roslyn() {
        let parse = ParenthesesSpacing::parse;
        let expressions = ParenthesesSpacing { expressions: true, ..Default::default() };
        let control = ParenthesesSpacing { control_flow_statements: true, ..Default::default() };
        assert_eq!(parse("expressions:none"), ParenthesesSpacing::default());
        assert_eq!(parse("control_flow_statements, expressions:none"), control);
        assert_eq!(parse("control_flow_statements:none, expressions"), expressions);
        assert_eq!(parse("EXPRESSIONS"), ParenthesesSpacing::default());
        assert_eq!(parse("TYPE_CASTS"), ParenthesesSpacing::default());
        for v in ["expressions, bogus", "bogus, expressions", "expressions, false", "none, expressions", "expressions,", ",expressions"] {
            assert_eq!(parse(v), expressions, "{v}");
        }
        assert_eq!(
            parse("control_flow_statements ,  type_casts"),
            ParenthesesSpacing { control_flow_statements: true, type_casts: true, ..Default::default() }
        );
    }

    #[test]
    fn formatting_enums_fall_back_like_roslyn_serializers() {
        // csharp_indent_labels: case-sensitive map, `no_change` when it does not parse.
        assert_eq!(with("csharp_indent_labels", "flush_left").indent_labels, LabelIndentation::FlushLeft);
        for v in ["flush_left:none", "FLUSH_LEFT", "Flush_Left", "LEFTMOST", "bogus", "unset", ""] {
            assert_eq!(with("csharp_indent_labels", v).indent_labels, LabelIndentation::NoChange, "{v}");
        }
        assert_eq!(FormatOptions::default().indent_labels, LabelIndentation::OneLessThanCurrent);
        // csharp_space_around_binary_operators: case-sensitive, `before_and_after` otherwise.
        assert_eq!(with("csharp_space_around_binary_operators", "ignore").space_around_binary_operators, BinaryOperatorSpacing::Ignore);
        for v in ["none:none", "ignore:warning", "NONE", "Ignore", "bogus"] {
            let mut opts = with("csharp_space_around_binary_operators", "none");
            opts.apply_property("csharp_space_around_binary_operators", v);
            assert_eq!(opts.space_around_binary_operators, BinaryOperatorSpacing::BeforeAndAfter, "{v}");
        }
        // csharp_space_around_declaration_statements: only `ignore`.
        assert_eq!(with("csharp_space_around_declaration_statements", "ignore").space_around_declaration_statements, DeclarationStatementSpacing::Ignore);
        for v in ["ignore:none", "IGNORE", "true", "bogus"] {
            let mut opts = with("csharp_space_around_declaration_statements", "ignore");
            opts.apply_property("csharp_space_around_declaration_statements", v);
            assert_eq!(opts.space_around_declaration_statements, DeclarationStatementSpacing::False, "{v}");
        }
    }

    #[test]
    fn method_name_parenthesis_options_use_roslyn_key_names() {
        // Roslyn names them `..._declaration_name_and_open_parenthesis` and
        // `..._call_name_and_opening_parenthesis`; the swapped spellings are unknown keys.
        assert!(with("csharp_space_between_method_declaration_name_and_open_parenthesis", "true").space_between_method_declaration_name_and_open_parenthesis);
        assert!(!with("csharp_space_between_method_declaration_name_and_opening_parenthesis", "true").space_between_method_declaration_name_and_open_parenthesis);
        assert!(with("csharp_space_between_method_call_name_and_opening_parenthesis", "true").space_between_method_call_name_and_open_parenthesis);
        assert!(!with("csharp_space_between_method_call_name_and_open_parenthesis", "true").space_between_method_call_name_and_open_parenthesis);
        // Keys are case-insensitive.
        assert!(!with("CSharp_New_Line_Before_Else", "false").new_line_before_else);
    }

    #[test]
    fn using_group_options_take_no_severity_suffix() {
        // `GenerationOptions` bools, read by the whitespace formatter too (probe.sh).
        for value in ["true:none", "true:warning", "true : none", "bogus"] {
            let opts = with("dotnet_separate_import_directive_groups", value);
            assert!(!opts.separate_import_directive_groups, "{value}");
            let opts = with("dotnet_sort_system_directives_first", value.replace("true", "false").as_str());
            assert!(opts.sort_system_directives_first, "{value}");
        }
        assert!(with("dotnet_separate_import_directive_groups", "TRUE").separate_import_directive_groups);
        let mut opts = with("dotnet_separate_import_directive_groups", "true");
        opts.apply_property("dotnet_separate_import_directive_groups", "bogus");
        assert!(!opts.separate_import_directive_groups);
    }

    #[test]
    fn section_double_star_slash_needs_a_directory_like_roslyn() {
        // `AnalyzerConfig` turns `**` into `.*` and keeps the `/` (probe.sh, files at several
        // depths below the .editorconfig).
        let m = editorconfig_section_match;
        for (pattern, path, expected) in [
            ("**/*.cs", "A.cs", false),
            ("**/*.cs", "sub/A.cs", true),
            ("/**/*.cs", "A.cs", false),
            ("**/*", "A.cs", false),
            ("**/A.cs", "A.cs", false),
            ("**/{A,B}.cs", "A.cs", false),
            ("**/*.{cs,vb}", "A.cs", false),
            ("**/**/*.cs", "sub/A.cs", false),
            ("**/**/*.cs", "a/b/c/A.cs", true),
            ("src/**/*.cs", "src/A.cs", false),
            ("src/**/*.cs", "src/sub/A.cs", true),
            ("src/**/A.cs", "src/A.cs", false),
            ("**/src/*.cs", "src/A.cs", false),
            ("**/src/*.cs", "sub/src/A.cs", true),
            ("*/**/*.cs", "src/A.cs", false),
            ("*/**/*.cs", "src/sub/A.cs", true),
            ("**/sub/**/*.cs", "src/sub/A.cs", false),
            ("**/sub/**/*.cs", "a/sub/b/A.cs", true),
            // Without `/`, a section matches at any depth; `**` alone matches everything.
            ("**.cs", "A.cs", true),
            ("**.cs", "a/b/c/A.cs", true),
            ("**", "A.cs", true),
            ("*.cs", "src/sub/A.cs", true),
            ("{A,B}.cs", "sub/A.cs", true),
            ("src/**.cs", "src/A.cs", true),
            ("src/**", "src/sub/A.cs", true),
            ("src/*.cs", "src/A.cs", true),
            ("/src/*.cs", "src/A.cs", true),
            ("src/*.cs", "src/sub/A.cs", false),
        ] {
            assert_eq!(m(pattern, path), expected, "[{pattern}] {path}");
        }
        // MSBuild-style globs (`glob_match`) keep `**/` matching zero directories.
        assert!(glob_match("**/*.cs", "A.cs"));

        let mut fs = MemoryConfigFs::default();
        fs.insert("/r/.editorconfig", "root = true\n[**/*.cs]\nindent_size = 2\n");
        assert_eq!(resolve_options(Path::new("/r/A.cs"), &fs).indent_size, 4);
        assert_eq!(resolve_options(Path::new("/r/sub/A.cs"), &fs).indent_size, 2);
    }

    #[test]
    fn editorconfig_with_is_global_is_a_global_config() {
        // Roslyn reads `is_global` from any analyzer config file: its preamble properties
        // apply (below every regular .editorconfig) and the file is no regular one (probe.sh).
        let mut fs = MemoryConfigFs::default();
        fs.insert(
            "/r/.editorconfig",
            "is_global = true\ncsharp_new_line_before_else = false\nindent_size = 2\n",
        );
        fs.insert("/r/sub/.editorconfig", "[*.cs]\nindent_size = 8\n");
        let opts = resolve_options(Path::new("/r/A.cs"), &fs);
        assert!(!opts.new_line_before_else);
        assert_eq!(opts.indent_size, 2);
        let opts = resolve_options(Path::new("/r/sub/A.cs"), &fs);
        assert!(!opts.new_line_before_else);
        assert_eq!(opts.indent_size, 8);
        let cache = EditorConfigCache::default();
        let opts = cache.resolve_options(Path::new("/r/sub/A.cs"), &fs);
        assert!(!opts.new_line_before_else);
        assert_eq!(opts.indent_size, 8);
    }
}
