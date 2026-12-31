use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("csfmt_cli_test_{prefix}_{pid}_{id}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let full = self.path.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&full, content).expect("write test fixture");
        full
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn csfmt_cmd() -> Command {
    Command::new(env!("CARGO_BIN_EXE_csfmt"))
}

fn run_csfmt(args: &[&str]) -> Output {
    csfmt_cmd()
        .args(args)
        .output()
        .expect("failed to execute csfmt binary")
}

fn run_csfmt_with_stdin(args: &[&str], stdin_data: &str) -> Output {
    let mut child = csfmt_cmd()
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn csfmt binary");

    child
        .stdin
        .as_mut()
        .expect("stdin pipe")
        .write_all(stdin_data.as_bytes())
        .expect("write stdin");

    child.wait_with_output().expect("wait for csfmt")
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

#[test]
fn help_and_version_flags_work() {
    let help = run_csfmt(&["--help"]);
    assert_eq!(help.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&help.stdout);
    assert!(stdout.contains("whitespace"));
    assert!(stdout.contains("analyzers"));
    assert!(stdout.contains("style"));
    assert!(stdout.contains("lint"));
    assert!(stdout.contains("parse-check"));
    assert!(stdout.contains("inspect-dll"));
    assert!(stdout.contains("check-sema"));
    assert!(stdout.contains("lsp"));

    for sub in [
        "format",
        "style",
        "lint",
        "parse-check",
        "inspect-dll",
        "check-sema",
        "lsp",
    ] {
        let sub_help = run_csfmt(&[sub, "--help"]);
        assert_eq!(sub_help.status.code(), Some(0), "help failed for {sub}");
        let sub_out = String::from_utf8_lossy(&sub_help.stdout);
        match sub {
            "format" | "style" => {
                assert!(sub_out.contains("--include-razor"), "{sub} help:\n{sub_out}");
                assert!(sub_out.contains("--fix-naming"), "{sub} help:\n{sub_out}");
            }
            "lint" => {
                assert!(sub_out.contains("--fix-naming"), "lint help:\n{sub_out}");
            }
            _ => {}
        }
    }

    let version = run_csfmt(&["--version"]);
    assert_eq!(version.status.code(), Some(0));
    let ver_out = String::from_utf8_lossy(&version.stdout);
    assert!(ver_out.starts_with("csfmt "));
}

#[test]
fn whitespace_stdin_formats_and_respects_editorconfig() {
    let dir = TempDir::new("stdin");
    dir.write(
        ".editorconfig",
        "root = true\n[*.cs]\nindent_style = space\nindent_size = 2\nend_of_line = lf\ninsert_final_newline = true\n",
    );
    let virtual_file = dir.path().join("Sample.cs");

    let unformatted = "namespace Demo;\nclass Foo{\nint x=1+2;\n}\n";
    let out = run_csfmt_with_stdin(
        &[
            "whitespace",
            "--stdin",
            "--assume-filename",
            virtual_file.to_str().unwrap(),
        ],
        unformatted,
    );
    assert_eq!(out.status.code(), Some(0));
    let formatted = String::from_utf8_lossy(&out.stdout);
    assert!(formatted.contains("  int x = 1 + 2;"), "got:\n{formatted}");
    assert!(formatted.contains("class Foo\n{"), "got:\n{formatted}");

    // Verify idempotency with --verify-no-changes on stdin.
    let check_ok = run_csfmt_with_stdin(
        &[
            "whitespace",
            "--stdin",
            "--verify-no-changes",
            "--assume-filename",
            virtual_file.to_str().unwrap(),
        ],
        &formatted,
    );
    assert_eq!(check_ok.status.code(), Some(0));

    let check_dirty = run_csfmt_with_stdin(
        &[
            "whitespace",
            "--stdin",
            "--verify-no-changes",
            "--assume-filename",
            virtual_file.to_str().unwrap(),
        ],
        unformatted,
    );
    assert_eq!(check_dirty.status.code(), Some(2));
}

#[test]
fn whitespace_verify_no_changes_and_diff_do_not_modify_disk() {
    let dir = TempDir::new("diff");
    dir.write(
        ".editorconfig",
        "root = true\n[*.cs]\nindent_style = space\nindent_size = 4\nend_of_line = lf\ninsert_final_newline = true\n",
    );
    let dirty_src = "using System;\nclass C{\nvoid M(){int a=1+2;}\n}\n";
    let file_path = dir.write("Dirty.cs", dirty_src);
    // Ignored directory must be skipped.
    dir.write("obj/Generated.cs", "class Broken{int x=1;}\n");

    // 1. `--verify-no-changes --diff` returns exit 2, prints unified diff, leaves disk untouched.
    let out = run_csfmt(&[
        "whitespace",
        "--verify-no-changes",
        "--diff",
        "--jobs",
        "2",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(2));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("--- "), "expected unified diff header:\n{stdout}");
    assert!(stdout.contains("+++ "), "expected unified diff header:\n{stdout}");
    assert!(stdout.contains("@@ "), "expected hunk header:\n{stdout}");
    assert_eq!(fs::read_to_string(&file_path).unwrap(), dirty_src);

    // 2. `--diff` alone is preview-only: exit 0 and leaves disk untouched.
    let preview = run_csfmt(&["format", "--diff", dir.path().to_str().unwrap()]);
    assert_eq!(preview.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&preview.stdout).contains("@@ "));
    assert_eq!(fs::read_to_string(&file_path).unwrap(), dirty_src);

    // 3. Running format without `--diff` or `--verify-no-changes` updates file in place.
    let apply = run_csfmt(&[
        "--verbosity",
        "detailed",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(apply.status.code(), Some(0));
    let after = fs::read_to_string(&file_path).unwrap();
    assert_ne!(after, dirty_src);
    assert!(after.contains("int a = 1 + 2;"), "got:\n{after}");

    // 4. Subsequent `--verify-no-changes` exits 0.
    let recheck = run_csfmt(&["--verify-no-changes", dir.path().to_str().unwrap()]);
    assert_eq!(recheck.status.code(), Some(0));
}

#[test]
fn format_include_and_exclude_filters() {
    let dir = TempDir::new("filters");
    dir.write(
        ".editorconfig",
        "root = true\n[*.cs]\nindent_style = space\nindent_size = 4\ncsharp_style_namespace_declarations = file_scoped:warning\n",
    );
    let keep = dir.write(
        "src/Keep.cs",
        "namespace Demo\n{\n    public class Keep\n    {\n    }\n}\n",
    );
    let skip = dir.write("src/Skip.g.cs", "class Skip{int x=1;}\n");

    // Like `dotnet format`, `--include` / `--exclude` take multiple values, so the
    // workspace path goes first.
    let out = run_csfmt(&[
        "format",
        dir.path().to_str().unwrap(),
        "--include",
        "**/*.cs",
        "--exclude",
        "**/*.g.cs",
    ]);
    assert_eq!(out.status.code(), Some(0));
    let keep_after = fs::read_to_string(&keep).unwrap();
    assert!(
        keep_after.contains("namespace Demo;"),
        "expected file-scoped namespace (code style runs in `csfmt format`):\n{keep_after}"
    );
    assert_eq!(fs::read_to_string(&skip).unwrap(), "class Skip{int x=1;}\n");
}

#[test]
fn format_names_the_enabled_diagnostics_it_does_not_fix() {
    let dir = TempDir::new("unfixed");
    dir.write(
        "A.csproj",
        "<Project Sdk=\"Microsoft.NET.Sdk\">\n  <PropertyGroup>\n    <TargetFramework>net10.0</TargetFramework>\n  </PropertyGroup>\n</Project>\n",
    );
    dir.write(
        ".editorconfig",
        "root = true\n[*.cs]\ncsharp_prefer_braces = true:warning\n\
         csharp_style_implicit_object_creation_when_type_is_apparent = true:warning\n\
         dotnet_diagnostic.CA1822.severity = warning\n",
    );
    dir.write("A.cs", "class C\n{\n    int M(bool b)\n    {\n        if (b) return 1;\n        return 0;\n    }\n}\n");
    let project = dir.path().join("A.csproj");
    let out = run_csfmt(&[project.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("csfmt does not fix IDE0090, CA1822, which the configuration enables at --severity warn"),
        "{stderr}"
    );
    // `dotnet format style` runs no analyzers: only IDE0090 is left.
    let out = run_csfmt(&["style", project.to_str().unwrap()]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("csfmt does not fix IDE0090, which"), "{stderr}");
    // `--exclude-diagnostics` and `-v q` silence it.
    let out = run_csfmt(&[project.to_str().unwrap(), "--exclude-diagnostics", "IDE0090", "CA1822"]);
    assert!(!String::from_utf8_lossy(&out.stderr).contains("does not fix"));
    let out = run_csfmt(&[project.to_str().unwrap(), "-v", "q"]);
    assert!(!String::from_utf8_lossy(&out.stderr).contains("does not fix"));
}

#[test]
fn lint_list_rules_json_filtering_and_fix() {
    let rules_text = run_csfmt(&["lint", "--list-rules"]);
    assert_eq!(rules_text.status.code(), Some(0));
    let rules_stdout = String::from_utf8_lossy(&rules_text.stdout);
    assert!(rules_stdout.contains("CSL001"));
    assert!(rules_stdout.contains("CSL015"));
    assert!(rules_stdout.contains("no-async-void"));

    let rules_json = run_csfmt(&["lint", "--list-rules", "--format", "json"]);
    assert_eq!(rules_json.status.code(), Some(0));
    let rules_json_out = String::from_utf8_lossy(&rules_json.stdout);
    assert!(rules_json_out.trim().starts_with('['));
    assert!(rules_json_out.contains("\"id\":\"CSL004\""));

    let dir = TempDir::new("lint");
    let sample = dir.write(
        "Bad.cs",
        "using System;\nusing System;\nclass Bad\n{\n    void Run()\n    {\n        var t = DateTime.Now;\n        try { } catch (Exception ex) { throw ex; }\n    }\n}\n",
    );

    // JSON output with diagnostics -> exit code 2 (error/warning present).
    let lint_json = run_csfmt(&[
        "lint",
        "--format",
        "json",
        "--jobs",
        "2",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(lint_json.status.code(), Some(2));
    let json_out = String::from_utf8_lossy(&lint_json.stdout);
    assert!(json_out.contains("\"files_scanned\": 1"), "got:\n{json_out}");
    assert!(json_out.contains("\"rule_id\":\"CSL004\""), "got:\n{json_out}");
    assert!(json_out.contains("\"rule_id\":\"CSL006\""), "got:\n{json_out}");
    assert!(json_out.contains("\"rule_id\":\"CSL009\""), "got:\n{json_out}");

    // `--only` + `--disable` filtering.
    let only_out = run_csfmt(&[
        "lint",
        "--only",
        "CSL006",
        "--format",
        "json",
        dir.path().to_str().unwrap(),
    ]);
    // CSL006 is Info severity: without --check, exit code is 0!
    assert_eq!(only_out.status.code(), Some(0));
    let only_json = String::from_utf8_lossy(&only_out.stdout);
    assert!(only_json.contains("\"rule_id\":\"CSL006\""));
    assert!(!only_json.contains("\"rule_id\":\"CSL004\""));

    // With `--check`, Info severity still yields exit code 2.
    let only_check = run_csfmt(&[
        "lint",
        "--only",
        "CSL006",
        "--check",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(only_check.status.code(), Some(2));

    // `--fix` repairs CSL004 and CSL009 cleanly and exits 0; CSL006 (local time -> UTC)
    // changes behavior, so it is only offered as an editor code action.
    let fixed = run_csfmt(&["lint", "--fix", dir.path().to_str().unwrap()]);
    assert_eq!(fixed.status.code(), Some(0));
    let fixed_src = fs::read_to_string(&sample).unwrap();
    assert!(fixed_src.contains("DateTime.Now"), "got:\n{fixed_src}");
    assert!(fixed_src.contains("throw;"), "got:\n{fixed_src}");
    assert!(!fixed_src.contains("throw ex;"), "got:\n{fixed_src}");
    assert_eq!(fixed_src.matches("using System;").count(), 1);
}

#[test]
fn parse_check_reports_throughput_and_syntax_errors() {
    let corpus = workspace_root().join("fixtures/csharp_corpus");
    let ok = run_csfmt(&[
        "parse-check",
        "--jobs",
        "2",
        corpus.to_str().unwrap(),
    ]);
    assert_eq!(
        ok.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&ok.stdout),
        String::from_utf8_lossy(&ok.stderr)
    );
    let stdout = String::from_utf8_lossy(&ok.stdout);
    assert!(stdout.contains("100.0%"), "got: {stdout}");
    assert!(stdout.contains("MB/s"), "got: {stdout}");
    assert!(stdout.contains("files/s"), "got: {stdout}");
    assert!(stdout.contains("syntax errors: 0"), "got: {stdout}");

    // Syntax error case with `--show-errors` returns exit code 2.
    let dir = TempDir::new("parse_err");
    dir.write("Broken.cs", "public class Broken { void M( { }\n");
    let bad = run_csfmt(&[
        "parse-check",
        "--show-errors",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(bad.status.code(), Some(2));
    let bad_out = String::from_utf8_lossy(&bad.stdout);
    assert!(bad_out.contains("Broken.cs:"), "got:\n{bad_out}");
    assert!(bad_out.contains("syntax error:"), "got:\n{bad_out}");
}

#[test]
fn check_sema_reports_stats_unused_usings_and_var_hints() {
    let dir = TempDir::new("sema");
    dir.write(
        "Models.cs",
        "namespace App.Models;\npublic class User\n{\n    public string Name { get; set; } = \"\";\n}\n",
    );
    dir.write(
        "Dead.cs",
        "namespace App.Dead;\npublic class Ghost { }\n",
    );
    dir.write(
        "App.cs",
        "using App.Models;\nusing App.Dead;\nusing External.Mystery;\n\nnamespace App;\n\npublic class Runner\n{\n    public string Run()\n    {\n        var user = new User();\n        var name = user.Name;\n        return name;\n    }\n}\n",
    );

    let out = run_csfmt(&[
        "check-sema",
        "--var-hints",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Workspace: 3 file(s)"), "got:\n{stdout}");
    assert!(
        stdout.contains("[confident] unused using `using App.Dead;`"),
        "got:\n{stdout}"
    );
    assert!(
        stdout.contains("[unverified] unused using `using External.Mystery;`"),
        "got:\n{stdout}"
    );
    assert!(
        stdout.contains("var user : User [apparent]"),
        "got:\n{stdout}"
    );
    assert!(
        stdout.contains("var name : string [inferred]"),
        "got:\n{stdout}"
    );

    // With `--check`, confident unused usings return exit code 2.
    let check_out = run_csfmt(&["check-sema", "--check", dir.path().to_str().unwrap()]);
    assert_eq!(check_out.status.code(), Some(2));
}

#[test]
fn inspect_dll_handles_real_assembly_and_errors() {
    let missing = run_csfmt(&["inspect-dll", "/nonexistent/missing.dll"]);
    assert_eq!(missing.status.code(), Some(1));

    let linq_dll = csfmt_config::discover_dotnet_sdk_dlls(None)
        .into_iter()
        .find(|p| p.file_name().and_then(|n| n.to_str()) == Some("System.Linq.dll"));
    if let Some(linq_dll) = linq_dll {
        let out = run_csfmt(&[
            "inspect-dll",
            linq_dll.to_str().unwrap(),
            "--namespace",
            "System.Linq",
            "--extensions-only",
        ]);
        assert_eq!(out.status.code(), Some(0));
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("Assembly:          System.Linq"), "got:\n{stdout}");
        assert!(stdout.contains("System.Linq.Enumerable.Where"), "got:\n{stdout}");
    }
}

#[test]
fn whitespace_csproj_no_restore_globalconfig_and_json_report() {
    let dir = TempDir::new("csproj_report");
    dir.write(
        "MyGlobal.globalconfig",
        "is_global = true\nindent_style = space\nindent_size = 2\nend_of_line = lf\ninsert_final_newline = true\n",
    );
    let csproj = dir.write(
        "App.csproj",
        r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <TargetFramework>net10.0</TargetFramework>
  </PropertyGroup>
  <ItemGroup>
    <GlobalAnalyzerConfigFiles Include="MyGlobal.globalconfig" />
    <Compile Remove="Excluded.cs" />
  </ItemGroup>
</Project>
"#,
    );
    let dirty_src = "namespace Demo;\nclass App{\nint x=1+2;\n}\n";
    let app_cs = dir.write("App.cs", dirty_src);
    let excluded_cs = dir.write("Excluded.cs", "class Excluded{int y=1;}\n");
    let report_json = dir.path().join("out/report.json");

    // 1. Verify --no-restore --verify-no-changes --report <out.json> on .csproj
    let check = run_csfmt(&[
        "whitespace",
        csproj.to_str().unwrap(),
        "--no-restore",
        "--verify-no-changes",
        "--report",
        report_json.to_str().unwrap(),
    ]);
    assert_eq!(
        check.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&check.stderr)
    );
    assert!(report_json.is_file(), "expected JSON report file to exist");
    let report_text = fs::read_to_string(&report_json).unwrap();
    assert!(report_text.trim().starts_with('['), "got:\n{report_text}");
    assert!(
        report_text.contains("\"FileName\": \"App.cs\""),
        "got:\n{report_text}"
    );
    assert!(
        report_text.contains("\"FilePath\":"),
        "got:\n{report_text}"
    );
    assert!(
        report_text.contains("\"FileChanges\": ["),
        "got:\n{report_text}"
    );
    assert!(
        report_text.contains("\"LineNumber\":"),
        "got:\n{report_text}"
    );
    assert!(
        report_text.contains("\"CharNumber\":"),
        "got:\n{report_text}"
    );
    // Whitespace fixes use the `dotnet format` id and message shape.
    assert!(
        report_text.contains("\"DiagnosticId\": \"WHITESPACE\""),
        "got:\n{report_text}"
    );
    assert!(
        report_text.contains("\"FormatDescription\": \"Fix whitespace formatting."),
        "got:\n{report_text}"
    );
    assert!(
        report_text.contains("\"FormatDescription\":"),
        "got:\n{report_text}"
    );
    // `<Compile Remove="Excluded.cs" />` must not appear in report!
    assert!(
        !report_text.contains("Excluded.cs"),
        "Excluded.cs should be omitted by <Compile Remove>:\n{report_text}"
    );

    // 2. Directory report target ending with `/` writes `format-report.json` inside it.
    let report_dir = dir.path().join("report_dir");
    let report_dir_arg = format!("{}/", report_dir.display());
    let check_dir = run_csfmt(&[
        "whitespace",
        csproj.to_str().unwrap(),
        "--no-restore",
        "--verify-no-changes",
        "--report",
        &report_dir_arg,
    ]);
    assert_eq!(check_dir.status.code(), Some(2));
    assert!(
        report_dir.join("format-report.json").is_file(),
        "expected format-report.json inside directory"
    );

    // 3. Formatting applies `.globalconfig` (indent_size = 2) and leaves Excluded.cs untouched.
    let apply = run_csfmt(&["whitespace", csproj.to_str().unwrap(), "--no-restore"]);
    assert_eq!(apply.status.code(), Some(0));
    let formatted = fs::read_to_string(&app_cs).unwrap();
    assert!(
        formatted.contains("  int x = 1 + 2;"),
        "expected 2-space indent from .globalconfig:\n{formatted}"
    );
    assert_eq!(
        fs::read_to_string(&excluded_cs).unwrap(),
        "class Excluded{int y=1;}\n"
    );
}

#[test]
fn style_subcommand_applies_expression_bodied_usings_and_braces_but_not_var() {
    let dir = TempDir::new("style_sub");
    dir.write(
        ".editorconfig",
        r#"root = true
[*.cs]
indent_style = space
indent_size = 4
end_of_line = lf
insert_final_newline = true
dotnet_sort_system_directives_first = true
csharp_style_var_when_type_is_apparent = true:warning
csharp_style_expression_bodied_methods = true:warning
csharp_prefer_braces = true:warning
"#,
    );
    let file = dir.write(
        "Sample.cs",
        r#"using Zeta;
using System;
using Alpha;

namespace Demo;

public class Sample
{
    public int Double(int x)
    {
        return x * 2;
    }

    public void Run(bool flag)
    {
        Sample item = new Sample();
        if (flag)
            System.Console.WriteLine(item);
    }
}
"#,
    );

    let out = run_csfmt(&["style", file.to_str().unwrap()]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let after = fs::read_to_string(&file).unwrap();
    // Using sorting: System first, then Alpha, then Zeta.
    let sys_idx = after.find("using System;").expect("using System;");
    let alpha_idx = after.find("using Alpha;").expect("using Alpha;");
    let zeta_idx = after.find("using Zeta;").expect("using Zeta;");
    assert!(
        sys_idx < alpha_idx && alpha_idx < zeta_idx,
        "expected sorted usings:\n{after}"
    );
    // Expression-bodied method.
    assert!(
        after.contains("public int Double(int x) => x * 2;"),
        "expected expression-bodied method:\n{after}"
    );
    // `var` preferences need semantic analysis: `csfmt style` leaves them (`dotnet format
    // style` binds the types).
    assert!(
        after.contains("Sample item = new Sample();"),
        "expected the explicit type to stay:\n{after}"
    );
    // `prefer_braces` wraps single-line `if` body in braces.
    assert!(
        after.contains("if (flag)\n        {\n            System.Console.WriteLine(item);\n        }"),
        "expected braces around if statement:\n{after}"
    );
}

#[test]
fn style_remove_unused_usings_removes_confident_and_preserves_used() {
    let dir = TempDir::new("style_unused_usings");
    dir.write(
        ".editorconfig",
        "root = true\n[*.cs]\nindent_style = space\nindent_size = 4\nend_of_line = lf\ninsert_final_newline = true\n",
    );
    dir.write(
        "Models.cs",
        "namespace App.Models;\n\npublic class Order\n{\n}\n",
    );
    dir.write(
        "Dead.cs",
        "namespace App.Dead;\n\npublic class Ghost\n{\n}\n",
    );
    let consumer = dir.write(
        "Consumer.cs",
        r#"using App.Dead;
using App.Models;
using Unknown.ThirdParty;

namespace App;

public class Consumer
{
    public Order Create()
    {
        return new Order();
    }
}
"#,
    );

    let report_path = dir.path().join("usings-report.json");
    let out = run_csfmt(&[
        "style",
        "--remove-unused-usings",
        "--report",
        report_path.to_str().unwrap(),
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let after = fs::read_to_string(&consumer).unwrap();
    assert!(
        !after.contains("using App.Dead;"),
        "expected confident unused using `App.Dead` to be removed:\n{after}"
    );
    assert!(
        after.contains("using App.Models;"),
        "expected used `App.Models` to be preserved:\n{after}"
    );
    assert!(
        after.contains("using Unknown.ThirdParty;"),
        "expected unverified external using to be preserved safely:\n{after}"
    );

    let report = fs::read_to_string(&report_path).unwrap();
    assert!(
        report.contains("\"DiagnosticId\": \"IDE0005\""),
        "expected IDE0005 in report:\n{report}"
    );
}

#[test]
fn lint_reports_ide1006_from_editorconfig_and_respects_no_naming() {
    let dir = TempDir::new("lint_naming");
    dir.write(
        ".editorconfig",
        r#"root = true
[*.cs]
dotnet_naming_rule.interfaces_should_be_begins_with_i.severity = warning
dotnet_naming_rule.interfaces_should_be_begins_with_i.symbols = interface_symbols
dotnet_naming_rule.interfaces_should_be_begins_with_i.style = begins_with_i

dotnet_naming_symbols.interface_symbols.applicable_kinds = interface
dotnet_naming_symbols.interface_symbols.applicable_accessibilities = *

dotnet_naming_style.begins_with_i.required_prefix = I
dotnet_naming_style.begins_with_i.capitalization = pascal_case
"#,
    );
    dir.write(
        "Service.cs",
        "namespace Demo;\n\npublic interface BadService\n{\n    void Execute();\n}\n",
    );

    // 1. Default `csfmt lint` reports IDE1006 and exits 2 (warning).
    let out = run_csfmt(&["lint", dir.path().to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(2));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("[IDE1006]") && stdout.contains("Naming rule violation: Missing prefix: 'I'"),
        "expected IDE1006 diagnostic for BadService:\n{stdout}"
    );

    // 2. JSON output includes IDE1006.
    let json_out = run_csfmt(&["lint", "--format", "json", dir.path().to_str().unwrap()]);
    assert_eq!(json_out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&json_out.stdout).contains("\"rule_id\":\"IDE1006\""));

    // 3. `--no-naming` suppresses IDE1006 cleanly and exits 0.
    let no_naming = run_csfmt(&["lint", "--no-naming", dir.path().to_str().unwrap()]);
    assert_eq!(
        no_naming.status.code(),
        Some(0),
        "stdout: {}",
        String::from_utf8_lossy(&no_naming.stdout)
    );
    assert!(!String::from_utf8_lossy(&no_naming.stdout).contains("IDE1006"));

    // 4. `csfmt style --verify-no-changes --severity error` filters out warning IDE1006,
    //    whereas `--severity warn` reports it and exits 2!
    let style_err_only = run_csfmt(&[
        "style",
        "--verify-no-changes",
        "--severity",
        "error",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(
        style_err_only.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&style_err_only.stderr)
    );

    let style_warn = run_csfmt(&[
        "style",
        "--verify-no-changes",
        "--severity",
        "warn",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(style_warn.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&style_warn.stderr).contains("warning IDE1006: "),
        "stderr: {}",
        String::from_utf8_lossy(&style_warn.stderr)
    );
}

#[test]
fn verbosity_aliases_and_folder_flag_handle_ambiguous_workspaces() {
    let dir = TempDir::new("verbosity_folder");
    dir.write(
        "A.csproj",
        "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><TargetFramework>net10.0</TargetFramework></PropertyGroup></Project>\n",
    );
    dir.write(
        "B.csproj",
        "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><TargetFramework>net10.0</TargetFramework></PropertyGroup></Project>\n",
    );
    dir.write("Clean.cs", "namespace Demo;\n\npublic class Clean\n{\n}\n");
    dir.write("target/Ignored.cs", "class Ignored{int x=1;}\n");
    dir.write("node_modules/Ignored2.cs", "class Ignored2{int x=1;}\n");

    // 1. Without `--folder`, multiple `.csproj` files in the directory are dotnet's error.
    let ambig = run_csfmt(&["whitespace", "--verify-no-changes", dir.path().to_str().unwrap()]);
    assert_eq!(ambig.status.code(), Some(1));
    let ambig_err = String::from_utf8_lossy(&ambig.stderr);
    assert!(
        ambig_err.contains("Multiple MSBuild project files found in"),
        "expected dotnet's ambiguous workspace error:\n{ambig_err}"
    );

    // 2. With `--folder`, every `dotnet format` verbosity alias works and skips target/ & node_modules/.
    for level in [
        "q",
        "quiet",
        "m",
        "minimal",
        "n",
        "normal",
        "d",
        "detailed",
        "diag",
        "diagnostic",
    ] {
        let out = run_csfmt(&[
            "whitespace",
            "--folder",
            "--verify-no-changes",
            "--verbosity",
            level,
            dir.path().to_str().unwrap(),
        ]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "verbosity '{level}' failed; stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // Diagnostic verbosity prints workspace discovery and cache details.
    let diag = run_csfmt(&[
        "whitespace",
        "--folder",
        "--verify-no-changes",
        "-v",
        "diag",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(diag.status.code(), Some(0));
    let diag_err = String::from_utf8_lossy(&diag.stderr);
    assert!(
        diag_err.contains("workspace Folder") && diag_err.contains("cached config dir"),
        "expected diagnostic output:\n{diag_err}"
    );
}

#[test]
fn check_sema_auto_discovers_dotnet_sdk_on_corpus_csproj() {
    if csfmt_config::find_dotnet_sdk_root().is_none() {
        return;
    }

    let csproj = workspace_root().join("fixtures/csharp_corpus/Corpus.csproj");
    let out = run_csfmt(&[
        "check-sema",
        "--check",
        "-v",
        "detailed",
        csproj.to_str().unwrap(),
    ]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "expected exit 0 on Corpus.csproj without --ref-dir\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        !stdout.contains("0 assembly(ies)"),
        "expected SDK assemblies to be loaded:\n{stdout}"
    );
    assert!(
        stdout.contains("Unused usings: 0 total"),
        "expected zero unused usings on Corpus.csproj:\n{stdout}"
    );
    assert!(
        stderr.contains("auto-discovered") && stderr.contains("reference DLL(s)"),
        "expected detailed auto-ref log on stderr:\n{stderr}"
    );
}

#[test]
fn style_remove_unused_usings_auto_discovers_sdk_and_respects_no_auto_refs() {
    if csfmt_config::find_dotnet_sdk_root().is_none() {
        return;
    }

    let dir = TempDir::new("style_auto_refs");
    dir.write(
        ".editorconfig",
        "root = true\n[*.cs]\nindent_style = space\nindent_size = 4\nend_of_line = lf\ninsert_final_newline = true\n",
    );
    let source = r#"using System.Linq;
using System.Text;

namespace Demo;

public class QueryDemo
{
    public object Filter(int[] items)
    {
        return items.Where(x => x > 0);
    }
}
"#;
    let file = dir.write("QueryDemo.cs", source);

    // 1. With `--no-auto-refs`, no SDK DLLs are loaded, so `System.Text` is unverified
    //    and safely preserved.
    let opt_out = run_csfmt(&[
        "style",
        "--remove-unused-usings",
        "--no-auto-refs",
        file.to_str().unwrap(),
    ]);
    assert_eq!(
        opt_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&opt_out.stderr)
    );
    let after_opt_out = fs::read_to_string(&file).unwrap();
    assert!(
        after_opt_out.contains("using System.Text;"),
        "expected --no-auto-refs to preserve unverified `System.Text`:\n{after_opt_out}"
    );
    assert!(
        after_opt_out.contains("using System.Linq;"),
        "expected `System.Linq` to be preserved:\n{after_opt_out}"
    );

    // 2. Without `--ref-dir` (default `auto_refs = true`), SDK DLLs are auto-discovered:
    //    `using System.Text;` is confidently removed while `using System.Linq;` is preserved!
    let auto_run = run_csfmt(&[
        "style",
        "--remove-unused-usings",
        "-v",
        "detailed",
        file.to_str().unwrap(),
    ]);
    let auto_stderr = String::from_utf8_lossy(&auto_run.stderr);
    assert_eq!(
        auto_run.status.code(),
        Some(0),
        "stderr:\n{auto_stderr}"
    );
    assert!(
        auto_stderr.contains("auto-discovered") && auto_stderr.contains("reference DLL(s)"),
        "expected auto-discovered DLL count in detailed stderr:\n{auto_stderr}"
    );

    let after_auto = fs::read_to_string(&file).unwrap();
    assert!(
        !after_auto.contains("using System.Text;"),
        "expected unused `using System.Text;` to be removed via auto-refs:\n{after_auto}"
    );
    assert!(
        after_auto.contains("using System.Linq;"),
        "expected used `using System.Linq;` (via `.Where(...)`) to be preserved:\n{after_auto}"
    );
}

#[test]
fn razor_explicit_file_stdin_and_include_razor_folder() {
    let dir = TempDir::new("razor_cli");
    dir.write(
        ".editorconfig",
        "root = true\n[*]\nindent_style = space\nindent_size = 4\nend_of_line = lf\n",
    );

    let html_header = "@page \"/counter\"\n\n<h1>Counter</h1>\n\n<p role=\"status\">Current count: @currentCount</p>\n<button class=\"btn btn-primary\" @onclick=\"IncrementCount\">Click me</button>\n\n";
    let messy_razor = format!(
        "{html_header}@code {{\nprivate int currentCount=0;\nprivate void IncrementCount(){{currentCount=currentCount+1;}}\n}}\n"
    );

    // 1. Explicit `.razor` file path formats automatically without `--include-razor`.
    let counter_path = dir.write("Counter.razor", &messy_razor);
    let out = run_csfmt(&["whitespace", counter_path.to_str().unwrap()]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let formatted_counter = fs::read_to_string(&counter_path).unwrap();
    assert!(
        formatted_counter.starts_with(html_header),
        "HTML markup must remain untouched:\n{formatted_counter}"
    );
    assert!(
        formatted_counter.contains("private int currentCount = 0;"),
        "expected formatted @code field:\n{formatted_counter}"
    );
    assert!(
        formatted_counter.contains("currentCount = currentCount + 1;"),
        "expected formatted @code statement:\n{formatted_counter}"
    );

    // Idempotency check on explicit `.razor` file.
    let recheck = run_csfmt(&[
        "whitespace",
        "--verify-no-changes",
        counter_path.to_str().unwrap(),
    ]);
    assert_eq!(
        recheck.status.code(),
        Some(0),
        "expected formatted Counter.razor to be idempotent; stderr: {}",
        String::from_utf8_lossy(&recheck.stderr)
    );

    // 2. `--stdin --assume-filename Counter.razor` formats with `format_razor_str`.
    let stdin_out = run_csfmt_with_stdin(
        &[
            "whitespace",
            "--stdin",
            "--assume-filename",
            counter_path.to_str().unwrap(),
        ],
        &messy_razor,
    );
    assert_eq!(stdin_out.status.code(), Some(0));
    let stdin_formatted = String::from_utf8_lossy(&stdin_out.stdout);
    assert_eq!(stdin_formatted.as_ref(), formatted_counter);

    let stdin_recheck = run_csfmt_with_stdin(
        &[
            "whitespace",
            "--stdin",
            "--verify-no-changes",
            "--assume-filename",
            counter_path.to_str().unwrap(),
        ],
        &stdin_formatted,
    );
    assert_eq!(stdin_recheck.status.code(), Some(0));

    // 3. Folder scanning skips `.razor`/`.cshtml` by default and includes them with `--include-razor`.
    let folder = TempDir::new("razor_folder");
    folder.write(
        ".editorconfig",
        "root = true\n[*]\nindent_style = space\nindent_size = 4\nend_of_line = lf\n",
    );
    let cs_file = folder.write("Plain.cs", "class Plain{int x=1+2;}\n");
    let widget_razor = folder.write("Pages/Widget.razor", &messy_razor);
    let cshtml_header = "<div>@GetTitle()</div>\n\n";
    let messy_cshtml = format!(
        "{cshtml_header}@functions {{\npublic string GetTitle(){{return \"Hello\";}}\n}}\n"
    );
    let index_cshtml = folder.write("Views/Index.cshtml", &messy_cshtml);
    let ignored_razor = folder.write("obj/Ignored.razor", &messy_razor);

    // Without `--include-razor`, only `.cs` is formatted.
    let legacy = run_csfmt(&["whitespace", "--folder", folder.path().to_str().unwrap()]);
    assert_eq!(legacy.status.code(), Some(0));
    assert!(
        fs::read_to_string(&cs_file)
            .unwrap()
            .contains("int x = 1 + 2;")
    );
    assert_eq!(fs::read_to_string(&widget_razor).unwrap(), messy_razor);
    assert_eq!(fs::read_to_string(&index_cshtml).unwrap(), messy_cshtml);

    // With `--include-razor`, `.razor` and `.cshtml` are formatted while `obj/` stays ignored.
    let with_razor = run_csfmt(&[
        "whitespace",
        "--folder",
        "--include-razor",
        folder.path().to_str().unwrap(),
    ]);
    assert_eq!(
        with_razor.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&with_razor.stderr)
    );
    let widget_after = fs::read_to_string(&widget_razor).unwrap();
    assert!(widget_after.starts_with(html_header));
    assert!(widget_after.contains("private int currentCount = 0;"));

    let cshtml_after = fs::read_to_string(&index_cshtml).unwrap();
    assert!(
        cshtml_after.starts_with(cshtml_header),
        "cshtml HTML must remain untouched:\n{cshtml_after}"
    );
    assert!(
        cshtml_after.contains("public string GetTitle()"),
        "expected formatted @functions block:\n{cshtml_after}"
    );
    assert_eq!(
        fs::read_to_string(&ignored_razor).unwrap(),
        messy_razor,
        "obj/Ignored.razor must be skipped"
    );

    // Idempotent check across the entire folder with `--include-razor`.
    let folder_recheck = run_csfmt(&[
        "whitespace",
        "--folder",
        "--include-razor",
        "--verify-no-changes",
        folder.path().to_str().unwrap(),
    ]);
    assert_eq!(
        folder_recheck.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&folder_recheck.stderr)
    );
}

#[test]
fn fix_naming_renames_private_field_in_lint_and_style() {
    let editorconfig = r#"root = true
[*.cs]
indent_style = space
indent_size = 4
end_of_line = lf
insert_final_newline = true

dotnet_naming_rule.private_fields_underscore.severity = warning
dotnet_naming_rule.private_fields_underscore.symbols = private_fields
dotnet_naming_rule.private_fields_underscore.style = underscore_camel

dotnet_naming_symbols.private_fields.applicable_kinds = field
dotnet_naming_symbols.private_fields.applicable_accessibilities = private

dotnet_naming_style.underscore_camel.required_prefix = _
dotnet_naming_style.underscore_camel.capitalization = camel_case
"#;

    let sample_cs = r#"namespace Demo;

public class Counter
{
    private int count;

    public void Increment()
    {
        count++;
    }

    public int GetCount()
    {
        return count;
    }
}
"#;

    // 1. `csfmt lint --fix --fix-naming` renames `count` -> `_count` across declaration & uses.
    let lint_dir = TempDir::new("lint_fix_naming");
    lint_dir.write(".editorconfig", editorconfig);
    let lint_file = lint_dir.write("Counter.cs", sample_cs);

    let before = run_csfmt(&["lint", lint_file.to_str().unwrap()]);
    assert_eq!(before.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&before.stdout).contains("[IDE1006]"));

    let lint_fix = run_csfmt(&["lint", "--fix", "--fix-naming", lint_file.to_str().unwrap()]);
    assert_eq!(
        lint_fix.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&lint_fix.stdout),
        String::from_utf8_lossy(&lint_fix.stderr)
    );
    let after_lint = fs::read_to_string(&lint_file).unwrap();
    assert!(
        after_lint.contains("private int _count;"),
        "expected renamed field declaration:\n{after_lint}"
    );
    assert!(
        after_lint.contains("_count++;"),
        "expected renamed field increment:\n{after_lint}"
    );
    assert!(
        after_lint.contains("return _count;"),
        "expected renamed field return:\n{after_lint}"
    );

    // `--fix-naming` alone implies `--fix` in `csfmt lint`.
    let implied_file = lint_dir.write("CounterImplied.cs", sample_cs);
    let lint_implied = run_csfmt(&["lint", "--fix-naming", implied_file.to_str().unwrap()]);
    assert_eq!(
        lint_implied.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&lint_implied.stdout),
        String::from_utf8_lossy(&lint_implied.stderr)
    );
    assert!(
        fs::read_to_string(&implied_file)
            .unwrap()
            .contains("private int _count;")
    );

    // 2. `csfmt style --fix-naming` renames `count` -> `_count` while NOT running `CSL*` fixes.
    let style_dir = TempDir::new("style_fix_naming");
    style_dir.write(".editorconfig", editorconfig);
    let style_src = r#"using System;

namespace Demo;

public class StyleCounter
{
    private int count;

    public int Next()
    {
        var now = DateTime.Now;
        count = count + 1;
        return count + now.Second;
    }
}
"#;
    let style_file = style_dir.write("StyleCounter.cs", style_src);

    // Preview with `--diff --verify-no-changes` reports exit 2 and leaves disk untouched.
    let preview = run_csfmt(&[
        "style",
        "--fix-naming",
        "--diff",
        "--verify-no-changes",
        style_file.to_str().unwrap(),
    ]);
    assert_eq!(preview.status.code(), Some(2));
    let preview_diff = String::from_utf8_lossy(&preview.stdout);
    assert!(
        preview_diff.contains("+    private int _count;"),
        "expected diff to include rename:\n{preview_diff}"
    );
    assert_eq!(fs::read_to_string(&style_file).unwrap(), style_src);

    // Apply `csfmt style --fix-naming` to disk.
    let style_apply = run_csfmt(&["style", "--fix-naming", style_file.to_str().unwrap()]);
    assert_eq!(
        style_apply.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&style_apply.stderr)
    );
    let after_style = fs::read_to_string(&style_file).unwrap();
    assert!(
        after_style.contains("private int _count;"),
        "expected renamed private field in style mode:\n{after_style}"
    );
    assert!(
        after_style.contains("_count = _count + 1;") || after_style.contains("_count += 1;"),
        "expected renamed field references in style mode:\n{after_style}"
    );
    assert!(
        after_style.contains("return _count + now.Second;"),
        "expected renamed field in return:\n{after_style}"
    );
    // `CSL006` (`DateTime.Now` -> `DateTime.UtcNow`) must NOT have been applied by `csfmt style`.
    assert!(
        after_style.contains("DateTime.Now"),
        "CSL* lint fixes must stay disabled during `csfmt style --fix-naming`:\n{after_style}"
    );

    // Subsequent `csfmt style --verify-no-changes` exits 0 (no remaining IDE1006 warnings).
    let style_recheck = run_csfmt(&[
        "style",
        "--verify-no-changes",
        style_file.to_str().unwrap(),
    ]);
    assert_eq!(
        style_recheck.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&style_recheck.stderr)
    );
}

#[test]
fn lsp_accepts_stdio_flag_and_answers_initialize_handshake() {
    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{}}}"#;
    let shutdown = r#"{"jsonrpc":"2.0","id":2,"method":"shutdown"}"#;
    let exit = r#"{"jsonrpc":"2.0","method":"exit"}"#;
    let payload = format!(
        "Content-Length: {}\r\n\r\n{}Content-Length: {}\r\n\r\n{}Content-Length: {}\r\n\r\n{}",
        init.len(),
        init,
        shutdown.len(),
        shutdown,
        exit.len(),
        exit,
    );

    let out = run_csfmt_with_stdin(&["lsp", "--stdio"], &payload);
    assert_eq!(
        out.status.code(),
        Some(0),
        "expected `csfmt lsp --stdio` to exit 0; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("documentFormattingProvider") && stdout.contains("Content-Length:"),
        "expected LSP initialize response on stdout:\n{stdout}"
    );
}

// =============================================================================
// `dotnet format` parity: severity gating, generated code, syntax errors, options
// =============================================================================

const BRACELESS_SRC: &str = "class C\n{\n    void M(bool b)\n    {\n        if (b) System.Console.WriteLine();\n    }\n}\n";

#[test]
fn style_only_fixes_rules_at_or_above_severity_threshold() {
    let dir = TempDir::new("sev_gate");
    dir.write(
        ".editorconfig",
        "root = true\n[*.cs]\nindent_style = space\nindent_size = 4\nend_of_line = lf\ncsharp_prefer_braces = true:suggestion\n",
    );
    let file = dir.write("A.cs", BRACELESS_SRC);

    // `:suggestion` is below the default `warn` threshold: nothing changes.
    let out = run_csfmt(&["style", dir.path().to_str().unwrap(), "--folder"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(fs::read_to_string(&file).unwrap(), BRACELESS_SRC);

    // `--severity error` keeps it unchanged too.
    let out = run_csfmt(&["style", dir.path().to_str().unwrap(), "--folder", "--severity", "error"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(fs::read_to_string(&file).unwrap(), BRACELESS_SRC);

    // `--severity info` applies it.
    let out = run_csfmt(&["style", dir.path().to_str().unwrap(), "--folder", "--severity", "info"]);
    assert_eq!(out.status.code(), Some(0));
    let after = fs::read_to_string(&file).unwrap();
    assert!(after.contains("if (b)\n        {"), "got:\n{after}");
}

#[test]
fn diagnostics_and_exclude_diagnostics_filter_fixes() {
    let dir = TempDir::new("diag_filter");
    dir.write(
        ".editorconfig",
        "root = true\n[*.cs]\nindent_style = space\nindent_size = 4\ncsharp_prefer_braces = true:warning\n",
    );
    let file = dir.write("A.cs", BRACELESS_SRC);

    let out = run_csfmt(&["style", dir.path().to_str().unwrap(), "--folder", "--exclude-diagnostics", "IDE0011"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(fs::read_to_string(&file).unwrap(), BRACELESS_SRC);

    let out = run_csfmt(&["style", dir.path().to_str().unwrap(), "--folder", "--diagnostics", "IDE0040"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(fs::read_to_string(&file).unwrap(), BRACELESS_SRC);

    let out = run_csfmt(&["style", dir.path().to_str().unwrap(), "--folder", "--diagnostics", "IDE0011"]);
    assert_eq!(out.status.code(), Some(0));
    assert_ne!(fs::read_to_string(&file).unwrap(), BRACELESS_SRC);
}

#[test]
fn files_with_syntax_errors_are_formatted_around_them_unless_skipped() {
    let dir = TempDir::new("syntax_skip");
    dir.write(".editorconfig", "root = true\n[*.cs]\nindent_style = space\nindent_size = 4\n");
    let broken = "class C\n{\n      void M( {\n  int x =   1;\n   }\n}\n";
    let file = dir.write("Broken.cs", broken);

    let out = run_csfmt(&["whitespace", dir.path().to_str().unwrap(), "--folder", "--skip-syntax-errors"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(fs::read_to_string(&file).unwrap(), broken);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("not formatted"), "stderr: {stderr}");

    // Like `dotnet format`, the default formats what it can (never changing a token).
    // (dotnet says nothing about them; csfmt notes them at `-v detailed`.)
    let out = run_csfmt(&["whitespace", dir.path().to_str().unwrap(), "--folder", "-v", "d"]);
    assert_eq!(out.status.code(), Some(0));
    let formatted = fs::read_to_string(&file).unwrap();
    assert_ne!(formatted, broken);
    assert_eq!(
        formatted.split_whitespace().collect::<String>(),
        broken.split_whitespace().collect::<String>()
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("formatted around them"), "stderr: {stderr}");

    // `--allow-syntax-errors` is still accepted.
    let out = run_csfmt(&["whitespace", dir.path().to_str().unwrap(), "--folder", "--allow-syntax-errors"]);
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn generated_file_names_are_skipped_unless_include_generated() {
    let dir = TempDir::new("generated_names");
    dir.write(".editorconfig", "root = true\n[*.cs]\nindent_style = space\nindent_size = 4\n");
    let messy = "class C{int x=1;}\n";
    let names = ["Form1.Designer.cs", "Model.g.cs", "Api.generated.cs", "View.g.i.cs", "TemporaryGeneratedFile_1.cs"];
    for name in names {
        dir.write(name, messy);
    }
    let normal = dir.write("Normal.cs", messy);

    let out = run_csfmt(&["whitespace", dir.path().to_str().unwrap(), "--folder"]);
    assert_eq!(out.status.code(), Some(0));
    for name in names {
        assert_eq!(fs::read_to_string(dir.path().join(name)).unwrap(), messy, "{name} must be skipped");
    }
    assert_ne!(fs::read_to_string(&normal).unwrap(), messy);

    let out = run_csfmt(&["whitespace", dir.path().to_str().unwrap(), "--folder", "--include-generated"]);
    assert_eq!(out.status.code(), Some(0));
    for name in names {
        assert_ne!(fs::read_to_string(dir.path().join(name)).unwrap(), messy, "{name} must be formatted");
    }
}

#[test]
fn editorconfig_generated_code_overrides_heuristics() {
    let dir = TempDir::new("generated_cfg");
    dir.write(
        ".editorconfig",
        "root = true\n[*.cs]\nindent_style = space\nindent_size = 4\n[Legacy.cs]\ngenerated_code = true\n[*.g.cs]\ngenerated_code = false\n",
    );
    let messy = "class C{int x=1;}\n";
    let legacy = dir.write("Legacy.cs", messy);
    let gen_file = dir.write("Model.g.cs", messy);

    let out = run_csfmt(&["whitespace", dir.path().to_str().unwrap(), "--folder"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(fs::read_to_string(&legacy).unwrap(), messy);
    assert_ne!(fs::read_to_string(&gen_file).unwrap(), messy);
}

#[test]
fn implicit_workspace_requires_solution_or_project_like_dotnet_format() {
    let dir = TempDir::new("implicit_ws");
    let messy = "class C{int x=1;}\n";
    let file = dir.write("A.cs", messy);

    let out = csfmt_cmd()
        .current_dir(dir.path())
        .output()
        .expect("run csfmt");
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains(
        "Unhandled exception: System.IO.FileNotFoundException: Could not find a MSBuild project file or solution file in"
    ));
    assert_eq!(fs::read_to_string(&file).unwrap(), messy);

    // `--folder` opts into formatting the directory.
    let out = csfmt_cmd()
        .current_dir(dir.path())
        .args(["--folder"])
        .output()
        .expect("run csfmt");
    assert_eq!(out.status.code(), Some(0));
    assert_ne!(fs::read_to_string(&file).unwrap(), messy);
}

#[test]
fn analyzers_subcommand_fails_with_explanation() {
    let out = run_csfmt(&["analyzers"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("does not run third-party analyzers"));
}

#[test]
fn style_ide0005_removes_unused_usings_when_enabled_by_severity() {
    let dir = TempDir::new("ide0005_sev");
    dir.write(
        ".editorconfig",
        "root = true\n[*.cs]\nindent_style = space\nindent_size = 4\ndotnet_diagnostic.IDE0005.severity = warning\n",
    );
    let file = dir.write(
        "A.cs",
        "using System;\nusing System.Text;\n\nclass C\n{\n    void M() => Console.WriteLine();\n}\n",
    );
    let out = run_csfmt(&["style", dir.path().to_str().unwrap(), "--folder"]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let after = fs::read_to_string(&file).unwrap();
    assert!(!after.contains("System.Text"), "got:\n{after}");
    assert!(after.contains("using System;"), "got:\n{after}");
}

#[test]
fn only_active_preprocessor_branches_are_formatted_like_dotnet_format() {
    // Expected outputs captured from `dotnet format whitespace` (SDK 10.0.401): `--folder`
    // has no symbols; a project uses its first target framework in Debug plus
    // `DefineConstants`. Inactive branches (including their `#region`s) are untouched.
    let source = r#"namespace N
{
    class C
    {
#if NET8_0
          void A( ) { }
#elif NETSTANDARD2_0
          void B( ) { }
#else
          void Z( ) { }
#endif
#if DEBUG
          void D( ) { }
#endif
#if MYSYM
          void M( ) { }
#endif
#if NET6_0_OR_GREATER
          void G( ) { }
#endif
#if NET8_0_OR_GREATER
#region R
          void H( ) { }
#endregion
#endif
          void Always( ) { }
    }
}
"#;
    let folder_expected = r#"namespace N
{
    class C
    {
#if NET8_0
          void A( ) { }
#elif NETSTANDARD2_0
          void B( ) { }
#else
        void Z() { }
#endif
#if DEBUG
          void D( ) { }
#endif
#if MYSYM
          void M( ) { }
#endif
#if NET6_0_OR_GREATER
          void G( ) { }
#endif
#if NET8_0_OR_GREATER
#region R
          void H( ) { }
#endregion
#endif
        void Always() { }
    }
}
"#;
    let project_expected = r#"namespace N
{
    class C
    {
#if NET8_0
          void A( ) { }
#elif NETSTANDARD2_0
        void B() { }
#else
          void Z( ) { }
#endif
#if DEBUG
        void D() { }
#endif
#if MYSYM
        void M() { }
#endif
#if NET6_0_OR_GREATER
          void G( ) { }
#endif
#if NET8_0_OR_GREATER
#region R
          void H( ) { }
#endregion
#endif
        void Always() { }
    }
}
"#;
    let csproj = r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <TargetFrameworks>netstandard2.0;net8.0</TargetFrameworks>
    <DefineConstants>$(DefineConstants);MYSYM</DefineConstants>
  </PropertyGroup>
</Project>
"#;
    let editorconfig = "root = true\n[*.cs]\nindent_style = space\nindent_size = 4\nend_of_line = lf\n";

    let folder = TempDir::new("pp_folder");
    folder.write(".editorconfig", editorconfig);
    let file = folder.write("A.cs", source);
    let out = run_csfmt(&["whitespace", folder.path().to_str().unwrap(), "--folder"]);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(fs::read_to_string(&file).unwrap(), folder_expected);

    let project = TempDir::new("pp_project");
    project.write(".editorconfig", editorconfig);
    let file = project.write("A.cs", source);
    let csproj_path = project.write("P.csproj", csproj);
    let out = run_csfmt(&["whitespace", csproj_path.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(fs::read_to_string(&file).unwrap(), project_expected);

    // `--define` adds symbols (here on top of the empty folder set).
    let defined = TempDir::new("pp_define");
    defined.write(".editorconfig", editorconfig);
    let file = defined.write("A.cs", "class C\n{\n#if FOO\n      int a;\n#endif\n}\n");
    let out = run_csfmt(&["whitespace", defined.path().to_str().unwrap(), "--folder", "--define", "FOO"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(fs::read_to_string(&file).unwrap(), "class C\n{\n#if FOO\n    int a;\n#endif\n}\n");
}

#[test]
fn style_gives_partial_types_the_accessibility_of_their_other_parts() {
    // `dotnet format style P.csproj` (SDK 10.0.401) output: IDE0040's fix gives a part
    // without accessibility the merged symbol's, which another file of the project states
    // (`X`, `S`, `Z<T>.N2`), else the default (`Y`, `W`, `Z`, `Z<T>.N3`).
    let cases = [
        ("A.cs", "namespace P.Q\n{\n    public partial class X { }\n    partial class Y { }\n    public partial class Z<T>\n    {\n        protected internal partial class N2 { }\n        partial class N3 { }\n    }\n    partial struct S { }\n    sealed partial class W { }\n}\n", "namespace P.Q\n{\n    public partial class X { }\n    internal partial class Y { }\n    public partial class Z<T>\n    {\n        protected internal partial class N2 { }\n        private partial class N3 { }\n    }\n    public partial struct S { }\n    internal sealed partial class W { }\n}\n"),
        ("B.cs", "namespace P.Q;\n\npartial class X { }\npartial class Z<T>\n{\n    partial class N2 { }\n    partial class N3 { }\n}\npublic partial struct S { }\npartial class Z { }\n", "namespace P.Q;\n\npublic partial class X { }\npublic partial class Z<T>\n{\n    protected internal partial class N2 { }\n    private partial class N3 { }\n}\npublic partial struct S { }\ninternal partial class Z { }\n"),
        ("C.cs", "namespace P\n{\n    namespace Q\n    {\n        static partial class W { }\n    }\n}\n", "namespace P\n{\n    namespace Q\n    {\n        internal static partial class W { }\n    }\n}\n"),
    ];
    let project = TempDir::new("partial_accessibility");
    project.write(
        ".editorconfig",
        "root = true\n[*.cs]\nend_of_line = lf\ndotnet_style_require_accessibility_modifiers = always:warning\ndotnet_diagnostic.IDE0040.severity = warning\n",
    );
    project.write(
        "P.csproj",
        "<Project Sdk=\"Microsoft.NET.Sdk\">\n  <PropertyGroup><TargetFramework>net10.0</TargetFramework></PropertyGroup>\n</Project>\n",
    );
    let paths: Vec<_> = cases.iter().map(|(name, input, _)| project.write(name, input)).collect();
    let out = run_csfmt(&["style", project.path().join("P.csproj").to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    for (path, (_, _, expected)) in paths.iter().zip(&cases) {
        assert_eq!(&fs::read_to_string(path).unwrap(), expected, "{}", path.display());
    }
}

#[test]
fn solution_documents_use_the_first_build_that_compiles_them() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): a document is formatted once,
    // with the symbols of the first build that compiles it, in solution order then target
    // framework order. A missing project is skipped with a warning (exit code unchanged).
    const SYMS: [&str; 4] = ["IN_A", "IN_B", "NET8_0", "NET10_0"];
    let source: String = SYMS
        .iter()
        .map(|s| format!("#if {s}\nclass  {s} {{ }}\n#endif\n"))
        .chain(["class  Always { }\n".to_string()])
        .collect();
    let expected = |active: &[&str]| -> String {
        SYMS.iter()
            .map(|s| {
                let space = if active.contains(s) { " " } else { "  " };
                format!("#if {s}\nclass{space}{s} {{ }}\n#endif\n")
            })
            .chain(["class Always { }\n".to_string()])
            .collect()
    };
    let a_csproj = r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <TargetFrameworks>net8.0;net10.0</TargetFrameworks>
    <DefineConstants>$(DefineConstants);IN_A</DefineConstants>
  </PropertyGroup>
  <ItemGroup>
    <Compile Remove="Later.cs" />
    <Compile Include="Later.cs" Condition="$(TargetFramework.StartsWith('net10'))" />
    <Compile Include="../Shared/Linked.cs" />
  </ItemGroup>
</Project>
"#;
    let b_csproj = r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <TargetFramework>net8.0</TargetFramework>
    <DefineConstants>$(DefineConstants);IN_B</DefineConstants>
  </PropertyGroup>
  <ItemGroup><Compile Include="../Shared/Linked.cs" /></ItemGroup>
</Project>
"#;
    let entry = |name: &str, path: &str, n: u32| {
        format!(
            "Project(\"{{9A19103F-16F7-4668-BE54-9A1E7A4F7556}}\") = \"{name}\", \"{path}\", \
             \"{{00000000-0000-0000-0000-00000000000{n}}}\"\nEndProject\n"
        )
    };
    for (order, linked_by) in [(["A", "B"], ["IN_A", "NET8_0"]), (["B", "A"], ["IN_B", "NET8_0"])] {
        let dir = TempDir::new("first_build");
        dir.write(".editorconfig", "root = true\n[*.cs]\nend_of_line = lf\n");
        dir.write("A/A.csproj", a_csproj);
        dir.write("B/B.csproj", b_csproj);
        let plain = dir.write("A/Plain.cs", &source);
        let later = dir.write("A/Later.cs", &source);
        let linked = dir.write("Shared/Linked.cs", &source);
        let mut sln = String::from("Microsoft Visual Studio Solution File, Format Version 12.00\n");
        sln.push_str(&entry("Missing", "Missing\\Missing.csproj", 0));
        for (i, p) in order.iter().enumerate() {
            sln.push_str(&entry(p, &format!("{p}\\{p}.csproj"), i as u32 + 1));
        }
        let sln_path = dir.write("s.sln", &sln);
        let sln_arg = sln_path.to_str().unwrap();

        let out = run_csfmt(&["whitespace", sln_arg, "--verify-no-changes"]);
        assert_eq!(out.status.code(), Some(2), "{}", String::from_utf8_lossy(&out.stderr));
        let out = run_csfmt(&["whitespace", sln_arg, "-v", "diag"]);
        assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(String::from_utf8_lossy(&out.stderr).contains("Project file not found:"));
        assert_eq!(fs::read_to_string(&plain).unwrap(), expected(&["IN_A", "NET8_0"]));
        assert_eq!(fs::read_to_string(&later).unwrap(), expected(&["IN_A", "NET10_0"]));
        assert_eq!(fs::read_to_string(&linked).unwrap(), expected(&linked_by));
    }
}

#[test]
fn utf16_and_legacy_encoded_files_are_formatted_and_keep_their_encoding() {
    let dir = TempDir::new("encodings");
    // `end_of_line` pins the line breaks of rewritten whitespace (the platform newline
    // otherwise, like `dotnet format`).
    dir.write(
        ".editorconfig",
        "root = true\n[*.cs]\nindent_style = space\nindent_size = 4\nend_of_line = lf\n",
    );
    let messy = "class C{\n// caf\u{e9} \u{20ac}\nint x=1;}\n";
    let expected = "class C\n{\n    // caf\u{e9} \u{20ac}\n    int x = 1;\n}\n";

    let utf16: Vec<u8> = [0xFF, 0xFE]
        .into_iter()
        .chain(messy.encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    let utf16_path = dir.path().join("Utf16.cs");
    fs::write(&utf16_path, &utf16).unwrap();
    // `é` and `€` in Windows-1252 (not valid UTF-8).
    let legacy = messy.replace('\u{e9}', "\u{1}").replace('\u{20ac}', "\u{2}");
    let legacy: Vec<u8> = legacy
        .bytes()
        .map(|b| match b {
            1 => 0xE9,
            2 => 0x80,
            b => b,
        })
        .collect();
    let legacy_path = dir.path().join("Legacy.cs");
    fs::write(&legacy_path, &legacy).unwrap();

    let out = run_csfmt(&["whitespace", dir.path().to_str().unwrap(), "--folder"]);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));

    let utf16_out = fs::read(&utf16_path).unwrap();
    assert_eq!(&utf16_out[..2], &[0xFF, 0xFE]);
    let units: Vec<u16> = utf16_out[2..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| u16::from_le_bytes(pair))
        .collect();
    assert_eq!(String::from_utf16(&units).unwrap(), expected);

    // Roslyn decodes invalid UTF-8 with the ANSI code page: Windows-1252 on Windows (written
    // back byte for byte), UTF-8 elsewhere, whose invalid bytes become U+FFFD.
    let legacy_out = fs::read(&legacy_path).unwrap();
    if cfg!(windows) {
        assert!(legacy_out.contains(&0xE9) && legacy_out.contains(&0x80));
        assert!(String::from_utf8_lossy(&legacy_out).starts_with("class C\n{\n    // caf"));
    } else {
        assert_eq!(
            String::from_utf8(legacy_out).unwrap(),
            expected.replace(['\u{e9}', '\u{20ac}'], "\u{FFFD}")
        );
    }

    // No temporary files are left behind by the atomic writes.
    let names: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(names.iter().all(|n| !n.contains("csfmt-tmp")), "{names:?}");
}

#[test]
fn rewritten_whitespace_uses_the_platform_newline_without_end_of_line() {
    // Like `dotnet format` (Roslyn writes `Environment.NewLine`): in a CRLF file formatted
    // on macOS/Linux, only the reformatted spans get LF; on Windows nothing changes.
    let dir = TempDir::new("platform_newline");
    dir.write(".editorconfig", "root = true\n[*.cs]\nindent_style = space\nindent_size = 4\n");
    let file = dir.write("A.cs", "class C\r\n{\r\n    int a;\r\n      int b;\r\n    int c;\r\n}\r\n");
    let out = run_csfmt(&["whitespace", dir.path().to_str().unwrap(), "--folder"]);
    assert_eq!(out.status.code(), Some(0));
    let expected = if cfg!(windows) {
        "class C\r\n{\r\n    int a;\r\n    int b;\r\n    int c;\r\n}\r\n"
    } else {
        "class C\r\n{\r\n    int a;\n    int b;\r\n    int c;\r\n}\r\n"
    };
    assert_eq!(fs::read_to_string(&file).unwrap(), expected);
}

/// Writes project `App` and a package folder as `dotnet restore` leaves them.
fn write_package_sources_fixture(dir: &TempDir) {
    const BAD: &str = "class C\n{\n    void M( ) { }\n}\n";
    dir.write(".editorconfig", "root = true\n[*.cs]\nend_of_line = lf\n");
    dir.write(
        "App/App.csproj",
        r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <TargetFrameworks>net10.0;net8.0</TargetFrameworks>
    <UseFeature>yes</UseFeature>
  </PropertyGroup>
  <ItemGroup>
    <Compile Remove="$(NuGetPackageRoot)p/1.0.0/src/RemovedByProject.cs" />
  </ItemGroup>
</Project>
"#,
    );
    dir.write("App/Own.cs", "class Own { }\n");
    let content = |tfm: &str| {
        format!(
            r#"  <ItemGroup Condition=" '$(TargetFramework)' == '{tfm}' AND '$(ExcludeRestorePackageImports)' != 'true' ">
    <Compile Include="$(NuGetPackageRoot)p/1.0.0/contentFiles/cs/{tfm}/Content.cs" Condition="Exists('$(NuGetPackageRoot)p/1.0.0/contentFiles/cs/{tfm}/Content.cs')" />
    <Compile Include="$(NuGetPackageRoot)p/1.0.0/contentFiles/cs/{tfm}/Gen.g.cs" />
  </ItemGroup>
"#
        )
    };
    let import = |ext: &str| {
        format!(
            r#"  <ImportGroup Condition=" '$(ExcludeRestorePackageImports)' != 'true' ">
    <Import Project="$(NuGetPackageRoot)p/1.0.0/build/p.{ext}" Condition="Exists('$(NuGetPackageRoot)p/1.0.0/build/p.{ext}')" />
  </ImportGroup>
"#
        )
    };
    dir.write(
        "App/obj/App.csproj.nuget.g.props",
        &format!(
            "\u{feff}<Project>\n  <PropertyGroup>\n    <NuGetPackageRoot>$(MSBuildThisFileDirectory)../../packages/</NuGetPackageRoot>\n  </PropertyGroup>\n{}{}{}</Project>\n",
            content("net10.0"),
            content("net8.0"),
            import("props")
        ),
    );
    dir.write(
        "App/obj/App.csproj.nuget.g.targets",
        &format!("\u{feff}<Project>\n{}</Project>\n", import("targets")),
    );
    let item = |name: &str, condition: &str| {
        format!(
            "<Compile Include=\"$(MSBuildThisFileDirectory)../src/{name}.cs\" Condition=\"{condition}\" />"
        )
    };
    dir.write(
        "packages/p/1.0.0/build/p.props",
        &format!(
            "<Project><ItemGroup>{}{}{}</ItemGroup></Project>",
            // The project sets the property later: items see its final value.
            item("Feature", "'$(UseFeature)' == 'yes'"),
            item("NotUsed", "'$(UseFeature)' != 'yes'"),
            item("RemovedByProject", "true"),
        ),
    );
    dir.write(
        "packages/p/1.0.0/build/p.targets",
        &format!(
            "<Project><ItemGroup>{}</ItemGroup><Target Name=\"T\"><ItemGroup>{}</ItemGroup></Target></Project>",
            item("Net8Only", "'$(TargetFramework)' == 'net8.0'"),
            item("InTarget", "true"),
        ),
    );
    for name in ["Feature", "NotUsed", "RemovedByProject", "Net8Only", "InTarget"] {
        dir.write(&format!("packages/p/1.0.0/src/{name}.cs"), BAD);
    }
    for tfm in ["net10.0", "net8.0"] {
        for name in ["Content.cs", "Gen.g.cs"] {
            dir.write(&format!("packages/p/1.0.0/contentFiles/cs/{tfm}/{name}"), BAD);
        }
    }
}

#[test]
fn sources_added_by_nuget_packages_are_formatted_like_dotnet_format() {
    // Checked with `dotnet format whitespace --no-restore` (SDK 10.0.401) on the same files.
    let dir = TempDir::new("package_sources");
    write_package_sources_fixture(&dir);
    let project = dir.path.join("App/App.csproj");
    let project = project.to_str().unwrap();
    let reported = |out: &std::process::Output| -> Vec<String> {
        let mut files: Vec<String> = String::from_utf8_lossy(&out.stderr)
            .lines()
            .filter(|l| l.contains(": error WHITESPACE"))
            .map(|l| l.split(".cs(").next().unwrap().replace('\\', "/"))
            .map(|l| l.split("/1.0.0/").nth(1).unwrap_or(&l).to_string())
            .collect();
        files.sort();
        files.dedup();
        files
    };

    let out = run_csfmt(&["whitespace", project, "--no-restore", "--verify-no-changes"]);
    assert_eq!(out.status.code(), Some(2), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        reported(&out),
        [
            "contentFiles/cs/net10.0/Content",
            "contentFiles/cs/net8.0/Content",
            "src/Feature",
            "src/Net8Only",
        ]
    );

    // With a filter, files outside the current directory are left out.
    let packages = dir.path.join("packages");
    for filter in [["--include", packages.to_str().unwrap()], ["--exclude", "nothing"]] {
        let args = ["whitespace", project, "--no-restore", "--verify-no-changes", filter[0], filter[1]];
        let out = run_csfmt(&args);
        assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    }

    // `lint` is csfmt's own command: it only looks at the project's files.
    let out = run_csfmt(&["lint", project]);
    assert!(!String::from_utf8_lossy(&out.stdout).contains("Content.cs"));

    // Formatting rewrites them in the package folder.
    let read = |rel: &str| fs::read_to_string(dir.path.join("packages/p/1.0.0").join(rel)).unwrap();
    let out = run_csfmt(&["whitespace", project, "--no-restore"]);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    for rel in ["contentFiles/cs/net10.0/Content.cs", "contentFiles/cs/net8.0/Content.cs", "src/Feature.cs", "src/Net8Only.cs"] {
        assert!(read(rel).contains("void M() { }"), "{rel}");
    }
    for rel in ["contentFiles/cs/net10.0/Gen.g.cs", "src/NotUsed.cs", "src/RemovedByProject.cs", "src/InTarget.cs"] {
        assert!(read(rel).contains("void M( ) { }"), "{rel}");
    }

    // Without a restore there are no package sources.
    dir.write("packages/p/1.0.0/src/Feature.cs", "class  C { }\n");
    fs::remove_dir_all(dir.path.join("App/obj")).unwrap();
    let out = run_csfmt(&["whitespace", project, "--no-restore", "--verify-no-changes"]);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
}

const IDE0005_EDITORCONFIG: &str = "root = true\n[*.cs]\ndotnet_diagnostic.IDE0005.severity = warning\n";

/// Runs `csfmt style` with IDE0005 on `project`; returns `file` afterwards.
fn remove_unused_usings(dir: &TempDir, project: &str, file: &str) -> String {
    let project = dir.path().join(project);
    let out = run_csfmt(&["style", project.to_str().unwrap(), "--no-restore"]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    fs::read_to_string(dir.path().join(file)).unwrap()
}

fn sdk_project(sdk: &str, tfm: &str, items: &str) -> String {
    format!(
        "<Project Sdk=\"{sdk}\">\n  <PropertyGroup><TargetFramework>{tfm}</TargetFramework></PropertyGroup>\n  \
         <ItemGroup>{items}</ItemGroup>\n</Project>\n"
    )
}

/// `using Microsoft.AspNetCore.SignalR;` is only resolvable through the ASP.NET Core pack.
const HUB: &str = "using System.Text;\nusing Microsoft.AspNetCore.SignalR;\n\nnamespace Small;\n\npublic class ChatHub : Hub\n{\n}\n";

/// A target framework whose .NET and ASP.NET Core reference packs are installed.
fn framework_with_aspnetcore_pack() -> Option<String> {
    let packs = csfmt_config::find_dotnet_sdk_root()?.join("packs");
    let has = |pack: &str, tfm: &str| {
        fs::read_dir(packs.join(pack)).is_ok_and(|mut dirs| {
            dirs.any(|dir| dir.is_ok_and(|dir| dir.path().join("ref").join(tfm).is_dir()))
        })
    };
    (8..=12)
        .map(|major| format!("net{major}.0"))
        .find(|tfm| has("Microsoft.NETCore.App.Ref", tfm) && has("Microsoft.AspNetCore.App.Ref", tfm))
}

#[test]
fn ide0005_sees_the_framework_references_of_the_project_sdk() {
    let Some(tfm) = framework_with_aspnetcore_pack() else {
        return;
    };
    for (sdk, items) in [
        ("Microsoft.NET.Sdk.Web", ""),
        ("Microsoft.NET.Sdk", "<FrameworkReference Include=\"Microsoft.AspNetCore.App\" />"),
    ] {
        let dir = TempDir::new("ide0005_web");
        dir.write(".editorconfig", IDE0005_EDITORCONFIG);
        dir.write("Small.csproj", &sdk_project(sdk, &tfm, items));
        dir.write("ChatHub.cs", HUB);
        let after = remove_unused_usings(&dir, "Small.csproj", "ChatHub.cs");
        assert_eq!(after, HUB.replace("using System.Text;\n", ""), "{sdk}");
    }
}

#[test]
fn ide0005_keeps_every_using_of_a_project_with_unknown_references() {
    let package = "<PackageReference Include=\"Some.Package\" Version=\"1.0.0\" />";
    let assets = |tfm: &str, package: &str| {
        format!(
            r#"{{"version": 3,
  "targets": {{"{tfm}": {{"{package}/1.0.0": {{"type": "package", "compile": {{"lib/{tfm}/{package}.dll": {{}}}}}}}}}},
  "libraries": {{"{package}/1.0.0": {{"type": "package", "path": "{package}/1.0.0"}}}},
  "packageFolders": {{"/nowhere/packages/": {{}}}},
  "project": {{"frameworks": {{"{tfm}": {{"dependencies": {{"{package}": {{}}}},
    "frameworkReferences": {{"Microsoft.NETCore.App": {{}}}}}}}}}}}}"#
        )
    };
    let cases = [
        // No reference pack for that framework.
        ("missing pack", sdk_project("Microsoft.NET.Sdk.Web", "net5.0", ""), None),
        ("not restored", sdk_project("Microsoft.NET.Sdk", "net10.0", package), None),
        ("missing package", sdk_project("Microsoft.NET.Sdk", "net10.0", package), Some(assets("net10.0", "some.package"))),
        ("restored for another framework", sdk_project("Microsoft.NET.Sdk", "net10.0", ""), Some(assets("net8.0", "some.package"))),
        ("missing assembly", sdk_project("Microsoft.NET.Sdk", "net10.0", "<Reference Include=\"X\"><HintPath>lib/X.dll</HintPath></Reference>"), None),
        ("missing project", sdk_project("Microsoft.NET.Sdk", "net10.0", "<ProjectReference Include=\"../Gone/Gone.csproj\" />"), None),
    ];
    for (name, project, assets) in cases {
        let dir = TempDir::new("ide0005_unresolved");
        dir.write(".editorconfig", IDE0005_EDITORCONFIG);
        dir.write("Small.csproj", &project);
        if let Some(assets) = assets {
            dir.write("obj/project.assets.json", &assets);
        }
        // Every name of the file is known, and the namespace is declared in the project.
        dir.write("Unused.cs", "namespace Small.Unused;\n\npublic class Ghost { }\n");
        let source = "using Small.Unused;\n\nnamespace Small;\n\npublic class A { }\n";
        dir.write("A.cs", source);
        assert_eq!(remove_unused_usings(&dir, "Small.csproj", "A.cs"), source, "{name}");
    }
}

#[test]
fn ide0005_reads_the_sources_of_projects_outside_the_workspace() {
    let Some(tfm) = framework_with_aspnetcore_pack() else {
        return;
    };
    let dir = TempDir::new("ide0005_projref");
    dir.write(".editorconfig", IDE0005_EDITORCONFIG);
    dir.write("Lib/Lib.csproj", &sdk_project("Microsoft.NET.Sdk", &tfm, ""));
    dir.write("Lib/Lib.cs", "namespace Lib { public class Thing { } }\nnamespace Lib.Un { public class Un { } }\n");
    let reference = "<ProjectReference Include=\"..\\Lib\\Lib.csproj\" />";
    dir.write("App/App.csproj", &sdk_project("Microsoft.NET.Sdk", &tfm, reference));
    dir.write("App/A.cs", "using Lib;\nusing Lib.Un;\n\nnamespace App;\n\npublic class A\n{\n    public Thing X;\n}\n");
    let after = remove_unused_usings(&dir, "App/App.csproj", "App/A.cs");
    assert_eq!(after, "using Lib;\n\nnamespace App;\n\npublic class A\n{\n    public Thing X;\n}\n");
}

/// Runs IDE0065 on `App/Test.cs`, beside `own` and with a reference to `Lib`.
fn move_usings_outside(tfm: &str, items: &str, own: &str, test: &str) -> String {
    let dir = TempDir::new("ide0065_names");
    dir.write(
        ".editorconfig",
        "root = true\n[*.cs]\nend_of_line = lf\ncsharp_using_directive_placement = outside_namespace:warning\ndotnet_diagnostic.IDE0065.severity = warning\n",
    );
    dir.write("Lib/Lib.csproj", &sdk_project("Microsoft.NET.Sdk", tfm, ""));
    dir.write("Lib/Lib.cs", "namespace FluentLib { public class Api { } }\nnamespace App.Remote { public class R { } }\nnamespace App.Shared { public class S { } }\nnamespace App { internal class Hidden { } public class Gen<T> { } }\nnamespace Hidden { public class H { } }\nnamespace Gen { public class G { } }\n");
    let reference = "<ProjectReference Include=\"../Lib/Lib.csproj\" />";
    dir.write("App/App.csproj", &sdk_project("Microsoft.NET.Sdk", tfm, &format!("{reference}{items}")));
    dir.write("App/Own.cs", own);
    let file = dir.write("App/Test.cs", test);
    let project = dir.path().join("App/App.csproj");
    let out = run_csfmt(&["style", project.to_str().unwrap(), "--no-restore"]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    fs::read_to_string(file).unwrap()
}

#[test]
fn ide0065_writes_the_names_the_project_declares_and_references() {
    let Some(tfm) = framework_with_aspnetcore_pack() else {
        return;
    };
    let conf = "namespace App.Configuration;\npublic class Conf { }\npublic static class Help { public static void F() { } }\n";
    let shared = "namespace Shared { public class Other { } }\nnamespace App.Shared { public class Mine { } }\n";
    // Expected texts: `dotnet format style`.
    let cases = [
        ("file-scoped", conf, "\nnamespace App.Sub.Deep;\n\nusing Configuration;\n\npublic class C : Conf { }\n", "\nusing App.Configuration;\n\nnamespace App.Sub.Deep;\npublic class C : Conf { }\n"),
        ("block", conf, "namespace App.Sub\n{\n    using Configuration;\n    using System;\n\n    public class C : Conf { }\n}\n", "using App.Configuration;\nusing System;\n\r\nnamespace App.Sub\n{\n    public class C : Conf { }\n}\n"),
        ("static and alias", conf, "namespace App.Sub\n{\n    using static Configuration.Help;\n    using K = Configuration.Conf;\n\n    public class C : K { void M() => F(); }\n}\n", "using static App.Configuration.Help;\nusing K = App.Configuration.Conf;\n\r\nnamespace App.Sub\n{\n    public class C : K { void M() => F(); }\n}\n"),
        ("referenced project", "", "namespace App.Sub\n{\n    using FluentLib;\n    using Remote;\n\n    public class C : Api { R r; }\n}\n", "using FluentLib;\nusing App.Remote;\n\r\nnamespace App.Sub\n{\n    public class C : Api { R r; }\n}\n"),
        ("usings on both sides", "", "using System;\nnamespace App.Sub;\nusing FluentLib;\nusing System;\n\npublic class C : Api { }\n", "using System;\nusing FluentLib;\n\r\nnamespace App.Sub;\npublic class C : Api { }\n"),
        ("framework", "", "namespace System.Mine\n{\n    using Text;\n\n    public class C { StringBuilder s; }\n}\n", "using System.Text;\n\r\nnamespace System.Mine\n{\n    public class C { StringBuilder s; }\n}\n"),
        ("inner namespace first", shared, "namespace App.Sub\n{\n    using Shared;\n\n    public class C : Mine { }\n}\n", "using App.Shared;\n\r\nnamespace App.Sub\n{\n    public class C : Mine { }\n}\n"),
    ];
    for (name, own, source, expected) in cases {
        assert_eq!(move_usings_outside(&tfm, "", own, source), expected, "{name}");
    }
}

#[test]
fn ide0065_keeps_usings_it_cannot_bind() {
    let Some(tfm) = framework_with_aspnetcore_pack() else {
        return;
    };
    let package = "<PackageReference Include=\"Some.Package\" Version=\"1.0.0\" />";
    let conf = "namespace App.Configuration;\npublic class Conf { }\npublic static class Help { public static void F() { } }\n";
    let cases = [
        ("unknown reference", package, conf, "\nnamespace App.Sub.Deep;\n\nusing Configuration;\n\npublic class C : Conf { }\n"),
        ("declared nowhere", "", "", "namespace App.Sub\n{\n    using Nowhere;\n\n    public class C { }\n}\n"),
        ("internal type of another assembly", "", "", "namespace App.Sub\n{\n    using Hidden;\n\n    public class C : H { }\n}\n"),
        ("generic type", "", "", "namespace App.Sub\n{\n    using Gen;\n\n    public class C : G { }\n}\n"),
        ("name inside a type argument", "", conf, "namespace App.Sub\n{\n    using L = System.Collections.Generic.List<Configuration.Conf>;\n\n    public class C : L { }\n}\n"),
        ("two candidates", "", "namespace Shared { public class Other { } }\n", "namespace App.Sub\n{\n    using Shared;\n\n    public class C : S { }\n}\n"),
    ];
    for (name, items, own, source) in cases {
        assert_eq!(move_usings_outside(&tfm, items, own, source), source, "{name}");
    }
}

#[test]
fn ide0005_keeps_usings_of_implicitly_called_extension_methods() {
    let cases = [
        (
            "public static System.Collections.Generic.IEnumerator<int> GetEnumerator(this T t) => null;",
            "foreach (var x in t) { }",
        ),
        ("public static void Deconstruct(this T t, out int a, out int b) { a = b = 0; }", "var (a, b) = t;"),
        ("public static void Deconstruct(this T t, out int a, out int b) { a = b = 0; }", "_ = t is (1, 2);"),
        ("extension(T t) { public int Size => 1; }", "_ = t.Size;"),
        ("extension(T) { public static T operator +(T a, T b) => a; }", "_ = t + t;"),
    ];
    for (extension, statement) in cases {
        let dir = TempDir::new("ide0005_implicit");
        dir.write(".editorconfig", IDE0005_EDITORCONFIG);
        dir.write("T.cs", "namespace Small;\n\npublic class T { }\n");
        dir.write("E.cs", &format!("namespace Ext;\n\npublic static class E\n{{\n    {extension}\n}}\n"));
        let source = format!(
            "using Ext;\n\nnamespace Small;\n\npublic class A\n{{\n    public void M(T t)\n    {{\n        {statement}\n    }}\n}}\n"
        );
        let file = dir.write("A.cs", &source);
        let out = run_csfmt(&["style", dir.path().to_str().unwrap(), "--folder"]);
        assert_eq!(out.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(fs::read_to_string(&file).unwrap(), source, "{statement}");
    }
}

/// The members of an interface decide whether IDE1006 looks at a public member: one in the .NET
/// reference assemblies, and one in a referenced project under its own `#if` symbols.
#[test]
fn ide1006_reads_the_interfaces_of_the_project_references() {
    let Some(tfm) = framework_with_aspnetcore_pack() else {
        return;
    };
    let dir = TempDir::new("ide1006_interfaces");
    dir.write(
        ".editorconfig",
        "root = true\n[*.cs]\n\
         dotnet_naming_rule.r.severity = warning\ndotnet_naming_rule.r.symbols = s\ndotnet_naming_rule.r.style = t\n\
         dotnet_naming_symbols.s.applicable_kinds = method\ndotnet_naming_style.t.capitalization = all_lower\n",
    );
    dir.write("Lib/Lib.csproj", &sdk_project("Microsoft.NET.Sdk", &tfm, ""));
    dir.write("Lib/I.cs", "#if NET\npublic interface IThing { void One(int a); }\n#endif\n");
    dir.write(
        "App/App.csproj",
        &sdk_project("Microsoft.NET.Sdk", &tfm, "<ProjectReference Include=\"../Lib/Lib.csproj\" />"),
    );
    dir.write(
        "App/A.cs",
        "class A : System.IDisposable, IThing\n{\n    public void Dispose() { }\n    public void Dispose(int a) { }\n    \
         public void One(int a) { }\n    public void Two() { }\n}\n",
    );
    let output = csfmt_cmd()
        .args(["style", "App/App.csproj", "--verify-no-changes", "--diagnostics", "IDE1006"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| l.contains("IDE1006:"))
        .filter_map(|l| l.split_once("A.cs(")?.1.split_once(','))
        .map(|(line, _)| line)
        .collect();
    assert_eq!(lines, ["4", "6"], "{text}");
}
