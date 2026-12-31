//! Fast syntactic C# linter built on `csfmt-syntax` (Block 3).
//!
//! Deep module contract:
//! - Pure syntactic analysis over the lossless `csfmt-syntax` CST with zero external dependencies.
//! - `#![forbid(unsafe_code)]` via workspace lints.
//! - Deterministic diagnostics with 1-indexed `(line, column)` via `LineIndex`.
//! - Safe non-overlapping back-to-front auto-fix application.

mod declarations;
mod naming;
mod naming_project;
mod rules;
mod suppressions;

use std::collections::HashSet;
use std::fmt;
use std::path::Path;

pub use csfmt_syntax::TextRange;
use csfmt_syntax::{LineIndex, parse, parse_with_symbols};

pub use crate::naming_project::{InterfaceMember, InterfaceName, NamingFacts, NamingProject, NamingWorkspace};
use crate::suppressions::{SuppressionMap, is_auto_generated};

/// Severity level of a lint diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LintSeverity {
    Error,
    Warning,
    Info,
}

impl fmt::Display for LintSeverity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Error => f.write_str("error"),
            Self::Warning => f.write_str("warning"),
            Self::Info => f.write_str("info"),
        }
    }
}

/// Safe text replacement that resolves a lint diagnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LintFix {
    pub description: String,
    pub range: TextRange,
    pub replacement: String,
}

/// A single diagnostic emitted by a lint rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LintDiagnostic {
    pub rule_id: &'static str,
    pub severity: LintSeverity,
    pub message: String,
    pub range: TextRange,
    /// 1-indexed line number calculated via `LineIndex`.
    pub line: usize,
    /// 1-indexed column number: byte offset within the line, or UTF-16 units for `IDE1006`
    /// (what `dotnet format` reports).
    pub column: usize,
    pub fix: Option<LintFix>,
}

/// Static metadata describing a built-in lint rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuleDescriptor {
    pub id: &'static str,
    pub name: &'static str,
    pub default_severity: LintSeverity,
    pub summary: &'static str,
    pub has_fix: bool,
}

/// Configuration controlling which lint rules run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LintConfig {
    /// Rules explicitly disabled (matched by rule ID like `"CSL001"` or name like `"no-async-void"`).
    pub disabled_rules: HashSet<String>,
    /// If `Some`, only rules in this set are enabled (still subject to `disabled_rules`).
    pub enabled_only: Option<HashSet<String>>,
}

impl LintConfig {
    /// Returns `true` if the rule identified by `rule_id` (or rule name) is enabled.
    pub fn is_rule_enabled(&self, rule_id: &str) -> bool {
        if let Some(desc) = rules::find_rule(rule_id) {
            return self.is_descriptor_enabled(desc);
        }
        if rule_id.eq_ignore_ascii_case(naming::NAMING_RULE_ID)
            || rule_id.eq_ignore_ascii_case(naming::NAMING_RULE_NAME)
        {
            return self.is_naming_rule_enabled();
        }
        if let Some(only) = &self.enabled_only
            && !only.iter().any(|r| r.eq_ignore_ascii_case(rule_id))
        {
            return false;
        }
        !self
            .disabled_rules
            .iter()
            .any(|r| r.eq_ignore_ascii_case(rule_id))
    }

    pub(crate) fn is_naming_rule_enabled(&self) -> bool {
        if let Some(only) = &self.enabled_only
            && !only.iter().any(|r| {
                r.eq_ignore_ascii_case(naming::NAMING_RULE_ID)
                    || r.eq_ignore_ascii_case(naming::NAMING_RULE_NAME)
            })
        {
            return false;
        }
        !self.disabled_rules.iter().any(|r| {
            r.eq_ignore_ascii_case(naming::NAMING_RULE_ID)
                || r.eq_ignore_ascii_case(naming::NAMING_RULE_NAME)
        })
    }

    pub(crate) fn is_descriptor_enabled(&self, desc: &RuleDescriptor) -> bool {
        if let Some(only) = &self.enabled_only
            && !only
                .iter()
                .any(|r| r.eq_ignore_ascii_case(desc.id) || r.eq_ignore_ascii_case(desc.name))
        {
            return false;
        }
        !self
            .disabled_rules
            .iter()
            .any(|r| r.eq_ignore_ascii_case(desc.id) || r.eq_ignore_ascii_case(desc.name))
    }
}

/// Result of running `lint_and_fix`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LintResult {
    pub diagnostics: Vec<LintDiagnostic>,
    pub fixed_source: Option<String>,
    pub applied_fixes: usize,
}

/// Rules whose fix changes behavior and therefore is offered (as an editor code action)
/// but never applied by `--fix`: `CSL006` turns local time into UTC.
const MANUAL_ONLY_FIXES: &[&str] = &["CSL006"];

/// Whether `--fix` may apply this diagnostic's fix without review.
pub fn is_auto_applicable(diagnostic: &LintDiagnostic) -> bool {
    diagnostic.fix.is_some() && !MANUAL_ONLY_FIXES.contains(&diagnostic.rule_id)
}

/// Returns static descriptors for all built-in lint rules.
pub fn all_rules() -> &'static [RuleDescriptor] {
    rules::ALL_RULES
}

/// Lints a C# source string and returns all non-suppressed diagnostics in source order.
///
/// Files marked with `<auto-generated>` in their leading comment header are skipped.
pub fn lint_str(source: &str, config: &LintConfig) -> Vec<LintDiagnostic> {
    let parsed = parse(source);
    let root = parsed.syntax();

    if is_auto_generated(root) {
        return Vec::new();
    }

    let line_index = LineIndex::new(source);
    let suppressions = SuppressionMap::from_syntax(root, source, &line_index);
    rules::run_rules(root, source, &line_index, config, &suppressions)
}

/// Reports the violations of the `.editorconfig` naming rules (IDE1006) that `dotnet format`
/// reports for a C# source, in source order.
///
/// `origin` is the file and its project. Without it, what another file could decide (a base
/// interface that is not declared in the source, another part of a partial type) is not
/// reported.
pub fn lint_naming(
    source: &str,
    options: &csfmt_config::FormatOptions,
    origin: Option<(&Path, &dyn NamingWorkspace)>,
) -> Vec<LintDiagnostic> {
    let parsed = parse_with_symbols(source, options.preprocessor_symbols.as_deref());
    let root = parsed.syntax();

    if options.generated_code != Some(false) && is_auto_generated(root) {
        return Vec::new();
    }

    let line_index = LineIndex::new(source);
    let suppressions = SuppressionMap::from_syntax(root, source, &line_index);
    naming::run_naming_rules(root, source, &line_index, options, &suppressions, origin)
}

/// Lints a C# source string with both built-in syntactic rules and `.editorconfig`
/// naming rules (`IDE1006`), returning all non-suppressed diagnostics sorted by source position.
///
/// Respects `config` for both built-in `CSL*` rules and `IDE1006`, and skips files
/// marked with `<auto-generated>` in their leading comment header.
pub fn lint_str_with_options(
    source: &str,
    config: &LintConfig,
    options: &csfmt_config::FormatOptions,
) -> Vec<LintDiagnostic> {
    let parsed = parse(source);
    let root = parsed.syntax();

    if is_auto_generated(root) {
        return Vec::new();
    }

    let line_index = LineIndex::new(source);
    let suppressions = SuppressionMap::from_syntax(root, source, &line_index);
    let mut diagnostics = rules::run_rules(root, source, &line_index, config, &suppressions);

    if config.is_naming_rule_enabled() {
        let naming_diags = naming::run_naming_rules(root, source, &line_index, options, &suppressions, None);
        diagnostics.extend(naming_diags);
        diagnostics.sort_by_key(|d| (d.range.start, d.range.end, d.rule_id));
    }

    diagnostics
}

/// Lints a C# source string and safely applies all non-overlapping auto-fixes from back to front.
pub fn lint_and_fix(source: &str, config: &LintConfig) -> LintResult {
    let diagnostics = lint_str(source, config);

    // Never rewrite code the parser did not fully understand.
    if !parse(source).errors().is_empty() {
        return LintResult {
            diagnostics,
            fixed_source: None,
            applied_fixes: 0,
        };
    }

    let mut candidate_fixes: Vec<&LintFix> = diagnostics
        .iter()
        .filter(|d| is_auto_applicable(d))
        .filter_map(|d| d.fix.as_ref())
        .filter(|f| {
            f.range.start <= f.range.end
                && f.range.end <= source.len()
                && source.is_char_boundary(f.range.start)
                && source.is_char_boundary(f.range.end)
        })
        .collect();

    candidate_fixes.sort_by_key(|f| (f.range.start, f.range.end));

    // Select strictly non-overlapping fixes greedily in source order.
    let mut selected: Vec<&LintFix> = Vec::with_capacity(candidate_fixes.len());
    for fix in candidate_fixes {
        let overlaps = selected.last().is_some_and(|prev| {
            if prev.range.is_empty() && fix.range.is_empty() {
                prev.range.start == fix.range.start
            } else {
                prev.range.end > fix.range.start
            }
        });
        if !overlaps {
            selected.push(fix);
        }
    }

    if selected.is_empty() {
        return LintResult {
            diagnostics,
            fixed_source: None,
            applied_fixes: 0,
        };
    }

    let applied_fixes = selected.len();
    let mut fixed = source.to_string();
    // Apply fixes from back to front so earlier byte offsets remain valid.
    for fix in selected.iter().rev() {
        fixed.replace_range(fix.range.start..fix.range.end, &fix.replacement);
    }

    LintResult {
        diagnostics,
        fixed_source: Some(fixed),
        applied_fixes,
    }
}

/// Lints a C# source string with both built-in syntactic rules (`CSL001`–`CSL015`) and
/// `.editorconfig` naming rules (`IDE1006`), safely applying non-overlapping auto-fixes.
///
/// - When `fix_naming == false`, only `CSL001`–`CSL015` auto-fixes are applied, while
///   combined diagnostics (including `IDE1006` if enabled) are reported.
/// - When `fix_naming == true`, eligible file-local `IDE1006` violations (private fields,
///   private methods, private properties, local functions, and eligible private/local
///   parameters) are also safely renamed atomically across their declaration and references.
pub fn lint_and_fix_with_options(
    source: &str,
    config: &LintConfig,
    options: &csfmt_config::FormatOptions,
    fix_naming: bool,
) -> LintResult {
    let parsed = parse(source);
    let root = parsed.syntax();

    if is_auto_generated(root) {
        return LintResult {
            diagnostics: Vec::new(),
            fixed_source: None,
            applied_fixes: 0,
        };
    }

    let line_index = LineIndex::new(source);
    let suppressions = SuppressionMap::from_syntax(root, source, &line_index);
    let mut diagnostics = rules::run_rules(root, source, &line_index, config, &suppressions);

    let (mut naming_diagnostics, rename_plans) = if config.is_naming_rule_enabled() {
        if fix_naming {
            naming::run_naming_rules_with_renames(
                root,
                source,
                parsed.errors(),
                &line_index,
                options,
                &suppressions,
            )
        } else {
            (
                naming::run_naming_rules(root, source, &line_index, options, &suppressions, None),
                Vec::new(),
            )
        }
    } else {
        (Vec::new(), Vec::new())
    };

    // Never rewrite code the parser did not fully understand.
    if !parsed.errors().is_empty() {
        diagnostics.extend(naming_diagnostics);
        diagnostics.sort_by_key(|d| (d.range.start, d.range.end, d.rule_id));
        return LintResult {
            diagnostics,
            fixed_source: None,
            applied_fixes: 0,
        };
    }

    // 1. Select strictly non-overlapping CSL001–CSL015 fixes greedily in source order.
    let mut candidate_fixes: Vec<&LintFix> = diagnostics
        .iter()
        .filter(|d| is_auto_applicable(d))
        .filter_map(|d| d.fix.as_ref())
        .filter(|f| is_valid_edit_range(source, f.range))
        .collect();
    candidate_fixes.sort_by_key(|f| (f.range.start, f.range.end));

    let mut selected_edits: Vec<(TextRange, String)> = Vec::with_capacity(candidate_fixes.len());
    let mut applied_fixes = 0usize;

    for fix in candidate_fixes {
        let overlaps = selected_edits
            .last()
            .is_some_and(|(prev, _)| ranges_overlap(*prev, fix.range));
        if !overlaps {
            selected_edits.push((fix.range, fix.replacement.clone()));
            applied_fixes += 1;
        }
    }

    // 2. Atomically accept each IDE1006 rename plan only if ALL of its edits are valid
    //    and non-overlapping with every already-selected edit and with each other.
    if fix_naming {
        for plan in rename_plans {
            if plan.edits.is_empty() {
                continue;
            }
            let valid_and_disjoint = plan.edits.iter().all(|&r| is_valid_edit_range(source, r))
                && plan
                    .edits
                    .windows(2)
                    .all(|w| !ranges_overlap(w[0], w[1]))
                && plan.edits.iter().all(|&edit_range| {
                    selected_edits
                        .iter()
                        .all(|(existing, _)| !ranges_overlap(*existing, edit_range))
                });

            if !valid_and_disjoint {
                continue;
            }

            for edit_range in plan.edits {
                selected_edits.push((edit_range, plan.new_name.clone()));
            }
            if let Some(diag) = naming_diagnostics.get_mut(plan.diag_idx) {
                diag.fix = Some(LintFix {
                    description: plan.description,
                    range: plan.decl_range,
                    replacement: plan.new_name,
                });
            }
            applied_fixes += 1;
        }
    }

    diagnostics.extend(naming_diagnostics);
    diagnostics.sort_by_key(|d| (d.range.start, d.range.end, d.rule_id));

    if selected_edits.is_empty() {
        return LintResult {
            diagnostics,
            fixed_source: None,
            applied_fixes: 0,
        };
    }

    selected_edits.sort_by_key(|(range, _)| (range.start, range.end));
    let mut fixed = source.to_string();
    for (range, replacement) in selected_edits.iter().rev() {
        fixed.replace_range(range.start..range.end, replacement);
    }

    LintResult {
        diagnostics,
        fixed_source: Some(fixed),
        applied_fixes,
    }
}

fn is_valid_edit_range(source: &str, range: TextRange) -> bool {
    range.start <= range.end
        && range.end <= source.len()
        && source.is_char_boundary(range.start)
        && source.is_char_boundary(range.end)
}

fn ranges_overlap(a: TextRange, b: TextRange) -> bool {
    if a.is_empty() && b.is_empty() {
        a.start == b.start
    } else if a.is_empty() {
        b.start < a.start && a.start < b.end
    } else if b.is_empty() {
        a.start < b.start && b.start < a.end
    } else {
        a.start < b.end && b.start < a.end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn only_rule(rule_id: &str) -> LintConfig {
        let mut set = HashSet::new();
        set.insert(rule_id.to_string());
        LintConfig {
            disabled_rules: HashSet::new(),
            enabled_only: Some(set),
        }
    }

    fn rule_ids(diags: &[LintDiagnostic]) -> Vec<&'static str> {
        diags.iter().map(|d| d.rule_id).collect()
    }

    // =========================================================================
    // Catalog & Config tests
    // =========================================================================

    #[test]
    fn all_rules_catalog_has_15_unique_rules() {
        let catalog = all_rules();
        assert_eq!(catalog.len(), 15);

        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        for (i, rule) in catalog.iter().enumerate() {
            let expected_id = format!("CSL{:03}", i + 1);
            assert_eq!(rule.id, expected_id);
            assert!(ids.insert(rule.id));
            assert!(names.insert(rule.name));
            assert!(!rule.summary.is_empty());
        }
    }

    #[test]
    fn config_disabling_and_enabled_only_work_by_id_and_name() {
        let src = r#"
class C {
    public int MutableField;
    void M() {
        var now = DateTime.Now;
        GC.Collect();
    }
}
"#;
        let all = lint_str(src, &LintConfig::default());
        assert_eq!(rule_ids(&all), vec!["CSL011", "CSL006", "CSL007"]);

        let mut cfg = LintConfig::default();
        cfg.disabled_rules.insert("CSL006".to_string());
        cfg.disabled_rules
            .insert("no-public-mutable-field".to_string());
        assert!(!cfg.is_rule_enabled("CSL006"));
        assert!(!cfg.is_rule_enabled("CSL011"));
        assert!(cfg.is_rule_enabled("CSL007"));
        let filtered = lint_str(src, &cfg);
        assert_eq!(rule_ids(&filtered), vec!["CSL007"]);

        let only_csl006 = only_rule("prefer-utc-now");
        assert!(only_csl006.is_rule_enabled("CSL006"));
        assert!(!only_csl006.is_rule_enabled("CSL007"));
        let only_diags = lint_str(src, &only_csl006);
        assert_eq!(rule_ids(&only_diags), vec!["CSL006"]);
    }

    // =========================================================================
    // CSL001: no-async-void
    // =========================================================================

    #[test]
    fn csl001_flags_async_void_methods_and_local_functions() {
        let src = r#"
class Service {
    public async void FireAndForget() {
        await Task.Delay(10);
    }

    void Wrapper() {
        async void LocalHelper() {
            await Task.Yield();
        }
        LocalHelper();
    }
}
"#;
        let diags = lint_str(src, &only_rule("CSL001"));
        assert_eq!(diags.len(), 2);
        assert_eq!(diags[0].severity, LintSeverity::Warning);
        assert_eq!(diags[0].line, 3);
        assert_eq!(diags[1].line, 8);
    }

    #[test]
    fn csl001_allows_async_task_sync_void_and_event_handlers() {
        let src = r#"
class Window {
    public async Task DoWorkAsync() => await Task.Delay(10);
    public async ValueTask DoValueWorkAsync() => await Task.Delay(10);
    public void SyncMethod() {}

    // Standard event handlers are excluded
    private async void OnButtonClick(object sender, EventArgs e) {
        await Task.Delay(10);
    }

    private async void OnKeyDown(object? sender, System.Windows.Input.KeyEventArgs args) {
        await Task.Delay(10);
    }
}
"#;
        let diags = lint_str(src, &only_rule("CSL001"));
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    // =========================================================================
    // CSL002: no-empty-catch
    // =========================================================================

    #[test]
    fn csl002_flags_completely_empty_catch_blocks() {
        let src = r#"
class C {
    void M() {
        try { DoWork(); }
        catch { }

        try { DoWork(); }
        catch (Exception ex)
        {
        }
    }
}
"#;
        let diags = lint_str(src, &only_rule("CSL002"));
        assert_eq!(diags.len(), 2);
        assert_eq!(diags[0].line, 5);
        assert_eq!(diags[1].line, 8);
    }

    #[test]
    fn csl002_allows_non_empty_or_commented_catch_blocks() {
        let src = r#"
class C {
    void M() {
        try { DoWork(); }
        catch (Exception ex) { Log(ex); }

        try { DoWork(); }
        catch {
            // Intentionally ignored: best-effort cleanup
        }

        try { DoWork(); }
        catch { /* ignore transient error */ }
    }
}
"#;
        let diags = lint_str(src, &only_rule("CSL002"));
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    // =========================================================================
    // CSL003: no-blocking-async
    // =========================================================================

    #[test]
    fn csl003_flags_result_wait_and_getawaiter_getresult() {
        let src = r#"
class C {
    void M(Task<int> t, Task t2) {
        var a = t.Result;
        t2.Wait();
        var b = t.GetAwaiter().GetResult();
        var c = t.ConfigureAwait(false).GetAwaiter().GetResult();
        var s = t.Result.ToString();
    }
}
"#;
        let diags = lint_str(src, &only_rule("CSL003"));
        assert_eq!(diags.len(), 5, "diagnostics: {diags:?}");
        assert_eq!(diags[0].line, 4);
        assert_eq!(diags[1].line, 5);
        assert_eq!(diags[2].line, 6);
        assert_eq!(diags[3].line, 7);
        assert_eq!(diags[4].line, 8);
    }

    #[test]
    fn csl003_avoids_false_positives() {
        let src = r#"
class C {
    async Task M(Task<int> t, Dto dto, object gate) {
        var a = await t;
        dto.Result = 42;
        var name = nameof(t.Result);
        var built = builder.Result();
        Monitor.Wait(gate);
        var x = Task.FromResult(1);
        var custom = helper.GetResult();
    }
}
"#;
        let diags = lint_str(src, &only_rule("CSL003"));
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    #[test]
    fn csl003_ignores_result_and_wait_on_non_task_receivers() {
        let src = r#"
class C {
    void M(ActionExecutedContext context, SemaphoreSlim gate, ValidationResult validation) {
        var r = context.Result;
        var ok = validation.Result;
        gate.Wait();
        _event.Wait(100);
        process.Wait();
        var parsed = Parse(x).Result;
    }
    void N(ValueTask<int> pending) {
        var task = LoadAsync();
        var a = task.Result;
        var b = pending.Result;
        var c = _loadTask.Result;
        var d = tcs.Task.Result;
        Task.WhenAll(tasks).Wait();
        tasks[0].Wait();
    }
}
"#;
        let diags = lint_str(src, &only_rule("CSL003"));
        let lines: Vec<usize> = diags.iter().map(|d| d.line).collect();
        assert_eq!(lines, vec![13, 14, 15, 16, 17, 18], "{diags:?}");
    }

    // =========================================================================
    // CSL004: no-throw-ex
    // =========================================================================

    #[test]
    fn csl004_flags_throw_ex_and_autofixes_to_bare_throw() {
        let src = r#"class C {
    void M() {
        try {
            Run();
        } catch (InvalidOperationException ex) {
            Log(ex);
            throw ex;
        }
    }
}
"#;
        let res = lint_and_fix(src, &only_rule("CSL004"));
        assert_eq!(res.diagnostics.len(), 1);
        assert_eq!(res.diagnostics[0].severity, LintSeverity::Error);
        assert_eq!(res.diagnostics[0].line, 7);
        assert_eq!(res.applied_fixes, 1);

        let fixed = res.fixed_source.expect("should produce fixed source");
        assert!(fixed.contains("            throw;\n"));
        assert!(!fixed.contains("throw ex;"));

        // Verify idempotency after fix
        let second = lint_and_fix(&fixed, &only_rule("CSL004"));
        assert!(second.diagnostics.is_empty());
        assert_eq!(second.applied_fixes, 0);
        assert!(second.fixed_source.is_none());
    }

    #[test]
    fn csl004_allows_bare_throw_wrapping_other_var_and_lambda_in_catch() {
        let src = r#"
class C {
    void M(Exception outer) {
        throw outer;

        try {
            Run();
        } catch (Exception ex) {
            // Wrapping is valid
            if (cond1) throw new ApplicationException("failed", ex);
            // Different exception variable
            if (cond2) throw outer;
            // Bare throw is valid
            if (cond3) throw;
            // Inside a lambda, bare `throw;` is not valid C#
            Action a = () => { throw ex; };
            // Inside nested catch of different exception, outer `ex` cannot become bare `throw;`
            try { Cleanup(); } catch (IOException ioEx) { throw ex; }
            // Inside finally, bare `throw;` is illegal (CS0156)
            try { Cleanup(); } finally { if (cond4) throw ex; }
        }
    }
}
"#;
        let diags = lint_str(src, &only_rule("CSL004"));
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    // =========================================================================
    // CSL005: no-thread-sleep-in-async
    // =========================================================================

    #[test]
    fn csl005_flags_thread_sleep_in_async_method_lambda_and_local_fn() {
        let src = r#"
class C {
    async Task M() {
        Thread.Sleep(100);
        System.Threading.Thread.Sleep(TimeSpan.FromSeconds(1));
    }

    void SyncMethod() {
        Func<Task> f = async () => {
            Thread.Sleep(50);
            await Task.Yield();
        };

        async Task LocalAsync() {
            Thread.Sleep(10);
        }
    }
}
"#;
        let diags = lint_str(src, &only_rule("CSL005"));
        assert_eq!(diags.len(), 4);
        assert_eq!(diags[0].line, 4);
        assert_eq!(diags[1].line, 5);
        assert_eq!(diags[2].line, 10);
        assert_eq!(diags[3].line, 15);
    }

    #[test]
    fn csl005_allows_thread_sleep_in_sync_code_and_sync_lambda_inside_async() {
        let src = r#"
class C {
    void SyncMethod() {
        Thread.Sleep(100);
    }

    async Task AsyncMethod() {
        await Task.Delay(100);
        await Task.Run(() => {
            Thread.Sleep(100);
        });
        void SyncLocal() {
            Thread.Sleep(50);
        }
        SyncLocal();
    }
}
"#;
        let diags = lint_str(src, &only_rule("CSL005"));
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    // =========================================================================
    // CSL006: prefer-utc-now
    // =========================================================================

    #[test]
    fn csl006_flags_datetime_now_and_offers_but_never_auto_applies_utc_now() {
        let src = r#"class C {
    void M() {
        var a = DateTime.Now;
        var b = System.DateTime.Now;
        var c = global::System.DateTime.Now;
    }
}
"#;
        let res = lint_and_fix(src, &only_rule("CSL006"));
        assert_eq!(res.diagnostics.len(), 3);
        assert_eq!(res.diagnostics[0].severity, LintSeverity::Info);
        // Local time -> UTC changes behavior: the fix is a code action only.
        assert_eq!(res.applied_fixes, 0);
        assert!(res.fixed_source.is_none());
        assert!(res.diagnostics.iter().all(|d| !is_auto_applicable(d)));
        let fix = res.diagnostics[0].fix.as_ref().expect("code action fix");
        assert_eq!(fix.replacement, "UtcNow");
    }

    #[test]
    fn fixes_are_not_applied_to_files_with_syntax_errors() {
        let src = "class C {\n    void M() {\n        try { } catch (Exception ex) { throw ex; }\n        int x = (;\n    }\n}\n";
        let res = lint_and_fix(src, &only_rule("CSL004"));
        assert_eq!(res.diagnostics.len(), 1);
        assert_eq!(res.applied_fixes, 0);
        assert!(res.fixed_source.is_none());
    }

    #[test]
    fn csl006_allows_utc_now_datetimeoffset_and_nameof() {
        let src = r#"
class C {
    void M() {
        var a = DateTime.UtcNow;
        var b = DateTimeOffset.Now;
        var c = nameof(DateTime.Now);
        var d = clock.Now;
    }
}
"#;
        let diags = lint_str(src, &only_rule("CSL006"));
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    // =========================================================================
    // CSL007: no-gc-collect
    // =========================================================================

    #[test]
    fn csl007_flags_gc_collect() {
        let src = r#"
class C {
    void M() {
        GC.Collect();
        System.GC.Collect(2, GCCollectionMode.Forced);
    }
}
"#;
        let diags = lint_str(src, &only_rule("CSL007"));
        assert_eq!(diags.len(), 2);
        assert_eq!(diags[0].severity, LintSeverity::Warning);
    }

    #[test]
    fn csl007_allows_other_gc_methods_and_non_gc_collect() {
        let src = r#"
class C {
    void M(Collector collector) {
        GC.SuppressFinalize(this);
        var mem = GC.GetTotalMemory(false);
        collector.Collect();
    }
}
"#;
        let diags = lint_str(src, &only_rule("CSL007"));
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    // =========================================================================
    // CSL008: no-empty-destructor
    // =========================================================================

    #[test]
    fn csl008_flags_empty_destructor() {
        let src = r#"
class Resource {
    ~Resource() { }
}
"#;
        let diags = lint_str(src, &only_rule("CSL008"));
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].line, 3);
    }

    #[test]
    fn csl008_allows_non_empty_and_expression_bodied_destructor() {
        let src = r#"
class Resource1 {
    ~Resource1() {
        Dispose(false);
    }
}

class Resource2 {
    ~Resource2() => Dispose(false);
}
"#;
        let diags = lint_str(src, &only_rule("CSL008"));
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    // =========================================================================
    // CSL009: no-duplicate-using
    // =========================================================================

    #[test]
    fn csl009_flags_and_removes_duplicate_usings() {
        let src = "using System;\nusing System.Linq;\nusing System;\nusing System.Text;\nusing System.Linq;\n\nclass C {}\n";
        let res = lint_and_fix(src, &only_rule("CSL009"));
        assert_eq!(res.diagnostics.len(), 2);
        assert_eq!(res.diagnostics[0].line, 3);
        assert_eq!(res.diagnostics[1].line, 5);
        assert_eq!(res.applied_fixes, 2);

        let fixed = res.fixed_source.unwrap();
        assert_eq!(
            fixed,
            "using System;\nusing System.Linq;\nusing System.Text;\n\nclass C {}\n"
        );

        let second = lint_and_fix(&fixed, &only_rule("CSL009"));
        assert!(second.diagnostics.is_empty());
        assert_eq!(second.applied_fixes, 0);
    }

    #[test]
    fn csl009_respects_scopes_and_conditional_compilation_branches() {
        let src = r#"
using System;
using static System.Math;
using SysText = System.Text;

#if NET8_0_OR_GREATER
using System.Collections.Frozen;
#else
using System.Collections.Frozen;
#endif

namespace A {
    using System.IO;
}

namespace B {
    using System.IO;
}
"#;
        let diags = lint_str(src, &only_rule("CSL009"));
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    // =========================================================================
    // CSL010: no-goto
    // =========================================================================

    #[test]
    fn csl010_flags_label_goto_but_allows_goto_case_and_default() {
        let src = r#"
class C {
    void M(int x) {
        switch (x) {
            case 1:
                goto case 2;
            case 2:
                goto default;
            default:
                break;
        }

        if (x < 0) goto cleanup;
    cleanup:
        return;
    }
}
"#;
        let diags = lint_str(src, &only_rule("CSL010"));
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].severity, LintSeverity::Info);
        assert_eq!(diags[0].line, 13);
    }

    // =========================================================================
    // CSL011: no-public-mutable-field
    // =========================================================================

    #[test]
    fn csl011_flags_public_mutable_fields_and_allows_safe_fields() {
        let src = r#"
public class Sample {
    public int Count;
    public static string GlobalName = "a";

    public const int MaxCount = 100;
    public readonly int Id;
    public static readonly string Empty = "";
    private int _secret;
    internal int InternalCount;
    protected int ProtectedCount;
    public int Property { get; set; }
    public event Action? Changed;
}

public struct Point {
    public int X;
    public readonly int Y;
}
"#;
        let diags = lint_str(src, &only_rule("CSL011"));
        assert_eq!(diags.len(), 3, "diagnostics: {diags:?}");
        assert_eq!(diags[0].line, 3);
        assert_eq!(diags[1].line, 4);
        assert_eq!(diags[2].line, 17);
    }

    // =========================================================================
    // CSL012: no-empty-statement
    // =========================================================================

    #[test]
    fn csl012_flags_stray_semicolons_in_blocks_and_allows_for_loops() {
        let src = r#"
class C {
    void M() {
        int x = 1;;
        ;
        for (;;) {
            break;
        }
        for (int i = 0; i < 10; i++);
        while (Step());
    done:
        ;
    }
}
"#;
        let diags = lint_str(src, &only_rule("CSL012"));
        assert_eq!(diags.len(), 2, "diagnostics: {diags:?}");
        assert_eq!(diags[0].line, 4);
        assert_eq!(diags[1].line, 5);
    }

    // =========================================================================
    // CSL013: no-redundant-tostring-in-interpolation
    // =========================================================================

    #[test]
    fn csl013_flags_redundant_tostring_and_autofixes() {
        let src = r#"class C {
    void M(int x, object? y) {
        var a = $"Count: {x.ToString()}";
        var b = $@"Aligned: {x.ToString(),10} and {y?.ToString()}";
        var c = $$"""Raw: {{x.ToString()}}""";
    }
}
"#;
        let res = lint_and_fix(src, &only_rule("CSL013"));
        assert_eq!(res.diagnostics.len(), 4, "diagnostics: {:?}", res.diagnostics);
        assert_eq!(res.applied_fixes, 4);

        let fixed = res.fixed_source.unwrap();
        assert!(fixed.contains(r#"var a = $"Count: {x}";"#), "fixed:\n{fixed}");
        assert!(
            fixed.contains(r#"var b = $@"Aligned: {x,10} and {y}";"#),
            "fixed:\n{fixed}"
        );
        assert!(
            fixed.contains(r#"var c = $$"""Raw: {{x}}""";"#),
            "fixed:\n{fixed}"
        );

        let second = lint_and_fix(&fixed, &only_rule("CSL013"));
        assert!(second.diagnostics.is_empty());
        assert_eq!(second.applied_fixes, 0);
    }

    #[test]
    fn csl013_allows_formatted_tostring_non_interpolated_escaped_and_base() {
        let src = r#"
class C {
    void M(decimal price, int a, int b) {
        var s1 = $"Price: {price.ToString("N2")}";
        var s2 = $"Price: {price.ToString(CultureInfo.InvariantCulture)}";
        var s3 = "Not interpolated: {price.ToString()}";
        var s4 = $"Escaped: {{price.ToString()}}";
        var s5 = $"Base: {base.ToString()}";
        var s6 = $"Self: {ToString()}";
        var s7 = $"Concat: {a + b.ToString()}";
    }
}
"#;
        let diags = lint_str(src, &only_rule("CSL013"));
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    // =========================================================================
    // CSL014: no-using-httpclient
    // =========================================================================

    #[test]
    fn csl014_flags_using_httpclient_variants() {
        let src = r#"
class Api {
    async Task FetchAsync() {
        using var c1 = new HttpClient();
        using (var c2 = new System.Net.Http.HttpClient()) {
            await c2.GetStringAsync("https://example.com");
        }
        using (new HttpClient()) {
            DoWork();
        }
        using HttpClient c3 = new();
    }
}
"#;
        let diags = lint_str(src, &only_rule("CSL014"));
        assert_eq!(diags.len(), 4, "diagnostics: {diags:?}");
        assert_eq!(diags[0].line, 4);
        assert_eq!(diags[1].line, 5);
        assert_eq!(diags[2].line, 8);
        assert_eq!(diags[3].line, 11);
    }

    #[test]
    fn csl014_allows_factory_handler_and_unrelated_using_blocks() {
        let src = r#"
class Api {
    private static readonly HttpClient Shared = new HttpClient();

    async Task FetchAsync(IHttpClientFactory factory) {
        using var client = factory.CreateClient();
        using var handler = new HttpClientHandler();
        using var stream = await Shared.GetStreamAsync("https://example.com");
        using (var scope = CreateScope()) {
            // `new HttpClient()` inside body of an unrelated `using` is not a `using HttpClient`
            var separate = new HttpClient();
        }
    }
}
"#;
        let diags = lint_str(src, &only_rule("CSL014"));
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    // =========================================================================
    // CSL015: no-self-assignment
    // =========================================================================

    #[test]
    fn csl015_flags_identical_self_assignments() {
        let src = r#"
class C {
    int _v;
    void M(int x, int[] arr, int i) {
        x = x;
        this._v = this._v;
        arr[i] = arr[i];
    }
}
"#;
        let diags = lint_str(src, &only_rule("CSL015"));
        assert_eq!(diags.len(), 3, "diagnostics: {diags:?}");
        assert_eq!(diags[0].severity, LintSeverity::Error);
        assert_eq!(diags[0].line, 5);
        assert_eq!(diags[1].line, 6);
        assert_eq!(diags[2].line, 7);
    }

    #[test]
    fn csl015_allows_distinct_compound_initializers_and_side_effects() {
        let src = r#"
class Person {
    public string Name { get; set; }
    Person Clone(string Name, int x, int[] arr, int i) {
        this.Name = Name;
        x += x;
        arr[i++] = arr[i++];
        GetBox().Value = GetBox().Value;
        return new Person { Name = Name };
    }
}
"#;
        let diags = lint_str(src, &only_rule("CSL015"));
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    // =========================================================================
    // Suppressions: // csfmt-ignore, #pragma warning, <auto-generated>
    // =========================================================================

    #[test]
    fn csfmt_ignore_supports_same_line_previous_line_and_specific_rules() {
        let src = r#"
class C {
    void M() {
        var a = DateTime.Now; // csfmt-ignore
        // csfmt-ignore
        var b = DateTime.Now;
        // csfmt-ignore CSL006, CSL007
        var c = DateTime.Now;
        // csfmt-ignore CSL007 -- wrong rule, so CSL006 still triggers
        var d = DateTime.Now;
        // csfmt-ignore

        var e = DateTime.Now; // blank line broke adjacency, so this triggers
    }
}
"#;
        let diags = lint_str(src, &only_rule("CSL006"));
        assert_eq!(diags.len(), 2, "diagnostics: {diags:?}");
        assert_eq!(diags[0].line, 10);
        assert_eq!(diags[1].line, 13);
    }

    #[test]
    fn pragma_warning_disable_and_restore_work_for_specific_rules_and_all() {
        let src = r#"
class C {
    void M() {
#pragma warning disable CSL006
        var a = DateTime.Now;
        GC.Collect();
#pragma warning restore CSL006
        var b = DateTime.Now;

#pragma warning disable all
        var c = DateTime.Now;
        GC.Collect();
#pragma warning restore CSL007
        var d = DateTime.Now;
        GC.Collect();
#pragma warning restore all
        var e = DateTime.Now;
#pragma warning disable CS0168
        var f = DateTime.Now;
    }
}
"#;
        let diags = lint_str(src, &LintConfig::default());
        let summary: Vec<(&str, usize)> = diags.iter().map(|d| (d.rule_id, d.line)).collect();
        assert_eq!(
            summary,
            vec![
                ("CSL007", 6),
                ("CSL006", 8),
                ("CSL007", 15),
                ("CSL006", 17),
                ("CSL006", 19),
            ]
        );
    }

    #[test]
    fn skips_auto_generated_files_but_not_string_literals() {
        let auto_gen = r#"//------------------------------------------------------------------------------
// <auto-generated>
//     This code was generated by a tool.
// </auto-generated>
//------------------------------------------------------------------------------
using System;
using System;
class Gen {
    public int Mutable;
    void M() { GC.Collect(); }
}
"#;
        assert!(lint_str(auto_gen, &LintConfig::default()).is_empty());

        let self_closing = "// <auto-generated/>\nclass G { void M() { GC.Collect(); } }\n";
        assert!(lint_str(self_closing, &LintConfig::default()).is_empty());

        let not_auto_gen = r#"
class NotGen {
    void M() {
        var tag = "<auto-generated>";
        GC.Collect();
    }
}
"#;
        let diags = lint_str(not_auto_gen, &LintConfig::default());
        assert_eq!(rule_ids(&diags), vec!["CSL007"]);
    }

    // =========================================================================
    // Combined lint_and_fix + CRLF line/column accuracy
    // =========================================================================

    #[test]
    fn lint_and_fix_applies_multiple_fixes_safely_and_is_idempotent() {
        let src = "using System;\r\nusing System;\r\nclass C {\r\n    void M(int n) {\r\n        try {\r\n            var s = $\"{n.ToString()} at {DateTime.Now}\";\r\n        } catch (Exception ex) {\r\n            throw ex;\r\n        }\r\n    }\r\n}\r\n";

        let res = lint_and_fix(src, &LintConfig::default());
        assert_eq!(
            rule_ids(&res.diagnostics),
            vec!["CSL009", "CSL013", "CSL006", "CSL004"]
        );
        // Check 1-indexed line & column on CRLF input
        assert_eq!((res.diagnostics[0].line, res.diagnostics[0].column), (2, 1));
        assert_eq!((res.diagnostics[3].line, res.diagnostics[3].column), (8, 13));
        // CSL006 (local time -> UTC) is reported but never auto-applied.
        assert_eq!(res.applied_fixes, 3);

        let fixed = res.fixed_source.expect("expected fixed source");
        let expected = "using System;\r\nclass C {\r\n    void M(int n) {\r\n        try {\r\n            var s = $\"{n} at {DateTime.Now}\";\r\n        } catch (Exception ex) {\r\n            throw;\r\n        }\r\n    }\r\n}\r\n";
        assert_eq!(fixed, expected);

        // Idempotency check
        let rerun = lint_and_fix(&fixed, &LintConfig::default());
        assert_eq!(rule_ids(&rerun.diagnostics), vec!["CSL006"]);
        assert_eq!(rerun.applied_fixes, 0);
        assert!(rerun.fixed_source.is_none());
    }

    #[test]
    fn adjacent_fixes_in_interpolation_and_nested_interpolations_apply_cleanly() {
        let src = r#"class C {
    void M(int x) {
        var a = $"{DateTime.Now.ToString()}";
        var b = $"outer {$"inner {x.ToString()}"}";
    }
}
"#;
        let res = lint_and_fix(src, &LintConfig::default());
        assert_eq!(rule_ids(&res.diagnostics), vec!["CSL006", "CSL013", "CSL013"]);
        assert_eq!(res.applied_fixes, 2);
        let fixed = res.fixed_source.unwrap();
        assert!(fixed.contains(r#"var a = $"{DateTime.Now}";"#), "fixed:\n{fixed}");
        assert!(
            fixed.contains(r#"var b = $"outer {$"inner {x}"}";"#),
            "fixed:\n{fixed}"
        );
        assert_eq!(rule_ids(&lint_str(&fixed, &LintConfig::default())), vec!["CSL006"]);
    }

    #[test]
    fn stacked_and_inline_csfmt_ignore_do_not_bleed_unexpectedly() {
        let src = r#"class C {
    void M() {
        var a = DateTime.Now; // csfmt-ignore
        var b = DateTime.Now; // must NOT be suppressed by inline comment above

        // csfmt-ignore CSL006
        // csfmt-ignore CSL013
        var c = $"{DateTime.Now.ToString()}";
    }
}
"#;
        let diags = lint_str(src, &LintConfig::default());
        assert_eq!(diags.len(), 1, "diagnostics: {diags:?}");
        assert_eq!(diags[0].rule_id, "CSL006");
        assert_eq!(diags[0].line, 4);
    }

    #[test]
    fn duplicate_usings_across_file_scoped_nested_and_same_line() {
        let src = "using System;\nnamespace Demo;\nusing System;\n";
        let res = lint_and_fix(src, &only_rule("CSL009"));
        assert_eq!(res.diagnostics.len(), 1);
        assert_eq!(res.fixed_source.as_deref(), Some("using System;\nnamespace Demo;\n"));

        let same_line = "using System; using System;\nclass C {}\n";
        let res2 = lint_and_fix(same_line, &only_rule("CSL009"));
        assert_eq!(res2.diagnostics.len(), 1);
        let fixed2 = res2.fixed_source.unwrap();
        assert!(lint_str(&fixed2, &only_rule("CSL009")).is_empty());
    }

    #[test]
    fn resilient_on_empty_unicode_and_malformed_inputs() {
        let unicode_src = "class C {\n    void M() {\n        var msg = \"héllo 🚀\";\n        var t = n.ToString();\n    }\n}\n";
        let res = lint_and_fix(unicode_src, &LintConfig::default());
        assert_eq!(res.applied_fixes, 0);
        let interpolated = "class C {\n    void M() {\n        var msg = $\"héllo 🚀 {n.ToString()}\";\n    }\n}\n";
        let res = lint_and_fix(interpolated, &LintConfig::default());
        assert_eq!(res.applied_fixes, 1);
        assert!(res.fixed_source.unwrap().contains("$\"héllo 🚀 {n}\""));

        for malformed in ["", "   \n\t", "class { ??? \"unterminated", "catch ( { throw ex"] {
            let _ = lint_and_fix(malformed, &LintConfig::default());
        }
    }
}
