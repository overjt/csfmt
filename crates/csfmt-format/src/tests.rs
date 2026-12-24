use csfmt_config::{
    AccessibilityModifierPreference, BinaryOperatorSpacing, Charset, DeclarationStatementSpacing,
    EndOfLine, ExpressionBodyPreference, FormatOptions, IndentStyle, LabelIndentation,
    NamespaceDeclarationPreference, NewLineBeforeOpenBrace, ParenthesesSpacing, PreferBraces,
    UsingDirectivePlacement,
};

use crate::cst::apply_edits;
use crate::{
    FormatMode, format_razor_str, format_str, format_str_with_mode, non_trivia_tokens_match,
    unified_diff,
};

/// Options for unit tests: every configured style preference is applied regardless of
/// severity (legacy mode), so each test can exercise a single rewrite in isolation.
/// Severity gating itself is covered by dedicated tests.
fn test_options() -> FormatOptions {
    FormatOptions {
        style_fix_threshold: None,
        ..FormatOptions::default()
    }
}

/// Helper for whitespace-mode tests that do not reorder `using` directives:
/// checks expected output, idempotency, strict token invariance, and `edits` reconstruction.
fn assert_ws(input: &str, expected: &str, options: &FormatOptions) {
    let first = format_str(input, options);
    assert_eq!(first.formatted, expected, "formatted output mismatch");
    assert!(!first.skipped_auto_generated);
    assert_eq!(first.changed, input != expected);
    assert!(
        non_trivia_tokens_match(input, &first.formatted),
        "token invariance violated!\nBEFORE:\n{input}\nAFTER:\n{}",
        first.formatted
    );
    assert_eq!(
        apply_edits(input, first.edits.clone()),
        first.formatted,
        "edits do not reconstruct formatted output"
    );

    let second = format_str(&first.formatted, options);
    assert!(
        !second.changed,
        "formatter is not idempotent!\nFIRST:\n{}\nSECOND:\n{}",
        first.formatted, second.formatted
    );
    assert_eq!(second.formatted, first.formatted);
    assert!(second.edits.is_empty());
}

/// Like `assert_ws`, for inputs where dotnet format is not idempotent: formatting the output
/// again gives what dotnet format gives on its own output (`expected_again`).
fn assert_ws_twice(input: &str, expected: &str, expected_again: &str, options: &FormatOptions) {
    let first = format_str(input, options);
    assert_eq!(first.formatted, expected, "formatted output mismatch");
    assert!(non_trivia_tokens_match(input, &first.formatted));
    assert_eq!(apply_edits(input, first.edits.clone()), first.formatted);
    let second = format_str(&first.formatted, options);
    assert_eq!(second.formatted, expected_again, "second pass mismatch");
}

/// Helper for using-sorting tests: verifies `FormatMode::Whitespace` never reorders `using`
/// directives (Roslyn IDE0055 parity), while `FormatMode::Style` sorts & groups them with
/// idempotency, token multiset invariance, and exact `edits` reconstruction.
fn assert_ws_usings(input: &str, expected: &str, options: &FormatOptions) {
    // Whitespace mode MUST NOT reorder using directives (matches `dotnet format whitespace`).
    let ws = format_str(input, options);
    assert!(
        non_trivia_tokens_match(input, &ws.formatted),
        "whitespace mode mutated or reordered tokens!"
    );

    // Style mode sorts & groups using directives.
    let first = format_str_with_mode(input, options, FormatMode::Style);
    assert_eq!(first.formatted, expected, "formatted output mismatch");
    assert_eq!(apply_edits(input, first.edits.clone()), first.formatted);

    // Token multiset must match identically (only directive ordering changes, never token text).
    let mut before_toks: Vec<_> = csfmt_syntax::parse(input)
        .syntax()
        .non_trivia_tokens()
        .into_iter()
        .map(|(k, s)| (format!("{k:?}"), s.to_string()))
        .collect();
    let mut after_toks: Vec<_> = csfmt_syntax::parse(&first.formatted)
        .syntax()
        .non_trivia_tokens()
        .into_iter()
        .map(|(k, s)| (format!("{k:?}"), s.to_string()))
        .collect();
    before_toks.sort();
    after_toks.sort();
    assert_eq!(before_toks, after_toks, "using sort mutated tokens!");

    let second = format_str_with_mode(&first.formatted, options, FormatMode::Style);
    assert!(!second.changed, "using sort not idempotent");
    assert_eq!(second.formatted, first.formatted);
}

/// Helper for style-mode tests: checks expected output, idempotency, and `edits` reconstruction.
fn assert_style(input: &str, expected: &str, options: &FormatOptions) {
    let first = format_str_with_mode(input, options, FormatMode::Style);
    assert_eq!(first.formatted, expected, "style formatted output mismatch");
    assert_eq!(apply_edits(input, first.edits.clone()), first.formatted);

    let second = format_str_with_mode(&first.formatted, options, FormatMode::Style);
    assert!(
        !second.changed,
        "style formatter is not idempotent!\nFIRST:\n{}\nSECOND:\n{}",
        first.formatted, second.formatted
    );
    assert_eq!(second.formatted, first.formatted);
}

// =============================================================================
// 1. Hygiene & Auto-Generated Tests
// =============================================================================

#[test]
fn trims_trailing_whitespace_normalizes_eol_and_is_idempotent() {
    let input = "public class Foo   \r\n{\t\r\n    public int X { get; }  \r\n}";
    let mut opts = test_options();
    opts.trim_trailing_whitespace = true;
    opts.end_of_line = EndOfLine::Lf;
    opts.insert_final_newline = Some(true);

    assert_ws(
        input,
        "public class Foo\n{\n    public int X { get; }\n}\n",
        &opts,
    );
}

#[test]
fn charset_bom_and_crlf_and_no_final_newline() {
    let input = "\u{feff}class A\n{\n}\n";
    let mut opts = test_options();
    opts.charset = Charset::Utf8;
    opts.end_of_line = EndOfLine::CrLf;
    opts.insert_final_newline = Some(false);

    assert_ws(input, "class A\r\n{\r\n}", &opts);

    opts.charset = Charset::Utf8Bom;
    assert_ws("class A\n{\n}", "\u{feff}class A\r\n{\r\n}", &opts);
}

#[test]
fn skips_auto_generated_files_including_multiline_headers_and_blank_lines() {
    let cases = [
        "// <auto-generated/>\npublic class Gen   \r\n{\r\n}",
        "\n\n// <autogenerated>\nclass X{int a=1;}",
        "/*\n * License header\n * <auto-generated>\n */\nclass X{int a=1;}",
        "\u{feff}/* header */\n\n// <auto-generated>\nclass X{int a=1;}",
    ];
    let mut opts = test_options();
    opts.end_of_line = EndOfLine::Lf;

    for input in cases {
        let res = format_str(input, &opts);
        assert!(res.skipped_auto_generated, "failed to skip: {input:?}");
        assert!(!res.changed);
        assert_eq!(res.formatted, input);
        assert!(res.edits.is_empty());
    }

    // Comment after code is NOT an auto-generated header.
    let non_gen = "class X\n{\n    // <auto-generated>\n    int a=1;\n}\n";
    let res = format_str(non_gen, &opts);
    assert!(!res.skipped_auto_generated);
    assert!(res.changed);
    assert!(res.formatted.contains("int a = 1;"));
}

// =============================================================================
// 2. Pass 1: Using Directive Sorting & Grouping
// =============================================================================

#[test]
fn sorts_usings_with_system_first_and_roslyn_categories() {
    let input = r#"using Zeta;
using AliasB = System.Int32;
using static System.Math;
using System.Text;
using Alpha.Beta;
using global using Fake;
using static MyApp.Helpers;
using AliasA = MyApp.Widget;
using System;
using System.Collections.Generic;

class Program
{
}
"#;
    // Note: keep valid C# (no `using global using`)
    let input = input.replace("using global using Fake;\n", "global using MyGlobal;\nglobal using System.Linq;\n");

    let opts = test_options();
    let expected = r#"global using System.Linq;
global using MyGlobal;
using System;
using System.Collections.Generic;
using System.Text;
using Alpha.Beta;
using Zeta;
using static System.Math;
using static MyApp.Helpers;
using AliasA = MyApp.Widget;
using AliasB = System.Int32;

class Program
{
}
"#;
    assert_ws_usings(&input, expected, &opts);
}

#[test]
fn sorts_usings_alphabetically_when_system_first_disabled() {
    let input = "using System;\nusing Alpha;\nusing Microsoft.Extensions;\n\nclass C\n{\n}\n";
    let mut opts = test_options();
    opts.sort_system_directives_first = false;

    let expected = "using Alpha;\nusing Microsoft.Extensions;\nusing System;\n\nclass C\n{\n}\n";
    assert_ws_usings(input, expected, &opts);
}

#[test]
fn separates_import_directive_groups_with_blank_lines() {
    let input = r#"using System.Text;
using Microsoft.AspNetCore;
using System;
using MyApp.Core;
using Microsoft.Extensions;
using MyApp.Web;

class C
{
}
"#;
    let mut opts = test_options();
    opts.separate_import_directive_groups = true;

    let expected = r#"using System;
using System.Text;

using Microsoft.AspNetCore;
using Microsoft.Extensions;

using MyApp.Core;
using MyApp.Web;

class C
{
}
"#;
    assert_ws_usings(input, expected, &opts);
}

#[test]
fn sorts_usings_inside_namespace_and_preserves_file_headers() {
    let input = r#"// Copyright header
#nullable enable

namespace Demo
{
    using Zebra;
    using System;
    using Alpha;

    class Foo
    {
    }
}
"#;
    let opts = test_options();
    let expected = r#"// Copyright header
#nullable enable

namespace Demo
{
    using System;
    using Alpha;
    using Zebra;

    class Foo
    {
    }
}
"#;
    assert_ws_usings(input, expected, &opts);
}

#[test]
fn does_not_sort_usings_interleaved_with_preprocessor_if() {
    let input = r#"using Zebra;
#if NET8_0
using System.Text.Json;
using System.Buffers;
#endif
using System;

class C
{
}
"#;
    let opts = test_options();
    assert_ws(input, input, &opts);
}

// =============================================================================
// 3. Pass 2: Newlines & Wrapping (All 12 Brace Contexts + Clauses)
// =============================================================================

#[test]
fn new_line_before_open_brace_allman_vs_kr_all_contexts() {
    let input = r#"namespace Demo {
    public class Sample {
        public event Action Changed {
            add {
                _a = value;
            }
            remove {
                _a = value;
            }
        }

        public int Prop {
            get {
                return 1;
            }
        }

        public int this[int i] {
            get {
                return i;
            }
        }

        public void Run() {
            void Local() {
                if (true) {
                    var fn = () => {
                        return 1;
                    };
                    var anonMethod = delegate () {
                        return;
                    };
                    var anonType = new {
                        A = 1
                    };
                    var obj = new Foo {
                        X = 1
                    };
                }
            }
        }
    }
}
"#;

    // 1. Allman (default: all = true)
    let allman_opts = test_options();
    let expected_allman = r#"namespace Demo
{
    public class Sample
    {
        public event Action Changed
        {
            add
            {
                _a = value;
            }
            remove
            {
                _a = value;
            }
        }

        public int Prop
        {
            get
            {
                return 1;
            }
        }

        public int this[int i]
        {
            get
            {
                return i;
            }
        }

        public void Run()
        {
            void Local()
            {
                if (true)
                {
                    var fn = () =>
                    {
                        return 1;
                    };
                    var anonMethod = delegate ()
                    {
                        return;
                    };
                    var anonType = new
                    {
                        A = 1
                    };
                    var obj = new Foo
                    {
                        X = 1
                    };
                }
            }
        }
    }
}
"#;
    assert_ws(input, expected_allman, &allman_opts);

    // 2. K&R (all = false)
    let mut kr_opts = test_options();
    kr_opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    assert_ws(expected_allman, input, &kr_opts);
}

#[test]
fn selective_new_line_before_open_brace_flags() {
    let input = r#"class C
{
    void M()
    {
        if (true)
        {
            Work();
        }
    }
}
"#;
    let mut opts = test_options();
    opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    opts.new_line_before_open_brace.types = true;
    opts.new_line_before_open_brace.methods = true;
    // control_blocks = false

    let expected = r#"class C
{
    void M()
    {
        if (true) {
            Work();
        }
    }
}
"#;
    assert_ws(input, expected, &opts);
}

#[test]
fn preserves_single_line_blocks_when_enabled_and_expands_when_disabled() {
    let input = "public class Foo\n{\n    public int X { get; set; }\n    public void Empty() { }\n}\n";

    let opts_preserve = test_options();
    assert_ws(input, input, &opts_preserve);

    let mut opts_expand = test_options();
    opts_expand.preserve_single_line_blocks = false;
    opts_expand.preserve_single_line_statements = false;
    // Verified against `dotnet format whitespace`: accessors stay on one line, the empty
    // method body is split into `{` / `}`.
    let expected_expanded = "public class Foo\n{\n    public int X\n    {\n        get; set;\n    }\n    public void Empty()\n    {\n    }\n}\n";
    assert_ws(input, expected_expanded, &opts_expand);
}

#[test]
fn preserve_single_line_statements_false_matches_roslyn() {
    // Expected output produced by `dotnet format whitespace` (SDK 10.0.401).
    let input = "using System; using System.Text;\nnamespace N\n{\n    class C { int a; int b; }\n    class D\n    {\n        int P { get; set; }\n        int Q { get { return 1; } set { } }\n        int x; int y;\n        void M(int k)\n        {\n            int i = 0; int j = 1;\n            switch (k) { case 1: i++; break; case 2: case 3: j++; break; }\n            if (k > 0) { i++; j++; }\n            while (k > 0) k--;\n            for (;;) { break; }\n            System.Action f = () => { i++; j++; };\n        }\n    }\n}\n";
    let expected = "using System;\nusing System.Text;\nnamespace N\n{\n    class C { int a; int b; }\n    class D\n    {\n        int P { get; set; }\n        int Q { get { return 1; } set { } }\n        int x; int y;\n        void M(int k)\n        {\n            int i = 0;\n            int j = 1;\n            switch (k)\n            {\n                case 1:\n                    i++;\n                    break;\n                case 2:\n                case 3:\n                    j++;\n                    break;\n            }\n            if (k > 0)\n            { i++; j++; }\n            while (k > 0)\n                k--;\n            for (; ; )\n            { break; }\n            System.Action f = () => { i++; j++; };\n        }\n    }\n}\n";
    let mut opts = test_options();
    opts.preserve_single_line_statements = false;
    let res = format_str(input, &opts);
    assert_eq!(res.formatted, expected);
    assert_eq!(format_str(&res.formatted, &opts).formatted, expected);

    // Default options: only the `using` split and `for (; ; )` spacing change.
    let res = format_str(input, &test_options());
    assert!(res.formatted.starts_with("using System;\nusing System.Text;\n"));
    assert!(res.formatted.contains("for (; ; ) { break; }"));
    assert!(res.formatted.contains("int i = 0; int j = 1;"));
}

#[test]
fn block_comment_continuation_lines_are_untouched_when_comment_does_not_move() {
    let mut opts = test_options();
    opts.indent_style = IndentStyle::Tab;
    let input = "/*\n\tCopyright (c) 2015\n\t  second line\n*/\nclass C\n{\n\tint x;\n}\n";
    assert_ws(input, input, &opts);

    // When the comment moves, continuation lines shift by the same delta.
    let input = "class C\n{\n        /* a\n           b */\n    int x;\n}\n";
    let expected = "class C\n{\n    /* a\n       b */\n    int x;\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn new_line_before_else_catch_finally_true_and_false() {
    let kr_input = r#"class C
{
    void M()
    {
        if (a)
        {
            F();
        } else
        {
            G();
        }
        try
        {
            F();
        } catch (Exception)
        {
            G();
        } finally
        {
            H();
        }
    }
}
"#;

    let allman_expected = r#"class C
{
    void M()
    {
        if (a)
        {
            F();
        }
        else
        {
            G();
        }
        try
        {
            F();
        }
        catch (Exception)
        {
            G();
        }
        finally
        {
            H();
        }
    }
}
"#;
    let opts_allman = test_options();
    assert_ws(kr_input, allman_expected, &opts_allman);

    let mut opts_kr = test_options();
    opts_kr.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    opts_kr.new_line_before_else = false;
    opts_kr.new_line_before_catch = false;
    opts_kr.new_line_before_finally = false;

    let kr_expected = r#"class C {
    void M() {
        if (a) {
            F();
        } else {
            G();
        }
        try {
            F();
        } catch (Exception) {
            G();
        } finally {
            H();
        }
    }
}
"#;
    assert_ws(allman_expected, kr_expected, &opts_kr);
}

#[test]
fn preserve_single_line_statements_false_splits_statements_not_for_header() {
    let input = r#"class C
{
    void M()
    {
        int a = 1; int b = 2;
        for (int i = 0; i < 10; i++)
        {
            a++; b++;
        }
    }
}
"#;
    let mut opts = test_options();
    opts.preserve_single_line_statements = false;

    let expected = r#"class C
{
    void M()
    {
        int a = 1;
        int b = 2;
        for (int i = 0; i < 10; i++)
        {
            a++;
            b++;
        }
    }
}
"#;
    assert_ws(input, expected, &opts);
}

#[test]
fn object_initializers_and_anonymous_types_member_newlines() {
    let single_line = r#"class C
{
    void M()
    {
        var p = new Point { X = 1, Y = 2 };
        var a = new { A = 1, B = 2 };
    }
}
"#;
    // With `preserve_single_line_blocks = true` (Roslyn default), single-line initializers stay on one line.
    let opts_default = test_options();
    assert_ws(single_line, single_line, &opts_default);

    // Multiline initializers with multiple members on one line expand onto separate lines.
    let multiline_compact = r#"class C
{
    void M()
    {
        var p = new Point
        {
            X = 1, Y = 2
        };
        var a = new
        {
            A = 1, B = 2
        };
    }
}
"#;
    let expected_expanded = r#"class C
{
    void M()
    {
        var p = new Point
        {
            X = 1,
            Y = 2
        };
        var a = new
        {
            A = 1,
            B = 2
        };
    }
}
"#;
    assert_ws(multiline_compact, expected_expanded, &opts_default);

    // Verified with `dotnet format whitespace` (SDK 10.0.401): with
    // `preserve_single_line_blocks = false` the statement's suppress operation still keeps
    // both on one line; with `preserve_single_line_statements = false` too, only the anonymous
    // type (whose own operations are removed) expands.
    let mut opts_expand_all = test_options();
    opts_expand_all.preserve_single_line_blocks = false;
    assert_ws(single_line, single_line, &opts_expand_all);
    opts_expand_all.preserve_single_line_statements = false;
    assert_ws(
        single_line,
        "class C\n{\n    void M()\n    {\n        var p = new Point { X = 1, Y = 2 };\n        var a = new\n        {\n            A = 1,\n            B = 2\n        };\n    }\n}\n",
        &opts_expand_all,
    );

    let mut opts_false = test_options();
    opts_false.new_line_before_members_in_object_initializers = false;
    opts_false.new_line_before_members_in_anonymous_types = false;
    assert_ws(single_line, single_line, &opts_false);
}

#[test]
fn query_expression_clauses_newlines() {
    let single_line = r#"class C
{
    void M(int[] items)
    {
        var q = from x in items where x > 0 orderby x select x;
    }
}
"#;
    // With `preserve_single_line_statements = true` (Roslyn default), single-line LINQ stays on one line.
    let opts = test_options();
    assert_ws(single_line, single_line, &opts);

    // Multiline LINQ wraps remaining clauses aligned with `from` (matches Roslyn).
    let multiline_input = r#"class C
{
    void M(int[] items)
    {
        var q = from x in items
                where x > 0 orderby x select x;
    }
}
"#;
    let expected_multiline = r#"class C
{
    void M(int[] items)
    {
        var q = from x in items
                where x > 0
                orderby x
                select x;
    }
}
"#;
    assert_ws(multiline_input, expected_multiline, &opts);

    // Even with `preserve_single_line_statements = false`, Roslyn keeps a one-line query
    // (verified with `dotnet format whitespace`, SDK 10.0.401).
    let mut opts_split = test_options();
    opts_split.preserve_single_line_statements = false;
    assert_ws(single_line, single_line, &opts_split);

    let mut opts_false = test_options();
    opts_false.new_line_between_query_expression_clauses = false;
    assert_ws(single_line, single_line, &opts_false);
}

#[test]
fn property_pattern_braces_are_never_broken_onto_new_lines() {
    let input = r#"class C
{
    bool Check(string s) => s is { Length: > 0 };
}
"#;
    assert_ws(input, input, &test_options());
}

// =============================================================================
// 4. Pass 3: Horizontal Spacing (`csharp_space_*`)
// =============================================================================

#[test]
fn space_after_keywords_in_control_flow_statements() {
    let input = r#"class C
{
    void M(int[] xs, object o)
    {
        if(xs.Length > 0)
        {
            for(int i = 0; i < 1; i++)
            {
                foreach(var x in xs)
                {
                    while(false)
                    {
                        switch(x)
                        {
                            default:
                                break;
                        }
                    }
                }
            }
        }
        lock(o)
        {
            try
            {
            }
            catch(Exception)
            {
            }
        }
    }
}
"#;
    let opts_true = test_options();
    let res = format_str(input, &opts_true);
    assert!(res.formatted.contains("if (xs.Length > 0)"));
    assert!(res.formatted.contains("for (int i = 0; i < 1; i++)"));
    assert!(res.formatted.contains("foreach (var x in xs)"));
    assert!(res.formatted.contains("while (false)"));
    assert!(res.formatted.contains("switch (x)"));
    assert!(res.formatted.contains("lock (o)"));
    assert!(res.formatted.contains("catch (Exception)"));
    assert!(non_trivia_tokens_match(input, &res.formatted));

    let mut opts_false = test_options();
    opts_false.space_after_keywords_in_control_flow_statements = false;
    assert_ws(&res.formatted, input, &opts_false);
}

#[test]
fn space_after_cast_and_type_cast_parentheses() {
    let input = "class C\n{\n    int M(object o) => (int)   o;\n}\n";

    let opts_default = test_options();
    assert_ws(input, "class C\n{\n    int M(object o) => (int)o;\n}\n", &opts_default);

    let mut opts_space = test_options();
    opts_space.space_after_cast = true;
    opts_space.space_between_parentheses = ParenthesesSpacing {
        type_casts: true,
        ..Default::default()
    };
    assert_ws(
        input,
        "class C\n{\n    int M(object o) => ( int ) o;\n}\n",
        &opts_space,
    );
}

#[test]
fn method_declaration_and_call_parentheses_spacing() {
    let input = "class C\n{\n    void A ( ) { }\n    void B ( int x , int y ) { }\n    void Call()\n    {\n        A ( );\n        B ( 1 , 2 );\n    }\n}\n";

    // Default: all false
    let expected_default = "class C\n{\n    void A() { }\n    void B(int x, int y) { }\n    void Call()\n    {\n        A();\n        B(1, 2);\n    }\n}\n";
    assert_ws(input, expected_default, &test_options());

    // All enabled
    let mut opts = test_options();
    opts.space_between_method_declaration_name_and_open_parenthesis = true;
    opts.space_between_method_declaration_parameter_list_parentheses = true;
    opts.space_between_method_declaration_empty_parameter_list_parentheses = true;
    opts.space_between_method_call_name_and_open_parenthesis = true;
    opts.space_between_method_call_parameter_list_parentheses = true;
    opts.space_between_method_call_empty_parameter_list_parentheses = true;

    let expected_spaced = "class C\n{\n    void A ( ) { }\n    void B ( int x, int y ) { }\n    void Call ( )\n    {\n        A ( );\n        B ( 1, 2 );\n    }\n}\n";
    assert_ws(expected_default, expected_spaced, &opts);
}

#[test]
fn space_between_parentheses_expressions_and_control_flow() {
    let input = "class C\n{\n    void M(int a, int b)\n    {\n        var x = (a + b) * 2;\n        if (x > 0)\n        {\n            return;\n        }\n    }\n}\n";
    let mut opts = test_options();
    opts.space_between_parentheses = ParenthesesSpacing {
        expressions: true,
        type_casts: false,
        control_flow_statements: true,
    };

    let expected = "class C\n{\n    void M(int a, int b)\n    {\n        var x = ( a + b ) * 2;\n        if ( x > 0 )\n        {\n            return;\n        }\n    }\n}\n";
    assert_ws(input, expected, &opts);
}

#[test]
fn space_around_colon_in_inheritance_clause() {
    let input = "class Derived:Base,IFoo\n{\n}\n";

    assert_ws(
        input,
        "class Derived : Base, IFoo\n{\n}\n",
        &test_options(),
    );

    let mut opts = test_options();
    opts.space_before_colon_in_inheritance_clause = false;
    opts.space_after_colon_in_inheritance_clause = false;
    assert_ws(input, "class Derived:Base, IFoo\n{\n}\n", &opts);
}

#[test]
fn binary_operators_unary_operators_generics_and_token_merge_safety() {
    let input = "class C\n{\n    void M(int a, int b, bool flag)\n    {\n        var x = a+b*2- -b;\n        var y = !flag && ~a == -1;\n        var list = new List<Dictionary<string, int>>();\n        var slice = arr[0..5];\n    }\n}\n";

    // Default: BeforeAndAfter
    let expected_ba = "class C\n{\n    void M(int a, int b, bool flag)\n    {\n        var x = a + b * 2 - -b;\n        var y = !flag && ~a == -1;\n        var list = new List<Dictionary<string, int>>();\n        var slice = arr[0..5];\n    }\n}\n";
    assert_ws(input, expected_ba, &test_options());

    // None: binary ops collapse (not a declarator's `=`), unary intact, generics intact, and
    // `- -b` becomes `--b` like dotnet format does (see
    // `binary_operators_none_joins_operators_into_other_tokens_like_dotnet_format`).
    let mut opts_none = test_options();
    opts_none.space_around_binary_operators = BinaryOperatorSpacing::None;
    let expected_none = "class C\n{\n    void M(int a, int b, bool flag)\n    {\n        var x = a+b*2--b;\n        var y = !flag&&~a==-1;\n        var list = new List<Dictionary<string, int>>();\n        var slice = arr[0..5];\n    }\n}\n";
    assert_eq!(format_str(input, &opts_none).formatted, expected_none);

    // Ignore: preserves existing operator spacing
    let mut opts_ignore = test_options();
    opts_ignore.space_around_binary_operators = BinaryOperatorSpacing::Ignore;
    let custom = "class C\n{\n    int x = 1+2  *  3;\n}\n";
    assert_ws(custom, custom, &opts_ignore);
}

#[test]
fn square_brackets_comma_dot_and_for_semicolon_spacing() {
    let input = "class C\n{\n    void M(int [ ] a , int [ , ] grid)\n    {\n        var x = a [ 0 ] . ToString();\n        for (int i = 0 ; i < 10 ; i++)\n        {\n        }\n    }\n}\n";

    let expected_default = "class C\n{\n    void M(int[] a, int[,] grid)\n    {\n        var x = a[0].ToString();\n        for (int i = 0; i < 10; i++)\n        {\n        }\n    }\n}\n";
    assert_ws(input, expected_default, &test_options());

    let mut opts = test_options();
    opts.space_before_open_square_brackets = true;
    opts.space_between_square_brackets = true;
    opts.space_between_empty_square_brackets = true;
    opts.space_before_comma = true;
    opts.space_after_comma = false;
    opts.space_before_dot = true;
    opts.space_after_dot = true;
    opts.space_before_semicolon_in_for_statement = true;
    opts.space_after_semicolon_in_for_statement = false;

    let expected_custom = "class C\n{\n    void M(int [ ] a ,int [ , ] grid)\n    {\n        var x = a [ 0 ] . ToString();\n        for (int i = 0 ;i < 10 ;i++)\n        {\n        }\n    }\n}\n";
    assert_ws(expected_default, expected_custom, &opts);
}

/// A rank specifier holds an omitted array size after `[` and after each `,`; Roslyn spaces
/// those by `csharp_space_between_empty_square_brackets` and ignores the comma options there.
/// `new[,]` has no omitted sizes: its commas follow the comma and square bracket options.
#[test]
fn omitted_array_sizes_follow_empty_square_brackets_option() {
    let input = "class C\n{\n    void M()\n    {\n        var a = new[,] { { 1 } };\n        var b = new[ , , ] { };\n        var c = new int[ , ] { };\n        int[ ][ , ] d;\n    }\n}\n";

    let mut opts = test_options();
    opts.space_between_square_brackets = true;
    opts.space_after_comma = false;
    let expected = "class C\n{\n    void M()\n    {\n        var a = new[ , ] { { 1 } };\n        var b = new[ ,, ] { };\n        var c = new int[,] { };\n        int[][,] d;\n    }\n}\n";
    assert_ws(input, expected, &opts);

    let mut opts = test_options();
    opts.space_between_empty_square_brackets = true;
    opts.space_before_comma = true;
    let expected = "class C\n{\n    void M()\n    {\n        var a = new[,] { { 1 } };\n        var b = new[, ,] { };\n        var c = new int[ , ] { };\n        int[ ][ , ] d;\n    }\n}\n";
    assert_ws(input, expected, &opts);
}

/// Roslyn's `IsEmptyForStatement` branch spaces every token after `for` in `for (;;)` by the
/// for-semicolon options, including `)` before the body; a non-empty header is unaffected.
#[test]
fn empty_for_statement_spacing_follows_semicolon_options() {
    let input = "class C\n{\n    void M()\n    {\n        for(;;) x++;\n        for ( ; ; ) { }\n        for (;;)  { x++; }\n        for (int i = 0;;) { }\n    }\n}\n";

    let mut opts = test_options();
    opts.space_after_semicolon_in_for_statement = false;
    let expected = "class C\n{\n    void M()\n    {\n        for (;;)x++;\n        for (;;){ }\n        for (;;){ x++; }\n        for (int i = 0;;) { }\n    }\n}\n";
    assert_ws(input, expected, &opts);

    let mut opts = test_options();
    opts.space_before_semicolon_in_for_statement = true;
    let expected = "class C\n{\n    void M()\n    {\n        for ( ; ; ) x++;\n        for ( ; ; ) { }\n        for ( ; ; ) { x++; }\n        for (int i = 0 ; ;) { }\n    }\n}\n";
    assert_ws(input, expected, &opts);

    let mut opts = test_options();
    opts.space_before_semicolon_in_for_statement = true;
    opts.space_after_semicolon_in_for_statement = false;
    opts.space_after_keywords_in_control_flow_statements = false;
    opts.space_between_parentheses.control_flow_statements = true;
    let expected = "class C\n{\n    void M()\n    {\n        for( ; ;)x++;\n        for( ; ;){ }\n        for( ; ;){ x++; }\n        for( int i = 0 ;; ) { }\n    }\n}\n";
    assert_ws(input, expected, &opts);
}

/// Roslyn spaces attribute argument lists (`AttributeArgumentList`), `new(...)`, `nameof(...)`
/// (invocations) and `typeof`/`sizeof`/`default` (`IsFunctionLikeKeywordExpressionKind`) by
/// the method call options; `checked(...)` is not a call.
#[test]
fn method_call_options_cover_attributes_and_function_like_keywords() {
    let input = "[Bar(A=1,B=2), Baz(), Qux]\nclass Program\n{\n    void M()\n    {\n        var a = typeof(A);\n        var c = default(A);\n        var d = sizeof(A);\n        var e = nameof(a);\n        var f = checked(a + 1);\n        Program g = new(1);\n        Program h = new();\n        var k = typeof(  List<>  );\n        var l = default;\n    }\n}\n";

    let mut opts = test_options();
    opts.space_between_method_call_parameter_list_parentheses = true;
    opts.space_between_method_call_name_and_open_parenthesis = true;
    opts.space_between_method_call_empty_parameter_list_parentheses = true;
    let expected = "[Bar ( A = 1, B = 2 ), Baz ( ), Qux]\nclass Program\n{\n    void M()\n    {\n        var a = typeof ( A );\n        var c = default ( A );\n        var d = sizeof ( A );\n        var e = nameof ( a );\n        var f = checked(a + 1);\n        Program g = new ( 1 );\n        Program h = new ( );\n        var k = typeof ( List<> );\n        var l = default;\n    }\n}\n";
    assert_ws(input, expected, &opts);

    let expected = "[Bar(A = 1, B = 2), Baz(), Qux]\nclass Program\n{\n    void M()\n    {\n        var a = typeof(A);\n        var c = default(A);\n        var d = sizeof(A);\n        var e = nameof(a);\n        var f = checked(a + 1);\n        Program g = new(1);\n        Program h = new();\n        var k = typeof(List<>);\n        var l = default;\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

/// The parameter list of a conversion operator to a tuple type follows
/// `csharp_space_between_method_declaration_name_and_open_parenthesis` (it is not a cast).
#[test]
fn conversion_operator_to_tuple_type_spaces_parameter_list() {
    let input = "class C\n{\n    public static implicit operator (int, int)() => throw null;\n    public static explicit operator (int, int) (C c) => throw null;\n}\n";
    let mut opts = test_options();
    opts.space_between_method_declaration_name_and_open_parenthesis = true;
    let expected = "class C\n{\n    public static implicit operator (int, int) () => throw null;\n    public static explicit operator (int, int) (C c) => throw null;\n}\n";
    assert_ws(input, expected, &opts);
    let expected = "class C\n{\n    public static implicit operator (int, int)() => throw null;\n    public static explicit operator (int, int)(C c) => throw null;\n}\n";
    assert_ws(input, expected, &test_options());
}

/// Only binary and assignment expressions follow `csharp_space_around_binary_operators`:
/// a declarator's `=` (EqualsValueClause) and `NameEquals` (`new { A = 1 }`, `[Attr(A = 1)]`)
/// keep one space, and `as`/`is T` keep at least one under `none` and are preserved under
/// `ignore`, unlike `is` patterns.
/// `csharp_space_around_binary_operators = none` joins every operand to its operator, keyword
/// operands included (`x==null`, `x=new C()`, `a+int.MaxValue`): `SpacingFormattingRule` only
/// keeps one space next to `is` and `as`. The `[` of a collection expression keeps its space
/// (the "List patterns" branch comes first), and `x++ +1` is joined (`+++` reads back as
/// `++ +`). Verified with `dotnet format whitespace`, except `a - -a`: dotnet format writes
/// `a--a` (another token); csfmt keeps the space so the tokens never change.
#[test]
fn binary_operator_none_joins_keyword_operands() {
    let input = "class C\n{\n    int f = a == null ? 1 : 2;\n    int[] g = [1];\n    void M(object o, int a, string s)\n    {\n        if (o != null && o == default) { }\n        var t = o == typeof(int);\n        x = new C();\n        x = true || false;\n        x = a + checked(a + 1);\n        x = s ?? throw new X();\n        x = o as string ?? \"\";\n        x = a + int.MaxValue;\n        x = delegate { };\n        x = new[] { 1 } + a;\n        x = o is string;\n        x = [1, 2];\n        x ??= [];\n        M(a, [1]);\n        x = f.Index++ + 50;\n    }\n}\n";
    let expected = "class C\n{\n    int f = a==null ? 1 : 2;\n    int[] g = [1];\n    void M(object o, int a, string s)\n    {\n        if (o!=null&&o==default) { }\n        var t = o==typeof(int);\n        x=new C();\n        x=true||false;\n        x=a+checked(a+1);\n        x=s??throw new X();\n        x=o as string??\"\";\n        x=a+int.MaxValue;\n        x=delegate { };\n        x=new[] { 1 }+a;\n        x=o is string;\n        x= [1, 2];\n        x??= [];\n        M(a, [1]);\n        x=f.Index+++50;\n    }\n}\n";
    let mut opts = test_options();
    opts.space_around_binary_operators = BinaryOperatorSpacing::None;
    assert_ws(input, expected, &opts);
    // `a - -a` becomes `a--a` (a decrement): dotnet format changes the tokens there.
    assert_eq!(
        format_str("class C\n{\n    void M()\n    {\n        x = a - -a;\n    }\n}\n", &opts).formatted,
        "class C\n{\n    void M()\n    {\n        x=a--a;\n    }\n}\n"
    );
}

/// `(p * s)` is a multiplication (a pointer type cannot be a tuple element type), so its `*`
/// follows the binary operator option. Verified with `dotnet format whitespace`.
#[test]
fn parenthesized_multiplication_is_a_binary_expression() {
    let input = "class C\n{\n    void M()\n    {\n        x = (p * s) + m;\n        x = -(p * s);\n        x = (p * s, q * r);\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        x=(p*s)+m;\n        x=-(p*s);\n        x=(p*s, q*r);\n    }\n}\n";
    let mut opts = test_options();
    opts.space_around_binary_operators = BinaryOperatorSpacing::None;
    assert_ws(input, expected, &opts);
}

/// Interpolation holes follow `csharp_space_around_binary_operators` like other code.
/// Verified with `dotnet format whitespace`.
#[test]
fn interpolation_holes_follow_binary_operator_none() {
    let input = "class C\n{\n    void M()\n    {\n        var a = $\"{p ?? Q()}://{d ?? D()}\";\n        var b = $\"{t / all * 100,6:F2}% {n / 2:F3}\";\n        var c = $@\"<svg w=\"\"{w / 2}\"\">\";\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        var a = $\"{p??Q()}://{d??D()}\";\n        var b = $\"{t/all*100,6:F2}% {n/2:F3}\";\n        var c = $@\"<svg w=\"\"{w/2}\"\">\";\n    }\n}\n";
    let mut opts = test_options();
    opts.space_around_binary_operators = BinaryOperatorSpacing::None;
    let res = format_str(input, &opts);
    assert_eq!(res.formatted, expected);
    assert_eq!(format_str(expected, &opts).formatted, expected);
}

/// The `#if`/`#elif` expressions of rewritten directives follow the binary operator and the
/// expression parentheses options. Verified with `dotnet format whitespace`.
#[test]
fn rewritten_directive_expressions_follow_spacing_options() {
    let input = "class C\n{\n   #if (NET4  ||  NET45)&&!A\n    int y;\n   #endif\n  #if (A==B)||C   // c\n    int x;\n   #elif A  !=  B\n   #endif\n}\n";
    let mut opts = test_options();
    opts.space_around_binary_operators = BinaryOperatorSpacing::None;
    let expected = "class C\n{\n#if (NET4||NET45)&&!A\n    int y;\n#endif\n#if (A==B)||C   // c\n    int x;\n#elif A!=B\n#endif\n}\n";
    assert_ws(input, expected, &opts);
    let mut opts = test_options();
    opts.space_around_binary_operators = BinaryOperatorSpacing::Ignore;
    let expected = "class C\n{\n#if (NET4  ||  NET45)&&!A\n    int y;\n#endif\n#if (A==B)||C   // c\n    int x;\n#elif A  !=  B\n#endif\n}\n";
    assert_ws(input, expected, &opts);
    let mut opts = test_options();
    opts.space_between_parentheses.expressions = true;
    let expected = "class C\n{\n#if ( NET4 || NET45 ) && !A\n    int y;\n#endif\n#if ( A == B ) || C   // c\n    int x;\n#elif A != B\n#endif\n}\n";
    assert_ws(input, expected, &opts);
}

/// A file that does not end with a line break after a directive, a comment or disabled text:
/// the span before the end-of-file token is reformatted (`WithIndentation(0)` for its last
/// line), so its directives are formatted, even when nothing else changes there. A file
/// inside an inactive `#if` is all that span. Verified with `dotnet format whitespace`.
#[test]
fn unterminated_last_line_rewrites_the_span_before_end_of_file() {
    let mut opts = test_options();
    opts.preprocessor_symbols = Some(Vec::new());
    // The whole file is disabled text before the end-of-file token.
    let input = "#if (A||B)\nusing System;\nclass C\n{\n#if X||Y   \n    int x;\n#endif\n}\n#endif";
    let expected = "#if (A || B)\nusing System;\nclass C\n{\n#if X || Y\n    int x;\n#endif\n}\n#endif";
    assert_ws(input, expected, &opts);
    assert_ws(&format!("{input}\n"), &format!("{input}\n"), &opts);
    let mut none = opts.clone();
    none.space_around_binary_operators = BinaryOperatorSpacing::None;
    none.space_after_keywords_in_control_flow_statements = false;
    none.space_between_parentheses.expressions = true;
    let input = "#if (NET4 || NET45)\nusing System;\n#endif";
    assert_ws(input, "#if( NET4||NET45 )\nusing System;\n#endif", &none);
    // Only the last span: the first directive is not in it.
    let input = "#if  A||B  \nusing System;\n#endif\nclass C { }\n#if X||Y\n#endif\n// c";
    let expected = "#if  A||B  \nusing System;\n#endif\nclass C { }\n#if X || Y\n#endif\n// c";
    assert_ws(input, expected, &opts);
    let input = "class C { }\n#if X||Y\nfoo";
    assert_ws(input, "class C { }\n#if X || Y\nfoo", &opts);
    // Not when formatting is disabled there.
    let input = "class C { }\n#pragma warning disable format\n#if X||Y\n#endif\n// c";
    assert_ws(input, input, &opts);
}

/// A parameter whose attributes span several lines is not formatted from its first `[` to
/// its last token (`SuppressFormattingRule`: `AddSuppressAllOperationIfOnMultipleLine`): no
/// spacing, no line operation, no anchor delta for the lines inside; a line starting at the
/// token after `[` or at the last token still moves with its anchor, unless it follows the
/// `]` of an attribute list (that pair has a line operation). Trailing whitespace and tabs
/// are still rewritten. Verified with `dotnet format whitespace`.
#[test]
fn multi_line_parameter_attributes_suppress_formatting() {
    let input = "class C\n{\n    void M1(\n        [Foo(1,2)]   \n\t\tint  x,\n        [Bar]  // c  \n          int y, [Baz(1,2)] int z)\n    {\n    }\n    void M2([Foo]\n      int\n     x, [A] int\n  z)\n    {\n    }\n    void M3(\n        [Foo(\n            1,\n         2)] int y,\n        [\n  Foo] int w)\n    {\n    }\n    Action<int> a = ([Foo]\n        x) => { };\n    Action<int> b = ([Foo] int\n        x) => { };\n}\n";
    let mut opts = test_options();
    opts.indent_size = 2;
    opts.space_after_comma = false;
    let expected = "class C\n{\n  void M1(\n      [Foo(1,2)]\n        int  x,\n      [Bar]  // c  \n          int y,[Baz(1,2)] int z)\n  {\n  }\n  void M2([Foo]\n      int\n   x,[A] int\nz)\n  {\n  }\n  void M3(\n      [Foo(\n            1,\n         2)] int y,\n      [\nFoo] int w)\n  {\n  }\n  Action<int> a = ([Foo]\n        x) =>\n  { };\n  Action<int> b = ([Foo] int\n      x) =>\n  { };\n}\n";
    assert_ws(input, expected, &opts);
    // Every spacing option is suppressed inside; the gap before `[` is formatted.
    let input = "class C\n{\n    internal C(\n        [Foo(A.B | A.C, 2)]\n        Type t, [Bar(A.B | A.C, 2)] int x)\n    {\n    }\n}\n";
    let mut opts = test_options();
    opts.space_before_dot = true;
    opts.space_after_dot = true;
    opts.space_around_binary_operators = BinaryOperatorSpacing::None;
    opts.space_between_method_declaration_parameter_list_parentheses = true;
    let expected = "class C\n{\n    internal C(\n        [Foo(A.B | A.C, 2)]\n        Type t, [Bar(A . B|A . C, 2)] int x )\n    {\n    }\n}\n";
    assert_ws(input, expected, &opts);
}

/// With `csharp_space_around_binary_operators = none`, the operators Roslyn joins into other
/// tokens (`x! == y` -> `x!==y`) stay apart where spacing is suppressed: in an `ignore`d
/// declaration and in a parameter whose attributes span several lines.
/// Verified with `dotnet format whitespace`.
#[test]
fn token_changing_joins_respect_spacing_suppression() {
    let input = "class C\n{\n    int f = x! == y;\n    void M([Foo]\n        int a = 2 - -3)\n    {\n        var a = x! == y;\n        var b = 2 - -b;\n        a = x! == y;\n    }\n}\n";
    let mut opts = test_options();
    opts.space_around_binary_operators = BinaryOperatorSpacing::None;
    opts.space_around_declaration_statements = DeclarationStatementSpacing::Ignore;
    let expected = input.replace("        a = x! == y;", "        a=x!==y;");
    assert_eq!(format_str(input, &opts).formatted, expected);
}

/// `csharp_space_after_keywords_in_control_flow_statements` applies between `when` and any
/// `(` after it (`SpacingFormattingRule`: "Parent check not needed"), also when the `(`
/// starts a parenthesized expression, a cast or a tuple of a case label or a switch arm.
/// Verified with `dotnet format whitespace`.
#[test]
fn when_keyword_paren_takes_the_control_flow_keyword_option() {
    let input = "class C\n{\n    int M(object o, int a)\n    {\n        switch (o)\n        {\n            case int i when (i > 0):\n            case long l when ((int)l).ToString() is \"1\":\n            case short t when (a, a) is (1, 1):\n                break;\n        }\n        try { } catch when (a > 0) { }\n        return o switch\n        {\n            string b when (b as string)==null => 2,\n            _ => 0,\n        };\n    }\n}\n";
    let mut opts = test_options();
    opts.space_after_keywords_in_control_flow_statements = false;
    let expected = "class C\n{\n    int M(object o, int a)\n    {\n        switch(o)\n        {\n            case int i when(i > 0):\n            case long l when((int)l).ToString() is \"1\":\n            case short t when(a, a) is (1, 1):\n                break;\n        }\n        try { } catch when(a > 0) { }\n        return o switch\n        {\n            string b when(b as string) == null => 2,\n            _ => 0,\n        };\n    }\n}\n";
    assert_ws(input, expected, &opts);
}

/// The unmanaged calling conventions of a function pointer are spaced the same way whatever
/// the bracket and comma options (`SpacingFormattingRule`'s function pointer rules).
/// Verified with `dotnet format whitespace`.
#[test]
fn function_pointer_calling_conventions_ignore_bracket_and_comma_options() {
    let input = "unsafe class C\n{\n    delegate* unmanaged [ Cdecl ]<void> a;\n    delegate* unmanaged[Cdecl,Fastcall]< int , void > b;\n    delegate* unmanaged[ Cdecl  ,  Fastcall ]<void> c;\n    void M() { ((delegate* unmanaged[Stdcall]<int, void>)f)(42); }\n}\n";
    let mut opts = test_options();
    opts.space_before_open_square_brackets = true;
    opts.space_between_square_brackets = true;
    opts.space_before_comma = true;
    opts.space_after_comma = false;
    let expected = "unsafe class C\n{\n    delegate* unmanaged[Cdecl]<void> a;\n    delegate* unmanaged[Cdecl, Fastcall]<int ,void> b;\n    delegate* unmanaged[Cdecl, Fastcall]<void> c;\n    void M() { ((delegate* unmanaged[Stdcall]<int ,void>)f)(42); }\n}\n";
    assert_ws(input, expected, &opts);
}

/// A top-level statement is a `GlobalStatement`, a member declaration that
/// `SuppressFormattingRule` keeps on one line: `csharp_preserve_single_line_statements` and
/// `csharp_preserve_single_line_blocks = false` do not break it, unlike the same statement
/// in a method. Verified with `dotnet format whitespace`.
#[test]
fn top_level_statements_on_one_line_are_not_wrapped() {
    let input = "using System;\n\nif (args.Length == 1) Console.WriteLine(1);\nif (a) { b(); } else c();\nvar x = new { Id = 1, N = 2 };\nvoid L() { Console.WriteLine(1); }\nswitch (a) { case 1: break; }\nif (args.Length == 1)\n    Console.WriteLine(1); if (b) c();\nclass K { void M() { if (a) b(); } }\n";
    let mut opts = test_options();
    opts.preserve_single_line_statements = false;
    opts.preserve_single_line_blocks = false;
    let expected = "using System;\n\nif (args.Length == 1) Console.WriteLine(1);\nif (a) { b(); } else c();\nvar x = new { Id = 1, N = 2 };\nvoid L() { Console.WriteLine(1); }\nswitch (a) { case 1: break; }\nif (args.Length == 1)\n    Console.WriteLine(1);\nif (b) c();\nclass K\n{\n    void M()\n    {\n        if (a)\n            b();\n    }\n}\n";
    assert_ws(input, expected, &opts);
}

/// The initializer of a `with` expression is a `WithInitializerExpression`, which
/// `NewLineUserSettingFormattingRule` gives the object initializer brace rule even when it is
/// empty: with both preserve options off, `with { }` breaks like `with { X = 1 }` (an empty
/// `new Foo { }` keeps the object creation's own suppression). Verified with
/// `dotnet format whitespace`.
#[test]
fn empty_with_initializer_takes_the_object_initializer_brace_rule() {
    let input = "class C\n{\n    object M(R input)\n    {\n        var a = input with { };\n        var c = new Foo { };\n        return input with { };\n    }\n}\n";
    let mut opts = test_options();
    opts.preserve_single_line_blocks = false;
    opts.preserve_single_line_statements = false;
    let expected = "class C\n{\n    object M(R input)\n    {\n        var a = input with\n        {\n        };\n        var c = new Foo { };\n        return input with\n        {\n        };\n    }\n}\n";
    assert_ws(input, expected, &opts);
}

/// With `csharp_new_line_before_else = false`, an `else` kept on its own line after its `if`'s
/// `}` (by a comment or a directive) gets no line operation: it moves with the anchor of its
/// `if` statement, the first token on the `if`'s line. For an `else if`, that is the outer
/// `else`, which moves 2 columns when it joins its `}`; an `else` after `;` keeps its line
/// break. The comments before a moving `else` follow it. Verified with
/// `dotnet format whitespace`.
#[test]
fn unjoined_else_moves_with_the_anchor_of_its_if() {
    let input = "class C\n{\n    void M()\n    {\n        if (a)\n        {\n        }\n#if FOO\n        else if (b)\n        {\n        }\n#endif\n        else\n        {\n        }\n        if (a)\n        {\n        }\n        else if (b)\n        {\n        }\n        // c\n        else\n        {\n        }\n        if (a)\n        {\n        }\n        // c\n      else\n        {\n        }\n        if (a)\n        {\n        }\n        else if (b)\n        {\n        }\n#if FOO\n        else if (c)\n        {\n        }\n#endif\n        else\n        {\n        }\n        if (a)\n            x();\n        else\n            y();\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        if (a)\n        {\n        }\n#if FOO\n        else if (b)\n        {\n        }\n#endif\n        else\n        {\n        }\n        if (a)\n        {\n        } else if (b)\n        {\n        }\n          // c\n          else\n        {\n        }\n        if (a)\n        {\n        }\n        // c\n      else\n        {\n        }\n        if (a)\n        {\n        } else if (b)\n        {\n        }\n#if FOO\n        else if (c)\n        {\n        }\n#endif\n          else\n        {\n        }\n        if (a)\n            x();\n        else\n            y();\n    }\n}\n";
    let mut opts = test_options();
    opts.preprocessor_symbols = Some(Vec::new());
    opts.new_line_before_else = false;
    assert_ws(input, expected, &opts);
}

/// An `else` after `#endif` whose anchor does not move keeps its column; the directives and
/// the disabled text (indented with tabs) before it stay as written. Verified with
/// `dotnet format whitespace`.
#[test]
fn unmoved_else_keeps_the_directives_before_it() {
    let input = "class C\n{\n    int M()\n    {\n        if (a) {\n            return 1;\n        } else if (b) {\n            return 2;\n        }\n#if DEBUG\n\t\telse if (c)\n\t\t{\n\t\t\treturn 3;\n\t\t}\n#endif\n          else if (d) {\n            return 4;\n        }\n        return 0;\n    }\n}\n";
    let expected = "class C {\n    int M() {\n        if (a) {\n            return 1;\n        } else if (b) {\n            return 2;\n        }\n#if DEBUG\n\t\telse if (c)\n\t\t{\n\t\t\treturn 3;\n\t\t}\n#endif\n          else if (d) {\n            return 4;\n        }\n        return 0;\n    }\n}\n";
    let mut opts = test_options();
    opts.preprocessor_symbols = Some(Vec::new());
    opts.new_line_before_else = false;
    opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    assert_ws(input, expected, &opts);
}

/// A clause keyword left to its anchor moves with its whole line: a `/* */` comment before it
/// on that line shifts by the anchor's delta too (`/* f */ else` after a joined `} else if`
/// moves 2 columns). Verified with `dotnet format whitespace`.
#[test]
fn block_comment_before_an_anchored_clause_keyword_moves_with_its_line() {
    let input = "class C\n{\n    void M()\n    {\n        try\n        {\n        }\n        // c\n        /* d */ catch\n        {\n        }\n        /* e */ finally\n        {\n        }\n        if (a)\n        {\n        }\n        else if (b)\n        {\n        }\n          /* f */ else\n        {\n        }\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        try\n        {\n        }\n        // c\n        /* d */ catch\n        {\n        }\n        /* e */ finally\n        {\n        }\n        if (a)\n        {\n        } else if (b)\n        {\n        }\n            /* f */ else\n        {\n        }\n    }\n}\n";
    let mut opts = test_options();
    opts.new_line_before_else = false;
    opts.new_line_before_catch = false;
    opts.new_line_before_finally = false;
    assert_ws(input, expected, &opts);
}

/// `csharp_space_around_declaration_statements = ignore`: Spacing is suppressed from the first to the last token of fields, events, local
/// declarations (using declarations too) and enum members; properties, assignments and `for`
/// headers are spaced as usual.
/// Verified with `dotnet format whitespace`.
#[test]
fn declaration_statements_ignore_suppresses_spacing_in_declarations() {
    let input = "class C\n{\n    int  f  =  a+b ,g=1;\n    event  Action  E ;\n    event Action  F { add {x=1;} remove { } }\n    int P  { get; set; }   =  3;\n    Foo[] q = new []{ new Foo {A=1}, new Foo{ A = 2} } ;\n    enum E { A  =  1, B=2 }\n    void M()\n    {\n        var x = new Source3 {Value = 3};\n        int y=(int)z, w  =  M( a,b );\n        using var u = new  U();\n        const int k=1;\n        x  =  new Source3 {Value = 3};\n        for (int i=0; i<3; i++) { }\n        var t\t= 1;\n        Func<int,int> f = q=>{ return q+1; };\n        var l = Items\n            .Where(q=>q > 1) .ToList();\n    }\n}\n";
    let expected = "class C\n{\n    int  f  =  a+b ,g=1;\n    event  Action  E ;\n    event Action  F { add {x=1;} remove { } }\n    int P { get; set; } = 3;\n    Foo[] q = new []{ new Foo {A=1}, new Foo{ A = 2} } ;\n    enum E { A  =  1, B=2 }\n    void M()\n    {\n        var x = new Source3 {Value = 3};\n        int y=(int)z, w  =  M( a,b );\n        using var u = new  U();\n        const int k=1;\n        x = new Source3 { Value = 3 };\n        for (int i = 0; i < 3; i++) { }\n        var t   = 1;\n        Func<int,int> f = q=>{ return q+1; };\n        var l = Items\n            .Where(q=>q > 1) .ToList();\n    }\n}\n";
    let mut opts = test_options();
    opts.space_around_declaration_statements = DeclarationStatementSpacing::Ignore;
    let res = format_str(input, &opts);
    assert_eq!(res.formatted, expected);
    assert_eq!(format_str(expected, &opts).formatted, expected);
}

/// `csharp_space_around_declaration_statements = ignore`: No anchor or base token delta moves the lines inside such a declaration: method chain
/// continuations and lambda bodies keep their columns, while lines with their own line
/// operation (statements of a lambda body, object initializer braces) are indented as usual.
/// Verified with `dotnet format whitespace`.
#[test]
fn declaration_statements_ignore_skips_anchor_deltas_inside_declarations() {
    let input = "class C\n{\n  Func<int> f = () =>\n  {\n     return 1;\n  };\n  Func<int> g = () =>\n        {\n           return 1;\n        };\n  int[] a = new[]\n  {\n    1, 2\n  };\n  int h = Foo(\n          1,\n     2);\n  void M()\n  {\n      var orderFaker = new Faker<Order>()\n         .UseSeed(88)\n         .RuleFor(o => o.Item, f =>\n         {\n             return 1;\n         });\n      var x = new Foo\n      {\n         A = 1,\n          B = 2\n      };\n      Action q = () =>\n      {\n         Do();\n      };\n      Bar(new Faker<Order>()\n         .UseSeed(88));\n      var y = Items.Where(t =>\n      {\n          return true;\n      });\n  }\n}\n";
    let expected = "class C\n{\n    Func<int> f = () =>\n  {\n      return 1;\n  };\n    Func<int> g = () =>\n        {\n            return 1;\n        };\n    int[] a = new[]\n  {\n    1, 2\n  };\n    int h = Foo(\n          1,\n     2);\n    void M()\n    {\n        var orderFaker = new Faker<Order>()\n         .UseSeed(88)\n         .RuleFor(o => o.Item, f =>\n         {\n             return 1;\n         });\n        var x = new Foo\n        {\n            A = 1,\n            B = 2\n        };\n        Action q = () =>\n      {\n          Do();\n      };\n        Bar(new Faker<Order>()\n           .UseSeed(88));\n        var y = Items.Where(t =>\n      {\n          return true;\n      });\n    }\n}\n";
    let mut opts = test_options();
    opts.space_around_declaration_statements = DeclarationStatementSpacing::Ignore;
    let res = format_str(input, &opts);
    assert_eq!(res.formatted, expected);
    assert_eq!(format_str(expected, &opts).formatted, expected);
}

/// `csharp_space_around_declaration_statements = ignore`: Whitespace-only trivia is still normalized (trailing whitespace, tabs) and a `;` on its own
/// line, outside the interior token pairs, still moves with its statement.
/// Verified with `dotnet format whitespace`.
#[test]
fn declaration_statements_ignore_still_normalizes_whitespace_trivia() {
    let input = "class C\n{\n  void M()\n  {\n      var a = \n          1;\n      var b = Foo()   \n\t\t  .Bar();\n      var c = Foo()\n\t\t\t.Bar();\n      Action d = () =>\n      {\n\t\t\tDo();   \n\t\tDo();\n      };\n        var e = Foo()  \n           .Bar() // c  \n          ;\n      int f = 1;  \n      x = 1;  \n  }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        var a =\n          1;\n        var b = Foo()\n          .Bar();\n        var c = Foo()\n            .Bar();\n        Action d = () =>\n      {\n          Do();\n          Do();\n      };\n        var e = Foo()\n           .Bar() // c  \n          ;\n        int f = 1;\n        x = 1;\n    }\n}\n";
    let mut opts = test_options();
    opts.space_around_declaration_statements = DeclarationStatementSpacing::Ignore;
    let res = format_str(input, &opts);
    assert_eq!(res.formatted, expected);
    assert_eq!(format_str(expected, &opts).formatted, expected);
}

/// `csharp_space_around_declaration_statements = ignore`: The holes of interpolated strings inside such a declaration keep their spacing.
/// Verified with `dotnet format whitespace`.
#[test]
fn declaration_statements_ignore_keeps_interpolation_hole_spacing() {
    let input = "class C\n{\n    string s = $\"{a+b}\";\n    void M()\n    {\n        var t = $\"{a+b} {c,-3}\";\n        x = $\"{a+b}\";\n        var u = $@\"{a+b}\n{c+d}\";\n        var v = $\"\"\"\n            {a+b}\n            \"\"\";\n        Foo($\"{a+b}\");\n    }\n}\n";
    let expected = "class C\n{\n    string s = $\"{a+b}\";\n    void M()\n    {\n        var t = $\"{a+b} {c,-3}\";\n        x = $\"{a + b}\";\n        var u = $@\"{a+b}\n{c+d}\";\n        var v = $\"\"\"\n            {a+b}\n            \"\"\";\n        Foo($\"{a + b}\");\n    }\n}\n";
    let mut opts = test_options();
    opts.space_around_declaration_statements = DeclarationStatementSpacing::Ignore;
    let res = format_str(input, &opts);
    assert_eq!(res.formatted, expected);
    assert_eq!(format_str(expected, &opts).formatted, expected);
}

/// `csharp_space_around_declaration_statements = ignore`: Trivia holding a comment or a directive is left as written while its token's line does
/// not move (`ComplexTrivia.ShouldFormat`), trailing whitespace and tabs included.
/// Verified with `dotnet format whitespace`.
#[test]
fn declaration_statements_ignore_keeps_complex_trivia() {
    let input = "class C\n{\n   void M()\n   {\n      var d = \n#if A\n            (Action) setter\n#else\n            (Action)  other\n#endif\n      ;\n\t\tvar csv = Write(w =>\n\t\t{\n\t\t\tw.A();\n#if NET\n\t\t\tw.B();\n#endif\n\t\t\tw.C();\n\t\t\t\t\t// note\n\t\t\tw.D();\n\t\t});\n   }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        var d = \n#if A\n            (Action) setter\n#else\n            (Action)  other\n#endif\n        ;\n        var csv = Write(w =>\n        {\n            w.A();\n#if NET\n\t\t\tw.B();\n#endif\n\t\t\tw.C();\n\t\t\t\t\t// note\n\t\t\tw.D();\n        });\n    }\n}\n";
    let mut opts = test_options();
    opts.space_around_declaration_statements = DeclarationStatementSpacing::Ignore;
    // As the CLI does with no project: `#if A` is evaluated (A undefined).
    opts.preprocessor_symbols = Some(Vec::new());
    let res = format_str(input, &opts);
    assert_eq!(res.formatted, expected);
    assert_eq!(format_str(expected, &opts).formatted, expected);
}

/// The `(` of an extension block follows `extension` (a keyword, not the identifier
/// `SpacingFormattingRule`'s method declaration name rule needs): no space, whatever
/// `csharp_space_between_method_declaration_name_and_open_parenthesis` says; after a type
/// parameter list it follows the option. Verified with `dotnet format whitespace`.
#[test]
fn extension_block_parameter_list_takes_no_space_after_the_keyword() {
    let input = "static class E\n{\n    extension  (int i)\n    {\n        public int M  () => i;\n    }\n    extension<T>(T t) { }\n    extension(string s) { }\n}\n";
    let expected = "static class E\n{\n    extension( int i )\n    {\n        public int M () => i;\n    }\n    extension<T> ( T t ) { }\n    extension( string s ) { }\n}\n";
    let mut opts = test_options();
    opts.space_between_method_declaration_name_and_open_parenthesis = true;
    opts.space_between_method_declaration_parameter_list_parentheses = true;
    assert_ws(input, expected, &opts);
}

/// Interpolation holes are formatted whatever the options do to the wrapper they are
/// formatted in (`void __M ()`). Verified with `dotnet format whitespace`.
#[test]
fn interpolation_holes_are_formatted_when_the_wrapper_is_respaced() {
    let input = "class C\n{\n   void M()\n   {\n      var a = c2 is null ? string.Empty : $\"{'`'+c2.code+'`',-14}\";\n      x = $\"{a+b} {(c?d:e)}\";\n   }\n}\n";
    let expected = "class C\n{\n    void M ()\n    {\n        var a = c2 is null ? string.Empty : $\"{'`' + c2.code + '`',-14}\";\n        x = $\"{a + b} {(c ? d : e)}\";\n    }\n}\n";
    let mut opts = test_options();
    opts.space_between_method_declaration_name_and_open_parenthesis = true;
    let res = format_str(input, &opts);
    assert_eq!(res.formatted, expected);
    assert_eq!(format_str(expected, &opts).formatted, expected);
}

#[test]
fn binary_operator_option_scope_matches_roslyn() {
    let input = "[Obsolete(A  =  1, B=2)]\nclass C\n{\n    int x  =  1+2;\n    void M(int p  =  4)\n    {\n        var a  =  1   *   2;\n        a    +=  1;\n        var o = new { A  =  1, B=2 };\n        var w = r with { A  =  1 };\n        var s = o  as  string;\n        var t = o  is  List<int>;\n        var u = o  is  null;\n        var v = o  is  string  z;\n    }\n}\n";

    let mut opts = test_options();
    opts.space_around_binary_operators = BinaryOperatorSpacing::None;
    let expected = "[Obsolete(A = 1, B = 2)]\nclass C\n{\n    int x = 1+2;\n    void M(int p = 4)\n    {\n        var a = 1*2;\n        a+=1;\n        var o = new { A = 1, B = 2 };\n        var w = r with { A=1 };\n        var s = o as string;\n        var t = o is List<int>;\n        var u = o is null;\n        var v = o is string z;\n    }\n}\n";
    assert_ws(input, expected, &opts);

    let mut opts = test_options();
    opts.space_around_binary_operators = BinaryOperatorSpacing::Ignore;
    let expected = "[Obsolete(A = 1, B = 2)]\nclass C\n{\n    int x = 1+2;\n    void M(int p = 4)\n    {\n        var a = 1   *   2;\n        a    +=  1;\n        var o = new { A = 1, B = 2 };\n        var w = r with { A  =  1 };\n        var s = o  as  string;\n        var t = o  is  List<int>;\n        var u = o is null;\n        var v = o is string z;\n    }\n}\n";
    assert_ws(input, expected, &opts);
}

/// Roslyn's comma options only cover `IsCommaWithCustomSpacing` commas (argument, parameter and
/// type argument lists, initializers, tuples, collections, brackets, list patterns); other
/// commas get no space before and one after. A comma before a list pattern or collection
/// expression always follows `AfterComma`.
#[test]
fn comma_options_cover_only_roslyn_custom_spacing_commas() {
    let mut opts = test_options();
    opts.space_before_comma = true;
    opts.space_after_comma = false;
    let input = "using System;\n[A, B]\n[assembly: X(1, 2)]\nenum E { A, B, C }\nclass C<T, U> : I1, I2 where T : class, new()\n{\n    int a, b;\n    Dictionary<int, string> d;\n    Func<int, int> f = (x) => x;\n    void M<V, W>(int p, int q)\n    {\n        int i = 0, j = 1;\n        for (i = 0, j = 1; i < 2; i++, j++) { }\n        var s = x switch { 1 => 1, 2 => 2, _ => 3 };\n        var t = (1, 2);\n        (int, int) u = t;\n        var (k, l) = t;\n        var o = new { A = 1, B = 2 };\n        var arr = new[] { 1, 2 };\n        int[] col = [1, 2];\n        var e = x[1, 2];\n        if (x is { A: 1, B: 2 }) { }\n        if (x is Point(1, 2)) { }\n        if (x is [1, 2]) { }\n        var q = from a in b orderby a.X, a.Y select a;\n        var g = typeof(Dictionary<,>);\n        delegate*<int, int> fp;\n        M(p: 1, q: 2);\n        var str = $\"{a,5}\";\n    }\n    int this[int a, int b] => 0;\n}\n";
    let expected = "using System;\n[A, B]\n[assembly: X(1 ,2)]\nenum E { A, B, C }\nclass C<T, U> : I1, I2 where T : class, new()\n{\n    int a, b;\n    Dictionary<int ,string> d;\n    Func<int ,int> f = (x) => x;\n    void M<V, W>(int p ,int q)\n    {\n        int i = 0, j = 1;\n        for (i = 0, j = 1; i < 2; i++, j++) { }\n        var s = x switch { 1 => 1, 2 => 2, _ => 3 };\n        var t = (1 ,2);\n        (int ,int) u = t;\n        var (k ,l) = t;\n        var o = new { A = 1 ,B = 2 };\n        var arr = new[] { 1 ,2 };\n        int[] col = [1 ,2];\n        var e = x[1 ,2];\n        if (x is { A: 1, B: 2 }) { }\n        if (x is Point(1, 2)) { }\n        if (x is [1 ,2]) { }\n        var q = from a in b orderby a.X, a.Y select a;\n        var g = typeof(Dictionary<,>);\n        delegate*<int ,int> fp;\n        M(p: 1 ,q: 2);\n        var str = $\"{a,5}\";\n    }\n    int this[int a ,int b] => 0;\n}\n";
    assert_ws(input, expected, &opts);
    let input = "class C\n{\n    int[] a = [1], b = [2];\n    void M()\n    {\n        var s = x switch { (1, 2) => 1, [3, 4] => 2, _ => 4 };\n    }\n}\n";
    let expected = "class C\n{\n    int[] a = [1], b = [2];\n    void M()\n    {\n        var s = x switch { (1, 2) => 1,[3 ,4] => 2, _ => 4 };\n    }\n}\n";
    assert_ws(input, expected, &opts);
}

/// SuppressFormattingRule suppresses spacing from the token before an array or collection
/// initializer's `{` through its `}` when that span is on multiple lines, so a single-line
/// initializer that starts its own line keeps its spacing; object initializers do not.
#[test]
fn single_line_initializer_on_its_own_line_keeps_its_spacing() {
    let input = "class C\n{\n    private static readonly double[] A =\n        {-39.696830d, 220.946098d};\n    private static readonly double[] B = {-39.696830d, 220.946098d};\n\n    void M()\n    {\n        var a = new List<int>\n            {1,  2};\n        var d = new int[]\n            {  1,2  };\n        M(new[]\n            {1, 2});\n    }\n}\n";
    let expected = "class C\n{\n    private static readonly double[] A =\n        {-39.696830d, 220.946098d};\n    private static readonly double[] B = { -39.696830d, 220.946098d };\n\n    void M()\n    {\n        var a = new List<int>\n            {1,  2};\n        var d = new int[]\n            {  1,2  };\n        M(new[]\n            {1, 2});\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

/// Interpolation holes are formatted under any indentation settings (the wrapper they are
/// formatted in follows `indent_size` and `indent_style`).
#[test]
fn interpolation_holes_are_formatted_with_any_indentation() {
    let mut opts = test_options();
    opts.indent_size = 3;
    let input = "class C\n{\n   void M()\n   {\n      var a = c2 is null ? string.Empty : $\"{'`'+c2.code+'`',-14}\";\n   }\n}\n";
    let expected = "class C\n{\n   void M()\n   {\n      var a = c2 is null ? string.Empty : $\"{'`' + c2.code + '`',-14}\";\n   }\n}\n";
    let res = format_str(input, &opts);
    assert_eq!(res.formatted, expected);
    assert_eq!(format_str(expected, &opts).formatted, expected);

    let mut opts = test_options();
    opts.indent_style = IndentStyle::Tab;
    let input = "class C\n{\n\tvoid M()\n\t{\n\t\tvar b = $\"{x+y}\";\n\t}\n}\n";
    let expected = "class C\n{\n\tvoid M()\n\t{\n\t\tvar b = $\"{x + y}\";\n\t}\n}\n";
    let res = format_str(input, &opts);
    assert_eq!(res.formatted, expected);
    assert_eq!(format_str(expected, &opts).formatted, expected);
}

/// A lambda with a tuple return type (`(A, B) ((A, B) t) => t`) parses as a lambda, and a
/// tuple type's `)` is never a cast: `(int, int)t` gets a space.
#[test]
fn lambda_with_tuple_return_type_and_tuple_typed_names() {
    let input = "class Program\n{\n    object F = Func((A,B)((A,B)t)=>t);\n    void M((int,int)t) { (int,int)v = default; var w = ((int,int))x; }\n}\n";
    let expected = "class Program\n{\n    object F = Func((A, B) ((A, B) t) => t);\n    void M((int, int) t) { (int, int) v = default; var w = ((int, int))x; }\n}\n";
    assert_ws(input, expected, &test_options());
}

/// Roslyn reads an identifier after `delegate*` that is followed by `[` or `<` as a misspelled
/// calling convention and leaves the space around it as written; the rest is formatted.
#[test]
fn function_pointer_with_unrecognized_calling_convention() {
    let input = "unsafe class C\n{\n    delegate *invalid [ Cdecl ,  Thiscall ] < int ,  int > a;\n    delegate *   foo   <int> c;\n    void M(delegate*bad<int> p) { }\n}\n";
    let expected = "unsafe class C\n{\n    delegate*invalid [Cdecl, Thiscall]<int, int> a;\n    delegate*   foo   <int> c;\n    void M(delegate*bad<int> p) { }\n}\n";
    let res = format_str(input, &test_options());
    assert_eq!(res.formatted, expected);
    assert_eq!(format_str(expected, &test_options()).formatted, expected);
}

#[test]
fn collapses_horizontal_spaces_respecting_declaration_ignore_and_eol_comments() {
    let input = "class C\n{\n    int   x   =   1;   // aligned comment\n    float foo =   2;   // second comment\n}\n";

    // Default: collapses spaces between tokens, preserves spaces before EOL comments!
    let expected_default = "class C\n{\n    int x = 1;   // aligned comment\n    float foo = 2;   // second comment\n}\n";
    assert_ws(input, expected_default, &test_options());

    // DeclarationStatementSpacing::Ignore preserves vertical alignment!
    let mut opts_ignore = test_options();
    opts_ignore.space_around_declaration_statements = DeclarationStatementSpacing::Ignore;
    assert_ws(input, input, &opts_ignore);
}

// =============================================================================
// 5. Pass 4: Contextual Indentation & Protection of Raw/Verbatim/Comments
// =============================================================================

#[test]
fn indents_tabs_and_two_spaces_and_file_scoped_namespace() {
    let input = "namespace Demo;\n\npublic class Foo\n{\npublic int Bar()\n{\nreturn 42;\n}\n}\n";

    let mut opts_2 = test_options();
    opts_2.indent_size = 2;
    assert_ws(
        input,
        "namespace Demo;\n\npublic class Foo\n{\n  public int Bar()\n  {\n    return 42;\n  }\n}\n",
        &opts_2,
    );

    let mut opts_tab = test_options();
    opts_tab.indent_style = IndentStyle::Tab;
    assert_ws(
        input,
        "namespace Demo;\n\npublic class Foo\n{\n\tpublic int Bar()\n\t{\n\t\treturn 42;\n\t}\n}\n",
        &opts_tab,
    );
}

#[test]
fn indents_block_contents_false_and_whitesmiths_indent_braces() {
    let input = "class Foo\n{\n    void Bar()\n    {\n        int x = 1;\n    }\n}\n";

    // Verified with `dotnet format whitespace` (SDK 10.0.401): without block contents
    // indentation the members of the class stay indented.
    let mut opts_no_contents = test_options();
    opts_no_contents.indent_block_contents = false;
    assert_ws(
        input,
        "class Foo\n{\n    void Bar()\n    {\n    int x = 1;\n    }\n}\n",
        &opts_no_contents,
    );

    let mut opts_braces = test_options();
    opts_braces.indent_braces = true;
    assert_ws(
        input,
        "class Foo\n    {\n    void Bar()\n        {\n        int x = 1;\n        }\n    }\n",
        &opts_braces,
    );
}

#[test]
fn switch_case_indentation_all_combinations() {
    let messy = r#"class C
{
void M(int x)
{
switch (x)
{
case 0:
DoA();
break;
case 1:
{
DoB();
break;
}
default:
break;
}
}
}
"#;

    // 1. Roslyn defaults (all true)
    let expected_default = r#"class C
{
    void M(int x)
    {
        switch (x)
        {
            case 0:
                DoA();
                break;
            case 1:
                {
                    DoB();
                    break;
                }
            default:
                break;
        }
    }
}
"#;
    assert_ws(messy, expected_default, &test_options());

    // 2. indent_switch_labels = false
    let mut opts_no_labels = test_options();
    opts_no_labels.indent_switch_labels = false;
    let expected_no_labels = r#"class C
{
    void M(int x)
    {
        switch (x)
        {
        case 0:
            DoA();
            break;
        case 1:
            {
                DoB();
                break;
            }
        default:
            break;
        }
    }
}
"#;
    assert_ws(messy, expected_no_labels, &opts_no_labels);

    // 3. indent_case_contents = false, indent_case_contents_when_block = false
    let mut opts_flat_case = test_options();
    opts_flat_case.indent_case_contents = false;
    opts_flat_case.indent_case_contents_when_block = false;
    let expected_flat_case = r#"class C
{
    void M(int x)
    {
        switch (x)
        {
            case 0:
            DoA();
            break;
            case 1:
            {
                DoB();
                break;
            }
            default:
            break;
        }
    }
}
"#;
    assert_ws(messy, expected_flat_case, &opts_flat_case);
}

#[test]
fn label_indentation_all_three_modes() {
    let input = r#"class C
{
    void M()
    {
        done:
        return;
    }
}
"#;

    // Default: OneLessThanCurrent
    assert_ws(
        input,
        "class C\n{\n    void M()\n    {\n    done:\n        return;\n    }\n}\n",
        &test_options(),
    );

    // FlushLeft
    let mut opts_flush = test_options();
    opts_flush.indent_labels = LabelIndentation::FlushLeft;
    assert_ws(
        input,
        "class C\n{\n    void M()\n    {\ndone:\n        return;\n    }\n}\n",
        &opts_flush,
    );

    // NoChange
    let mut opts_no_change = test_options();
    opts_no_change.indent_labels = LabelIndentation::NoChange;
    assert_ws(input, input, &opts_no_change);
}

#[test]
fn continuation_indentation_fluent_chains_params_attributes_and_lambdas() {
    let messy = r#"[Serializable]
public class Service<T>
where T : class
{
[Obsolete("old")]
public void Process(
int a,
int b)
{
var result = items
.Where(x => x > 0)
.Select(x =>
{
return x * 2;
})
.ToList();
// trailing comment inside block
}
}
"#;

    // Verified with `dotnet format whitespace`: continuation lines keep their column relative
    // to the line they continue, so unindented ones move only by that line's shift.
    let expected = r#"[Serializable]
public class Service<T>
where T : class
{
    [Obsolete("old")]
    public void Process(
    int a,
    int b)
    {
        var result = items
        .Where(x => x > 0)
        .Select(x =>
        {
            return x * 2;
        })
        .ToList();
        // trailing comment inside block
    }
}
"#;
    assert_ws(messy, expected, &test_options());
}

#[test]
fn raw_and_verbatim_multiline_strings_are_never_mutated() {
    let input = "class C\n{\nvoid M()\n{\nvar raw = \"\"\"\n  keep   leading and trailing   \n    exact indentation\n  \"\"\";\nvar verb = @\"line1   \n  line2\t\nline3\";\n}\n}\n";

    let expected = "class C\n{\n    void M()\n    {\n        var raw = \"\"\"\n  keep   leading and trailing   \n    exact indentation\n  \"\"\";\n        var verb = @\"line1   \n  line2\t\nline3\";\n    }\n}\n";

    let mut opts = test_options();
    opts.trim_trailing_whitespace = true;
    opts.end_of_line = EndOfLine::Lf;
    assert_ws(input, expected, &opts);
}

#[test]
fn preserves_relative_indentation_in_multiline_comments_and_preprocessor_alignment() {
    let input = r#"class C
{
    #if DEBUG
    void M()
    {
    #region Inner
    /*
     * First line
     *   Indented line
     */
    int x = 1;
    #endregion
    }
    #endif
}
"#;

    let expected = r#"class C
{
#if DEBUG
    void M()
    {
        #region Inner
        /*
         * First line
         *   Indented line
         */
        int x = 1;
        #endregion
    }
#endif
}
"#;
    assert_ws(input, expected, &test_options());
}

#[test]
fn handles_severe_syntax_errors_without_panicking_or_corrupting() {
    let broken = "public class Broken {\n    void M( {\n        int x = ;\n";
    let res = format_str(broken, &test_options());
    assert!(!res.syntax_errors.is_empty());
    assert!(non_trivia_tokens_match(broken, &res.formatted));
    // Must remain idempotent even on broken input!
    let res2 = format_str(&res.formatted, &test_options());
    assert_eq!(res2.formatted, res.formatted);
}

// =============================================================================
// 6. Pass 5: Syntactic Style Rules (`FormatMode::Style`)
// =============================================================================

#[test]
fn style_preferred_modifier_order_reorders_and_preserves_partial_and_ref_readonly() {
    let input = r#"static public partial class Util
{
    readonly private static int _value = 1;
    async static public Task RunAsync() => Task.CompletedTask;
    static public ref readonly int GetRef(ref int x) => ref x;
}
"#;

    let expected = r#"public static partial class Util
{
    private static readonly int _value = 1;
    public static async Task RunAsync() => Task.CompletedTask;
    public static ref readonly int GetRef(ref int x) => ref x;
}
"#;

    assert_style(input, expected, &test_options());
}

#[test]
fn style_prefer_braces_true_and_when_multiline() {
    let input = r#"class C
{
    void M(int n, int[] xs)
    {
        if (n > 0) return;
        else if (n < 0)
            Throw();
        else
            Log();

        for (int i = 0; i < n; i++)
            Step(i);

        foreach (var x in xs)
            Step(x);

        while (n > 0)
            n--;

        do
            n++;
        while (n < 5);
    }
}
"#;

    // PreferBraces::True wraps every braceless control body (never wrapping `else if`!).
    let mut opts_true = test_options();
    opts_true.prefer_braces = PreferBraces::True;
    let expected_true = r#"class C
{
    void M(int n, int[] xs)
    {
        if (n > 0)
        {
            return;
        }
        else if (n < 0)
        {
            Throw();
        }
        else
        {
            Log();
        }

        for (int i = 0; i < n; i++)
        {
            Step(i);
        }

        foreach (var x in xs)
        {
            Step(x);
        }

        while (n > 0)
        {
            n--;
        }

        do
        {
            n++;
        }
        while (n < 5);
    }
}
"#;
    assert_style(input, expected_true, &opts_true);

    // PreferBraces::WhenMultiline keeps single-line `if (n > 0) return;` unwrapped!
    let mut opts_multi = test_options();
    opts_multi.prefer_braces = PreferBraces::WhenMultiline;
    let res_multi = format_str_with_mode(input, &opts_multi, FormatMode::Style);
    assert!(res_multi.formatted.contains("if (n > 0) return;"));
    assert!(res_multi.formatted.contains("else if (n < 0)\n        {\n            Throw();\n        }"));
    let res_multi_2 = format_str_with_mode(&res_multi.formatted, &opts_multi, FormatMode::Style);
    assert!(!res_multi_2.changed);
}

#[test]
fn style_prefer_braces_wraps_nested_braceless_statements() {
    let input = "class C\n{\n    void M(bool a, bool b)\n    {\n        if (a)\n            if (b)\n                Go();\n    }\n}\n";
    let expected = "class C\n{\n    void M(bool a, bool b)\n    {\n        if (a)\n        {\n            if (b)\n            {\n                Go();\n            }\n        }\n    }\n}\n";
    assert_style(input, expected, &test_options());
}

#[test]
fn style_namespace_declarations_file_scoped_and_block_scoped() {
    let block_src = r#"using System;

namespace MyApp.Core
{
    public class Widget
    {
        public int Id { get; set; }
    }
}
"#;
    let file_scoped_src = r#"using System;

namespace MyApp.Core;

public class Widget
{
    public int Id { get; set; }
}
"#;

    let mut to_file = test_options();
    to_file.namespace_declarations = NamespaceDeclarationPreference::FileScoped;
    assert_style(block_src, file_scoped_src, &to_file);

    let mut to_block = test_options();
    to_block.namespace_declarations = NamespaceDeclarationPreference::BlockScoped;
    assert_style(file_scoped_src, block_src, &to_block);
}

#[test]
fn style_using_directive_placement_outside_and_inside_namespace() {
    let inside_src = r#"namespace Demo
{
    using System.Text;
    using System;

    public class Foo
    {
    }
}
"#;
    let outside_src = r#"using System;
using System.Text;

namespace Demo
{
    public class Foo
    {
    }
}
"#;

    let mut to_outside = test_options();
    to_outside.using_directive_placement = UsingDirectivePlacement::OutsideNamespace;
    assert_style(inside_src, outside_src, &to_outside);

    let mut to_inside = test_options();
    to_inside.using_directive_placement = UsingDirectivePlacement::InsideNamespace;
    let expected_inside = r#"namespace Demo
{
    using System;
    using System.Text;

    public class Foo
    {
    }
}
"#;
    assert_style(outside_src, expected_inside, &to_inside);
}

#[test]
fn style_using_placement_keeps_global_usings_outside_namespace() {
    let input = r#"global using System;
using System.Text;

namespace Demo
{
    public class Foo
    {
    }
}
"#;
    let mut opts = test_options();
    opts.using_directive_placement = UsingDirectivePlacement::InsideNamespace;

    let expected = r#"global using System;

namespace Demo
{
    using System.Text;

    public class Foo
    {
    }
}
"#;
    assert_style(input, expected, &opts);
}

#[test]
fn style_require_accessibility_modifiers_always_and_for_non_interface_members() {
    let input = r#"interface IService
{
    void Execute();
}

class Service : IService
{
    static Service() { }
    ~Service() { }
    int _count;
    void Helper() { }
    void IService.Execute() { }
}
"#;

    let mut opts_non_iface = test_options();
    opts_non_iface.require_accessibility_modifiers =
        AccessibilityModifierPreference::ForNonInterfaceMembers;

    let expected_non_iface = r#"internal interface IService
{
    void Execute();
}

internal class Service : IService
{
    static Service() { }
    ~Service() { }
    private int _count;
    private void Helper() { }
    void IService.Execute() { }
}
"#;
    assert_style(input, expected_non_iface, &opts_non_iface);

    let mut opts_always = test_options();
    opts_always.require_accessibility_modifiers = AccessibilityModifierPreference::Always;

    let expected_always = r#"internal interface IService
{
    public void Execute();
}

internal class Service : IService
{
    static Service() { }
    ~Service() { }
    private int _count;
    private void Helper() { }
    void IService.Execute() { }
}
"#;
    assert_style(input, expected_always, &opts_always);
}

#[test]
fn style_combined_end_to_end_pipeline() {
    let input = r#"namespace Demo {
using System.Text;
using System;

static class Helper {
readonly static int Value=42;
static int Compute(int x) {
if(x>0) return x+Value;
return 0;
}
}
}
"#;

    let mut opts = test_options();
    opts.namespace_declarations = NamespaceDeclarationPreference::FileScoped;
    opts.using_directive_placement = UsingDirectivePlacement::OutsideNamespace;
    opts.require_accessibility_modifiers = AccessibilityModifierPreference::ForNonInterfaceMembers;
    opts.prefer_braces = PreferBraces::True;

    let expected = r#"using System;
using System.Text;

namespace Demo;

internal static class Helper
{
    private static readonly int Value = 42;
    private static int Compute(int x)
    {
        if (x > 0)
        {
            return x + Value;
        }
        return 0;
    }
}
"#;
    assert_style(input, expected, &opts);
}

// =============================================================================
// 7. Unified Diff & TextEdit Tests
// =============================================================================

#[test]
fn unified_diff_empty_when_unchanged_and_standard_format_when_changed() {
    assert_eq!(unified_diff("Program.cs", "int x = 1;\n", "int x = 1;\n"), "");

    let orig = "using System;\n\nclass Foo {\n    int x=1;\n}\n";
    let fmt = "using System;\n\nclass Foo\n{\n    int x = 1;\n}\n";
    let diff = unified_diff("src/Program.cs", orig, fmt);

    assert!(diff.starts_with("--- a/src/Program.cs\n+++ b/src/Program.cs\n"));
    assert!(diff.contains("@@ "));
    assert!(diff.contains("-class Foo {\n"));
    assert!(diff.contains("-    int x=1;\n"));
    assert!(diff.contains("+class Foo\n+{\n+    int x = 1;\n"));

    // No-trailing-newline marker
    let no_nl = unified_diff("Test.cs", "int x=1;", "int x = 1;");
    assert!(no_nl.contains("\\ No newline at end of file\n"));
}

// =============================================================================
// 8. Real-World Modern C# & Edge-Case Tests
// =============================================================================

#[test]
fn kr_style_preserves_newlines_after_line_comments_before_braces_and_else() {
    let input = r#"class C
{
    void M(bool x)
    {
        if (x) // check condition
        {
            DoWork();
        } // end if
        else
        {
            Other();
        }
    }
}
"#;
    let mut opts = test_options();
    opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    opts.new_line_before_else = false;

    let expected = r#"class C {
    void M(bool x) {
        if (x) // check condition
        {
            DoWork();
        } // end if
        else {
            Other();
        }
    }
}
"#;
    assert_ws(input, expected, &opts);
}

#[test]
fn modern_csharp_patterns_records_collections_raw_interpolated_and_null_ops() {
    let input = r#"using System;

namespace Modern.Demo;

public sealed record Person(string Name, int Age)
{
    public string Describe(object value, bool flag) => value switch
    {
        < 0 => "neg",
        0 => "zero",
        > 0 and < 10 => "small",
        [1, .. var rest] => $$"""
            raw {{rest.Length}}
            """,
        string { Length: > 0 } s when flag => s,
        _ => "other"
    };

    public async Task RunAsync(IAsyncEnumerable<int> stream)
    {
        int[] nums = [1, 2, 3];
        List<int> target = new();
        var copy = this with { Age = Age + 1 };
        int? maybe = nums?[0] ?? 0;
        maybe ??= 1;
        global::System.Console.WriteLine(maybe?.ToString());
        await using var res = Open();
        await foreach (var item in stream)
        {
            target.Add(item);
        }
    }
}
"#;
    assert_ws(input, input, &test_options());
}

#[test]
fn stacked_using_and_braceless_else_if_and_ctor_initializer() {
    let messy = r#"class Derived : Base
{
public Derived(int x)
: base(x)
{
using (var a = OpenA())
using (var b = OpenB())
{
if (x > 0)
Foo();
else if (x < 0)
Bar();
else
Baz();
}
}
}
"#;

    let expected = r#"class Derived : Base
{
    public Derived(int x)
    : base(x)
    {
        using (var a = OpenA())
        using (var b = OpenB())
        {
            if (x > 0)
                Foo();
            else if (x < 0)
                Bar();
            else
                Baz();
        }
    }
}
"#;
    assert_ws(messy, expected, &test_options());
}

#[test]
fn handles_empty_whitespace_only_and_comment_only_files() {
    let opts = test_options();

    let empty = format_str("", &opts);
    assert_eq!(empty.formatted, "");
    assert!(!empty.changed);
    assert!(empty.edits.is_empty());

    let ws_only = format_str("   \t  \n  \n", &opts);
    assert_eq!(ws_only.formatted, "\n\n");
    let ws_only_2 = format_str(&ws_only.formatted, &opts);
    assert!(!ws_only_2.changed);

    let comment_only = "// just a comment\n";
    assert_ws(comment_only, comment_only, &opts);
}

#[test]
fn multiline_comment_shifts_relative_indentation_when_reindented() {
    let input = "class C\n{\n    void M()\n    {\n/*\n * Line 1\n *   Line 2\n */\n        int x = 1;\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        /*\n         * Line 1\n         *   Line 2\n         */\n        int x = 1;\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn style_namespace_file_scoped_skips_multiple_or_nested_namespaces() {
    let multi = "namespace A\n{\n    class X\n    {\n    }\n}\n\nnamespace B\n{\n    class Y\n    {\n    }\n}\n";
    let mut opts = test_options();
    opts.namespace_declarations = NamespaceDeclarationPreference::FileScoped;
    assert_style(multi, multi, &opts);

    let nested = "namespace A\n{\n    namespace B\n    {\n        class X\n        {\n        }\n    }\n}\n";
    assert_style(nested, nested, &opts);
}

#[test]
fn style_accessibility_inserts_after_attributes_and_respects_custom_modifier_order() {
    let input = r#"[Serializable]
class Widget
{
    [Obsolete("old")]
    static readonly int _id = 1;
}
"#;
    let mut opts = test_options();
    opts.require_accessibility_modifiers = AccessibilityModifierPreference::ForNonInterfaceMembers;
    opts.preferred_modifier_order = vec![
        "readonly".to_string(),
        "static".to_string(),
        "private".to_string(),
        "internal".to_string(),
    ];

    let expected = r#"[Serializable]
internal class Widget
{
    [Obsolete("old")]
    readonly static private int _id = 1;
}
"#;
    assert_style(input, expected, &opts);
}

#[test]
fn style_prefer_braces_false_leaves_braceless_statements_alone() {
    let input = "class C\n{\n    void M(bool x)\n    {\n        if (x)\n            return;\n    }\n}\n";
    let mut opts = test_options();
    opts.prefer_braces = PreferBraces::False;
    assert_style(input, input, &opts);
}

#[test]
fn style_using_outside_merges_with_existing_top_level_usings_and_sorts() {
    let input = r#"using Zeta;

namespace Demo
{
    using System;
    using Alpha;

    public class C
    {
    }
}
"#;
    let mut opts = test_options();
    opts.using_directive_placement = UsingDirectivePlacement::OutsideNamespace;

    let expected = r#"using System;
using Alpha;
using Zeta;

namespace Demo
{
    public class C
    {
    }
}
"#;
    assert_style(input, expected, &opts);
}


// =============================================================================
// 9. Real-World Roslyn Parity Regressions (Dapper / Serilog / Newtonsoft.Json / Polly)
// =============================================================================

#[test]
fn preserves_single_line_try_catch_and_nested_initializers_idempotently() {
    let input = r#"class C
{
    void M(IDisposable d)
    {
        try { d.Dispose(); } catch { }
        if (d != null) { d.Dispose(); } else { }
        var rows = new[] { new { id = 1, foo = 2 }, new { id = 3, foo = 4 } };
        var dict = new Dictionary<string, object> {
            { "Level11", "Val1" },
            { "Level12", new Dictionary<string, object> {
                    { "Level21", new { X = 3, Y = "4" } }
                }
            }
        };
    }

    void Set(int i) { if (i >= 0) Foo(); else Bar(); }
}
"#;
    assert_ws(input, input, &test_options());
}

#[test]
fn whitespace_mode_never_reorders_usings() {
    let input = "using Zeta;\nusing System;\nusing Alpha;\n\nclass C\n{\n}\n";
    assert_ws(input, input, &test_options());
}

#[test]
fn preserve_eol_keeps_mixed_crlf_and_lf_and_comment_trailing_spaces() {
    let input = "class C\r\n{\r\n    // keep comment space   \r\n    int x = 1;\n    int y = 2;\r\n}\r\n";
    let mut opts = test_options();
    opts.end_of_line = EndOfLine::Preserve;
    opts.trim_trailing_whitespace = true;
    assert_ws(input, input, &opts);
}

#[test]
fn roslyn_spacing_regressions_nullable_arrays_numeric_dot_casts_attrs_and_empty_braces() {
    let input = r#"class C
{
    public void M([A][B] object?[] items, int[]? more)
    {
        var ok = 42.Equals(100.AsBoxedInt());
        var offset = (delay.TotalMilliseconds * JitterFactor) / 2;
        var empty = new int[] {};
        var elem = new Dictionary<string, int>
        {
            {"First", 1},
            { "Second", 2 },
        };
        var ro = ((IDictionary<string, object>)Wrapped).IsReadOnly;
    }
}
"#;
    let expected = r#"class C
{
    public void M([A][B] object?[] items, int[]? more)
    {
        var ok = 42.Equals(100.AsBoxedInt());
        var offset = (delay.TotalMilliseconds * JitterFactor) / 2;
        var empty = new int[] { };
        var elem = new Dictionary<string, int>
        {
            {"First", 1},
            { "Second", 2 },
        };
        var ro = ((IDictionary<string, object>)Wrapped).IsReadOnly;
    }
}
"#;
    assert_ws(input, expected, &test_options());
}

#[test]
fn roslyn_switch_expression_brace_newline_and_do_while_indentation() {
    let input = r#"class C
{
    int Classify(int x) => x switch {
        0 => 10,
        _ => 20
    };

    void Loop(bool a, bool b)
    {
        do
        {
            Work();
        } while (
            // keep going
            a
            && b);
    }
}
"#;
    let expected = r#"class C
{
    int Classify(int x) => x switch
    {
        0 => 10,
        _ => 20
    };

    void Loop(bool a, bool b)
    {
        do
        {
            Work();
        } while (
            // keep going
            a
            && b);
    }
}
"#;
    assert_ws(input, expected, &test_options());
}

#[test]
fn roslyn_anchor_indentation_for_polly_fluent_chains_cake_lambdas_and_collections() {
    let input = r#"public class CreationBenchmark
{
    public void Fallback_V7() =>
        Policy
            .HandleResult<string>(s => true)
            .FallbackAsync(_ => Task.FromResult("fallback"));

    public void CollectionsAndChains()
    {
        var breaker = Policy
                        .Handle<Exception>()
                        .Retry();
        var contexts =
        [
            "Serilog",
            "Polly",
        ];
        Task("Clean")
            .Does(() =>
        {
            Clean();
        });
        // comment before label
    DONE:
        return;
    }
}
"#;
    assert_ws(input, input, &test_options());
}

#[test]
fn roslyn_anchor_indentation_shifts_continuations_when_enclosing_block_moves() {
    let input = r#"class C
{
void M()
{
    var x = Policy
                .Handle()
                .Retry();
}
}
"#;
    let expected = r#"class C
{
    void M()
    {
        var x = Policy
                    .Handle()
                    .Retry();
    }
}
"#;
    assert_ws(input, expected, &test_options());
}

// =============================================================================
// 10. Extended Syntactic Style Rules (`FormatMode::Style`)
// =============================================================================

#[test]
fn style_expression_bodied_methods_true_single_line_and_false() {
    let block_src = r#"class C
{
    public int Add(int a, int b)
    {
        return a + b;
    }

    public void Log(string s)
    {
        Console.WriteLine(s);
    }

    public int MultiLine(int a, int b)
    {
        return a
            + b;
    }

    public int Fail()
    {
        throw new NotSupportedException();
    }

    public int WithComment()
    {
        // keep block
        return 1;
    }
}
"#;

    // 1. WhenOnSingleLine: converts single-line return/void/throw, keeps multiline & commented blocks.
    let mut opts_single = test_options();
    opts_single.expression_bodied_methods = ExpressionBodyPreference::WhenOnSingleLine;
    let expected_single = r#"class C
{
    public int Add(int a, int b) => a + b;

    public void Log(string s) => Console.WriteLine(s);

    public int MultiLine(int a, int b)
    {
        return a
            + b;
    }

    public int Fail() => throw new NotSupportedException();

    public int WithComment()
    {
        // keep block
        return 1;
    }
}
"#;
    assert_style(block_src, expected_single, &opts_single);

    // 2. True: also converts multiline single-return method.
    let mut opts_true = test_options();
    opts_true.expression_bodied_methods = ExpressionBodyPreference::True;
    let res_true = format_str_with_mode(block_src, &opts_true, FormatMode::Style);
    assert!(res_true.formatted.contains("public int MultiLine(int a, int b) => a\n"));
    assert!(res_true.formatted.contains("// keep block"));
    assert!(!format_str_with_mode(&res_true.formatted, &opts_true, FormatMode::Style).changed);

    // 3. False: converts arrow methods back into block bodies!
    let mut opts_false = test_options();
    opts_false.expression_bodied_methods = ExpressionBodyPreference::False;
    assert_style(expected_single, block_src, &opts_false);
}

#[test]
fn style_expression_bodied_properties_indexers_and_accessors() {
    let input = r#"class Box
{
    private int _x;
    private int[] _arr = new int[4];

    public int Value
    {
        get
        {
            return _x;
        }
    }

    public int Mutable
    {
        get
        {
            return _x;
        }
        set
        {
            _x = value;
        }
    }

    public int this[int i]
    {
        get
        {
            return _arr[i];
        }
    }
}
"#;

    let mut opts_arrow = test_options();
    opts_arrow.expression_bodied_properties = ExpressionBodyPreference::True;
    opts_arrow.expression_bodied_indexers = ExpressionBodyPreference::True;
    opts_arrow.expression_bodied_accessors = ExpressionBodyPreference::True;

    let expected_arrow = r#"class Box
{
    private int _x;
    private int[] _arr = new int[4];

    public int Value => _x;

    public int Mutable
    {
        get => _x;
        set => _x = value;
    }

    public int this[int i] => _arr[i];
}
"#;
    assert_style(input, expected_arrow, &opts_arrow);

    // Reverse: `False` converts everything back to block bodies!
    let mut opts_block = test_options();
    opts_block.expression_bodied_properties = ExpressionBodyPreference::False;
    opts_block.expression_bodied_indexers = ExpressionBodyPreference::False;
    opts_block.expression_bodied_accessors = ExpressionBodyPreference::False;
    assert_style(expected_arrow, input, &opts_block);

    // Composition: `properties = False` + `accessors = True` yields `{ get => _x; }`!
    let mut opts_mixed = test_options();
    opts_mixed.expression_bodied_properties = ExpressionBodyPreference::False;
    opts_mixed.expression_bodied_accessors = ExpressionBodyPreference::True;
    let mixed_in = "class C\n{\n    private int _x;\n    public int X => _x;\n}\n";
    let mixed_expected = "class C\n{\n    private int _x;\n    public int X\n    {\n        get => _x;\n    }\n}\n";
    assert_style(mixed_in, mixed_expected, &opts_mixed);
}

#[test]
fn style_expression_bodied_constructors_and_operators() {
    let block_src = r#"struct Vec2
{
    public int X;

    public Vec2(int x)
    {
        X = x;
    }

    public static Vec2 operator +(Vec2 a, Vec2 b)
    {
        return new Vec2(a.X + b.X);
    }
}
"#;
    let arrow_src = r#"struct Vec2
{
    public int X;

    public Vec2(int x) => X = x;

    public static Vec2 operator +(Vec2 a, Vec2 b) => new Vec2(a.X + b.X);
}
"#;

    let mut opts_true = test_options();
    opts_true.expression_bodied_constructors = ExpressionBodyPreference::True;
    opts_true.expression_bodied_operators = ExpressionBodyPreference::True;
    assert_style(block_src, arrow_src, &opts_true);

    let mut opts_false = test_options();
    opts_false.expression_bodied_constructors = ExpressionBodyPreference::False;
    opts_false.expression_bodied_operators = ExpressionBodyPreference::False;
    assert_style(arrow_src, block_src, &opts_false);
}

#[test]
fn style_var_when_type_is_apparent_true_and_false_with_safety_guards() {
    let explicit_src = r#"class C
{
    void M(object y)
    {
        Foo a = new Foo(1);
        Bar b = (Bar)y;
        Baz c = y as Baz;
        Foo? nullable = new Foo(2);
        IFoo iface = new Foo(3);
        Foo targetTyped = new(4);
        const int Limit = 10;
        int m = 1, n = 2;
    }
}
"#;
    let var_src = r#"class C
{
    void M(object y)
    {
        var a = new Foo(1);
        var b = (Bar)y;
        var c = y as Baz;
        Foo? nullable = new Foo(2);
        IFoo iface = new Foo(3);
        Foo targetTyped = new(4);
        const int Limit = 10;
        int m = 1, n = 2;
    }
}
"#;

    let mut opts_true = test_options();
    opts_true.var_when_type_is_apparent = Some(true);
    assert_style(explicit_src, var_src, &opts_true);

    let mut opts_false = test_options();
    opts_false.var_when_type_is_apparent = Some(false);
    assert_style(var_src, explicit_src, &opts_false);
}

#[test]
fn style_var_for_built_in_types_true_and_false() {
    let explicit_src = r#"class C
{
    void M()
    {
        int x = 42;
        int neg = -7;
        string s = "hi";
        bool b = true;
        double d = 3.14;
        decimal dec = 1.5m;
        float f = 2.0f;
        long l = 100L;
        char c = 'a';
        int? maybe = 1;
        const string Tag = "v1";
    }
}
"#;
    let var_src = r#"class C
{
    void M()
    {
        var x = 42;
        var neg = -7;
        var s = "hi";
        var b = true;
        var d = 3.14;
        var dec = 1.5m;
        var f = 2.0f;
        var l = 100L;
        var c = 'a';
        int? maybe = 1;
        const string Tag = "v1";
    }
}
"#;

    let mut opts_true = test_options();
    opts_true.var_for_built_in_types = Some(true);
    assert_style(explicit_src, var_src, &opts_true);

    let mut opts_false = test_options();
    opts_false.var_for_built_in_types = Some(false);
    assert_style(var_src, explicit_src, &opts_false);
}

#[test]
fn style_inlined_variable_declaration() {
    let input = r#"class C
{
    void M(string s, Dictionary<string, int> map)
    {
        int value;
        if (int.TryParse(s, out value))
        {
            Use(value);
        }

        int found;
        map.TryGetValue(s, out found);

        int usedBefore;
        Use(usedBefore, out usedBefore);
    }
}
"#;
    let expected = r#"class C
{
    void M(string s, Dictionary<string, int> map)
    {
        if (int.TryParse(s, out int value))
        {
            Use(value);
        }

        map.TryGetValue(s, out int found);

        int usedBefore;
        Use(usedBefore, out usedBefore);
    }
}
"#;
    let mut opts = test_options();
    opts.inlined_variable_declaration = Some(true);
    assert_style(input, expected, &opts);
}

#[test]
fn style_conditional_delegate_call() {
    let input = r#"class C
{
    void Notify(Action<int, string>? handler, Action? cb, Action? other)
    {
        if (handler != null)
        {
            handler(1, "ok");
        }

        if (null != cb)
            cb.Invoke();

        if (other != null)
        {
            handler(2, "diff");
        }
        else
        {
            Fallback();
        }
    }
}
"#;
    let expected = r#"class C
{
    void Notify(Action<int, string>? handler, Action? cb, Action? other)
    {
        handler?.Invoke(1, "ok");

        cb?.Invoke();

        if (other != null)
        {
            handler(2, "diff");
        }
        else
        {
            Fallback();
        }
    }
}
"#;
    let mut opts = test_options();
    opts.conditional_delegate_call = Some(true);
    assert_style(input, expected, &opts);
}

#[test]
fn style_throw_expression() {
    let input = r#"class Service
{
    private readonly string _name;
    private readonly object _dep;

    public Service(string name, object dep)
    {
        if (name == null)
        {
            throw new ArgumentNullException(nameof(name));
        }
        _name = name;

        if (dep is null)
            throw new ArgumentNullException(nameof(dep));
        _dep = dep;
    }

    public string Echo(string input)
    {
        if (null == input) throw new ArgumentNullException(nameof(input));
        return input;
    }
}
"#;
    let expected = r#"class Service
{
    private readonly string _name;
    private readonly object _dep;

    public Service(string name, object dep)
    {
        _name = name ?? throw new ArgumentNullException(nameof(name));

        _dep = dep ?? throw new ArgumentNullException(nameof(dep));
    }

    public string Echo(string input)
    {
        return input ?? throw new ArgumentNullException(nameof(input));
    }
}
"#;
    let mut opts = test_options();
    opts.throw_expression = Some(true);
    assert_style(input, expected, &opts);
}

#[test]
fn style_expression_bodied_property_collapses_arrow_get_accessor() {
    let input = r#"class C
{
    private int _v;
    public int V
    {
        get => _v;
    }
}
"#;
    let expected = r#"class C
{
    private int _v;
    public int V => _v;
}
"#;
    let mut opts = test_options();
    opts.expression_bodied_properties = ExpressionBodyPreference::True;
    assert_style(input, expected, &opts);
}

#[test]
fn style_inlined_var_skips_nested_lambda_and_preserves_named_out_arg() {
    let input = r#"class C
{
    void M(string s)
    {
        int x;
        Run(() => int.TryParse(s, out x));

        int y;
        TryRead(result: out y);
    }
}
"#;
    let expected = r#"class C
{
    void M(string s)
    {
        int x;
        Run(() => int.TryParse(s, out x));

        TryRead(result: out int y);
    }
}
"#;
    let mut opts = test_options();
    opts.inlined_variable_declaration = Some(true);
    assert_style(input, expected, &opts);
}

#[test]
fn style_all_modern_rules_combined_pipeline() {
    let input = r#"namespace Demo
{
    using System.Text;
    using System;

    class Runner
    {
        private readonly string _name;

        public Runner(string name)
        {
            if (name == null)
            {
                throw new ArgumentNullException(nameof(name));
            }
            _name = name;
        }

        public string Name
        {
            get
            {
                return _name;
            }
        }

        public void Dispatch(Action<string>? callback, string raw)
        {
            StringBuilder sb = new StringBuilder();
            int count = 1;
            int parsed;
            if (int.TryParse(raw, out parsed))
            {
                sb.Append(parsed + count);
            }
            if (callback != null)
            {
                callback(sb.ToString());
            }
        }
    }
}
"#;
    let mut opts = test_options();
    opts.namespace_declarations = NamespaceDeclarationPreference::FileScoped;
    opts.using_directive_placement = UsingDirectivePlacement::OutsideNamespace;
    opts.require_accessibility_modifiers = AccessibilityModifierPreference::ForNonInterfaceMembers;
    opts.throw_expression = Some(true);
    opts.expression_bodied_constructors = ExpressionBodyPreference::True;
    opts.expression_bodied_properties = ExpressionBodyPreference::True;
    opts.var_when_type_is_apparent = Some(true);
    opts.var_for_built_in_types = Some(true);
    opts.inlined_variable_declaration = Some(true);
    opts.conditional_delegate_call = Some(true);

    let expected = r#"using System;
using System.Text;

namespace Demo;

internal class Runner
{
    private readonly string _name;

    public Runner(string name) => _name = name ?? throw new ArgumentNullException(nameof(name));

    public string Name => _name;

    public void Dispatch(Action<string>? callback, string raw)
    {
        var sb = new StringBuilder();
        var count = 1;
        if (int.TryParse(raw, out int parsed))
        {
            sb.Append(parsed + count);
        }
        callback?.Invoke(sb.ToString());
    }
}
"#;
    assert_style(input, expected, &opts);
}

#[test]
fn perf_large_5000_line_file_is_linear_and_fast() {
    fn source(rows: usize) -> String {
        let mut src = String::with_capacity(256 * 1024);
        src.push_str("namespace Perf;\n\npublic static class HugeMatrixData\n{\n    public static readonly (string, int, string)[] Rows =\n    [\n");
        for i in 0..rows {
            src.push_str(&format!("        (\"locale-{i}\", {i}, \"ordinal-{i}\"),\n"));
        }
        src.push_str("    ];\n}\n");
        src
    }
    fn time(src: &str, opts: &FormatOptions) -> std::time::Duration {
        let start = std::time::Instant::now();
        let res = format_str(src, opts);
        let elapsed = start.elapsed();
        assert_eq!(res.formatted, src);
        assert!(!res.changed);
        elapsed
    }

    let opts = test_options();
    let (small, large) = (source(2600), source(5200));
    // Alternate the two sizes and keep the best run of each: a burst of load on the machine
    // then slows both, and the minimum is the run least disturbed by it.
    let (mut half, mut full) = (std::time::Duration::MAX, std::time::Duration::MAX);
    for _ in 0..7 {
        half = half.min(time(&small, &opts));
        full = full.min(time(&large, &opts));
    }
    // Doubling the input must roughly double the time: a quadratic pass gives a ratio near 4.
    // The ratio does not depend on how loaded the machine is, unlike a wall-clock limit.
    let ratio = full.as_secs_f64() / half.as_secs_f64().max(1e-6);
    assert!(
        ratio < 3.5,
        "formatting 5200 rows took {full:?}, 2600 rows {half:?} (ratio {ratio:.2}) — possible O(N^2) regression!"
    );
    // A catastrophic slowdown still fails, with a margin for unoptimized builds on a busy machine.
    let limit_ms = if cfg!(debug_assertions) { 20_000 } else { 2_000 };
    assert!(full.as_millis() < limit_ms, "formatting >5000 lines took {full:?} (limit {limit_ms}ms)");
}

#[test]
fn regression_polly_humanizer_newtonsoft_preprocessor_and_closing_paren() {
    // 1. Polly/Utilities/TimedLock.cs: #if / #else / #endif before `{`
    let timed_lock = r#"class TimedLock
{
    private static void Lock(object o, TimeSpan timeout)
    {
        var tl = new object();
#if NET10_0_OR_GREATER
        if (!o.TryEnter(timeout))
#else
        if (!Monitor.TryEnter(o, timeout))
#endif
        {
            GC.SuppressFinalize(tl);
            throw new Exception();
        }
    }
}
"#;
    assert_ws(timed_lock, timed_lock, &test_options());

    // 2. Polly/DelegatingComponent.cs + Newtonsoft.Json/AsyncUtils.cs: mid-construct #else
    let mid_else = r#"class C
{
    internal int Execute(int x) =>
#if NET
        x + 1;
#else
        x;
#endif

    public int Read(bool flag)
    {
        return flag ? 0 :
#if NET6_0_OR_GREATER
            1;
#else
            2;
#endif
    }
}
"#;
    assert_ws(mid_else, mid_else, &test_options());

    // 3. Humanizer/EngineContractCatalog.cs: closing `),` aligned relative to initializer
    let engine_catalog = r#"class Catalog
{
    static object Create() =>
        new Dictionary<string, object>()
        {
            ["scale"] = Schema("scale", null,
                Member("a",
                    Member("b")
                )
        ),
        };
}
"#;
    assert_ws(engine_catalog, engine_catalog, &test_options());
}

#[test]
fn regression_csharp14_extension_declaration_and_modern_spacing() {
    let input = r#"public static class Polyfills
{
    extension (ArgumentNullException) {
        public static void ThrowIfNull(object? value)
        {
            var arr = new(string Label, string Path)[]
            {
                ("a", "b"),
            };
            var x = arr?
                .ToString();
            var qry = from i in arr
                      group i by i into g
                      select g;
        }
    }
}
"#;
    let expected = r#"public static class Polyfills
{
    extension(ArgumentNullException)
    {
        public static void ThrowIfNull(object? value)
        {
            var arr = new (string Label, string Path)[]
            {
                ("a", "b"),
            };
            var x = arr?
                .ToString();
            var qry = from i in arr
                      group i by i into g
                      select g;
        }
    }
}
"#;
    assert_ws(input, expected, &test_options());

    // K&R brace placement also applies to `extension(...)` via `types` flag.
    let mut kr = test_options();
    kr.new_line_before_open_brace.types = false;
    let kr_input = "public static class C\n{\n    extension(string s)\n    {\n        public int Len => s.Length;\n    }\n}\n";
    let kr_expected = "public static class C {\n    extension(string s) {\n        public int Len => s.Length;\n    }\n}\n";
    assert_ws(kr_input, kr_expected, &kr);
}

#[test]
fn style_respects_is_rule_disabled_via_option_severity_and_diagnostic_id() {
    let input = r#"class C
{
    public int Foo()
    {
        return 42;
    }

    public int Bar(int? x)
    {
        return x != null ? x : 0;
    }
}
"#;
    // Disabled via `:none` suffix on option key
    let mut opts_none = test_options();
    opts_none.apply_property("csharp_style_expression_bodied_methods", "true:none");
    opts_none.apply_property("dotnet_style_coalesce_expression", "true:none");
    assert_style(input, input, &opts_none);

    // Disabled via `dotnet_diagnostic.<RULE>.severity = none`
    let mut opts_diag = test_options();
    opts_diag.apply_property("csharp_style_expression_bodied_methods", "true:suggestion");
    opts_diag.apply_property("dotnet_diagnostic.IDE0022.severity", "none");
    opts_diag.apply_property("dotnet_style_coalesce_expression", "true:suggestion");
    opts_diag.apply_property("dotnet_diagnostic.IDE0029.severity", "none");
    assert_style(input, input, &opts_diag);
}

#[test]
fn style_ide0049_predefined_types_and_guards() {
    let input = r#"using System;
using String = System.String;

namespace Demo.String
{
    enum Mode : Byte { A = 1 }

    class C
    {
        public String String { get; set; }
        private Int64 _count;

        public Int32 Compute(Boolean flag, Double d, Decimal m, Object o, Char c, Single f, Int16 s16, UInt16 u16, UInt32 u32, UInt64 u64, SByte sb)
        {
            System.Int32 local = Int32.Parse(String.Empty);
            var list = new List<String>();
            var t = typeof(Int32);
            var n = nameof(String);
            var n2 = nameof(Int32);
            var x = (Int32)o;
            return local + x + System.Int32.MaxValue;
        }
    }
}
"#;
    let expected = r#"using System;
using String = System.String;

namespace Demo.String
{
    enum Mode : byte { A = 1 }

    class C
    {
        public string String { get; set; }
        private long _count;

        public int Compute(bool flag, double d, decimal m, object o, char c, float f, short s16, ushort u16, uint u32, ulong u64, sbyte sb)
        {
            int local = int.Parse(string.Empty);
            var list = new List<string>();
            var t = typeof(int);
            var n = nameof(String);
            var n2 = nameof(Int32);
            var x = (int)o;
            return local + x + int.MaxValue;
        }
    }
}
"#;
    let mut opts = test_options();
    opts.predefined_type_for_locals_parameters_members = Some(true);
    opts.predefined_type_for_member_access = Some(true);
    assert_style(input, expected, &opts);

    // Disabled via IDE0049 = none leaves input untouched.
    let mut disabled = opts.clone();
    disabled.apply_property("dotnet_diagnostic.IDE0049.severity", "none");
    assert_style(input, input, &disabled);
}

#[test]
fn style_ide0029_ide0030_coalesce_expression_and_guards() {
    let input = r#"class C
{
    string M(string? x, string? y, Holder h)
    {
        var a = x != null ? x : y;
        var b = x == null ? y : x;
        var c = x is not null ? x : y;
        var d = x is null ? y : x;
        var e = h.Name != null ? h.Name : "default";
        var nested = x != null ? x : (y != null ? y : "z");
        // Guard: side-effecting call must NOT be rewritten
        var call = Get() != null ? Get() : y;
        return a + b + c + d + e + nested + call;
    }
}
"#;
    let expected = r#"class C
{
    string M(string? x, string? y, Holder h)
    {
        var a = x ?? y;
        var b = x ?? y;
        var c = x ?? y;
        var d = x ?? y;
        var e = h.Name ?? "default";
        var nested = x ?? (y ?? "z");
        // Guard: side-effecting call must NOT be rewritten
        var call = Get() != null ? Get() : y;
        return a + b + c + d + e + nested + call;
    }
}
"#;
    let mut opts = test_options();
    opts.coalesce_expression = Some(true);
    assert_style(input, expected, &opts);

    let mut disabled = opts.clone();
    disabled.apply_property("dotnet_style_coalesce_expression", "true:none");
    assert_style(input, input, &disabled);
}

#[test]
fn style_ide0031_null_propagation_and_guards() {
    let input = r#"class C
{
    object? M(Person? p, string[]? arr)
    {
        var a = p != null ? p.Name : null;
        var b = p == null ? null : p.GetTitle(1);
        var c = p is not null ? p.Address.City : null;
        var d = arr is null ? null : arr[0];
        // Guard: side-effecting receiver must NOT be rewritten
        var e = GetPerson() != null ? GetPerson().Name : null;
        return a ?? b ?? c ?? d ?? e;
    }
}
"#;
    let expected = r#"class C
{
    object? M(Person? p, string[]? arr)
    {
        var a = p?.Name;
        var b = p?.GetTitle(1);
        var c = p?.Address.City;
        var d = arr?[0];
        // Guard: side-effecting receiver must NOT be rewritten
        var e = GetPerson() != null ? GetPerson().Name : null;
        return a ?? b ?? c ?? d ?? e;
    }
}
"#;
    let mut opts = test_options();
    opts.null_propagation = Some(true);
    assert_style(input, expected, &opts);

    let mut disabled = opts.clone();
    disabled.apply_property("dotnet_diagnostic.IDE0031.severity", "none");
    assert_style(input, input, &disabled);
}

#[test]
fn style_ide0017_object_initializer_and_guards() {
    let input = r#"class C
{
    void M()
    {
        var x = new Foo();
        x.A = 1;
        x.B = 2;

        Foo y = new();
        y.A = 10;

        // Guard: self-referencing RHS must stop absorption
        var z = new Foo();
        z.A = 1;
        z.B = z.A + 1;

        // Guard: duplicate property must not produce duplicate initializer
        var d = new Foo();
        d.A = 1;
        d.A = 2;
    }
}
"#;
    let expected = r#"class C
{
    void M()
    {
        var x = new Foo { A = 1, B = 2 };

        Foo y = new() { A = 10 };

        // Guard: self-referencing RHS must stop absorption
        var z = new Foo { A = 1 };
        z.B = z.A + 1;

        // Guard: duplicate property must not produce duplicate initializer
        var d = new Foo { A = 1 };
        d.A = 2;
    }
}
"#;
    let mut opts = test_options();
    opts.object_initializer = Some(true);
    assert_style(input, expected, &opts);

    let mut disabled = opts.clone();
    disabled.apply_property("dotnet_diagnostic.IDE0017.severity", "none");
    assert_style(input, input, &disabled);
}

#[test]
fn style_ide0028_collection_initializer_and_guards() {
    let input = r#"class C
{
    void M()
    {
        var list = new List<int>();
        list.Add(1);
        list.Add(2);

        var dict = new Dictionary<string, int>(4);
        dict.Add("a", 1);
        dict.Add("b", 2);

        // Guard: self-reference in argument stops absorption
        var selfRef = new List<int>();
        selfRef.Add(1);
        selfRef.Add(selfRef.Count);
    }
}
"#;
    let expected = r#"class C
{
    void M()
    {
        var list = new List<int> { 1, 2 };

        var dict = new Dictionary<string, int>(4) { { "a", 1 }, { "b", 2 } };

        // Guard: self-reference in argument stops absorption
        var selfRef = new List<int> { 1 };
        selfRef.Add(selfRef.Count);
    }
}
"#;
    let mut opts = test_options();
    opts.collection_initializer = Some(true);
    assert_style(input, expected, &opts);

    let mut disabled = opts.clone();
    disabled.apply_property("dotnet_style_collection_initializer", "true:none");
    assert_style(input, input, &disabled);
}

#[test]
fn style_ide0020_ide0038_pattern_matching_is_with_cast_and_guards() {
    let input = r#"class C
{
    void M(object x, object y)
    {
        if (x is Foo)
        {
            var f = (Foo)x;
            Use(f);
        }

        // Guard: cast of different variable must NOT rewrite
        if (x is Foo)
        {
            var f = (Foo)y;
            Use(f);
        }

        // Guard: else branch referencing `f` must NOT rewrite
        if (x is Foo)
        {
            var f = (Foo)x;
            Use(f);
        }
        else
        {
            var f = 123;
            Use(f);
        }
    }
}
"#;
    let expected = r#"class C
{
    void M(object x, object y)
    {
        if (x is Foo f)
        {
            Use(f);
        }

        // Guard: cast of different variable must NOT rewrite
        if (x is Foo)
        {
            var f = (Foo)y;
            Use(f);
        }

        // Guard: else branch referencing `f` must NOT rewrite
        if (x is Foo)
        {
            var f = (Foo)x;
            Use(f);
        }
        else
        {
            var f = 123;
            Use(f);
        }
    }
}
"#;
    let mut opts = test_options();
    opts.pattern_matching_over_is_with_cast_check = Some(true);
    assert_style(input, expected, &opts);

    let mut disabled = opts.clone();
    disabled.apply_property("dotnet_diagnostic.IDE0020.severity", "none");
    assert_style(input, input, &disabled);
}

#[test]
fn style_ide0019_pattern_matching_as_with_null_check_and_guards() {
    let input = r#"class C
{
    void M(object x)
    {
        var f = x as Foo;
        if (f != null)
        {
            Use(f);
        }

        var g = x as Bar;
        if (g is not null)
        {
            Use(g);
        }

        // Guard: `h` used after the `if` must NOT be rewritten
        var h = x as Baz;
        if (h != null)
        {
            Use(h);
        }
        Log(h);
    }
}
"#;
    let expected = r#"class C
{
    void M(object x)
    {
        if (x is Foo f)
        {
            Use(f);
        }

        if (x is Bar g)
        {
            Use(g);
        }

        // Guard: `h` used after the `if` must NOT be rewritten
        var h = x as Baz;
        if (h != null)
        {
            Use(h);
        }
        Log(h);
    }
}
"#;
    let mut opts = test_options();
    opts.pattern_matching_over_as_with_null_check = Some(true);
    assert_style(input, expected, &opts);

    let mut disabled = opts.clone();
    disabled.apply_property("dotnet_diagnostic.IDE0019.severity", "none");
    assert_style(input, input, &disabled);
}

#[test]
fn style_ide0056_prefer_index_operator_and_guards() {
    let input = r#"class C
{
    int M(int[] arr, List<int> list, int[] other, int k)
    {
        var a = arr[arr.Length - 1];
        var b = list[list.Count - k];
        var c = arr[arr.Length - (k + 1)];
        // Guard: mismatched receiver must NOT rewrite
        var d = arr[other.Length - 1];
        // Guard: `- 0` must NOT rewrite
        var e = arr[arr.Length - 0];
        return a + b + c + d + e;
    }
}
"#;
    let expected = r#"class C
{
    int M(int[] arr, List<int> list, int[] other, int k)
    {
        var a = arr[^1];
        var b = list[^k];
        var c = arr[^(k + 1)];
        // Guard: mismatched receiver must NOT rewrite
        var d = arr[other.Length - 1];
        // Guard: `- 0` must NOT rewrite
        var e = arr[arr.Length - 0];
        return a + b + c + d + e;
    }
}
"#;
    let mut opts = test_options();
    opts.prefer_index_operator = Some(true);
    assert_style(input, expected, &opts);

    let mut disabled = opts.clone();
    disabled.apply_property("dotnet_diagnostic.IDE0056.severity", "none");
    assert_style(input, input, &disabled);
}

#[test]
fn style_ide0057_prefer_range_operator_and_guards() {
    let input = r#"class C
{
    void M(string s, int start, int len)
    {
        var a = s.Substring(start);
        var b = s.Substring(0, len);
        // Guard: non-zero 2-arg Substring(start, len) has length semantics, NOT end index!
        var c = s.Substring(start, len);
        // Guard: named argument skipped
        var d = s.Substring(startIndex: start);
    }
}
"#;
    let expected = r#"class C
{
    void M(string s, int start, int len)
    {
        var a = s[start..];
        var b = s[..len];
        // Guard: non-zero 2-arg Substring(start, len) has length semantics, NOT end index!
        var c = s.Substring(start, len);
        // Guard: named argument skipped
        var d = s.Substring(startIndex: start);
    }
}
"#;
    let mut opts = test_options();
    opts.prefer_range_operator = Some(true);
    assert_style(input, expected, &opts);

    let mut disabled = opts.clone();
    disabled.apply_property("dotnet_diagnostic.IDE0057.severity", "none");
    assert_style(input, input, &disabled);
}

#[test]
fn style_ide0083_prefer_not_pattern_and_guards() {
    let input = r#"class C
{
    bool M(object? x)
    {
        var a = !(x is Foo);
        var b = !(x is null);
        // Guard: pattern with variable declaration cannot use `is not`
        if (!(x is Foo f))
        {
            return false;
        }
        // Guard: already `is not` is untouched
        var c = !(x is not Bar);
        return a && b && c && f != null;
    }
}
"#;
    let expected = r#"class C
{
    bool M(object? x)
    {
        var a = x is not Foo;
        var b = x is not null;
        // Guard: pattern with variable declaration cannot use `is not`
        if (!(x is Foo f))
        {
            return false;
        }
        // Guard: already `is not` is untouched
        var c = !(x is not Bar);
        return a && b && c && f != null;
    }
}
"#;
    let mut opts = test_options();
    opts.prefer_not_pattern = Some(true);
    assert_style(input, expected, &opts);

    let mut disabled = opts.clone();
    disabled.apply_property("dotnet_diagnostic.IDE0083.severity", "none");
    assert_style(input, input, &disabled);
}

#[test]
fn style_ide0003_remove_redundant_this_qualification_and_shadowing_guards() {
    let input = r#"class C
{
    private int _count;
    private string name;
    public string Name { get; set; }
    public event Action? Changed;

    public C(string name)
    {
        // Shadowed by parameter `name`: MUST keep `this.name`!
        this.name = name;
        this._count = 0;
        this.Name = name;
        this.Run();
        this.Changed += () => { };
    }

    public void Run()
    {
        int _count = 5;
        // Shadowed by local `_count`: MUST keep `this._count`!
        this._count = _count;
        var s = this.Name;
    }
}
"#;
    let expected = r#"class C
{
    private int _count;
    private string name;
    public string Name { get; set; }
    public event Action? Changed;

    public C(string name)
    {
        // Shadowed by parameter `name`: MUST keep `this.name`!
        this.name = name;
        _count = 0;
        Name = name;
        Run();
        Changed += () => { };
    }

    public void Run()
    {
        int _count = 5;
        // Shadowed by local `_count`: MUST keep `this._count`!
        this._count = _count;
        var s = Name;
    }
}
"#;
    let mut opts = test_options();
    opts.qualification_for_field = Some(false);
    opts.qualification_for_property = Some(false);
    opts.qualification_for_method = Some(false);
    opts.qualification_for_event = Some(false);
    assert_style(input, expected, &opts);

    let mut disabled = opts.clone();
    disabled.apply_property("dotnet_diagnostic.IDE0003.severity", "none");
    assert_style(input, input, &disabled);
}


fn assert_razor(input: &str, expected: &str, options: &FormatOptions, mode: FormatMode) {
    let first = format_razor_str(input, options, mode);
    assert_eq!(first.formatted, expected, "razor formatted output mismatch");
    assert_eq!(first.changed, input != expected);
    assert_eq!(
        apply_edits(input, first.edits.clone()),
        first.formatted,
        "razor edits do not reconstruct formatted output"
    );

    let second = format_razor_str(&first.formatted, options, mode);
    assert!(
        !second.changed,
        "razor formatter is not idempotent!\nFIRST:\n{}\nSECOND:\n{}",
        first.formatted, second.formatted
    );
    assert_eq!(second.formatted, first.formatted);
    assert!(second.edits.is_empty());
}

#[test]
fn razor_formats_code_and_functions_preserving_html_comments_and_escapes() {
    let input = concat!(
        "@page \"/counter\"   \n",
        "<h1   class=\"title\">Counter: @currentCount</h1>\n",
        "@* @code { private int ignored=1; } *@\n",
        "<p>Escaped: @@code { int untouched=0; } and @@functions { void Nope(){} }</p>\n",
        "<p>Email: user@code { int notDirective=1; }</p>\n",
        "\n",
        "@code {\n",
        "private int currentCount=0;\n",
        "private void IncrementCount()\n",
        "{\n",
        "currentCount++;\n",
        "}\n",
        "}\n",
        "\n",
        "@functions\n",
        "{\n",
        "    string FormatLabel(int n){return $\"Count: {n}\";}\n",
        "}\n",
    );
    let expected = concat!(
        "@page \"/counter\"   \n",
        "<h1   class=\"title\">Counter: @currentCount</h1>\n",
        "@* @code { private int ignored=1; } *@\n",
        "<p>Escaped: @@code { int untouched=0; } and @@functions { void Nope(){} }</p>\n",
        "<p>Email: user@code { int notDirective=1; }</p>\n",
        "\n",
        "@code {\n",
        "    private int currentCount = 0;\n",
        "    private void IncrementCount()\n",
        "    {\n",
        "        currentCount++;\n",
        "    }\n",
        "}\n",
        "\n",
        "@functions\n",
        "{\n",
        "    string FormatLabel(int n) { return $\"Count: {n}\"; }\n",
        "}\n",
    );

    let opts = test_options();
    assert_razor(input, expected, &opts, FormatMode::Whitespace);
}

#[test]
fn razor_balances_braces_across_strings_chars_comments_and_raw_strings() {
    let input = concat!(
        "<div>\n",
        "    @code {\n",
        "    string a=\"}\";\n",
        "    string b=\"\\\"}\";\n",
        "    string c=@\"}\"\"}\";\n",
        "    string d=\"\"\" } \"\"\";\n",
        "    string e=$\"val: {a} }} {{\";\n",
        "    string f=$@\"{\"}\"} \"\" }}\";\n",
        "    string g=$$\"\"\"{{a}} }\"\"\";\n",
        "    char h='}';\n",
        "    // }\n",
        "    /* } */\n",
        "    string multi=@\"line1\n",
        "line2}\";\n",
        "    }\n",
        "</div>\n",
    );
    let opts = test_options();
    let res = format_razor_str(input, &opts, FormatMode::Whitespace);
    // Verify the closing `</div>` was never swallowed, all lines indented to base+1,
    // multiline verbatim continuation untouched, and idempotency holds strictly.
    assert!(
        res.formatted.ends_with("    }\n</div>\n"),
        "unexpected output:\n{}",
        res.formatted
    );
    assert!(res.formatted.contains("        string a = \"}\";\n"));
    assert!(res.formatted.contains("        string b = \"\\\"}\";\n"));
    assert!(res.formatted.contains("        string c = @\"}\"\"}\";\n"));
    assert!(res.formatted.contains("        string d = \"\"\" } \"\"\";\n"));
    assert!(res.formatted.contains("        string e = $\"val: {a} }} {{\";\n"));
    assert!(res.formatted.contains("        char h = '}';\n"));
    assert!(res.formatted.contains("        // }\n"));
    assert!(res.formatted.contains("        /* } */\n"));
    assert!(res.formatted.contains("        string multi = @\"line1\nline2}\";\n"));
    let second = format_razor_str(&res.formatted, &opts, FormatMode::Whitespace);
    assert!(!second.changed);
    assert_eq!(second.formatted, res.formatted);
    assert_eq!(apply_edits(input, res.edits), res.formatted);
}

#[test]
fn razor_style_mode_and_crlf_and_empty_blocks() {
    let input = "<p>@Name</p>\r\n@code { }\r\n@code {\r\n    private int _count=0;\r\n    void Add(int n){_count=_count+n;}\r\n}\r\n";
    let expected = "<p>@Name</p>\r\n@code { }\r\n@code {\r\n    private int _count = 0;\r\n    private void Add(int n) => _count += n;\r\n}\r\n";

    let mut opts = test_options();
    opts.require_accessibility_modifiers = AccessibilityModifierPreference::Always;
    opts.prefer_compound_assignment = Some(true);
    opts.expression_bodied_methods = ExpressionBodyPreference::True;
    // Component wrapper is `partial`, so `readonly_field` must NOT falsely mark `_count` readonly.
    opts.readonly_field = Some(true);
    assert_razor(input, expected, &opts, FormatMode::Style);
}

#[test]
fn style_ide0054_ide0074_prefer_compound_assignment_and_guards() {
    // Checked with dotnet format style: `x = x + 1` / `obj.Value = obj.Value + 1` become
    // `x++` / `obj.Value++`; the guards stay (dotnet also writes `x++` for
    // `x = /* keep */ x + 1`, dropping the comment: csfmt keeps that statement).
    let input = r#"class C
{
    private int _field;
    private string? _text;

    void M(int x, int a, int b, int[] arr, int i, Foo obj)
    {
        x = x + 1;
        x = x - 2;
        x = x * 3;
        x = x / 4;
        x = x % 5;
        x = x & 6;
        x = x | 7;
        x = x ^ 8;
        x = x << 1;
        x = x >> 1;
        x = x + a * b;
        this._field = this._field + a;
        obj.Value = obj.Value + 1;
        _text = _text ?? "default";
        _text = _text ?? obj.Name ?? "fallback";

        // Guards against false positives (precedence, side effects, initializers, comments):
        x = x * a + b;
        x = x + a + b;
        x = (x + 1) * 2;
        arr[i] = arr[i] + 1;
        arr[i++] = arr[i++] + 1;
        GetObj().Value = GetObj().Value + 1;
        var f = new Foo { Value = Value + 1 };
        x = /* keep */ x + 1;
    }
}
"#;
    let expected = r#"class C
{
    private int _field;
    private string? _text;

    void M(int x, int a, int b, int[] arr, int i, Foo obj)
    {
        x++;
        x -= 2;
        x *= 3;
        x /= 4;
        x %= 5;
        x &= 6;
        x |= 7;
        x ^= 8;
        x <<= 1;
        x >>= 1;
        x += a * b;
        this._field += a;
        obj.Value++;
        _text ??= "default";
        _text ??= obj.Name ?? "fallback";

        // Guards against false positives (precedence, side effects, initializers, comments):
        x = x * a + b;
        x = x + a + b;
        x = (x + 1) * 2;
        arr[i] = arr[i] + 1;
        arr[i++] = arr[i++] + 1;
        GetObj().Value = GetObj().Value + 1;
        var f = new Foo { Value = Value + 1 };
        x = /* keep */ x + 1;
    }
}
"#;
    let mut opts = test_options();
    opts.prefer_compound_assignment = Some(true);
    assert_style(input, expected, &opts);

    // `x = x ?? y` is IDE0054 like `x = x + y` (checked with dotnet format style: with
    // `dotnet_diagnostic.IDE0074.severity = none`, `s = s ?? "a"` still becomes `s ??= "a"`).
    let src = "class C\n{\n    void M(int x, string? s)\n    {\n        x = x + 2;\n        s = s ?? \"a\";\n    }\n}\n";
    let mut no_ide0054 = opts.clone();
    no_ide0054.apply_property("dotnet_diagnostic.IDE0054.severity", "none");
    let res = format_str_with_mode(src, &no_ide0054, FormatMode::Style);
    assert!(res.formatted.contains("x = x + 2;"));
    assert!(res.formatted.contains("s = s ?? \"a\";"));

    let mut no_ide0074 = opts.clone();
    no_ide0074.apply_property("dotnet_diagnostic.IDE0074.severity", "none");
    let res2 = format_str_with_mode(src, &no_ide0074, FormatMode::Style);
    assert!(res2.formatted.contains("x += 2;"));
    assert!(res2.formatted.contains("s ??= \"a\";"));

    // `??=` needs C# 8.
    let mut csharp73 = opts.clone();
    csharp73.language_version = Some(73);
    let res3 = format_str_with_mode(src, &csharp73, FormatMode::Style);
    assert!(res3.formatted.contains("x += 2;"));
    assert!(res3.formatted.contains("s = s ?? \"a\";"));

    // Option `:none` disables both.
    let mut disabled = test_options();
    disabled.apply_property("dotnet_style_prefer_compound_assignment", "true:none");
    assert_style(input, input, &disabled);
}

#[test]
fn style_ide0066_prefer_switch_expression_and_guards() {
    let input = r#"class C
{
    string Describe(int x)
    {
        switch (x)
        {
            case 0:
                return "zero";
            case 1:
            case 2:
                return "small";
            case int n when n > 10:
                return "big";
            default:
                throw new ArgumentOutOfRangeException(nameof(x));
        }
    }

    string SumSwitch(int a, int b)
    {
        switch (a + b)
        {
            default:
                return "other";
            case 1:
                return "one";
        }
    }

    // Guards: must NOT convert when sections have break, multiple stmts, empty return, comments, or all throws.
    int MultiStmt(int x)
    {
        switch (x)
        {
            case 1:
                int y = 2;
                return y;
            default:
                return 0;
        }
    }

    void VoidReturn(int x)
    {
        switch (x)
        {
            case 1:
                return;
            default:
                break;
        }
    }

    int AllThrow(int x)
    {
        switch (x)
        {
            case 1:
                throw new InvalidOperationException();
            default:
                throw new ArgumentException();
        }
    }

    int WithComment(int x)
    {
        switch (x)
        {
            // important note
            case 1:
                return 1;
            default:
                return 2;
        }
    }
}
"#;
    let expected = r#"class C
{
    string Describe(int x)
    {
        return x switch
        {
            0 => "zero",
            1 or 2 => "small",
            int n when n > 10 => "big",
            _ => throw new ArgumentOutOfRangeException(nameof(x)),
        };
    }

    string SumSwitch(int a, int b)
    {
        return (a + b) switch
        {
            1 => "one",
            _ => "other",
        };
    }

    // Guards: must NOT convert when sections have break, multiple stmts, empty return, comments, or all throws.
    int MultiStmt(int x)
    {
        switch (x)
        {
            case 1:
                int y = 2;
                return y;
            default:
                return 0;
        }
    }

    void VoidReturn(int x)
    {
        switch (x)
        {
            case 1:
                return;
            default:
                break;
        }
    }

    int AllThrow(int x)
    {
        switch (x)
        {
            case 1:
                throw new InvalidOperationException();
            default:
                throw new ArgumentException();
        }
    }

    int WithComment(int x)
    {
        switch (x)
        {
            // important note
            case 1:
                return 1;
            default:
                return 2;
        }
    }
}
"#;
    let mut opts = test_options();
    opts.prefer_switch_expression = Some(true);
    assert_style(input, expected, &opts);

    let mut disabled = opts.clone();
    disabled.apply_property("dotnet_diagnostic.IDE0066.severity", "none");
    assert_style(input, input, &disabled);
}

#[test]
fn style_ide0044_readonly_field_and_guards() {
    let input = r#"class Service
{
    private int _ctorOnly;
    int _implicitPrivate = 10;
    private int _mutated;
    private int _incremented;
    private int _passedRef;
    private int _passedIn;
    private int _capturedInLambda;
    private int _capturedInLocalFunc;
    private int _otherInstance;
    private int _multiOk1, _multiOk2;
    private int _multiOneBad1, _multiOneBad2;
    private static int _staticField = 1;
    private volatile int _volatileField;
    private const int ConstField = 5;
    private readonly int _alreadyReadonly = 2;
    public int PublicField;
    protected int ProtectedField;
    private protected int PrivateProtectedField;
    private unsafe int* _ptr;

    public Service(int a, Service? other)
    {
        _ctorOnly = a;
        this._implicitPrivate = a;
        _multiOk1 = 1;
        _multiOk2 = 2;
        _passedIn = 3;
        if (other != null)
        {
            other._otherInstance = 9;
        }
        Action f = () => _capturedInLambda = 4;
        void Local()
        {
            _capturedInLocalFunc = 5;
        }
        f();
        Local();
    }

    public void Mutate()
    {
        _mutated = 1;
        _incremented++;
        TakeRef(ref _passedRef);
        TakeIn(in _passedIn);
        _multiOneBad2 = 42;
        var other = new OtherType { _ctorOnly = 99 };
    }
}

partial class PartialService
{
    private int _notReadonlyBecausePartial = 1;
}

struct MutableStruct
{
    private int _x;

    public void Reset()
    {
        this = default;
    }
}
"#;
    let expected = r#"class Service
{
    private readonly int _ctorOnly;
    readonly int _implicitPrivate = 10;
    private int _mutated;
    private int _incremented;
    private int _passedRef;
    private readonly int _passedIn;
    private int _capturedInLambda;
    private int _capturedInLocalFunc;
    private int _otherInstance;
    private readonly int _multiOk1, _multiOk2;
    private int _multiOneBad1, _multiOneBad2;
    private static int _staticField = 1;
    private volatile int _volatileField;
    private const int ConstField = 5;
    private readonly int _alreadyReadonly = 2;
    public int PublicField;
    protected int ProtectedField;
    private protected int PrivateProtectedField;
    private readonly unsafe int* _ptr;

    public Service(int a, Service? other)
    {
        _ctorOnly = a;
        this._implicitPrivate = a;
        _multiOk1 = 1;
        _multiOk2 = 2;
        _passedIn = 3;
        if (other != null)
        {
            other._otherInstance = 9;
        }
        Action f = () => _capturedInLambda = 4;
        void Local()
        {
            _capturedInLocalFunc = 5;
        }
        f();
        Local();
    }

    public void Mutate()
    {
        _mutated = 1;
        _incremented++;
        TakeRef(ref _passedRef);
        TakeIn(in _passedIn);
        _multiOneBad2 = 42;
        var other = new OtherType { _ctorOnly = 99 };
    }
}

partial class PartialService
{
    private int _notReadonlyBecausePartial = 1;
}

struct MutableStruct
{
    private int _x;

    public void Reset()
    {
        this = default;
    }
}
"#;
    let mut opts = test_options();
    opts.readonly_field = Some(true);
    assert_style(input, expected, &opts);

    let mut disabled = opts.clone();
    disabled.apply_property("dotnet_diagnostic.IDE0044.severity", "none");
    assert_style(input, input, &disabled);

    let mut disabled_opt = test_options();
    disabled_opt.apply_property("dotnet_style_readonly_field", "true:none");
    assert_style(input, input, &disabled_opt);
}

#[test]
fn style_ide0033_explicit_tuple_names_and_shadowing_guards() {
    let input = r#"class C
{
    public string Format((int X, int Y) point, (int, string Label) partial)
    {
        (int Count, string Name) pair = (1, "alpha");
        var sum = point.Item1 + point.Item2 + pair.Item1;
        var name = pair.Item2 + partial.Item1 + partial.Item2;
        var kept = nameof(pair.Item1);

        // Shadowed inside lambda and local function: MUST NOT rewrite!
        Func<Tuple<int>, int> f = pair => pair.Item1;
        int Local(Tuple<int> point)
        {
            return point.Item1;
        }

        // Shadowed inside inner block:
        {
            var pair = Tuple.Create(99);
            var shadowed = pair.Item1;
        }

        // Foreach explicit tuple type:
        foreach ((int Id, string Title) row in GetRows())
        {
            var s = row.Item1 + row.Item2;
        }

        // Guard: outer `pair` still works after inner block ends, `var` tuple untouched.
        var implicitTuple = (A: 1, B: 2);
        return sum + name + kept + pair.Item2 + implicitTuple.Item1 + other.pair.Item1;
    }
}
"#;
    let expected = r#"class C
{
    public string Format((int X, int Y) point, (int, string Label) partial)
    {
        (int Count, string Name) pair = (1, "alpha");
        var sum = point.X + point.Y + pair.Count;
        var name = pair.Name + partial.Item1 + partial.Label;
        var kept = nameof(pair.Item1);

        // Shadowed inside lambda and local function: MUST NOT rewrite!
        Func<Tuple<int>, int> f = pair => pair.Item1;
        int Local(Tuple<int> point)
        {
            return point.Item1;
        }

        // Shadowed inside inner block:
        {
            var pair = Tuple.Create(99);
            var shadowed = pair.Item1;
        }

        // Foreach explicit tuple type:
        foreach ((int Id, string Title) row in GetRows())
        {
            var s = row.Id + row.Title;
        }

        // Guard: outer `pair` still works after inner block ends, `var` tuple untouched.
        var implicitTuple = (A: 1, B: 2);
        return sum + name + kept + pair.Name + implicitTuple.Item1 + other.pair.Item1;
    }
}
"#;
    let mut opts = test_options();
    opts.explicit_tuple_names = Some(true);
    assert_style(input, expected, &opts);

    let mut disabled = opts.clone();
    disabled.apply_property("dotnet_diagnostic.IDE0033.severity", "none");
    assert_style(input, input, &disabled);

    let mut disabled_opt = test_options();
    disabled_opt.apply_property("dotnet_style_explicit_tuple_names", "true:none");
    assert_style(input, input, &disabled_opt);
}


#[test]
fn style_new_rules_combined_pipeline_interactions() {
    let input = r#"class Pipeline
{
    int _seed;
    string? _label;

    public Pipeline(int seed)
    {
        _seed = seed;
    }

    public string Classify((int Score, string Tag) item)
    {
        _label = _label != null ? _label : item.Item2;
        switch (item.Item1 + _seed)
        {
            case 0:
                return _label;
            default:
                return item.Item2;
        }
    }
}
"#;
    let expected = r#"internal class Pipeline
{
    private readonly int _seed;
    private string? _label;

    public Pipeline(int seed)
    {
        _seed = seed;
    }

    public string Classify((int Score, string Tag) item)
    {
        _label ??= item.Tag;
        return (item.Score + _seed) switch
        {
            0 => _label,
            _ => item.Tag,
        };
    }
}
"#;
    let mut opts = test_options();
    opts.require_accessibility_modifiers = AccessibilityModifierPreference::Always;
    opts.readonly_field = Some(true);
    opts.coalesce_expression = Some(true);
    opts.prefer_compound_assignment = Some(true);
    opts.prefer_switch_expression = Some(true);
    opts.explicit_tuple_names = Some(true);
    assert_style(input, expected, &opts);
}

#[test]
fn switch_expression_brace_follows_object_collection_array_initializers() {
    // Verified against `dotnet format whitespace` with each brace flag on its own.
    let input = "class C\n{\n    int Q(int k) => k switch {\n        1 => 2,\n        _ => 3\n    };\n}\n";
    let allman = "class C\n{\n    int Q(int k) => k switch\n    {\n        1 => 2,\n        _ => 3\n    };\n}\n";
    let mut opts = test_options();
    opts.new_line_before_open_brace = csfmt_config::NewLineBeforeOpenBrace::parse(
        "methods, types, control_blocks, local_functions",
    );
    assert_ws(input, input, &opts);
    opts.new_line_before_open_brace =
        csfmt_config::NewLineBeforeOpenBrace::parse("object_collection_array_initializers");
    let res = format_str(input, &opts);
    assert!(res.formatted.contains("k switch\n    {"), "got:\n{}", res.formatted);
    assert_ws(input, allman, &test_options());
}

#[test]
fn case_label_patterns_and_switch_expression_indentation_match_roslyn() {
    // Inputs and expected outputs captured from `dotnet format whitespace` (SDK 10.0.401).
    let opts = test_options();
    for (input, expected) in [
        (r#"class C
{
    int M(object o, int k)
    {
        switch (o)
        {
            case int x
                when x > 0:
                return 1;
            case long y
      when y > 0:
                return 2;
            case string s
                                when s.Length > 0
                                    && s != "":
                return 3;
              case char c when c > 'a'
                  || c < 'z':
                return 4;
        }
        if (o is string
            {
                Length: 3
            })
            return 5;
        if (o is string
      {
              Length: 4
      })
            return 6;
        if (o is string { Length: 5 } s2
            && s2 != null)
            return 7;
        var r = o switch
        {
            string
                {
                    Length: 1
                } => 1,
            _ => 0
        };
        return k switch
            {
                1 => 2,
                _ => 3
            };
    }
    int N(int k) => k switch
        {
            1 => 2,
            _ => 3
        };
    int P(int k)
        => k switch
            {
                1 => 2,
                _ => 3
            };
}
"#, r#"class C
{
    int M(object o, int k)
    {
        switch (o)
        {
            case int x
                when x > 0:
                return 1;
            case long y
      when y > 0:
                return 2;
            case string s
                                when s.Length > 0
                                    && s != "":
                return 3;
            case char c when c > 'a'
                  || c < 'z':
                return 4;
        }
        if (o is string
            {
                Length: 3
            })
            return 5;
        if (o is string
            {
                Length: 4
            })
            return 6;
        if (o is string { Length: 5 } s2
            && s2 != null)
            return 7;
        var r = o switch
        {
            string
            {
                Length: 1
            } => 1,
            _ => 0
        };
        return k switch
        {
            1 => 2,
            _ => 3
        };
    }
    int N(int k) => k switch
    {
        1 => 2,
        _ => 3
    };
    int P(int k)
        => k switch
        {
            1 => 2,
            _ => 3
        };
}
"#),
        (r#"class C
{
    object M(object o, int k)
    {
        var b = o is string
                      {
         Length: 1
                      };
        return o is string
  {
      Length: 2
  };
    }
    void N(object o, bool x)
    {
        if (o is string {
                Length: 3
         })
            return;
        if (x &&
            o is string
                    {
                        Length: 4
                    })
            return;
        while (o is string
{
Length: 5
})
            break;
        var r = Call(o,
                    k) switch
        {
            1 => 2,
            _ => 3
        };
        var q =
            k switch
        {
            1 => 2,
            _ => 3
        };
    }
    object Call(object a, int b) => a;
}
"#, r#"class C
{
    object M(object o, int k)
    {
        var b = o is string
        {
            Length: 1
        };
        return o is string
        {
            Length: 2
        };
    }
    void N(object o, bool x)
    {
        if (o is string
            {
                Length: 3
            })
            return;
        if (x &&
            o is string
            {
                Length: 4
            })
            return;
        while (o is string
            {
                Length: 5
            })
            break;
        var r = Call(o,
                    k) switch
        {
            1 => 2,
            _ => 3
        };
        var q =
            k switch
            {
                1 => 2,
                _ => 3
            };
    }
    object Call(object a, int b) => a;
}
"#),
    ] {
        let res = format_str(input, &opts);
        assert_eq!(res.formatted, expected);
        assert_eq!(format_str(&res.formatted, &opts).formatted, expected);
    }
}

#[test]
fn multiline_property_pattern_brace_follows_initializer_flag() {
    let input = "class C\n{\n    void N(object o)\n    {\n        var b = o is string\n        {\n            Length: 1\n        };\n    }\n}\n";
    let mut opts = test_options();
    assert_ws(input, input, &opts);
    opts.new_line_before_open_brace =
        csfmt_config::NewLineBeforeOpenBrace::parse("methods, types, control_blocks");
    let res = format_str(input, &opts);
    assert!(res.formatted.contains("o is string {\n            Length: 1\n        };"), "{}", res.formatted);
}

#[test]
fn multiline_collection_initializers_and_expressions_are_left_untouched() {
    // Expected outputs captured from `dotnet format whitespace` (SDK 10.0.401): Roslyn does
    // not touch indentation, spacing or line breaks inside multi-line collection/array
    // initializers and collection expressions, but normalizes object initializers and
    // anonymous types.
    let opts = test_options();
    for (input, expected) in [
        (r#"using System;
using System.Collections.Generic;
class P { public int A; public List<int> L; public P Inner; }
class C
{
  void M()
  {
    var a = new List<int> {
1,
          2
  };
    var b = new P {
  A = 1,
            L = new List<int> {
      3
            }
    };
    var c = new List<int>
  {
1,
          2
      };
    var d = new P
    {
  A = 1,
            Inner = new P
                {
      A = 2
            }
    };
    int[] e = {
 1,
     2 };
    var f = new[] {
 1,
     2 };
    var g = new { 
  A = 1,
      B = 2
      };
    Action h = () => {
  Console.WriteLine();
    };
  }
  void Foo(Action<int> a, Action<int> b) { }
}
"#, r#"using System;
using System.Collections.Generic;
class P { public int A; public List<int> L; public P Inner; }
class C
{
    void M()
    {
        var a = new List<int> {
1,
          2
  };
        var b = new P
        {
            A = 1,
            L = new List<int> {
      3
            }
        };
        var c = new List<int>
  {
1,
          2
      };
        var d = new P
        {
            A = 1,
            Inner = new P
            {
                A = 2
            }
        };
        int[] e = {
 1,
     2 };
        var f = new[] {
 1,
     2 };
        var g = new
        {
            A = 1,
            B = 2
        };
        Action h = () =>
        {
            Console.WriteLine();
        };
    }
    void Foo(Action<int> a, Action<int> b) { }
}
"#),
        (r#"using System.Collections.Generic;
class C
{
    void M(int a, int b)
    {
        List<int> x = [
     a,   b,
                 a ,b
  ];
        List<int> y =
      [
  a,b
         ];
        List<int> z = [a,   b];
        List<int> w = [ ..x,  ..y ];
        Foo(
        [
            a,  b
        ]);
        int[][] q = [
            [a,  b],
              [b]
        ];
    }
    void Foo(List<int> l) { }
}
"#, r#"using System.Collections.Generic;
class C
{
    void M(int a, int b)
    {
        List<int> x = [
     a,   b,
                 a ,b
  ];
        List<int> y =
      [
  a,b
         ];
        List<int> z = [a, b];
        List<int> w = [.. x, .. y];
        Foo(
        [
            a,  b
        ]);
        int[][] q = [
            [a,  b],
              [b]
        ];
    }
    void Foo(List<int> l) { }
}
"#),
    ] {
        let res = format_str(input, &opts);
        assert_eq!(res.formatted, expected);
        assert_eq!(format_str(&res.formatted, &opts).formatted, expected);
    }
}

#[test]
fn single_line_blocks_keep_embedded_statements_when_statements_are_not_preserved() {
    // Expected output captured from `dotnet format whitespace` with
    // `csharp_preserve_single_line_statements = false`; formatting must be idempotent.
    let input = r#"using System;
class C
{
    event EventHandler E { add { if (value is not null) Console.WriteLine(); } remove { } }
    bool P { set { if (value) Console.WriteLine(); } }
    void M(bool x) { if (x) return; }
    void N(bool x)
    {
        Action a = () => { if (x) Console.WriteLine(); };
        if (x) { while (x) x = false; }
        foreach (var c in "ab") Console.WriteLine(c);
    }
}
"#;
    let expected = r#"using System;
class C
{
    event EventHandler E { add { if (value is not null) Console.WriteLine(); } remove { } }
    bool P { set { if (value) Console.WriteLine(); } }
    void M(bool x) { if (x) return; }
    void N(bool x)
    {
        Action a = () => { if (x) Console.WriteLine(); };
        if (x)
        { while (x) x = false; }
        foreach (var c in "ab")
            Console.WriteLine(c);
    }
}
"#;
    let mut opts = test_options();
    opts.preserve_single_line_statements = false;
    let res = format_str(input, &opts);
    assert_eq!(res.formatted, expected);
    assert_eq!(format_str(&res.formatted, &opts).formatted, expected);
}

#[test]
fn blank_line_after_file_scoped_namespace_and_single_line_else_match_roslyn() {
    // Expected outputs captured from `dotnet format whitespace` (SDK 10.0.401).
    let opts = test_options();
    for (input, expected) in [
        (r#"namespace A;
class C { }
"#, r#"namespace A;

class C { }
"#),
        (r#"namespace A;
using System;
class C { }
"#, r#"namespace A;

using System;
class C { }
"#),
        (r#"namespace A;
// comment
class C { }
"#, r#"namespace A;
// comment
class C { }
"#),
        (r#"namespace A;


class C { }
"#, r#"namespace A;


class C { }
"#),
        (r#"namespace A;
#if X
class C { }
#endif
"#, r#"namespace A;
#if X
class C { }
#endif
"#),
        (r#"namespace A; class C { }
"#, r#"namespace A; class C { }
"#),
        (r#"namespace A;
/// <summary>x</summary>
class C { }
"#, r#"namespace A;
/// <summary>x</summary>
class C { }
"#),
        (r#"namespace A;
[System.Obsolete]
class C { }
"#, r#"namespace A;

[System.Obsolete]
class C { }
"#),
        (r#"namespace A;
"#, r#"namespace A;
"#),
        (r#"class C
{
    void M(bool a)
    {
        if (a) M(a); else M(!a);
        if (a)
            M(a); else M(!a);
        if (a) { M(a); } else M(!a);
        if (a) { M(a); } else { M(!a); }
        if (a)
        {
            M(a);
        } else M(!a);
        try { M(a); } catch { M(a); } finally { M(a); }
        if (a) M(a); else if (!a) M(!a); else M(a);
    }
}
"#, r#"class C
{
    void M(bool a)
    {
        if (a) M(a); else M(!a);
        if (a)
            M(a);
        else M(!a);
        if (a) { M(a); } else M(!a);
        if (a) { M(a); } else { M(!a); }
        if (a)
        {
            M(a);
        }
        else M(!a);
        try { M(a); } catch { M(a); } finally { M(a); }
        if (a) M(a); else if (!a) M(!a); else M(a);
    }
}
"#),
    ] {
        let res = format_str(input, &opts);
        assert_eq!(res.formatted, expected, "input:\n{input}");
        assert_eq!(format_str(&res.formatted, &opts).formatted, expected);
    }
}

#[test]
fn end_of_line_normalizes_line_breaks_inside_strings_like_dotnet_format() {
    // `dotnet format` rewrites every line break when `end_of_line` is set (verbatim and raw
    // strings, comments and disabled text included).
    let input = r#"class C
{
    string a = @"x
  y";
    string b = """
        raw
        """;
    /* c
       d */
#if NOPE
    int q;
#endif
    string e = $@"{1}
  z";
}
"#;
    let mut opts = test_options();
    opts.end_of_line = csfmt_config::EndOfLine::CrLf;
    let res = format_str(input, &opts);
    assert_eq!(res.formatted, input.replace('\n', "\r\n"));
    // Unset `end_of_line` preserves them.
    let mixed = "class C\n{\r\n    string a = @\"x\n  y\";\r\n}\r\n";
    assert_eq!(format_str(mixed, &test_options()).formatted, mixed);
}

#[test]
fn lambda_braces_moved_to_their_own_line_align_like_roslyn() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    let input = "class C\n{\n    void M()\n    {\n        F(x => {\n            G();\n        }, y => {\n            H();\n        });\n        if (ok) Run(() => {\n            Z();\n        });\n        if (a) Foo(1,\n            2);\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        F(x =>\n        {\n            G();\n        }, y =>\n        {\n            H();\n        });\n        if (ok) Run(() =>\n        {\n            Z();\n        });\n        if (a) Foo(1,\n            2);\n    }\n}\n";
    let result = format_str(input, &test_options());
    assert_eq!(result.formatted, expected);
    assert_eq!(format_str(expected, &test_options()).formatted, expected);
}

#[test]
fn comment_lines_continuing_a_trailing_comment_and_closing_parens_match_roslyn() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    let input = "class C\n{\n    void M()\n    {\n        int a = 0; // first\n    // col4\n        int b = 0; // first\n        // col8\n        int g = 0; /* block */\n                    // col20\n        var c = H(\n            1\n);\n        var d = H(\n            1\n    );\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        int a = 0; // first\n                   // col4\n        int b = 0; // first\n        // col8\n        int g = 0; /* block */\n        // col20\n        var c = H(\n            1\n);\n        var d = H(\n            1\n    );\n    }\n}\n";
    let result = format_str(input, &test_options());
    assert_eq!(result.formatted, expected);
    assert_eq!(format_str(expected, &test_options()).formatted, expected);
}

#[test]
fn whitespace_only_lines_of_inactive_branches_are_kept() {
    // Verified with `dotnet format whitespace --folder` (no symbols defined).
    let input = "#if NOPE\nclass C\n{\n    void M()\n    {\n        F();\n        \n    }\n}\n#endif\nclass D\n{\n    void M()\n    {\n        F();\n        \n    }\n}\n";
    let expected = "#if NOPE\nclass C\n{\n    void M()\n    {\n        F();\n        \n    }\n}\n#endif\nclass D\n{\n    void M()\n    {\n        F();\n\n    }\n}\n";
    let mut options = test_options();
    options.preprocessor_symbols = Some(Vec::new());
    assert_eq!(format_str(input, &options).formatted, expected);
}

#[test]
fn attributed_parameters_spanning_lines_only_inside_a_raw_string_are_formatted() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): `SuppressFormattingRule`
    // suppresses an attributed parameter only when it is on several lines, which
    // `TwoTokensOriginallyOnSameLine` measures by line breaks between tokens: a multi-line
    // raw or verbatim string in the attribute does not count, so the spaces are formatted.
    let input = "class C\n{\n    void M(\n        [Description(\"\"\"\n            Text.\n            \"\"\")]      string?   profile     = null,\n        [Description(\"a\")]      bool?     b    = null,\n        [Description(\"a\")]\n            bool?     c    = null,\n        [Description(@\"x\ny\")]      int   d  = 1,\n        [A] /* c\n        */  int   e  = 1)\n    {\n    }\n}\n";
    let expected = "class C\n{\n    void M(\n        [Description(\"\"\"\n            Text.\n            \"\"\")] string? profile = null,\n        [Description(\"a\")] bool? b = null,\n        [Description(\"a\")]\n            bool?     c    = null,\n        [Description(@\"x\ny\")] int d = 1,\n        [A] /* c\n        */  int   e  = 1)\n    {\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn same_line_embedded_statements_are_indented_unless_they_own_one() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): `AddEmbeddedStatementsIndentation
    // Operation` indents an embedded statement written on its owner's line (`else switch (x)`,
    // `if (a) checked`, `foreach (...) try`) unless it is an embedded statement owner itself
    // (`else using (x)`), so its braces and sections move one level; what is aligned to the
    // first token of that line (lambdas, initializers, switch expressions) stays, K&R too.
    let input = "class C\n{\n    void M()\n    {\n        if (a)\n            F();\n        else switch (x)\n        {\n            case 1:\n                break;\n        }\n        if (a) switch (x)\n        {\n            case 1:\n                break;\n        }\n        else if (b) switch (x)\n        {\n            default:\n                break;\n        }\n        while (a) switch (x)\n        {\n            case 1:\n                break;\n        }\n        if (a)\n            F();\n        else using (x)\n        {\n            F();\n        }\n        if (a)\n            F();\n        else lock (x)\n        {\n            F();\n        }\n        if (a)\n            F();\n        else foreach (var y in x)\n        {\n            F();\n        }\n        if (a)\n            F();\n        else try\n        {\n            F();\n        }\n        finally\n        {\n        }\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        if (a)\n            F();\n        else switch (x)\n            {\n                case 1:\n                    break;\n            }\n        if (a) switch (x)\n            {\n                case 1:\n                    break;\n            }\n        else if (b) switch (x)\n            {\n                default:\n                    break;\n            }\n        while (a) switch (x)\n            {\n                case 1:\n                    break;\n            }\n        if (a)\n            F();\n        else using (x)\n        {\n            F();\n        }\n        if (a)\n            F();\n        else lock (x)\n        {\n            F();\n        }\n        if (a)\n            F();\n        else foreach (var y in x)\n        {\n            F();\n        }\n        if (a)\n            F();\n        else try\n            {\n                F();\n            }\n            finally\n            {\n            }\n    }\n}\n";
    assert_ws(input, expected, &test_options());
    let input = "class C\n{\n    int M()\n    {\n        if (a) F(a,\n            b);\n        else F(c,\n                d);\n        if (a) x = new X\n        {\n            A = 1\n        };\n        else x = new\n        {\n            A = 1\n        };\n        if (a) return\n            1;\n        else throw new E(\n            \"a\");\n        if (a) checked\n        {\n            F();\n        }\n        else unchecked\n        {\n            F();\n        }\n        if (a) Run(() =>\n        {\n            F();\n        });\n        else Run(delegate\n        {\n            F();\n        });\n        if (a) x = b switch\n        {\n            1 => 2,\n            _ => 3\n        };\n        if (a) x = (from y in z\n                    select y).ToList();\n        if (a) unsafe\n        {\n        }\n        for (;;) switch (x)\n        {\n        }\n        foreach (var y in z) try\n        {\n        }\n        catch\n        {\n        }\n        do switch (x)\n        {\n        }\n        while (a);\n        lock (a) switch (x)\n        {\n        }\n        if (a)\n        {\n        }\n        else switch (x)\n        {\n            case 1:\n                {\n                    break;\n                }\n        }\n        if (a) x = new[]\n        {\n            1\n        };\n        return 0;\n    }\n}\nclass D\n{\n    void M()\n    {\n        if (a) using (x)\n        {\n        }\n        else checked(F(1,\n            2));\n        if (a) x = new List<int>\n        {\n            1\n        };\n        else x = [\n            1\n        ];\n    }\n}\n";
    let expected = "class C\n{\n    int M()\n    {\n        if (a) F(a,\n            b);\n        else F(c,\n                d);\n        if (a) x = new X\n        {\n            A = 1\n        };\n        else x = new\n        {\n            A = 1\n        };\n        if (a) return\n            1;\n        else throw new E(\n            \"a\");\n        if (a) checked\n            {\n                F();\n            }\n        else unchecked\n            {\n                F();\n            }\n        if (a) Run(() =>\n        {\n            F();\n        });\n        else Run(delegate\n        {\n            F();\n        });\n        if (a) x = b switch\n        {\n            1 => 2,\n            _ => 3\n        };\n        if (a) x = (from y in z\n                    select y).ToList();\n        if (a) unsafe\n            {\n            }\n        for (; ; ) switch (x)\n            {\n            }\n        foreach (var y in z) try\n            {\n            }\n            catch\n            {\n            }\n        do switch (x)\n            {\n            }\n        while (a);\n        lock (a) switch (x)\n            {\n            }\n        if (a)\n        {\n        }\n        else switch (x)\n            {\n                case 1:\n                    {\n                        break;\n                    }\n            }\n        if (a) x = new[]\n        {\n            1\n        };\n        return 0;\n    }\n}\nclass D\n{\n    void M()\n    {\n        if (a) using (x)\n        {\n        }\n        else checked(F(1,\n            2));\n        if (a) x = new List<int>\n        {\n            1\n        };\n        else x = [\n            1\n        ];\n    }\n}\n";
    assert_ws(input, expected, &test_options());
    let mut kr = test_options();
    kr.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    let expected = "class C {\n    int M() {\n        if (a) F(a,\n            b);\n        else F(c,\n                d);\n        if (a) x = new X {\n            A = 1\n        };\n        else x = new {\n            A = 1\n        };\n        if (a) return\n            1;\n        else throw new E(\n            \"a\");\n        if (a) checked {\n                F();\n            }\n        else unchecked {\n                F();\n            }\n        if (a) Run(() => {\n            F();\n        });\n        else Run(delegate {\n            F();\n        });\n        if (a) x = b switch {\n            1 => 2,\n            _ => 3\n        };\n        if (a) x = (from y in z\n                    select y).ToList();\n        if (a) unsafe {\n            }\n        for (; ; ) switch (x) {\n            }\n        foreach (var y in z) try {\n            }\n            catch {\n            }\n        do switch (x) {\n            }\n        while (a);\n        lock (a) switch (x) {\n            }\n        if (a) {\n        }\n        else switch (x) {\n                case 1: {\n                        break;\n                    }\n            }\n        if (a) x = new[]\n        {\n            1\n        };\n        return 0;\n    }\n}\nclass D {\n    void M() {\n        if (a) using (x) {\n        }\n        else checked(F(1,\n            2));\n        if (a) x = new List<int>\n        {\n            1\n        };\n        else x = [\n            1\n        ];\n    }\n}\n";
    assert_ws(input, expected, &kr);
}

#[test]
fn property_pattern_braces_take_the_tree_searchs_indentation() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): a property pattern's `{` on its
    // own line gets `GetBaseIndentation` at its position. After `or` in an expression body
    // (`=>\n    x is { } or\n    {`) the brace stays with the line of the combined
    // pattern's first token, its alignment block's base line.
    let input = "class C\n{\n    public bool IsAllowed =>\n        method is { IsOrderByMethodName: true } or\n        {\n            Method.Name:\n                nameof(Queryable.Select)\n                or nameof(Queryable.Where),\n        };\n    public bool B => method is { A: true } or\n        {\n            Method.Name: 1,\n        };\n    bool M()\n    {\n        var x = method is { A: true } or\n            {\n                B: 1,\n            };\n        return method is { A: true }\n            or\n            {\n                B: 1,\n            };\n    }\n}\n";
    let expected = "class C\n{\n    public bool IsAllowed =>\n        method is { IsOrderByMethodName: true } or\n        {\n            Method.Name:\n                nameof(Queryable.Select)\n                or nameof(Queryable.Where),\n        };\n    public bool B => method is { A: true } or\n    {\n        Method.Name: 1,\n    };\n    bool M()\n    {\n        var x = method is { A: true } or\n        {\n            B: 1,\n        };\n        return method is { A: true }\n            or\n        {\n            B: 1,\n        };\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn property_pattern_braces_in_list_patterns_align_with_their_base_line() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): the alignment block of a
    // property pattern's braces is relative to the first token on the line of the recursive
    // pattern's parent's first token (`IndentBlockFormattingRule`): the list's `[` for an
    // element of a list pattern, the element's first token after `not`, `or` or `..`; one
    // level deeper when that line starts the `if`/`while` holding it
    // (`IndentIfConditionOfAnchorToken`), not after `else`.
    let input = "class C\n{\n    void M()\n    {\n        if (methodCall is\n            {\n                Method: { A: true },\n                Arguments:\n                [\n                    MethodCallExpression\n                    {\n                        Method.Name: \"op_Implicit\",\n                        Arguments: [var spanSource],\n                    }\n                ],\n            })\n        {\n        }\n        if (methodCall.Arguments is\n            [\n                _, ConstantExpression\n                {\n                    Value: StringComparison\n                }\n            ])\n        {\n        }\n        if (x is\n            [\n                Foo\n                {\n                    A: 1\n                },\n                var value,\n                ..\n            ])\n        {\n        }\n        if (x is [\n                Foo\n                {\n                    A: 1\n                }])\n        {\n        }\n        if (x is\n            [\n                {\n                    A: 1\n                }\n            ])\n        {\n        }\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        if (methodCall is\n            {\n                Method: { A: true },\n                Arguments:\n                [\n                    MethodCallExpression\n                {\n                    Method.Name: \"op_Implicit\",\n                    Arguments: [var spanSource],\n                }\n                ],\n            })\n        {\n        }\n        if (methodCall.Arguments is\n            [\n                _, ConstantExpression\n            {\n                Value: StringComparison\n            }\n            ])\n        {\n        }\n        if (x is\n            [\n                Foo\n            {\n                A: 1\n            },\n                var value,\n                ..\n            ])\n        {\n        }\n        if (x is [\n                Foo\n            {\n                A: 1\n            }])\n        {\n        }\n        if (x is\n            [\n            {\n                A: 1\n            }\n            ])\n        {\n        }\n    }\n}\n";
    assert_ws(input, expected, &test_options());
    let input = "class C\n{\n    bool M(object x)\n    {\n        if (x is\n            [\n                not Foo\n                {\n                    A: 1\n                },\n                .. Bar\n                    {\n                        B: 2\n                    },\n                Baz or Qux\n              {\n                  C: 3\n              },\n                List<int>\n            {\n                Count: 4\n            },\n                Pos(1, 2)\n                {\n                    D: 5\n                }\n            ])\n        {\n        }\n        while (x is [\n            Foo\n                {\n                    A: 1\n                }])\n        {\n        }\n        if (a) { }\n        else if (x is\n            [\n                Foo\n                    {\n                        A: 1\n                    }\n            ])\n        {\n        }\n        var b = x is\n            [\n                Foo\n                    {\n                        A: 1\n                    }\n            ];\n        switch (x)\n        {\n            case [\n                Foo\n                    {\n                        A: 1\n                    }]:\n                break;\n        }\n        return x is { L: [\n            Foo\n                {\n                    A: [ Bar\n                        {\n                            Z: 1\n                        } ]\n                }] };\n    }\n}\n";
    let expected = "class C\n{\n    bool M(object x)\n    {\n        if (x is\n            [\n                not Foo\n                {\n                    A: 1\n                },\n                .. Bar\n                {\n                    B: 2\n                },\n                Baz or Qux\n                {\n                    C: 3\n                },\n                List<int>\n            {\n                Count: 4\n            },\n                Pos(1, 2)\n            {\n                D: 5\n            }\n            ])\n        {\n        }\n        while (x is [\n            Foo\n            {\n                A: 1\n            }])\n        {\n        }\n        if (a) { }\n        else if (x is\n            [\n                Foo\n            {\n                A: 1\n            }\n            ])\n        {\n        }\n        var b = x is\n            [\n                Foo\n            {\n                A: 1\n            }\n            ];\n        switch (x)\n        {\n            case [\n                Foo\n            {\n                A: 1\n            }]:\n                break;\n        }\n        return x is\n        {\n            L: [\n            Foo\n            {\n                A: [Bar\n                {\n                    Z: 1\n                }]\n            }]\n        };\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn property_pattern_braces_and_continuations_match_roslyn() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    let input = "class C\n{\n    bool A(object e)\n        => e is\n        {\n            P: 1\n        };\n\n    bool B(object e)\n    {\n        return e is Foo\n            {\n                P: 1\n            };\n    }\n\n    bool D(object x)\n        => x is Foo\n        {\n            Left: Bar { V: 1 }\n                or Baz { V: 2 },\n            Items:\n                [\n                    var first, Qux\n                {\n                    W: 3\n                }\n                ]\n        };\n}\n";
    let expected = "class C\n{\n    bool A(object e)\n        => e is\n        {\n            P: 1\n        };\n\n    bool B(object e)\n    {\n        return e is Foo\n        {\n            P: 1\n        };\n    }\n\n    bool D(object x)\n        => x is Foo\n        {\n            Left: Bar { V: 1 }\n                or Baz { V: 2 },\n            Items:\n                [\n                    var first, Qux\n                {\n                    W: 3\n                }\n                ]\n        };\n}\n";
    assert_eq!(format_str(input, &test_options()).formatted, expected);
    assert_eq!(format_str(expected, &test_options()).formatted, expected);
}

#[test]
fn implicit_array_ranks_and_empty_statements_are_spaced_like_roslyn() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    let input = "class C\n{\n    int[, ,] b = new int[, ,] { };\n    object f = new[,,] { };\n    void M()\n    {\n        var b = 2;;\n        for (;;) { }\n    }\n}\n";
    let expected = "class C\n{\n    int[,,] b = new int[,,] { };\n    object f = new[, ,] { };\n    void M()\n    {\n        var b = 2; ;\n        for (; ; ) { }\n    }\n}\n";
    assert_eq!(format_str(input, &test_options()).formatted, expected);
}

#[test]
fn kr_lambda_bodies_are_indented_from_the_brace_line() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    let mut options = test_options();
    options.new_line_before_open_brace = csfmt_config::NewLineBeforeOpenBrace::none();
    let input = "class C {\n    void M() {\n        F(x => {\n            G();\n        }, y => {\n            H();\n        });\n        validator.RuleFor(x => x.Forename).NotNull()\n            .DependentRules(() => {\n                validator.RuleFor(x => x.Address).NotNull();\n            });\n        When((x) => x.Id > 0,\n            () => {\n                RuleFor(x => x.Forename).NotEmpty();\n            }\n        );\n    }\n}\n";
    let expected = "class C {\n    void M() {\n        F(x => {\n            G();\n        }, y => {\n            H();\n        });\n        validator.RuleFor(x => x.Forename).NotNull()\n            .DependentRules(() => {\n                validator.RuleFor(x => x.Address).NotNull();\n            });\n        When((x) => x.Id > 0,\n            () => {\n                RuleFor(x => x.Forename).NotEmpty();\n            }\n        );\n    }\n}\n";
    assert_eq!(format_str(input, &options).formatted, expected);
    assert_eq!(format_str(expected, &options).formatted, expected);
}

#[test]
fn structural_tokens_move_below_a_line_starting_block_comment() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    let input = "class C\n{\n    void M()\n    {\n        /*a*/ F();\n        /*b*/;\n        G(); /*c*/ H();\n        /*d*/ /*e*/ I();\n        lbl: /*f*/ J();\n    }\n    void N()\n    {\n        /*g*/;\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        /*a*/\n        F();\n        /*b*/\n        ;\n        G(); /*c*/ H();\n        /*d*/ /*e*/\n        I();\n    lbl: /*f*/ J();\n    }\n    void N()\n    {\n        /*g*/\n        ;\n    }\n}\n";
    assert_eq!(format_str(input, &test_options()).formatted, expected);
    assert_eq!(format_str(expected, &test_options()).formatted, expected);
}

#[test]
fn nullable_class_constraint_has_no_space_before_question_mark() {
    let input = "class C\n{\n    void B<T>() where T : class ? { }\n}\n";
    let expected = "class C\n{\n    void B<T>() where T : class? { }\n}\n";
    assert_eq!(format_str(input, &test_options()).formatted, expected);
}

#[test]
fn using_groups_are_separated_in_whitespace_mode_when_configured() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    let mut options = test_options();
    options.separate_import_directive_groups = true;
    let input = "using System;\nusing System.IO;\nusing Foo;\nusing static System.Math;\n// c\nusing Qux;\n";
    let expected = "using System;\nusing System.IO;\n\nusing Foo;\n\nusing static System.Math;\n// c\nusing Qux;\n";
    assert_eq!(format_str(input, &options).formatted, expected);
}

#[test]
fn using_groups_are_not_separated_for_aliases_or_ungrouped_lists() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    let mut options = test_options();
    options.separate_import_directive_groups = true;
    let aliases = "using C = Conversion;\nusing dynamic = Test.Dynamic;\n";
    assert_eq!(format_str(aliases, &options).formatted, aliases);
    let ungrouped = "using Bar;\nusing Foo;\nusing Bar.X;\n";
    assert_eq!(format_str(ungrouped, &options).formatted, ungrouped);
}

#[test]
fn comment_whitespace_lines_and_frozen_trailing_spaces_match_roslyn() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    assert_eq!(format_str("class C\n{\n    /* a\n        \n       b */\n    object M()\n    {\n        return F(new[] { \n            1,\n            2\n        });\n    }\n}\n", &test_options()).formatted, "class C\n{\n    /* a\n        \n       b */\n    object M()\n    {\n        return F(new[] {\n            1,\n            2\n        });\n    }\n}\n");
    assert_eq!(format_str("class C\n{\n    object M()\n    {\n        return F(new[] { \n            // note\n            1,\n            2\n        });\n    }\n    object N()\n    {\n        return F(1, \n            // note\n            2);\n    }\n}\n", &test_options()).formatted, "class C\n{\n    object M()\n    {\n        return F(new[] { \n            // note\n            1,\n            2\n        });\n    }\n    object N()\n    {\n        return F(1,\n            // note\n            2);\n    }\n}\n");
}

#[test]
fn case_section_indentation_follows_its_first_statement() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    let mut options = test_options();
    options.indent_case_contents_when_block = false;
    assert_eq!(format_str("class C\n{\n    void M(int t)\n    {\n        switch (t)\n        {\n            case 1:\n            {\n                F();\n            }\n            break;\n            case 2:\n            {\n                F();\n            }\n                break;\n            case 3:\n                G();\n            {\n                F();\n            }\n                break;\n        }\n    }\n}\n", &options).formatted, "class C\n{\n    void M(int t)\n    {\n        switch (t)\n        {\n            case 1:\n            {\n                F();\n            }\n            break;\n            case 2:\n            {\n                F();\n            }\n            break;\n            case 3:\n                G();\n                {\n                    F();\n                }\n                break;\n        }\n    }\n}\n");
}

#[test]
fn comment_lines_before_switch_braces_and_continuations_match_roslyn() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    assert_eq!(format_str("class C\n{\n    public C(int r)\n        : base(r)\n    // c1\n        => R = r;\n\n    public C(long r)\n        : base(r)\n          // c2\n        => R = r;\n\n    void M(int t)\n    {\n        var x = a\n    // c3\n            + b;\n        switch (t)\n        {\n            case 1:\n                F();\n                // c4\n        }\n        switch (t)\n        {\n            case 1:\n                F();\n            // c5\n        }\n        switch (t)\n        {\n            case 1:\n                F();\n        // c6\n        }\n        {\n            F();\n        // c7\n        }\n    }\n}\n", &test_options()).formatted, "class C\n{\n    public C(int r)\n        : base(r)\n    // c1\n        => R = r;\n\n    public C(long r)\n        : base(r)\n        // c2\n        => R = r;\n\n    void M(int t)\n    {\n        var x = a\n            // c3\n            + b;\n        switch (t)\n        {\n            case 1:\n                F();\n                // c4\n        }\n        switch (t)\n        {\n            case 1:\n                F();\n                // c5\n        }\n        switch (t)\n        {\n            case 1:\n                F();\n                // c6\n        }\n        {\n            F();\n            // c7\n        }\n    }\n}\n");
    assert_eq!(format_str("class C\n{\n    public C(int r0)\n        : base(r)\n// a0\n        => R = r;\n\n    public C(int r2)\n        : base(r)\n  // a2\n        => R = r;\n\n    public C(int r3)\n        : base(r)\n   // a3\n        => R = r;\n\n    public C(int r4)\n        : base(r)\n    // a4\n        => R = r;\n\n    public C(int r5)\n        : base(r)\n     // a5\n        => R = r;\n\n    public C(int r6)\n        : base(r)\n      // a6\n        => R = r;\n\n    public C(int r8)\n        : base(r)\n        // a8\n        => R = r;\n\n    public C(int r12)\n        : base(r)\n            // a12\n        => R = r;\n\n    public int M0()\n// b0\n        => 1;\n\n    public int M4()\n    // b4\n        => 1;\n\n    public int M6()\n      // b6\n        => 1;\n\n    public int M8()\n        // b8\n        => 1;\n\n    void M()\n    {\n        var x0 = a\n// d0\n            + b;\n        var x4 = a\n    // d4\n            + b;\n        var x8 = a\n        // d8\n            + b;\n        var x10 = a\n          // d10\n            + b;\n        var x12 = a\n            // d12\n            + b;\n    }\n}\n", &test_options()).formatted, "class C\n{\n    public C(int r0)\n        : base(r)\n        // a0\n        => R = r;\n\n    public C(int r2)\n        : base(r)\n        // a2\n        => R = r;\n\n    public C(int r3)\n        : base(r)\n        // a3\n        => R = r;\n\n    public C(int r4)\n        : base(r)\n    // a4\n        => R = r;\n\n    public C(int r5)\n        : base(r)\n        // a5\n        => R = r;\n\n    public C(int r6)\n        : base(r)\n        // a6\n        => R = r;\n\n    public C(int r8)\n        : base(r)\n        // a8\n        => R = r;\n\n    public C(int r12)\n        : base(r)\n        // a12\n        => R = r;\n\n    public int M0()\n        // b0\n        => 1;\n\n    public int M4()\n    // b4\n        => 1;\n\n    public int M6()\n        // b6\n        => 1;\n\n    public int M8()\n        // b8\n        => 1;\n\n    void M()\n    {\n        var x0 = a\n            // d0\n            + b;\n        var x4 = a\n            // d4\n            + b;\n        var x8 = a\n        // d8\n            + b;\n        var x10 = a\n            // d10\n            + b;\n        var x12 = a\n            // d12\n            + b;\n    }\n}\n");
    let mut options = test_options();
    options.indent_case_contents_when_block = false;
    assert_eq!(format_str("class C\n{\n    public C(int r)\n        : base(r)\n// c1\n        => R = r;\n\n    public int M()\n// c2\n        => 1;\n\n    public int N()\n              // c3\n        => 1;\n\n    public C(long r)\n        : base(r)\n// c4\n    {\n    }\n\n    void M(int t)\n    {\n        switch (t)\n        {\n            case 1:\n            {\n                F();\n            }\n        // c5\n        }\n        switch (t)\n        {\n        // c6\n        }\n        switch (t)\n        {\n            case 1:\n            case 2:\n        // c7\n        }\n        switch (t)\n        {\n            default:\n                F();\n                break;\n    // c8\n        }\n    }\n}\n", &options).formatted, "class C\n{\n    public C(int r)\n        : base(r)\n        // c1\n        => R = r;\n\n    public int M()\n        // c2\n        => 1;\n\n    public int N()\n        // c3\n        => 1;\n\n    public C(long r)\n        : base(r)\n    // c4\n    {\n    }\n\n    void M(int t)\n    {\n        switch (t)\n        {\n            case 1:\n            {\n                F();\n            }\n            // c5\n        }\n        switch (t)\n        {\n            // c6\n        }\n        switch (t)\n        {\n            case 1:\n            case 2:\n                // c7\n        }\n        switch (t)\n        {\n            default:\n                F();\n                break;\n                // c8\n        }\n    }\n}\n");
}

#[test]
fn one_line_object_initializers_of_multi_line_creations_move_to_their_own_line() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    assert_eq!(format_str("class C\n{\n    object M()\n    {\n        var a = new X(1) { A = 1 };\n        var b = new X(\n            1) { A = 1 };\n        var c = new X(1,\n            2) { A = 1 };\n        var d = new X\n            (1) { A = 1 };\n        var e = new X(\n            1) { A = 1,\n            B = 2 };\n        var f = new[] {\n            1 };\n        var g = new List<int>(\n            1) { 1, 2 };\n        var h = new int[\n            1] { 1 };\n        var i = new X(new Y(\n            1) { A = 1 });\n        return new X(\n            1) { A = 1 };\n    }\n}\n", &test_options()).formatted, "class C\n{\n    object M()\n    {\n        var a = new X(1) { A = 1 };\n        var b = new X(\n            1)\n        { A = 1 };\n        var c = new X(1,\n            2)\n        { A = 1 };\n        var d = new X\n            (1)\n        { A = 1 };\n        var e = new X(\n            1)\n        {\n            A = 1,\n            B = 2\n        };\n        var f = new[] {\n            1 };\n        var g = new List<int>(\n            1) { 1, 2 };\n        var h = new int[\n            1] { 1 };\n        var i = new X(new Y(\n            1)\n        { A = 1 });\n        return new X(\n            1)\n        { A = 1 };\n    }\n}\n");
}

#[test]
fn switch_expressions_in_lambda_bodies_keep_their_braces() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    assert_eq!(format_str("class C\n{\n    void M()\n    {\n        F(\n            a: 1,\n            (x, y) => (x,\n                    y) switch\n                {\n                    _ => 1\n                });\n        F(\n            (x, y) => (x,\n                    y) switch\n                      {\n                          _ => 1\n                      });\n        F(\n            (x, y) => (x, y) switch\n                {\n                    _ => 1\n                });\n        F(\n            (x, y) => (x, y) switch\n              {\n                  _ => 1\n              });\n        var a = (x,\n                y) switch\n              {\n                  _ => 1\n              };\n        var b = x switch\n              {\n                  _ => 1\n              };\n        var c = F(x,\n            y) switch\n              {\n                  _ => 1\n              };\n    }\n}\n", &test_options()).formatted, "class C\n{\n    void M()\n    {\n        F(\n            a: 1,\n            (x, y) => (x,\n                    y) switch\n                {\n                    _ => 1\n                });\n        F(\n            (x, y) => (x,\n                    y) switch\n                      {\n                          _ => 1\n                      });\n        F(\n            (x, y) => (x, y) switch\n                {\n                    _ => 1\n                });\n        F(\n            (x, y) => (x, y) switch\n              {\n                  _ => 1\n              });\n        var a = (x,\n                y) switch\n        {\n            _ => 1\n        };\n        var b = x switch\n        {\n            _ => 1\n        };\n        var c = F(x,\n            y) switch\n        {\n            _ => 1\n        };\n    }\n}\n");
    assert_eq!(format_str("class C\n{\n    int P => x switch\n          {\n              _ => 1\n          };\n\n    void M()\n    {\n        F(\n            x switch\n              {\n                  _ => 1\n              });\n        F(x switch\n              {\n                  _ => 1\n              });\n        Func<int, int> f = x => x switch\n              {\n                  _ => 1\n              };\n        F(x => x switch\n              {\n                  _ => 1\n              });\n        F(x =>\n            x switch\n              {\n                  _ => 1\n              });\n        F(\n            x => new\n              {\n                  A = 1\n              });\n        return x switch\n              {\n                  _ => 1\n              };\n    }\n}\n", &test_options()).formatted, "class C\n{\n    int P => x switch\n    {\n        _ => 1\n    };\n\n    void M()\n    {\n        F(\n            x switch\n            {\n                _ => 1\n            });\n        F(x switch\n        {\n            _ => 1\n        });\n        Func<int, int> f = x => x switch\n              {\n                  _ => 1\n              };\n        F(x => x switch\n              {\n                  _ => 1\n              });\n        F(x =>\n            x switch\n              {\n                  _ => 1\n              });\n        F(\n            x => new\n            {\n                A = 1\n            });\n        return x switch\n        {\n            _ => 1\n        };\n    }\n}\n");
}

#[test]
fn attribute_lists_empty_statements_and_element_initializers_are_spaced_like_roslyn() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    assert_eq!(format_str("class C\n{\n    void M()\n    {\n        if (x); else;\n        if (x) ; else ;\n        do; while (x);\n        foreach (var a in b);\n        lock (o);\n        using (o);\n        fixed (int* p = &a);\n        { ; }\n        {;}\n        lbl:;\n        lbl2: ;\n        a = 1;;\n    }\n}\n", &test_options()).formatted, "class C\n{\n    void M()\n    {\n        if (x) ; else;\n        if (x) ; else;\n        do; while (x);\n        foreach (var a in b) ;\n        lock (o) ;\n        using (o) ;\n        fixed (int* p = &a) ;\n        {; }\n        {; }\n    lbl:;\n    lbl2:;\n        a = 1; ;\n    }\n}\n");
    assert_eq!(format_str("class C<[A] [B] T, [A][B] U>\n{\n    [A] [B] void M() { }\n    [A][B] void N() { }\n    [A] [B] int P { [A] [B] get; [A][B] set; }\n    [return: A] [B] int Q([A] [B] this int p) => 1;\n    void R() { var f = [A] [B] (int x) => x; var g = [A][B] (int x) => x; }\n}\n", &test_options()).formatted, "class C<[A][B] T, [A][B] U>\n{\n    [A][B] void M() { }\n    [A][B] void N() { }\n    [A][B] int P { [A][B] get; [A][B] set; }\n    [return: A][B] int Q([A][B] this int p) => 1;\n    void R() { var f = [A][B] (int x) => x; var g = [A][B] (int x) => x; }\n}\n");
    assert_eq!(format_str("class C\n{\n    void M()\n    {\n        var a = new D { {\"v\", 1}, {\"w\", 2} };\n        var b = new D\n        {\n            {\"v\", 1},\n            { \"w\", 2},\n        };\n        var c = new D { {\"v\", 1},\n            {\"w\", 2} };\n        var d = new D() { {\"v\", 1} };\n        F(new D { {\"v\", 1} });\n        var e = new List<int[]> { new[] {1} };\n    }\n}\n", &test_options()).formatted, "class C\n{\n    void M()\n    {\n        var a = new D { { \"v\", 1 }, { \"w\", 2 } };\n        var b = new D\n        {\n            {\"v\", 1},\n            { \"w\", 2},\n        };\n        var c = new D { {\"v\", 1},\n            {\"w\", 2} };\n        var d = new D() { { \"v\", 1 } };\n        F(new D { { \"v\", 1 } });\n        var e = new List<int[]> { new[] { 1 } };\n    }\n}\n");
}

#[test]
fn multi_line_strings_do_not_make_blocks_or_brace_anchors_multi_line() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    assert_eq!(format_str("class C\n{\n    void M([A][B] int p, [A] [B] int q)\n    {\n        for (; i < 3; i++) ;\n        for (; i < 3; i++);\n        while (x) ;\n        while (x);\n        var d = new Dictionary<string, object> { {\"value\", 10} };\n        var e = new Dictionary<string, object> { {\"value\", 10}, { \"b\", 2 } };\n        var f = new int[][] { new[] {1} };\n        var g = new List<int[]> { new[] {1} };\n        Run(() => { Parse(@\"{\n  }\"); }, \"x\");\n        Run(() => { Parse(@\"{\n  }\"); });\n        F(@\"a\nb\", new S\n            {\n                A = 1\n            });\n    }\n}\n", &test_options()).formatted, "class C\n{\n    void M([A][B] int p, [A][B] int q)\n    {\n        for (; i < 3; i++) ;\n        for (; i < 3; i++) ;\n        while (x) ;\n        while (x) ;\n        var d = new Dictionary<string, object> { { \"value\", 10 } };\n        var e = new Dictionary<string, object> { { \"value\", 10 }, { \"b\", 2 } };\n        var f = new int[][] { new[] { 1 } };\n        var g = new List<int[]> { new[] { 1 } };\n        Run(() => { Parse(@\"{\n  }\"); }, \"x\");\n        Run(() => { Parse(@\"{\n  }\"); });\n        F(@\"a\nb\", new S\n        {\n            A = 1\n        });\n    }\n}\n");
}

#[test]
fn final_newline_is_inserted_like_dotnet_format() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401) on Unix: the inserted final
    // newline is the platform newline, and whitespace ending the file is trimmed.
    let mut options = test_options();
    options.end_of_line = csfmt_config::EndOfLine::Preserve;
    options.insert_final_newline = Some(true);
    options.rewritten_whitespace_newline = Some("\n");
    let cases = [
        ("class A\r\n{\r\n}", "class A\r\n{\r\n}\n"),
        ("class B\r\n{\r\n}    ", "class B\r\n{\r\n}\n"),
        ("class C\r\n{\r\n}\r\n\r\n", "class C\r\n{\r\n}\r\n\r\n"),
        ("class D\r\n{\r\n} // c", "class D\r\n{\r\n} // c\n"),
    ];
    for (input, expected) in cases {
        assert_eq!(format_str(input, &options).formatted, expected);
    }
}

#[test]
fn collection_initializer_braces_shift_with_their_statement_without_new_line_before_brace() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    let mut options = test_options();
    options.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    assert_eq!(format_str("class C\n{\nvoid M() {\n  var a = new List<int>\n  {\n     1,\n     2\n  };\n  var b = new V\n  {\n     x => x.A(),\n     x => x.B()\n  };\n  var c = new List<int> {\n     1,\n     2\n  };\n  F(new List<int>\n  {\n     1\n  });\n}\n}\n", &options).formatted, "class C {\n    void M() {\n        var a = new List<int>\n        {\n     1,\n     2\n  };\n        var b = new V\n        {\n     x => x.A(),\n     x => x.B()\n  };\n        var c = new List<int> {\n     1,\n     2\n  };\n        F(new List<int>\n        {\n     1\n  });\n    }\n}\n");
    assert_eq!(format_str("class C {\nvoid M() {\n  var a = new int[]\n  {\n     1\n  };\n  var b = new[]\n  {\n     1\n  };\n  int[] c =\n  {\n     1\n  };\n  var d = new List<int>()\n  {\n     1\n  };\n  var e = new X\n  {\n     A = { 1,\n       2 }\n  };\n}\n}\n", &options).formatted, "class C {\n    void M() {\n        var a = new int[]\n        {\n     1\n        };\n        var b = new[]\n        {\n     1\n  };\n        int[] c =\n        {\n     1\n  };\n        var d = new List<int>()\n        {\n     1\n  };\n        var e = new X {\n            A = { 1,\n       2 }\n        };\n    }\n}\n");
}

#[test]
fn positional_and_relational_patterns_are_spaced_like_roslyn() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    assert_eq!(format_str("class C { void M() { var h = x is P(>= 1); var a = v switch { (>= 5, _) => 1, P(>= 1) => 2, (>= 1) => 3 }; } }\n", &test_options()).formatted, "class C { void M() { var h = x is P(>= 1); var a = v switch { ( >= 5, _) => 1, P(>= 1) => 2, (>= 1) => 3 }; } }\n");
    assert_eq!(format_str("class C { void M() { var h = x is A and (B or C) or not (D); switch (o) { case P(1) when (z): break; case var (a, b): break; } } }\n", &test_options()).formatted, "class C { void M() { var h = x is A and (B or C) or not (D); switch (o) { case P(1) when (z): break; case var (a, b): break; } } }\n");
}

#[test]
fn one_line_queries_are_kept_without_preserve_single_line_statements() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    let mut options = test_options();
    options.preserve_single_line_statements = false;
    assert_eq!(format_str("class C\n{\n    void M()\n    {\n        var b = from x in xs let y = x where y select y;\n        var c = from x in xs select x;\n        F(from x in xs where x select x);\n        var d = from x in xs\n            where x select x;\n        if (a) { var e = from x in xs where x select x; }\n    }\n}\n", &options).formatted, "class C\n{\n    void M()\n    {\n        var b = from x in xs let y = x where y select y;\n        var c = from x in xs select x;\n        F(from x in xs where x select x);\n        var d = from x in xs\n                where x\n                select x;\n        if (a)\n        { var e = from x in xs where x select x; }\n    }\n}\n");
}

#[test]
fn labeled_statements_are_split_without_preserve_single_line_statements() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    let mut options = test_options();
    options.preserve_single_line_statements = false;
    assert_eq!(format_str("class C\n{\n    void M(int t)\n    {\n        a: F();\n        b:;\n        c: if (x) F();\n        switch (t)\n        {\n            case 1:\n                F();\n                d:;\n            case 2: G(); break;\n        }\n        e: { F(); }\n    }\n}\n", &options).formatted, "class C\n{\n    void M(int t)\n    {\n    a:\n        F();\n    b:\n        ;\n    c:\n        if (x)\n            F();\n        switch (t)\n        {\n            case 1:\n                F();\n            d:\n                ;\n            case 2:\n                G();\n                break;\n        }\n    e:\n        { F(); }\n    }\n}\n");
}

#[test]
fn nested_property_patterns_opened_at_line_end_indent_their_contents() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401) with
    // `csharp_new_line_before_open_brace = methods, types, control_blocks, local_functions`.
    let mut options = test_options();
    options.new_line_before_open_brace.object_collection_array_initializers = false;
    options.new_line_before_open_brace.anonymous_types = false;
    options.new_line_before_open_brace.lambdas = false;
    options.new_line_before_open_brace.accessors = false;
    options.new_line_before_open_brace.properties = false;
    options.new_line_before_open_brace.events = false;
    options.new_line_before_open_brace.indexers = false;
    options.new_line_before_open_brace.anonymous_methods = false;
    assert_eq!(format_str("class C\n{\n    bool M(object o)\n    {\n        if (o is Call {\n            Method: {\n                Kind: 1,\n                Owner: { } m\n            },\n            Args: [var t]\n        })\n        {\n            return true;\n        }\n        var b = o is Call {\n            Method: {\n                Kind: 1\n            }\n        };\n        return o is Call {\n            Method: {\n                Kind: 1\n            }\n        };\n    }\n}\n", &options).formatted, "class C\n{\n    bool M(object o)\n    {\n        if (o is Call {\n            Method: {\n                Kind: 1,\n                Owner: { } m\n            },\n            Args: [var t]\n        })\n        {\n            return true;\n        }\n        var b = o is Call {\n            Method: {\n                Kind: 1\n            }\n        };\n        return o is Call {\n            Method: {\n                Kind: 1\n            }\n        };\n    }\n}\n");
}

#[test]
fn pattern_or_continuations_follow_the_whole_pattern() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    assert_eq!(format_str("class C\n{\n    bool M(object p)\n    {\n        if (p is IComplexProperty { IsNullable: false }\n                or INavigation { Req: true }\n            && !p.IsShadow())\n        {\n        }\n        if (p is IComplexProperty\n                or INavigation\n            && !p.IsShadow())\n        {\n        }\n        if (p is A { X: 1 }\n            or B { Y: 2 })\n        {\n        }\n        return p switch\n        {\n            Bin\n                {\n                    Op: Add or Sub\n                    or Div\n                } b\n                => true,\n            Bin\n                {\n                    Op: Add or Sub\n                        or Div\n                } b\n                => true,\n            Bin\n                {\n                    Op: Add or Sub\n                  or Div\n                } b\n                => true,\n            Bin\n            {\n                Op: Add or Sub\n                or Div\n            } b\n                => true,\n            _ => false\n        };\n    }\n}\n", &test_options()).formatted, "class C\n{\n    bool M(object p)\n    {\n        if (p is IComplexProperty { IsNullable: false }\n                or INavigation { Req: true }\n            && !p.IsShadow())\n        {\n        }\n        if (p is IComplexProperty\n                or INavigation\n            && !p.IsShadow())\n        {\n        }\n        if (p is A { X: 1 }\n            or B { Y: 2 })\n        {\n        }\n        return p switch\n        {\n            Bin\n            {\n                Op: Add or Sub\n                    or Div\n            } b\n                => true,\n            Bin\n            {\n                Op: Add or Sub\n                        or Div\n            } b\n                => true,\n            Bin\n            {\n                Op: Add or Sub\n                  or Div\n            } b\n                => true,\n            Bin\n            {\n                Op: Add or Sub\n                or Div\n            } b\n                => true,\n            _ => false\n        };\n    }\n}\n");
}

#[test]
fn query_clause_continuations_shift_with_their_clause() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    assert_eq!(format_str("class C\n{\n    void M()\n    {\n        F(\n            ss => from c in xs\n                from o in ys.Where(o => o)\n                      .OrderBy(o => o).Take(2)\n                  select o,\n            e => e);\n        var r = from c in xs\n                  from o in ys.Where(o => o)\n                      .OrderBy(o => o)\n                      .Take(2)\n                  where o.Any(x =>\n                  {\n                      return x;\n                  })\n                select o;\n    }\n}\n", &test_options()).formatted, "class C\n{\n    void M()\n    {\n        F(\n            ss => from c in xs\n                  from o in ys.Where(o => o)\n                        .OrderBy(o => o).Take(2)\n                  select o,\n            e => e);\n        var r = from c in xs\n                from o in ys.Where(o => o)\n                    .OrderBy(o => o)\n                    .Take(2)\n                where o.Any(x =>\n                {\n                    return x;\n                })\n                select o;\n    }\n}\n");
}

#[test]
fn case_label_property_patterns_on_their_own_line_align_with_case() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    assert_eq!(format_str("class C\n{\n    void M(object a, object b)\n    {\n        switch (a, b)\n        {\n            case (Mat\n                {\n                    Nav: INav { Fk: { Own: true } }\n                } collection, Const { Value: null }):\n                return;\n            case (Const { Value: null }, Mat\n                {\n                    Nav: 1\n                } collection):\n                return;\n            case Mat\n                {\n                    Nav: 1\n                }:\n                return;\n            case Mat\n                    when x:\n                return;\n            case (Mat\n                    {\n                        Nav: 1\n                    } c, D):\n                return;\n        }\n    }\n}\n", &test_options()).formatted, "class C\n{\n    void M(object a, object b)\n    {\n        switch (a, b)\n        {\n            case (Mat\n            {\n                Nav: INav { Fk: { Own: true } }\n            } collection, Const { Value: null }):\n                return;\n            case (Const { Value: null }, Mat\n            {\n                Nav: 1\n            } collection):\n                return;\n            case Mat\n            {\n                Nav: 1\n            }:\n                return;\n            case Mat\n                    when x:\n                return;\n            case (Mat\n            {\n                Nav: 1\n            } c, D):\n                return;\n        }\n    }\n}\n");
}

#[test]
fn combined_property_patterns_in_control_flow_headers_align_with_the_statement() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    assert_eq!(format_str("class C\n{\n    void M()\n    {\n        if (a is { } e\n            && info is\n        { A: 1 })\n        {\n        }\n        if (a is { } e\n            && info is\n        { A: 1 } or\n        { B: 2 })\n        {\n        }\n        if (a is { } e\n            && info is\n        { A: 1 }\n        or { B: 2 })\n        {\n        }\n        if (a is { } e\n            && info is\n        {\n            A: 1\n        })\n        {\n        }\n        if (a\n            && info is\n                { A: 1 } or\n                    { B: 2 })\n        {\n        }\n    }\n}\n", &test_options()).formatted, "class C\n{\n    void M()\n    {\n        if (a is { } e\n            && info is\n            { A: 1 })\n        {\n        }\n        if (a is { } e\n            && info is\n        { A: 1 } or\n        { B: 2 })\n        {\n        }\n        if (a is { } e\n            && info is\n        { A: 1 }\n        or { B: 2 })\n        {\n        }\n        if (a is { } e\n            && info is\n            {\n                A: 1\n            })\n        {\n        }\n        if (a\n            && info is\n        { A: 1 } or\n        { B: 2 })\n        {\n        }\n    }\n}\n");
}

#[test]
fn list_pattern_elements_on_their_own_line_keep_their_column_in_headers() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): left unchanged.
    let input = "class C\n{\n    void M()\n    {\n        if (operand is null\n            && clauses is\n            [\n                {\n                    Test: Bin\n                    {\n                        Op: 1\n                    } binary,\n                    Result: var result\n                }\n            ])\n        {\n        }\n        if (x is\n            {\n                Orderings: [\n                {\n                    IsAscending: true\n                },\n                    var keyOrdering, ..]\n            })\n        {\n        }\n    }\n}\n";
    assert_eq!(format_str(input, &test_options()).formatted, input);
}

#[test]
fn nested_list_pattern_elements_align_unless_the_bracket_has_its_own_line() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    assert_eq!(format_str("class C\n{\n    void M()\n    {\n        if (this is\n            {\n                Orderings: [\n                    { IsAscending: true, Expression: Bin\n                        { Op: 1 } },\n                    var keyOrdering, ..]\n            })\n        {\n        }\n        switch (x)\n        {\n            case\n            {\n                Sources:\n                [\n                    {\n                        WithIn: true\n                    }\n                ]\n            }:\n                break;\n        }\n    }\n}\n", &test_options()).formatted, "class C\n{\n    void M()\n    {\n        if (this is\n            {\n                Orderings: [\n                {\n                    IsAscending: true, Expression: Bin\n                    { Op: 1 }\n                },\n                    var keyOrdering, ..]\n            })\n        {\n        }\n        switch (x)\n        {\n            case\n            {\n                Sources:\n                [\n                    {\n                        WithIn: true\n                    }\n                ]\n            }:\n                break;\n        }\n    }\n}\n");
}

#[test]
fn property_patterns_after_is_on_a_header_continuation_line_align_with_it() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    assert_eq!(format_str("class C\n{\n    object M()\n    {\n        if (current is not Call { Generic: true } inner\n            || inner.Def != Gb\n            || (inner.Args[0] != outer\n                && (inner.Args[0] is not Call\n                        {\n                            Generic: true, Args: [var grouping]\n                        } asQueryable\n                    || grouping != outer)))\n        {\n            return null;\n        }\n        return null;\n    }\n}\n", &test_options()).formatted, "class C\n{\n    object M()\n    {\n        if (current is not Call { Generic: true } inner\n            || inner.Def != Gb\n            || (inner.Args[0] != outer\n                && (inner.Args[0] is not Call\n                {\n                    Generic: true, Args: [var grouping]\n                } asQueryable\n                    || grouping != outer)))\n        {\n            return null;\n        }\n        return null;\n    }\n}\n");
}

#[test]
fn interpolation_hole_expressions_are_formatted() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): spaces around the
    // expression and the alignment go away, the format text and comments are kept, and a
    // switch expression in a raw string hole is indented from the line holding the string.
    let input = "class C\n{\n    string M(bool usingSystem)\n        => $$\"\"\"\n// <auto-generated />\n{{(usingSystem switch\n{\n    true => @\"using System;\n\",\n    false => \"\"\n})}}using X;\n\"\"\";\n\n    void N()\n    {\n        var a = $\"{ c,5 } {c , 5} {c :N2} {c,-5:N2} { c } {F(x=>x+1)} {a[1 ..2]}\";\n        var b = $\"{(object)x} {new[]{1,2}} {x /* c */ }\";\n        Log($\"Owners '{string.Join(\n            \"', '\",\n            items.OrderBy(\n                o => o,\n                Cmp))}' collide.\");\n        var d = $$\"\"\"\n            {{\n                x + 1\n            }}\n            \"\"\";\n    }\n}\n";
    let res = format_str(input, &test_options());
    assert_eq!(res.formatted, "class C\n{\n    string M(bool usingSystem)\n        => $$\"\"\"\n// <auto-generated />\n{{(usingSystem switch\n        {\n            true => @\"using System;\n\",\n            false => \"\"\n        })}}using X;\n\"\"\";\n\n    void N()\n    {\n        var a = $\"{c,5} {c,5} {c:N2} {c,-5:N2} {c} {F(x => x + 1)} {a[1..2]}\";\n        var b = $\"{(object)x} {new[] { 1, 2 }} {x /* c */ }\";\n        Log($\"Owners '{string.Join(\n            \"', '\",\n            items.OrderBy(\n                o => o,\n                Cmp))}' collide.\");\n        var d = $$\"\"\"\n            {{x + 1}}\n            \"\"\";\n    }\n}\n");
    assert_eq!(format_str(&res.formatted, &test_options()).formatted, res.formatted);
}

#[test]
fn lambda_parameters_after_attribute_lists_take_the_statement_level() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    assert_eq!(format_str("class C\n{\n    void M()\n    {\n        var methods = xs\n            .SelectMany(\n                [A]\n                (a) => a.B\n                .Where(t => t))\n            .ToList();\n        F(\n            [A]\n            (a) => a,\n            1);\n        F([A]\n          (a) => a);\n        Action x =\n            [A]\n                (a) => a;\n        if (true)\n        {\n            G(\n              [A]\n                    static (a) =>\n                    {\n                        return a;\n                    });\n        }\n    }\n}\n", &test_options()).formatted, "class C\n{\n    void M()\n    {\n        var methods = xs\n            .SelectMany(\n                [A]\n        (a) => a.B\n                .Where(t => t))\n            .ToList();\n        F(\n            [A]\n        (a) => a,\n            1);\n        F([A]\n        (a) => a);\n        Action x =\n            [A]\n        (a) => a;\n        if (true)\n        {\n            G(\n              [A]\n            static (a) =>\n                    {\n                        return a;\n                    });\n        }\n    }\n}\n");
}

#[test]
fn indentation_below_doc_comments_is_kept_when_it_reaches_the_right_column() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): tabs advance to the next
    // tab stop, and right below a `///` comment indentation at the right column is kept.
    assert_eq!(format_str("class C\n{\n    /// <summary>a</summary>\n\tvoid A() { }\n\n    /// <summary>b</summary>\n\t\tvoid B() { }\n\n    // c\n\tvoid D() { }\n\n    /// <summary>f</summary>\n  \t  void F() { }\n\n    /// <summary>g</summary>\n  \tvoid G() { }\n\n    /// <summary>h</summary>\n\t    void H() { }\n    void E()\n    {\n        /// x\n\t\tint y = 1;\n    }\n}\n", &test_options()).formatted, "class C\n{\n    /// <summary>a</summary>\n\tvoid A() { }\n\n    /// <summary>b</summary>\n    void B() { }\n\n    // c\n    void D() { }\n\n    /// <summary>f</summary>\n    void F() { }\n\n    /// <summary>g</summary>\n  \tvoid G() { }\n\n    /// <summary>h</summary>\n    void H() { }\n    void E()\n    {\n        /// x\n\t\tint y = 1;\n    }\n}\n");
}

#[test]
fn spans_with_a_comment_before_a_continuation_token_get_the_platform_newline() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401) on Unix: Roslyn regenerates
    // the span of a comment line before a token continuing its statement, unless the
    // comment sits where the statement starts.
    let mut options = test_options();
    options.end_of_line = csfmt_config::EndOfLine::Preserve;
    options.rewritten_whitespace_newline = Some("\n");
    assert_eq!(format_str("class C\r\n{\r\n    void M()\r\n    {\r\n        var x = a\r\n            // c\r\n            + b;\r\n        var y = a\r\n        // d\r\n            + b;\r\n        F(1,\r\n            // e\r\n            2);\r\n        F(1,\r\n          // h\r\n          2);\r\n        var z =\r\n            // i\r\n            3;\r\n    }\r\n}\r\n", &options).formatted, "class C\r\n{\r\n    void M()\r\n    {\r\n        var x = a\n            // c\n            + b;\r\n        var y = a\r\n        // d\r\n            + b;\r\n        F(1,\n            // e\n            2);\r\n        F(1,\n          // h\n          2);\r\n        var z =\n            // i\n            3;\r\n    }\r\n}\r\n");
}

#[test]
fn query_continuations_keep_their_column_shifted_with_the_query() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    assert_eq!(format_str("class C\n{\n  void M()\n  {\n      var query = from rule in Rules\n          from ruleset in rule.RuleSets\n          group rule by ruleset\n          into grp\n          select grp;\n      var q2 = from r in Rules\n                 group r by r.A into g\n                   where g.Any()\n                 select g;\n      var q3 = from r in Rules\n               select r\n                into x\n                  select x;\n  }\n}\n", &test_options()).formatted, "class C\n{\n    void M()\n    {\n        var query = from rule in Rules\n                    from ruleset in rule.RuleSets\n                    group rule by ruleset\n            into grp\n                    select grp;\n        var q2 = from r in Rules\n                 group r by r.A into g\n                 where g.Any()\n                 select g;\n        var q3 = from r in Rules\n                 select r\n                  into x\n                 select x;\n    }\n}\n");
}

#[test]
fn tab_indentation_is_measured_and_kept_like_roslyn() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401), indent_style = tab: after
    // plain whitespace every tab counts a full tab width and indentation reaching the right
    // column with fewer spaces than a tab is kept; after a directive tab stops are used.
    let mut options = test_options();
    options.indent_style = csfmt_config::IndentStyle::Tab;
    options.indent_size = 4;
    options.tab_width = 4;
    assert_eq!(format_str("class C\n{\n\tvoid M(int a,\n#if X\n\t\t[A]\n#endif\n\t\t \tint b)\n\t{\n\t\tif (a == 1\n\t\t \t&& b == 2)\n\t\t\treturn;\n\t\tF(a,\n\t\t    b);\n\t\tF(a,\n\t\t\t\t \tb);\n\t\tF(a,\n\t\t\t\t    \tb);\n\t \tint c = 1;\n\t}\n}\n", &options).formatted, "class C\n{\n\tvoid M(int a,\n#if X\n\t\t[A]\n#endif\n\t\t\tint b)\n\t{\n\t\tif (a == 1\n\t\t \t&& b == 2)\n\t\t\treturn;\n\t\tF(a,\n\t\t\tb);\n\t\tF(a,\n\t\t\t\t \tb);\n\t\tF(a,\n\t\t\t\t\t\tb);\n\t\tint c = 1;\n\t}\n}\n");
}

#[test]
fn braces_on_a_line_closing_an_earlier_argument_indent_from_that_line() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401) and ILSpy's settings: the
    // contents of `}, n => new {` are one level past that line.
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    options.new_line_before_open_brace = csfmt_config::NewLineBeforeOpenBrace::none();
    options.new_line_before_open_brace.methods = true;
    options.new_line_before_open_brace.types = true;
    options.new_line_before_open_brace.control_blocks = true;
    options.new_line_before_members_in_object_initializers = false;
    options.new_line_before_members_in_anonymous_types = false;
    let input = "class C\n{\n\tvoid M()\n\t{\n\t\tT(new {\n\t\t\tx = 0\n\t\t}, n => checked(new {\n\t\t\tx = n.x + 1\n\t\t}));\n\t\tT(new {\n\t\t\tx = 0\n\t\t}, n => new {\n\t\t\tx = n.x + 1\n\t\t});\n\t\tT(1, n => checked(new {\n\t\t\tx = n.x + 1\n\t\t}));\n\t\tT(1, n => (new {\n\t\t\tx = n.x + 1\n\t\t}));\n\t}\n}\n";
    assert_eq!(format_str(input, &options).formatted, input);
}

#[test]
fn multi_line_nested_object_initializers_are_not_formatted() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): like a collection
    // initializer, a multi-line `Data = { ... }` keeps its whitespace; a one-line one is
    // formatted.
    let cases = [
        ("class C\n{\n    void M()\n    {\n        var d = new Data\n        {\n            A = 1,\n            MoreData =\n          {\n              a = 1,\n                b = 2\n          },\n            Other = {\n              c = 3,\n                 d = 4\n                },\n              List = { 1,\n       2 },\n        };\n        X(Y(), new Data {\n            a = 1,\n            MoreData = {\n              a = 2,\n              More = {\n                    b = 3\n                }\n          }\n        });\n    }\n}\n", "class C\n{\n    void M()\n    {\n        var d = new Data\n        {\n            A = 1,\n            MoreData =\n          {\n              a = 1,\n                b = 2\n          },\n            Other = {\n              c = 3,\n                 d = 4\n                },\n            List = { 1,\n       2 },\n        };\n        X(Y(), new Data\n        {\n            a = 1,\n            MoreData = {\n              a = 2,\n              More = {\n                    b = 3\n                }\n          }\n        });\n    }\n}\n"),
        ("class C\n{\n    void M()\n    {\n        var d = new Data\n        {\n            One = {a=1,b=2},\n            More =\n          {\n              a=1 ,\n                b = F(1,2)\n          },\n            Nested = { Inner =\n                    { x = 1 } },\n            Lambda = {\n                  f = () => {\n                    return 1;\n                  },\n                   g = new List<int> { 1 }\n            },\n        };\n        d = new() { More = {\n               a = 1 } };\n    }\n}\n", "class C\n{\n    void M()\n    {\n        var d = new Data\n        {\n            One = { a = 1, b = 2 },\n            More =\n          {\n              a=1 ,\n                b = F(1,2)\n          },\n            Nested = { Inner =\n                    { x = 1 } },\n            Lambda = {\n                  f = () => {\n                    return 1;\n                  },\n                   g = new List<int> { 1 }\n            },\n        };\n        d = new()\n        {\n            More = {\n               a = 1 }\n        };\n    }\n}\n"),
    ];
    for (input, expected) in cases {
        assert_eq!(format_str(input, &test_options()).formatted, expected);
    }
}

#[test]
fn indentation_after_comments_and_unicode_whitespace_is_measured_like_roslyn() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): U+00A0 is indentation; after
    // a comment, indentation at the right column that suits the indent style is kept;
    // after plain whitespace U+00A0 takes no column.
    assert_eq!(format_str("class C\n{\n    /// <summary>a</summary>\n    void A() { }\n\n    void B() { }\n\n    // c\n    void D() { }\n\n    /// <summary>e</summary>\n  void E() { }\n    void F()\n    {\n        G(1,\n            2);\n    }\n}\n", &test_options()).formatted, "class C\n{\n    /// <summary>a</summary>\n    void A() { }\n\n    void B() { }\n\n    // c\n    void D() { }\n\n    /// <summary>e</summary>\n    void E() { }\n    void F()\n    {\n        G(1,\n 2);\n    }\n}\n");
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    options.indent_size = 4;
    options.tab_width = 4;
    assert_eq!(format_str("class C\n{\n\tvoid M()\n\t{\n\t\t// a\n        int a = 1;\n\t\t// b\n\t  int b = 1;\n\t\t// c\n\t \tint c = 1;\n#if X\n\t\tint d = 1;\n#endif\n\t\t// e\n\t    int e = 1;\n\t}\n}\n", &options).formatted, "class C\n{\n\tvoid M()\n\t{\n\t\t// a\n\t\tint a = 1;\n\t\t// b\n\t\tint b = 1;\n\t\t// c\n\t\tint c = 1;\n#if X\n\t\tint d = 1;\n#endif\n\t\t// e\n\t\tint e = 1;\n\t}\n}\n");
}

#[test]
fn comments_before_continuations_follow_roslyns_indentation_tree() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): the comment before `where`
    // is aligned in members 1, 3, 5 and 6 but kept in members 2 and 4, where Roslyn's
    // interval tree search returns an enclosing interval whose indentation is the
    // comment's own column (see `indentation_tree`).
    let source = "public class T\n{\n    public virtual Task G1(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                      // g1\n                  where o.OrderID == 10643\n                  select o);\n\n    public virtual Task G2(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                      // g2\n                  where o.OrderID == 10643\n                  select o);\n\n    public virtual Task G3(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                      // g3\n                  where o.OrderID == 10643\n                  select o);\n\n    public virtual Task G4(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                      // g4\n                  where o.OrderID == 10643\n                  select o);\n\n    public virtual Task G5(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                      // g5\n                  where o.OrderID == 10643\n                  select o);\n\n    public virtual Task G6(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                      // g6\n                  where o.OrderID == 10643\n                  select o);\n}\n";
    let expected = "public class T\n{\n    public virtual Task G1(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                  // g1\n                  where o.OrderID == 10643\n                  select o);\n\n    public virtual Task G2(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                      // g2\n                  where o.OrderID == 10643\n                  select o);\n\n    public virtual Task G3(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                  // g3\n                  where o.OrderID == 10643\n                  select o);\n\n    public virtual Task G4(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                      // g4\n                  where o.OrderID == 10643\n                  select o);\n\n    public virtual Task G5(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                  // g5\n                  where o.OrderID == 10643\n                  select o);\n\n    public virtual Task G6(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                  // g6\n                  where o.OrderID == 10643\n                  select o);\n}\n";
    assert_eq!(format_str(source, &test_options()).formatted, expected);
}

#[test]
fn local_functions_indexers_and_events_follow_the_methods_and_properties_brace_flags() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): Roslyn reads `methods` for local
    // functions and `properties` for indexers and events; `local_functions`, `indexers` and
    // `events` have no effect.
    let input = "class C {\n    void M() {\n        void L() {\n            F();\n        }\n    }\n    int this[int i] {\n        get => 1;\n    }\n    event A E {\n        add { }\n        remove { }\n    }\n}\n";
    let mut options = test_options();
    options.new_line_before_open_brace = csfmt_config::NewLineBeforeOpenBrace::parse("methods");
    assert_eq!(format_str(input, &options).formatted, "class C {\n    void M()\n    {\n        void L()\n        {\n            F();\n        }\n    }\n    int this[int i] {\n        get => 1;\n    }\n    event A E {\n        add { }\n        remove { }\n    }\n}\n");
    options.new_line_before_open_brace = csfmt_config::NewLineBeforeOpenBrace::parse("local_functions, indexers, events");
    assert_eq!(format_str(input, &options).formatted, input);
    options.new_line_before_open_brace = csfmt_config::NewLineBeforeOpenBrace::parse("properties");
    assert_eq!(format_str(input, &options).formatted, "class C {\n    void M() {\n        void L() {\n            F();\n        }\n    }\n    int this[int i]\n    {\n        get => 1;\n    }\n    event A E\n    {\n        add { }\n        remove { }\n    }\n}\n");
}

#[test]
fn byte_order_marks_inside_the_text_are_whitespace() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): like `SyntaxFacts.IsWhitespace`,
    // a second byte order mark at the start of the file or one starting a later line is
    // indentation, removed like any other.
    let result = format_str("\u{feff}\u{feff}using A;\n\u{feff}using B;\n", &test_options());
    assert_eq!(result.formatted, "\u{feff}using A;\nusing B;\n");
}

#[test]
fn trim_trailing_whitespace_is_ignored_like_dotnet_format() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401) and
    // `trim_trailing_whitespace = true`: the text of comments keeps its trailing whitespace.
    let input = "/* \n * License \n */\nclass C\n{\n    /// <summary>\n    /// Text. \n    /// </summary>\n    void M() { }   \n}\n";
    let mut options = test_options();
    options.trim_trailing_whitespace = true;
    assert_eq!(format_str(input, &options).formatted, "/* \n * License \n */\nclass C\n{\n    /// <summary>\n    /// Text. \n    /// </summary>\n    void M() { }\n}\n");
}

#[test]
fn single_line_preservation_follows_roslyns_suppress_operations() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401) for each combination of
    // `csharp_preserve_single_line_blocks` and `csharp_preserve_single_line_statements`
    // (see `wrapping`).
    let input = "using System;\nnamespace N { class E { } }\nclass C\n{\n    [A] int f;\n    [A] [B] int g = 1;\n    int P { get; set; } = 1;\n    int Q { get; private set; }\n    int R => 1;\n    public C() : base() { }\n    public C(int a) : this() { F(); }\n    ~C() { }\n    void M(int x) { if (x > 0) { F(); } else { G(); } }\n    void N2(int x) { switch (x) { case 1: F(); break; default: break; } }\n    void O(int x)\n    {\n        if (x > 0) F(); else G();\n        if (x > 0) { F(); } else if (x < 0) { G(); }\n        while (x > 0) { x--; }\n        for (;;) { break; }\n        foreach (var i in xs) { F(i); }\n        do { x--; } while (x > 0);\n        using (var d = D()) { F(); }\n        lock (o) { F(); }\n        try { F(); } catch (Exception e) { G(); } finally { H(); }\n        var a = new { A = 1, B = 2 };\n        var b = new List<int> { 1, 2 };\n        var c = new X { A = 1, B = { C = 2 } };\n        var d = new X() { A = 1 };\n        X e = new() { A = 1 };\n        var f = x switch { 1 => 2, _ => 3 };\n        var g = from i in xs where i > 0 select i;\n        Func<int, int> h = i => { return i; };\n        Action k = () => { };\n        F(delegate (int i) { G(); });\n        int[] l = { 1, 2 };\n        int[] m = [1, 2];\n        var n = x is { A: 1 };\n        var r = c with { A = 2 };\n        void Local() { F(); }\n        int Local2(int i) => i;\n        F(); G();\n        { F(); }\n        label: F();\n        checked { F(); }\n        unsafe { F(); }\n        F(() => { F(); }, () => { G(); });\n    }\n    void T([A] int a, [B] int b) { }\n    event Action Ev { add { } remove { } }\n    int this[int i] { get { return i; } set { } }\n    enum En { A, B }\n    record Rec(int A) { }\n    struct S { }\n    interface I { void M(); }\n}\n";
    let mut options = test_options();
    options.preserve_single_line_blocks = false;
    options.preserve_single_line_statements = false;
    assert_eq!(format_str(input, &options).formatted, "using System;\nnamespace N\n{\n    class E\n    {\n    }\n}\nclass C\n{\n    [A] int f;\n    [A][B] int g = 1;\n    int P { get; set; } = 1;\n    int Q\n    {\n        get; private set;\n    }\n    int R => 1;\n    public C() : base() { }\n    public C(int a) : this() { F(); }\n    ~C()\n    {\n    }\n    void M(int x)\n    {\n        if (x > 0)\n        {\n            F();\n        }\n        else\n        {\n            G();\n        }\n    }\n    void N2(int x)\n    {\n        switch (x)\n        {\n            case 1:\n                F();\n                break;\n            default:\n                break;\n        }\n    }\n    void O(int x)\n    {\n        if (x > 0)\n            F();\n        else\n            G();\n        if (x > 0)\n        {\n            F();\n        }\n        else if (x < 0)\n        {\n            G();\n        }\n        while (x > 0)\n        {\n            x--;\n        }\n        for (; ; )\n        {\n            break;\n        }\n        foreach (var i in xs)\n        {\n            F(i);\n        }\n        do\n        {\n            x--;\n        } while (x > 0);\n        using (var d = D())\n        {\n            F();\n        }\n        lock (o)\n        {\n            F();\n        }\n        try\n        {\n            F();\n        }\n        catch (Exception e) { G(); }\n        finally { H(); }\n        var a = new\n        {\n            A = 1,\n            B = 2\n        };\n        var b = new List<int> { 1, 2 };\n        var c = new X { A = 1, B = { C = 2 } };\n        var d = new X() { A = 1 };\n        X e = new()\n        {\n            A = 1\n        };\n        var f = x switch\n        {\n            1 => 2,\n            _ => 3\n        };\n        var g = from i in xs where i > 0 select i;\n        Func<int, int> h = i => { return i; };\n        Action k = () => { };\n        F(delegate (int i)\n        {\n            G();\n        });\n        int[] l = { 1, 2 };\n        int[] m = [1, 2];\n        var n = x is { A: 1 };\n        var r = c with\n        {\n            A = 2\n        };\n        void Local()\n        {\n            F();\n        }\n        int Local2(int i) => i;\n        F();\n        G();\n        {\n            F();\n        }\n    label:\n        F();\n        checked\n        {\n            F();\n        }\n        unsafe\n        {\n            F();\n        }\n        F(() => { F(); }, () => { G(); });\n    }\n    void T([A] int a, [B] int b)\n    {\n    }\n    event Action Ev { add { } remove { } }\n    int this[int i] { get { return i; } set { } }\n    enum En\n    {\n        A, B\n    }\n    record Rec(int A)\n    {\n    }\n    struct S\n    {\n    }\n    interface I\n    {\n        void M();\n    }\n}\n");
    let mut options = test_options();
    options.preserve_single_line_blocks = false;
    options.preserve_single_line_statements = true;
    assert_eq!(format_str(input, &options).formatted, "using System;\nnamespace N\n{\n    class E\n    {\n    }\n}\nclass C\n{\n    [A] int f;\n    [A][B] int g = 1;\n    int P { get; set; } = 1;\n    int Q\n    {\n        get; private set;\n    }\n    int R => 1;\n    public C() : base() { }\n    public C(int a) : this() { F(); }\n    ~C()\n    {\n    }\n    void M(int x)\n    {\n        if (x > 0) { F(); } else { G(); }\n    }\n    void N2(int x)\n    {\n        switch (x)\n        {\n            case 1: F(); break;\n            default: break;\n        }\n    }\n    void O(int x)\n    {\n        if (x > 0) F(); else G();\n        if (x > 0) { F(); } else if (x < 0) { G(); }\n        while (x > 0) { x--; }\n        for (; ; ) { break; }\n        foreach (var i in xs) { F(i); }\n        do { x--; } while (x > 0);\n        using (var d = D()) { F(); }\n        lock (o) { F(); }\n        try { F(); } catch (Exception e) { G(); } finally { H(); }\n        var a = new { A = 1, B = 2 };\n        var b = new List<int> { 1, 2 };\n        var c = new X { A = 1, B = { C = 2 } };\n        var d = new X() { A = 1 };\n        X e = new() { A = 1 };\n        var f = x switch { 1 => 2, _ => 3 };\n        var g = from i in xs where i > 0 select i;\n        Func<int, int> h = i => { return i; };\n        Action k = () => { };\n        F(delegate (int i) { G(); });\n        int[] l = { 1, 2 };\n        int[] m = [1, 2];\n        var n = x is { A: 1 };\n        var r = c with { A = 2 };\n        void Local() { F(); }\n        int Local2(int i) => i;\n        F(); G();\n        {\n            F();\n        }\n    label: F();\n        checked { F(); }\n        unsafe { F(); }\n        F(() => { F(); }, () => { G(); });\n    }\n    void T([A] int a, [B] int b)\n    {\n    }\n    event Action Ev { add { } remove { } }\n    int this[int i] { get { return i; } set { } }\n    enum En\n    {\n        A, B\n    }\n    record Rec(int A)\n    {\n    }\n    struct S\n    {\n    }\n    interface I\n    {\n        void M();\n    }\n}\n");
    let mut options = test_options();
    options.preserve_single_line_blocks = true;
    options.preserve_single_line_statements = false;
    assert_eq!(format_str(input, &options).formatted, "using System;\nnamespace N { class E { } }\nclass C\n{\n    [A] int f;\n    [A][B] int g = 1;\n    int P { get; set; } = 1;\n    int Q { get; private set; }\n    int R => 1;\n    public C() : base() { }\n    public C(int a) : this() { F(); }\n    ~C() { }\n    void M(int x) { if (x > 0) { F(); } else { G(); } }\n    void N2(int x) { switch (x) { case 1: F(); break; default: break; } }\n    void O(int x)\n    {\n        if (x > 0)\n            F();\n        else\n            G();\n        if (x > 0)\n        { F(); }\n        else if (x < 0)\n        { G(); }\n        while (x > 0)\n        { x--; }\n        for (; ; )\n        { break; }\n        foreach (var i in xs)\n        { F(i); }\n        do\n        { x--; } while (x > 0);\n        using (var d = D())\n        { F(); }\n        lock (o)\n        { F(); }\n        try\n        { F(); }\n        catch (Exception e) { G(); }\n        finally { H(); }\n        var a = new { A = 1, B = 2 };\n        var b = new List<int> { 1, 2 };\n        var c = new X { A = 1, B = { C = 2 } };\n        var d = new X() { A = 1 };\n        X e = new() { A = 1 };\n        var f = x switch { 1 => 2, _ => 3 };\n        var g = from i in xs where i > 0 select i;\n        Func<int, int> h = i => { return i; };\n        Action k = () => { };\n        F(delegate (int i)\n        { G(); });\n        int[] l = { 1, 2 };\n        int[] m = [1, 2];\n        var n = x is { A: 1 };\n        var r = c with { A = 2 };\n        void Local()\n        { F(); }\n        int Local2(int i) => i;\n        F();\n        G();\n        { F(); }\n    label:\n        F();\n        checked\n        { F(); }\n        unsafe\n        { F(); }\n        F(() => { F(); }, () => { G(); });\n    }\n    void T([A] int a, [B] int b) { }\n    event Action Ev { add { } remove { } }\n    int this[int i] { get { return i; } set { } }\n    enum En { A, B }\n    record Rec(int A) { }\n    struct S { }\n    interface I { void M(); }\n}\n");
}

/// Wraps statements in a method body for the pattern spacing tests.
fn in_method(body: &str) -> String {
    format!("class C\n{{\n    bool M(object v)\n    {{\n{body}    }}\n}}\n")
}

#[test]
fn pattern_operators_follow_binary_operator_spacing() {
    // Roslyn's `SpacingFormattingRule` spaces relational patterns and `and`/`or` like binary
    // operators; `is`, `and` and `or` keep one space under `none`, `not` always takes one.
    let input = in_method(
        "        switch (v) { case <3: break; }\n        _ = v is { A: <3 , B: not <4 };\n        _ = v is (1,<3);\n        return v is  not 3  or  ( >=5 );\n",
    );
    assert_ws(
        &input,
        &in_method(
            "        switch (v) { case < 3: break; }\n        _ = v is { A: < 3, B: not < 4 };\n        _ = v is (1, < 3);\n        return v is not 3 or (>= 5);\n",
        ),
        &test_options(),
    );
    let mut none = test_options();
    none.space_around_binary_operators = BinaryOperatorSpacing::None;
    assert_ws(
        &input,
        &in_method(
            "        switch (v) { case<3: break; }\n        _=v is { A:<3, B: not<4 };\n        _=v is (1,<3);\n        return v is not 3 or (>=5);\n",
        ),
        &none,
    );
    let mut ignore = test_options();
    ignore.space_around_binary_operators = BinaryOperatorSpacing::Ignore;
    ignore.space_between_parentheses = ParenthesesSpacing {
        expressions: true,
        ..ParenthesesSpacing::default()
    };
    assert_ws(
        &input,
        &in_method(
            "        switch (v) { case <3: break; }\n        _ = v is { A: <3, B: not <4 };\n        _ = v is (1,<3);\n        return v is not 3  or  ( >=5 );\n",
        ),
        &ignore,
    );
}

#[test]
fn positional_patterns_follow_method_call_spacing() {
    // `IsOpenParenInArgumentListOrPositionalPattern`: the `(` of a positional clause after a
    // type, and every positional `)`, use the method call options; its commas do not.
    let input = in_method(
        "        _ = v is ( 1 , 2 ) ;\n        _ = v is C( 1 , 2 ) x;\n        _ = v is ( ) ;\n        _ = v is C( ) ;\n        return v is var ( a , b );\n",
    );
    assert_ws(
        &input,
        &in_method(
            "        _ = v is (1, 2);\n        _ = v is C(1, 2) x;\n        _ = v is ();\n        _ = v is C();\n        return v is var (a, b);\n",
        ),
        &test_options(),
    );
    let mut spaced = test_options();
    spaced.space_before_comma = true;
    spaced.space_between_method_call_parameter_list_parentheses = true;
    spaced.space_between_method_call_empty_parameter_list_parentheses = true;
    spaced.space_between_method_call_name_and_open_parenthesis = true;
    assert_ws(
        &input,
        &in_method(
            "        _ = v is (1, 2 );\n        _ = v is C ( 1, 2 ) x;\n        _ = v is ( );\n        _ = v is C ( );\n        return v is var (a , b);\n",
        ),
        &spaced,
    );
}

#[test]
fn list_and_slice_patterns_follow_bracket_spacing() {
    let input = in_method(
        "        _ = v is[1,2,>=3];\n        _ = v is ([1,..var r],[ ]);\n        return v is [ .. ] and [ ..{ Length: > 0 } and var s ];\n",
    );
    assert_ws(
        &input,
        &in_method(
            "        _ = v is [1, 2, >= 3];\n        _ = v is ([1, .. var r], []);\n        return v is [..] and [.. { Length: > 0 } and var s];\n",
        ),
        &test_options(),
    );
    let mut spaced = test_options();
    spaced.space_between_square_brackets = true;
    spaced.space_between_empty_square_brackets = true;
    spaced.space_before_comma = true;
    assert_ws(
        &input,
        &in_method(
            "        _ = v is [ 1 , 2 , >= 3 ];\n        _ = v is ([ 1 , .. var r ], [ ]);\n        return v is [ .. ] and [ .. { Length: > 0 } and var s ];\n",
        ),
        &spaced,
    );
}

#[test]
fn spread_element_spans_a_whole_expression() {
    // `.. a ?? []` spreads `a ?? []` (a `SpreadElement`), and gets its space after `..`.
    let input = in_method(
        "        var x = [..a ?? [], ..b.Length > 1 ? b[1..] : []];\n        return x[..^1] is [];\n",
    );
    assert_ws(
        &input,
        &in_method(
            "        var x = [.. a ?? [], .. b.Length > 1 ? b[1..] : []];\n        return x[..^1] is [];\n",
        ),
        &test_options(),
    );
}

#[test]
fn null_conditional_question_split_from_its_dot_or_bracket_is_joined() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): Roslyn lexes `?` and `.` / `[`
    // as separate tokens, so `x ? . y` is a conditional access whose `?` and binding are written
    // without spaces, while `x ? .5 : 1` stays a conditional expression.
    let input = "class C\n{\n    void M()\n    {\n        x   ?   .   y   =   z  ;\n        a = x ? [0];\n        a = x ?.y?.z ?[1];\n        a = x ? .5 : 1;\n        a = x\n            ?\n            .y;\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        x?.y = z;\n        a = x?[0];\n        a = x?.y?.z?[1];\n        a = x ? .5 : 1;\n        a = x\n            ?\n            .y;\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn interface_parameter_list_is_spaced_like_a_primary_constructor() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): Roslyn parses a parameter list
    // after an interface name (an error, but still a ParameterList), and SpacingFormattingRule
    // spaces any parameter list `(` after an identifier by the method declaration options.
    let input = "interface R ( int X ) ;\ninterface I<T> ( T x ) { }\n";
    assert_ws(input, "interface R(int X);\ninterface I<T>(T x) { }\n", &test_options());
}

#[test]
fn interpolation_hole_keeps_the_commas_of_type_arguments_in_its_expression() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): Roslyn's parser reads the hole
    // expression, so the comma of `F<A,B>()` is not the alignment comma.
    let input = "class C\n{\n    void M()\n    {\n        var u = new Uri($\"exchange:{formatter.ExecuteActivity<A, B>()}\");\n        var v = $\"{F<A,B>( ),5:N2} {a<b,5} {x . M<A ,B>()}\";\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        var u = new Uri($\"exchange:{formatter.ExecuteActivity<A, B>()}\");\n        var v = $\"{F<A, B>(),5:N2} {a < b,5} {x.M<A, B>()}\";\n    }\n}\n";
    assert_eq!(format_str(input, &test_options()).formatted, expected);
}

#[test]
fn contextual_keyword_operand_of_a_cast_is_formatted_as_a_cast() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    let input = "class C\n{\n    void M()\n    {\n        byte result = unchecked((byte)and);\n        var e = c ? (string) group! : Ungrouped;\n        var q = from a in b where (a) select a;\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        byte result = unchecked((byte)and);\n        var e = c ? (string)group! : Ungrouped;\n        var q = from a in b where (a) select a;\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn cast_or_parenthesized_expression_follows_roslyn_scan_cast() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401), with
    // `csharp_space_after_cast = true` so that casts show. Roslyn's ScanCast: a predefined,
    // array, nullable, pointer or alias-qualified type is always a cast; after a generic or
    // tuple type, or a name that may be an expression, the next token decides (CanFollowCast):
    // `(x)--`, `(A<int>)-c` and `((int, int))-x` are not casts, `(A<int>)[1]` and `(A)[]` are.
    let input = r#"class C
{
    void M()
    {
        a = (List<int>)-x;
        a = (A<B>)+c;
        a = ((int, int))-x;
        a = (A<B>)++c;
        a = (x)^y;
        a = (x)--;
        a = (x)++;
        a = (A<int>)[1];
        a = (A)[];
        a = (A)[1];
        a = (A<B>)!c;
        a = (A)!c;
        a = (A)~c;
        a = (A)@"s";
        a = (A)$"s{1}";
        a = (A)throw e;
        a = (A)c switch { _ => 1 };
        a = (A)default;
        a = (A)ref c;
        a = (A)::c;
        a = (int*)p;
        a = (int**)p;
        a = (A*)p;
        a = (A?)p;
        a = (A[])p;
        a = (A.B)c;
        a = (A.B)-c;
        a = (global::A)-c;
        a = (global::A)c;
        a = (A<B>)c;
        a = (A<B>.C)c;
        a = (A<B>.C)-c;
        a = (A<int>)-c;
        a = (int)-c;
        a = (int[])-c;
        a = (A)await;
        a = (A)await c;
        a = (A)stackalloc int[1];
        a = (A)new C();
        a = (A)typeof(C);
        a = (A)(c);
        a = ((A, B))(c);
        a = ((A a, B b))c;
        a = (dynamic)c;
        a = (var)c;
        a = (nint)-c;
        a = (A)*p;
        a = (A)&p;
        a = (A)..c;
        f((x)--, (y)++);
        (x)++;
        (x.y)--;
        (x[0])--;
        b = (x)is int;
        b = (x)as int;
        b = (A<B>)?.c;
    }
}
"#;
    let expected = r#"class C
{
    void M()
    {
        a = (List<int>) - x;
        a = (A<B>) + c;
        a = ((int, int)) - x;
        a = (A<B>)++c;
        a = (x) ^ y;
        a = (x)--;
        a = (x)++;
        a = (A<int>) [1];
        a = (A) [];
        a = (A)[1];
        a = (A<B>) !c;
        a = (A) !c;
        a = (A) ~c;
        a = (A) @"s";
        a = (A) $"s{1}";
        a = (A) throw e;
        a = (A) c switch { _ => 1 };
        a = (A) default;
        a = (A) ref c;
        a = (A)::c;
        a = (int*) p;
        a = (int**) p;
        a = (A*) p;
        a = (A?) p;
        a = (A[]) p;
        a = (A.B) c;
        a = (A.B) - c;
        a = (global::A) -c;
        a = (global::A) c;
        a = (A<B>) c;
        a = (A<B>.C) c;
        a = (A<B>.C) - c;
        a = (A<int>) - c;
        a = (int) -c;
        a = (int[]) -c;
        a = (A) await;
        a = (A) await c;
        a = (A) stackalloc int[1];
        a = (A) new C();
        a = (A) typeof(C);
        a = (A) (c);
        a = ((A, B)) (c);
        a = ((A a, B b)) c;
        a = (dynamic) c;
        a = (var) c;
        a = (nint) - c;
        a = (A) * p;
        a = (A) & p;
        a = (A)..c;
        f((x)--, (y)++);
        (x)++;
        (x.y)--;
        (x[0])--;
        b = (x) is int;
        b = (x) as int;
        b = (A<B>)?.c;
    }
}
"#;
    let mut opts = test_options();
    opts.space_after_cast = true;
    assert_ws(input, expected, &opts);
    let expected_default = r#"class C
{
    void M()
    {
        a = (List<int>) - x;
        a = (A<B>) + c;
        a = ((int, int)) - x;
        a = (A<B>)++c;
        a = (x) ^ y;
        a = (x)--;
        a = (x)++;
        a = (A<int>)[1];
        a = (A)[];
        a = (A)[1];
        a = (A<B>)!c;
        a = (A)!c;
        a = (A)~c;
        a = (A)@"s";
        a = (A)$"s{1}";
        a = (A)throw e;
        a = (A)c switch { _ => 1 };
        a = (A)default;
        a = (A)ref c;
        a = (A)::c;
        a = (int*)p;
        a = (int**)p;
        a = (A*)p;
        a = (A?)p;
        a = (A[])p;
        a = (A.B)c;
        a = (A.B) - c;
        a = (global::A)-c;
        a = (global::A)c;
        a = (A<B>)c;
        a = (A<B>.C)c;
        a = (A<B>.C) - c;
        a = (A<int>) - c;
        a = (int)-c;
        a = (int[])-c;
        a = (A)await;
        a = (A)await c;
        a = (A)stackalloc int[1];
        a = (A)new C();
        a = (A)typeof(C);
        a = (A)(c);
        a = ((A, B))(c);
        a = ((A a, B b))c;
        a = (dynamic)c;
        a = (var)c;
        a = (nint) - c;
        a = (A) * p;
        a = (A) & p;
        a = (A)..c;
        f((x)--, (y)++);
        (x)++;
        (x.y)--;
        (x[0])--;
        b = (x) is int;
        b = (x) as int;
        b = (A<B>)?.c;
    }
}
"#;
    assert_ws(input, expected_default, &test_options());
}


#[test]
fn cast_to_a_generic_type_with_a_tuple_type_argument() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): the commas of a tuple type
    // argument do not make `(Flow<int, (A<int>, B), C>)` a tuple.
    let input = "class C\n{\n    void M()\n    {\n        var a = ((Flow<int, (IImmutableList<int>, Source<int, NotUsed>), NotUsed>)f).Run();\n    }\n}\n";
    assert_ws(input, input, &test_options());
}

#[test]
fn cast_in_a_pattern_follows_roslyn_scan_cast_for_patterns() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401), `csharp_space_after_cast = true`.
    // In a pattern, `+ - & * ..` after a predefined type are unary (`(long)..2`), but after a
    // generic type `-` is binary (`(A<int>) - c`).
    let input = r#"class C
{
    void M()
    {
        b = x is (int)-1;
        b = x is (A)-1;
        b = x is (A.B)c;
        b = x is (A) and B;
        b = x is (int)+1 or 2;
        b = x is (A<int>)c;
        b = x is (A<int>)-c;
        b = x switch { (int)-1 => 1, (A)c => 2, (A) when y => 3, (long)..2 => 4, _ => 0 };
        switch (x)
        {
            case (int)-1: break;
            case (A)c: break;
            case (A.B)C.D: break;
            case (A)!c: break;
        }
    }
}
"#;
    let expected = r#"class C
{
    void M()
    {
        b = x is (int) -1;
        b = x is (A) - 1;
        b = x is (A.B) c;
        b = x is (A) and B;
        b = x is (int) +1 or 2;
        b = x is (A<int>) c;
        b = x is (A<int>) - c;
        b = x switch { (int) -1 => 1, (A) c => 2, (A) when y => 3, (long) ..2 => 4, _ => 0 };
        switch (x)
        {
            case (int) -1: break;
            case (A) c: break;
            case (A.B) C.D: break;
            case (A) !c: break;
        }
    }
}
"#;
    let mut opts = test_options();
    opts.space_after_cast = true;
    assert_ws(input, expected, &opts);
}

#[test]
fn continuation_lines_of_an_attributed_member_move_with_its_attribute_line() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): AnchorIndentationFormattingRule
    // anchors a member on its first token, the `[` of its attributes. The parameter lines
    // move with that line, also when it moves otherwise than the header (`[A]` at column 2,
    // `internal` at 6), or stays where it is after a skipped `}` (a method after a type in a
    // namespace is moved into the type).
    let input = "class S\n{\n  [A]\n      internal void M(\n          int a,\n          int b)\n    {\n    }\n}\n";
    let expected = "class S\n{\n    [A]\n    internal void M(\n            int a,\n            int b)\n    {\n    }\n}\n";
    assert_ws(input, expected, &test_options());
    let input = "namespace N;\nclass S\n{\n}\n[A]\ninternal void M(\n    int a,\n    int b)\n{\n}\n\nclass T\n{\n}\n[A] internal void M(\n    int a,\n    int b)\n{\n}\nclass U\n{\n}\ninternal void M(\n    int a,\n    int b)\n{\n}\n";
    let expected = "namespace N;\n\nclass S\n{\n}\n[A]\n    internal void M(\n    int a,\n    int b)\n    {\n    }\n\nclass T\n{\n}\n[A]\n    internal void M(\n    int a,\n    int b)\n    {\n    }\nclass U\n{\n}\ninternal void M(\n    int a,\n    int b)\n    {\n    }\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn modifiers_starting_a_statement_make_a_local_declaration_or_function() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401), with spaces and tabs. Roslyn's
    // IsPossibleLocalDeclarationStatement takes a declaration modifier (`static`, `volatile`)
    // for a local declaration; after attribute lists, accessibility modifiers are local
    // modifiers too (ParseLocalDeclarationStatementModifiers), and `[B] internal` before
    // `sealed class` is a local declaration with a missing type, name and `;`.
    let mut tabs = test_options();
    tabs.indent_style = IndentStyle::Tab;
    for (input, expected) in [
        ("class S\n{\n    void M()\n    {\n            static readonly int y = 1;\n          volatile int z;\n        static int a = 1, b;\n        static int F() => 1;\n        static async Task G() { }\n        const int c = 1;\n        static\n        int d;\n        F();\n    }\n}\n", "class S\n{\n    void M()\n    {\n        static readonly int y = 1;\n        volatile int z;\n        static int a = 1, b;\n        static int F() => 1;\n        static async Task G() { }\n        const int c = 1;\n        static\n        int d;\n        F();\n    }\n}\n"),
        ("namespace N\n{\n    class S\n    {\n        void M()\n        {\n            [B]\n            internal int x = 1;\n            [B] public void F() { }\n            [B]\n               public void G()\n               {\n               }\n            static readonly int y = 1;\n            volatile int z;\n            const int w = 2;\n            F();\n        }\n        void M2()\n        {\n        [B]\n        internal\n        Foo();\n        }\n    }\n}\n", "namespace N\n{\n    class S\n    {\n        void M()\n        {\n            [B]\n            internal int x = 1;\n            [B] public void F() { }\n            [B]\n            public void G()\n            {\n            }\n            static readonly int y = 1;\n            volatile int z;\n            const int w = 2;\n            F();\n        }\n        void M2()\n        {\n            [B]\n            internal\n            Foo();\n        }\n    }\n}\n"),
        ("namespace N;\n\ninternal sealed class S\n{\n    private void F()\n    {\n    }\n}\n\n[A]\ninternal union InboxCommand(\n    InboxCommand.Accept,\n    InboxCommand.Resume)\n{\n    [B]\n    internal sealed class Accept(InboxMessage message)\n    {\n        public int X { get; } = message;\n    }\n}\n", "namespace N;\n\ninternal sealed class S\n{\n    private void F()\n    {\n    }\n}\n\n[A]\n    internal union InboxCommand(\n    InboxCommand.Accept,\n    InboxCommand.Resume)\n    {\n        [B]\n        internal sealed class Accept(InboxMessage message)\n{\n    public int X { get; } = message;\n}\n}\n"),
    ] {
        assert_ws(input, expected, &test_options());
    }
    let input = "class S\n{\n    void M()\n    {\n            static readonly int y = 1;\n          volatile int z;\n        static int a = 1, b;\n        static int F() => 1;\n        static async Task G() { }\n        const int c = 1;\n        static\n        int d;\n        F();\n    }\n}\n";
    assert_ws(input, "class S\n{\n\tvoid M()\n\t{\n\t\tstatic readonly int y = 1;\n\t\tvolatile int z;\n\t\tstatic int a = 1, b;\n\t\tstatic int F() => 1;\n\t\tstatic async Task G() { }\n\t\tconst int c = 1;\n\t\tstatic\n\t\tint d;\n\t\tF();\n\t}\n}\n", &tabs);
}

#[test]
fn closed_is_a_type_modifier() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): Roslyn reads C# 15's `closed`
    // as a modifier before a type declaration (`parseAsModifier`, like `file`); elsewhere it
    // stays an identifier.
    for (input, expected) in [
        ("namespace N;\n\npublic class Before\n{\n}\n\n[GenerateSerializer]\npublic closed record Sensor\n{\n    [Id(0)]\n    public string? Location { get; init; }\n}\n\n[GenerateSerializer, Case(2)]\npublic closed record Environmental : Sensor;\n\n[GenerateSerializer, CaseIds(0, 1, 2, 9)]\npublic union SensorUnion(Temperature, Humidity, Environmental, Contact);\n\n[GenerateSerializer]\npublic closed record RefHolder<T> where T : class;\n\npublic sealed class After\n{\n}\n", "namespace N;\n\npublic class Before\n{\n}\n\n[GenerateSerializer]\npublic closed record Sensor\n{\n    [Id(0)]\n    public string? Location { get; init; }\n}\n\n[GenerateSerializer, Case(2)]\npublic closed record Environmental : Sensor;\n\n[GenerateSerializer, CaseIds(0, 1, 2, 9)]\npublic union SensorUnion(Temperature, Humidity, Environmental, Contact);\n\n[GenerateSerializer]\npublic closed record RefHolder<T> where T : class;\n\npublic sealed class After\n{\n}\n"),
        ("namespace N\n{\n    public abstract closed class Shape\n    {\n        public closed record Inner(int X) : Shape;\n        private bool closed;\n        public bool Closed => closed;\n        void M()\n        {\n            var closed = true;\n            closed = false;\n            closed record x;\n            if (closed) { }\n        }\n    }\n    closed partial class P<T>where T:class{ }\n    internal closed record struct S(int A);\n    closed interface I { }\n    public closed class Q:Shape{}\n}\n", "namespace N\n{\n    public abstract closed class Shape\n    {\n        public closed record Inner(int X) : Shape;\n        private bool closed;\n        public bool Closed => closed;\n        void M()\n        {\n            var closed = true;\n            closed = false;\n            closed record x;\n            if (closed) { }\n        }\n    }\n    closed partial class P<T> where T : class { }\n    internal closed record struct S(int A);\n    closed interface I { }\n    public closed class Q : Shape { }\n}\n"),
    ] {
        assert_ws(input, expected, &test_options());
    }
}

#[test]
fn range_operator_joins_the_lines_of_its_operands() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): SpacingFormattingRule gives
    // the `..` of a range expression and each operand no space with `ForceSpaces`, across a
    // line break; not a spread element or a slice pattern, nor past a comment.
    for (input, expected) in [
        ("class C\n{\n    void M()\n    {\n        var b = r[\n            x..\n            y];\n        var c = r[x\n            ..y];\n        var d = x..\n            y;\n        var e = [..\n            y];\n        var f = x ..  y;\n        if (o is [1, ..\n            var z]) { }\n    }\n}\n", "class C\n{\n    void M()\n    {\n        var b = r[\n            x..y];\n        var c = r[x..y];\n        var d = x..y;\n        var e = [..\n            y];\n        var f = x..y;\n        if (o is [1, ..\n            var z]) { }\n    }\n}\n"),
        ("class C\n{\n    void M()\n    {\n        var b = r[..\n            y];\n        var c = r[x..\n            ];\n        var d = ..\n            y;\n        var e = x\n            ..;\n        var f = r[^1\n            ..^0];\n        var g = r[x.. // c\n            y];\n        var h = x  ..  y;\n    }\n}\n", "class C\n{\n    void M()\n    {\n        var b = r[..y];\n        var c = r[x..\n            ];\n        var d = ..y;\n        var e = x..;\n        var f = r[^1..^0];\n        var g = r[x.. // c\n            y];\n        var h = x..y;\n    }\n}\n"),
    ] {
        assert_ws(input, expected, &test_options());
    }
}

#[test]
fn close_paren_before_a_word_is_spaced_unless_it_ends_a_cast() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): only a cast's `)` takes
    // `csharp_space_after_cast`; after the `)` of a parameter list, an argument list or a
    // parenthesized expression a keyword or name gets the usual space (`) where`, `) select`,
    // `) is`, `) switch`).
    let input = "class C\n{\n    C(int a):base(a){}\n    C():this(1){}\n    void M<T>(T t)where T:class{}\n    public static implicit operator int(C c)=>1;\n    int this[int i]=>i;\n    void N()\n    {\n        try { } catch (E e)when (e != null) { }\n        if (a)return;\n        while (b)continue;\n        foreach (var x in y)F();\n        using (a)F();\n        lock (o)F();\n        var q = from x in y where (x)select x;\n        var r = (a)?.b;\n        var s = (a)?b:c;\n        var t = (IDictionary<string, object>)Wrapped;\n        var u = ((IDictionary<string, object>)Wrapped);\n        var v = (Func<int>)delegate { return 1; };\n        var w = (a, b)switch { _ => 1 };\n        var z = (a)with { };\n        F(x)(y);\n        var l = (int x)=>x;\n        var m = async (x)=>x;\n        var n = typeof(int)is object;\n        var o = nameof(x)+\"\";\n        var p = default(int)+1;\n        var k = checked(x)+1;\n        var j = new C()is object;\n        var g = sizeof(int)*2;\n        var h = (x)true;\n        var hh = (x)null;\n        var hhh = (x)\"s\";\n        var i4 = (x)1;\n        var i5 = (x)this;\n        var i6 = (x)new C();\n        var i7 = (x)default;\n        var i8 = (A.B)c.d;\n    }\n    event EventHandler E{add{}remove{}}\n}\n";
    let expected = "class C\n{\n    C(int a) : base(a) { }\n    C() : this(1) { }\n    void M<T>(T t) where T : class { }\n    public static implicit operator int(C c) => 1;\n    int this[int i] => i;\n    void N()\n    {\n        try { } catch (E e) when (e != null) { }\n        if (a) return;\n        while (b) continue;\n        foreach (var x in y) F();\n        using (a) F();\n        lock (o) F();\n        var q = from x in y where (x) select x;\n        var r = (a)?.b;\n        var s = (a) ? b : c;\n        var t = (IDictionary<string, object>)Wrapped;\n        var u = ((IDictionary<string, object>)Wrapped);\n        var v = (Func<int>)delegate { return 1; };\n        var w = (a, b) switch { _ => 1 };\n        var z = (a)with { }\n        ;\n        F(x)(y);\n        var l = (int x) => x;\n        var m = async (x) => x;\n        var n = typeof(int) is object;\n        var o = nameof(x) + \"\";\n        var p = default(int) + 1;\n        var k = checked(x) + 1;\n        var j = new C() is object;\n        var g = sizeof(int) * 2;\n        var h = (x)true;\n        var hh = (x)null;\n        var hhh = (x)\"s\";\n        var i4 = (x)1;\n        var i5 = (x)this;\n        var i6 = (x)new C();\n        var i7 = (x)default;\n        var i8 = (A.B)c.d;\n    }\n    event EventHandler E { add { } remove { } }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn missing_comma_in_argument_and_parameter_lists() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401), with spaces and tabs. Roslyn's
    // ParseCommaSeparatedSyntaxList reads a token that can start an argument
    // (IsPossibleArgumentExpression) or a parameter (IsPossibleParameter) after an element
    // as the next element after a missing `,`, and skips other tokens up to a `,`, an
    // element or a terminator (`)`, `;`, `{`, a member or statement keyword).
    let mut tabs = test_options();
    tabs.indent_style = IndentStyle::Tab;
    for (input, expected, expected_tabs) in [
        ("class C\n{\n    void M(int a int b, string c)\n    {\n        F(a b, c);\n        F(a\n          b,\n          c);\n        G(1 2 3);\n        var x = new[] { 1 2 };\n        H(x: 1 y: 2);\n        int[] arr = [1 2, 3];\n    }\n    void N(int a\n           int b)\n    {\n    }\n}\n", "class C\n{\n    void M(int a int b, string c)\n    {\n        F(a b, c);\n        F(a\n          b,\n          c);\n        G(1 2 3);\n        var x = new[] { 1 2 };\n        H(x: 1 y: 2);\n        int[] arr = [1 2, 3];\n    }\n    void N(int a\n           int b)\n    {\n    }\n}\n", "class C\n{\n\tvoid M(int a int b, string c)\n\t{\n\t\tF(a b, c);\n\t\tF(a\n\n\t\t  b,\n\t\t  c);\n\t\tG(1 2 3);\n\t\tvar x = new[] { 1 2 };\n\t\tH(x: 1 y: 2);\n\t\tint[] arr = [1 2, 3];\n\t}\n\tvoid N(int a\n\n\t\t   int b)\n\t{\n\t}\n}\n"),
        ("class C\n{\n    void M(int a\n    {\n        var x = 1;\n    }\n    void N() { }\n}\n", "class C\n{\n    void M(int a\n    {\n        var x = 1;\n    }\n    void N() { }\n}\n", "class C\n{\n\tvoid M(int a\n\n\t{\n\t\tvar x = 1;\n\t}\n\tvoid N() { }\n}\n"),
        ("class C\n{\n    void M(int a, + int b)\n    {\n        F(a, + );\n        G(a; b);\n        H(a ? b);\n    }\n}\n", "class C\n{\n    void M(int a, + int b)\n    {\n        F(a, + );\n        G(a; b);\n        H(a ? b);\n    }\n}\n", "class C\n{\n\tvoid M(int a, + int b)\n\t{\n\t\tF(a, + );\n\t\tG(a; b);\n\t\tH(a ? b);\n\t}\n}\n"),
        ("class C\n{\n    void M(int a = 1 int b = 2)\n    {\n        F(new { A = 1 } new { B = 2 });\n        F(x => x y => y);\n        F(out var a out var b);\n        F(a)\n        G();\n    }\n}\n", "class C\n{\n    void M(int a = 1 int b = 2)\n    {\n        F(new { A = 1 } new { B = 2 });\n        F(x => x y => y);\n        F(out var a out var b);\n        F(a)\n        G();\n    }\n}\n", "class C\n{\n\tvoid M(int a = 1 int b = 2)\n\t{\n\t\tF(new { A = 1 } new { B = 2 });\n\t\tF(x => x y => y);\n\t\tF(out var a out var b);\n\t\tF(a)\n\n\t\tG();\n\t}\n}\n"),
        ("class C\n{\n    void M()\n    {\n        F(a\n        if (x) { }\n        G(a b\n        return;\n    }\n    int P(int a { get; }\n    void Q(int a; int b) { }\n}\n", "class C\n{\n    void M()\n    {\n        F(a\n        if (x) { }\n        G(a b\n        return;\n    }\n    int P(int a { get; }\n    void Q(int a; int b) { }\n}\n", "class C\n{\n\tvoid M()\n\t{\n\t\tF(a\n\n\t\tif (x) { }\n\t\tG(a b\n\n\t\treturn;\n\t}\n\tint P(int a { get; }\n\tvoid Q(int a; int b) { }\n}\n"),
    ] {
        assert_ws(input, expected, &test_options());
        assert_ws(input, expected_tabs, &tabs);
    }
}

#[test]
fn switch_expression_arms_stay_at_the_brace_when_a_missing_brace_follows_a_missing_comma() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): Roslyn's switch arm loop leaves
    // the `}` missing only after a zero-width arm, so a `,` precedes it, missing when the
    // arms end at `)` or `]`; the arms then stay at the level of the `{` line, as after a real
    // `,`.
    for (input, expected) in [
        ("class C\n{\n    void M()\n    {\n        F(x switch\n        {\n            1 => 2);\n        G();\n    }\n}\n", "class C\n{\n    void M()\n    {\n        F(x switch\n        {\n        1 => 2);\n        G();\n    }\n}\n"),
        ("class C\n{\n    void M()\n    {\n        F(x switch\n        {\n            1 => 2,\n            3 => 4);\n        G();\n    }\n}\n", "class C\n{\n    void M()\n    {\n        F(x switch\n        {\n        1 => 2,\n        3 => 4);\n        G();\n    }\n}\n"),
        ("class C\n{\n    void M()\n    {\n        F(x switch\n        {\n            1 => 2\n            );\n        G();\n    }\n}\n", "class C\n{\n    void M()\n    {\n        F(x switch\n        {\n        1 => 2\n            );\n        G();\n    }\n}\n"),
        ("class C\n{\n    void M()\n    {\n        var q = r[x switch\n        {\n            1 => 2];\n        G();\n    }\n}\n", "class C\n{\n    void M()\n    {\n        var q = r[x switch\n        {\n        1 => 2];\n        G();\n    }\n}\n"),
        ("class C\n{\n    void M()\n    {\n        F(a, x switch\n            {\n                1 => 2,\n                _ => y switch\n                {\n                    3 => 4)), b);\n        G();\n    }\n}\n", "class C\n{\n    void M()\n    {\n        F(a, x switch\n        {\n        1 => 2,\n        _ => y switch\n        {\n        3 => 4)), b);\n        G();\n    }\n}\n"),
    ] {
        assert_ws(input, expected, &test_options());
    }
}

#[test]
fn continued_name_of_a_file_scoped_namespace_keeps_its_column() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): a file-scoped namespace is a
    // member declaration, anchored by AnchorIndentationFormattingRule, and no indent block
    // covers its name, so a line continuing the name keeps its place relative to `namespace`.
    let mut tabs = test_options();
    tabs.indent_style = IndentStyle::Tab;
    for (input, expected) in [
        ("namespace A.B.\n    recovery;\n\nclass C\n{\n    void M()\n    {\n        if (x is not ( { } record, var length)) { }\n        if (x is ( { } r, var l)) { }\n        if (x is ({ } r, var l)) { }\n        if (x is (  { } r, var l)) { }\n        if (x is ( 1, 2)) { }\n        if (x is ( var a, 2)) { }\n        if (x is (  [1], 2)) { }\n        if (x is ( (1, 2), 2)) { }\n    }\n}\n", "namespace A.B.\n\trecovery;\n\nclass C\n{\n\tvoid M()\n\t{\n\t\tif (x is not ({ } record, var length)) { }\n\t\tif (x is ({ } r, var l)) { }\n\t\tif (x is ({ } r, var l)) { }\n\t\tif (x is ({ } r, var l)) { }\n\t\tif (x is (1, 2)) { }\n\t\tif (x is (var a, 2)) { }\n\t\tif (x is ([1], 2)) { }\n\t\tif (x is ((1, 2), 2)) { }\n\t}\n}\n"),
        ("  namespace A\n    .B\n  .C;\n\nclass C { }\n", "namespace A\n  .B\n.C;\n\nclass C { }\n"),
    ] {
        assert_ws(input, expected, &tabs);
    }
}

#[test]
fn opening_bracket_of_a_multi_line_collection_expression_is_spaced() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): Roslyn keeps the inside of a
    // multi-line collection expression, but spaces its `[` from the token before (after a
    // cast, `=`, `(`, `??`), unlike the `{` of a multi-line initializer.
    let input = "class C\n{\n    void M()\n    {\n        var a =   [\n            1,\n        ];\n        F(  [\n            1,\n        ]);\n        var z = (char[]) [\n            'a',\n        ];\n        var q = x ??   [\n            'a',\n        ];\n        var n = new int[]   {\n            1,\n        };\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        var a = [\n            1,\n        ];\n        F([\n            1,\n        ]);\n        var z = (char[])[\n            'a',\n        ];\n        var q = x ?? [\n            'a',\n        ];\n        var n = new int[]   {\n            1,\n        };\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn if_on_the_line_after_else_is_indented_as_an_embedded_statement() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): only an `if` on the `else` line
    // continues an else-if chain; on the next line it is the else's embedded statement.
    let input = "class C\n{\n    int M()\n    {\n        if (a)\n        {\n            return 1;\n        }\n        else\n        if (b)\n        {\n            return 2;\n        }\n        else if (c)\n        {\n            return 3;\n        }\n        if (a)\n            return 1;\n        else // note\n        if (b)\n            return 2;\n#if !X\n        if (a)\n            return 1;\n        else\n#endif\n        if (b)\n            return 2;\n        return 0;\n    }\n}\n";
    let expected = "class C\n{\n    int M()\n    {\n        if (a)\n        {\n            return 1;\n        }\n        else\n            if (b)\n            {\n                return 2;\n            }\n            else if (c)\n            {\n                return 3;\n            }\n        if (a)\n            return 1;\n        else // note\n            if (b)\n                return 2;\n#if !X\n        if (a)\n            return 1;\n        else\n#endif\n            if (b)\n                return 2;\n        return 0;\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn active_else_branch_of_an_evaluated_if_directive_is_formatted_like_other_code() {
    // Verified with `dotnet format whitespace --folder` (no symbols defined): the `#if` branch
    // is disabled text and the `if` of the active `#else` branch is the else's embedded
    // statement, indented under it.
    let input = "class C\n{\n    void M()\n    {\n        if (a)\n        {\n            x = 1;\n        }\n        else /* c */\n#if NETSTANDARD2_0\n        {\n            minor = 5;\n        }\n#else\n        if (major == 2)\n        {\n            major = 3;\n        }\n#endif\n        if (b)\n#if X\n            F();\n#else\n        G();\n#endif\n        return;\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        if (a)\n        {\n            x = 1;\n        }\n        else /* c */\n#if NETSTANDARD2_0\n        {\n            minor = 5;\n        }\n#else\n            if (major == 2)\n            {\n                major = 3;\n            }\n#endif\n        if (b)\n#if X\n            F();\n#else\n            G();\n#endif\n        return;\n    }\n}\n";
    let mut options = test_options();
    options.preprocessor_symbols = Some(Vec::new());
    assert_eq!(format_str(input, &options).formatted, expected);
}

#[test]
fn attribute_lists_of_members_get_a_line_each_unless_on_one_line() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): Roslyn puts a line break after
    // the `]` of a member's, an accessor's or a global attribute list unless the member (with
    // that list) was on one line; parameter and enum member attributes stay.
    let input = r#"[assembly: A] [assembly: B]
namespace N
{
    enum E { [D] X, [D] [D] Y }
    class C
    {
        [A] [B]
        int x;
        [A] [B] int y;
        [A] [B] void M([A] [B] int p)
        {
        }
        int P
        {
            [A] [B] get
            {
                return 1;
            }
            [A] [B] set { }
        }
    }
}
"#;
    let expected = r#"[assembly: A]
[assembly: B]
namespace N
{
    enum E { [D] X, [D][D] Y }
    class C
    {
        [A]
        [B]
        int x;
        [A][B] int y;
        [A]
        [B]
        void M([A][B] int p)
        {
        }
        int P
        {
            [A]
            [B]
            get
            {
                return 1;
            }
            [A]
            [B]
            set { }
        }
    }
}
"#;
    assert_ws(input, expected, &test_options());
}

#[test]
fn switch_sections_and_arms_break_lines_like_roslyn_by_default() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401), default options: a section
    // written on one line stays (`case 3: case 4: return;` too), the next section moves to
    // its own line, a multi-line switch expression gets one arm per line, and an arm that
    // starts with a property pattern is indented like the others.
    let input = r#"class C
{
    void N(int x)
    {
        switch (x)
        {
            case 1: F(); break; case 2:
                break;
            case 3: case 4: return;
            case 5:
            case 6: F(); break;
        }
        switch (x) { case 1: break; case 2: break; }
        var a = x switch
        {
            1 => 2, 2 => 3,
            _ => 4
        };
        var b = x switch { 1 => 2, _ => 3 };
        _ = this switch
        {
{ P1: 1} => true,
(0, 1) => true, _ => false
        };
    }
}
"#;
    let expected = r#"class C
{
    void N(int x)
    {
        switch (x)
        {
            case 1: F(); break;
            case 2:
                break;
            case 3: case 4: return;
            case 5:
            case 6: F(); break;
        }
        switch (x) { case 1: break; case 2: break; }
        var a = x switch
        {
            1 => 2,
            2 => 3,
            _ => 4
        };
        var b = x switch { 1 => 2, _ => 3 };
        _ = this switch
        {
            { P1: 1 } => true,
            (0, 1) => true,
            _ => false
        };
    }
}
"#;
    assert_ws(input, expected, &test_options());
}

#[test]
fn else_line_breaks_follow_the_brace_owner_and_the_semicolon() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401). `; else` always breaks (unless
    // the `if` was on one line); with `csharp_new_line_before_else = false`, `} else` joins
    // only when the `}` closes the if's own block or a `switch` hanging off it. `else` and
    // `if` on separate lines indent the `if` like any embedded statement.
    let input = r#"class C
{
    void M(int x)
    {
        if (x > 1)
            for (int i = 0; i < 3; i++) {
                F();
            } else
            F();
        if (x > 2) {
            F();
        }
        else
            F();
        if (x > 3)
            switch (x) {
                case 1: break;
            } else
            F();
        if (x > 4)
            F();      else
            F();
        if (x > 5) F(); else F();
        if (x > 6) { }
        else
if (x > 7) { }
    }
}
"#;
    let expected = r#"class C {
    void M(int x) {
        if (x > 1)
            for (int i = 0; i < 3; i++) {
                F();
            }
        else
            F();
        if (x > 2) {
            F();
        } else
            F();
        if (x > 3)
            switch (x) {
                case 1: break;
            } else
            F();
        if (x > 4)
            F();
        else
            F();
        if (x > 5) F(); else F();
        if (x > 6) { } else
            if (x > 7) { }
    }
}
"#;
    let mut options = test_options();
    options.new_line_before_else = false;
    options.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    assert_ws(input, expected, &options);
}

#[test]
fn empty_statement_after_a_block_goes_on_its_own_line() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): `};` after a statement's block
    // puts the empty statement on the next line; `F(); ;` stays.
    let input = "class C\n{\n    void M()\n    {\n        for (int i = 0; i < 3; i++)\n        {\n            F();\n        };\n        F(); ;\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        for (int i = 0; i < 3; i++)\n        {\n            F();\n        }\n        ;\n        F(); ;\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn standalone_blocks_keep_their_line_with_all_brace_options_off() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): no
    // `csharp_new_line_before_open_brace` value governs a block nested in a block or at top
    // level, so its `{` keeps its own line.
    let input = "class C\n{\n    void M()\n    {\n        {\n        }\n        {\n        }\n    }\n}\n";
    let expected = "class C {\n    void M() {\n        {\n        }\n        {\n        }\n    }\n}\n";
    let mut options = test_options();
    options.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    assert_ws(input, expected, &options);
    assert_ws("{\n}\n{\n}\n", "{\n}\n{\n}\n", &options);
}

#[test]
fn one_line_braces_move_when_their_construct_spans_lines() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401), default options: a one-line
    // `with { }` whose expression spans lines gets its `{` on a new line; one inside a
    // one-line expression (or a `new` initializer) does not move.
    let input = "class C\n{\n    void M(C c)\n    {\n        var e = c\n            with { P = 1 };\n        var f = c with { P = 1 };\n        G(1,\n            c with { P = 1 });\n        G(1,\n            new C { P = 1 });\n    }\n}\n";
    let expected = "class C\n{\n    void M(C c)\n    {\n        var e = c\n            with\n        { P = 1 };\n        var f = c with { P = 1 };\n        G(1,\n            c with { P = 1 });\n        G(1,\n            new C { P = 1 });\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn designation_commas_in_patterns_follow_the_comma_options() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): Roslyn's `IsCommaWithCustomSpacing`
    // covers parenthesized variable designations, nested ones included, while the commas of
    // positional patterns keep TokenBasedFormattingRule's spacing.
    let input = "class C\n{\n    bool M(object v)\n    {\n        return v is var ( a , ( b , c ) ) && v is (1 , var (d , e)) && v is { P : var (f , g) };\n    }\n    int S(object o) => o switch { var (a , b) => 1, (1 , 2) => 2, _ => 3 };\n}\n";
    let mut options = test_options();
    options.space_before_comma = true;
    assert_ws(
        input,
        "class C\n{\n    bool M(object v)\n    {\n        return v is var (a , (b , c)) && v is (1, var (d , e)) && v is { P: var (f , g) };\n    }\n    int S(object o) => o switch { var (a , b) => 1, (1, 2) => 2, _ => 3 };\n}\n",
        &options,
    );
}

// =============================================================================
// Code with syntax errors: Roslyn's missing and skipped tokens
// =============================================================================

#[test]
fn gap_around_a_missing_token_is_left_as_written() {
    // Verified with Roslyn's formatter (SDK 10.0.401 assemblies): no space or line operation
    // applies next to a missing token, so `}` after `var x = 1` (missing `;`) keeps its
    // column, and so does the gap between `1` and `y` (`x = 1 y = 2;`).
    assert_ws(
        "class C\n{\n    void M()\n    {\n        var x = 1\n            }\n}\n",
        "class C\n{\n    void M()\n    {\n        var x = 1\n            }\n}\n",
        &test_options(),
    );
    assert_ws(
        "class C\n{\n    void M()\n    {\n        x  =  1    y  =  2;\n    }\n}\n",
        "class C\n{\n    void M()\n    {\n        x = 1    y = 2;\n    }\n}\n",
        &test_options(),
    );
}

#[test]
fn missing_embedded_statement_leaves_the_close_brace_to_the_block() {
    // Verified with Roslyn's formatter: `if (x)` and `while (true)` directly followed by `}`
    // get an expression statement of missing tokens; the `}` closes the method and keeps the
    // column it was written at.
    let input = "class C\n{\n    void M()\n    {\n        if (x)\n    }\n\n    void N()\n    {\n        while (true)\n          }\n}\n";
    assert_ws(input, input, &test_options());
}

#[test]
fn predefined_type_starts_a_local_declaration_whatever_follows_the_name() {
    // Verified with Roslyn's formatter: `int a b c;` is `int a` (missing `;`) then `b c;`,
    // and `long d` followed by `F();` on the next line is a declaration missing its `;`.
    assert_ws(
        "class C\n{\n    void M()\n    {\n        int   a      b   c;\n        long  d\n            F();\n    }\n}\n",
        "class C\n{\n    void M()\n    {\n        int a      b c;\n        long d\n            F();\n    }\n}\n",
        &test_options(),
    );
}

#[test]
fn lines_of_control_z_characters_are_blank_lines() {
    // Verified with Roslyn's formatter (SDK 10.0.401 assemblies): `U+001A` is C# whitespace
    // (`SyntaxFacts.IsWhitespace`), so lines holding only that are emptied like blank lines.
    assert_ws(
        "class C\n{\n  \u{1a}\n    int x;\n}\n\u{1a}\u{1a}\n",
        "class C\n{\n\n    int x;\n}\n\n",
        &test_options(),
    );
    assert_ws("\u{1a}\u{1a}\u{1a}", "", &test_options());
}

#[test]
fn tabs_in_a_kept_gap_on_one_line_become_spaces() {
    // Verified with Roslyn's formatter (SDK 10.0.401 assemblies): the gap around a missing
    // `;` keeps its width, but its tabs are expanded to spaces from the original column.
    assert_ws(
        "class C\n{\n    void M()\n    {\n        F() \tG();\n        a\t= \tb\tc;\n    }\n}\n",
        "class C\n{\n    void M()\n    {\n        F()     G();\n        a = b   c;\n    }\n}\n",
        &test_options(),
    );
}

#[test]
fn property_pattern_with_a_missing_close_brace_aligns_its_contents_with_the_brace_line() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401). With `}` missing, the indent
    // block of the contents and the alignment block relative to `{`'s line have the same
    // span, so Roslyn keeps only the alignment: the contents align with the first token of
    // `{`'s line (`{` itself on its own line, the statement when `{` ends a line).
    let options = test_options();
    assert_ws(
        "class C\n{\n    void M() {\n_ = this is (1, 2)\n{\n    M();\n}\n}\n}\n",
        "class C\n{\n    void M()\n    {\n        _ = this is (1, 2)\n        {\n        M();\n    }\n}\n}\n",
        &options,
    );
    // A `{` written at the end of the line moves to its own line (the pattern spans lines).
    assert_ws(
        "class C\n{\n    void M() {\nvar b = o is C {\n    P: 1,\n    Q: 2;\nM();\n}\n}\n",
        "class C\n{\n    void M()\n    {\n        var b = o is C\n        {\n        P: 1,\n        Q: 2;\n        M();\n    }\n}\n",
        &options,
    );
    // In a `case` label, the `}` is missing before the label's `:`.
    assert_ws(
        "class C\n{\n    void M() {\nswitch (o) {\ncase C\n{\n    P: 1:\nbreak;\n}\n}\n}\n",
        "class C\n{\n    void M()\n    {\n        switch (o)\n        {\n            case C\n            {\n            P: 1:\n                break;\n        }\n    }\n}\n",
        &options,
    );

    let mut kr = test_options();
    kr.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    assert_ws(
        "class C\n{\n    void M() {\n_ = this is (1, 2)\n{\n    M();\n}\n}\n}\n",
        "class C {\n    void M() {\n        _ = this is (1, 2) {\n        M();\n    }\n}\n}\n",
        &kr,
    );
    // A line continuing a subpattern still moves with the line of the `is` expression.
    assert_ws(
        "class C\n{\n    void M() {\nvar b = o is C\n{\n    P: 1,\n    Q:\n        2\n;\n}\n}\n",
        "class C {\n    void M() {\n        var b = o is C {\n        P: 1,\n        Q:\n                2\n;\n    }\n}\n",
        &kr,
    );
}

#[test]
fn property_pattern_subpatterns_without_a_name_are_indented_like_named_ones() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401).
    assert_ws(
        "class C\n{\n    void M() {\n_ = this is (1, 2)\n{\n    P: 1\n};\n_ = this is C\n{\n    M()\n};\n_ = this is C { M() };\n}\n}\n",
        "class C\n{\n    void M()\n    {\n        _ = this is (1, 2)\n        {\n            P: 1\n        };\n        _ = this is C\n        {\n            M()\n        };\n        _ = this is C { M() };\n    }\n}\n",
        &test_options(),
    );
}

#[test]
fn query_ending_in_a_missing_token_spans_the_line_break_after_it() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401). Roslyn ends a query body
    // without `select`/`group` with a missing `select` and identifier, and any query can end
    // with a missing token (`F(x` misses `)`). The missing token follows the trailing trivia
    // of the last real token, so it is on the next line: the query is multi-line and
    // `QueryExpressionFormattingRule` puts each clause on its own line, aligned with `from`.
    let wrap = |stmt: &str| format!("class C\n{{\n    void M()\n    {{\n        {stmt}\n    }}\n}}\n");
    let options = test_options();
    assert_ws(
        &wrap("var q = from x in xs where x > 0"),
        &wrap("var q = from x in xs\n                where x > 0"),
        &options,
    );
    assert_ws(
        &wrap("var q = from x in xs select F(x"),
        &wrap("var q = from x in xs\n                select F(x"),
        &options,
    );
    // On one line with the token after it, the query stays on one line, and the gap before
    // that token is the gap of the missing `select` (left as written).
    assert_ws(
        &wrap("var q = from x in xs where x > 0  ;"),
        &wrap("var q = from x in xs where x > 0  ;"),
        &options,
    );
    // A complete query before a missing `;` is not multi-line.
    assert_ws(
        &wrap("var q = from x in xs select x"),
        &wrap("var q = from x in xs select x"),
        &options,
    );
}

#[test]
fn top_level_name_before_a_literal_skips_the_tokens_after_it() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401). At the top level, Roslyn parses
    // `Foo 1 ...` as a local declaration of type `Foo` with a missing name and skips every
    // token up to the next `;` (or `,`, `}`, a type declaration...), even on later lines: the
    // skipped tokens are trivia that is left exactly as written.
    let options = test_options();
    assert_ws("Line  43  +  0x5;\nF( 1 );\n", "Line  43  +  0x5;\nF(1);\n", &options);
    assert_ws(
        "Foo  \"s\"   Bar\n    Baz( 1 );\n  Qux();\n",
        "Foo  \"s\"   Bar\n    Baz( 1 );\nQux();\n",
        &options,
    );
    assert_ws("Foo true\tx\n\tF( 1 );\n", "Foo true\tx\n\tF( 1 );\n", &options);
    assert_ws(
        "Foo 1\n        int x  =  2;\nF( 1 );\n",
        "Foo 1\n        int x  =  2;\nF(1);\n",
        &options,
    );
}

#[test]
fn const_field_without_a_name_outside_a_type_ends_before_the_brace() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401). Roslyn's
    // `ParseConstantFieldDeclaration` reads a field, never a property; at the top level or in a
    // namespace it skips nothing after the missing name, so the field ends there (missing name
    // and `;`), `{0}` is a block (`{ 0}`: the pairs next to its missing `;` are left as
    // written) and `= "{1}";` an assignment with a missing left operand.
    let options = test_options();
    assert_ws(
        "public const string {0} = \"{1}\"; // c\n",
        "public const string { 0} = \"{1}\"; // c\n",
        &options,
    );
    assert_ws(
        "public const string {0}  =  \"{1}\";\nF( 1 );\n",
        "public const string { 0}  = \"{1}\";\nF(1);\n",
        &options,
    );
    assert_ws(
        "namespace N;\npublic  const  string  {0}  ;\n  public const string {0} = F( 1 );\n",
        "namespace N;\n\npublic const string  {0}  ;\npublic const string { 0} = F(1);\n",
        &options,
    );
}

#[test]
fn top_level_local_declaration_without_a_name_skips_the_tokens_after_it() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401). A predefined type or `const`
    // starts a local declaration statement; at the top level, the tokens after its missing name
    // are skipped up to `;`, `,` or `}`, and left as written.
    let options = test_options();
    assert_ws(
        "string  {0}  ;\nF( 1 );\nconst string {0} = \"{1}\";\nconst int  5 ,x;\nint {a b}\n",
        "string  {0}  ;\nF(1);\nconst string {0} = \"{1}\";\nconst int  5 , x;\nint {a b}\n",
        &options,
    );
}

#[test]
fn assignment_before_a_brace_has_a_missing_right_operand() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401). `{` is no expression term: only a
    // named assignment of an object initializer reads it as an initializer. Elsewhere the right
    // operand is missing, the statement's `;` too, and `{ 1, 2}` is a block whose last pair
    // (next to the missing `;`) is left alone; the `;` after it is an empty statement.
    let options = test_options();
    assert_ws(
        "class C\n{\n    void M()\n    {\n        x = {1, 2};\n        y  +=  {3};\n        F( 1 );\n    }\n}\n",
        "class C\n{\n    void M()\n    {\n        x = { 1, 2}\n        ;\n        y +=  { 3}\n        ;\n        F(1);\n    }\n}\n",
        &options,
    );
    assert_ws(
        "public const int {1}={2};\n",
        "public const int { 1}={ 2}\n;\n",
        &options,
    );
    // In an object initializer, `A = {` is a nested initializer.
    assert_ws(
        "var c = new C { A = { 1,2 }, B = { X = 1, Y = { [0] = { 2 } } }, D = {E={}} };\n",
        "var c = new C { A = { 1, 2 }, B = { X = 1, Y = { [0] = { 2 } } }, D = { E = { } } };\n",
        &options,
    );
}

#[test]
fn lines_after_a_missing_argument_comma_move_with_their_anchor() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401). A `,` missing between two
    // arguments or parameters gets no operation, nor does the token after it, but no rule gives
    // either a line operation, so the anchor phase moves them: the `,` (first on its line when
    // the token before ends its line) gets the anchor's delta as indentation, and the next
    // token keeps its column plus that delta. When only whitespace separated them, the token's
    // new indentation comes with the line break the gap lacks: a blank line holding the `,`'s
    // indentation (none after a comment). A comment or column-0 token right after the `,`
    // follows its indentation. (dotnet format is not idempotent there: the second pass moves
    // what the first one left after the blank lines.)
    let mut options = test_options();
    options.indent_size = 8;
    assert_ws_twice(
        "class Build\n{\n    Target Push => _ => _\n        .Executes(() =>\n        {\n            DotNetNuGetPush(s => s   // A\n            NuGetPush(s => s         // B\n                    .SetSource(Source)\n                    .CombineWith(\n                        Out.Glob(\"*\"), (cs, v) => cs   // C\n                        Art.Glob(\"*\"), (cs, v) => cs   // D\n                            .SetTargetPath(v)),\n                degreeOfParallelism: 5);\n        });\n    void M(int a\n           int b,\n        int c\nint d)\n    {\n        F(a\n          b, c\n// x\n          d\ne);\n    }\n}\n",
        "class Build\n{\n        Target Push => _ => _\n            .Executes(() =>\n            {\n                    DotNetNuGetPush(s => s   // A\n\n                NuGetPush(s => s         // B\n                        .SetSource(Source)\n                        .CombineWith(\n                            Out.Glob(\"*\"), (cs, v) => cs   // C\n\n                            Art.Glob(\"*\"), (cs, v) => cs   // D\n                                .SetTargetPath(v)),\n                    degreeOfParallelism: 5);\n            });\n        void M(int a\n    \n               int b,\n            int c\n    int d)\n        {\n                F(a\n        \n                  b, c\n        // x\n                  d\n        e);\n        }\n}\n",
        "class Build\n{\n        Target Push => _ => _\n            .Executes(() =>\n            {\n                    DotNetNuGetPush(s => s   // A\n\n                NuGetPush(s => s         // B\n                        .SetSource(Source)\n                        .CombineWith(\n                            Out.Glob(\"*\"), (cs, v) => cs   // C\n\n                            Art.Glob(\"*\"), (cs, v) => cs   // D\n                                .SetTargetPath(v)),\n                    degreeOfParallelism: 5);\n            });\n        void M(int a\n\n\n               int b,\n            int c\n    int d)\n        {\n                F(a\n\n\n                  b, c\n        // x\n                  d\n        e);\n        }\n}\n",
        &options,
    );
    assert_ws_twice(
        "class C\n{\n    void M()\n    {\n        F(a\n// x\n          d,\n          c\n    // y\n          d,\n          c\n\n// z\n          d,\n          c\ne,\n          c\n            /* w */ d,\n          c\n\t    t);\n    }\n}\n",
        "class C\n{\n        void M()\n        {\n                F(a\n        // x\n                  d,\n                  c\n            // y\n                  d,\n                  c\n        \n// z\n                  d,\n                  c\n        e,\n                  c\n                    /* w */ d,\n                  c\n        \n                t);\n        }\n}\n",
        "class C\n{\n        void M()\n        {\n                F(a\n        // x\n                  d,\n                  c\n            // y\n                  d,\n                  c\n\n// z\n                  d,\n                  c\n        e,\n                  c\n                    /* w */ d,\n                  c\n\n\n                t);\n        }\n}\n",
        &options,
    );
    assert_ws_twice(
        "class C\n{\n    void M(int a /* p */\n           int b,\n        int c)\n    {\n        F(a  // q\n          b, c\n// x\n          d,\n          c   /* r */\ne,\n          c\n // y\n  g);\n        G(x\n            y);\n        H(\n            x\n        y);\n    }\n}\n",
        "class C\n{\n        void M(int a /* p */\n\n               int b,\n            int c)\n        {\n                F(a  // q\n\n                  b, c\n        // x\n                  d,\n                  c   /* r */\ne,\n                  c\n         // y\n          g);\n                G(x\n        \n                    y);\n                H(\n                    x\n        \n                y);\n        }\n}\n",
        "class C\n{\n        void M(int a /* p */\n\n               int b,\n            int c)\n        {\n                F(a  // q\n\n                  b, c\n        // x\n                  d,\n                  c   /* r */\ne,\n                  c\n         // y\n          g);\n                G(x\n\n\n                    y);\n                H(\n                    x\n\n\n                y);\n        }\n}\n",
        &options,
    );
    let mut tabs = test_options();
    tabs.indent_style = IndentStyle::Tab;
    tabs.indent_size = 2;
    assert_ws(
        "class Build\n{\n    Target Push => _ => _\n        .Executes(() =>\n        {\n            DotNetNuGetPush(s => s   // A\n            NuGetPush(s => s         // B\n                    .SetSource(Source)\n                    .CombineWith(\n                        Out.Glob(\"*\"), (cs, v) => cs   // C\n                        Art.Glob(\"*\"), (cs, v) => cs   // D\n                            .SetTargetPath(v)),\n                degreeOfParallelism: 5);\n        });\n    void M(int a\n           int b,\n        int c\nint d)\n    {\n        F(a\n          b, c\n// x\n          d\ne);\n    }\n}\n",
        "class Build\n{\n  Target Push => _ => _\n\t  .Executes(() =>\n\t  {\n\t\tDotNetNuGetPush(s => s   // A\n\n\t\t  NuGetPush(s => s         // B\n\t\t\t\t  .SetSource(Source)\n\t\t\t\t  .CombineWith(\n\t\t\t\t\t  Out.Glob(\"*\"), (cs, v) => cs   // C\n\n\t\t\t\t\t  Art.Glob(\"*\"), (cs, v) => cs   // D\n\t\t\t\t\t\t  .SetTargetPath(v)),\n\t\t\t  degreeOfParallelism: 5);\n\t  });\n  void M(int a\n\n\t\t int b,\n\t  int c\nint d)\n  {\n\tF(a\n\n\t  b, c\n// x\n\t  d\ne);\n  }\n}\n",
        &tabs,
    );
}

#[test]
fn modifiers_before_a_brace_start_a_property_with_a_missing_type() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401). After modifiers, Roslyn reads a
    // missing type and name before `{` and parses an accessor list: `{0}` keeps its skipped
    // `0` as written, `{Name}` holds an unknown accessor (`{ Name }`), and what follows the
    // `}` starts a new line.
    let options = test_options();
    assert_ws(
        "public {0} X;\ninternal static {Name} {get;set;}\nclass C\n{\n    public {0} X;\n    private {get; set;}\n    public {0} = 1;\n}\n",
        "public {0}\nX;\ninternal static { Name }\n{ get; set; }\nclass C\n{\n    public {0}\n    X;\n    private { get; set; }\n    public {0} = 1;\n}\n",
        &options,
    );
}

#[test]
fn unknown_accessor_names_are_accessors() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401). Roslyn's `ParseAccessorDeclaration`
    // keeps a name other than `get`/`set`/`init`/`add`/`remove` as an
    // `UnknownAccessorDeclaration`, with a body only when `{`, `=>` or `;` follows; it is spaced
    // like any accessor.
    let options = test_options();
    assert_ws(
        "class C\n{\n    public int P {Name}\n    public int Q {  get;Foo;set;  }\n    public int R { value => 1; }\n    public int S { Foo {return 1;} }\n    event E X {Add;remove;}\n}\n",
        "class C\n{\n    public int P { Name }\n    public int Q { get; Foo; set; }\n    public int R { value => 1; }\n    public int S { Foo { return 1; } }\n    event E X { Add; remove; }\n}\n",
        &options,
    );
}

#[test]
fn switch_expression_arms_continue_past_a_missing_comma() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401). Roslyn's switch expression
    // keeps reading arms until `}`: after `1 => 2,` the statement `F();` is an arm (`F()`, a
    // missing `=>` and expression, and the `;` taken as its `,`), indented like an arm, and
    // the method's `}` closes the switch expression.
    let options = test_options();
    assert_ws(
        "class C\n{\n    void M()\n    {\n        var s = x switch\n        {\n            1 => 2,\n        F();\n    }\n}\n",
        "class C\n{\n    void M()\n    {\n        var s = x switch\n        {\n            1 => 2,\n            F();\n    }\n}\n",
        &options,
    );
    // `;` between arms and `case 1:` (an errant `case` skipped, `:` read as `=>`) leave the
    // gaps around them as written.
    let semicolons = "class C\n{\n    int M(int x)\n    {\n        var s = x switch\n        {\n            1 => 2;\n            3 => 4;\n        };\n    }\n}\n";
    assert_ws(semicolons, semicolons, &options);
    let case = "class C\n{\n    int M(int x)\n    {\n        var s = x switch\n        {\n            case 1: 2,\n        };\n    }\n}\n";
    assert_ws(case, case, &options);
}

#[test]
fn binary_operator_without_left_operand_takes_a_missing_identifier() {
    // Verified with Roslyn's formatter (SDK 10.0.401 assemblies): in `x = > y`, ParseTerm
    // returns a missing identifier before `>`, so `=` and `>` keep their gap and `>` gets the
    // usual single space after it.
    assert_ws(
        "class C\n{\n    void M()\n    {\n        x =   >   y;\n    }\n}\n",
        "class C\n{\n    void M()\n    {\n        x =   > y;\n    }\n}\n",
        &test_options(),
    );
}

#[test]
fn text_around_a_skipped_token_is_left_as_written() {
    // Verified with Roslyn's formatter (SDK 10.0.401 assemblies): a token the parser steps
    // over becomes skipped-tokens trivia, and trivia holding skipped tokens is never changed:
    // the stray `)` keeps the spaces around it (trailing ones included) and `y` its column,
    // like the `]` inside the argument list.
    let input = "class C\n{\n    void M()\n    {\n        x = 1;   )   \n              y  =  2;\n        F(a,  ]   b);\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        x = 1;   )   \n              y = 2;\n        F(a,  ]   b);\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn token_in_place_of_a_name_is_skipped() {
    // Verified with Roslyn's formatter (SDK 10.0.401 assemblies): `10` where a parameter's
    // type is expected is skipped-tokens trivia, so the text around it is kept.
    assert_ws(
        "class A\n{\n    void M(  10  ,  int  a) { }\n}\n",
        "class A\n{\n    void M(  10  , int a) { }\n}\n",
        &test_options(),
    );
}

#[test]
fn member_type_without_a_name_is_an_incomplete_member() {
    // Verified with Roslyn's formatter (SDK 10.0.401 assemblies): `X . Y` is an incomplete
    // member (formatted as a qualified name), `=` is skipped, and `Z ( 1 );` a constructor
    // whose `1` is skipped.
    assert_ws(
        "class A\n{\n        X  .  Y   =   Z ( 1 );\n}\n",
        "class A\n{\n    X.Y   =   Z( 1 );\n}\n",
        &test_options(),
    );
}

#[test]
fn member_type_before_a_brace_is_a_property_without_a_name() {
    // Verified with Roslyn's formatter (SDK 10.0.401 assemblies): `public async Task {` is a
    // property with a missing name (not an incomplete member), formatted as a property.
    assert_ws(
        "class B\n{\n    public async Task {\n        get {\n            throw null;\n        }\n    }\n    public static B Create()\n    {\n        throw null;\n    }\n}\n",
        "class B\n{\n    public async Task\n    {\n        get\n        {\n            throw null;\n        }\n    }\n    public static B Create()\n    {\n        throw null;\n    }\n}\n",
        &test_options(),
    );
}

#[test]
fn member_access_without_a_name_ends_with_a_missing_identifier() {
    // Verified with Roslyn's formatter (SDK 10.0.401 assemblies): `a.` gets a missing
    // identifier, so the gap after the dot is left as written.
    assert_ws(
        "class C\n{\n    void M()\n    {\n        x  =  a.   ;\n        F(b.  ,  c);\n    }\n}\n",
        "class C\n{\n    void M()\n    {\n        x = a.   ;\n        F(b.  , c);\n    }\n}\n",
        &test_options(),
    );
}

#[test]
fn interpolation_holes_with_syntax_errors_are_formatted_around_them() {
    // Verified with Roslyn's formatter (SDK 10.0.401 assemblies): the expression of a hole
    // with a syntax error is formatted like any code; the whitespace before the hole's `}`
    // is kept when the expression ends with a missing (`x.`, `(a ...`) or skipped token.
    let input = "class C\n{\n    void M()\n    {\n        var a = $\"{ x. }\";\n        var b = $\"{ a +  }\";\n        var c = $\"{ F( a ,b }\";\n        var d = $\"{ (a+b) ) }\";\n        var e = $\"{ (a > 2?\"a\":\"b\"}\";\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        var a = $\"{x. }\";\n        var b = $\"{a +  }\";\n        var c = $\"{F(a, b }\";\n        var d = $\"{(a + b) ) }\";\n        var e = $\"{(a > 2 ? \"a\" : \"b\"}\";\n    }\n}\n";
    let res = format_str(input, &test_options());
    assert_eq!(res.formatted, expected);
    assert_eq!(format_str(expected, &test_options()).formatted, expected);
}

#[test]
fn switch_expression_arm_starting_with_property_pattern_is_indented_like_an_arm() {
    // Roslyn's `FormatSwitchExpression_ExpressionAnchoredToArm`, checked with `dotnet format
    // whitespace` (SDK 10.0.401): the `{` of an arm's property pattern is the arm's first
    // token and takes the arm indentation; `=>` keeps its place relative to it.
    let input = "class C\n{\n    void M() {\n_ = this switch\n{\n{ P1: 1} \n=> true,\n(0, 1)\n    => true,\n_\n        => false\n};\n\n}\n}";
    let expected = "class C\n{\n    void M()\n    {\n        _ = this switch\n        {\n            { P1: 1 }\n            => true,\n            (0, 1)\n                => true,\n            _\n                    => false\n        };\n\n    }\n}";
    assert_ws(input, expected, &test_options());
}

#[test]
fn query_after_a_unary_operator_cast_await_or_binary_operator_is_a_query() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401), also under indent_size = 2 with
    // csharp_indent_braces, tabs, and no spaces around binary operators. Roslyn's
    // `parseUnaryOrPrimaryExpression` checks `IsQueryExpression` at every precedence, so the
    // operand of `+`, `-`, `!`, a cast, `await` or a binary operator can be a query: its clauses
    // get the query spacing and align with its `from`.
    let options = test_options();
    assert_ws(
        "class C\n{\n    static object main =>\n       +from frk in fork(inner)\n        from key  in readKey\n          where  key>0\n        orderby key  descending\n        select   key;\n    async void M()\n    {\n        var a = -from x  in xs\n                 let y  =  x\n             select y;\n        if (!from x in xs\n        select x)\n        {\n        }\n        var c = (int)from x  in xs\n            join  y in ys on x equals  y\n                  select x;\n        var d = q +\n            from x  in xs\n            group x  by x into g\n            select g;\n        var e = await from x  in xs\n        select x;\n        var f = [.. from x  in xs\n                    select x];\n        var g = from x in xs select -from y  in x select y;\n        var h = x is null ? 1 : +from y  in ys select y;\n    }\n}\n",
        "class C\n{\n    static object main =>\n       +from frk in fork(inner)\n        from key in readKey\n        where key > 0\n        orderby key descending\n        select key;\n    async void M()\n    {\n        var a = -from x in xs\n                 let y = x\n                 select y;\n        if (!from x in xs\n             select x)\n        {\n        }\n        var c = (int)from x in xs\n                     join y in ys on x equals y\n                     select x;\n        var d = q +\n            from x in xs\n            group x by x into g\n            select g;\n        var e = await from x in xs\n                      select x;\n        var f = [.. from x  in xs\n                    select x];\n        var g = from x in xs select -from y in x select y;\n        var h = x is null ? 1 : +from y in ys select y;\n    }\n}\n",
        &options,
    );
}

#[test]
fn nested_query_in_from_clause_is_indented_past_from() {
    // Roslyn's `QueryExpression2`/`QueryExpression4`, checked with `dotnet format whitespace`
    // (SDK 10.0.401): `QueryExpressionFormattingRule` indents the expression of
    // `from x in <expr>` one level past `from`.
    let input = "class C\n{\n    int Method()\n    {\n        var q = from c in \n                        from b in cs\n                        select b\nselect c;\n        var r = \n            from c in \n                        from b in cs\n                        select b\n    select c;\n    }\n}\n";
    let expected = "class C\n{\n    int Method()\n    {\n        var q = from c in\n                    from b in cs\n                    select b\n                select c;\n        var r =\n            from c in\n                from b in cs\n                select b\n            select c;\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn from_clause_expression_other_than_a_query_keeps_its_line() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): `QueryExpressionFormattingRule`
    // gives `in` / expression a line operation only for a nested query
    // (`IsNestedQueryExpression`); another expression starting its own line (a parenthesized
    // query, a member access, a call) has none, so it keeps its column (anchored to the
    // clause) instead of being indented past `from`.
    let input = "class C\n{\n    void M()\n    {\n        var s =\n            from p in\n                      db.Parent\n            select p;\n        var s2 =\n            from p in\n          db.Parent\n            select p;\n        var s3 = from p in\n                db.Parent\n            select p;\n        var s4 = from p in\n     db.Parent\n                 select p;\n        var s5 =\n            from p in\n                from x in y\n                select x\n            select p;\n        var s6 =\n            from p in\n            from x in y\n            select x\n            select p;\n        Foo(from p in\n            db.Parent\n            select p);\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        var s =\n            from p in\n                      db.Parent\n            select p;\n        var s2 =\n            from p in\n          db.Parent\n            select p;\n        var s3 = from p in\n                db.Parent\n                 select p;\n        var s4 = from p in\n     db.Parent\n                 select p;\n        var s5 =\n            from p in\n                from x in y\n                select x\n            select p;\n        var s6 =\n            from p in\n                from x in y\n                select x\n            select p;\n        Foo(from p in\n            db.Parent\n            select p);\n    }\n}\n";
    assert_ws(input, expected, &test_options());
    let unchanged = "class C\n{\n    void M()\n    {\n        var q =\n            from p in\n            (\n                from p in db.Parent\n                select p\n            )\n            select p;\n        var r =\n            from p in\n            (\n                from p in db.Parent\n                select p\n            ).AsSubQuery()\n            select p;\n        var s =\n            from p in\n            db.Parent\n            select p;\n        var t =\n            from p in\n            Foo(\n                1)\n            select p;\n    }\n}\n";
    assert_ws(unchanged, unchanged, &test_options());
}

#[test]
fn nested_query_clauses_align_with_their_moved_from_in_ignored_declarations() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401), tabs and
    // `csharp_space_around_declaration_statements = ignore`: a nested query's `from` moves by
    // its own line operation, before its clauses take the column of `from` from their
    // alignment block, even in a declaration whose suppressed spacing stops anchor deltas.
    let mut opts = test_options();
    opts.indent_style = IndentStyle::Tab;
    opts.space_around_declaration_statements = DeclarationStatementSpacing::Ignore;
    let input = "class C\n{\n    static int[] F = (from r in\n        from o in xs\n        where o > 1\n        select o\n        where r > 1\n        select r).ToArray();\n    void M()\n    {\n        var result = from r in\n            from o in db.Order\n              where o.X\n            select o.Freight * 1000\n            where r > 100000\n            select r / 1000;\n        var q =\n            from r in\n                    from o in db.Order\n                    join p in ps on o equals p\n                    select o into g\n                    select g\n            let z = r\n            select r;\n        int x = 1, y = (from a in\n            from b in c\n            select b\n            select a).Count();\n        result = from r in\n            from o in db.Order\n            select o\n            select r;\n    }\n}\n";
    let expected = "class C\n{\n\tstatic int[] F = (from r in\n\t\t\t\t\t\t  from o in xs\n\t\t\t\t\t\t  where o > 1\n\t\t\t\t\t\t  select o\n\t\t\t\t\t  where r > 1\n\t\t\t\t\t  select r).ToArray();\n\tvoid M()\n\t{\n\t\tvar result = from r in\n\t\t\t\t\t\t from o in db.Order\n\t\t\t\t\t\t where o.X\n\t\t\t\t\t\t select o.Freight * 1000\n\t\t\t\t\t where r > 100000\n\t\t\t\t\t select r / 1000;\n\t\tvar q =\n\t\t\tfrom r in\n\t\t\t\tfrom o in db.Order\n\t\t\t\tjoin p in ps on o equals p\n\t\t\t\tselect o into g\n\t\t\t\tselect g\n\t\t\tlet z = r\n\t\t\tselect r;\n\t\tint x = 1, y = (from a in\n\t\t\t\t\t\t\tfrom b in c\n\t\t\t\t\t\t\tselect b\n\t\t\t\t\t\tselect a).Count();\n\t\tresult = from r in\n\t\t\t\t\t from o in db.Order\n\t\t\t\t\t select o\n\t\t\t\t select r;\n\t}\n}\n";
    assert_ws(input, expected, &opts);
}

#[test]
fn nested_queries_follow_their_moved_declaration_in_ignored_declarations() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): a nested query (`from r in\n
    // from o ...`) is indented from the column the outer `from` has once its declaration's
    // line has moved by its own line operation, also with
    // `csharp_space_around_declaration_statements = ignore` (which only stops anchor deltas).
    let input = "class C\n{\n    void M()\n    {\n  var result = from r in\n      from o in db.Order\n      select new { A = o\n        .X }\n         where r > 1\n      select new\n      {\n          A = r\n             .B,\n          C = (from x in y\n             select x).ToList()\n      };\n            var q =\n          from p in\n          (\n            from p in db.Parent\n            select p\n          )\n            select p;\n      Foo(from a in b\n          where Bar(a,\n              1)\n          select a);\n                x = from a in b\n            let z = new X\n            {\n                Y = a\n                   .Z\n            }\n            select z;\n    }\n}\n";
    let mut opts = test_options();
    opts.space_around_declaration_statements = DeclarationStatementSpacing::Ignore;
    let expected = "class C\n{\n    void M()\n    {\n        var result = from r in\n                         from o in db.Order\n                         select new\n                         {\n                             A = o\n        .X\n                         }\n                     where r > 1\n                     select new\n                     {\n                         A = r\n             .B,\n                         C = (from x in y\n                              select x).ToList()\n                     };\n        var q =\n          from p in\n          (\n            from p in db.Parent\n            select p\n          )\n          select p;\n        Foo(from a in b\n            where Bar(a,\n                1)\n            select a);\n        x = from a in b\n            let z = new X\n            {\n                Y = a\n                   .Z\n            }\n            select z;\n    }\n}\n";
    assert_ws(input, expected, &opts);
    let expected = "class C\n{\n    void M()\n    {\n        var result = from r in\n                         from o in db.Order\n                         select new\n                         {\n                             A = o\n                           .X\n                         }\n                     where r > 1\n                     select new\n                     {\n                         A = r\n                            .B,\n                         C = (from x in y\n                              select x).ToList()\n                     };\n        var q =\n      from p in\n      (\n        from p in db.Parent\n        select p\n      )\n      select p;\n        Foo(from a in b\n            where Bar(a,\n                1)\n            select a);\n        x = from a in b\n            let z = new X\n            {\n                Y = a\n                   .Z\n            }\n            select z;\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn query_clause_continuations_stay_in_ignored_declarations() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401) and
    // `csharp_space_around_declaration_statements = ignore`: a line continuing a query clause
    // has no line operation and only follows the clause's anchor, which
    // `ApplyAnchorIndentation` skips inside a declaration whose spacing is suppressed. Outside
    // declarations (assignments, arguments, `return`, a `for` header) it still moves.
    let mut opts = test_options();
    opts.space_around_declaration_statements = DeclarationStatementSpacing::Ignore;
    let input = "class C\n{\n    void M()\n    {\n        var query2 =\n            from a in authorTable\n            from b in a.Books.OfType<Novel>()\n        select\n            new Dictionary<string, string>{\n                    {\"D\", b.D},\n                    {b.N, b.N}\n                };\n        var query3 =\n            from a in authorTable\n        select\n            b.Foo;\n        var query4 =\n            from a in authorTable\n        where\n            b.Foo\n        select a;\n        var query5 =\n            from a in authorTable\n        where b\n            .Foo\n        select a;\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        var query2 =\n            from a in authorTable\n            from b in a.Books.OfType<Novel>()\n            select\n            new Dictionary<string, string>{\n                    {\"D\", b.D},\n                    {b.N, b.N}\n                };\n        var query3 =\n            from a in authorTable\n            select\n            b.Foo;\n        var query4 =\n            from a in authorTable\n            where\n            b.Foo\n            select a;\n        var query5 =\n            from a in authorTable\n            where b\n            .Foo\n            select a;\n    }\n}\n";
    assert_ws(input, expected, &opts);
    let input = "class C\n{\n    int[] F = from a in xs\n        where a\n            .Foo\n        select a;\n    void M()\n    {\n        x = from a in authorTable\n        where b\n            .Foo\n        select\n            new X {\n                A = 1\n            };\n        Foo(from a in authorTable\n        where b\n            .Foo\n        select a);\n        using var y = from a in authorTable\n        where b\n            .Foo\n        select a;\n        for (var z = from a in t\n        where b\n            .Foo\n        select a; ; ) { }\n        return from a in authorTable\n        where b\n            .Foo\n        select a;\n    }\n}\n";
    let expected = "class C\n{\n    int[] F = from a in xs\n              where a\n            .Foo\n              select a;\n    void M()\n    {\n        x = from a in authorTable\n            where b\n                .Foo\n            select\n                new X\n                {\n                    A = 1\n                };\n        Foo(from a in authorTable\n            where b\n                .Foo\n            select a);\n        using var y = from a in authorTable\n                      where b\n            .Foo\n                      select a;\n        for (var z = from a in t\n                     where b\n                         .Foo\n                     select a; ;) { }\n        return from a in authorTable\n               where b\n                   .Foo\n               select a;\n    }\n}\n";
    assert_ws(input, expected, &opts);
}

#[test]
fn initializer_item_continuations_follow_their_query_clause_anchor() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): the continuation lines of an
    // initializer or anonymous object member inside a query clause have no line operation;
    // they follow the innermost anchor, the query clause (`QueryExpressionFormattingRule`),
    // and move with the clause's line.
    let input = "class C\n{\n    void M()\n    {\n        var result = from c in db.Customer\n            select new\n            {\n                Customer = c,\n                HasNewOrder = db.Order\n                    .Where(o => o.OrderDate > 1)\n                    .Contains(c)\n            };\n        var r2 = from c in db.Customer\n            select new X\n            {\n                Customer = c,\n                HasNewOrder = db.Order\n                    .Where(o => o.OrderDate > 1)\n                    .Contains(c)\n            };\n        var r3 = from c in db.Customer\n            select new\n            {\n                HasNewOrder = db.Order\n                    .Where(o => o.OrderDate > 1)\n            };\n        var r4 = from c in db.Customer\n            where Foo(c,\n                1)\n            select new\n            {\n                HasNewOrder = Foo(1,\n                    2)\n            };\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        var result = from c in db.Customer\n                     select new\n                     {\n                         Customer = c,\n                         HasNewOrder = db.Order\n                             .Where(o => o.OrderDate > 1)\n                             .Contains(c)\n                     };\n        var r2 = from c in db.Customer\n                 select new X\n                 {\n                     Customer = c,\n                     HasNewOrder = db.Order\n                         .Where(o => o.OrderDate > 1)\n                         .Contains(c)\n                 };\n        var r3 = from c in db.Customer\n                 select new\n                 {\n                     HasNewOrder = db.Order\n                         .Where(o => o.OrderDate > 1)\n                 };\n        var r4 = from c in db.Customer\n                 where Foo(c,\n                     1)\n                 select new\n                 {\n                     HasNewOrder = Foo(1,\n                         2)\n                 };\n    }\n}\n";
    assert_ws(input, expected, &test_options());
    let input = "class C\n{\n    void M()\n    {\n        var a = from c in db.Customer\n            let x = new\n            {\n                A = c\n                    .Foo(),\n                B = Bar(1,\n                    2)\n            }\n            select x;\n        var b = from c in db.Customer select new\n            {\n                A = c\n                    .Foo()\n            };\n        var d = from c in db.Customer\n            group c by new\n            {\n                c.A,\n                B = c\n                    .B\n            } into g\n            select new\n            {\n                g.Key,\n                C = g.Select(x =>\n                    x.Y)\n                    .Count(),\n                D = new X\n                {\n                    E = 1\n                        + 2\n                }\n            };\n        Foo(from c in db.Customer\n            select new\n            {\n                A = c\n                    .Foo()\n            });\n        var e = from c in db.Customer\n            where c\n                    .Foo(new { A = 1,\n                        B = 2 })\n            select c;\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        var a = from c in db.Customer\n                let x = new\n                {\n                    A = c\n                        .Foo(),\n                    B = Bar(1,\n                        2)\n                }\n                select x;\n        var b = from c in db.Customer\n                select new\n                {\n                    A = c\n                    .Foo()\n                };\n        var d = from c in db.Customer\n                group c by new\n                {\n                    c.A,\n                    B = c\n                        .B\n                } into g\n                select new\n                {\n                    g.Key,\n                    C = g.Select(x =>\n                        x.Y)\n                        .Count(),\n                    D = new X\n                    {\n                        E = 1\n                            + 2\n                    }\n                };\n        Foo(from c in db.Customer\n            select new\n            {\n                A = c\n                    .Foo()\n            });\n        var e = from c in db.Customer\n                where c\n                        .Foo(new\n                        {\n                            A = 1,\n                            B = 2\n                        })\n                select c;\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn query_clause_continuation_keeps_the_shift_to_the_original_from_column() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): the arguments of `select` are
    // anchored to it while it sits at the original column of `from`; moving `from` with
    // its statement afterwards does not move them again.
    let input = "class C\n{\n    void M()\n    {\n            var s = F(G,\n                        from t in xs\n            select new X(a,\n            b,\n                  c)\n            );\n        var u = F(G,\n                        from t in xs\n            select new X(a,\n            b,\n                  c)\n            );\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        var s = F(G,\n                    from t in xs\n                    select new X(a,\n                        b,\n                              c)\n        );\n        var u = F(G,\n                        from t in xs\n                        select new X(a,\n                        b,\n                              c)\n            );\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn lambda_body_brace_on_its_own_line_keeps_its_column_left_of_the_statement() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401), like Roslyn's
    // `NewLineForOpenBracesDefault`: the `{` is only anchored to its statement.
    let input = "class C\n{\n    void M()\n    {\n        timer.Tick += delegate (object sender, EventArgs e)\n{\n            A();\n        };\n        timer.Tick += delegate (object sender, EventArgs e)\n\n{\n            A();\n        };\n        timer.Tick += delegate (object sender, EventArgs e)\n          {\n            A();\n        };\n        timer.Tick += (sender, e) =>\n{\n            A();\n        };\n        timer.Tick += (sender, e) =>\n\n{\n            A();\n        };\n        Func<int, int> ret = x =>\n\n         {\n                 return x + 1;\n             };\n        F(delegate (object sender, EventArgs e)\n{\n            A();\n        });\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        timer.Tick += delegate (object sender, EventArgs e)\n{\n    A();\n};\n        timer.Tick += delegate (object sender, EventArgs e)\n\n{\n    A();\n};\n        timer.Tick += delegate (object sender, EventArgs e)\n          {\n              A();\n          };\n        timer.Tick += (sender, e) =>\n{\n    A();\n};\n        timer.Tick += (sender, e) =>\n\n{\n    A();\n};\n        Func<int, int> ret = x =>\n\n         {\n             return x + 1;\n         };\n        F(delegate (object sender, EventArgs e)\n{\n    A();\n});\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn indent_block_contents_and_braces_follow_roslyns_brace_rules() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): `csharp_indent_block_contents
    // = false` only drops the indentation of blocks (types, namespaces and initializers keep
    // theirs) and `csharp_indent_braces` does not move the braces of a lambda body.
    let input = "namespace N\n{\nclass C\n{\n    int P { get; set; }\n    void M()\n    {\n        F(() =>\n            {\n                G();\n            });\n        F(() => {\n                G();\n            });\n        var x = new { A = 1,\n            B = 2 };\n    }\n}\n}\n";
    let mut options = test_options();
    options.indent_block_contents = false;
    assert_ws(input, "namespace N\n{\n    class C\n    {\n        int P { get; set; }\n        void M()\n        {\n        F(() =>\n            {\n            G();\n            });\n        F(() =>\n        {\n        G();\n        });\n        var x = new\n        {\n            A = 1,\n            B = 2\n        };\n        }\n    }\n}\n", &options);
    options.indent_braces = true;
    assert_ws(input, "namespace N\n    {\n    class C\n        {\n        int P { get; set; }\n        void M()\n            {\n        F(() =>\n            {\n            G();\n            });\n        F(() =>\n        {\n        G();\n        });\n        var x = new\n            {\n            A = 1,\n            B = 2\n            };\n            }\n        }\n    }\n", &options);
}

#[test]
fn tab_indentation_below_doc_comments_is_formatted_like_after_other_comments() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401) and `indent_style = tab`, like
    // Roslyn's `ShouldFormatDocCommentWithIndentSameAsTabSizeWithUseTabTrue`.
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    options.indent_size = 4;
    options.tab_width = 4;
    assert_ws("namespace N\n{\n\t/// <summary>\n\t/// x\n\t/// </summary>\n    class P\n\t{\n\t\t/// a\n\t    void A() { }\n\t\t/// b\n\t  \tvoid B() { }\n\t\t/// c\n\t\tvoid C() { }\n\t\t/// d\n  \t  \tvoid D() { }\n\t\t/// e\n\t   void E() { }\n\t}\n}\n", "namespace N\n{\n\t/// <summary>\n\t/// x\n\t/// </summary>\n\tclass P\n\t{\n\t\t/// a\n\t\tvoid A() { }\n\t\t/// b\n\t\tvoid B() { }\n\t\t/// c\n\t\tvoid C() { }\n\t\t/// d\n\t\tvoid D() { }\n\t\t/// e\n\t\tvoid E() { }\n\t}\n}\n", &options);
}

#[test]
fn unusable_whitespace_in_frozen_initializers_is_rewritten_like_roslyn() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401), like Roslyn's `FormattingNbsp`:
    // inside a multi-line collection initializer, indentation and gaps with tabs or U+00A0
    // are rewritten at the column Roslyn measures (a tab is `tab_width` columns, U+00A0
    // none; a tab between tokens reaches the next tab stop), plain spaces are kept.
    let mut options = test_options();
    assert_ws("class C\n{\n    List<C> list = new List<C>\n        {\n\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}new C(),\n    \u{a0}\u{a0}\u{a0}\u{a0}new C(),\n\u{a0}\u{a0}  new C(),\n            new\u{a0}C()\n        };\n    void M()\n    {\n\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}F();\n        G(1,\n\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}2);\n        var l = new List<C>\n        {\n\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}new C(),\n            new C()\n        };\n    }\n}\n", "class C\n{\n    List<C> list = new List<C>\n        {\nnew C(),\n    new C(),\n  new C(),\n            new C()\n        };\n    void M()\n    {\n        F();\n        G(1,\n2);\n        var l = new List<C>\n        {\nnew C(),\n            new C()\n        };\n    }\n}\n", &options);
    assert_ws("class C\n{\n    List<C> list = new List<C>\n        {\n            new\u{a0}\u{a0}C(),\n            F(\u{a0}1\u{a0}),\n            a\u{a0},\u{a0}b,\n            a \u{a0} + \t\u{a0}b,\n            new  C(),\n        };\n    void M()\n    {\n        var x\u{a0}=\u{a0}\u{a0}F(\u{a0}1);\n    }\n}\n", "class C\n{\n    List<C> list = new List<C>\n        {\n            new C(),\n            F( 1 ),\n            a , b,\n            a  +    b,\n            new  C(),\n        };\n    void M()\n    {\n        var x = F(1);\n    }\n}\n", &options);
    assert_ws("class C\n{\n    List<int> list = new List<int>\n        {\n\t\t1,\t2,\n  \t  3,   4,\n            5 ,\t\t6\n        };\n}\n", "class C\n{\n    List<int> list = new List<int>\n        {\n        1,  2,\n        3,   4,\n            5 ,     6\n        };\n}\n", &options);
    options.indent_style = IndentStyle::Tab;
    options.indent_size = 4;
    options.tab_width = 4;
    assert_ws("class C\n{\n    List<int> list = new List<int>\n        {\n\t\t1,\t2,\n  \t  3,   4,\n            5 ,\t\t6\n        };\n}\n", "class C\n{\n\tList<int> list = new List<int>\n\t\t{\n\t\t1,  2,\n\t\t3,   4,\n\t\t\t5 ,     6\n\t\t};\n}\n", &options);
}

#[test]
fn token_after_a_lambda_body_takes_the_indentation_of_its_indent_blocks() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): after the `}` of a lambda
    // body, `: () =>` gets a line operation and the indentation of the statement's block;
    // the next lambda's braces move with it.
    assert_ws("class C\n{\n    void M()\n    {\n        var r = F(x, noLease\n            ? async () =>\n            {\n                A();\n            }\n            : async () =>\n            {\n                B();\n            });\n        var s = noLease\n            ? () =>\n            {\n                A();\n            }\n            : () =>\n            {\n                B();\n            };\n        var t = noLease\n            ? 1\n            : 2;\n    }\n}\n", "class C\n{\n    void M()\n    {\n        var r = F(x, noLease\n            ? async () =>\n            {\n                A();\n            }\n        : async () =>\n        {\n            B();\n        });\n        var s = noLease\n            ? () =>\n            {\n                A();\n            }\n        : () =>\n        {\n            B();\n        };\n        var t = noLease\n            ? 1\n            : 2;\n    }\n}\n", &test_options());
}

#[test]
fn initializer_item_continuations_follow_the_enclosing_anchor() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): an initializer item is no
    // anchor for Roslyn, so the lines continuing it keep their place relative to the
    // enclosing lambda or statement, even when the item's own line moves.
    assert_ws("class C\n{\n    void M()\n    {\n        var result = json\n            .Select(t => new {\n                    t,\n                    lineBreak = t.ch\n                        ? 1\n                        : null\n                }\n            )\n            .Select(t => new {\n                    t,\n                    lineBreak = t.ch\n                        ? 1\n                        : null\n                });\n        services\n            .Configure(() => {\n                    var handler = 1;\n                    return handler;\n                }\n            );\n        var x = new {\n                t,\n                lineBreak = t.ch\n                    ? 1\n                    : null\n            };\n    }\n}\n", "class C\n{\n    void M()\n    {\n        var result = json\n            .Select(t => new\n            {\n                t,\n                lineBreak = t.ch\n                        ? 1\n                        : null\n            }\n            )\n            .Select(t => new\n            {\n                t,\n                lineBreak = t.ch\n                        ? 1\n                        : null\n            });\n        services\n            .Configure(() =>\n            {\n                var handler = 1;\n                return handler;\n            }\n            );\n        var x = new\n        {\n            t,\n            lineBreak = t.ch\n                    ? 1\n                    : null\n        };\n    }\n}\n", &test_options());
    assert_ws("class C\n{\n    void M()\n    {\n        var x = new X {\n                A = t.ch\n                    ? 1\n                    : null,\n                B = 2\n            };\n        var y = new X\n        {\n                A = t.ch\n                    ? 1\n                    : null,\n        B = 2\n                    + 3\n            };\n        var z = new\n        {\n                A = t.ch\n                    ? 1\n                    : null,\n        B = 2\n                    + 3\n            };\n        F(new X {\n                A = t.ch\n                    ? 1\n                    : null,\n                B = 2\n            });\n    }\n}\n", "class C\n{\n    void M()\n    {\n        var x = new X\n        {\n            A = t.ch\n                    ? 1\n                    : null,\n            B = 2\n        };\n        var y = new X\n        {\n            A = t.ch\n                    ? 1\n                    : null,\n            B = 2\n                    + 3\n        };\n        var z = new\n        {\n            A = t.ch\n                    ? 1\n                    : null,\n            B = 2\n                    + 3\n        };\n        F(new X\n        {\n            A = t.ch\n                    ? 1\n                    : null,\n            B = 2\n        });\n    }\n}\n", &test_options());
}

#[test]
fn close_brace_of_k_and_r_lambda_and_initializer_aligns_with_its_base_line() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401) and
    // `csharp_new_line_before_open_brace = none`: `}` aligns with the first token on the
    // line of the lambda body's `{`, or of the `new` (first token) of the object creation,
    // anonymous object or `with` expression.
    let mut options = test_options();
    options.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    assert_ws("class C\n{\n    void M()\n    {\n        var result = json\n            .Select(t => new {\n                    t,\n                    lineBreak = 1\n                }\n            )\n            .Select(t => new X {\n                    t = 1\n                }\n            )\n            .Select(t => new {\n                    t,\n                    lineBreak = 1\n                });\n        services\n            .Configure(() => {\n                    var handler = 1;\n                    return handler;\n                }\n            );\n        var x = new {\n                t,\n                lineBreak = 1\n            };\n        F(x,\n            new {\n                    t,\n                    lineBreak = 1\n                });\n        var d = new D(a,\n            b) {\n            A = 1,\n            };\n        var e = d with {\n                A = 2\n                };\n    }\n}\n", "class C {\n    void M() {\n        var result = json\n            .Select(t => new {\n                t,\n                lineBreak = 1\n            }\n            )\n            .Select(t => new X {\n                t = 1\n            }\n            )\n            .Select(t => new {\n                t,\n                lineBreak = 1\n            });\n        services\n            .Configure(() => {\n                var handler = 1;\n                return handler;\n            }\n            );\n        var x = new {\n            t,\n            lineBreak = 1\n        };\n        F(x,\n            new {\n                t,\n                lineBreak = 1\n            });\n        var d = new D(a,\n            b) {\n            A = 1,\n        };\n        var e = d with {\n            A = 2\n        };\n    }\n}\n", &options);
}

#[test]
fn braces_of_frozen_array_and_collection_initializers_shift_like_roslyn() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): the braces of a multi-line
    // array initializer on their own lines move with the line of `new`; those of a
    // collection initializer only when that line is an anchored continuation (an
    // argument), not a statement or an initializer item. The contents stay.
    assert_ws("class C\n{\n    void M()\n    {\n            F(\n                values: new object[,]\n                {\n                    { 1, 2 }\n                });\n            F(\n                values: new[]\n                {\n                    1\n                },\n                b: new List<int>\n                {\n                    1\n                },\n                c: new X\n                {\n                    A = 1,\n                },\n                d: new int[]\n                    {\n                        1\n                    });\n            var x = new int[]\n                {\n                    1\n                };\n            var y =\n                new int[]\n                {\n                    1\n                };\n            var x2 = new int[]\n            {\n                    1\n            };\n            var z2 = new List<int>\n                {\n                    1\n                };\n            F(new int[]\n            {\n                    1\n            });\n            F(1,\n                new int[]\n                {\n                    1\n                });\n            var source = new Source\n                {\n                    Values = new Dictionary<string, int>\n                        {\n                            {\"Key1\", 5},\n                        }\n                };\n    }\n}\n", "class C\n{\n    void M()\n    {\n        F(\n            values: new object[,]\n            {\n                    { 1, 2 }\n            });\n        F(\n            values: new[]\n            {\n                    1\n            },\n            b: new List<int>\n            {\n                    1\n            },\n            c: new X\n            {\n                A = 1,\n            },\n            d: new int[]\n                {\n                        1\n                });\n        var x = new int[]\n            {\n                    1\n            };\n        var y =\n            new int[]\n            {\n                    1\n            };\n        var x2 = new int[]\n        {\n                    1\n        };\n        var z2 = new List<int>\n                {\n                    1\n                };\n        F(new int[]\n        {\n                    1\n        });\n        F(1,\n            new int[]\n            {\n                    1\n            });\n        var source = new Source\n        {\n            Values = new Dictionary<string, int>\n                        {\n                            {\"Key1\", 5},\n                        }\n        };\n    }\n}\n", &test_options());
}

#[test]
fn continuations_in_a_lambda_body_on_an_argument_line_keep_roslyns_first_shift() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): a statement in the body of a
    // lambda that starts on an argument line is first indented from that line's original
    // place; its continuation lines are anchored to it then and keep that shift (unless it
    // is zero) when the argument line moves afterwards.
    assert_ws("class C\n{\n    void M()\n    {\n            builder.CreateTable(\n                name: \"CartItems\",\n                constraints: table =>\n                {\n                    table.ForeignKey(\n                        name: \"FK\",\n                        column: x => x.CartId);\n                });\n            services\n                .Configure(() => {\n                        G(1,\n                          2);\n                    });\n        Run(\n                x =>\n                {\n                    G(1,\n                      2);\n                });\n    }\n}\n", "class C\n{\n    void M()\n    {\n        builder.CreateTable(\n            name: \"CartItems\",\n            constraints: table =>\n            {\n                table.ForeignKey(\n                    name: \"FK\",\n                    column: x => x.CartId);\n            });\n        services\n            .Configure(() =>\n            {\n                G(1,\n                      2);\n            });\n        Run(\n                x =>\n                {\n                    G(1,\n                      2);\n                });\n    }\n}\n", &test_options());
    assert_ws("class C\n{\n    void M()\n    {\n            var s = F(G,\n                        from t in xs\n                        select new X(a,\n                        b,\n                              c)\n            );\n            var v = F(G,\n                    from t in xs\n                    where t\n                        && u\n                    select t);\n    }\n}\n", "class C\n{\n    void M()\n    {\n        var s = F(G,\n                    from t in xs\n                    select new X(a,\n                    b,\n                          c)\n        );\n        var v = F(G,\n                from t in xs\n                where t\n                    && u\n                select t);\n    }\n}\n", &test_options());
    let mut options = test_options();
    options.indent_size = 2;
    assert_ws("class C\n{\n    void M()\n    {\n            builder.CreateTable(\n                name: \"CartItems\",\n                constraints: table =>\n                {\n                    table.ForeignKey(\n                        name: \"FK\",\n                        column: x => x.CartId);\n                });\n            services\n                .Configure(() => {\n                        G(1,\n                          2);\n                    });\n        Run(\n                x =>\n                {\n                    G(1,\n                      2);\n                });\n    }\n}\n", "class C\n{\n  void M()\n  {\n    builder.CreateTable(\n        name: \"CartItems\",\n        constraints: table =>\n        {\n          table.ForeignKey(\n                      name: \"FK\",\n                      column: x => x.CartId);\n        });\n    services\n        .Configure(() =>\n        {\n          G(1,\n                    2);\n        });\n    Run(\n            x =>\n            {\n              G(1,\n                    2);\n            });\n  }\n}\n", &options);
    assert_ws("class C\n{\n    void M()\n    {\n            builder.CreateTable(\n                name: \"CartItems\",\n                constraints: table =>\n                {\n                    table.ForeignKey(\n                        name: \"FK\");\n                });\n            builder.CreateTable(\n                name: \"CartItems\",\n                columns: table => new\n                {\n                    Id = 1\n                },\n                constraints: table =>\n                {\n                    table.ForeignKey(\n                        name: \"FK\");\n                });\n            builder.CreateTable(\n                columns: new\n                {\n                    Id = 1\n                },\n                constraints: table =>\n                {\n                    table.ForeignKey(\n                        name: \"FK\");\n                });\n            builder.CreateTable(\n                columns: F(() =>\n                {\n                    Id = 1;\n                }),\n                constraints: table =>\n                {\n                    table.ForeignKey(\n                        name: \"FK\");\n                });\n    }\n}\n", "class C\n{\n  void M()\n  {\n    builder.CreateTable(\n        name: \"CartItems\",\n        constraints: table =>\n        {\n          table.ForeignKey(\n                      name: \"FK\");\n        });\n    builder.CreateTable(\n        name: \"CartItems\",\n        columns: table => new\n        {\n          Id = 1\n        },\n        constraints: table =>\n        {\n          table.ForeignKey(\n                      name: \"FK\");\n        });\n    builder.CreateTable(\n        columns: new\n        {\n          Id = 1\n        },\n        constraints: table =>\n        {\n          table.ForeignKey(\n                      name: \"FK\");\n        });\n    builder.CreateTable(\n        columns: F(() =>\n        {\n          Id = 1;\n        }),\n        constraints: table =>\n        {\n          table.ForeignKey(\n                      name: \"FK\");\n        });\n  }\n}\n", &options);
}

#[test]
fn an_outer_lambda_body_shifts_nested_lambda_bodies_before_their_own_lines_do() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401), twice where it is not
    // idempotent. Roslyn indents a lambda body from the original place of the line of its
    // `{` when that line is left to its anchor (a continuation, or a `{` already on its own
    // line), then its last pass moves the relative indent blocks in the order they start:
    // the outermost lambda whose line its anchor moved shifts the whole body, nested lambda
    // bodies included, and the lines it moves are not moved again by the inner lambdas.
    let mut fluent = test_options();
    fluent.indent_style = IndentStyle::Tab;
    fluent.tab_width = 2;
    fluent.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    assert_ws_twice(
        "class C\n{\n\tvoid M()\n\t{\n\t\tv.RuleSet(\"x\", () =>\n\t\t{\n\n\t\t\tv.RuleFor(x => x.S).NotNull()\n\t\t\t\t.DependentRules(() =>\n\t\t\t\t{\n\t\t\t\t\tv.RuleFor(x => x.F).NotNull()\n\t\t\t\t\t\t.DependentRules(() =>\n\t\t\t\t\t\t{\n\t\t\t\t\t\t\tv.RuleFor(x => x.A).NotNull();\n\t\t\t\t\t\t});\n\t\t\t\t});\n\t\t});\n\t}\n}\n",
        "class C {\n\t\tvoid M() {\n\t\t\t\tv.RuleSet(\"x\", () => {\n\n\t\t\t\t\t\tv.RuleFor(x => x.S).NotNull()\n\t\t\t\t\t\t\t.DependentRules(() => {\n\t\t\t\t\t\t\t\t\tv.RuleFor(x => x.F).NotNull()\n\t\t\t\t\t\t\t.DependentRules(() => {\n\t\t\t\t\t\t\t\t\t\t\tv.RuleFor(x => x.A).NotNull();\n\t\t\t\t\t\t\t\t\t});\n\t\t\t\t\t\t\t});\n\t\t\t\t});\n\t\t}\n}\n",
        "class C {\n\t\tvoid M() {\n\t\t\t\tv.RuleSet(\"x\", () => {\n\n\t\t\t\t\t\tv.RuleFor(x => x.S).NotNull()\n\t\t\t\t\t\t\t.DependentRules(() => {\n\t\t\t\t\t\t\t\t\tv.RuleFor(x => x.F).NotNull()\n\t\t\t\t\t\t\t.DependentRules(() => {\n\t\t\t\t\t\t\t\t\tv.RuleFor(x => x.A).NotNull();\n\t\t\t\t\t\t\t});\n\t\t\t\t\t\t\t});\n\t\t\t\t});\n\t\t}\n}\n",
        &fluent,
    );
    let mut options = test_options();
    options.indent_size = 2;
    // An outer `{` already on its own line, lambdas on a statement line and on a
    // continuation line.
    assert_ws_twice(
        "class C\n{\n\tvoid M()\n\t{\n\t\tv.RuleSet(\"x\", () =>\n\t\t{\n\t\t\tFoo(() =>\n\t\t\t{\n\t\t\t\tBar();\n\t\t\t});\n\t\t\tFoo(1)\n\t\t\t\t.Baz(() =>\n\t\t\t\t{\n\t\t\t\t\tBar();\n\t\t\t\t});\n\t\t});\n\t}\n}\n",
        "class C\n{\n  void M()\n  {\n    v.RuleSet(\"x\", () =>\n    {\n      Foo(() =>\n          {\n          Bar();\n        });\n      Foo(1)\n              .Baz(() =>\n              {\n              Bar();\n            });\n    });\n  }\n}\n",
        "class C\n{\n  void M()\n  {\n    v.RuleSet(\"x\", () =>\n    {\n      Foo(() =>\n          {\n            Bar();\n          });\n      Foo(1)\n              .Baz(() =>\n              {\n                Bar();\n              });\n    });\n  }\n}\n",
        &options,
    );
    // `{` moved to its own line (a line operation): three nested lambdas.
    assert_ws(
        "class C\n{\n\tvoid M()\n\t{\n\t\tv.RuleFor(x => x.S).NotNull()\n\t\t\t.DependentRules(() => {\n\t\t\t\tv.RuleFor(x => x.F).NotNull()\n\t\t\t\t\t.DependentRules(() => {\n\t\t\t\t\t\tv.RuleFor(x => x.G).NotNull()\n\t\t\t\t\t\t\t.DependentRules(() => {\n\t\t\t\t\t\t\t\tv.RuleFor(x => x.A).NotNull();\n\t\t\t\t\t\t\t});\n\t\t\t\t\t});\n\t\t\t});\n\t}\n}\n",
        "class C\n{\n  void M()\n  {\n    v.RuleFor(x => x.S).NotNull()\n        .DependentRules(() =>\n        {\n          v.RuleFor(x => x.F).NotNull()\n                  .DependentRules(() =>\n                {\n                  v.RuleFor(x => x.G).NotNull()\n                          .DependentRules(() =>\n                        {\n                          v.RuleFor(x => x.A).NotNull();\n                        });\n                });\n        });\n  }\n}\n",
        &options,
    );
    // A statement inside an `if` in the lambda body; a `{` moved to its own line under a
    // lambda on the statement line.
    assert_ws(
        "class C\n{\n\tvoid M()\n\t{\n\t\tv.RuleFor(x => x.S).NotNull()\n\t\t\t.DependentRules(() => {\n\t\t\t\tif (a)\n\t\t\t\t{\n\t\t\t\t\tv.RuleFor(x => x.F).NotNull()\n\t\t\t\t\t\t.DependentRules(() => {\n\t\t\t\t\t\t\tv.RuleFor(x => x.A).NotNull();\n\t\t\t\t\t\t})\n\t\t\t\t\t\t.Other();\n\t\t\t\t}\n\t\t\t\tv.RuleFor(x => x.F).NotNull().DependentRules(() => {\n\t\t\t\t\tGo();\n\t\t\t\t});\n\t\t\t});\n\t}\n}\n",
        "class C\n{\n  void M()\n  {\n    v.RuleFor(x => x.S).NotNull()\n        .DependentRules(() =>\n        {\n          if (a)\n          {\n            v.RuleFor(x => x.F).NotNull()\n                    .DependentRules(() =>\n                    {\n                      v.RuleFor(x => x.A).NotNull();\n                    })\n                    .Other();\n          }\n          v.RuleFor(x => x.F).NotNull().DependentRules(() =>\n          {\n            Go();\n          });\n        });\n  }\n}\n",
        &options,
    );
    // A `{` already on its own line under a lambda on the statement line is anchored to it.
    assert_ws_twice(
        "class C\n{\n\tvoid M()\n\t{\n\t\tv.RuleFor(x => x.S).NotNull()\n\t\t\t.DependentRules(() =>\n\t\t\t{\n\t\t\t\tv.RuleFor(x => x.F).NotNull().DependentRules(() =>\n\t\t\t\t{\n\t\t\t\t\tGo();\n\t\t\t\t});\n\t\t\t\tFoo(() =>\n\t\t\t\t{\n\t\t\t\t\tGo();\n\t\t\t\t});\n\t\t\t\tFoo(1, () =>\n\t\t\t\t{\n\t\t\t\t\tGo();\n\t\t\t\t});\n\t\t\t});\n\t}\n}\n",
        "class C\n{\n  void M()\n  {\n    v.RuleFor(x => x.S).NotNull()\n        .DependentRules(() =>\n        {\n          v.RuleFor(x => x.F).NotNull().DependentRules(() =>\n              {\n              Go();\n            });\n          Foo(() =>\n              {\n              Go();\n            });\n          Foo(1, () =>\n              {\n              Go();\n            });\n        });\n  }\n}\n",
        "class C\n{\n  void M()\n  {\n    v.RuleFor(x => x.S).NotNull()\n        .DependentRules(() =>\n        {\n          v.RuleFor(x => x.F).NotNull().DependentRules(() =>\n              {\n                Go();\n              });\n          Foo(() =>\n              {\n                Go();\n              });\n          Foo(1, () =>\n              {\n                Go();\n              });\n        });\n  }\n}\n",
        &options,
    );
}

#[test]
fn lines_with_line_operations_in_nested_lambda_bodies_follow_the_outer_lambda() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401), twice where it is not
    // idempotent. Initializer items and switch expression arms have line operations like
    // statements: inside a lambda body an outer lambda shifts them after the anchors, so what
    // is anchored to them (a lambda's `{` already on its own line, an arm's continuation
    // lines) keeps the shift they had before. A `{` moved to its own line has a line
    // operation: it goes where the line of the lambda's first token ends up. Comments are
    // placed after every token has moved, from the final place of the `{` line.
    let mut options = test_options();
    options.indent_size = 2;
    assert_ws(
        "class C\n{\n\tvoid M()\n\t{\n\t\tv.RuleFor(x => x.S)\n\t\t\t.DependentRules(() =>\n\t\t\t{\n\t\t\t\tvar o = new Foo\n\t\t\t\t{\n\t\t\t\t\tA = 1,\n\t\t\t\t\tB = Run(() =>\n\t\t\t\t\t{\n\t\t\t\t\t\tGo();\n\t\t\t\t\t}),\n\t\t\t\t};\n\t\t\t\tRun(new Foo\n\t\t\t\t{\n\t\t\t\t\tA = 1,\n\t\t\t\t});\n\t\t\t});\n\t}\n}\n",
        "class C\n{\n  void M()\n  {\n    v.RuleFor(x => x.S)\n        .DependentRules(() =>\n        {\n          var o = new Foo\n          {\n            A = 1,\n            B = Run(() =>\n                {\n                  Go();\n                }),\n          };\n          Run(new Foo\n          {\n            A = 1,\n          });\n        });\n  }\n}\n",
        &options,
    );
    assert_ws_twice(
        "class C\n{\n\tvoid M()\n\t{\n\t\tv.RuleFor(x => x.S)\n\t\t\t.DependentRules(() =>\n\t\t\t{\n\t\t\t\tRun(\n\t\t\t\t\t() =>\n\t\t\t\t\t{\n\t\t\t\t\t\tGo();\n\t\t\t\t\t},\n\t\t\t\t\t() => {\n\t\t\t\t\t\tGo();\n\t\t\t\t\t});\n\t\t\t\t// comment\n\t\t\t\tv.RuleFor(x => x.F)\n\t\t\t\t\t.Then(() =>\n\t\t\t\t\t{\n\t\t\t\t\t\t// inner comment\n\t\t\t\t\t\tGo(); // trailing\n\t\t\t\t\t\t/* block */\n\t\t\t\t\t});\n\t\t\t});\n\t}\n}\n",
        "class C\n{\n  void M()\n  {\n    v.RuleFor(x => x.S)\n        .DependentRules(() =>\n        {\n          Run(\n                  () =>\n                  {\n                  Go();\n                },\n                  () =>\n                {\n                  Go();\n                });\n          // comment\n          v.RuleFor(x => x.F)\n                  .Then(() =>\n                  {\n                    // inner comment\n                  Go(); // trailing\n                    /* block */\n                });\n        });\n  }\n}\n",
        "class C\n{\n  void M()\n  {\n    v.RuleFor(x => x.S)\n        .DependentRules(() =>\n        {\n          Run(\n                  () =>\n                  {\n                    Go();\n                  },\n                  () =>\n                {\n                  Go();\n                });\n          // comment\n          v.RuleFor(x => x.F)\n                  .Then(() =>\n                  {\n                    // inner comment\n                    Go(); // trailing\n                    /* block */\n                  });\n        });\n  }\n}\n",
        &options,
    );
    assert_ws(
        "class C\n{\n\tvoid M()\n\t{\n\t\tv.RuleFor(x => x.S)\n\t\t\t.DependentRules(() =>\n\t\t\t{\n\t\t\t\tvar r = x switch\n\t\t\t\t{\n\t\t\t\t\t1 => Run(() =>\n\t\t\t\t\t{\n\t\t\t\t\t\tGo();\n\t\t\t\t\t}),\n\t\t\t\t\t2 => a\n\t\t\t\t\t\t+ b,\n\t\t\t\t\t3 => Run(() => {\n\t\t\t\t\t\tGo();\n\t\t\t\t\t})\n\t\t\t\t\t\t.Other(),\n\t\t\t\t\t_ => 0,\n\t\t\t\t};\n\t\t\t});\n\t}\n}\n",
        "class C\n{\n  void M()\n  {\n    v.RuleFor(x => x.S)\n        .DependentRules(() =>\n        {\n          var r = x switch\n          {\n            1 => Run(() =>\n                {\n                  Go();\n                }),\n            2 => a\n                    + b,\n            3 => Run(() =>\n            {\n              Go();\n            })\n                    .Other(),\n            _ => 0,\n          };\n        });\n  }\n}\n",
        &options,
    );
    let mut kr = test_options();
    kr.indent_size = 2;
    kr.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    assert_ws_twice(
        "class C\n{\n\tvoid M()\n\t{\n\t\tv.RuleFor(x => x.S)\n\t\t\t.DependentRules(() =>\n\t\t\t{\n\t\t\t\tv.RuleFor(x => x.F)\n\t\t\t\t\t// before continuation\n\t\t\t\t\t.Then(() =>\n\t\t\t\t\t// before brace\n\t\t\t\t\t{\n\t\t\t\t\t\tGo();\n\t\t\t\t\t})\n\t\t\t\t\t.Other();\n\t\t\t\tvar r = x switch\n\t\t\t\t{\n\t\t\t\t\t1 => Run(() =>\n\t\t\t\t\t{\n\t\t\t\t\t\tGo();\n\t\t\t\t\t}),\n\t\t\t\t\t_ => 0,\n\t\t\t\t};\n\t\t\t});\n\t}\n}\n",
        "class C {\n  void M() {\n    v.RuleFor(x => x.S)\n        .DependentRules(() => {\n          v.RuleFor(x => x.F)\n                  // before continuation\n                  .Then(() =>\n                  // before brace\n                  {\n                  Go();\n                })\n                  .Other();\n          var r = x switch {\n            1 => Run(() => {\n              Go();\n            }),\n            _ => 0,\n          };\n        });\n  }\n}\n",
        "class C {\n  void M() {\n    v.RuleFor(x => x.S)\n        .DependentRules(() => {\n          v.RuleFor(x => x.F)\n                  // before continuation\n                  .Then(() =>\n                  // before brace\n                  {\n                    Go();\n                  })\n                  .Other();\n          var r = x switch {\n            1 => Run(() => {\n              Go();\n            }),\n            _ => 0,\n          };\n        });\n  }\n}\n",
        &kr,
    );
}

#[test]
fn an_expression_bodied_lambda_shifts_its_body_with_its_moved_line() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401), twice where it is not
    // idempotent. The expression body of a lambda is an indent block relative to the first
    // token on the line of the lambda's first token: when that line's anchor moved it, the
    // last pass shifts the whole body (here an initializer and the lambda body in it) with
    // it, before the blocks inside it.
    let mut options = test_options();
    options.indent_size = 2;
    assert_ws_twice(
        "class C\n{\n\tvoid M()\n\t{\n\t\tvar o = new Foo\n\t\t{\n\t\t\tHandler = () =>\n\t\t\t{\n\t\t\t\tv.RuleFor(x => x.S)\n\t\t\t\t\t.DependentRules(() =>\n\t\t\t\t\t{\n\t\t\t\t\t\tGo();\n\t\t\t\t\t});\n\t\t\t},\n\t\t};\n\t\tv.RuleFor(x => x.S)\n\t\t\t.DependentRules(() => new Foo\n\t\t\t{\n\t\t\t\tHandler = () =>\n\t\t\t\t{\n\t\t\t\t\tGo();\n\t\t\t\t},\n\t\t\t});\n\t}\n}\n",
        "class C\n{\n  void M()\n  {\n    var o = new Foo\n    {\n      Handler = () =>\n      {\n        v.RuleFor(x => x.S)\n                  .DependentRules(() =>\n                  {\n                Go();\n              });\n      },\n    };\n    v.RuleFor(x => x.S)\n        .DependentRules(() => new Foo\n        {\n          Handler = () =>\n              {\n              Go();\n            },\n        });\n  }\n}\n",
        "class C\n{\n  void M()\n  {\n    var o = new Foo\n    {\n      Handler = () =>\n      {\n        v.RuleFor(x => x.S)\n                  .DependentRules(() =>\n                  {\n                    Go();\n                  });\n      },\n    };\n    v.RuleFor(x => x.S)\n        .DependentRules(() => new Foo\n        {\n          Handler = () =>\n              {\n                Go();\n              },\n        });\n  }\n}\n",
        &options,
    );
}

#[test]
fn property_pattern_in_a_combined_header_pattern_aligns_with_its_first_token() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): in `x is null or T\n{`, the
    // property pattern's alignment block is relative to `null`'s line (one level deeper on
    // the header's line); a combined pattern starting with the brace has none.
    assert_ws("class C\n{\n    void M()\n    {\n            if (s is null or E<List<Guid>>\n                {\n                    I: G { R: 1 }\n                })\n            {\n            }\n            if (s is null or E<List<Guid>>\n            {\n                I: G { R: 1 }\n            })\n            {\n            }\n            if (a\n                && x is null or T\n            { A: 1 })\n            {\n            }\n            if (a\n                && info is { A: 1 } or\n            { B: 2 })\n            {\n            }\n            while (s is null or\n                T\n                    { A: 1 })\n            {\n            }\n            var b = s is null or E\n                {\n                    I: 1\n                };\n    }\n}\n", "class C\n{\n    void M()\n    {\n        if (s is null or E<List<Guid>>\n            {\n                I: G { R: 1 }\n            })\n        {\n        }\n        if (s is null or E<List<Guid>>\n            {\n                I: G { R: 1 }\n            })\n        {\n        }\n        if (a\n            && x is null or T\n            { A: 1 })\n        {\n        }\n        if (a\n            && info is { A: 1 } or\n            { B: 2 })\n        {\n        }\n        while (s is null or\n            T\n            { A: 1 })\n        {\n        }\n        var b = s is null or E\n        {\n            I: 1\n        };\n    }\n}\n", &test_options());
}

#[test]
fn directives_of_inactive_branches_are_directives() {
    // Verified with `dotnet format whitespace --folder` (no symbols defined): Roslyn's lexer
    // ends disabled text at every `#` line, so `#pragma` (and a lone `#`) inside `#if false`
    // goes to column 0, while `#region`/`#endregion` there keep their indentation.
    let input = "class C\n{\n#if false\n        #region R\n    int x;\n        #endregion\n      #pragma warning disable CS1\n            #\n#else\n        #region S\n    int y;\n        #endregion\n#endif\n}\n";
    let expected = "class C\n{\n#if false\n        #region R\n    int x;\n        #endregion\n#pragma warning disable CS1\n#\n#else\n    #region S\n    int y;\n    #endregion\n#endif\n}\n";
    let mut options = test_options();
    options.preprocessor_symbols = Some(Vec::new());
    assert_ws(input, expected, &options);
}

#[test]
fn endregion_takes_the_indentation_of_its_region_when_reformatted() {
    // Roslyn (`CSharpTriviaFormatter`): an `#endregion` that is not at its base indentation
    // gets the base indentation of its `#region`; one already there is left alone.
    let input = "class C\n{\n                    #region Test\n        int i = 10;\n\nvoid Method() {     \n#endregion\nint i = 10;\n}\n}\n";
    let expected = "class C\n{\n    #region Test\n    int i = 10;\n\n    void Method()\n    {\n    #endregion\n        int i = 10;\n    }\n}\n";
    assert_ws(input, expected, &test_options());
    let kept = "namespace N\n{\n    class C\n    {\n        #region R\n        void M() { }\n    }\n    #endregion\n}\n";
    assert_ws(kept, kept, &test_options());
}

#[test]
fn endregion_at_its_base_indentation_moves_when_its_trivia_is_reformatted_anyway() {
    // Verified with `dotnet format whitespace`: `CodeShapeAnalyzer` formats the trivia for
    // a blank line holding spaces, a line ending with spaces, a comment away from its base
    // indentation, or a token that moves (`ComplexTrivia.WithIndentation`); the `#endregion`
    // then gets its `#region`'s base indentation (`CSharpTriviaFormatter`) even when it was
    // already at its own.
    let input = "#region a\npublic class C\n{\n    void M()\n    {\n        F();\n    }\n\n    #endregion\n    \n    int x;\n}\n";
    let expected = "#region a\npublic class C\n{\n    void M()\n    {\n        F();\n    }\n\n#endregion\n\n    int x;\n}\n";
    assert_ws(input, expected, &test_options());
    let head = "class C\n{\n    void M()\n    {\n        #region a\n        F(o =>\n        {\n            o.X = 1;";
    let tail = "            o.Y();\n        });\n    }\n}\n";
    for (gap, expected_gap) in [
        ("\n            \n            #endregion\n", "\n\n        #endregion\n"),
        ("   \n            #endregion\n", "\n        #endregion\n"),
        ("\n            // c\n           // d\n            #endregion\n", "\n            // c\n            // d\n        #endregion\n"),
    ] {
        assert_ws(&format!("{head}{gap}{tail}"), &format!("{head}{expected_gap}{tail}"), &test_options());
    }
    let input = format!("{head}\n            #endregion\n  {tail}");
    assert_ws(&input, &format!("{head}\n        #endregion\n{tail}"), &test_options());
    // Without such a reason the `#endregion` stays at its base indentation.
    let kept = format!("{head}\n\n            #endregion\n{tail}");
    assert_ws(&kept, &kept, &test_options());
}

#[test]
fn whitespace_after_block_comments_before_line_breaks_is_removed() {
    // Verified with `dotnet format whitespace`.
    let input = "class C\n{\n    int a; /* x */   \n    /* y */   \n    /* z\n     */   \n    int b;\n    int c; /* w\n */   \n    int d;\n}\n";
    let expected = "class C\n{\n    int a; /* x */\n    /* y */\n    /* z\n     */\n    int b;\n    int c; /* w\n */\n    int d;\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn statements_after_multi_line_block_comments_go_to_the_next_line() {
    // Verified with `dotnet format whitespace`: `[multi-line comment] [whitespace] [token]`
    // gets a line break when the tokens have a new-line operation, even when the line break
    // of the trivia is inside the comment.
    let input = "class C\n{\n    void M()\n    {\n        int a; /* w\n */ int b;\n        /*\n         */   int c;\n        int d; /* w\n */ /* x */ int e;\n        /* a */ /* b\n         */ int f;\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        int a; /* w\n */\n        int b;\n        /*\n         */\n        int c;\n        int d; /* w\n */ /* x */\n        int e;\n        /* a */ /* b\n         */\n        int f;\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn comment_continuation_lines_move_with_the_comment_start() {
    // Verified with `dotnet format whitespace`: a block comment's continuation lines shift by
    // its new column minus its existing one, both measured from the formatted end of the
    // token before it (a comment on that token's line keeps them, one after another block
    // comment's end moves with that line), and the next `//` or `///` line follows the
    // comment ending the line above.
    let input = "class C\n{\n    void M() { /* a\n                 * b\n                 */\n        int x = 1;    /* c\n                 */\n                /* d\n                 */  /* e\n                        */ // f\n                           // g\n        int y = 2;\n    }\n    void N()\n    {   /// h\n        /// i\n           /** j\n             */ /// k\n                /// l\n                /// m\n        int z;\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    { /* a\n                 * b\n                 */\n        int x = 1;    /* c\n                 */\n        /* d\n         */  /* e\n                */ // f\n                   // g\n        int y = 2;\n    }\n    void N()\n    {   /// h\n        /// i\n        /** j\n          */ /// k\n             /// l\n             /// m\n        int z;\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn comment_lines_below_trailing_comments_follow_them_when_tabs_are_involved() {
    // Verified with `dotnet format whitespace`: with tabs (`indent_style = tab`, or a tab in
    // the indentation of the trivia) Roslyn always reformats the trivia, so the `//` lines
    // below a trailing comment follow it even when they are at their base indentation.
    let input = "class C\n{\n\tprivate bool a;    // first\n\t// second\n\t// third\n\tprivate bool b;\n\n\t// own line\n\t// next\n\tprivate bool c;\n}\n";
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    options.tab_width = 4;
    assert_ws(input, "class C\n{\n\tprivate bool a;    // first\n\t\t\t\t\t   // second\n\t\t\t\t\t   // third\n\tprivate bool b;\n\n\t// own line\n\t// next\n\tprivate bool c;\n}\n", &options);
    assert_ws(input, "class C\n{\n    private bool a;    // first\n                       // second\n                       // third\n    private bool b;\n\n    // own line\n    // next\n    private bool c;\n}\n", &test_options());
}

#[test]
fn comments_before_a_closing_paren_take_its_indentation() {
    // Verified with `dotnet format whitespace`: Roslyn's trivia formatter gives them the
    // indentation of the `)` (no new-line operation between the tokens: given indentation).
    let input = "class C\n{\n    void M()\n    {\n        F(a,\n            b\n        // at the paren\n        );\n        G(a,\n            b\n                // misplaced\n                // misplaced 2\n        );\n        H(a,\n            b\n            // at the argument level\n        );\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        F(a,\n            b\n        // at the paren\n        );\n        G(a,\n            b\n        // misplaced\n        // misplaced 2\n        );\n        H(a,\n            b\n        // at the argument level\n        );\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn regions_before_continuations_get_the_base_indentation_of_their_position() {
    // Verified with `dotnet format whitespace`: `PreserveLinesWithDefaultIndentation` puts a
    // `#region` before a continuation token at `GetBaseIndentation` (the statement's level),
    // and leaves it alone when it already is there.
    let input = "class C\n{\n    void M()\n    {\n        var t = B.Create()\n            #region a\n\n            .With(x => x\n                .Y())\n\n            #endregion\n            .Build();\n        var u = B.Create()\n        #region b\n            .With(1)\n        #endregion\n            .Build();\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        var t = B.Create()\n        #region a\n\n            .With(x => x\n                .Y())\n\n        #endregion\n            .Build();\n        var u = B.Create()\n        #region b\n            .With(1)\n        #endregion\n            .Build();\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn comment_lines_below_trailing_comments_follow_them_away_from_base_indentation() {
    // Verified with `dotnet format whitespace`: before a continuation, a comment at csfmt's
    // indentation can still be away from `GetBaseIndentation` (the interval tree), so Roslyn
    // reformats the trivia and the lines follow the trailing comment above.
    let input = "class C\n{\n    public const int A = 1, // a\n        B = 2, // b\n        // continues b\n        // and more\n        C = 3;\n\n    void M()\n    {\n        var s = \"x\" + // first\n                // second\n                \"y\";\n    }\n}\n";
    let expected = "class C\n{\n    public const int A = 1, // a\n        B = 2, // b\n               // continues b\n               // and more\n        C = 3;\n\n    void M()\n    {\n        var s = \"x\" + // first\n                      // second\n                \"y\";\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn trailing_empty_lines_follow_dotnet_formats_final_newline_formatter() {
    // Verified with `dotnet format whitespace`: with `insert_final_newline = false` every
    // trailing empty line is removed; unset, the line breaks left once the last line's
    // whitespace is gone are kept.
    let ends_with_spaces = "class C\n{\n}\n\n   ";
    let ends_with_blank_lines = "class C\n{\n}\n\n\n";
    let mut options = test_options();
    options.insert_final_newline = Some(false);
    assert_ws(ends_with_spaces, "class C\n{\n}", &options);
    assert_ws(ends_with_blank_lines, "class C\n{\n}", &options);
    options.insert_final_newline = Some(true);
    assert_ws(ends_with_spaces, "class C\n{\n}\n\n", &options);
    assert_ws(ends_with_blank_lines, ends_with_blank_lines, &options);
    options.insert_final_newline = None;
    assert_ws(ends_with_spaces, "class C\n{\n}\n\n", &options);
    assert_ws(ends_with_blank_lines, ends_with_blank_lines, &options);
}

#[test]
fn frozen_initializer_trivia_with_a_comment_keeps_its_blank_line_whitespace() {
    // Verified with `dotnet format whitespace`: in a multi-line array initializer Roslyn
    // suppresses spacing, so the trivia between two elements is left alone when it holds a
    // comment (whitespace-only lines included), and cleaned when it does not.
    let input = "class C\n{\n    void M()\n    {\n        F(new[]\n        {\n            A(1),\n            \n            // b\n            A(2),\n            \n            A(3),\n        });\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        F(new[]\n        {\n            A(1),\n            \n            // b\n            A(2),\n\n            A(3),\n        });\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn tabs_next_to_comments_become_spaces_where_roslyn_rewrites_the_trivia() {
    // Verified with `dotnet format whitespace`: a single-line trivia is rewritten when a tab
    // comes before its first comment, a multi-line one with tabs or when the next token
    // moves; each whitespace keeps the width it has from where the trivia before it starts.
    let input = "class C\n{\n    void M()\n    {\n      int\t\t/**/ a = 1;\n        int /**/\tb = 2;\n        int\t/*x*/\t/**/\tc = 3;\n        int d = 1;\t// t1\n        int e = 1;\t// t2\n          int f;\n        int g = 1;\t/* t3 */\n        int h;\n    }\n}\n";
    let mut options = test_options();
    options.tab_width = 4;
    assert_ws(input, "class C\n{\n    void M()\n    {\n        int     /**/ a = 1;\n        int /**/\tb = 2;\n        int /*x*/    /**/   c = 3;\n        int d = 1;\t// t1\n        int e = 1;  // t2\n        int f;\n        int g = 1;\t/* t3 */\n        int h;\n    }\n}\n", &options);
    options.tab_width = 8;
    assert_ws(input, "class C\n{\n    void M()\n    {\n        int             /**/ a = 1;\n        int /**/\tb = 2;\n        int     /*x*/        /**/   c = 3;\n        int d = 1;\t// t1\n        int e = 1;      // t2\n        int f;\n        int g = 1;\t/* t3 */\n        int h;\n    }\n}\n", &options);
    options.tab_width = 4;
    options.indent_style = IndentStyle::Tab;
    assert_ws(input, "class C\n{\n\tvoid M()\n\t{\n\t\tint     /**/ a = 1;\n\t\tint /**/\tb = 2;\n\t\tint /*x*/    /**/   c = 3;\n\t\tint d = 1;  // t1\n\t\tint e = 1;  // t2\n\t\tint f;\n\t\tint g = 1;  /* t3 */\n\t\tint h;\n\t}\n}\n", &options);
}

#[test]
fn close_brace_of_a_block_puts_the_next_token_on_a_new_line() {
    // Verified with `dotnet format whitespace`: `TokenBasedFormattingRule` asks for a line
    // break after the `}` of a block, an accessor list or a type unless a one-line suppress
    // operation holds the gap (`class R { ... }` on one line) or the next token continues the
    // construct (`;`, `,`, `)`, `.`, `=` of a property initializer).
    let input = "class C\n{\n    public int A { get; set; } public int B { get; set; } = 1; int z;\n    public class R { void M() { } int x; }\n    void M()\n    {\n        if (a) { } F();\n        try { } catch { } finally { } I();\n        L(() => { }, 1); N(x => { }).P();\n        void Local() { } int y;\n    }\n}\n";
    let expected = "class C\n{\n    public int A { get; set; }\n    public int B { get; set; } = 1; int z;\n    public class R { void M() { } int x; }\n    void M()\n    {\n        if (a) { }\n        F();\n        try { } catch { } finally { }\n        I();\n        L(() => { }, 1); N(x => { }).P();\n        void Local() { }\n        int y;\n    }\n}\n";
    assert_ws(input, expected, &test_options());

    let mut options = test_options();
    options.preserve_single_line_blocks = false;
    let input = "class C\n{\n    public class R { public int A { get; set; } public int B { get; set; } }\n    public class T { void M() { } int x; }\n}\n";
    let expected = "class C\n{\n    public class R\n    {\n        public int A\n        {\n            get; set;\n        }\n        public int B\n        {\n            get; set;\n        }\n    }\n    public class T\n    {\n        void M()\n        {\n        }\n        int x;\n    }\n}\n";
    assert_ws(input, expected, &options);
}

#[test]
fn multi_line_collection_expression_edges_move_with_their_statement() {
    // Verified with `dotnet format whitespace`: Roslyn suppresses formatting from `[` to `]`
    // of a multi-line collection expression, but the gaps at both edges are not inside that
    // span: the lines of `[`, of the first element and of `]` (not after a trailing comma)
    // shift with their statement, a comment before `]` with them; the other elements keep
    // their columns.
    let input = "class C\n{\n    void N()\n    {\n          var b = F(1,\n              [\n                  C(1),\n                  C(2)\n                  // last\n              ]);\n          int[] d = [\n              1,\n              2,\n              ];\n    }\n}\n";
    let expected = "class C\n{\n    void N()\n    {\n        var b = F(1,\n            [\n                C(1),\n                  C(2)\n            // last\n            ]);\n        int[] d = [\n            1,\n              2,\n              ];\n    }\n}\n";
    assert_ws(input, expected, &test_options());
    let mut options = test_options();
    options.indent_size = 2;
    let expected = "class C\n{\n  void N()\n  {\n    var b = F(1,\n        [\n            C(1),\n                  C(2)\n        // last\n        ]);\n    int[] d = [\n        1,\n              2,\n              ];\n  }\n}\n";
    assert_ws(input, expected, &options);
    // A `]` that does not move keeps the trivia before it as written when it holds a
    // comment (spaces under `indent_style = tab`).
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    options.tab_width = 4;
    let input = "class C\n{\n\tint[] M() =>\n    [\n        1,\n        2 // two\n    ];\n}\n";
    let expected = "class C\n{\n\tint[] M() =>\n\t[\n\t\t1,\n\t\t2 // two\n    ];\n}\n";
    assert_ws(input, expected, &options);
}

#[test]
fn indent_braces_indents_alignment_block_contents_past_the_brace() {
    // Verified with `dotnet format whitespace`: the braces of a switch expression, an
    // anonymous method and a property pattern are an alignment block relative to the line
    // of `{` (or of the pattern's first token), so with `csharp_indent_braces` the contents
    // and `}` are one level past the indented `{`. An anonymous method's `{` already on its
    // own line only follows its anchor; one moved there gets the extra level.
    let input = "class C\n{\n    int N(object o)\n    {\n        var a = o switch\n        {\n            { Length: 1 } => 1,\n            _ => 3\n        };\n        F(delegate\n        {\n            G();\n        });\n        F(delegate {\n            G();\n        });\n        var b = o is string\n        {\n            Length: 1\n        };\n        return 0;\n    }\n}\n";
    let expected = "class C\n    {\n    int N(object o)\n        {\n        var a = o switch\n            {\n                    { Length: 1 } => 1,\n                _ => 3\n                };\n        F(delegate\n        {\n            G();\n            });\n        F(delegate\n            {\n                G();\n                });\n        var b = o is string\n            {\n                Length: 1\n                };\n        return 0;\n        }\n    }\n";
    let mut options = test_options();
    options.indent_braces = true;
    assert_ws(input, expected, &options);
}

#[test]
fn moved_else_and_catch_keep_their_continuation_lines_anchored_like_roslyn() {
    // Verified with `dotnet format whitespace`: Roslyn anchors a statement's continuation
    // lines to the first token of the line where the statement started in the original text.
    // `} else if` split by `csharp_new_line_before_else` stays anchored to `}` (no shift);
    // `else` joined to `}` moves its clause's continuation lines by its column change.
    let input = "class C\n{\n    void N()\n    {\n        if (x)\n        {\n        } else if (a &&\n            b)\n        {\n        }\n        if (x)\n        {\n        }\n        else if (c &&\n            d)\n        {\n        }\n        try\n        {\n        }\n        catch (E e) when (e is A ||\n                          e is B)\n        {\n        }\n    }\n}\n";
    let split = "class C\n{\n    void N()\n    {\n        if (x)\n        {\n        }\n        else if (a &&\n            b)\n        {\n        }\n        if (x)\n        {\n        }\n        else if (c &&\n            d)\n        {\n        }\n        try\n        {\n        }\n        catch (E e) when (e is A ||\n                          e is B)\n        {\n        }\n    }\n}\n";
    assert_ws(input, split, &test_options());
    let joined = "class C\n{\n    void N()\n    {\n        if (x)\n        {\n        } else if (a &&\n            b)\n        {\n        }\n        if (x)\n        {\n        } else if (c &&\n              d)\n        {\n        }\n        try\n        {\n        } catch (E e) when (e is A ||\n                            e is B)\n        {\n        }\n    }\n}\n";
    let mut options = test_options();
    options.new_line_before_else = false;
    options.new_line_before_catch = false;
    assert_ws(input, joined, &options);
}

#[test]
fn indentation_below_doc_comments_is_kept_only_when_roslyn_leaves_the_trivia_alone() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401), default options. Roslyn
    // (`CodeShapeAnalyzer.ShouldFormatMultiLine`) leaves the whitespace after a `///` comment
    // alone, tabs included, unless something else in the trivia needs formatting: a tab in
    // an indentation before the comment, a moved comment, a `///` line off the column of the
    // first, trailing whitespace or a whitespace-only line. Then the whole trivia is
    // rewritten with spaces; otherwise the following `///` lines keep their tabs too.
    let options = test_options();
    assert_ws(
        "class C\n{\n    /// a\n\tvoid A() { }\n    /// b\n    /// b2\n\tvoid B() { }\n    /// c\n\t/// c2\n\tvoid C2() { }\n    /// d\n      /// d2\n\tvoid D() { }\n  /// e\n\tvoid E() { }\n    // x\n    /// f\n\tvoid F() { }\n    // x\n\t/// g\n\tvoid G() { }\n    void H() { } \n    /// h\n\tvoid H2() { }\n\n    /// i\n\t  void I() { }\n    /// j\n    \tvoid J() { }\n    /// k  \n\tvoid K() { }\n    /** l */\n\tvoid L() { }\n}\n",
        "class C\n{\n    /// a\n\tvoid A() { }\n    /// b\n    /// b2\n\tvoid B() { }\n    /// c\n\t/// c2\n\tvoid C2() { }\n    /// d\n    /// d2\n    void D() { }\n    /// e\n    void E() { }\n    // x\n    /// f\n\tvoid F() { }\n    // x\n    /// g\n    void G() { }\n    void H() { }\n    /// h\n    void H2() { }\n\n    /// i\n    void I() { }\n    /// j\n    void J() { }\n    /// k  \n\tvoid K() { }\n    /** l */\n    void L() { }\n}\n",
        &options,
    );
    assert_ws(
        "class C\n{\n\t/// <summary>x</summary>\n\tpublic void M()\n\t{\n\t}\n}\n",
        "class C\n{\n    /// <summary>x</summary>\n    public void M()\n    {\n    }\n}\n",
        &options,
    );
}

#[test]
fn a_comment_right_below_a_doc_comment_is_checked_at_the_doc_comments_indentation() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401), default options. A `///`
    // comment's last line break belongs to it, so `CodeShapeAnalyzer` compares a comment right
    // below it with the `///` line's indentation: when nothing else asks for formatting,
    // the comment stays where it is (`// ReSharper ...` at column 0 in akka.net). A moved token
    // (`WithIndentation`), a misplaced `///` line, a second comment line off its column or
    // tabs reformat the whole trivia.
    let options = test_options();
    assert_ws(
        "namespace N\n{\n    /// <summary>\n    /// x\n    /// </summary>\n// ReSharper disable once InconsistentNaming\n    public interface I\n    {\n    }\n\n    /// <summary>x</summary>\n  // two spaces\n    public interface J { }\n\n    class C\n    {\n        /// <summary>x</summary>\n// col0 member\n        void M() { }\n\n        /// <summary>x</summary>\n        // normal\n        void M2() { }\n\n        /// <summary>x</summary>\n/* block */\n        void M3() { }\n\n        /// <summary>x</summary>\n// a\n// b\n        void M4() { }\n    }\n}\n",
        "namespace N\n{\n    /// <summary>\n    /// x\n    /// </summary>\n// ReSharper disable once InconsistentNaming\n    public interface I\n    {\n    }\n\n    /// <summary>x</summary>\n  // two spaces\n    public interface J { }\n\n    class C\n    {\n        /// <summary>x</summary>\n// col0 member\n        void M() { }\n\n        /// <summary>x</summary>\n        // normal\n        void M2() { }\n\n        /// <summary>x</summary>\n/* block */\n        void M3() { }\n\n        /// <summary>x</summary>\n        // a\n        // b\n        void M4() { }\n    }\n}\n",
        &options,
    );
    assert_ws(
        "namespace N\n{\n    /// <summary>x</summary>\n// moved token\n  public interface I\n    {\n    }\n\n  /// <summary>x</summary>\n// doc misplaced\n    public interface J { }\n\n    /// <summary>x</summary>\n// trailing ws   \n    public interface K { }\n\n    /// <summary>x</summary>\n        // deeper\n    public interface L { }\n\n    /// <summary>x</summary>\n/* multi\n   line */\n    public interface M { }\n\n    /// a\n    /// b\n// after two\n    public interface O { }\n\n    class C\n    {\n        void F()\n        {\n            /// in body\n// col0 in body\n            int x = 1;\n            /// in body\n    // indented in body\n            x++;\n        }\n\n        /// <summary>x</summary>\n// c1\n        // c2\n        int P { get; }\n\n        /// <summary>x</summary>\n        [Obsolete]\n// after attr\n        int Q { get; }\n    }\n}\n",
        "namespace N\n{\n    /// <summary>x</summary>\n    // moved token\n    public interface I\n    {\n    }\n\n    /// <summary>x</summary>\n    // doc misplaced\n    public interface J { }\n\n    /// <summary>x</summary>\n// trailing ws   \n    public interface K { }\n\n    /// <summary>x</summary>\n        // deeper\n    public interface L { }\n\n    /// <summary>x</summary>\n/* multi\n   line */\n    public interface M { }\n\n    /// a\n    /// b\n// after two\n    public interface O { }\n\n    class C\n    {\n        void F()\n        {\n            /// in body\n// col0 in body\n            int x = 1;\n            /// in body\n    // indented in body\n            x++;\n        }\n\n        /// <summary>x</summary>\n// c1\n        // c2\n        int P { get; }\n\n        /// <summary>x</summary>\n        [Obsolete]\n        // after attr\n        int Q { get; }\n    }\n}\n",
        &options,
    );
    // (Before a token continuing its declaration, `GetBaseIndentation` is not the token's
    // column: the record parameter's comment is reformatted.)
    assert_ws(
        "namespace N\n{\n    enum E\n    {\n        /// <summary>x</summary>\n// enum member\n        A,\n        /// <summary>x</summary>\n  /* b */ // c\n        B,\n    }\n\n    /// <summary>x</summary>\n// one\n    #region R\n    class D { }\n    #endregion\n\n    /// <summary>x</summary>\n// one\n\n    class F { }\n\n    /// <summary>x</summary>\n    /// <remarks>y</remarks>\n// one\n// two\n    class G { }\n\n    record R(\n        /// <summary>p</summary>\n// param\n        int X);\n}\n",
        "namespace N\n{\n    enum E\n    {\n        /// <summary>x</summary>\n// enum member\n        A,\n        /// <summary>x</summary>\n  /* b */ // c\n        B,\n    }\n\n    /// <summary>x</summary>\n// one\n    #region R\n    class D { }\n    #endregion\n\n    /// <summary>x</summary>\n// one\n\n    class F { }\n\n    /// <summary>x</summary>\n    /// <remarks>y</remarks>\n    // one\n    // two\n    class G { }\n\n    record R(\n        /// <summary>p</summary>\n        // param\n        int X);\n}\n",
        &options,
    );
    let mut tabs = test_options();
    tabs.indent_style = IndentStyle::Tab;
    assert_ws(
        "class C\n{\n\t/// <summary>x</summary>\n// col0\n\tvoid M() { }\n}\n",
        "class C\n{\n\t/// <summary>x</summary>\n\t// col0\n\tvoid M() { }\n}\n",
        &tabs,
    );
}

#[test]
fn comment_lines_below_a_trailing_comment_align_with_it_when_a_blank_line_holds_spaces() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): a line of the trivia holding
    // only whitespace (or whitespace after a token) makes `CodeShapeAnalyzer` format it, and
    // the comment lines that follow a trailing comment then go to its column
    // (`PreserveLinesWithFollowingPrecedingIndentation`), as in akka.net
    // `PersistentFSMSpec.cs`. Trailing whitespace inside a comment is comment text.
    let options = test_options();
    assert_ws(
        "class C\n{\n    void M()\n    {\n        F(); // trailing\n        // follows\n        // follows2\n    \n        G();\n        H(); // t2\n        // f3\n\n        I();\n        J(); // t3\n        // f4\n        K(); // t4   \n        // f5\n        L();\n    }\n}\n",
        "class C\n{\n    void M()\n    {\n        F(); // trailing\n             // follows\n             // follows2\n\n        G();\n        H(); // t2\n        // f3\n\n        I();\n        J(); // t3\n        // f4\n        K(); // t4   \n        // f5\n        L();\n    }\n}\n",
        &options,
    );
    assert_ws(
        "class C\n{\n    void M()\n    {\n        G();   \n      // c1\n        H(); // t2\n        // f3\n        /* b */\n        \n        I();\n        J(); /* t3 */\n        // f4\n\t\n        K(); // t4\n\n        // after blank\n    \n        L();\n    }\n    int f; // field\n           // more\n    \n    int g;\n}\n",
        "class C\n{\n    void M()\n    {\n        G();\n        // c1\n        H(); // t2\n             // f3\n        /* b */\n\n        I();\n        J(); /* t3 */\n        // f4\n\n        K(); // t4\n\n        // after blank\n\n        L();\n    }\n    int f; // field\n           // more\n\n    int g;\n}\n",
        &options,
    );
}

#[test]
fn doc_comment_lines_on_a_missing_tokens_line_follow_the_first_one() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): a block whose `}` is missing
    // before a type declaration puts the `///` comment on the missing token's line, where it
    // keeps its column; Roslyn (`FormatDocumentComment`) puts its following lines at that
    // column (orleans `IRelationalStorage.cs`, where the namespace is chosen by `#if`).
    let options = test_options();
    assert_ws(
        "{\n    /// <summary>\n    /// A.\n    /// </summary>\n#if X\n#endif\n    interface I\n    {\n    }\n}\n",
        "{\n    /// <summary>\n    /// A.\n    /// </summary>\n#if X\n#endif\n    interface I\n{\n}\n}\n",
        &options,
    );
    assert_ws(
        "{\n    /// <summary>\n        /// A.\n  /// </summary>\n#if X\n#endif\n    interface I\n    {\n    }\n}\n",
        "{\n    /// <summary>\n    /// A.\n    /// </summary>\n#if X\n#endif\n    interface I\n{\n}\n}\n",
        &options,
    );
    let mut tabs = test_options();
    tabs.indent_style = IndentStyle::Tab;
    assert_ws(
        "{\n    /// <summary>\n        /// A.\n  /// </summary>\n#if X\n#endif\n    interface I\n    {\n    }\n}\n",
        "{\n\t/// <summary>\n\t/// A.\n\t/// </summary>\n#if X\n#endif\n\tinterface I\n{\n}\n}\n",
        &tabs,
    );
}

#[test]
fn blank_lines_with_whitespace_stay_in_comment_trivia_of_a_declaration_with_ignored_spacing() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): with
    // `csharp_space_around_declaration_statements = ignore`, spacing is suppressed in a
    // declaration, so `ComplexTrivia.ShouldFormat` leaves trivia holding a comment or a
    // directive alone when no operation moves its token: its whitespace-only lines keep
    // their tabs or spaces (linq2db `JoinOptimizeTests.cs`, `#region` lines in a query).
    // Plain whitespace trivia and trivia outside a declaration are still rewritten.
    let mut options = test_options();
    options.space_around_declaration_statements = DeclarationStatementSpacing::Ignore;
    let input = "class C\n{\n\tint f = 1 +\n\t\t// c\n\t\t\n\t\t2;\n\tvoid M()\n\t{\n\t\tvar a = 1 +   \n\t\t\t// c\n\t\t\t\n\t\t\t2;\n\t\tvar b = 1 +\n#if X\n\t\t\t\n#endif\n\t\t\t\n\t\t\t2;\n\t\tvar c = 1 +\n\t\t\t\n\t\t\t2;\n\t\tvar d = 1 +\n\t\t\t/* b */\n   \n          3;\n\t\tvar e = from x in y\n\t\t\t\t// c\n\t\t\t\t\n\t\t\t\tselect x;\n\t\tFoo(1,\n\t\t\t// c\n\t\t\t\n\t\t\t2);\n\t}\n}\n";
    options.indent_style = IndentStyle::Tab;
    assert_ws(input, "class C\n{\n\tint f = 1 +\n\t\t// c\n\t\t\n\t\t2;\n\tvoid M()\n\t{\n\t\tvar a = 1 +   \n\t\t\t// c\n\t\t\t\n\t\t\t2;\n\t\tvar b = 1 +\n#if X\n\t\t\t\n#endif\n\t\t\t\n\t\t\t2;\n\t\tvar c = 1 +\n\n\t\t\t2;\n\t\tvar d = 1 +\n\t\t\t/* b */\n   \n          3;\n\t\tvar e = from x in y\n\t\t\t\t// c\n\t\t\t\t\n\t\t\t\tselect x;\n\t\tFoo(1,\n\t\t\t// c\n\n\t\t\t2);\n\t}\n}\n", &options);
    options.indent_style = IndentStyle::Space;
    assert_ws(input, "class C\n{\n    int f = 1 +\n\t\t// c\n\t\t\n\t\t2;\n    void M()\n    {\n        var a = 1 +   \n\t\t\t// c\n\t\t\t\n\t\t\t2;\n        var b = 1 +\n#if X\n\t\t\t\n#endif\n\t\t\t\n\t\t\t2;\n        var c = 1 +\n\n            2;\n        var d = 1 +\n\t\t\t/* b */\n   \n          3;\n        var e = from x in y\n\t\t\t\t// c\n\t\t\t\t\n\t\t\t\tselect x;\n        Foo(1,\n            // c\n\n            2);\n    }\n}\n", &options);
}

#[test]
fn continuation_lines_of_a_file_scoped_namespace_name_keep_their_place() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): a file-scoped namespace is a
    // member declaration for `AnchorIndentationFormattingRule`, so the continuation lines
    // of its name keep their column relative to `namespace` (EventStore
    // `namespace A.B.\n\trecovery;`), written again with tabs under `indent_style = tab`.
    let options = test_options();
    assert_ws(
        "namespace A.B.\n      recovery;\n\nclass C { }\n",
        "namespace A.B.\n      recovery;\n\nclass C { }\n",
        &options,
    );
    let mut tabs = test_options();
    tabs.indent_style = IndentStyle::Tab;
    assert_ws(
        "namespace A.B.\n      recovery;\n\nclass C { }\n",
        "namespace A.B.\n\t  recovery;\n\nclass C { }\n",
        &tabs,
    );
    assert_ws(
        "  namespace A.B.\n      recovery;\n\nclass C { }\n",
        "namespace A.B.\n\trecovery;\n\nclass C { }\n",
        &tabs,
    );
    assert_ws(
        "namespace A.B. // c\n      recovery // d\n  ;\n\nclass C { }\n",
        "namespace A.B. // c\n\t  recovery // d\n  ;\n\nclass C { }\n",
        &tabs,
    );
    assert_ws(
        "namespace A.\n    B.\n        C;\nclass C\n{\n    int x =\n        1;\n}\n",
        "namespace A.\n\tB.\n\t\tC;\n\nclass C\n{\n\tint x =\n\t\t1;\n}\n",
        &tabs,
    );
}

#[test]
fn a_nullable_type_argument_in_a_lambda_does_not_take_the_conditionals_colon() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401), `indent_style = tab`: in
    // `b\n? (_, _) => F<object?>(null)\n: (d, h) => ...` the `?` of `object?` is a type
    // argument's, so the `:` closes the conditional and `b ?` is no nullable lambda return
    // type. Its `:` line is rewritten with tabs like the `?` line (EventStore
    // `SystemConsumer.cs`).
    let mut tabs = test_options();
    tabs.indent_style = IndentStyle::Tab;
    assert_ws(
        "class C\n{\n\tvoid M()\n\t{\n        D = O.S\n            ? (_, _) => V.F<object?>(null)\n            : (d, h) => O.S(d, h);\n\t}\n}\n",
        "class C\n{\n\tvoid M()\n\t{\n\t\tD = O.S\n\t\t\t? (_, _) => V.F<object?>(null)\n\t\t\t: (d, h) => O.S(d, h);\n\t}\n}\n",
        &tabs,
    );
}

#[test]
fn indent_braces_moves_only_the_anonymous_method_braces_roslyn_places() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): `csharp_indent_braces` gives
    // the braces of an anonymous method (not of a lambda) an indent block, but a `{` already
    // on its own line gets no line operation (`ForceLinesIfOnSingleLine`) and keeps its
    // place; one moved there is one level past the line where the method starts. The
    // contents and `}` are relative to `{`.
    let mut options = test_options();
    options.indent_braces = true;
    assert_ws("class C\n{\n    void M()\n    {\n        Run(delegate (int x)\n    {\n            return x;\n        });\n        Run(delegate (int x)\n                {\n            return x;\n        });\n        Func<int, int> f = delegate (int x)\n              {\n            return x;\n        };\n        Run(1,\n            delegate (int x)\n            {\n                return x;\n            });\n        Run(1,\n            delegate (int x) {\n                return x;\n            });\n        if (true)\n            Run(delegate\n            {\n                return x;\n            });\n    }\n}\n", "class C\n    {\n    void M()\n        {\n        Run(delegate (int x)\n    {\n        return x;\n        });\n        Run(delegate (int x)\n                {\n                    return x;\n                    });\n        Func<int, int> f = delegate (int x)\n              {\n                  return x;\n                  };\n        Run(1,\n            delegate (int x)\n            {\n                return x;\n                });\n        Run(1,\n            delegate (int x)\n                {\n                    return x;\n                    });\n        if (true)\n            Run(delegate\n            {\n                return x;\n                });\n        }\n    }\n", &options);
    options.indent_block_contents = false;
    assert_ws("class C\n{\n    void M()\n    {\n        Run(delegate (int x)\n        {\n            return x;\n        });\n        Func<int, int> f = delegate (int x)\n        {\n            return x;\n        };\n        f = delegate\n        {\n            Foo();\n        };\n        Run(1, delegate (int x) {\n            return x;\n        });\n        var g = (int x) =>\n        {\n            return x;\n        };\n        Run(x =>\n        {\n            return x;\n        });\n    }\n}\n", "class C\n    {\n    void M()\n        {\n    Run(delegate (int x)\n    {\n    return x;\n        });\n    Func<int, int> f = delegate (int x)\n    {\n    return x;\n        };\n    f = delegate\n    {\n    Foo();\n        };\n    Run(1, delegate (int x)\n        {\n        return x;\n            });\n    var g = (int x) =>\n    {\n    return x;\n    };\n    Run(x =>\n    {\n    return x;\n    });\n        }\n    }\n", &options);
}

#[test]
fn initializer_after_a_line_break_is_frozen_like_roslyns_suppress_operation() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): `SuppressFormattingRule`
    // suppresses an array or collection initializer (or one assigned in an object
    // initializer) from the token before its `{` when that span is on several lines, so
    // `=\n{1,2}` is left as it is. Its `{` moves with its statement when it gets no line
    // operation: always for an array initializer, for the others without
    // `object_collection_array_initializers`.
    let mut options = test_options();
    let input = "class C\n{\n    int[] f =\n    {1,2};\n    int[] g =\n            {1,  2};\n    void M()\n    {\n        var l = new List<int>\n        {1,2};\n        var l2 = new List<int>\n            {1,  2};\n        var a = new int[]\n        {1,2};\n        var a2 = new int[]\n                {1 , 2};\n        int[] b =\n        {1,2};\n        var o = new C\n        {A = 1};\n        var c = new C\n        {\n            Items =\n            {1,2},\n            Items2 =\n                {1 ,2},\n            Obj =\n            {A = 1},\n            Obj2 =\n              {A = 1,  B = 2},\n        };\n        var n = new[]\n        {1,2};\n        var m = new\n        {A = 1};\n        Span<int> s = stackalloc int[]\n        {1,2};\n        F(new List<int>\n        {1,2});\n    }\n}\n";
    assert_ws(input, "class C\n{\n    int[] f =\n    {1,2};\n    int[] g =\n            {1,  2};\n    void M()\n    {\n        var l = new List<int>\n        {1,2};\n        var l2 = new List<int>\n            {1,  2};\n        var a = new int[]\n        {1,2};\n        var a2 = new int[]\n                {1 , 2};\n        int[] b =\n        {1,2};\n        var o = new C\n        { A = 1 };\n        var c = new C\n        {\n            Items =\n            {1,2},\n            Items2 =\n                {1 ,2},\n            Obj =\n            {A = 1},\n            Obj2 =\n              {A = 1,  B = 2},\n        };\n        var n = new[]\n        {1,2};\n        var m = new\n        { A = 1 };\n        Span<int> s = stackalloc int[]\n        {1,2};\n        F(new List<int>\n        {1,2});\n    }\n}\n", &options);
    let moved = "class C\n{\n      int[] f =\n    {1,2};\n  int[] P =>\n      new int[]\n      {1, 2};\n    void M()\n    {\n            var l = new List<int>\n        {1,2};\n    var a = new int[]\n        {1,2};\n            int[] b =\n        {1,2};\n      var c = new C\n        {\n            Items =\n            {1,2},\n                Obj =\n            {A = 1},\n        };\n            return new List<int>\n            {1, 2};\n        F(x,\n          new List<int>\n          {1,2});\n          F(x, new int[]\n          {1,2});\n        var e = x with\n        {A = 1};\n    }\n}\n";
    assert_ws(moved, "class C\n{\n    int[] f =\n  {1,2};\n    int[] P =>\n        new int[]\n        {1, 2};\n    void M()\n    {\n        var l = new List<int>\n        {1,2};\n        var a = new int[]\n            {1,2};\n        int[] b =\n    {1,2};\n        var c = new C\n        {\n            Items =\n            {1,2},\n            Obj =\n            {A = 1},\n        };\n        return new List<int>\n            {1, 2};\n        F(x,\n          new List<int>\n          {1,2});\n        F(x, new int[]\n        {1,2});\n        var e = x with\n        { A = 1 };\n    }\n}\n", &options);
    options.indent_braces = true;
    assert_ws(input, "class C\n    {\n    int[] f =\n    {1,2};\n    int[] g =\n            {1,  2};\n    void M()\n        {\n        var l = new List<int>\n        {1,2};\n        var l2 = new List<int>\n            {1,  2};\n        var a = new int[]\n        {1,2};\n        var a2 = new int[]\n                {1 , 2};\n        int[] b =\n        {1,2};\n        var o = new C\n            { A = 1 };\n        var c = new C\n            {\n            Items =\n            {1,2},\n            Items2 =\n                {1 ,2},\n            Obj =\n            {A = 1},\n            Obj2 =\n              {A = 1,  B = 2},\n            };\n        var n = new[]\n        {1,2};\n        var m = new\n            { A = 1 };\n        Span<int> s = stackalloc int[]\n        {1,2};\n        F(new List<int>\n        {1,2});\n        }\n    }\n", &options);
    assert_ws(moved, "class C\n    {\n    int[] f =\n  {1,2};\n    int[] P =>\n        new int[]\n        {1, 2};\n    void M()\n        {\n        var l = new List<int>\n        {1,2};\n        var a = new int[]\n            {1,2};\n        int[] b =\n    {1,2};\n        var c = new C\n            {\n            Items =\n            {1,2},\n            Obj =\n            {A = 1},\n            };\n        return new List<int>\n            {1, 2};\n        F(x,\n          new List<int>\n          {1,2});\n        F(x, new int[]\n        {1,2});\n        var e = x with\n            { A = 1 };\n        }\n    }\n", &options);
    options.indent_braces = false;
    options.new_line_before_open_brace = NewLineBeforeOpenBrace::all();
    options.new_line_before_open_brace.object_collection_array_initializers = false;
    assert_ws(moved, "class C\n{\n    int[] f =\n  {1,2};\n    int[] P =>\n        new int[]\n        {1, 2};\n    void M()\n    {\n        var l = new List<int>\n    {1,2};\n        var a = new int[]\n            {1,2};\n        int[] b =\n    {1,2};\n        var c = new C {\n            Items =\n              {1,2},\n            Obj =\n              {A = 1},\n        };\n        return new List<int>\n        {1, 2};\n        F(x,\n          new List<int>\n          {1,2});\n        F(x, new int[]\n        {1,2});\n        var e = x with { A = 1 };\n    }\n}\n", &options);
    options.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    assert_ws(input, "class C {\n    int[] f =\n    {1,2};\n    int[] g =\n            {1,  2};\n    void M() {\n        var l = new List<int>\n        {1,2};\n        var l2 = new List<int>\n            {1,  2};\n        var a = new int[]\n        {1,2};\n        var a2 = new int[]\n                {1 , 2};\n        int[] b =\n        {1,2};\n        var o = new C { A = 1 };\n        var c = new C {\n            Items =\n            {1,2},\n            Items2 =\n                {1 ,2},\n            Obj =\n            {A = 1},\n            Obj2 =\n              {A = 1,  B = 2},\n        };\n        var n = new[]\n        {1,2};\n        var m = new { A = 1 };\n        Span<int> s = stackalloc int[]\n        {1,2};\n        F(new List<int>\n        {1,2});\n    }\n}\n", &options);
    assert_ws(moved, "class C {\n    int[] f =\n  {1,2};\n    int[] P =>\n        new int[]\n        {1, 2};\n    void M() {\n        var l = new List<int>\n    {1,2};\n        var a = new int[]\n            {1,2};\n        int[] b =\n    {1,2};\n        var c = new C {\n            Items =\n              {1,2},\n            Obj =\n              {A = 1},\n        };\n        return new List<int>\n        {1, 2};\n        F(x,\n          new List<int>\n          {1,2});\n        F(x, new int[]\n        {1,2});\n        var e = x with { A = 1 };\n    }\n}\n", &options);
}

#[test]
fn lines_of_a_multi_line_interpolation_hole_move_with_their_anchor() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): the expression of a hole is
    // made of tokens for Roslyn, so a line starting inside it gets no line operation and
    // moves with the anchor of its statement, member, lambda or switch expression arm
    // (`AnchorIndentationFormattingRule`), raw and verbatim strings too; the literal text of
    // the string never moves.
    let mut options = test_options();
    assert_ws("class C\n{\n    void M()\n    {\n            var s = $\"a {\n                x +\n                y} b\";\n    var t = $\"a {x +\n        y} b\";\n            F($\"a {\n                Foo(1,\n                    2)} b\");\n        var r = $$\"\"\"\n            a {{\n                x +\n                y}} b\n            \"\"\";\n          var u = $@\"a {\n              x} b\";\n        if (c)\n                Log($\"{\n                    a}\");\n    }\n}\n", "class C\n{\n    void M()\n    {\n        var s = $\"a {x +\n            y} b\";\n        var t = $\"a {x +\n            y} b\";\n        F($\"a {Foo(1,\n                2)} b\");\n        var r = $$\"\"\"\n            a {{x +\n                y}} b\n            \"\"\";\n        var u = $@\"a {x} b\";\n        if (c)\n            Log($\"{a}\");\n    }\n}\n", &options);
    assert_ws("class C\n{\n    string P = $\"a {\n        x +\n            y} b\";\n    void M()\n    {\n            var r = $$\"\"\"\n                a {{x +\n                    y}} b\n                  literal\n                \"\"\";\n        var o = new C\n        {\n                A = $\"x {y +\n                    z} w\",\n        };\n        Run(() =>\n        {\n                var q = $\"x {y +\n                    z} w\";\n        });\n            var v = $@\"line1\n   literal {a +\n        b}\n  tail\";\n            var w = $\"a {F(\n                1)\n            } b\";\n            var n = $\"a {(c ? $\"in {d}\" :\n                \"e\")} b\";\n            var m = $\"a {x // c\n                + 1} b\";\n            var k = $\"a {x,5\n                } b\";\n        var sw = x switch\n        {\n                1 => $\"a {y +\n                    z}\",\n            _ => \"\"\n        };\n    }\n}\n", "class C\n{\n    string P = $\"a {x +\n            y} b\";\n    void M()\n    {\n        var r = $$\"\"\"\n                a {{x +\n                y}} b\n                  literal\n                \"\"\";\n        var o = new C\n        {\n            A = $\"x {y +\n                    z} w\",\n        };\n        Run(() =>\n        {\n            var q = $\"x {y +\n                z} w\";\n        });\n        var v = $@\"line1\n   literal {a +\n    b}\n  tail\";\n        var w = $\"a {F(\n            1)} b\";\n        var n = $\"a {(c ? $\"in {d}\" :\n            \"e\")} b\";\n        var m = $\"a {x // c\n            + 1} b\";\n        var k = $\"a {x,5} b\";\n        var sw = x switch\n        {\n            1 => $\"a {y +\n                z}\",\n            _ => \"\"\n        };\n    }\n}\n", &options);
    options.indent_style = IndentStyle::Tab;
    options.tab_width = 4;
    assert_ws("class C\n{\n    string P = $\"a {\n        x +\n            y} b\";\n    void M()\n    {\n            var r = $$\"\"\"\n                a {{x +\n                    y}} b\n                  literal\n                \"\"\";\n        var o = new C\n        {\n                A = $\"x {y +\n                    z} w\",\n        };\n        Run(() =>\n        {\n                var q = $\"x {y +\n                    z} w\";\n        });\n            var v = $@\"line1\n   literal {a +\n        b}\n  tail\";\n            var w = $\"a {F(\n                1)\n            } b\";\n            var n = $\"a {(c ? $\"in {d}\" :\n                \"e\")} b\";\n            var m = $\"a {x // c\n                + 1} b\";\n            var k = $\"a {x,5\n                } b\";\n        var sw = x switch\n        {\n                1 => $\"a {y +\n                    z}\",\n            _ => \"\"\n        };\n    }\n}\n", "class C\n{\n\tstring P = $\"a {x +\n\t\t\ty} b\";\n\tvoid M()\n\t{\n\t\tvar r = $$\"\"\"\n                a {{x +\n\t\t\t\ty}} b\n                  literal\n                \"\"\";\n\t\tvar o = new C\n\t\t{\n\t\t\tA = $\"x {y +\n\t\t\t\t\tz} w\",\n\t\t};\n\t\tRun(() =>\n\t\t{\n\t\t\tvar q = $\"x {y +\n\t\t\t\tz} w\";\n\t\t});\n\t\tvar v = $@\"line1\n   literal {a +\n\tb}\n  tail\";\n\t\tvar w = $\"a {F(\n\t\t\t1)} b\";\n\t\tvar n = $\"a {(c ? $\"in {d}\" :\n\t\t\t\"e\")} b\";\n\t\tvar m = $\"a {x // c\n\t\t\t+ 1} b\";\n\t\tvar k = $\"a {x,5} b\";\n\t\tvar sw = x switch\n\t\t{\n\t\t\t1 => $\"a {y +\n\t\t\t\tz}\",\n\t\t\t_ => \"\"\n\t\t};\n\t}\n}\n", &options);
}

#[test]
fn edges_of_a_frozen_collection_expression_move_with_their_anchor() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): Roslyn suppresses a multi-line
    // collection expression from `[` to `]`, but looks spacing suppression up
    // edge-exclusively (`FormattingContext.IsSpacingSuppressed`): the `[` line, the first
    // element after `[` and a `]` after an element have no line operation and move with
    // their anchor; elements after `,` and a `]` after a trailing `,` keep their place.
    // The `}` of `new[]` only moves with the alignment block relative to `new`'s line.
    let mut options = test_options();
    assert_ws("class C\n{\n    void M()\n    {\n            int[] z = [\n                1,\n                2\n            ];\n    int[] y = [\n        1, 2,\n        3\n    ];\n            F([\n                1, 2\n              ]);\n            var q = new List<int>\n            {\n                1,\n                2\n            };\n            var a = new int[]\n            {\n                1,\n                2\n            };\n            int[] b =\n            {\n                1,\n                2\n            };\n            var c = new C\n            {\n                Items =\n                {\n                    1,\n                    2\n                },\n            };\n            F(new[]\n            {\n                1,\n                2\n            });\n    }\n}\n", "class C\n{\n    void M()\n    {\n        int[] z = [\n            1,\n                2\n        ];\n        int[] y = [\n            1, 2,\n        3\n        ];\n        F([\n            1, 2\n          ]);\n        var q = new List<int>\n            {\n                1,\n                2\n            };\n        var a = new int[]\n        {\n                1,\n                2\n        };\n        int[] b =\n        {\n                1,\n                2\n            };\n        var c = new C\n        {\n            Items =\n                {\n                    1,\n                    2\n                },\n        };\n        F(new[]\n        {\n                1,\n                2\n            });\n    }\n}\n", &options);
    assert_ws("class C\n{\n      int[] P =>\n    [\n        1,\n        2\n    ];\n      int[] Q = [ // c\n        1,\n        2 ];\n    int[] M()\n    {\n            return [\n                1,\n                ..x,\n                [3,\n                 4],\n            ];\n    }\n    void N()\n    {\n            int[] a =\n            [\n                1,\n            ];\n            F(x => [\n                1,\n                2\n            ]);\n            var b = new C\n            {\n                X = [\n                    1,\n                    2\n                ],\n            };\n            G([[1,\n                2],\n              [3]]);\n    }\n}\n", "class C\n{\n    int[] P =>\n  [\n      1,\n        2\n  ];\n    int[] Q = [ // c\n      1,\n        2 ];\n    int[] M()\n    {\n        return [\n            1,\n                ..x,\n                [3,\n                 4],\n            ];\n    }\n    void N()\n    {\n        int[] a =\n        [\n            1,\n            ];\n        F(x => [\n            1,\n                2\n        ]);\n        var b = new C\n        {\n            X = [\n                1,\n                    2\n            ],\n        };\n        G([[1,\n                2],\n              [3]]);\n    }\n}\n", &options);
    options.indent_block_contents = false;
    assert_ws("class C\n{\n    List<int> L = new List<int> {\n        1, 2 };\n    int[] A = new int[] { 1,\n        2 };\n    object O => new {\n        A = 1, B = 2 };\n    C M1() => new C {\n            X = 1,\n        Y = 2\n    };\n    object M2()\n    {\n        return new C\n            {\n            X = 1,\n            };\n    }\n    object M3()\n    {\n        return new[] {\n            1,\n            2\n        };\n    }\n    void M4()\n    {\n        F(new C {\n            X = 1\n        }, new List<int>\n        {\n            1\n        });\n        F(a,\n            new\n            {\n                A = 1\n            });\n        var x = new Dictionary<string, int> {\n            [\"a\"] = 1,\n            [\"b\"] = 2,\n        };\n        var y = x with {\n            A = 1 };\n        int[] z = [\n            1,\n            2\n        ];\n        F([\n            1, 2\n          ]);\n        var w = new C\n        {\n            Items = { 1, 2 },\n            Sub = new C\n            {\n                X = 1,\n            },\n            List = new()\n            {\n                1\n            }\n        };\n    }\n}\n", "class C\n{\n    List<int> L = new List<int> {\n        1, 2 };\n    int[] A = new int[] { 1,\n        2 };\n    object O => new\n    {\n        A = 1,\n        B = 2\n    };\n    C M1() => new C\n    {\n        X = 1,\n        Y = 2\n    };\n    object M2()\n    {\n    return new C\n    {\n        X = 1,\n    };\n    }\n    object M3()\n    {\n    return new[] {\n            1,\n            2\n        };\n    }\n    void M4()\n    {\n    F(new C\n    {\n        X = 1\n    }, new List<int>\n        {\n            1\n        });\n    F(a,\n        new\n        {\n            A = 1\n        });\n    var x = new Dictionary<string, int>\n    {\n        [\"a\"] = 1,\n        [\"b\"] = 2,\n    };\n    var y = x with\n    {\n        A = 1\n    };\n    int[] z = [\n        1,\n            2\n    ];\n    F([\n        1, 2\n      ]);\n    var w = new C\n    {\n        Items = { 1, 2 },\n        Sub = new C\n        {\n            X = 1,\n        },\n        List = new()\n            {\n                1\n            }\n    };\n    }\n}\n", &options);
}

#[test]
fn body_of_a_lambda_whose_brace_starts_its_line_moves_after_the_anchors() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): the `{` of a lambda or
    // anonymous method body already on its own line gets no line operation and only moves
    // with its anchor. The statements of the body (at any depth) are first indented from
    // its original place, their continuation lines are anchored to them then, and the later
    // move of the body does not reach those lines (nor the `{` of a nested lambda).
    let mut options = test_options();
    assert_ws("class C\n{\n    void M()\n    {\n        Run(delegate\n        {\n            Run(delegate (int y)\n            {\n                return y;\n            });\n        });\n        Run(() =>\n        {\n            Run((int y) =>\n            {\n                return y;\n            });\n        });\n            Run(delegate\n            {\n                    Foo(1,\n                        2);\n            });\n      Run(() =>\n            {\n                  Foo(1,\n                      2);\n            });\n    }\n}\n", "class C\n{\n    void M()\n    {\n        Run(delegate\n        {\n            Run(delegate (int y)\n            {\n                return y;\n            });\n        });\n        Run(() =>\n        {\n            Run((int y) =>\n            {\n                return y;\n            });\n        });\n        Run(delegate\n        {\n            Foo(1,\n                    2);\n        });\n        Run(() =>\n              {\n                  Foo(1,\n                    2);\n              });\n    }\n}\n", &options);
    assert_ws("class C\n{\n    void M()\n    {\n            Run(() => {\n                    Foo(1,\n                        2);\n            });\n            Run(delegate {\n                    Foo(1,\n                        2);\n            });\n            Run(() =>\n            {\n                    if (x)\n                    {\n                            Foo(1,\n                                2);\n                    }\n                    var y = 1 +\n                        2;\n            });\n            F(a,\n              () =>\n              {\n                      Foo(1,\n                          2);\n              });\n    }\n}\n", "class C\n{\n    void M()\n    {\n        Run(() =>\n        {\n            Foo(1,\n                2);\n        });\n        Run(delegate\n        {\n            Foo(1,\n                2);\n        });\n        Run(() =>\n        {\n            if (x)\n            {\n                Foo(1,\n                        2);\n            }\n            var y = 1 +\n                    2;\n        });\n        F(a,\n          () =>\n          {\n              Foo(1,\n                      2);\n          });\n    }\n}\n", &options);
    options.indent_block_contents = false;
    assert_ws("class C\n{\n    void M()\n    {\n        Run(delegate\n        {\n            Run(delegate (int y)\n            {\n                return y;\n            });\n        });\n        Run(() =>\n        {\n            Run((int y) =>\n            {\n                return y;\n            });\n        });\n            Run(delegate\n            {\n                    Foo(1,\n                        2);\n            });\n      Run(() =>\n            {\n                  Foo(1,\n                      2);\n            });\n    }\n}\n", "class C\n{\n    void M()\n    {\n    Run(delegate\n    {\n    Run(delegate (int y)\n        {\n        return y;\n        });\n    });\n    Run(() =>\n    {\n    Run((int y) =>\n        {\n        return y;\n        });\n    });\n    Run(delegate\n    {\n    Foo(1,\n                2);\n    });\n    Run(() =>\n          {\n          Foo(1,\n                2);\n          });\n    }\n}\n", &options);
    options.indent_braces = true;
    assert_ws("class C\n{\n    void M()\n    {\n        Run(delegate\n        {\n            Run(delegate (int y)\n            {\n                return y;\n            });\n        });\n        Run(() =>\n        {\n            Run((int y) =>\n            {\n                return y;\n            });\n        });\n            Run(delegate\n            {\n                    Foo(1,\n                        2);\n            });\n      Run(() =>\n            {\n                  Foo(1,\n                      2);\n            });\n    }\n}\n", "class C\n    {\n    void M()\n        {\n    Run(delegate\n    {\n    Run(delegate (int y)\n        {\n        return y;\n            });\n        });\n    Run(() =>\n    {\n    Run((int y) =>\n        {\n        return y;\n        });\n    });\n    Run(delegate\n    {\n    Foo(1,\n                2);\n        });\n    Run(() =>\n          {\n          Foo(1,\n                2);\n          });\n        }\n    }\n", &options);
}

#[test]
fn collection_expression_edges_brace_after_a_lambda_and_moved_lambda_braces() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): an edge of a frozen collection
    // expression whose anchor does not move keeps its whitespace (tabs included), the
    // comments before an edge that moves get its indentation; the `}` of `new[]` on a line
    // starting with a lambda's `}` moves; a K&R lambda `{` moved to its own line is placed
    // before the anchors, so the move of the enclosing body reaches it.
    let mut options = test_options();
    assert_ws("class C\n{\n    void M()\n    {\n            int[] a = [\n                // one\n                /* two */\n                1,\n                2\n                // before close\n            ];\n            F([ // trailing\n                1\n            ]);\n    }\n}\n", "class C\n{\n    void M()\n    {\n        int[] a = [\n            // one\n            /* two */\n            1,\n                2\n        // before close\n        ];\n        F([ // trailing\n            1\n        ]);\n    }\n}\n", &options);
    options.indent_style = IndentStyle::Tab;
    options.tab_width = 4;
    assert_ws("class C\n{\n\tint[] A =\n\t[\n        // c\n        1,\n\t\t2\n        ];\n\tvoid M()\n\t{\n\t\tF(\n\t\t\t() =>\n\t\t\t{\n\t\t\t\tG();\n\t\t\t}, new[]\n\t\t\t{\n\t\t\t\t\t\"a\"\n\t\t\t});\n\t\tx\n\t\t\t.Configure(cfg => {\n\t\t\t\tcfg.Apply(context => {\n\t\t\t\t\treturn 1;\n\t\t\t\t});\n\t\t\t});\n\t}\n}\n", "class C\n{\n\tint[] A =\n\t[\n        // c\n        1,\n\t\t2\n\t\t];\n\tvoid M()\n\t{\n\t\tF(\n\t\t\t() =>\n\t\t\t{\n\t\t\t\tG();\n\t\t\t}, new[]\n\t\t\t{\n\t\t\t\t\t\"a\"\n\t\t\t});\n\t\tx\n\t\t\t.Configure(cfg =>\n\t\t\t{\n\t\t\t\tcfg.Apply(context =>\n\t\t\t\t{\n\t\t\t\t\treturn 1;\n\t\t\t\t});\n\t\t\t});\n\t}\n}\n", &options);
    options.indent_style = IndentStyle::Space;
    options.indent_size = 2;
    options.indent_braces = true;
    assert_ws("class C\n{\n\tint[] A =\n\t[\n        // c\n        1,\n\t\t2\n        ];\n\tvoid M()\n\t{\n\t\tF(\n\t\t\t() =>\n\t\t\t{\n\t\t\t\tG();\n\t\t\t}, new[]\n\t\t\t{\n\t\t\t\t\t\"a\"\n\t\t\t});\n\t\tx\n\t\t\t.Configure(cfg => {\n\t\t\t\tcfg.Apply(context => {\n\t\t\t\t\treturn 1;\n\t\t\t\t});\n\t\t\t});\n\t}\n}\n", "class C\n  {\n  int[] A =\n  [\n      // c\n      1,\n        2\n      ];\n  void M()\n    {\n    F(\n        () =>\n        {\n          G();\n        }, new[]\n        {\n                    \"a\"\n        });\n    x\n        .Configure(cfg =>\n        {\n          cfg.Apply(context =>\n          {\n            return 1;\n          });\n        });\n    }\n  }\n", &options);
}

#[test]
fn directive_expressions_follow_the_spacing_options_in_rewritten_spans() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): the misindented `x++;`
    // makes Roslyn rewrite the span, and `CSharpStructuredTriviaFormatEngine` spaces the
    // `#if`/`#elif` expressions with the user's options; `#line` and `#pragma` keep the
    // default spacing (their commas are not in argument lists).
    let input = "class C\n{\n    void M()\n    {\n        x++;\n#if(A)\n#elif(B)\n#elif ( (B) )\n#elif !(A)\n#elif A&&(B)\n#elif A\t||\tB\n#elif true==false\n#elif A  !=B\n#endif\n#line (1,1)-(1,100) 5 \"a.razor\"\n#pragma warning disable CS1,CS2\n          x++;\n    }\n}\n";
    let expected = |directives: &str| {
        format!("class C\n{{\n    void M()\n    {{\n        x++;\n{directives}#line (1, 1) - (1, 100) 5 \"a.razor\"\n#pragma warning disable CS1, CS2\n        x++;\n    }}\n}}\n")
    };
    assert_ws(
        input,
        &expected("#if (A)\n#elif (B)\n#elif ((B))\n#elif !(A)\n#elif A && (B)\n#elif A || B\n#elif true == false\n#elif A != B\n#endif\n"),
        &test_options(),
    );
    let mut options = test_options();
    options.space_between_parentheses = ParenthesesSpacing {
        expressions: true,
        ..ParenthesesSpacing::default()
    };
    assert_ws(
        input,
        &expected("#if ( A )\n#elif ( B )\n#elif ( ( B ) )\n#elif !( A )\n#elif A && ( B )\n#elif A || B\n#elif true == false\n#elif A != B\n#endif\n"),
        &options,
    );
    let mut options = test_options();
    options.space_between_parentheses = ParenthesesSpacing {
        control_flow_statements: true,
        type_casts: true,
        ..ParenthesesSpacing::default()
    };
    options.space_after_comma = false;
    options.space_before_comma = true;
    assert_ws(
        input,
        &expected("#if (A)\n#elif (B)\n#elif ((B))\n#elif !(A)\n#elif A && (B)\n#elif A || B\n#elif true == false\n#elif A != B\n#endif\n"),
        &options,
    );
    let mut options = test_options();
    options.space_around_binary_operators = BinaryOperatorSpacing::None;
    assert_ws(
        input,
        &expected("#if (A)\n#elif (B)\n#elif ((B))\n#elif !(A)\n#elif A&&(B)\n#elif A||B\n#elif true==false\n#elif A!=B\n#endif\n"),
        &options,
    );
    // `ignore` keeps the original widths, tabs written as spaces.
    let mut options = test_options();
    options.space_around_binary_operators = BinaryOperatorSpacing::Ignore;
    assert_ws(
        input,
        &expected("#if (A)\n#elif (B)\n#elif ((B))\n#elif !(A)\n#elif A&&(B)\n#elif A ||  B\n#elif true==false\n#elif A  !=B\n#endif\n"),
        &options,
    );
    let mut options = test_options();
    options.space_after_keywords_in_control_flow_statements = false;
    assert_ws(
        input,
        &expected("#if(A)\n#elif (B)\n#elif ((B))\n#elif !(A)\n#elif A && (B)\n#elif A || B\n#elif true == false\n#elif A != B\n#endif\n"),
        &options,
    );
}

#[test]
fn token_after_the_close_brace_of_a_block_type_or_accessor_goes_on_a_new_line() {
    // Verified with `dotnet format whitespace`: `TokenBasedFormattingRule` asks for a line
    // break after a `}` that does not close an expression, unless a suppress operation that
    // was on one line holds the gap (`if (a) { F(); }` is a statement on one line, the gap
    // after it is not).
    let options = test_options();
    assert_ws(
        "class C\n{\n    void M(bool a)\n    {\n        if (a) { F(); } F();\n        if (a)\n        {\n            F();\n        } F();\n    }\n    void F() { }\n}\n",
        "class C\n{\n    void M(bool a)\n    {\n        if (a) { F(); }\n        F();\n        if (a)\n        {\n            F();\n        }\n        F();\n    }\n    void F() { }\n}\n",
        &options,
    );
    assert_ws(
        "class A { } class B { }\nclass D\n{\n    void M() { } void N() { }\n    int P { get; set; } int Q;\n    int R { get; set; } = 3;\n}\n",
        "class A { }\nclass B { }\nclass D\n{\n    void M() { }\n    void N() { }\n    int P { get; set; }\n    int Q;\n    int R { get; set; } = 3;\n}\n",
        &options,
    );
    assert_ws(
        "class C\n{\n    int P\n    {\n        get { return 1; } set { }\n    }\n    event System.Action E\n    {\n        add { } remove { }\n    }\n    void M()\n    {\n        void L() { } L();\n        checked { F(); } unchecked { F(); }\n        { F(); } F();\n        lock (this) { } F();\n    }\n    void F() { }\n}\n",
        "class C\n{\n    int P\n    {\n        get { return 1; }\n        set { }\n    }\n    event System.Action E\n    {\n        add { }\n        remove { }\n    }\n    void M()\n    {\n        void L() { }\n        L();\n        checked { F(); }\n        unchecked { F(); }\n        { F(); }\n        F();\n        lock (this) { }\n        F();\n    }\n    void F() { }\n}\n",
        &options,
    );
}

#[test]
fn roslyn_formats_the_trivia_before_frozen_initializers_like_other_trivia() {
    // Checked with dotnet format whitespace (SDK 10.0.401). The gap before a collection expression's [ is not spacing-suppressed (only between its brackets): when CodeShapeAnalyzer formats its comments or directives, [ keeps its column and its whitespace is rewritten; the gap before a brace initializer's { is suppressed and kept; comments at their statement's column move when the trivia is formatted (tabs).
    {
    let options = test_options();
    assert_ws(
        "class C\n{\n\tint[] a =\n\t// c\n\t{\n\t\t1,\n\t\t// d\n\t\t2,\n\t};\n\tint[] b =\n\t\t// c\n\t[\n\t\t1,\n\t];\n\tint[] e =\n    // c\n\t  [\n\t\t1,\n\t];\n\tList<int> f = new List<int>\n#if X\n#endif\n\t{\n\t\t1,\n\t};\n    int[] g =\n    /* c */\t[\n\t\t1,\n\t];\n    int[] h =\n    // c\n    \t[\n\t\t1,\n\t];\n}\n",
        "class C\n{\n    int[] a =\n\t// c\n\t{\n        1,\n\t\t// d\n\t\t2,\n    };\n    int[] b =\n    // c\n    [\n        1,\n    ];\n    int[] e =\n      // c\n      [\n        1,\n    ];\n    List<int> f = new List<int>\n#if X\n#endif\n\t{\n        1,\n    };\n    int[] g =\n    /* c */\t[\n        1,\n    ];\n    int[] h =\n        // c\n        [\n        1,\n    ];\n}\n",
        &options,
    );
    }
    {
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    assert_ws(
        "class C\n{\n\tint[] a =\n\t// c\n\t{\n\t\t1,\n\t\t// d\n\t\t2,\n\t};\n\tint[] b =\n\t\t// c\n\t[\n\t\t1,\n\t];\n\tint[] e =\n    // c\n\t  [\n\t\t1,\n\t];\n\tList<int> f = new List<int>\n#if X\n#endif\n\t{\n\t\t1,\n\t};\n    int[] g =\n    /* c */\t[\n\t\t1,\n\t];\n    int[] h =\n    // c\n    \t[\n\t\t1,\n\t];\n}\n",
        "class C\n{\n\tint[] a =\n\t// c\n\t{\n\t\t1,\n\t\t// d\n\t\t2,\n\t};\n\tint[] b =\n\t// c\n\t[\n\t\t1,\n\t];\n\tint[] e =\n\t  // c\n\t  [\n\t\t1,\n\t];\n\tList<int> f = new List<int>\n#if X\n#endif\n\t{\n\t\t1,\n\t};\n\tint[] g =\n\t/* c */    [\n\t\t1,\n\t];\n\tint[] h =\n\t\t// c\n\t\t[\n\t\t1,\n\t];\n}\n",
        &options,
    );
    }
    {
    let mut options = test_options();
    options.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    assert_ws(
        "class C\n{\n\tint[] a =\n\t// c\n\t{\n\t\t1,\n\t\t// d\n\t\t2,\n\t};\n\tint[] b =\n\t\t// c\n\t[\n\t\t1,\n\t];\n\tint[] e =\n    // c\n\t  [\n\t\t1,\n\t];\n\tList<int> f = new List<int>\n#if X\n#endif\n\t{\n\t\t1,\n\t};\n    int[] g =\n    /* c */\t[\n\t\t1,\n\t];\n    int[] h =\n    // c\n    \t[\n\t\t1,\n\t];\n}\n",
        "class C {\n    int[] a =\n\t// c\n\t{\n        1,\n\t\t// d\n\t\t2,\n    };\n    int[] b =\n    // c\n    [\n        1,\n    ];\n    int[] e =\n      // c\n      [\n        1,\n    ];\n    List<int> f = new List<int>\n#if X\n#endif\n\t{\n        1,\n    };\n    int[] g =\n    /* c */\t[\n        1,\n    ];\n    int[] h =\n        // c\n        [\n        1,\n    ];\n}\n",
        &options,
    );
    }
    {
    let options = test_options();
    assert_ws(
        "class C\n{\n    int[] b =\n        // c\n    [\n        1,\n    ];\n    int[] e =\n    // c\n        [\n        1,\n    ];\n    int[] h =\n            // c\n          [\n        1,\n    ];\n    void M()\n    {\n        F(\n            // c\n            [\n                1,\n            ]);\n        F(\n  // c\n\t\t\t[\n                1,\n            ]);\n        int[] x =\n#if X\n#endif\n          // c\n\t\t\t[\n                1,\n            ];\n    }\n}\n",
        "class C\n{\n    int[] b =\n    // c\n    [\n        1,\n    ];\n    int[] e =\n    // c\n        [\n        1,\n    ];\n    int[] h =\n          // c\n          [\n        1,\n    ];\n    void M()\n    {\n        F(\n            // c\n            [\n                1,\n            ]);\n        F(\n            // c\n            [\n                1,\n            ]);\n        int[] x =\n#if X\n#endif\n            // c\n            [\n                1,\n            ];\n    }\n}\n",
        &options,
    );
    }
    {
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    assert_ws(
        "class C\n{\n    int[] b =\n        // c\n    [\n        1,\n    ];\n    int[] e =\n    // c\n        [\n        1,\n    ];\n    int[] h =\n            // c\n          [\n        1,\n    ];\n    void M()\n    {\n        F(\n            // c\n            [\n                1,\n            ]);\n        F(\n  // c\n\t\t\t[\n                1,\n            ]);\n        int[] x =\n#if X\n#endif\n          // c\n\t\t\t[\n                1,\n            ];\n    }\n}\n",
        "class C\n{\n\tint[] b =\n\t// c\n\t[\n\t\t1,\n\t];\n\tint[] e =\n\t\t// c\n\t\t[\n\t\t1,\n\t];\n\tint[] h =\n\t\t  // c\n\t\t  [\n\t\t1,\n\t];\n\tvoid M()\n\t{\n\t\tF(\n\t\t\t// c\n\t\t\t[\n\t\t\t\t1,\n\t\t\t]);\n\t\tF(\n\t\t\t// c\n\t\t\t[\n\t\t\t\t1,\n\t\t\t]);\n\t\tint[] x =\n#if X\n#endif\n\t\t\t// c\n\t\t\t[\n\t\t\t\t1,\n\t\t\t];\n\t}\n}\n",
        &options,
    );
    }
    {
    let options = test_options();
    assert_ws(
        "class C\n{\n\tvoid M()\n\t{\n\t\tint x =\n\t\t// c\n\t\t\t1;\n\t\tint y = 1\n\t\t// c\n\t\t\t+ 2;\n\t\tint[] z =\n\t\t// c\n\t\t\t[\n\t\t\t1];\n\t}\n}\n",
        "class C\n{\n    void M()\n    {\n        int x =\n            // c\n            1;\n        int y = 1\n            // c\n            + 2;\n        int[] z =\n            // c\n            [\n            1];\n    }\n}\n",
        &options,
    );
    }
    {
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    assert_ws(
        "class C\n{\n\tvoid M()\n\t{\n\t\tint x =\n\t\t// c\n\t\t\t1;\n\t\tint y = 1\n\t\t// c\n\t\t\t+ 2;\n\t\tint[] z =\n\t\t// c\n\t\t\t[\n\t\t\t1];\n\t}\n}\n",
        "class C\n{\n\tvoid M()\n\t{\n\t\tint x =\n\t\t\t// c\n\t\t\t1;\n\t\tint y = 1\n\t\t\t// c\n\t\t\t+ 2;\n\t\tint[] z =\n\t\t\t// c\n\t\t\t[\n\t\t\t1];\n\t}\n}\n",
        &options,
    );
    }
    {
    let options = test_options();
    assert_ws(
        "class C\n{\n    int[] g =\n    /* c */\t[\n\t\t1,\n\t];\n    int[] h =\n\t/* c */\t[\n\t\t1,\n\t];\n    int[] i = /* c */\t[\n\t\t1,\n\t];\n    int[] j =\n    /* c */\t[1];\n}\n",
        "class C\n{\n    int[] g =\n    /* c */\t[\n        1,\n    ];\n    int[] h =\n    /* c */    [\n        1,\n    ];\n    int[] i = /* c */\t[\n        1,\n    ];\n    int[] j =\n    /* c */\t[1];\n}\n",
        &options,
    );
    }
    {
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    assert_ws(
        "class C\n{\n    int[] g =\n    /* c */\t[\n\t\t1,\n\t];\n    int[] h =\n\t/* c */\t[\n\t\t1,\n\t];\n    int[] i = /* c */\t[\n\t\t1,\n\t];\n    int[] j =\n    /* c */\t[1];\n}\n",
        "class C\n{\n\tint[] g =\n\t/* c */    [\n\t\t1,\n\t];\n\tint[] h =\n\t/* c */    [\n\t\t1,\n\t];\n\tint[] i = /* c */\t[\n\t\t1,\n\t];\n\tint[] j =\n\t/* c */    [1];\n}\n",
        &options,
    );
    }
    {
    let options = test_options();
    assert_ws(
        "class C\n{\n    void M()\n    {\n        int a = 1 +\n\t\t/* c */\t2;\n        int b = 1 +\n        /* c */\t2;\n        int d = 1 + \n        /* c */\t2;\n        F(1,\n\t\t\t/* c */\t2);\n    }\n}\n",
        "class C\n{\n    void M()\n    {\n        int a = 1 +\n        /* c */    2;\n        int b = 1 +\n        /* c */\t2;\n        int d = 1 +\n        /* c */    2;\n        F(1,\n            /* c */    2);\n    }\n}\n",
        &options,
    );
    }
    {
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    assert_ws(
        "class C\n{\n    void M()\n    {\n        int a = 1 +\n\t\t/* c */\t2;\n        int b = 1 +\n        /* c */\t2;\n        int d = 1 + \n        /* c */\t2;\n        F(1,\n\t\t\t/* c */\t2);\n    }\n}\n",
        "class C\n{\n\tvoid M()\n\t{\n\t\tint a = 1 +\n\t\t/* c */    2;\n\t\tint b = 1 +\n\t\t/* c */    2;\n\t\tint d = 1 +\n\t\t/* c */    2;\n\t\tF(1,\n\t\t\t/* c */    2);\n\t}\n}\n",
        &options,
    );
    }
}

#[test]
fn array_initializer_open_braces_move_with_their_statement() {
    // Checked with dotnet format whitespace (SDK 10.0.401). The { of an array initializer (x =\n{) or of new[] moves with the anchor of its statement or member, alone (contents and } stay); new[] on a continuation line moves both braces with its line, like new int[].
    {
    let options = test_options();
    assert_ws(
        "class C\n{\n      static readonly string[] A =\n         {\n            \"a\", \"b\",\n         };\n      int[] P { get; } =\n         {\n            1,\n         };\n      void M()\n      {\n            int[] x =\n               {\n                  1,\n               }, y =\n                  {\n                     2\n                  };\n            var z = new[]\n               {\n                  1,\n               };\n            int[] w = new int[]\n               {\n                  1,\n               };\n      }\n}\n",
        "class C\n{\n    static readonly string[] A =\n       {\n            \"a\", \"b\",\n         };\n    int[] P { get; } =\n       {\n            1,\n         };\n    void M()\n    {\n        int[] x =\n           {\n                  1,\n               }, y =\n              {\n                     2\n                  };\n        var z = new[]\n           {\n                  1,\n               };\n        int[] w = new int[]\n           {\n                  1,\n           };\n    }\n}\n",
        &options,
    );
    }
    {
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    assert_ws(
        "class C\n{\n      static readonly string[] A =\n         {\n            \"a\", \"b\",\n         };\n      int[] P { get; } =\n         {\n            1,\n         };\n      void M()\n      {\n            int[] x =\n               {\n                  1,\n               }, y =\n                  {\n                     2\n                  };\n            var z = new[]\n               {\n                  1,\n               };\n            int[] w = new int[]\n               {\n                  1,\n               };\n      }\n}\n",
        "class C\n{\n\tstatic readonly string[] A =\n\t   {\n\t\t\t\"a\", \"b\",\n\t\t };\n\tint[] P { get; } =\n\t   {\n\t\t\t1,\n\t\t };\n\tvoid M()\n\t{\n\t\tint[] x =\n\t\t   {\n\t\t\t\t  1,\n\t\t\t   }, y =\n\t\t\t  {\n\t\t\t\t\t 2\n\t\t\t\t  };\n\t\tvar z = new[]\n\t\t   {\n\t\t\t\t  1,\n\t\t\t   };\n\t\tint[] w = new int[]\n\t\t   {\n\t\t\t\t  1,\n\t\t   };\n\t}\n}\n",
        &options,
    );
    }
    {
    let options = test_options();
    assert_ws(
        "class C\n{\n      void M()\n      {\n            F(1,\n               new[]\n                  {\n                     1,\n                  });\n            var o = new D\n               {\n                  Items =\n                     {\n                        1, 2\n                     },\n               };\n            int[] r = // c\n               {\n                  1\n               };\n            F(new[] {\n                  1 });\n      }\n      [A(new[]\n         {\n            1\n         })]\n      int Z;\n}\n",
        "class C\n{\n    void M()\n    {\n        F(1,\n           new[]\n              {\n                     1,\n              });\n        var o = new D\n        {\n            Items =\n                     {\n                        1, 2\n                     },\n        };\n        int[] r = // c\n           {\n                  1\n               };\n        F(new[] {\n                  1 });\n    }\n    [A(new[]\n       {\n            1\n         })]\n    int Z;\n}\n",
        &options,
    );
    }
    {
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    assert_ws(
        "class C\n{\n      void M()\n      {\n            F(1,\n               new[]\n                  {\n                     1,\n                  });\n            var o = new D\n               {\n                  Items =\n                     {\n                        1, 2\n                     },\n               };\n            int[] r = // c\n               {\n                  1\n               };\n            F(new[] {\n                  1 });\n      }\n      [A(new[]\n         {\n            1\n         })]\n      int Z;\n}\n",
        "class C\n{\n\tvoid M()\n\t{\n\t\tF(1,\n\t\t   new[]\n\t\t\t  {\n\t\t\t\t\t 1,\n\t\t\t  });\n\t\tvar o = new D\n\t\t{\n\t\t\tItems =\n\t\t\t\t\t {\n\t\t\t\t\t\t1, 2\n\t\t\t\t\t },\n\t\t};\n\t\tint[] r = // c\n\t\t   {\n\t\t\t\t  1\n\t\t\t   };\n\t\tF(new[] {\n\t\t\t\t  1 });\n\t}\n\t[A(new[]\n\t   {\n\t\t\t1\n\t\t })]\n\tint Z;\n}\n",
        &options,
    );
    }
    {
    let options = test_options();
    assert_ws(
        "class C\n{\n      static List<int> L = new List<int>\n         {\n            1,\n         };\n      void M()\n      {\n            var o = new List<int>\n               {\n                  1,\n               };\n            F(1,\n               new List<int>\n                  {\n                     1,\n                  });\n            var z = new[]\n               {\n                  1,\n               };\n      }\n}\n",
        "class C\n{\n    static List<int> L = new List<int>\n         {\n            1,\n         };\n    void M()\n    {\n        var o = new List<int>\n               {\n                  1,\n               };\n        F(1,\n           new List<int>\n              {\n                     1,\n              });\n        var z = new[]\n           {\n                  1,\n               };\n    }\n}\n",
        &options,
    );
    }
    {
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    assert_ws(
        "class C\n{\n      static List<int> L = new List<int>\n         {\n            1,\n         };\n      void M()\n      {\n            var o = new List<int>\n               {\n                  1,\n               };\n            F(1,\n               new List<int>\n                  {\n                     1,\n                  });\n            var z = new[]\n               {\n                  1,\n               };\n      }\n}\n",
        "class C\n{\n\tstatic List<int> L = new List<int>\n\t\t {\n\t\t\t1,\n\t\t };\n\tvoid M()\n\t{\n\t\tvar o = new List<int>\n\t\t\t   {\n\t\t\t\t  1,\n\t\t\t   };\n\t\tF(1,\n\t\t   new List<int>\n\t\t\t  {\n\t\t\t\t\t 1,\n\t\t\t  });\n\t\tvar z = new[]\n\t\t   {\n\t\t\t\t  1,\n\t\t\t   };\n\t}\n}\n",
        &options,
    );
    }
}

#[test]
fn comments_before_a_moving_token_move_with_it() {
    // Checked with dotnet format whitespace (SDK 10.0.401). Comments at their base indentation before a continuation token stay only while that token does not move: a token that moves gets its trivia formatted (ComplexTrivia.WithIndentation), comments at its column.
    {
    let options = test_options();
    assert_ws(
        "class C\n{\n   void M()\n   {\n      var t = new Faker()\n         //a\n         //b\n         .A()\n         // c\n         .B();\n      var u = F(1,\n         // d\n         2);\n   }\n}\n",
        "class C\n{\n    void M()\n    {\n        var t = new Faker()\n           //a\n           //b\n           .A()\n           // c\n           .B();\n        var u = F(1,\n           // d\n           2);\n    }\n}\n",
        &options,
    );
    }
    {
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    assert_ws(
        "class C\n{\n   void M()\n   {\n      var t = new Faker()\n         //a\n         //b\n         .A()\n         // c\n         .B();\n      var u = F(1,\n         // d\n         2);\n   }\n}\n",
        "class C\n{\n\tvoid M()\n\t{\n\t\tvar t = new Faker()\n\t\t   //a\n\t\t   //b\n\t\t   .A()\n\t\t   // c\n\t\t   .B();\n\t\tvar u = F(1,\n\t\t   // d\n\t\t   2);\n\t}\n}\n",
        &options,
    );
    }
    {
    let options = test_options();
    assert_ws(
        "class C\n{\n    void M()\n    {\n        var t = new Faker()\n            //a\n            .A()\n                // c\n            .B();\n        var u = F(1,\n            // d\n            2);\n    }\n}\n",
        "class C\n{\n    void M()\n    {\n        var t = new Faker()\n            //a\n            .A()\n            // c\n            .B();\n        var u = F(1,\n            // d\n            2);\n    }\n}\n",
        &options,
    );
    }
    {
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    assert_ws(
        "class C\n{\n    void M()\n    {\n        var t = new Faker()\n            //a\n            .A()\n                // c\n            .B();\n        var u = F(1,\n            // d\n            2);\n    }\n}\n",
        "class C\n{\n\tvoid M()\n\t{\n\t\tvar t = new Faker()\n\t\t\t//a\n\t\t\t.A()\n\t\t\t// c\n\t\t\t.B();\n\t\tvar u = F(1,\n\t\t\t// d\n\t\t\t2);\n\t}\n}\n",
        &options,
    );
    }
}

#[test]
fn blank_lines_of_a_moving_block_comment_are_emptied() {
    // Checked with dotnet format whitespace (SDK 10.0.401). When a block comment moves, ReindentStartOfXmlDocumentationComment empties its whitespace-only lines; a comment that stays (after a token on its line) keeps them.
    {
    let options = test_options();
    assert_ws(
        "class C\n{\n      /*\n        a\n      \n\t\n        b\n   \n      */\n      void M()\n      {\n            int x; /* p\n            \n               q */\n      }\n    /*\n      \n    */\n    int Y;\n}\n",
        "class C\n{\n    /*\n      a\n\n\n      b\n\n    */\n    void M()\n    {\n        int x; /* p\n            \n               q */\n    }\n    /*\n      \n    */\n    int Y;\n}\n",
        &options,
    );
    }
    {
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    assert_ws(
        "class C\n{\n      /*\n        a\n      \n\t\n        b\n   \n      */\n      void M()\n      {\n            int x; /* p\n            \n               q */\n      }\n    /*\n      \n    */\n    int Y;\n}\n",
        "class C\n{\n\t/*\n\t  a\n\n\n\t  b\n\n\t*/\n\tvoid M()\n\t{\n\t\tint x; /* p\n            \n               q */\n\t}\n\t/*\n      \n    */\n\tint Y;\n}\n",
        &options,
    );
    }
}

#[test]
fn regions_are_reformatted_whenever_roslyn_formats_their_trivia() {
    // As for a folder with no project: no preprocessor symbols. Checked with dotnet format whitespace (SDK 10.0.401). A #region in disabled code keeps its column (LineColumnRule.Preserve) but its whitespace is written again when the trivia is formatted (always with tabs, or for a tab in it); with tabs an #endregion at its own base indentation still takes its #region's.
    {
    let mut options = test_options();
    options.preprocessor_symbols = Some(Vec::new());
    assert_ws(
        "namespace N\n{\n    class C\n    {\n        #region A\n        void M() { }\n    }\n    #endregion\n#if X\n    class D\n    {\n        #region B\n        void M() { }\n\t\t#endregion\n    }\n#endif\n    class E\n    {\n        #region C\n        void M() { }\n        #endregion\n    }\n}\n",
        "namespace N\n{\n    class C\n    {\n        #region A\n        void M() { }\n    }\n        #endregion\n#if X\n    class D\n    {\n        #region B\n        void M() { }\n        #endregion\n    }\n#endif\n    class E\n    {\n        #region C\n        void M() { }\n        #endregion\n    }\n}\n",
        &options,
    );
    }
    {
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    options.preprocessor_symbols = Some(Vec::new());
    assert_ws(
        "namespace N\n{\n    class C\n    {\n        #region A\n        void M() { }\n    }\n    #endregion\n#if X\n    class D\n    {\n        #region B\n        void M() { }\n\t\t#endregion\n    }\n#endif\n    class E\n    {\n        #region C\n        void M() { }\n        #endregion\n    }\n}\n",
        "namespace N\n{\n\tclass C\n\t{\n\t\t#region A\n\t\tvoid M() { }\n\t}\n\t\t#endregion\n#if X\n    class D\n    {\n\t\t#region B\n        void M() { }\n\t\t#endregion\n    }\n#endif\n\tclass E\n\t{\n\t\t#region C\n\t\tvoid M() { }\n\t\t#endregion\n\t}\n}\n",
        &options,
    );
    }
}

#[test]
fn directives_are_formatted_in_every_span_roslyn_formats_with_tabs() {
    // Checked with dotnet format whitespace (SDK 10.0.401): with tabs, every span of comments or directives before a token starting a line is formatted, so its directives lose their trailing whitespace even when nothing else changes.
    {
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    options.preprocessor_symbols = Some(Vec::new());
    assert_ws(
        "class C\n{\n\tvoid M()\n\t{\n#if X  \n\t\tint a;\n#endif  \n\t\tint b; // c  \n#pragma warning disable CS1  \n\t\tint d;\n\t}\n#if Y\n    int E;\n#endif    \n}\n",
        "class C\n{\n\tvoid M()\n\t{\n#if X\n\t\tint a;\n#endif\n\t\tint b; // c  \n#pragma warning disable CS1\n\t\tint d;\n\t}\n#if Y\n    int E;\n#endif\n}\n",
        &options,
    );
    }
}

#[test]
fn implicit_array_braces_move_with_the_line_of_new() {
    // Checked with dotnet format whitespace (SDK 10.0.401): the braces of new[] move with the line of new, its } only when that line does not start the statement.
    {
    let options = test_options();
    assert_ws(
        "class C\n{\n      void M()\n      {\n            F(\n               () =>\n               {\n                  G();\n               }, new[]\n               {\n                  \"a\",\n               });\n      }\n}\n",
        "class C\n{\n    void M()\n    {\n        F(\n           () =>\n           {\n               G();\n           }, new[]\n           {\n                  \"a\",\n           });\n    }\n}\n",
        &options,
    );
    }
    {
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    assert_ws(
        "class C\n{\n      void M()\n      {\n            F(\n               () =>\n               {\n                  G();\n               }, new[]\n               {\n                  \"a\",\n               });\n      }\n}\n",
        "class C\n{\n\tvoid M()\n\t{\n\t\tF(\n\t\t   () =>\n\t\t   {\n\t\t\t   G();\n\t\t   }, new[]\n\t\t   {\n\t\t\t\t  \"a\",\n\t\t   });\n\t}\n}\n",
        &options,
    );
    }
}

#[test]
fn format_pragma_regions_keep_their_directives_with_tabs() {
    // Checked with dotnet format whitespace (SDK 10.0.401): with tabs, directives in a #pragma warning disable format region keep their trailing whitespace.
    {
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    options.preprocessor_symbols = Some(Vec::new());
    assert_ws(
        "class C\n{\n#pragma warning disable format \n\tint a;  \n#if X  \n#endif  \n\tint b;\n#pragma warning restore format  \n#if Y  \n#endif  \n\tint c;\n}\n",
        "class C\n{\n#pragma warning disable format \n\tint a;  \n#if X  \n#endif  \n\tint b;\n#pragma warning restore format  \n#if Y  \n#endif  \n\tint c;\n}\n",
        &options,
    );
    }
}

#[test]
fn tabs_before_directive_comments_in_rewritten_spans_become_spaces() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): a tab in the whitespace
    // before a directive's `//` comment makes Roslyn format it (`ShouldFormatSingleLine`).
    // The whitespace is measured from the original column after the token before the span
    // plus the formatted directive's width, and the comment gets as many trailing spaces as
    // the original whitespace and comment were wide.
    let input = "#define X\t// c\n#nullable enable\t// c\n  class C\n{\n    void M()\n    {\n\tint  x = 1;\n#if A\t// c\n#endif\n          x++;\n        x++;\n#region\t// c\n#endregion\t// d\n#region R\t// c\n#endregion R\t// d\n#error\t// c\n#warning x\t// c\n#warning\t// c\n#foo\t// c\n#if A\t// c  \n#endif\n#pragma warning disable\t// c\n#undef X\t// c\n  #if (A||B)\t//\tc\n#endif\n#if A /* c */\t// d\n#endif\n#if A // c\t\n#endif\n          x++;\n    }\n}\n";
    let expected = "#define X   // c       \n#nullable enable    // c        \nclass C\n{\n    void M()\n    {\n        int x = 1;\n#if A    // c       \n#endif\n        x++;\n        x++;\n        #region // c     \n        #endregion  // d      \n        #region R\t// c\n        #endregion R\t// d\n#error  // c      \n#warning x\t// c\n#warning    // c        \n# foo   // c        \n#if A   // c           \n#endif\n#pragma warning disable // c     \n#undef X    // c        \n#if (A || B)    //\tc         \n#endif\n#if A /* c */\t// d\n#endif\n#if A // c\t\n#endif\n        x++;\n    }\n}\n";
    let mut options = test_options();
    options.preprocessor_symbols = Some(Vec::new());
    assert_ws(input, expected, &options);
}

#[test]
fn binary_operators_join_operators_when_the_tokens_stay_the_same() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): with
    // `csharp_space_around_binary_operators = none`, `a-- - b` becomes `a---b`, which still
    // lexes as `a` `--` `-` `b` (the lexer reads the longest operator).
    let mut options = test_options();
    options.space_around_binary_operators = BinaryOperatorSpacing::None;
    assert_ws(
        "class C\n{\n    void M()\n    {\n        var y3 = a-- - b;\n        var y4 = a++ + b;\n        var y6 = c && &d;\n        var y8 = a * *p;\n    }\n}\n",
        "class C\n{\n    void M()\n    {\n        var y3 = a---b;\n        var y4 = a+++b;\n        var y6 = c&&&d;\n        var y8 = a**p;\n    }\n}\n",
        &options,
    );
}

#[test]
fn binary_operators_none_joins_operators_into_other_tokens_like_dotnet_format() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): with
    // `csharp_space_around_binary_operators = none` Roslyn removes the space next to a
    // binary operator even when the tokens then lex differently (`2 - -b` -> `2--b`), also
    // inside interpolation holes; not in `#pragma warning disable format` regions, across
    // lines or around a comment. Two unary operators keep their space (`- -b`).
    let mut options = test_options();
    options.space_around_binary_operators = BinaryOperatorSpacing::None;
    let input = "class C\n{\n    void M()\n    {\n        var x1 = 2 - -b;\n        var x3 = 2 - --b;\n        var x5 = c & &d;\n        var x7 = a - - -b;\n        var x8 = a- -b;\n        var y5 = a-- - -b;\n        var x2 = a - /*c*/ -b;\n        var x3 = a -\n            -b;\n        M(a - -b, a + +b);\n#pragma warning disable format\n        var y1 = a - -b;\n#pragma warning restore format\n        var y2 = $\"{a - -b} {a + b}\";\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        var x1 = 2--b;\n        var x3 = 2---b;\n        var x5 = c&&d;\n        var x7 = a-- -b;\n        var x8 = a--b;\n        var y5 = a----b;\n        var x2 = a- /*c*/ -b;\n        var x3 = a-\n            -b;\n        M(a--b, a++b);\n#pragma warning disable format\n        var y1 = a - -b;\n#pragma warning restore format\n        var y2 = $\"{a--b} {a+b}\";\n    }\n}\n";
    assert_eq!(format_str(input, &options).formatted, expected);
    // The default spacing keeps the tokens.
    let kept = "class C\n{\n    void M()\n    {\n        var x1 = 2 - -b;\n        var y2 = $\"{a - -b}\";\n    }\n}\n";
    assert_ws(kept, kept, &test_options());
}

#[test]
fn if_groups_and_regions_must_nest_like_roslyns_directive_parser() {
    // Verified with `dotnet format whitespace --folder` (no symbols defined): a `#region`
    // opened in `#if false` makes the next `#endif` a bad directive, so the rest of the
    // file stays inactive and its regions keep their indentation; an `#endregion` that
    // closes no region is a bad directive at column 0, and Roslyn's walk back over the
    // trivia of a `#region` skips bad directives.
    let mut options = test_options();
    options.preprocessor_symbols = Some(Vec::new());
    assert_ws(
        "class C\n{\n#if false\n#region T\n#endif\n            #region U\n    int x;\n            #endregion\n#if false\n    #endregion\n#endif\n            #region W\n    int y;\n            #endregion\n}\n",
        "class C\n{\n#if false\n#region T\n#endif\n            #region U\n    int x;\n            #endregion\n#if false\n#endregion\n#endif\n#region W\n    int y;\n            #endregion\n}\n",
        &options,
    );
    assert_ws(
        "class C\n{\n#if true\n    void M()\n    {\n          #region A\n        int  a;\n#elif X\n          #endregion\n#endif\n          #endregion\n        int  b;\n    }\n#endif\n}\n",
        "class C\n{\n#if true\n    void M()\n    {\n        #region A\n        int a;\n#elif X  \n        #endregion\n#endif\n#endregion\n        int b;\n    }\n#endif\n}\n",
        &options,
    );
}

#[test]
fn text_after_a_bad_elif_is_rewritten_like_disabled_text() {
    // Verified with `dotnet format whitespace --folder`: the text after a bad `#elif` is
    // disabled text, which a rewritten span always formats (the whitespace before it keeps
    // its width unless it holds a tab, and spaces as wide as the original text follow it);
    // other bad directives keep their text.
    let mut options = test_options();
    options.preprocessor_symbols = Some(Vec::new());
    assert_ws(
        "class C\n{\n    void M()\n    {\n#if true\n        #region A\n        int  a;\n#elif X\n#elif  X  \n#elif (A||B)\n#elif X // c\n#elif X\t// c\n#elif\tX\n#else\n#else  // c\n#else X\n#endif X\n#endif // c\n#endif\n#foo bar\n#foo  bar  \n          int  b;\n        #endregion\n#endif\n    }\n}\n",
        "class C\n{\n    void M()\n    {\n#if true\n        #region A\n        int a;\n#elif X  \n#elif  X       \n#elif (A||B)       \n#elif X // c       \n#elif X\t// c       \n#elif    X    \n#else\n#else  // c\n#else X\n#endif X\n#endif // c\n#endif\n# foo bar\n# foo  bar  \n        int b;\n        #endregion\n#endif\n    }\n}\n",
        &options,
    );
}

#[test]
fn with_tabs_spans_touching_suppressed_regions_are_not_rewritten() {
    // Verified with `dotnet format whitespace` (`indent_style = tab`): the spans holding
    // `#pragma warning disable/restore format` are suppressed and keep their directives'
    // trailing whitespace; another directive's span is rewritten.
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    options.preprocessor_symbols = Some(Vec::new());
    let input = "class C\n{\n\tint x;\n#pragma warning disable format \n\tint  y;\n#pragma warning restore format \n\tint z;\n#pragma warning disable X  \n\tint w;\n}\n";
    let expected = "class C\n{\n\tint x;\n#pragma warning disable format \n\tint  y;\n#pragma warning restore format \n\tint z;\n#pragma warning disable X\n\tint w;\n}\n";
    assert_ws(input, expected, &options);
}

#[test]
fn only_block_comments_that_move_get_the_platform_newline_inside() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401) on macOS: in rewritten spans
    // the line breaks inside a block comment change only when the comment moves
    // (`TryFormatMultiLineCommentTrivia` reindents its lines); with `indent_style = tab`
    // every span with a comment before a line start is rewritten.
    let mut options = test_options();
    options.end_of_line = csfmt_config::EndOfLine::Preserve;
    options.rewritten_whitespace_newline = Some("\n");
    assert_eq!(
        format_str("class C\r\n{\r\n      /* a\r\n         b */\r\n    int y;\r\n    /* c\r\n       d */\r\n      int z;\r\n    int w; /* e\r\n  f */\r\n      int v;\r\n}\r\n", &options).formatted,
        "class C\r\n{\n    /* a\n       b */\n    int y;\n    /* c\r\n       d */\n    int z;\r\n    int w; /* e\r\n  f */\n    int v;\r\n}\r\n"
    );
    options.indent_style = IndentStyle::Tab;
    assert_eq!(
        format_str("class C\r\n{\r\n\tint x; // t\r\n\t/* a\r\n\t   b */\r\n\tint y;\r\n#if A\r\n\tint z;\r\n#endif\r\n}\r\n// end\r\n", &options).formatted,
        "class C\r\n{\r\n\tint x; // t\n\t/* a\r\n\t   b */\n\tint y;\n#if A\r\n\tint z;\n#endif\r\n}\n// end\n"
    );
}

#[test]
fn close_brace_of_an_expression_or_before_a_continuation_keeps_the_next_token() {
    // Verified with `dotnet format whitespace`: no line break after the `}` of an
    // initializer, nor before `;`, an argument's `,` or `)`, and a statement on one line
    // suppresses the others (`? () => { } : null`).
    let input = "class C\n{\n    void M()\n    {\n        System.Action a = () => { F(); }; G(() => { F(); }, 1);\n        var b = new[] { () => { }, () => { } };\n        G(delegate { F(); });\n        var c = a == null ? () => { } : null;\n        G(() => { F(); }\n        );\n    }\n    void F() { }\n    void G(object o, int i = 0) { }\n}\n";
    assert_ws(input, input, &test_options());
}

#[test]
fn token_moved_after_a_lambda_body_takes_the_indentation_of_its_indent_blocks() {
    // Verified with `dotnet format whitespace`: the `)` of a tuple and the `:` of a
    // conditional get the `} *` line operation (the `)` of an argument list does not).
    let input = "class C\n{\n    void M(bool a)\n    {\n        var t = (1,\n            () => { });\n        var u = (1,\n            () => { }\n            );\n        G(() =>\n        {\n        }\n            );\n        var x = a\n            ? () => { }\n              : null;\n    }\n    void G(params object[] o) { }\n}\n";
    let expected = "class C\n{\n    void M(bool a)\n    {\n        var t = (1,\n            () => { }\n        );\n        var u = (1,\n            () => { }\n        );\n        G(() =>\n        {\n        }\n            );\n        var x = a\n            ? () => { }\n        : null;\n    }\n    void G(params object[] o) { }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn whitespace_after_a_missing_token_is_rewritten_with_one_line_break_more() {
    // Verified with `dotnet format whitespace`: `a\n        F();` has a missing identifier
    // and `;` after `a`. Roslyn counts the line break before them in the whitespace before
    // `F` too, and writes that whitespace out again when it cannot use it as it is.
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    options.tab_width = 4;
    assert_ws(
        "class C\n{\n    void M(object a)\n    {\n        a\n        F();\n    }\n}\n",
        "class C\n{\n\tvoid M(object a)\n\t{\n\t\ta\n\n\t\tF();\n\t}\n}\n",
        &options,
    );
    assert_ws(
        "class C\n{\n    int M(object a)\n    {\n        return 1\n        }\n    void N()\n    {\n    }\n}\n",
        "class C\n{\n\tint M(object a)\n\t{\n\t\treturn 1\n\n\t\t}\n\tvoid N()\n\t{\n\t}\n}\n",
        &options,
    );
    // Spaces then a tab in one whitespace trivia are used as they are with tabs.
    assert_ws(
        "class C\n{\n    int M(object a)\n    {\n        a\n  \tF();\n    }\n}\n",
        "class C\n{\n\tint M(object a)\n\t{\n\t\ta\n  \tF();\n\t}\n}\n",
        &options,
    );
    let options = test_options();
    // A tab with spaces indentation (one tab is `tab_width` columns) and whitespace before
    // a line break.
    assert_ws(
        "class C\n{\n    int M(object a)\n    {\n        a\n  \tF();\n    }\n}\n",
        "class C\n{\n    int M(object a)\n    {\n        a\n\n      F();\n    }\n}\n",
        &options,
    );
    assert_ws(
        "class C\n{\n    int M(object a)\n    {\n        a\n    \n        F();\n    }\n}\n",
        "class C\n{\n    int M(object a)\n    {\n        a\n\n\n        F();\n    }\n}\n",
        &options,
    );
    // Whitespace Roslyn can use as it is stays.
    let unchanged = "class C\n{\n    void M(object a)\n    {\n        a\n\n        F();\n    }\n}\n";
    assert_ws(unchanged, unchanged, &options);
}

#[test]
fn close_brace_before_while_or_a_parenthesized_expression_follows_the_close_brace_rule() {
    // Verified with `dotnet format whitespace`: with
    // `csharp_preserve_single_line_statements = false` no other rule splits two statements
    // after a `}`: `} while` gets no line break (the do-while case of
    // `TokenBasedFormattingRule`), and the `(` of a parenthesized expression gets one (only
    // its `)` is exempt).
    let mut options = test_options();
    options.preserve_single_line_statements = false;
    assert_ws(
        "class C\n{\n    void M(bool a)\n    {\n        while (a) { } while (a) { }\n    }\n}\n",
        "class C\n{\n    void M(bool a)\n    {\n        while (a)\n        { } while (a)\n        { }\n    }\n}\n",
        &options,
    );
    assert_ws(
        "class C\n{\n    void M(bool a)\n    {\n        { } while (a) F();\n    }\n}\n",
        "class C\n{\n    void M(bool a)\n    {\n        { } while (a)\n            F();\n    }\n}\n",
        &options,
    );
    assert_ws(
        "class C\n{\n    void M(bool a)\n    {\n        { } (a ? this : null).F();\n    }\n}\n",
        "class C\n{\n    void M(bool a)\n    {\n        { }\n        (a ? this : null).F();\n    }\n}\n",
        &options,
    );
}

#[test]
fn members_in_a_namespace_are_parsed_like_roslyn() {
    // Verified with `dotnet format whitespace`. Roslyn's `ParseNamespaceBody` reads anything
    // but a using, a namespace or a type as a member: methods and fields in a namespace are
    // formatted as members. The template's `$` cannot start a type, so it is skipped;
    // `(BenchmarkName)` is an incomplete member (its one-element tuple type has errors, so
    // `{` does not start a property) and the `{` after it is skipped, which leaves the
    // methods in the namespace.
    let options = test_options();
    assert_ws(
        "using System;\nusing BenchmarkDotNet;\nusing BenchmarkDotNet.Attributes;\n\nnamespace _BenchmarkProjectName_\n{\n#if(config)\n    [Config(typeof(BenchmarkConfig))]\n#endif\n    public class $(BenchmarkName)\n    {\n        [Benchmark]\n        public void Scenario1()\n        {\n            // Implement your benchmark here\n        }\n\n        [Benchmark]\n        public void Scenario2()\n        {\n            // Implement your benchmark here\n        }\n    }\n}\n",
        "using System;\nusing BenchmarkDotNet;\nusing BenchmarkDotNet.Attributes;\n\nnamespace _BenchmarkProjectName_\n{\n#if(config)\n    [Config(typeof(BenchmarkConfig))]\n#endif\n    public class $(BenchmarkName)\n    {\n        [Benchmark]\n    public void Scenario1()\n    {\n        // Implement your benchmark here\n    }\n\n    [Benchmark]\n    public void Scenario2()\n    {\n        // Implement your benchmark here\n    }\n}\n}\n",
        &options,
    );
    assert_ws(
        "namespace N\n{\n    void M()\n    {\n    }\n    int  x;\n    class D { }\n}\n",
        "namespace N\n{\n    void M()\n    {\n    }\n    int x;\n    class D { }\n}\n",
        &options,
    );
    assert_ws(
        "namespace N\n{\n    class D { } $ \n    int  y;\n}\n",
        "namespace N\n{\n    class D { } $ \n    int y;\n}\n",
        &options,
    );
    // After a type, an incomplete member is kept; before any member, what cannot start a
    // member after it (`{`) makes it skipped tokens (`ReduceIncompleteMembers`). Either way
    // the `}` after the skipped `{` closes the namespace.
    assert_ws(
        "namespace N\n{\n    class D { }\n    (A) {\n    }\n    void M()   { }\n}\n",
        "namespace N\n{\n    class D { }\n    (A) {\n    }\nvoid M() { }\n}\n",
        &options,
    );
    assert_ws(
        "namespace N\n{\n    (A)\n    {\n    }\n    void M()\n    {\n    }\n}\n",
        "namespace N\n{\n    (A)\n    {\n    }\nvoid M()\n{\n}\n}\n",
        &options,
    );
    // With a modifier, `(A) {` is a property with a missing name.
    let property = "class C\n{\n    (A) {\n    }\n    public (A) { get; }\n}\n";
    assert_ws(property, property, &options);
}

#[test]
fn a_member_modifier_ends_the_statements_of_a_block_like_roslyn() {
    // Verified with `dotnet format whitespace`. Roslyn's `ParseStatements` stops at a token
    // that cannot start a statement but can start a member of the enclosing namespace or
    // type (`IsTerminator`): the block gets a missing `}` and the rest is read as members.
    let options = test_options();
    assert_ws(
        "class C\n{\n    void M()\n    {\n        public int  x;\n    }\n}\n",
        "class C\n{\n    void M()\n    {\n        public int x;\n}\n}\n",
        &options,
    );
    // An accessor list stops there too.
    assert_ws(
        "class C\n{\n    int P\n    {\n        get\n        {\n            public int  x;\n        }\n    }\n}\n",
        "class C\n{\n    int P\n    {\n        get\n        {\n            public int x;\n}\n    }\n}\n",
        &options,
    );
    // A method in a namespace (here a `union` declaration Roslyn 10.0.401 does not know).
    assert_ws(
        "namespace N\n{\n    public record UnionMember();\n\n    public readonly union GeneratedUnionType(UnionMember, int)\n    {\n        public override string ToString() => $\"{nameof(GeneratedUnionType)}\";\n    }\n\n    [Union]\n    public class CustomUnionType\n    {\n    }\n}\n",
        "namespace N\n{\n    public record UnionMember();\n\n    public readonly union GeneratedUnionType(UnionMember, int)\n    {\n        public override string ToString() => $\"{nameof(GeneratedUnionType)}\";\n}\n\n[Union]\npublic class CustomUnionType\n{\n}\n}\n",
        &options,
    );
    // `namespace` ends the type too; its contents are left alone.
    let nested_namespace = "class C\n{\n    void M()\n    {\n        namespace X { }\n    }\n}\n";
    assert_ws(nested_namespace, nested_namespace, &options);
    // Modifiers of local functions and local constants start statements.
    assert_ws(
        "class C\n{\n    void M()\n    {\n        static int L() => 1;\n        const int  K = 1;\n        extern static void E();\n    }\n}\n",
        "class C\n{\n    void M()\n    {\n        static int L() => 1;\n        const int K = 1;\n        extern static void E();\n    }\n}\n",
        &options,
    );
}

#[test]
fn lambda_and_anonymous_method_parameter_lists_follow_declaration_options() {
    // Verified with `dotnet format whitespace`: SpacingFormattingRule spaces the inside of any
    // ParameterList by the method declaration options, lambdas and anonymous methods included.
    let input = "class C\n{\n    void M()\n    {\n        F((a, b) => a);\n        F(() => 1);\n        F(delegate () { });\n        F(delegate (int x) { });\n        F(async (x) => x);\n        F(static () => 1);\n        F(int (x) => x);\n        F((ref int x) => x);\n    }\n}\n";
    let mut opts = test_options();
    opts.space_between_method_declaration_parameter_list_parentheses = true;
    let expected = "class C\n{\n    void M( )\n    {\n        F(( a, b ) => a);\n        F(() => 1);\n        F(delegate () { });\n        F(delegate ( int x ) { });\n        F(async ( x ) => x);\n        F(static () => 1);\n        F(int ( x ) => x);\n        F(( ref int x ) => x);\n    }\n}\n";
    // (`void M()` takes the empty-list option, off here.)
    let expected = expected.replace("void M( )", "void M()");
    assert_ws(input, &expected, &opts);

    let mut opts = test_options();
    opts.space_between_method_declaration_empty_parameter_list_parentheses = true;
    let expected = "class C\n{\n    void M( )\n    {\n        F((a, b) => a);\n        F(( ) => 1);\n        F(delegate ( ) { });\n        F(delegate (int x) { });\n        F(async (x) => x);\n        F(static ( ) => 1);\n        F(int (x) => x);\n        F((ref int x) => x);\n    }\n}\n";
    assert_ws(input, expected, &opts);
}

#[test]
fn explicit_interface_specifier_dot_ignores_dot_options() {
    // Verified with `dotnet format whitespace`: the `.` ending an explicit interface specifier
    // is no member access or qualified name dot; the dots inside the specifier name are.
    let input = "class C : System.IDisposable\n{\n    void System.IDisposable.Dispose() { }\n    int IFoo.P { get; }\n    int IFoo<int>.Q => 1;\n    event System.EventHandler IFoo.E { add { } remove { } }\n    int IFoo.this[int i] => i;\n    public static C IFoo.operator +(C a, C b) => a;\n    System.String P2 => null;\n    void M() { _ = this.P.ToString(); }\n}\n";
    let mut opts = test_options();
    opts.space_after_dot = true;
    opts.space_before_dot = true;
    let expected = "class C : System . IDisposable\n{\n    void System . IDisposable.Dispose() { }\n    int IFoo.P { get; }\n    int IFoo<int>.Q => 1;\n    event System . EventHandler IFoo.E { add { } remove { } }\n    int IFoo.this[int i] => i;\n    public static C IFoo.operator +(C a, C b) => a;\n    System . String P2 => null;\n    void M() { _ = this . P . ToString(); }\n}\n";
    assert_ws(input, expected, &opts);
}

#[test]
fn member_binding_dot_apart_from_its_question_mark_ignores_dot_options() {
    // Verified with `dotnet format whitespace`: `x?\n.M` and `x? .M` bind a member
    // (MemberBindingExpression), whose dot takes no space whatever the dot options say.
    let input = "class C\n{\n    void M()\n    {\n        _ = a?\n            .Where(x => x.Ignored)\n            .Select(x => x);\n        _ = a? .b;\n    }\n}\n";
    let mut opts = test_options();
    opts.space_after_dot = true;
    opts.space_before_dot = true;
    let expected = "class C\n{\n    void M()\n    {\n        _ = a?\n            .Where(x => x . Ignored)\n            . Select(x => x);\n        _ = a?.b;\n    }\n}\n";
    assert_ws(input, expected, &opts);
}

#[test]
fn collection_expression_brackets_follow_square_bracket_options() {
    // Verified with `dotnet format whitespace`: SpacingFormattingRule's list rules space a
    // collection expression's `[` after `(` / `[` by `BeforeOpenSquareBracket`, its inside by
    // `WithinSquareBrackets` / `BetweenEmptySquareBrackets`.
    let input = "class C\n{\n    void M()\n    {\n        a = [];\n        a = [1, 2];\n        a = [[1], [2]];\n        a = [.. b, 3];\n        F(['_'], s);\n        a = ([1, 2]);\n        a = cond ? [1] : [];\n    }\n}\n";
    let mut opts = test_options();
    opts.space_between_square_brackets = true;
    let expected = "class C\n{\n    void M()\n    {\n        a = [];\n        a = [ 1, 2 ];\n        a = [[ 1 ], [ 2 ] ];\n        a = [ .. b, 3 ];\n        F([ '_' ], s);\n        a = ([ 1, 2 ]);\n        a = cond ? [ 1 ] : [];\n    }\n}\n";
    assert_ws(input, expected, &opts);

    let mut opts = test_options();
    opts.space_between_empty_square_brackets = true;
    let expected = "class C\n{\n    void M()\n    {\n        a = [ ];\n        a = [1, 2];\n        a = [[1], [2]];\n        a = [.. b, 3];\n        F(['_'], s);\n        a = ([1, 2]);\n        a = cond ? [1] : [ ];\n    }\n}\n";
    assert_ws(input, expected, &opts);

    let mut opts = test_options();
    opts.space_before_open_square_brackets = true;
    let expected = "class C\n{\n    void M()\n    {\n        a = [];\n        a = [1, 2];\n        a = [ [1], [2]];\n        a = [.. b, 3];\n        F(['_'], s);\n        a = ([1, 2]);\n        a = cond ? [1] : [];\n    }\n}\n";
    assert_ws(input, expected, &opts);
}

#[test]
fn conditional_element_access_takes_before_open_square_bracket() {
    // Verified with `dotnet format whitespace`: `x?[0]` is a `?` and the `[` of a bracketed
    // argument list, spaced by `csharp_space_before_open_square_brackets`.
    let input = "class C\n{\n    void M()\n    {\n        _ = x?[0];\n        _ = x?[0]?[1];\n        _ = x? [0];\n    }\n}\n";
    let mut opts = test_options();
    opts.space_before_open_square_brackets = true;
    let expected = "class C\n{\n    void M()\n    {\n        _ = x? [0];\n        _ = x? [0]? [1];\n        _ = x? [0];\n    }\n}\n";
    assert_ws(input, expected, &opts);
    assert_ws(input, "class C\n{\n    void M()\n    {\n        _ = x?[0];\n        _ = x?[0]?[1];\n        _ = x?[0];\n    }\n}\n", &test_options());
}

#[test]
fn parenthesized_simple_name_before_bracket_is_an_element_access() {
    // Verified with `dotnet format whitespace`: Roslyn's ScanCast does not let `[` follow an
    // ambiguous `(x)` or `(A.B)` (an element access), only a clear type (`(int[])[1, 2]`).
    let input = "class C\n{\n    void M()\n    {\n        _ = (x)[0];\n        _ = (A.B)[0];\n        _ = (List<int>)[1];\n        _ = (int[])[1, 2];\n    }\n}\n";
    let mut opts = test_options();
    opts.space_before_open_square_brackets = true;
    let expected = "class C\n{\n    void M()\n    {\n        _ = (x) [0];\n        _ = (A.B) [0];\n        _ = (List<int>)[1];\n        _ = (int [])[1, 2];\n    }\n}\n";
    assert_ws(input, expected, &opts);
    let mut opts = test_options();
    opts.space_between_parentheses.expressions = true;
    let expected = "class C\n{\n    void M()\n    {\n        _ = ( x )[0];\n        _ = ( A.B )[0];\n        _ = (List<int>)[1];\n        _ = (int[])[1, 2];\n    }\n}\n";
    assert_ws(input, expected, &opts);
}

#[test]
fn invocation_of_an_invocation_takes_method_call_name_option() {
    // Verified with `dotnet format whitespace`: every ArgumentList `(` of an invocation takes
    // `AfterMethodCallName`, after a `)` too.
    let input = "class C\n{\n    void M()\n    {\n        _ = GetOrAdd(type)();\n        _ = f()(1)(2);\n        _ = (x as Func<int>)();\n        _ = ((Func<int>)x)();\n        _ = M(x)[0];\n    }\n}\n";
    let mut opts = test_options();
    opts.space_between_method_call_name_and_open_parenthesis = true;
    let expected = "class C\n{\n    void M()\n    {\n        _ = GetOrAdd (type) ();\n        _ = f () (1) (2);\n        _ = (x as Func<int>) ();\n        _ = ((Func<int>)x) ();\n        _ = M (x)[0];\n    }\n}\n";
    assert_ws(input, expected, &opts);
}

#[test]
fn checked_expression_parentheses_ignore_expression_option() {
    // Verified with `dotnet format whitespace`: a CheckedExpression's parentheses take no
    // parenthesis option; the parenthesized expressions inside do.
    let input = "class C\n{\n    void M()\n    {\n        _ = unchecked((long)x);\n        _ = unchecked((hash * 397) ^ b);\n        _ = checked(a + b);\n    }\n}\n";
    let mut opts = test_options();
    opts.space_between_parentheses.expressions = true;
    let expected = "class C\n{\n    void M()\n    {\n        _ = unchecked((long)x);\n        _ = unchecked(( hash * 397 ) ^ b);\n        _ = checked(a + b);\n    }\n}\n";
    assert_ws(input, expected, &opts);
}

#[test]
fn extension_block_keyword_takes_no_space_before_its_parameter_list() {
    // Verified with `dotnet format whitespace`: the declaration name option applies after an
    // identifier or type parameter list; after `extension` TokenBasedFormattingRule removes
    // the space.
    let input = "static class C\n{\n    extension (IMock mock)\n    {\n    }\n    extension<T>(T x)\n    {\n    }\n}\n";
    let mut opts = test_options();
    opts.space_between_method_declaration_name_and_open_parenthesis = true;
    let expected = "static class C\n{\n    extension(IMock mock)\n    {\n    }\n    extension<T> (T x)\n    {\n    }\n}\n";
    assert_ws(input, expected, &opts);
    let expected = "static class C\n{\n    extension(IMock mock)\n    {\n    }\n    extension<T>(T x)\n    {\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn function_pointer_parameter_list_follows_declaration_parentheses_option() {
    // Verified with `dotnet format whitespace`: SpacingFormattingRule spaces the inside of a
    // FunctionPointerParameterList by `WithinMethodDeclarationParenthesis`.
    let input = "unsafe class C\n{\n    delegate*<int, void> a;\n    delegate* unmanaged[Cdecl]<int, void> b;\n    delegate* managed<List<int>, void> c;\n    delegate*<void> d;\n    void M(delegate*<ref int, in int, int> f) { }\n}\n";
    let mut opts = test_options();
    opts.space_between_method_declaration_parameter_list_parentheses = true;
    let expected = "unsafe class C\n{\n    delegate*< int, void > a;\n    delegate* unmanaged[Cdecl]< int, void > b;\n    delegate* managed< List<int>, void > c;\n    delegate*< void > d;\n    void M( delegate*< ref int, in int, int > f ) { }\n}\n";
    assert_ws(input, expected, &opts);
}

#[test]
fn makeref_reftype_and_refvalue_ignore_method_call_options() {
    // Verified with `dotnet format whitespace`: MakeRef/RefType/RefValueExpression are no
    // invocations, so no method call or comma option applies to their parentheses.
    let input = "class C\n{\n    void M()\n    {\n        F(__makeref (x), __reftype( r ), __refvalue(r, int));\n    }\n}\n";
    let mut opts = test_options();
    opts.space_between_method_call_name_and_open_parenthesis = true;
    opts.space_between_method_call_parameter_list_parentheses = true;
    opts.space_after_comma = false;
    opts.space_before_comma = true;
    let expected = "class C\n{\n    void M ()\n    {\n        F ( __makeref(x) ,__reftype(r) ,__refvalue(r, int) );\n    }\n}\n";
    assert_ws(input, &expected.replace("void M ()", "void M()"), &opts);
}

#[test]
fn anonymous_method_with_modifiers_is_parsed_and_spaced() {
    // Verified with `dotnet format whitespace`: `async delegate () { }` is an anonymous method;
    // the comma and parentheses around it take their options.
    let input = "class C\n{\n    void M()\n    {\n        F(async delegate () { await T(); }, 1);\n        F(static delegate (int x) { return; });\n    }\n}\n";
    let mut opts = test_options();
    opts.space_between_method_call_parameter_list_parentheses = true;
    opts.space_between_method_declaration_parameter_list_parentheses = true;
    opts.space_before_comma = true;
    opts.space_after_comma = false;
    let expected = "class C\n{\n    void M()\n    {\n        F( async delegate () { await T(); } ,1 );\n        F( static delegate ( int x ) { return; } );\n    }\n}\n";
    assert_ws(input, expected, &opts);
}

#[test]
fn conditional_element_access_keeps_its_spacing_in_an_ignored_declaration() {
    // Verified with `dotnet format whitespace`: SuppressVariableDeclaration suppresses the
    // `BeforeOpenSquareBracket` space of `x?[0]` inside a local declaration.
    let input = "class C\n{\n    void M()\n    {\n        var v = x?[0];\n        _ = x?[0];\n    }\n}\n";
    let mut opts = test_options();
    opts.space_before_open_square_brackets = true;
    opts.space_around_declaration_statements = DeclarationStatementSpacing::Ignore;
    let expected = "class C\n{\n    void M()\n    {\n        var v = x?[0];\n        _ = x? [0];\n    }\n}\n";
    assert_ws(input, expected, &opts);
}

#[test]
fn type_and_block_with_missing_close_brace_indent_their_contents() {
    // Verified with `dotnet format whitespace`: a brace pair whose `}` is missing still
    // indents its contents (Roslyn's `IsValidBracketOrBracePair` accepts a missing `}`).
    let input = "class C\n{\nvoid M()\n{\nif (x) {\nF();\n}\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        if (x)\n        {\n            F();\n        }\n    }\n";
    assert_ws(input, expected, &test_options());
    let input = "namespace N;\nclass C\n{\nvoid M()\n{\nF();\n}\n";
    let expected = "namespace N;\n\nclass C\n{\n    void M()\n    {\n        F();\n    }\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn members_after_a_type_in_a_namespace_move_into_it() {
    // Verified with `dotnet format whitespace`: Roslyn's `ParseNamespaceBody` moves the
    // type-only members that follow a type into it; the type's `}` becomes skipped trivia and
    // the type takes the namespace's `}`.
    let input = "namespace N\n{\n    class C\n    {\n        int a;\n    }\n    void M()\n    {\n        F();\n    }\n    int P { get; set; }\n}\n";
    let expected = "namespace N\n{\n    class C\n    {\n        int a;\n    }\n    void M()\n        {\n            F();\n        }\n        int P { get; set; }\n    }\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn members_after_a_type_in_a_file_scoped_namespace_move_into_it() {
    // Verified with `dotnet format whitespace`: a doc comment before a moved member is
    // indented with it.
    let input = "namespace N;\n\nclass C\n{\n    void A()\n    {\n    }\n}\n\nvoid B()\n{\n    if (x)\n    {\n        F();\n    }\n}\n\n/// <summary>doc</summary>\nint Z => 1;\n\nclass D\n{\n}\n";
    let expected = "namespace N;\n\nclass C\n{\n    void A()\n    {\n    }\n}\n\nvoid B()\n    {\n        if (x)\n        {\n            F();\n        }\n    }\n\n    /// <summary>doc</summary>\n    int Z => 1;\n\nclass D\n{\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn top_level_members_with_modifiers_are_parsed_like_roslyn() {
    // Verified with `dotnet format whitespace`: a method with modifiers at the top level is a
    // local function statement, fields and properties stay members, and without the unions
    // language version `public union U(int?, int);` is a method whose parameters have no names.
    let input = "using System;\n[A] public void F() {  }\npublic int X;\npublic int P { get; set; }\npublic union U(int?, int);\nclass C { }\n";
    let expected = "using System;\n[A] public void F() { }\npublic int X;\npublic int P { get; set; }\npublic union U(int?, int);\nclass C { }\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn parameters_without_names_keep_their_spacing() {
    // Verified with `dotnet format whitespace`: the gap before a missing parameter name is
    // left as written.
    let input = "class C\n{\n    void M(int  , string )\n    {\n    }\n    void N(Foo  , Bar )\n    {\n    }\n}\n";
    assert_ws(input, input, &test_options());
}

#[test]
fn union_declaration_is_a_method_with_missing_parameter_names() {
    // Verified with `dotnet format whitespace`: the attributes of `public union Outer(...)`
    // after `[A] public class Data { }` belong to a member Roslyn moves into the namespace's
    // last type (missing parameter names keep the method from being a valid member).
    let input = "namespace N;\n\n[A]\n[UnionTag<int>(0)]\npublic union IntOrString(int, string);\n\n[A]\npublic class Data\n{\n}\n\n[A]\n[UnionTag<IntOrString>(0)]\n[UnionTag<Windows>(1)]\npublic union Outer(IntOrString, Windows);\n\npublic class P { }\n";
    let expected = "namespace N;\n\n[A]\n[UnionTag<int>(0)]\npublic union IntOrString(int, string);\n\n[A]\npublic class Data\n{\n}\n\n[A]\n    [UnionTag<IntOrString>(0)]\n    [UnionTag<Windows>(1)]\n    public union Outer(IntOrString, Windows);\n\npublic class P { }\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn members_after_a_type_at_the_top_level_move_into_it() {
    // Verified with `dotnet format whitespace`: the type then misses its `}` (no namespace
    // `}` to take); `public int X;` right after the type's `}` is moved too.
    let input = "class C\n{\n}\npublic int X;\n  public int Y { get; }\nclass D { }\n";
    let expected = "class C\n{\n}\npublic int X;\n    public int Y { get; }\nclass D { }\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn stray_close_brace_in_a_type_ends_it() {
    // Verified with `dotnet format whitespace`: the members after the stray `}` are top-level
    // members, and the last `}` is skipped text.
    let input = "class C\n{\n    int x;\n    }\n    public int P { get; }\n}\n";
    assert_ws(input, input, &test_options());
}

#[test]
fn comment_after_a_skipped_close_brace_is_left_as_written() {
    // Verified with `dotnet format whitespace`: the type's `}` is skipped trivia of the moved
    // method, and the comment after it in that trivia keeps its column.
    let input = "namespace N\n{\n    class C\n    {\n    }\n      // lead\n    void M() { }\n}\n";
    let expected = "namespace N\n{\n    class C\n    {\n    }\n      // lead\n    void M() { }\n    }\n";
    assert_ws(input, expected, &test_options());
    let input = "namespace N\n{\n    class C\n    {\n    }\n        void M()\n    {\n    F();\n    }\n\n    // comment\n    public int X;\n    class D\n    {\n        void N() { }\n    }\n}\n";
    let expected = "namespace N\n{\n    class C\n    {\n    }\n        void M()\n        {\n            F();\n        }\n\n        // comment\n        public int X;\n    class D\n    {\n        void N() { }\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn semicolon_separates_initializer_and_enum_members() {
    // Verified with `dotnet format whitespace`: in object and collection initializers and
    // enums Roslyn takes a `;` for the `,` (`EatTokenEvenWithIncorrectKind`) and spaces it
    // like one.
    let input = "class C\n{\n    void M()\n    {\n        var x = new Foo { A = 1;B = 2 };\n        var y = new Foo { A = 1 ;  B = 2; };\n        var z = new List<int> { 1; 2 };\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        var x = new Foo { A = 1; B = 2 };\n        var y = new Foo { A = 1; B = 2; };\n        var z = new List<int> { 1; 2 };\n    }\n}\n";
    assert_ws(input, expected, &test_options());
    let input = "enum E { A;B ; C }\nenum F\n{\n    A;\n    B;\n}\n";
    let expected = "enum E { A; B; C }\nenum F\n{\n    A;\n    B;\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn semicolon_after_a_member_body_belongs_to_the_member() {
    // Verified with `dotnet format whitespace`: Roslyn eats a `;` after the block of a method
    // or the accessor list of a property into the member, not after a local function's.
    let input = "class C\n{\n    void M() { }  ;\n    int P { get; }  ;\n    void N()\n    {\n        void L() { };\n    }\n}\n";
    let expected = "class C\n{\n    void M() { };\n    int P { get; };\n    void N()\n    {\n        void L() { }\n        ;\n    }\n}\n";
    assert_ws(input, expected, &test_options());
    // The anonymous object ends at its `;` (no `;` separator there), and the method takes
    // the `;` after its `}`.
    let input = "class C\n{\n    void M()\n    {\n        var x = new { A = 1; B = 2 };\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        var x = new { A = 1; B = 2 };\n}\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn accessor_list_with_missing_close_brace_stops_at_a_member() {
    // Verified with `dotnet format whitespace`: `SkipBadAccessorListTokens` stops at a token
    // that can start a member, and the accessor list misses its `}`.
    let input = "class C\n{\n    int P { get; set;\n    void M() { }\n}\n";
    let expected = "class C\n{\n    int P\n    {\n        get; set;\n    void M() { }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn question_after_an_array_type_is_joined_to_it() {
    // Verified with `dotnet format whitespace`: "No space between an array type and ?"
    // (`TokenBasedFormattingRule`, `ForceSpaces`) also applies to a conditional's `?`, and
    // joins the lines.
    let input = "class C\n{\n    object M(int[] x) => e is int[]\n        ? 1\n        : new int[3]  ? x?[0] : null;\n}\n";
    let expected = "class C\n{\n    object M(int[] x) => e is int[]? 1\n        : new int[3]? x?[0] : null;\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn question_before_a_bracket_starts_a_conditional_when_a_colon_follows() {
    // Verified with `dotnet format whitespace`: `c ?[1] : [2]` is a conditional whose
    // when-true part is a collection expression, while `c ? x?[0] : 1` keeps the conditional
    // access (`containsTernaryCollectionToReinterpret`).
    let input = "class C\n{\n    object M(bool c, int[] x)\n    {\n        int[] a = c ?[1] : [2];\n        int[] b = c?[1, 2] :[];\n        var d = c ? x?[0] : 1;\n        var e = c ? d ?[1] : [2] : null;\n        return F(c ?[1] : [2], x?[1]);\n    }\n}\n";
    let expected = "class C\n{\n    object M(bool c, int[] x)\n    {\n        int[] a = c ? [1] : [2];\n        int[] b = c ? [1, 2] : [];\n        var d = c ? x?[0] : 1;\n        var e = c ? d ? [1] : [2] : null;\n        return F(c ? [1] : [2], x?[1]);\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn brackets_starting_a_statement_are_attributes_unless_an_expression_continues() {
    // Verified with `dotnet format whitespace`: `ParseStatementAttributeDeclarations` reads
    // `[A, B]` before `return` as attributes (spaced as such, `[A] ;` included), and
    // `[1, 2]` before `.` as a collection expression.
    let input = "class C\n{\n    void M()\n    {\n        [A, B]  return;\n        [A]  [B]  G();\n        [1, 2] .ToString();\n        [A]  ;\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        [A, B] return;\n        [A][B] G();\n        [1, 2].ToString();\n        [A] ;\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn collection_expression_starting_a_statement_aligns_with_the_line_before() {
    // Verified with `dotnet format whitespace`: Roslyn aligns the `[` of a collection
    // expression with the first token on the line of the token before it, so after a block's
    // `{` the statement is at the column of the `{`. An embedded statement keeps its level.
    let input = "class C\n{\n    void M()\n    {\n        F();\n        [1].ToString();\n        if (x)\n        {\n            [1].ToString();\n                [2].ToString();\n        }\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        F();\n        [1].ToString();\n        if (x)\n        {\n        [1].ToString();\n        [2].ToString();\n        }\n    }\n}\n";
    assert_ws(input, expected, &test_options());
    let input = "class C\n{\n    void M()\n    {\n        if (x)\n            [1].ToString();\n        [2].ToString();\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        if (x)\n            [1].ToString();\n            [2].ToString();\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn type_at_the_end_of_a_line_before_a_call_has_a_missing_name() {
    // Verified with `dotnet format whitespace`: `ParseVariableDeclarator` gives `int` a
    // missing name when the next line's name is followed by `(` or `.`, so `F();` is a
    // statement of its own; `L() { }` is a local function.
    let input = "class C\n{\n    void M()\n    {\n        int\n        F();\n        Foo\n        x.Y();\n        int\n        L() { }\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        int\n        F();\n        Foo\n        x.Y();\n        int\n        L()\n        { }\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn close_brace_ends_an_argument_list() {
    // Verified with `dotnet format whitespace`: the `}` after `F(` closes the block (the
    // argument list misses its `)`), so the type and namespace keep their braces.
    let input = "namespace N\n{\n    class C\n    {\n        void M()\n        {\n            F(\n        }\n    }\n}\n";
    assert_ws(input, input, &test_options());
}

#[test]
fn rewritten_indentation_after_a_missing_token_gets_a_blank_line() {
    // Verified with `dotnet format whitespace`: a missing token at the end of a line sits
    // after its line break; rewriting the next line's spaces with tabs writes another one.
    let input = "class C\n{\n    void M()\n    {\n        int\n      F();\n        F(\n    }\n}\n";
    let expected = "class C\n{\n\tvoid M()\n\t{\n\t\tint\n\n\t  F();\n\t\tF(\n\n\t}\n}\n";
    let mut opts = test_options();
    opts.indent_style = IndentStyle::Tab;
    assert_ws(input, expected, &opts);
}

#[test]
fn extern_alias_directives_are_parsed_before_other_elements() {
    // Verified with `dotnet format whitespace`: an extern alias after a using directive is
    // skipped text and keeps its line.
    let input = "extern   alias A;\nusing System;\n  extern alias B;\nnamespace N\n{\n  extern  alias C;\n    using X;\n    class D { }\n}\n";
    let expected = "extern alias A;\nusing System;\n  extern alias B;\nnamespace N\n{\n    extern alias C;\n    using X;\n    class D { }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn switch_expression_ending_with_a_comma_before_a_missing_brace_keeps_arms_at_the_brace() {
    // Verified with `dotnet format whitespace`.
    let input = "class C\n{\n    void M()\n    {\n        var z = x switch\n        {\n            1 => 2,\n        ;\n        var w = x switch\n        {\n            1 => 2\n        ;\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        var z = x switch\n        {\n        1 => 2,\n        ;\n        var w = x switch\n        {\n            1 => 2\n        ;\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn comment_on_the_line_of_a_missing_token_keeps_its_column() {
    // Verified with `dotnet format whitespace`: the first comment after the line break that
    // a missing token follows keeps its column (rewritten with tabs); the next one is
    // indented.
    let input = "class C\n{\n    void M()\n    {\n        F(\n  // c\n            /* d */\n    }\n    int x = 1\n        // e\n  int y;\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        F(\n  // c\n        /* d */\n    }\n    int x = 1\n        // e\n  int y;\n}\n";
    assert_ws(input, expected, &test_options());
    let expected = "class C\n{\n\tvoid M()\n\t{\n\t\tF(\n  // c\n\t\t/* d */\n\t}\n\tint x = 1\n\t\t// e\n  int y;\n}\n";
    let mut opts = test_options();
    opts.indent_style = IndentStyle::Tab;
    assert_ws(input, expected, &opts);
}

#[test]
fn array_initializer_with_missing_close_brace_leaves_its_contents() {
    // Verified with `dotnet format whitespace`: unlike object and collection initializers,
    // an array initializer whose `}` is missing does not indent its contents.
    let input = "class C\n{\n    void M()\n    {\n        int[] a = new int[] { 1, 2,\n        G();\n        int[] b = { 1,\n        2\n        ;\n    }\n}\n";
    assert_ws(input, input, &test_options());
}

#[test]
fn initializer_member_after_a_missing_comma_stays_in_the_initializer() {
    // Verified with `dotnet format whitespace`: `ParseCommaSeparatedSyntaxList` reads a token
    // that can start a member as the next member, after a missing `,`.
    let input = "class C\n{\n    void M()\n    {\n        var a = new Foo\n        {\n            A = 1\n            B = 2,\n        };\n        var b = new List<int> { 1 2 };\n        var c = new { X = 1\n        Y = 2 };\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        var a = new Foo\n        {\n            A = 1\n            B = 2,\n        };\n        var b = new List<int> { 1 2 };\n        var c = new\n        {\n            X = 1\n        Y = 2\n        };\n    }\n}\n";
    assert_ws(input, expected, &test_options());
    // The list then runs to the method's `}`: `Foo(list);` is in it.
    let input = "public class C\n{\n    public void M()\n    {\n        var list = new List<int> { 1, 2, 3\n        Foo(list);\n    }\n}\n";
    let expected = "public class C {\n    public void M() {\n        var list = new List<int> { 1, 2, 3\n        Foo(list);\n    }\n}\n";
    let mut opts = test_options();
    opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    assert_ws(input, expected, &opts);
}

#[test]
fn kr_case_label_block_brace_stays_on_label_line_without_single_line_statements() {
    // Verified with `dotnet format whitespace`: `NewLineUserSettingFormattingRule` replaces the
    // `: *` line operation of a `case` label's block with `control_blocks`'s (none when off),
    // even with `csharp_preserve_single_line_statements = false`.
    let input = r#"class C {
    void M(int x) {
        switch (x) {
            case 1: {
                Foo();
                break;
            }
            case 2:
            case 3:
            {
                Bar();
                break;
            }
            default: Baz(); break;
        }
    }
}
"#;
    let mut opts = test_options();
    opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    opts.preserve_single_line_statements = false;
    let expected = r#"class C {
    void M(int x) {
        switch (x) {
            case 1: {
                    Foo();
                    break;
                }
            case 2:
            case 3: {
                    Bar();
                    break;
                }
            default:
                Baz();
                break;
        }
    }
}
"#;
    assert_ws(input, expected, &opts);
}

#[test]
fn kr_plain_block_after_closing_line_is_indented_from_its_enclosing_block() {
    // Verified with `dotnet format whitespace`: a method, `foreach` or `switch` body opened by
    // `) {` on a line of its own has no alignment block in Roslyn: it is indented from its
    // enclosing block. An object initializer follows the line of its `new`, a lambda body or
    // an anonymous type the line of its `{`.
    let input = r#"class C {
    public C(
        string name) : base("test", new Dictionary<string, string> {
            ["uid"] = name
        }) {
        _name = name;
    }
    void M(
        int a
        ) {
        var p = new P(
            a
            ) {
            X = 1
        };
        foreach (var x in Get(
            a
            )) {
            Foo();
        }
        switch (Get(
            a
            )) {
            case 1:
                break;
        }
        Run(a, () => {
            Foo();
        }, x => new {
            A = 1
        });
    }
}
"#;
    let mut opts = test_options();
    opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    let expected = r#"class C {
    public C(
        string name) : base("test", new Dictionary<string, string> {
            ["uid"] = name
        }) {
        _name = name;
    }
    void M(
        int a
        ) {
        var p = new P(
            a
            ) {
            X = 1
        };
        foreach (var x in Get(
            a
            )) {
            Foo();
        }
        switch (Get(
            a
            )) {
            case 1:
                break;
        }
        Run(a, () => {
            Foo();
        }, x => new {
            A = 1
        });
    }
}
"#;
    assert_ws(input, expected, &opts);
}

#[test]
fn switch_expression_arm_starting_with_property_pattern_stays_after_comma() {
    // Verified with `dotnet format whitespace`: `AddBraceSuppressOperations` starts a property
    // pattern's suppress operation at the token before its `{`, so `, { } v => v` written on
    // one line is not broken.
    let input = r#"class C {
    object M(object value) {
        return value switch {
            1 => null, { } v => v,
            2 => null, { Length: 2 } and { Count: 3 } => 2,
            3 => null, int i => i,
            _ => null
        };
    }
}
"#;
    let opts = test_options();
    let expected = r#"class C
{
    object M(object value)
    {
        return value switch
        {
            1 => null, { } v => v,
            2 => null, { Length: 2 } and { Count: 3 } => 2,
            3 => null,
            int i => i,
            _ => null
        };
    }
}
"#;
    assert_ws(input, expected, &opts);
}

#[test]
fn kr_aligned_braces_in_constructor_initializer_follow_the_header_line() {
    // Verified with `dotnet format whitespace`: an initializer, switch expression, lambda body
    // or anonymous type opened on a constructor's header line is indented from that line, not
    // as a continuation of `: base(...)` or of the primary constructor's base type.
    let input = r#"public class P(int inner) : Base(new() {
    Name = inner
}) {
    public P(long s) : this(s switch {
        1 => 2,
        _ => 3
    }) {
    }
    public P(byte e) : base(x => {
        Foo();
    }, new {
        A = 1
    }) {
    }
    public P(int s) : this(s,
            b) {
    }
}
"#;
    let mut opts = test_options();
    opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    let expected = r#"public class P(int inner) : Base(new() {
    Name = inner
}) {
    public P(long s) : this(s switch {
        1 => 2,
        _ => 3
    }) {
    }
    public P(byte e) : base(x => {
        Foo();
    }, new {
        A = 1
    }) {
    }
    public P(int s) : this(s,
            b) {
    }
}
"#;
    assert_ws(input, expected, &opts);
}

#[test]
fn switch_expression_braces_follow_the_line_of_their_open_brace() {
    // Verified with `dotnet format whitespace`: a switch expression's `{`-based alignment block
    // (`AddBlockIndentationOperation`) overrides the one based on its governing expression:
    // arms are one level past the first token of the line holding `{`, and `}` aligns with it.
    let input = r#"class C {
    private static Func<int> G(int a)
        => a switch
    {
        1 => 2,
        _ => 3,
    };
    int H(int a) {
        var x = a
            switch
        {
            1 => 2,
            _ => 3,
        };
        Foo(a, b
            .Length switch {
            1 => 2,
            _ => 3,
        });
        return Foo(a,
            b) switch {
                1 => 2,
                _ => 3,
            };
    }
}
"#;
    let mut opts = test_options();
    opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    opts.new_line_before_open_brace.methods = true;
    let expected = r#"class C {
    private static Func<int> G(int a)
        => a switch {
            1 => 2,
            _ => 3,
        };
    int H(int a)
    {
        var x = a
            switch {
                1 => 2,
                _ => 3,
            };
        Foo(a, b
            .Length switch {
                1 => 2,
                _ => 3,
            });
        return Foo(a,
            b) switch {
                1 => 2,
                _ => 3,
            };
    }
}
"#;
    assert_ws(input, expected, &opts);
}

#[test]
fn kr_brace_and_clause_keyword_left_on_their_line_move_with_their_anchor() {
    // Verified with `dotnet format whitespace`: a `{` (or `else`, `catch`, `finally`) the brace
    // and new-line options leave on the line before, but that a comment or a directive keeps on
    // its own line, has no line operation: Roslyn moves it with its anchor
    // (`AnchorOperationCandidate`), the column change of `else` joined to `}` here.
    let input = r#"class C
{
    void M()
    {
        if (a)
        {
            A();
        }
        else // comment
        {
            B();
        }
        try
        {
            A();
        }
        catch (E) // comment
        {
            B();
        }
        finally // comment
        {
            C();
        }
        if (a)
        {
            A();
        }
        else if (b)
        {
            B();
        }
#region r
#endregion
        else
        {
            D();
        }
        if (a)
        {
            A();
        }
        else /* c */ if (b) // c
        {
            B();
        }
        else
            // comment
        {
            D();
        }
    }
}
"#;
    let mut opts = test_options();
    opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    opts.new_line_before_else = false;
    opts.new_line_before_catch = false;
    opts.new_line_before_finally = false;
    let expected = r#"class C {
    void M() {
        if (a) {
            A();
        } else // comment
          {
            B();
        }
        try {
            A();
        } catch (E) // comment
          {
            B();
        } finally // comment
          {
            C();
        }
        if (a) {
            A();
        } else if (b) {
            B();
        }
        #region r
        #endregion
          else {
            D();
        }
        if (a) {
            A();
        } else /* c */ if (b) // c
          {
            B();
        } else
          // comment
          {
            D();
        }
    }
}
"#;
    assert_ws(input, expected, &opts);
}

#[test]
fn kr_brace_left_on_its_line_keeps_its_column() {
    // Verified with `dotnet format whitespace`: such a `{` keeps its original column when its
    // anchor does not move; the block's contents and `}` are indented from the enclosing block.
    let input = r#"class C // c
      {
    void M() // c
  {
        if (a) // comment
             {
            B();
        }
        foreach (var x in y) // c
     {
        }
        Run(() => // c
               {
                   A();
               });
       if (b) {
        } else // c
     {
        }
    }
    int P // c
         {
        get // c
           {
            return 1;
        }
    }
}
"#;
    let mut opts = test_options();
    opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    opts.new_line_before_else = false;
    let expected = r#"class C // c
      {
    void M() // c
  {
        if (a) // comment
             {
            B();
        }
        foreach (var x in y) // c
     {
        }
        Run(() => // c
               {
                   A();
               });
        if (b) {
        } else // c
     {
        }
    }
    int P // c
         {
        get // c
           {
            return 1;
        }
    }
}
"#;
    assert_ws(input, expected, &opts);
}

#[test]
fn kr_empty_for_statement_keeps_its_body_brace_on_its_own_line() {
    // Verified with `dotnet format whitespace`: SpacingFormattingRule's `IsEmptyForStatement`
    // branch gives `) {` of `for (;;)` `ForceSpacesIfOnSingleLine`, so a `{` on the next line is
    // not pulled up by `control_blocks = false`; it moves with its anchor only.
    let input = r#"class C {
    void M() {
        for (; ; )
          {
            Foo();
        }
        for (;;)
        {
        }
        for (;;) {
        }
        for (;;) { Foo(); }
        if (a) {
        } else for (;;)
        {
        }
    }
}
"#;
    let mut opts = test_options();
    opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    let expected = r#"class C {
    void M() {
        for (; ; )
          {
            Foo();
        }
        for (; ; )
        {
        }
        for (; ; ) {
        }
        for (; ; ) { Foo(); }
        if (a) {
        }
        else for (; ; )
        {
        }
    }
}
"#;
    assert_ws(input, expected, &opts);
}

#[test]
fn kr_object_initializer_contents_follow_the_line_of_new() {
    // Verified with `dotnet format whitespace`: an object initializer whose `{` ends a line is
    // indented by its alignment block, one level past the first token on the line of `new`
    // (after `=>` on its own line, in a nested argument, or on a line that begins inside a
    // verbatim string, which belongs to the line where the string starts).
    let input = r#"class C
{
    private static Options GetRetryOptions() =>
    new()
    {
        Max = 3,
        Delay = 2
    };
    private static Options Get2() =>
        new Options
        {
            Max = 3
        };
    void M()
    {
        var x = JsonConvert.DeserializeObject<Foo>(@"{
  ""a"": 1
}", new JsonSerializerSettings
            {
                ContractResolver = new Resolver { A = 1 }
            });
        Run(
            new Panel(
                    dex.GetRenderable(new ExceptionSettings
                    {
                        Format = 1,
                        Resolver = 2,
                    }))
                .Expand());
        var y = a
            ? new Foo
            {
                A = 1
            }
            : null;
    }
}
"#;
    let mut opts = test_options();
    opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    let expected = r#"class C {
    private static Options GetRetryOptions() =>
    new() {
        Max = 3,
        Delay = 2
    };
    private static Options Get2() =>
        new Options {
            Max = 3
        };
    void M() {
        var x = JsonConvert.DeserializeObject<Foo>(@"{
  ""a"": 1
}", new JsonSerializerSettings {
            ContractResolver = new Resolver { A = 1 }
        });
        Run(
            new Panel(
                    dex.GetRenderable(new ExceptionSettings {
                        Format = 1,
                        Resolver = 2,
                    }))
                .Expand());
        var y = a
            ? new Foo {
                A = 1
            }
            : null;
    }
}
"#;
    assert_ws(input, expected, &opts);
}

#[test]
fn kr_anonymous_type_and_with_initializer_contents_follow_their_base_line() {
    // Verified with `dotnet format whitespace`: the same holds for anonymous types and `with`
    // expressions (base token `new` or the expression's first token).
    let input = r#"class C
{
    private static List<int> Get() =>
    new List<int>
    {
        1,
        2
    };
    private static object Get2() =>
        new
        {
            A = 1
        };
    private static R Get3() =>
        r with
        {
            A = 1
        };
    void M()
    {
        Run(
            new Panel(
                    dex.GetRenderable(new List<int>
                    {
                        1,
                        2,
                    }))
                .Expand());
        Run(
            new Panel(
                    dex.GetRenderable(new
                    {
                        A = 1,
                    }))
                .Expand());
        var d = Foo(a,
            new Dictionary<int, int>
            {
                { 1, 2 },
                { 3, 4 }
            });
    }
}
"#;
    let mut opts = test_options();
    opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    let expected = r#"class C {
    private static List<int> Get() =>
    new List<int>
    {
        1,
        2
    };
    private static object Get2() =>
        new {
            A = 1
        };
    private static R Get3() =>
        r with {
            A = 1
        };
    void M() {
        Run(
            new Panel(
                    dex.GetRenderable(new List<int>
                    {
                        1,
                        2,
                    }))
                .Expand());
        Run(
            new Panel(
                    dex.GetRenderable(new {
                        A = 1,
                    }))
                .Expand());
        var d = Foo(a,
            new Dictionary<int, int>
            {
                { 1, 2 },
                { 3, 4 }
            });
    }
}
"#;
    assert_ws(input, expected, &opts);
}

#[test]
fn comments_before_an_anchor_moved_clause_keyword_move_with_it() {
    // Verified with `dotnet format whitespace`: comment lines before an `else` that a comment
    // keeps on its own line move with it when its anchor moves it (`ApplyAnchorIndentation`
    // formats the trivia at the token's new column), instead of staying at the column where
    // their statement starts.
    let input = r#"class C
{
    void M()
    {
        if (a)
        {
            A();
        }
        else if (b)
        {
            B();
        }
        // comment one
        // comment two
        else if (c)
        {
            C();
        }
        try
        {
        }
        /* block */
        catch
        {
        }
        if (a)
        {
        }
            // misaligned
        else
        {
        }
    }
}
"#;
    let mut opts = test_options();
    opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    opts.new_line_before_else = false;
    opts.new_line_before_catch = false;
    let expected = r#"class C {
    void M() {
        if (a) {
            A();
        } else if (b) {
            B();
        }
          // comment one
          // comment two
          else if (c) {
            C();
        }
        try {
        }
        /* block */
        catch {
        }
        if (a) {
        }
        // misaligned
        else {
        }
    }
}
"#;
    assert_ws(input, expected, &opts);
}

#[test]
fn kr_block_in_switch_section_joins_the_statement_before_it() {
    // Verified with `dotnet format whitespace`: a block directly in a switch section is a
    // control block (`IsControlBlock`), so with `control_blocks` off its `{` joins the line of
    // the statement or block before it (`F(); {`, `} {`); a standalone block elsewhere does not.
    let input = r#"class C
{
    void M(int x)
    {
        switch (x)
        {
            case 1:
                Foo();
                {
                    Bar();
                }
                break;
            case 2:
                {
                    Bar();
                }
                {
                    Baz();
                }
                break;
            case 3:
                Foo(); { Bar(); }
                break;
        }
        Foo();
        {
            Bar();
        }
    }
}
"#;
    let mut opts = test_options();
    opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    let expected = r#"class C {
    void M(int x) {
        switch (x) {
            case 1:
                Foo(); {
                    Bar();
                }
                break;
            case 2: {
                    Bar();
                } {
                    Baz();
                }
                break;
            case 3:
                Foo(); { Bar(); }
                break;
        }
        Foo();
        {
            Bar();
        }
    }
}
"#;
    assert_ws(input, expected, &opts);
}

#[test]
fn kr_switch_arm_property_pattern_brace_is_not_indented_by_indent_braces() {
    // Verified with `dotnet format whitespace`: with `object_collection_array_initializers` off,
    // a property pattern's `{` gets no line operation (`NewLineUserSettingFormattingRule`), so
    // one that starts a switch expression arm only moves with its anchor: the
    // `csharp_indent_braces` level of its brace pair does not apply to it.
    let input = r#"class C
{
    object M(Type type) => type switch
    {
        { IsValueType: true } => 1,
        Type s when s == null => 2,
        { IsInterface: true } => 3,
        _ => 4
    };
    object N(Type type)
    {
        var x = type switch
        {
            { IsValueType: true } => 1,
            _ => 4
        };
        return x;
    }
}
"#;
    let mut opts = test_options();
    opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    opts.indent_braces = true;
    let expected = r#"class C {
    object M(Type type) => type switch {
        { IsValueType: true } => 1,
        Type s when s == null => 2,
        { IsInterface: true } => 3,
        _ => 4
        };
    object N(Type type) {
        var x = type switch {
            { IsValueType: true } => 1,
            _ => 4
            };
        return x;
        }
    }
"#;
    assert_ws(input, expected, &opts);
}

#[test]
fn kr_one_line_property_pattern_joins_the_line_before() {
    // Verified with `dotnet format whitespace`: with `object_collection_array_initializers` off,
    // the space before a property pattern's `{` is forced for a one-line pattern too
    // (`x is\n{ A: 1 }`, `case\n{ A: 1 }:` join), but not at the start of a switch expression
    // arm, where the `{` keeps its column (`{ IsAbstract: true }` misindented stays).
    let input = r#"class C
{
    object M(Type type) => type switch
    {
        { IsValueType: true } => 1,
        Type s when s == null => 2,
        {
            IsInterface: true,
            IsPublic: false
        } => 3,
          { IsAbstract: true } => 5,
        _ => 4
    };
    void N()
    {
        if (x is
            { Length: 1 })
        {
        }
        switch (o)
        {
            case
                { Length: 2 }:
                break;
        }
    }
}
"#;
    let mut opts = test_options();
    opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    let expected = r#"class C {
    object M(Type type) => type switch {
        { IsValueType: true } => 1,
        Type s when s == null => 2,
        {
            IsInterface: true,
            IsPublic: false
        } => 3,
          { IsAbstract: true } => 5,
        _ => 4
    };
    void N() {
        if (x is { Length: 1 }) {
        }
        switch (o) {
            case { Length: 2 }:
                break;
        }
    }
}
"#;
    assert_ws(input, expected, &opts);
}

#[test]
fn kr_subpattern_continuation_keeps_its_column_after_a_joined_brace() {
    // Verified with `dotnet format whitespace`: a line continuing a subpattern has no line
    // operation, so it keeps its column relative to the pattern's anchor line, also when the
    // pattern's `{` ends a line (`is {` under K&R).
    let input = r#"class C
{
    void M()
    {
        if (property is { Key:
                SpanStartTimestampPropertyName or
                ParentSpanIdPropertyName })
        {
            continue;
        }
        if (property is { Key: 1,
                Value:
                      2 or
                    3 })
        {
        }
    }
}
"#;
    let mut opts = test_options();
    opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    let expected = r#"class C {
    void M() {
        if (property is {
            Key:
                SpanStartTimestampPropertyName or
                ParentSpanIdPropertyName
        }) {
            continue;
        }
        if (property is {
            Key: 1,
            Value:
                      2 or
                    3
        }) {
        }
    }
}
"#;
    assert_ws(input, expected, &opts);
}

#[test]
fn kr_top_level_property_pattern_close_brace_follows_its_parent_line() {
    // Verified with `dotnet format whitespace`: a property pattern's braces are an alignment
    // block relative to the first token on the line where the pattern's parent starts (`=> type
    // is`, `(method... is`, `case`), so a `}` on its own line after a `{` that ends a line aligns
    // with that line (one level further with `csharp_indent_braces`), whatever the pattern's
    // original indentation; a case label's continuation level does not apply to it.
    let input = r#"class C
{
    public static bool IsAnyMockInterface(ITypeSymbol? type)
        => type is INamedTypeSymbol {
            Name: "IMock" or "Mock",
            ContainingNamespace: { Name: "Moq", ContainingNamespace.IsGlobalNamespace: true },
        };
    void M()
    {
        var isVerifyFactory = isVerify ||
            (method.ContainingType is {
                Name: "Verify",
                ContainingNamespace: { Name: "Moq" },
            } && method.Name is "Called");
        switch (x)
        {
            case GenericNameSyntax {
                Identifier.ValueText: "IMock" or "Mock" or
                    "Verification"
            } generic:
                break;
        }
        var y = x switch {
            Foo {
                A: 1
            } => 1,
            _ => 2
        };
    }
}
"#;
    let mut opts = test_options();
    opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    opts.indent_braces = true;
    let expected = r#"class C {
    public static bool IsAnyMockInterface(ITypeSymbol? type)
        => type is INamedTypeSymbol {
            Name: "IMock" or "Mock",
            ContainingNamespace: { Name: "Moq", ContainingNamespace.IsGlobalNamespace: true },
            };
    void M() {
        var isVerifyFactory = isVerify ||
            (method.ContainingType is {
                Name: "Verify",
                ContainingNamespace: { Name: "Moq" },
                } && method.Name is "Called");
        switch (x) {
            case GenericNameSyntax {
                Identifier.ValueText: "IMock" or "Mock" or
                    "Verification"
                } generic:
                break;
            }
        var y = x switch {
            Foo {
                A: 1
                } => 1,
            _ => 2
            };
        }
    }
"#;
    assert_ws(input, expected, &opts);
}

#[test]
fn comments_after_a_nested_query_take_its_alignment_block_indentation() {
    // Verified with `dotnet format whitespace`: a comment group before a query clause starts
    // at `PreserveLinesWithDefaultIndentation`, i.e. `GetBaseIndentation` of its position.
    // After a nested query that is the nested query's alignment block (its span runs to the
    // next token), so the comments move to the nested `from` even when they sit at the
    // clause's column, while the clause itself stays aligned with the outer query.
    let input = "class C\n{\n    void M()\n    {\n        var q1 = from a in xs\n                 let b = from c in ys\n                         select c\n                   // c1\n                           where a\n                 select b;\n        var q2 = from a in xs\n                 let b = from c in ys\n                         select c\n                       where a\n                 select b;\n        var q3 = from a in xs\n                 let b = from c in ys\n                         select c\n                         // c3\n                 select b;\n        var q4 = from a in xs\n                 let b = from c in ys\n                         select c\n                   /* c4 */\n                 select b;\n        var q5 = from a in xs\n                 let b = from c in ys\n                         select c\n                 // c5\n                 select b;\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        var q1 = from a in xs\n                 let b = from c in ys\n                         select c\n                         // c1\n                 where a\n                 select b;\n        var q2 = from a in xs\n                 let b = from c in ys\n                         select c\n                 where a\n                 select b;\n        var q3 = from a in xs\n                 let b = from c in ys\n                         select c\n                         // c3\n                 select b;\n        var q4 = from a in xs\n                 let b = from c in ys\n                         select c\n                         /* c4 */\n                 select b;\n        var q5 = from a in xs\n                 let b = from c in ys\n                         select c\n                         // c5\n                 select b;\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn reformatted_comments_before_a_query_clause_follow_the_tree_search() {
    // Verified with `dotnet format whitespace`: in six identical members, Roslyn's interval
    // tree search returns the `from` clause's interval (one level past `from`) for the
    // comments of members 2 and 4 and the query's alignment interval for the others.
    let input = "public class T\n{\n    public virtual Task G1(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                    // g1\n                  where o.OrderID == 10643\n                  select o);\n\n    public virtual Task G2(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                    // g2\n                  where o.OrderID == 10643\n                  select o);\n\n    public virtual Task G3(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                    // g3\n                  where o.OrderID == 10643\n                  select o);\n\n    public virtual Task G4(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                    // g4\n                  where o.OrderID == 10643\n                  select o);\n\n    public virtual Task G5(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                    // g5\n                  where o.OrderID == 10643\n                  select o);\n\n    public virtual Task G6(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                    // g6\n                  where o.OrderID == 10643\n                  select o);\n}\n";
    let expected = "public class T\n{\n    public virtual Task G1(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                  // g1\n                  where o.OrderID == 10643\n                  select o);\n\n    public virtual Task G2(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                      // g2\n                  where o.OrderID == 10643\n                  select o);\n\n    public virtual Task G3(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                  // g3\n                  where o.OrderID == 10643\n                  select o);\n\n    public virtual Task G4(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                      // g4\n                  where o.OrderID == 10643\n                  select o);\n\n    public virtual Task G5(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                  // g5\n                  where o.OrderID == 10643\n                  select o);\n\n    public virtual Task G6(bool async)\n        => AssertQuery(\n            ss => from o in ss.Set<Order>()\n                  // g6\n                  where o.OrderID == 10643\n                  select o);\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn lines_anchored_to_a_split_line_move_with_its_original_first_token() {
    // Verified with `dotnet format whitespace`: `AddAnchorIndentationOperation` anchors a
    // statement to the first token of its line in the original text, so when the statement
    // after `{` moves to its own line, its continuation lines move by the delta of `{` (or of
    // the line's first token when `{` moves too), not by the statement's own.
    let input = "class C\n{\n    void M()\n    {\n        if (x) {     Foo(\n                \"a\");\n        }\n        if (x)\n          {     Foo(\n                \"a\");\n          }\n        if (x)\n        {     var y = Foo(\n                \"a\");\n        }\n        if (x)\n        {     Foo(); Bar(\n                \"a\");\n        }\n    }\n    void N() {   Foo(\n            \"a\");\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        if (x)\n        {\n            Foo(\n                \"a\");\n        }\n        if (x)\n        {\n            Foo(\n              \"a\");\n        }\n        if (x)\n        {\n            var y = Foo(\n                \"a\");\n        }\n        if (x)\n        {\n            Foo(); Bar(\n                \"a\");\n        }\n    }\n    void N()\n    {\n        Foo(\n            \"a\");\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

#[test]
fn split_lines_keep_their_own_delta_for_trailing_comments() {
    // Verified with `dotnet format whitespace` (preserve single-line statements and blocks
    // off): comment lines below a trailing comment follow it where its split line put it,
    // while continuation lines anchored to the split line move with the first token of the
    // original line (`if`).
    let input = "class C\n{\n   void M()\n   {\n      if (member == null) return; // Member would be null\n                                  // The valueFactory is already invoked\n                                  // which does not select.\n\n      if (a) { Foo(\n            1); } // after\n      if (b) Bar(1,\n            2); // c\n                // d\n      lock (x)\n      {\n      }\n   }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        if (member == null)\n            return; // Member would be null\n                    // The valueFactory is already invoked\n                    // which does not select.\n\n        if (a)\n        {\n            Foo(\n              1);\n        } // after\n        if (b)\n            Bar(1,\n              2); // c\n                  // d\n        lock (x)\n        {\n        }\n    }\n}\n";
    let mut options = test_options();
    options.preserve_single_line_statements = false;
    options.preserve_single_line_blocks = false;
    assert_ws(input, expected, &options);
}

#[test]
fn complex_trivia_after_a_lone_carriage_return_is_rewritten() {
    // Verified with `dotnet format whitespace` (on macOS): `ComplexTrivia` measures the next
    // token's indentation on the text after the span's last `\n`, which after a lone `\r`
    // holds the comment line too, so the span is rewritten with the platform newline. A
    // span whose last `\n` follows the `\r`, or without a comment, is left alone.
    let mut options = test_options();
    options.rewritten_whitespace_newline = Some("\n");
    let cases = [
        ("class A\n{\n    int x; // a\r    int y;\n}\n", "class A\n{\n    int x; // a\n    int y;\n}\n"),
        ("class A\n{\n    int x;\n    /* a */\r\r    int y;\n}\n", "class A\n{\n    int x;\n    /* a */\n\n    int y;\n}\n"),
        ("class A\n{\n}\n\n// a\n// b\r", "class A\n{\n}\n\n// a\n// b\n"),
        ("class A\r{\r}\r\r// a\r", "class A\r{\r}\n\n// a\n"),
        ("class A\n{\n    int x;\r    // a\n    int y;\n}\n", "class A\n{\n    int x;\r    // a\n    int y;\n}\n"),
        ("class A\n{\n    int x;\r    int y;\r}\n", "class A\n{\n    int x;\r    int y;\r}\n"),
        ("class A\n{\n}\n\n// a\r// b\n", "class A\n{\n}\n\n// a\r// b\n"),
    ];
    for (input, expected) in cases {
        assert_ws(input, expected, &options);
    }
}

#[test]
fn case_label_continuations_move_with_the_switch_statement() {
    // Verified with dotnet format: a case label is no anchor (AnchorIndentationFormattingRule), so
    // continuation lines of the label and of a property pattern in it move with the switch statement.
    let input = r#"class C
{
    void M(object o)
    {
        switch (o)
        {
            case string s when s.Length > 0 &&
                s.Length < 5:
                break;
                case int i
                    when i > 0:
                break;
        case long l when l > 0 &&
            l < 5:
                break;
            case X { A: 1 or
                    2 } x:
                break;
        }
    }
}
"#;
    {
        let mut opts = test_options();
        opts.indent_size = 2;
        let expected = r#"class C
{
  void M(object o)
  {
    switch (o)
    {
      case string s when s.Length > 0 &&
            s.Length < 5:
        break;
      case int i
                when i > 0:
        break;
      case long l when l > 0 &&
        l < 5:
        break;
      case X
      {
        A: 1 or
                2
      } x:
        break;
    }
  }
}
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_switch_labels = false;
        let expected = r#"class C
{
    void M(object o)
    {
        switch (o)
        {
        case string s when s.Length > 0 &&
                s.Length < 5:
            break;
        case int i
                    when i > 0:
            break;
        case long l when l > 0 &&
            l < 5:
            break;
        case X
        {
            A: 1 or
                    2
        } x:
            break;
        }
    }
}
"#;
        assert_ws(input, expected, &opts);
    }
}

#[test]
fn property_pattern_continuations_move_with_their_anchor() {
    // Verified with dotnet format: a line continuing a subpattern moves with the anchor around it
    // (statement, switch expression arm, or the switch statement of a case label).
    let input = r#"class C
{
    void M(object o)
    {
        var b = o != null &&
            o is X {
                A: 1 or
                    2 };
        var c = o switch
        {
            X { A: 1 } or
                Y {
                    A: 1 or
                        2 } => 1,
        };
        switch (o)
        {
            case X { A: 1 or
                    2 } x:
                break;
            case X
            {
                A: 1 or
                    2
            } x:
                break;
        }
    }
}
"#;
    {
        let mut opts = test_options();
        opts.indent_size = 2;
        let expected = r#"class C
{
  void M(object o)
  {
    var b = o != null &&
        o is X
        {
          A: 1 or
                2
        };
    var c = o switch
    {
      X { A: 1 } or
          Y
      {
        A: 1 or
                  2
      } => 1,
    };
    switch (o)
    {
      case X
      {
        A: 1 or
                2
      } x:
        break;
      case X
      {
        A: 1 or
                2
      } x:
        break;
    }
  }
}
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_switch_labels = false;
        let expected = r#"class C
{
    void M(object o)
    {
        var b = o != null &&
            o is X
            {
                A: 1 or
                    2
            };
        var c = o switch
        {
            X { A: 1 } or
                Y
            {
                A: 1 or
                        2
            } => 1,
        };
        switch (o)
        {
        case X
        {
            A: 1 or
                    2
        } x:
            break;
        case X
        {
            A: 1 or
                    2
        } x:
            break;
        }
    }
}
"#;
        assert_ws(input, expected, &opts);
    }
}

#[test]
fn type_parameter_after_its_attributes_gets_the_base_indentation() {
    // Verified with dotnet format: `] T` in a type parameter list gets a line operation
    // (TokenBasedFormattingRule, attribute list not owned by a member), so T goes to the base
    // indentation of the declaration.
    let input = r#"class C
{
    sealed class M<
        [A(1,
              2)]
        T>(string s)
        where T : class
    {
    }
    void F(
        [A]
            int x,
        [B]
            int y)
    {
    }
    void G([A]
            int x)
    {
    }
    void H<
            [A]
                T>()
    {
    }
}
"#;
    {
        let opts = test_options();
        let expected = r#"class C
{
    sealed class M<
        [A(1,
              2)]
    T>(string s)
        where T : class
    {
    }
    void F(
        [A]
            int x,
        [B]
            int y)
    {
    }
    void G([A]
            int x)
    {
    }
    void H<
            [A]
    T>()
    {
    }
}
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_size = 2;
        let expected = r#"class C
{
  sealed class M<
      [A(1,
            2)]
  T>(string s)
      where T : class
  {
  }
  void F(
      [A]
            int x,
      [B]
            int y)
  {
  }
  void G([A]
            int x)
  {
  }
  void H<
          [A]
  T>()
  {
  }
}
"#;
        assert_ws(input, expected, &opts);
    }
}

#[test]
fn multi_line_attributed_parameter_keeps_its_inner_lines() {
    // Verified with dotnet format: SuppressFormattingRule suppresses all formatting from the
    // first `[` of a multi-line parameter to its last token; only the pair ending with the last
    // token is outside the edge-exclusive span and moves with the anchor.
    let input = r#"namespace N
{
    record R(
        [property: A]
            int X,
        [A] int Y =
                5);
    class C
    {
        void M()
        {
            var f = ([A]
                int x,
                int y) => x;
            F(([A]
                    int x) => x);
        }
        int this[
            [A]
                int i] => i;
        void G<[A]
                T>(
            [A] // c
                int x)
        {
        }
    }
}
"#;
    {
        let opts = test_options();
        let expected = r#"namespace N
{
    record R(
        [property: A]
            int X,
        [A] int Y =
                5);
    class C
    {
        void M()
        {
            var f = ([A]
                int x,
                int y) => x;
            F(([A]
                    int x) => x);
        }
        int this[
            [A]
                int i] => i;
        void G<[A]
        T>(
            [A] // c
                int x)
        {
        }
    }
}
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_size = 2;
        let expected = r#"namespace N
{
  record R(
      [property: A]
            int X,
      [A] int Y =
              5);
  class C
  {
    void M()
    {
      var f = ([A]
                int x,
          int y) => x;
      F(([A]
                    int x) => x);
    }
    int this[
        [A]
                int i] => i;
    void G<[A]
    T>(
        [A] // c
                int x)
    {
    }
  }
}
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_size = 8;
        let expected = r#"namespace N
{
        record R(
            [property: A]
            int X,
            [A] int Y =
                    5);
        class C
        {
                void M()
                {
                        var f = ([A]
                int x,
                            int y) => x;
                        F(([A]
                    int x) => x);
                }
                int this[
                    [A]
                int i] => i;
                void G<[A]
                T>(
                    [A] // c
                int x)
                {
                }
        }
}
"#;
        assert_ws(input, expected, &opts);
    }
}

#[test]
fn continuation_after_a_broken_line_moves_with_its_original_line() {
    // Verified with dotnet format: AddAnchorIndentationOperation takes the first token of the
    // base token's line in the original text, so continuation lines of a statement the newline
    // pass moves to a new line move with that original line (reactive FromAsyncPatternTests.cs).
    let input = r#"class C
{
    void M()
    {
        Func<int, int> begin = (a) => { cb(
            x); return x; };
        Func<int, int> end = (a) => { cb(a,
                x, () => {
                    y(); });
            return x; };
        if (a) { F(1,
            2); }
        if (a) { F(1,
                    2); G(3,
              4); }
        F(() => { return G(1,
            2); });
    }
}
"#;
    {
        let opts = test_options();
        let expected = r#"class C
{
    void M()
    {
        Func<int, int> begin = (a) =>
        {
            cb(
            x); return x;
        };
        Func<int, int> end = (a) =>
        {
            cb(a,
                x, () =>
                {
                    y();
                });
            return x;
        };
        if (a)
        {
            F(1,
            2);
        }
        if (a)
        {
            F(1,
                    2); G(3,
              4);
        }
        F(() =>
        {
            return G(1,
            2);
        });
    }
}
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_size = 2;
        let expected = r#"class C
{
  void M()
  {
    Func<int, int> begin = (a) =>
    {
      cb(
        x); return x;
    };
    Func<int, int> end = (a) =>
    {
      cb(a,
            x, () =>
            {
              y();
            });
      return x;
    };
    if (a)
    {
      F(1,
        2);
    }
    if (a)
    {
      F(1,
                2); G(3,
          4);
    }
    F(() =>
    {
      return G(1,
        2);
    });
  }
}
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.preserve_single_line_statements = false;
        let expected = r#"class C
{
    void M()
    {
        Func<int, int> begin = (a) =>
        {
            cb(
            x);
            return x;
        };
        Func<int, int> end = (a) =>
        {
            cb(a,
                x, () =>
                {
                    y();
                });
            return x;
        };
        if (a)
        {
            F(1,
            2);
        }
        if (a)
        {
            F(1,
                    2);
            G(3,
              4);
        }
        F(() =>
        {
            return G(1,
            2);
        });
    }
}
"#;
        assert_ws(input, expected, &opts);
    }
}

#[test]
fn split_embedded_statement_keeps_continuations_anchored_to_the_header() {
    // Verified with dotnet format: csharp_preserve_single_line_statements = false moves an
    // embedded statement to its own line, but its continuation lines stay anchored to the first
    // token of its original line (`else`, `if`, `while`).
    let input = r#"class C
{
    void M()
    {
        if (a) F(a,
            b);
        else F(a,
            b);
        if (a) { } else G(1,
                2);
        while (x) Run(() =>
            3);
    }
}
"#;
    {
        let mut opts = test_options();
        opts.preserve_single_line_statements = false;
        let expected = r#"class C
{
    void M()
    {
        if (a)
            F(a,
            b);
        else
            F(a,
            b);
        if (a)
        { }
        else
            G(1,
                2);
        while (x)
            Run(() =>
            3);
    }
}
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.preserve_single_line_statements = false; opts.indent_size = 2;
        let expected = r#"class C
{
  void M()
  {
    if (a)
      F(a,
        b);
    else
      F(a,
        b);
    if (a)
    { }
    else
      G(1,
            2);
    while (x)
      Run(() =>
        3);
  }
}
"#;
        assert_ws(input, expected, &opts);
    }
}

#[test]
fn lambda_first_in_a_collection_expression_moves_with_its_statement() {
    // Verified with dotnet format: an anchor's span starts after its anchor token, so a lambda
    // starting the first element line of a collection expression moves with its statement's
    // anchor, like any edge line (CsvHelper ReaderOptionTests.cs).
    let input = r#"class C
{
	void M()
	{
		Action<int>[] getters =
		[
			r => F(0), r => G(0),
			r => H(0),
		];
		int[] a =
		[
			1, 2,
			3,
		];
	}
}
"#;
    {
        let mut opts = test_options();
        opts.indent_size = 2;
        let expected = r#"class C
{
  void M()
  {
    Action<int>[] getters =
    [
        r => F(0), r => G(0),
            r => H(0),
        ];
    int[] a =
    [
        1, 2,
            3,
        ];
  }
}
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.tab_width = 8;
        let expected = r#"class C
{
    void M()
    {
        Action<int>[] getters =
        [
                r => F(0), r => G(0),
                        r => H(0),
                ];
        int[] a =
        [
                1, 2,
                        3,
                ];
    }
}
"#;
        assert_ws(input, expected, &opts);
    }
}

#[test]
fn lambdas_in_initializers_keep_their_lines_like_roslyn() {
    // Verified with dotnet format: lambdas at the start of collection lines, array initializer
    // items and interpolation holes.
    let input = r#"class C
{
        void M()
        {
                F(1, [
                        x => x, (y) => y,
                        z => z]);
                var a = new[]
                {
                    x => x,
                };
                Func<int>[] b =
                [
                    async () => 1, () => 2
                ];
                var s = $"{(
                        x => x)}";
        }
}
"#;
    {
        let mut opts = test_options();
        opts.indent_size = 2;
        let expected = r#"class C
{
  void M()
  {
    F(1, [
            x => x, (y) => y,
                        z => z]);
    var a = new[]
    {
                    x => x,
                };
    Func<int>[] b =
    [
        async () => 1, () => 2
    ];
    var s = $"{(
            x => x)}";
  }
}
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_size = 8;
        assert_ws(input, input, &opts);
    }
}

#[test]
fn array_initializer_braces_in_initializer_items_move_with_their_anchor() {
    // Verified with dotnet format: an array initializer's `{` has no line operation and moves by
    // its anchor's delta; an explicit array's `}` follows `{`; an implicit array's `}` stays when
    // the line of `new` is an initializer item (placed by a line operation, not by an anchor).
    let input = r#"class C
{
    void M()
    {
        var dto = new MasterDto
        {
            Id = 1,
            Details = new[]
            {
                new DetailDto {Id = 2},
                new DetailDto {Id = 3},
            },
            D2 = new[]
            {
                1
            },
            D3 = new int[]
            {
                1,
            },
            D4 = new List<int>
            {
                1,
            },
            D5 = new List<int>
            {
                1
            }
        };
        var x = new[]
        {
            1,
        };
        F(1,
            new[]
            {
                1,
            });
    }
}
"#;
    {
        let mut opts = test_options();
        opts.indent_size = 2;
        let expected = r#"class C
{
  void M()
  {
    var dto = new MasterDto
    {
      Id = 1,
      Details = new[]
        {
                new DetailDto {Id = 2},
                new DetailDto {Id = 3},
            },
      D2 = new[]
        {
                1
            },
      D3 = new int[]
        {
                1,
        },
      D4 = new List<int>
            {
                1,
            },
      D5 = new List<int>
            {
                1
            }
    };
    var x = new[]
    {
            1,
        };
    F(1,
        new[]
        {
                1,
        });
  }
}
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_size = 8;
        let expected = r#"class C
{
        void M()
        {
                var dto = new MasterDto
                {
                        Id = 1,
                        Details = new[]
                    {
                new DetailDto {Id = 2},
                new DetailDto {Id = 3},
            },
                        D2 = new[]
                    {
                1
            },
                        D3 = new int[]
                    {
                1,
                    },
                        D4 = new List<int>
            {
                1,
            },
                        D5 = new List<int>
            {
                1
            }
                };
                var x = new[]
                {
            1,
        };
                F(1,
                    new[]
                    {
                1,
                    });
        }
}
"#;
        assert_ws(input, expected, &opts);
    }
}

#[test]
fn case_label_continuations_in_a_section_with_a_block_move_with_case() {
    // Verified with dotnet format: a block in a switch section is anchored from the section's
    // first token to its `}` (AnchorIndentationFormattingRule), so the labels' continuation lines
    // move with `case` there (moq SimplifySetupAnalyzer.cs).
    let input = r#"class C
{
    void M(object o)
    {
        switch (o)
        {
                case string s
                    when s.Length > 0:
                    {
                        break;
                    }
                case X { A: 1 } x
                    when x.B is { C: 1 } &&
                         x.D:
                    F();
                    {
                        break;
                    }
            case int i
                when i > 0:
            case long l
                when l > 0:
                {
                    break;
                }
        }
    }
}
"#;
    {
        let opts = test_options();
        let expected = r#"class C
{
    void M(object o)
    {
        switch (o)
        {
            case string s
                when s.Length > 0:
                {
                    break;
                }
            case X { A: 1 } x
                when x.B is { C: 1 } &&
                     x.D:
                F();
                {
                    break;
                }
            case int i
                when i > 0:
            case long l
                when l > 0:
                {
                    break;
                }
        }
    }
}
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_size = 2;
        let expected = r#"class C
{
  void M(object o)
  {
    switch (o)
    {
      case string s
          when s.Length > 0:
        {
          break;
        }
      case X { A: 1 } x
          when x.B is { C: 1 } &&
               x.D:
        F();
        {
          break;
        }
      case int i
          when i > 0:
      case long l
          when l > 0:
        {
          break;
        }
    }
  }
}
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_switch_labels = false;
        let expected = r#"class C
{
    void M(object o)
    {
        switch (o)
        {
        case string s
            when s.Length > 0:
            {
                break;
            }
        case X { A: 1 } x
            when x.B is { C: 1 } &&
                 x.D:
            F();
            {
                break;
            }
        case int i
            when i > 0:
        case long l
            when l > 0:
            {
                break;
            }
        }
    }
}
"#;
        assert_ws(input, expected, &opts);
    }
}

#[test]
fn frozen_initializer_edges_in_a_moved_lambda_body_move_like_roslyn() {
    // Verified with dotnet format: in a lambda body that moves after the anchors, initializer
    // braces no anchor moved shift with the body; anchored edge lines keep only the statement's
    // early delta, and a `}` only the body's shift (AutoMapper AttributeBasedMaps.cs).
    let input = r#"class C
{
        protected override Config Create() => new(cfg =>
        {
                var a = new List<int>
                {
                    1,
                    2
                };
                List<int> b = new List<int>
                    {
                        1,
                    };
                var c = new[]
                {
                    1,
                };
                int[] d =
                {
                    1,
                };
                var e = new X
                {
                    Items =
                    {
                        1,
                    },
                };
                F(new List<int>
                {
                    1
                });
                int[] f =
                [
                    1,
                ];
        });
}
"#;
    {
        let opts = test_options();
        let expected = r#"class C
{
    protected override Config Create() => new(cfg =>
    {
        var a = new List<int>
            {
                    1,
                    2
            };
        List<int> b = new List<int>
                {
                        1,
                };
        var c = new[]
            {
                    1,
            };
        int[] d =
            {
                    1,
            };
        var e = new X
        {
            Items =
                {
                        1,
                },
        };
        F(new List<int>
            {
                    1
            });
        int[] f =
            [
                1,
            ];
    });
}
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_size = 2;
        let expected = r#"class C
{
  protected override Config Create() => new(cfg =>
  {
    var a = new List<int>
          {
                    1,
                    2
          };
    List<int> b = new List<int>
              {
                        1,
              };
    var c = new[]
          {
                    1,
          };
    int[] d =
          {
                    1,
          };
    var e = new X
    {
      Items =
              {
                        1,
              },
    };
    F(new List<int>
          {
                    1
          });
    int[] f =
          [
              1,
          ];
  });
}
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_size = 8;
        let expected = r#"class C
{
        protected override Config Create() => new(cfg =>
        {
                var a = new List<int>
                {
                    1,
                    2
                };
                List<int> b = new List<int>
                    {
                        1,
                    };
                var c = new[]
                {
                    1,
                };
                int[] d =
                {
                    1,
                };
                var e = new X
                {
                        Items =
                    {
                        1,
                    },
                };
                F(new List<int>
                {
                    1
                });
                int[] f =
                [
                    1,
                ];
        });
}
"#;
        assert_ws(input, expected, &opts);
    }
}

#[test]
fn lambda_in_an_initializer_item_anchors_its_body() {
    // Verified with dotnet format: an initializer item is no anchor, but a lambda in it is: the
    // lambda's body lines move with the item's line, not with the outer statement (MediatR
    // OpenBehaviorClosingStrategyTests.cs).
    let input = r#"class C
{
        static readonly Dictionary<string, Func<int, int>> D = new()
        {
                ["a"] = s => s,
                ["b"] = s =>
                    F(s,
                        1),
                ["c"] = s => G(1,
                    2),
                B = (x,
                     y) => x,
        };
        void M()
        {
                var o = new X
                {
                        A = s =>
                            s + 1,
                        B = Call(1,
                            2),
                };
        }
}
"#;
    {
        let opts = test_options();
        let expected = r#"class C
{
    static readonly Dictionary<string, Func<int, int>> D = new()
    {
        ["a"] = s => s,
        ["b"] = s =>
            F(s,
                1),
        ["c"] = s => G(1,
            2),
        B = (x,
             y) => x,
    };
    void M()
    {
        var o = new X
        {
            A = s =>
                s + 1,
            B = Call(1,
                    2),
        };
    }
}
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_size = 2;
        let expected = r#"class C
{
  static readonly Dictionary<string, Func<int, int>> D = new()
  {
    ["a"] = s => s,
    ["b"] = s =>
        F(s,
            1),
    ["c"] = s => G(1,
        2),
    B = (x,
         y) => x,
  };
  void M()
  {
    var o = new X
    {
      A = s =>
          s + 1,
      B = Call(1,
                2),
    };
  }
}
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_size = 8;
        assert_ws(input, input, &opts);
    }
}

#[test]
fn frozen_initializer_close_brace_moves_with_an_enclosing_initializer() {
    // Verified with dotnet format: initializers are relative indent blocks too: the `}` of a
    // frozen initializer moves with the outermost enclosing initializer or lambda body whose
    // base line its anchor moved (AutoMapper NonGenericQueryableTests.cs,
    // PreserveReferencesSameDestination.cs).
    let input = r#"class C
{
    void M()
    {
        var movies =
            new List<Movie>() {
            new Movie() { A = 1 },
            new Movie() { A = 2 }
            }.AsQueryable();
        var source =
                new EntityOne {
                    Two = new EntityTwo {
                        Ones = new List<EntityOne> {
                            new EntityOne {
                                Two = 1
                            }
                        }
                    }
                };
        F(1,
            new int[] {
                1,
                },
            new[] {
                1,
                    });
        var a =
            new {
                L = new List<int> {
                    1,
                    }
            };
    }
}
"#;
    {
        let mut opts = test_options();
        opts.indent_size = 2;
        let expected = r#"class C
{
  void M()
  {
    var movies =
        new List<Movie>() {
            new Movie() { A = 1 },
            new Movie() { A = 2 }
        }.AsQueryable();
    var source =
            new EntityOne
            {
              Two = new EntityTwo
              {
                Ones = new List<EntityOne> {
                            new EntityOne {
                                Two = 1
                            }
                    }
              }
            };
    F(1,
        new int[] {
                1,
            },
        new[] {
                1,
                });
    var a =
        new
        {
          L = new List<int> {
                    1,
                }
        };
  }
}
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_size = 8;
        let expected = r#"class C
{
        void M()
        {
                var movies =
                    new List<Movie>() {
            new Movie() { A = 1 },
            new Movie() { A = 2 }
                    }.AsQueryable();
                var source =
                        new EntityOne
                        {
                                Two = new EntityTwo
                                {
                                        Ones = new List<EntityOne> {
                            new EntityOne {
                                Two = 1
                            }
                                }
                                }
                        };
                F(1,
                    new int[] {
                1,
                        },
                    new[] {
                1,
                            });
                var a =
                    new
                    {
                            L = new List<int> {
                    1,
                            }
                    };
        }
}
"#;
        assert_ws(input, expected, &opts);
    }
}

#[test]
fn empty_statement_after_a_block_moves_with_the_block_anchor() {
    // Verified with dotnet format: the `;` of an empty statement after a `}` gets
    // ForceLinesIfOnSingleLine, so on a line of its own it moves with the anchor of its block
    // (AutoMapper FlatteningMapper.cs); after a `;` it gets a line operation.
    let input = r#"class C
{
    void M()
    {
        foreach (var x in y)
        {
        }
            ;
        if (a)
        {
            F();
        ;
            {
                G();
            }
              ;
        }
        F(); ;
        G();
    ;
        while (a) { } ;
    }
}
"#;
    {
        let opts = test_options();
        let expected = r#"class C
{
    void M()
    {
        foreach (var x in y)
        {
        }
            ;
        if (a)
        {
            F();
            ;
            {
                G();
            }
              ;
        }
        F(); ;
        G();
        ;
        while (a) { }
        ;
    }
}
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_size = 2;
        let expected = r#"class C
{
  void M()
  {
    foreach (var x in y)
    {
    }
          ;
    if (a)
    {
      F();
      ;
      {
        G();
      }
          ;
    }
    F(); ;
    G();
    ;
    while (a) { }
    ;
  }
}
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_size = 8;
        let expected = r#"class C
{
        void M()
        {
                foreach (var x in y)
                {
                }
                ;
                if (a)
                {
                        F();
                        ;
                        {
                                G();
                        }
                      ;
                }
                F(); ;
                G();
                ;
                while (a) { }
                ;
        }
}
"#;
        assert_ws(input, expected, &opts);
    }
}

#[test]
fn initializer_braces_in_a_moved_lambda_start_from_the_original_line() {
    // Verified with dotnet format: the braces of an object initializer or anonymous object get
    // line operations, placed in the first pass from the original column of the line of `new`,
    // then shifted with the outer lambda body (Dapper MiscTests.cs). dotnet is not idempotent
    // here: its second pass (checked too) moves them again.
    let input = r#"class C
{
        void M()
        {
                var ex = Assert.Throws(() =>
                {
                        var parameters = command
                            .MyModels
                            .Select(model => new
                            {
                                XXXId = model.XXXId,
                                AnotherId = model.AnotherId
                            })
                            .Select(model => new Foo
                            {
                                XXXId = model.XXXId,
                            })
                            .ToArray();
                });
        }
}
"#;
    {
        let opts = test_options();
        let expected = r#"class C
{
    void M()
    {
        var ex = Assert.Throws(() =>
        {
            var parameters = command
                        .MyModels
                        .Select(model => new
                    {
                        XXXId = model.XXXId,
                        AnotherId = model.AnotherId
                    })
                        .Select(model => new Foo
                    {
                        XXXId = model.XXXId,
                    })
                        .ToArray();
        });
    }
}
"#;
        let expected_again = r#"class C
{
    void M()
    {
        var ex = Assert.Throws(() =>
        {
            var parameters = command
                        .MyModels
                        .Select(model => new
                        {
                            XXXId = model.XXXId,
                            AnotherId = model.AnotherId
                        })
                        .Select(model => new Foo
                        {
                            XXXId = model.XXXId,
                        })
                        .ToArray();
        });
    }
}
"#;
        assert_ws_twice(input, expected, expected_again, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_size = 2;
        let expected = r#"class C
{
  void M()
  {
    var ex = Assert.Throws(() =>
    {
      var parameters = command
                      .MyModels
                      .Select(model => new
                {
                  XXXId = model.XXXId,
                  AnotherId = model.AnotherId
                })
                      .Select(model => new Foo
                {
                  XXXId = model.XXXId,
                })
                      .ToArray();
    });
  }
}
"#;
        let expected_again = r#"class C
{
  void M()
  {
    var ex = Assert.Throws(() =>
    {
      var parameters = command
                      .MyModels
                      .Select(model => new
                      {
                        XXXId = model.XXXId,
                        AnotherId = model.AnotherId
                      })
                      .Select(model => new Foo
                      {
                        XXXId = model.XXXId,
                      })
                      .ToArray();
    });
  }
}
"#;
        assert_ws_twice(input, expected, expected_again, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_size = 8;
        let expected = r#"class C
{
        void M()
        {
                var ex = Assert.Throws(() =>
                {
                        var parameters = command
                            .MyModels
                            .Select(model => new
                            {
                                    XXXId = model.XXXId,
                                    AnotherId = model.AnotherId
                            })
                            .Select(model => new Foo
                            {
                                    XXXId = model.XXXId,
                            })
                            .ToArray();
                });
        }
}
"#;
        assert_ws(input, expected, &opts);
    }
}

#[test]
fn flush_left_label_puts_the_comments_after_it_at_column_zero() {
    // Verified with dotnet format: the absolute zero indent block of a flush-left label spans
    // the trivia up to the next token, so comments after the label's colon go to column 0
    // (CsvHelper FloatFormatter.cs).
    let input = r#"class C
{
    void M()
    {
        F();
        // before label
    Label:
        // after label
        /* block */
        G();
    Other: // trailing
        H();
        if (a)
        {
            // before nested
            Nested:
                // after nested
                I();
        }
    }
}
"#;
    {
        let mut opts = test_options();
        opts.indent_labels = LabelIndentation::FlushLeft;
        let expected = r#"class C
{
    void M()
    {
        F();
// before label
Label:
// after label
/* block */
        G();
Other: // trailing
        H();
        if (a)
        {
// before nested
Nested:
// after nested
            I();
        }
    }
}
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_labels = LabelIndentation::NoChange;
        let expected = r#"class C
{
    void M()
    {
        F();
        // before label
        Label:
        // after label
        /* block */
        G();
        Other: // trailing
        H();
        if (a)
        {
            // before nested
            Nested:
            // after nested
            I();
        }
    }
}
"#;
        assert_ws(input, expected, &opts);
    }
}

#[test]
fn comments_before_an_indented_brace_stay_at_the_statement_level() {
    // Verified with dotnet format: csharp_indent_braces indents a brace by an indent block over
    // the brace's own span (IndentUserSettingsFormattingRule), so comments before `{` stay a
    // level left (CsvHelper FuzzTests.cs, Bogus ExtensionsForRandomizer.cs).
    let input = r#"class C
{
    // before method brace
    void M()
    // between
    {
        F();
        // before nested block
        {
            G();
        }
        if (a)
        // before if brace
        {
        }
        var f = () =>
        // before lambda brace
        {
        };
        switch (x)
        // before switch brace
        {
            case 1:
            // before case block
            {
                break;
            }
        }
    }
}
"#;
    {
        let mut opts = test_options();
        opts.indent_braces = true;
        let expected = r#"class C
    {
    // before method brace
    void M()
    // between
        {
        F();
        // before nested block
            {
            G();
            }
        if (a)
        // before if brace
            {
            }
        var f = () =>
        // before lambda brace
        {
        };
        switch (x)
        // before switch brace
            {
            case 1:
                // before case block
                    {
                    break;
                    }
            }
        }
    }
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_braces = true; opts.indent_size = 2;
        let expected = r#"class C
  {
  // before method brace
  void M()
  // between
    {
    F();
    // before nested block
      {
      G();
      }
    if (a)
    // before if brace
      {
      }
    var f = () =>
    // before lambda brace
    {
    };
    switch (x)
    // before switch brace
      {
      case 1:
        // before case block
          {
          break;
          }
      }
    }
  }
"#;
        assert_ws(input, expected, &opts);
    }
}

#[test]
fn comment_below_a_trailing_comment_aligns_when_its_token_moves() {
    // Verified with dotnet format: a `//` line below a trailing comment aligns with it when
    // Roslyn formats the trivia, also because the token after it moves (ComplexTrivia
    // WithIndentation; Dapper SqlMapper.cs with csharp_indent_braces), and stays when
    // CodeShapeAnalyzer leaves the trivia before a continuation token alone.
    let input = r#"class C
{
    void M()
    {
        if (a)
        {
            x = 1; // first
            // second
        }
        y = 2; // first
        // second
          z = 3;
        w = 4; // first
        // second
        v = 5;
        F(a, // first
        // second
            b);
    }
}
"#;
    {
        let opts = test_options();
        let expected = r#"class C
{
    void M()
    {
        if (a)
        {
            x = 1; // first
            // second
        }
        y = 2; // first
               // second
        z = 3;
        w = 4; // first
        // second
        v = 5;
        F(a, // first
        // second
            b);
    }
}
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_braces = true;
        let expected = r#"class C
    {
    void M()
        {
        if (a)
            {
            x = 1; // first
                   // second
            }
        y = 2; // first
               // second
        z = 3;
        w = 4; // first
        // second
        v = 5;
        F(a, // first
        // second
            b);
        }
    }
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_size = 2;
        let expected = r#"class C
{
  void M()
  {
    if (a)
    {
      x = 1; // first
             // second
    }
    y = 2; // first
           // second
    z = 3;
    w = 4; // first
           // second
    v = 5;
    F(a, // first
         // second
        b);
  }
}
"#;
        assert_ws(input, expected, &opts);
    }
}

#[test]
fn interpolation_holes_are_formatted_with_indented_braces() {
    // Verified with dotnet format: holes are formatted under csharp_indent_braces = true too
    // (Bogus README_Generator.cs); the wrapper used to format them follows the option.
    let input = r#"class C
{
    void M()
    {
        var a = $"{'`'+c.code+'`',-14}";
        var b = $"x{a+b}y{F(1,2)}";
        var c = $@"{a+b}";
        var d = $"{F(x =>
            {
                return x+1;
            })}";
    }
}
"#;
    {
        let mut opts = test_options();
        opts.indent_braces = true;
        let expected = r#"class C
    {
    void M()
        {
        var a = $"{'`' + c.code + '`',-14}";
        var b = $"x{a + b}y{F(1, 2)}";
        var c = $@"{a + b}";
        var d = $"{F(x =>
            {
                return x + 1;
            })}";
        }
    }
"#;
        assert_ws(input, expected, &opts);
    }
    {
        let mut opts = test_options();
        opts.indent_braces = true; opts.indent_size = 2;
        let expected = r#"class C
  {
  void M()
    {
    var a = $"{'`' + c.code + '`',-14}";
    var b = $"x{a + b}y{F(1, 2)}";
    var c = $@"{a + b}";
    var d = $"{F(x =>
        {
          return x + 1;
        })}";
    }
  }
"#;
        assert_ws(input, expected, &opts);
    }
}

#[test]
fn embedded_statement_owner_on_the_header_line_is_not_indented_after_a_line_break() {
    // Roslyn's AddEmbeddedStatementsIndentationOperation skips an embedded `if`/`while`/`lock`
    // written on the line of the token before it, judged on the document before formatting:
    // the line break `csharp_preserve_single_line_statements = false` adds leaves it at the
    // outer statement's column (checked with dotnet format).
    let input = r#"class C
{
    void M()
    {
        lock (s_sizeDict) if (s_sizeDict.TryGetValue(tupleType, out count))
        {
            return count;
        }
        while (a) if (b)
        {
            return count;
        }
        else if (b)
        {
        }
        lock (a) foreach (var x in y)
        {
        }
    }
}
"#;
    let expected = r#"class C
{
    void M()
    {
        lock (s_sizeDict)
        if (s_sizeDict.TryGetValue(tupleType, out count))
        {
            return count;
        }
        while (a)
        if (b)
        {
            return count;
        }
        else if (b)
        {
        }
        lock (a)
        foreach (var x in y)
        {
        }
    }
}
"#;
    // Formatted again, the statements now start their lines and are indented (dotnet too).
    let expected_again = r#"class C
{
    void M()
    {
        lock (s_sizeDict)
            if (s_sizeDict.TryGetValue(tupleType, out count))
            {
                return count;
            }
        while (a)
            if (b)
            {
                return count;
            }
            else if (b)
            {
            }
        lock (a)
            foreach (var x in y)
            {
            }
    }
}
"#;
    let mut opts = test_options();
    opts.preserve_single_line_statements = false;
    assert_ws_twice(input, expected, expected_again, &opts);
    assert_ws(input, input, &test_options());
}

#[test]
fn statement_with_blocks_embedded_on_the_header_line_indents_its_later_lines() {
    // Roslyn's embedded statement indentation block covers a `switch`/`try`/`checked`/`unsafe`
    // statement written on the `else`/`if` line: its `{`, sections and `finally` are indented
    // one level (checked with dotnet format). Expression statements keep their lines.
    let input = r#"class C
{
    void M()
    {
        if (a)
        {
        }
        else switch (message)
        {
            case 1:
                Foo(() =>
                {
                    x();
                });
                break;
        }
        while (a) try
        {
        }
        finally
        {
        }
        if (a) unchecked
        {
            x++;
        }
        if (a) using (x)
        {
        }
        if (a) unsafe
        {
        }
        if (a) Foo(delegate
        {
            x();
        });
        if (a) x = y switch
        {
            _ => 1
        };
    }
}
"#;
    let expected = r#"class C
{
    void M()
    {
        if (a)
        {
        }
        else switch (message)
            {
                case 1:
                    Foo(() =>
                    {
                        x();
                    });
                    break;
            }
        while (a) try
            {
            }
            finally
            {
            }
        if (a) unchecked
            {
                x++;
            }
        if (a) using (x)
        {
        }
        if (a) unsafe
            {
            }
        if (a) Foo(delegate
        {
            x();
        });
        if (a) x = y switch
        {
            _ => 1
        };
    }
}
"#;
    assert_ws(input, expected, &test_options());
    let input_kr = "class C {\n    void M() {\n        if (a) b();\n        else switch (m) {\n        case 1: break;\n        }\n        if (a) unchecked {\n            x++;\n        }\n    }\n}\n";
    let expected_kr = "class C {\n    void M() {\n        if (a) b();\n        else switch (m) {\n                case 1: break;\n            }\n        if (a) unchecked {\n                x++;\n            }\n    }\n}\n";
    let mut opts = test_options();
    opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    assert_ws(input_kr, expected_kr, &opts);
}

#[test]
fn clause_after_single_line_block_breaks_unless_the_statement_is_on_one_line() {
    // `NewLineUserSettingFormattingRule` puts `else`/`catch`/`finally` on a new line unless a
    // suppress operation on one line holds the gap: the whole if/try statement or an
    // enclosing brace pair, not the single-line block before the clause (checked with
    // dotnet format).
    let input = r#"class C
{
    void M()
    {
        if (a) { x(); } else { y(); }
        if (a) { } else if (b) { } else
        {
        }
        if (a) { } else switch (m)
        {
        }
        try { } catch { } finally
        {
        }
        try { } catch
        { } finally { }
        Action f = () => { if (a) { } else { } };
        while (x) if (a) { } else { }
        if (a)
        { } else { }
    }
}
"#;
    let expected = r#"class C
{
    void M()
    {
        if (a) { x(); } else { y(); }
        if (a) { }
        else if (b) { }
        else
        {
        }
        if (a) { }
        else switch (m)
            {
            }
        try { }
        catch { }
        finally
        {
        }
        try { }
        catch
        { }
        finally { }
        Action f = () => { if (a) { } else { } };
        while (x) if (a) { } else { }
        if (a)
        { }
        else { }
    }
}
"#;
    assert_ws(input, expected, &test_options());
}

#[test]
fn range_and_index_operators_join_their_operands_lines() {
    // SpacingFormattingRule gives the `..` of a range (on the side of an operand) and the `^`
    // of an index no space with `ForceSpaces`, which joins the lines unless a comment sits
    // between. Spreads and slice patterns keep theirs (checked with dotnet format).
    let input = r#"class C
{
    void M()
    {
        var a = s[
            x..
            y];
        var b = s[x
            ..y];
        var c = s[
            x..
            ];
        var d = s[
            ..
            y];
        var e = s[^
            1];
        var f = s[x.. // c
            y];
        var g = s[x.. /* c */
            y];
        int[] h = [..
            x, ..
            y];
        var i = x ^
            y;
        if (o is [1,
            ..
            var z]) { }
    }
}
"#;
    let expected = r#"class C
{
    void M()
    {
        var a = s[
            x..y];
        var b = s[x..y];
        var c = s[
            x..
            ];
        var d = s[
            ..y];
        var e = s[^1];
        var f = s[x.. // c
            y];
        var g = s[x.. /* c */
            y];
        int[] h = [..
            x, ..
            y];
        var i = x ^
            y;
        if (o is [1,
            ..
            var z]) { }
    }
}
"#;
    assert_ws(input, expected, &test_options());
}

#[test]
fn close_brace_of_a_body_breaks_before_the_comma_of_a_switch_expression_arm() {
    // TokenBasedFormattingRule's `} *` line break: the SDK's Roslyn makes no exception for
    // the comma of a switch expression (it does for argument lists, initializers, tuples,
    // declarators and collection expressions); a switch expression on one line is held by
    // its suppress operation (checked with dotnet format).
    let input = r#"class C
{
    void M()
    {
        F(() =>
        {
        }, 1);
        Action[] e = [() =>
        {
        }, null];
        var f = x switch
        {
            1 => () =>
            {
            }, _ => null
        };
        var g = x switch
        {
            1 => new X
            {
                A = 1
            },
            2 => delegate { },
            _ => null
        };
        var h = x switch { 1 => () => { }, _ => null };
    }
}
"#;
    let expected = r#"class C
{
    void M()
    {
        F(() =>
        {
        }, 1);
        Action[] e = [() =>
        {
        }, null];
        var f = x switch
        {
            1 => () =>
            {
            }
            ,
            _ => null
        };
        var g = x switch
        {
            1 => new X
            {
                A = 1
            },
            2 => delegate { }
            ,
            _ => null
        };
        var h = x switch { 1 => () => { }, _ => null };
    }
}
"#;
    assert_ws(input, expected, &test_options());
}

#[test]
fn leading_comma_in_object_initializer_keeps_its_column_with_the_creation_line() {
    // A `,` that starts a line in an object initializer or anonymous type has no line
    // operation in Roslyn: it stays where it is, shifted only with the line of its alignment
    // block's base token (checked with dotnet format).
    let input = r#"class C
{
    object M()
    {
            var a = new P
            {
                Inner =
                {
                    A = 1
                        ,
                    B = 2
                },
                X = new Q { A = 1
                    , B = 2 }
            };
            F(new P
            {
                A = 1
                      ,
                B = 2
            });
            var b = x with
            {
                A = 1
                      ,
                B = 2
            };
            var c = new
            {
                A = 1
                      ,
                B = 2
            };
        var d = new P()
        {
            A = 1
                  ,
            B = 2
        };
    }
}
"#;
    let expected = r#"class C
{
    object M()
    {
        var a = new P
        {
            Inner =
                {
                    A = 1
                        ,
                    B = 2
                },
            X = new Q
            {
                A = 1
                ,
                B = 2
            }
        };
        F(new P
        {
            A = 1
                  ,
            B = 2
        });
        var b = x with
        {
            A = 1
                  ,
            B = 2
        };
        var c = new
        {
            A = 1
                  ,
            B = 2
        };
        var d = new P()
        {
            A = 1
                  ,
            B = 2
        };
    }
}
"#;
    assert_ws(input, expected, &test_options());
}

#[test]
fn member_continuation_lines_move_with_the_attribute_that_starts_the_member() {
    // AnchorIndentationFormattingRule anchors a member on its first token, the `[` of its
    // first attribute list: continuation lines (`=> 1`, wrapped parameters or arguments) move
    // by that line's indentation change, not the declaration line's (checked with dotnet
    // format).
    let input = r#"class C
{
    [Foo]
        public int M()
            => 1;

        [Foo]
    public int N()
        => 1;

    [Foo]
        public int P(int a,
                int b)
    {
        return 1;
    }

        [Foo]
    int Q { get; } = F(1,
        2);

    [Foo] public int R()
            => 1;

    [Foo]
    [Bar]
        public int S()
            => 1;
}
"#;
    let expected = r#"class C
{
    [Foo]
    public int M()
            => 1;

    [Foo]
    public int N()
    => 1;

    [Foo]
    public int P(int a,
                int b)
    {
        return 1;
    }

    [Foo]
    int Q { get; } = F(1,
    2);

    [Foo]
    public int R()
            => 1;

    [Foo]
    [Bar]
    public int S()
            => 1;
}
"#;
    assert_ws(input, expected, &test_options());
}

#[test]
fn do_statement_embedded_statement_and_while_split_without_single_line_statements() {
    // With `csharp_preserve_single_line_statements = false`, a `do` statement's embedded
    // statement (an `if` too) goes below `do`, and `while` below a non-block embedded
    // statement; a block keeps `} while` (checked with dotnet format).
    let input = r#"class C
{
    void M()
    {
        do x(); while (a);
        do if (a)
        {
            b();
        }
        while (x);
        do x();
        while (a);
        do { x(); } while (a);
        do
            x(); while (a);
        Action f = () => { do x(); while (a); };
    }
}
"#;
    let expected = r#"class C
{
    void M()
    {
        do
            x();
        while (a);
        do
        if (a)
        {
            b();
        }
        while (x);
        do
            x();
        while (a);
        do
        { x(); } while (a);
        do
            x();
        while (a);
        Action f = () => { do x(); while (a); };
    }
}
"#;
    // Formatted again, the `if` now starts its line and is indented (dotnet too).
    let expected_again = r#"class C
{
    void M()
    {
        do
            x();
        while (a);
        do
            if (a)
            {
                b();
            }
        while (x);
        do
            x();
        while (a);
        do
        { x(); } while (a);
        do
            x();
        while (a);
        Action f = () => { do x(); while (a); };
    }
}
"#;
    let mut opts = test_options();
    opts.preserve_single_line_statements = false;
    assert_ws_twice(input, expected, expected_again, &opts);
}

#[test]
fn switch_expression_brace_in_a_lambda_body_follows_the_lambda_context() {
    // NewLineUserSettingFormattingRule checks the lambda context (`{`'s grandparent is the
    // lambda) before the switch expression's: with `lambdas`, a `{` on the line before gets
    // a line break (ForceLinesIfOnSingleLine), but one already on its own line is joined by
    // the switch expression's space operation unless `object_collection_array_initializers`
    // is set; without `lambdas` it is joined (checked with dotnet format).
    let input = r#"class C
{
    int M(int x)
    {
            G(y => y switch
                {
                    _ => 1,
                });
        G(y => y switch
    {
        _ => 1,
    });
        G(a => b => b switch {
            _ => 1,
        });
        G(delegate (int y) { return y switch {
            _ => 1,
        }; });
    }
}
"#;
    let expected_ocai = r#"class C {
    int M(int x) {
        G(y => y switch {
            _ => 1,
        });
        G(y => y switch {
            _ => 1,
        });
        G(a => b => b switch {
            _ => 1,
        });
        G(delegate (int y) {
            return y switch
            {
                _ => 1,
            };
        });
    }
}
"#;
    let expected_lambdas = r#"class C {
    int M(int x) {
        G(y => y switch {
            _ => 1,
        });
        G(y => y switch {
            _ => 1,
        });
        G(a => b => b switch
        {
            _ => 1,
        });
        G(delegate (int y) {
            return y switch {
                _ => 1,
            };
        });
    }
}
"#;
    let mut opts = test_options();
    opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    opts.new_line_before_open_brace.object_collection_array_initializers = true;
    assert_ws(input, expected_ocai, &opts);
    opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    opts.new_line_before_open_brace.lambdas = true;
    // dotnet format oscillates: formatted again, each `{` flips back (dotnet too).
    let expected_lambdas_again = r#"class C {
    int M(int x) {
        G(y => y switch
        {
            _ => 1,
        });
        G(y => y switch
        {
            _ => 1,
        });
        G(a => b => b switch {
            _ => 1,
        });
        G(delegate (int y) {
            return y switch {
                _ => 1,
            };
        });
    }
}
"#;
    assert_ws_twice(input, expected_lambdas, expected_lambdas_again, &opts);
}

#[test]
fn property_pattern_after_a_typeless_positional_paren_gets_a_space_without_initializer_braces() {
    // With `object_collection_array_initializers` off, NewLineUserSettingFormattingRule gives
    // a property pattern's `{` one space (ForceSpaces). SpacingFormattingRule answers first
    // for the `(` of a parenthesized pattern or of a positional pattern after a type, not for
    // a positional pattern's leading `(` (checked with dotnet format).
    let input = r#"class C
{
    void M()
    {
        if (x is ({ } r)) { }
        if (x is not ({ })) { }
        if (x is T({ } r, 1)) { }
        if (x is ({ A: 1 } and { B: 2 })) { }
        var y = x switch { ({ } a, 1) => 1, _ => 3 };
        if (x is ( { } r, var l)) { }
        if (x is {A:{}}) { }
        if (x is ({} r)) { }
    }
}
"#;
    let expected = r#"class C {
    void M() {
        if (x is ({ } r)) { }
        if (x is not ({ })) { }
        if (x is T({ } r, 1)) { }
        if (x is ({ A: 1 } and { B: 2 })) { }
        var y = x switch { ( { } a, 1) => 1, _ => 3 };
        if (x is ( { } r, var l)) { }
        if (x is { A: { } }) { }
        if (x is ({ } r)) { }
    }
}
"#;
    let mut opts = test_options();
    opts.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    assert_ws(input, expected, &opts);
}

#[test]
fn anchored_lambda_brace_moves_by_its_anchor_before_the_late_shift() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): the `{` of a lambda body, and of
    // a switch expression that is a lambda's body, gets `ForceLinesIfOnSingleLine`
    // (`NewLineUserSettingFormattingRule`), so the first pass leaves it where it was and the
    // anchor phase moves it by the delta its anchor's line has then: before the last pass
    // (`ApplyBaseTokenIndentationChangesFromTo`) shifts that line with an outer lambda body or
    // an initializer whose base line an anchor moved (`.AddRetry(new()`). The lines placed
    // from the `{` in the first pass (arms, statements, `}`) move with that last shift only.
    // dotnet is not idempotent there: the second pass is checked too.
    let input = "class C\n{\n    void M()\n    {\n        F(b =>\n        {\n            b.Add(new O\n            {\n                S = args => args.Outcome switch\n                {\n                    A => 1,\n                    _ => 2,\n                },\n            });\n        });\n        var p = new B()\n            .AddRetry(new()\n            {\n                S = args => args.Outcome switch\n                {\n                    { E: X } => 1,\n                    _ => 2,\n                },\n            })\n            .AddChaos(new O\n            {\n                G = static async args =>\n                {\n                    await Task.Delay(1);\n                },\n            })\n            .Build();\n    }\n}\n";
    let mut options = test_options();
    assert_ws(input, input, &options);
    options.indent_size = 2;
    assert_ws_twice(input, "class C\n{\n  void M()\n  {\n    F(b =>\n    {\n      b.Add(new O\n      {\n        S = args => args.Outcome switch\n            {\n              A => 1,\n              _ => 2,\n            },\n      });\n    });\n    var p = new B()\n        .AddRetry(new()\n        {\n          S = args => args.Outcome switch\n              {\n              { E: X } => 1,\n              _ => 2,\n            },\n        })\n        .AddChaos(new O\n        {\n          G = static async args =>\n              {\n              await Task.Delay(1);\n            },\n        })\n        .Build();\n  }\n}\n", "class C\n{\n  void M()\n  {\n    F(b =>\n    {\n      b.Add(new O\n      {\n        S = args => args.Outcome switch\n            {\n              A => 1,\n              _ => 2,\n            },\n      });\n    });\n    var p = new B()\n        .AddRetry(new()\n        {\n          S = args => args.Outcome switch\n              {\n                { E: X } => 1,\n                _ => 2,\n              },\n        })\n        .AddChaos(new O\n        {\n          G = static async args =>\n              {\n                await Task.Delay(1);\n              },\n        })\n        .Build();\n  }\n}\n", &options);
    options.indent_braces = true;
    assert_ws_twice(input, "class C\n  {\n  void M()\n    {\n    F(b =>\n    {\n      b.Add(new O\n        {\n        S = args => args.Outcome switch\n            {\n              A => 1,\n              _ => 2,\n              },\n        });\n    });\n    var p = new B()\n        .AddRetry(new()\n          {\n          S = args => args.Outcome switch\n              {\n                { E: X } => 1,\n              _ => 2,\n              },\n          })\n        .AddChaos(new O\n          {\n          G = static async args =>\n              {\n              await Task.Delay(1);\n            },\n          })\n        .Build();\n    }\n  }\n", "class C\n  {\n  void M()\n    {\n    F(b =>\n    {\n      b.Add(new O\n        {\n        S = args => args.Outcome switch\n            {\n              A => 1,\n              _ => 2,\n              },\n        });\n    });\n    var p = new B()\n        .AddRetry(new()\n          {\n          S = args => args.Outcome switch\n              {\n                  { E: X } => 1,\n                _ => 2,\n                },\n          })\n        .AddChaos(new O\n          {\n          G = static async args =>\n              {\n                await Task.Delay(1);\n              },\n          })\n        .Build();\n    }\n  }\n", &options);
}

#[test]
fn collection_expression_close_after_a_trailing_comma_shifts_with_its_alignment_block() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): the `]` of a multi-line
    // collection expression after a trailing `,` has a line operation, suppressed (wrapping is
    // looked up between the tokens), so neither the first pass nor the anchors move it. Its
    // pair is not spacing-suppressed (edge-exclusive lookup up to `]`'s end), so the last pass
    // shifts it with the collection's alignment block (`AddBracketIndentationOperation`,
    // relative to the first token on the line of the token before `[`) when an anchor moved
    // that line: an argument continuation line, not the line of `(` or `=`.
    let options = test_options();
    assert_ws("class C\n{\n    void M()\n    {\n            var instance = Activator.CreateInstance(\n                typeof(CachePolicy),\n                [\n                    syncCacheProvider,\n                    onCachePutError,\n                ],\n                null)!;\n            var i2 = Activator.CreateInstance(\n                [\n                    syncCacheProvider,\n                    onCachePutError,\n                ]);\n            var i3 = Activator.CreateInstance(\n                [\n                    syncCacheProvider,\n                    onCachePutError\n                ],\n                null);\n            var i4 = Activator.CreateInstance(\n                a, [\n                    syncCacheProvider,\n                    onCachePutError,\n                ],\n                null);\n            F(a,\n                [\n                    syncCacheProvider,\n                    onCachePutError,\n                ]);\n            int[] z = [\n                1,\n                2,\n            ];\n    }\n}\n", "class C\n{\n    void M()\n    {\n        var instance = Activator.CreateInstance(\n            typeof(CachePolicy),\n            [\n                syncCacheProvider,\n                    onCachePutError,\n            ],\n            null)!;\n        var i2 = Activator.CreateInstance(\n            [\n                syncCacheProvider,\n                    onCachePutError,\n                ]);\n        var i3 = Activator.CreateInstance(\n            [\n                syncCacheProvider,\n                    onCachePutError\n            ],\n            null);\n        var i4 = Activator.CreateInstance(\n            a, [\n                syncCacheProvider,\n                    onCachePutError,\n            ],\n            null);\n        F(a,\n            [\n                syncCacheProvider,\n                    onCachePutError,\n                ]);\n        int[] z = [\n            1,\n                2,\n            ];\n    }\n}\n", &options);
}

#[test]
fn collection_expression_open_moves_by_its_anchors_delta_before_the_late_shift() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): the `[` of a multi-line
    // collection expression on its own line is an argument continuation: it moves with its
    // anchor, the statement (an initializer item is no anchor), by the delta the statement's
    // line has when the anchors apply, before the last pass shifts that line with an outer
    // lambda body.
    let mut options = test_options();
    options.indent_size = 2;
    assert_ws("class C\n{\n    void M()\n    {\n            F(x =>\n            {\n                G(a,\n                    [\n                        1,\n                        2,\n                    ]);\n                G(a,\n                    [\n                        1,\n                        2,\n                    ],\n                    b);\n            });\n        var o = new O\n        {\n            A = F(a,\n                [\n                    1,\n                    2,\n                ],\n                b),\n        };\n        var q = x\n            .Where(a,\n                [\n                    1,\n                    2,\n                ],\n                b)\n            .ToList();\n        return (a,\n            [\n                1,\n            ],\n            b);\n    }\n}\n", "class C\n{\n  void M()\n  {\n    F(x =>\n    {\n      G(a,\n                  [\n                      1,\n                        2,\n            ]);\n      G(a,\n                  [\n                      1,\n                        2,\n            ],\n                  b);\n    });\n    var o = new O\n    {\n      A = F(a,\n            [\n                1,\n                    2,\n                ],\n            b),\n    };\n    var q = x\n        .Where(a,\n            [\n                1,\n                    2,\n            ],\n            b)\n        .ToList();\n    return (a,\n        [\n            1,\n            ],\n        b);\n  }\n}\n", &options);
}

#[test]
fn condition_continuation_moves_with_its_statements_anchor() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): a line continuing the condition
    // of an `if`, `while` or `do`-`while` has no line operation and moves with the
    // statement's anchor (its first token), by the delta that line has when the anchors apply:
    // not with the line of `(`, `} while (`, which `csharp_indent_braces` moves otherwise
    // than `do`, nor with an outer lambda body's later shift.
    let mut options = test_options();
    options.indent_braces = true;
    assert_ws("class C\n{\n    void M()\n    {\n            do\n            {\n                F();\n            } while (\n                // c\n                a\n                && b);\n            do\n            {\n                F();\n            } while (\n                a\n                && b);\n            do\n            {\n                F();\n            } while (a\n                && b);\n            do\n            {\n                F();\n            }\n            while (a\n                && b);\n    }\n}\n", "class C\n    {\n    void M()\n        {\n        do\n            {\n            F();\n            } while (\n            // c\n            a\n            && b);\n        do\n            {\n            F();\n            } while (\n            a\n            && b);\n        do\n            {\n            F();\n            } while (a\n            && b);\n        do\n            {\n            F();\n            }\n        while (a\n            && b);\n        }\n    }\n", &options);
    options.indent_braces = false;
    options.indent_size = 2;
    assert_ws("class C\n{\n    void M()\n    {\n            F(x =>\n            {\n                if (a\n                    && b)\n                {\n                }\n                while (\n                    a\n                    && b)\n                {\n                }\n                do\n                {\n                    F();\n                } while (\n                    a\n                    && b);\n                do\n                {\n                    F();\n                }\n                while (\n                    a);\n            });\n        var o = new O\n        {\n            A = () =>\n            {\n                do\n                {\n                } while (\n                    a);\n            },\n        };\n    }\n}\n", "class C\n{\n  void M()\n  {\n    F(x =>\n    {\n      if (a\n                  && b)\n      {\n      }\n      while (\n                  a\n                  && b)\n      {\n      }\n      do\n      {\n        F();\n      } while (\n                  a\n                  && b);\n      do\n      {\n        F();\n      }\n      while (\n                  a);\n    });\n    var o = new O\n    {\n      A = () =>\n      {\n        do\n        {\n        } while (\n                  a);\n      },\n    };\n  }\n}\n", &options);
}

#[test]
fn switch_expression_brace_moved_to_its_own_line_is_placed_by_the_first_pass() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): the `{` of a switch expression
    // that is a lambda's body gets `ForceLinesIfOnSingleLine`; one on the line of `switch` is
    // moved to its own line then, indented in the first pass from the first token of the line
    // where the switch expression starts (its alignment block), with the
    // `csharp_indent_braces` level. Only a `{` already on its own line is left to its anchor.
    let mut options = test_options();
    options.indent_size = 2;
    options.indent_braces = true;
    assert_ws("class C\n{\n    string M()\n    {\n        return Regex.Replace(template, @\"x\", match => match.Value switch {\n            \"a\" => 1,\n            // c\n            _ => match.Value\n        });\n    }\n    void N()\n    {\n            sw.Sections.ReplaceList(sw.Sections.OrderBy(s => s.Body switch {\n                Branch b => b.TargetILOffset,\n                _ => (int?)null\n            }).ThenBy(s => s.Labels.Values.FirstOrDefault()));\n            F(x =>\n            {\n                var q = s => s.Body switch {\n                    Branch b => 1,\n                    _ => 2\n                };\n            });\n    }\n}\n", "class C\n  {\n  string M()\n    {\n    return Regex.Replace(template, @\"x\", match => match.Value switch\n      {\n        \"a\" => 1,\n        // c\n        _ => match.Value\n        });\n    }\n  void N()\n    {\n    sw.Sections.ReplaceList(sw.Sections.OrderBy(s => s.Body switch\n      {\n        Branch b => b.TargetILOffset,\n        _ => (int?)null\n        }).ThenBy(s => s.Labels.Values.FirstOrDefault()));\n    F(x =>\n    {\n      var q = s => s.Body switch\n        {\n          Branch b => 1,\n          _ => 2\n          };\n    });\n    }\n  }\n", &options);
}

#[test]
fn closing_paren_in_an_initializer_item_moves_with_the_enclosing_anchor() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): a `)` closing a multi-line
    // argument list on its own line has no line operation, like the arguments, and an
    // initializer item is no anchor (`AnchorIndentationFormattingRule`): it moves with the
    // statement, not with the item's line.
    let mut options = test_options();
    options.indent_size = 2;
    assert_ws("class C\n{\n    void M()\n    {\n            Expression expr = new BinaryOperatorExpression {\n                Left = new IdentifierExpression(\"p\"),\n                Right = new LambdaExpression {\n                    Body = new BinaryOperatorExpression(\n                        new IdentifierExpression(\"a\"),\n                        new IdentifierExpression(\"b\")\n                    )\n                }\n            };\n            Expression e2 = new CastExpression {\n                Type = new PrimitiveType(\"int\"),\n                Expression = new UnaryOperatorExpression(\n                    UnaryOperatorType.Minus, new IdentifierExpression(\"a\")\n                )\n            };\n            Expression e3 = new CastExpression\n            {\n                Expression = new UnaryOperatorExpression(\n                    UnaryOperatorType.Minus, new IdentifierExpression(\"a\")\n                )\n            };\n    }\n}\n", "class C\n{\n  void M()\n  {\n    Expression expr = new BinaryOperatorExpression\n    {\n      Left = new IdentifierExpression(\"p\"),\n      Right = new LambdaExpression\n      {\n        Body = new BinaryOperatorExpression(\n                new IdentifierExpression(\"a\"),\n                new IdentifierExpression(\"b\")\n            )\n      }\n    };\n    Expression e2 = new CastExpression\n    {\n      Type = new PrimitiveType(\"int\"),\n      Expression = new UnaryOperatorExpression(\n            UnaryOperatorType.Minus, new IdentifierExpression(\"a\")\n        )\n    };\n    Expression e3 = new CastExpression\n    {\n      Expression = new UnaryOperatorExpression(\n            UnaryOperatorType.Minus, new IdentifierExpression(\"a\")\n        )\n    };\n  }\n}\n", &options);
}

#[test]
fn continuation_after_a_clause_keyword_moves_by_its_anchor_phase_delta() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): the condition of `else if (` or
    // a `catch ... when (` filter continues on lines anchored to the first token of the
    // clause's line (`else`, `catch`), which has a line operation: in a lambda body that
    // moves after the anchors, the first pass places that line from the body's unmoved `{`,
    // the anchor moves the continuation by that line's delta then, and the last pass shifts
    // the clause's line but not the continuation, already moved.
    let mut options = test_options();
    options.indent_size = 2;
    options.indent_braces = true;
    assert_ws("class C\n{\n    async Task M()\n    {\n        return await console.RunExclusive(async () =>\n        {\n            while (true)\n            {\n                if (Choices.Count > 0)\n                {\n                    F();\n                }\n                else if (!TypeConverterHelper.TryConvert(input) ||\n                         result == null)\n                {\n                    continue;\n                }\n                try\n                {\n                    G();\n                }\n                catch (Exception ex) when (\n                    ex is InvalidOperationException\n                    || ex is InvalidDataException)\n                {\n                }\n            }\n        });\n    }\n}\n", "class C\n  {\n  async Task M()\n    {\n    return await console.RunExclusive(async () =>\n    {\n      while (true)\n        {\n        if (Choices.Count > 0)\n          {\n          F();\n          }\n        else if (!TypeConverterHelper.TryConvert(input) ||\n                     result == null)\n          {\n          continue;\n          }\n        try\n          {\n          G();\n          }\n        catch (Exception ex) when (\n                ex is InvalidOperationException\n                || ex is InvalidDataException)\n          {\n          }\n        }\n    });\n    }\n  }\n", &options);
}

#[test]
fn directive_before_a_moved_collection_expression_edge_stays_at_column_zero() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): the trivia before the `]` of a
    // frozen collection expression that its anchor moves is formatted (its pair is not
    // suppressed): a comment there moves with `]`, a directive other than `#region` goes to
    // column 0.
    let options = test_options();
    assert_ws("class C\n{\n    int[] M()\n    {\n            return [\n                1,\n#if !A\n                2\n#endif\n            ];\n    }\n    void N()\n    {\n            F(a,\n                b\n#if !A\n                , c\n#endif\n            );\n            return [\n                1,\n                2\n                // c\n            ];\n    }\n}\n", "class C\n{\n    int[] M()\n    {\n        return [\n            1,\n#if !A\n                2\n#endif\n        ];\n    }\n    void N()\n    {\n        F(a,\n            b\n#if !A\n            , c\n#endif\n        );\n        return [\n            1,\n                2\n        // c\n        ];\n    }\n}\n", &options);
}

#[test]
fn initializer_brace_in_an_ignored_declaration_keeps_its_first_pass_column() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): with
    // `csharp_space_around_declaration_statements = ignore`, the declaration is spacing-
    // suppressed, so no anchor or base token delta reaches an object initializer's `{`
    // there: it stays where the first pass put it, from the line of `new` before the last
    // pass shifted that line with an outer lambda body (the statement itself, whose pair is
    // not suppressed, gets the shift). dotnet is not idempotent there.
    let mut options = test_options();
    options.space_around_declaration_statements = DeclarationStatementSpacing::Ignore;
    assert_ws_twice("class C\n{\n   void M()\n   {\n      X = type.GetProperties()\n         .SelectMany(p =>\n            {\n               return p.Select(mi =>\n                     {\n                        var mm = new MustashMethod\n                           {\n                              Name = 1,\n                              Method = mi,\n                           };\n                        var a = new[]\n                        {\n                           1,\n                        };\n                        return mm;\n                     });\n            });\n      F(x =>\n         {\n            var o = new O\n            {\n               A = 1,\n            };\n         });\n   }\n}\n", "class C\n{\n    void M()\n    {\n        X = type.GetProperties()\n           .SelectMany(p =>\n              {\n                  return p.Select(mi =>\n                      {\n                           var mm = new MustashMethod\n                         {\n                             Name = 1,\n                             Method = mi,\n                         };\n                           var a = new[]\n                        {\n                           1,\n                        };\n                           return mm;\n                       });\n              });\n        F(x =>\n           {\n               var o = new O\n             {\n                 A = 1,\n             };\n           });\n    }\n}\n", "class C\n{\n    void M()\n    {\n        X = type.GetProperties()\n           .SelectMany(p =>\n              {\n                  return p.Select(mi =>\n                      {\n                          var mm = new MustashMethod\n                          {\n                              Name = 1,\n                              Method = mi,\n                          };\n                          var a = new[]\n                        {\n                           1,\n                        };\n                          return mm;\n                      });\n              });\n        F(x =>\n           {\n               var o = new O\n               {\n                   A = 1,\n               };\n           });\n    }\n}\n", &options);
}

#[test]
fn initializer_brace_inside_an_ignored_declaration_keeps_its_line_target() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): a nested initializer `{`
    // whose line (`Inner = new`) is itself inside the suppressed declaration follows that
    // line; only a line starting with the declaration's first token takes the late shift
    // the brace does not get.
    let mut options = test_options();
    options.space_around_declaration_statements = DeclarationStatementSpacing::Ignore;
    assert_ws("class C\n{\n\tvoid M()\n\t{\n\t\t{\n\t\t\tvar query = from e in db.GetTable<SomeEntity>()\n\t\t\t\tselect new\n\t\t\t\t{\n\t\t\t\t\tV1 = e.Other!.StrValue + \"_B\",\n\t\t\t\t\te.Other,\n\t\t\t\t\tInner = new\n\t\t\t\t\t{\n\t\t\t\t\t\te.Other.Id,\n\t\t\t\t\t\te.Other.StrValue\n\t\t\t\t\t}\n\t\t\t\t};\n\t\t}\n\t}\n}\n", "class C\n{\n    void M()\n    {\n        {\n            var query = from e in db.GetTable<SomeEntity>()\n                        select new\n                        {\n                            V1 = e.Other!.StrValue + \"_B\",\n                            e.Other,\n                            Inner = new\n                            {\n                                e.Other.Id,\n                                e.Other.StrValue\n                            }\n                        };\n        }\n    }\n}\n", &options);
}

#[test]
fn with_initializer_members_go_on_their_own_lines_whatever_the_object_initializer_option() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): a `with { }` initializer is a
    // `WithInitializerExpression`, whose commas `NewLineUserSettingFormattingRule` does not
    // override, so `csharp_new_line_before_members_in_object_initializers = false` keeps
    // `new C { A = 1, B = 2 }` members together but still splits multi-line `with` ones.
    let mut options = test_options();
    options.new_line_before_members_in_object_initializers = false;
    let input = "class C\n{\n    void M()\n    {\n        var s = x with\n        {\n            A = 1, B = 2\n        };\n        var t = new C\n        {\n            A = 1, B = 2\n        };\n        var u = x with { A = 1, B = 2 };\n        var v = new { A = 1, B = 2 };\n        var w = new\n        {\n            A = 1, B = 2\n        };\n        var y = x with\n        {\n            A = 1, B = 2,\n        };\n    }\n}\n";
    let expected = "class C\n{\n    void M()\n    {\n        var s = x with\n        {\n            A = 1,\n            B = 2\n        };\n        var t = new C\n        {\n            A = 1, B = 2\n        };\n        var u = x with { A = 1, B = 2 };\n        var v = new { A = 1, B = 2 };\n        var w = new\n        {\n            A = 1,\n            B = 2\n        };\n        var y = x with\n        {\n            A = 1,\n            B = 2,\n        };\n    }\n}\n";
    assert_eq!(format_str(input, &options).formatted, expected);
}

#[test]
fn blocks_after_a_multi_line_string_are_relative_to_the_line_where_the_string_starts() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): the alignment blocks of a
    // switch expression, a lambda body and an initializer are relative to the first token on
    // the line of their base token, which Roslyn's `FirstTokenOfBaseTokenLine` finds past a
    // multi-line raw, verbatim or interpolated string ending on that line.
    let input = "class C\n{\n    void M(string scenario)\n    {\n        var source3 = \"\"\"\n            abc\n            \"\"\" + (scenario switch {\n                \"namespaces\" => \"x\",\n                _ => \"y\"\n            });\n        var source4 = @\"\n            abc\n            \" + (scenario switch {\n                \"namespaces\" => \"x\",\n                _ => \"y\"\n            });\n        var source5 = $\"\"\"\n            abc {x}\n            \"\"\" + (scenario switch {\n                \"namespaces\" => \"x\",\n                _ => \"y\"\n            });\n        F(\"\"\"\n            abc\n            \"\"\", scenario switch {\n                \"namespaces\" => \"x\",\n                _ => \"y\"\n            });\n        var source6 = \"\"\"\n            abc\n            \"\"\" + F(() => {\n                return 1;\n            });\n        var source7 = \"\"\"\n            abc\n            \"\"\" + new C {\n                A = 1,\n            };\n        var source8 = \"\"\"\n            abc\n            \"\"\" + new {\n                A = 1,\n            };\n        var source9 = \"\"\"\n            abc\n            \"\"\" + new[] {\n                1,\n            };\n    }\n}\n";
    assert_eq!(format_str(input, &test_options()).formatted, "class C\n{\n    void M(string scenario)\n    {\n        var source3 = \"\"\"\n            abc\n            \"\"\" + (scenario switch\n        {\n            \"namespaces\" => \"x\",\n            _ => \"y\"\n        });\n        var source4 = @\"\n            abc\n            \" + (scenario switch\n        {\n            \"namespaces\" => \"x\",\n            _ => \"y\"\n        });\n        var source5 = $\"\"\"\n            abc {x}\n            \"\"\" + (scenario switch\n        {\n            \"namespaces\" => \"x\",\n            _ => \"y\"\n        });\n        F(\"\"\"\n            abc\n            \"\"\", scenario switch\n        {\n            \"namespaces\" => \"x\",\n            _ => \"y\"\n        });\n        var source6 = \"\"\"\n            abc\n            \"\"\" + F(() =>\n        {\n            return 1;\n        });\n        var source7 = \"\"\"\n            abc\n            \"\"\" + new C\n        {\n            A = 1,\n        };\n        var source8 = \"\"\"\n            abc\n            \"\"\" + new\n        {\n            A = 1,\n        };\n        var source9 = \"\"\"\n            abc\n            \"\"\" + new[] {\n                1,\n            };\n    }\n}\n");
    let mut options = test_options();
    options.new_line_before_open_brace = csfmt_config::NewLineBeforeOpenBrace::none();
    assert_eq!(format_str(input, &options).formatted, "class C {\n    void M(string scenario) {\n        var source3 = \"\"\"\n            abc\n            \"\"\" + (scenario switch {\n            \"namespaces\" => \"x\",\n            _ => \"y\"\n        });\n        var source4 = @\"\n            abc\n            \" + (scenario switch {\n            \"namespaces\" => \"x\",\n            _ => \"y\"\n        });\n        var source5 = $\"\"\"\n            abc {x}\n            \"\"\" + (scenario switch {\n            \"namespaces\" => \"x\",\n            _ => \"y\"\n        });\n        F(\"\"\"\n            abc\n            \"\"\", scenario switch {\n            \"namespaces\" => \"x\",\n            _ => \"y\"\n        });\n        var source6 = \"\"\"\n            abc\n            \"\"\" + F(() => {\n            return 1;\n        });\n        var source7 = \"\"\"\n            abc\n            \"\"\" + new C {\n            A = 1,\n        };\n        var source8 = \"\"\"\n            abc\n            \"\"\" + new {\n            A = 1,\n        };\n        var source9 = \"\"\"\n            abc\n            \"\"\" + new[] {\n                1,\n            };\n    }\n}\n");
}

#[test]
fn property_pattern_braces_join_the_previous_line_unless_spacing_rule_answers_first() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401), `csharp_new_line_before_open_brace
    // = none`: `NewLineUserSettingFormattingRule` gives the gap before a property pattern's `{`
    // no line operation (also after a switch expression arm's `,`) and forces one space,
    // except before the `{` starting an arm whose pattern is that recursive pattern.
    // `SpacingFormattingRule` answers first after `or` / `and`, `not`, a list pattern's `[`
    // or `,` and a parenthesized or typed positional pattern's `(`: those keep the line break.
    let mut options = test_options();
    options.new_line_before_open_brace = csfmt_config::NewLineBeforeOpenBrace::none();
    let cases = [
        ("class C\n{\n    int M(object x)\n    {\n        var a = x switch\n        {\n            { A: 1 } => 1,\n            { A: 2 } or { B: 2 } => 2,\n            { A: 3 } and { B: 3 } => 3,\n            { A: 4 } when x != null => 4,\n            (1, 2) => 5,\n            [1] => 6,\n            ({ A: 5 }) => 7,\n            _ => 0,\n        };\n        var b = x is { A: 1 } or\n        {\n            B: 2\n        };\n        var c = x is not\n        {\n            A: 1\n        };\n        var d = x is (1,\n            { A: 1 });\n        var e = x is [\n            { A: 1 },\n            { B: 2 }];\n        var f = x is { A:\n            { B: 1 } };\n        switch (x)\n        {\n            case\n            { A: 1 }:\n                break;\n            case { A: 2 } or\n            { B: 2 }:\n                break;\n        }\n        return 0;\n    }\n}\n", "class C {\n    int M(object x) {\n        var a = x switch {\n            { A: 1 } => 1, { A: 2 } or { B: 2 } => 2, { A: 3 } and { B: 3 } => 3,\n            { A: 4 } when x != null => 4,\n            (1, 2) => 5,\n            [1] => 6,\n            ({ A: 5 }) => 7,\n            _ => 0,\n        };\n        var b = x is { A: 1 } or\n        {\n            B: 2\n        };\n        var c = x is not\n        {\n            A: 1\n        };\n        var d = x is (1, { A: 1 });\n        var e = x is [\n            { A: 1 },\n            { B: 2 }];\n        var f = x is {\n            A: { B: 1 }\n        };\n        switch (x) {\n            case { A: 1 }:\n                break;\n            case { A: 2 } or\n            { B: 2 }:\n                break;\n        }\n        return 0;\n    }\n}\n"),
        ("class C\n{\n    int M(object x)\n    {\n        var a = x switch\n        {\n            { A: 2 } or { B: 2 } => 2,\n            { A: 1 } y => 1,\n            { A: 1 } y when y != null => 1,\n            { A: 3 } and { B: 3 } => 3,\n            { A: 4 } when x != null => 4,\n            { A: 5 } // c\n                => 5,\n            _ => 0,\n        };\n        var g = x switch\n        {\n            { A: 1 } => 1, // c\n            { A: 2 } or { B: 2 } => 2,\n            not { A: 1 } => 3,\n        };\n        var h = x switch { { A: 1 } => 1, { A: 2 } or { B: 2 } => 2 };\n        var i = x is C\n        {\n            A: 1\n        };\n        var j = x is (\n            { A: 1 }, 2);\n        var k = x is ({ A: 1 } or\n            { B: 1 });\n        var l = x is { } or\n            [{ A: 1 }];\n        return 0;\n    }\n}\n", "class C {\n    int M(object x) {\n        var a = x switch { { A: 2 } or { B: 2 } => 2,\n            { A: 1 } y => 1,\n            { A: 1 } y when y != null => 1, { A: 3 } and { B: 3 } => 3,\n            { A: 4 } when x != null => 4,\n            { A: 5 } // c\n                => 5,\n            _ => 0,\n        };\n        var g = x switch {\n            { A: 1 } => 1, // c\n            { A: 2 } or { B: 2 } => 2,\n            not { A: 1 } => 3,\n        };\n        var h = x switch { { A: 1 } => 1, { A: 2 } or { B: 2 } => 2 };\n        var i = x is C {\n            A: 1\n        };\n        var j = x is ( { A: 1 }, 2);\n        var k = x is ({ A: 1 } or\n            { B: 1 });\n        var l = x is { } or\n            [{ A: 1 }];\n        return 0;\n    }\n}\n"),
        ("class C\n{\n    int M(object x)\n    {\n        var a = x switch\n        {\n            { A: 1 } => 1, { A: 2 } => 2,\n            { A: 3 } => 3, // c\n            { A: 4 } or { B: 4 } => 4, /* c */\n            { A: 5 } or { B: 5 } => 5, // c\n            { A: 6 } or { B: 6 } => 6,\n            _ => 0,\n        };\n        return 0;\n    }\n}\n", "class C {\n    int M(object x) {\n        var a = x switch {\n            { A: 1 } => 1, { A: 2 } => 2,\n            { A: 3 } => 3, // c\n            { A: 4 } or { B: 4 } => 4, /* c */\n            { A: 5 } or { B: 5 } => 5, // c\n            { A: 6 } or { B: 6 } => 6,\n            _ => 0,\n        };\n        return 0;\n    }\n}\n"),
    ];
    for (input, expected) in cases {
        assert_eq!(format_str(input, &options).formatted, expected);
    }
}

#[test]
fn array_initializers_holding_assignments_are_not_object_initializers() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): Roslyn's parser only makes
    // an object initializer after `new T` or `A =`; `new[] { a = "x" }` is an array
    // initializer, left alone when on several lines (whatever the brace options say).
    let input = "class C\n{\n    void M()\n    {\n        string a, b;\n        var testSql = new[]\n        {\n            a     = \"x\",\n            b  = \"y\",\n        };\n        var t2 = new[]\n        {\n            a     + \"x\",\n            b  + \"y\",\n        };\n        var t3 = new[]\n        {\n            1,\n            2,\n        };\n        var t4 = new[]\n        {\n            a     = \"x\",\n        };\n        var t5 = new[] { a     = \"x\", b  = \"y\" };\n        var t6 = new string[]\n        {\n            a     = \"x\",\n            b  = \"y\",\n        };\n    }\n}\n";
    assert_eq!(format_str(input, &test_options()).formatted, "class C\n{\n    void M()\n    {\n        string a, b;\n        var testSql = new[]\n        {\n            a     = \"x\",\n            b  = \"y\",\n        };\n        var t2 = new[]\n        {\n            a     + \"x\",\n            b  + \"y\",\n        };\n        var t3 = new[]\n        {\n            1,\n            2,\n        };\n        var t4 = new[]\n        {\n            a     = \"x\",\n        };\n        var t5 = new[] { a = \"x\", b = \"y\" };\n        var t6 = new string[]\n        {\n            a     = \"x\",\n            b  = \"y\",\n        };\n    }\n}\n");
    let mut options = test_options();
    options.new_line_before_open_brace = csfmt_config::NewLineBeforeOpenBrace::none();
    assert_eq!(format_str(input, &options).formatted, "class C {\n    void M() {\n        string a, b;\n        var testSql = new[]\n        {\n            a     = \"x\",\n            b  = \"y\",\n        };\n        var t2 = new[]\n        {\n            a     + \"x\",\n            b  + \"y\",\n        };\n        var t3 = new[]\n        {\n            1,\n            2,\n        };\n        var t4 = new[]\n        {\n            a     = \"x\",\n        };\n        var t5 = new[] { a = \"x\", b = \"y\" };\n        var t6 = new string[]\n        {\n            a     = \"x\",\n            b  = \"y\",\n        };\n    }\n}\n");
    let input = "class C\n{\n    void M()\n    {\n        string a, b;\n        int[] t7 =\n        {\n            a     = 1,\n            b  = 2,\n        };\n        var t8 = new[] {\n            new[] { a     = \"x\" },\n            new[]\n            {\n                b  = \"y\" }\n        };\n        var t9 = new C\n        {\n            P = new[]\n            {\n                a     = \"x\",\n            },\n            Q = { a     = \"x\" },\n            R =\n            {\n                a     = \"x\",\n            },\n        };\n        F(new[]\n            {\n                a     = \"x\",\n            });\n        var t10 = new List<string>\n        {\n            { a     = \"x\" },\n        };\n        Span<int> s = stackalloc int[]\n        {\n            a     = 1,\n        };\n        var t11 = new[] { a = \"x\",\n            b  = \"y\" };\n    }\n}\n";
    assert_eq!(format_str(input, &options).formatted, "class C {\n    void M() {\n        string a, b;\n        int[] t7 =\n        {\n            a     = 1,\n            b  = 2,\n        };\n        var t8 = new[] {\n            new[] { a     = \"x\" },\n            new[]\n            {\n                b  = \"y\" }\n        };\n        var t9 = new C {\n            P = new[]\n            {\n                a     = \"x\",\n            },\n            Q = { a = \"x\" },\n            R =\n            {\n                a     = \"x\",\n            },\n        };\n        F(new[]\n            {\n                a     = \"x\",\n            });\n        var t10 = new List<string>\n        {\n            { a     = \"x\" },\n        };\n        Span<int> s = stackalloc int[]\n        {\n            a     = 1,\n        };\n        var t11 = new[] { a = \"x\",\n            b  = \"y\" };\n    }\n}\n");
}

#[test]
fn anchors_move_with_the_original_line_start_joined_to_another_line() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401), `csharp_new_line_before_open_brace
    // = none`: a statement's or switch arm's continuation lines move by the column change of
    // the first token of the anchor's original line (`GetAnchorDeltaFromOriginalColumn`),
    // also when that `{` was joined to the end of the line above.
    let mut options = test_options();
    options.new_line_before_open_brace = csfmt_config::NewLineBeforeOpenBrace::none();
    let cases = [
        ("class C\n{\n    object M(object current)\n    {\n        return current switch\n        {\n            { A: 1 } or B =>\n                current.ToString(),\n            _ => null,\n        };\n    }\n    object N(object current)\n    {\n        return current switch\n        {\n            { A: 1 } or B =>\n                    current.ToString(),\n            _ => null,\n        };\n    }\n    object O(object current)\n    {\n        return current switch\n        {\n            { A: 1 } or B => current\n                .ToString(),\n            _ => null,\n        };\n    }\n}\n", "class C {\n    object M(object current) {\n        return current switch { { A: 1 } or B =>\n                                    current.ToString(),\n            _ => null,\n        };\n    }\n    object N(object current) {\n        return current switch { { A: 1 } or B =>\n                                        current.ToString(),\n            _ => null,\n        };\n    }\n    object O(object current) {\n        return current switch { { A: 1 } or B => current\n                                    .ToString(),\n            _ => null,\n        };\n    }\n}\n"),
        ("class C\n{\n    void M(bool x)\n    {\n        if (x)\n        { a = 1; b = c\n            ? d : e; }\n        if (x)\n        { b = c\n            ? d : e; }\n        else\n        { a = 1; b = c\n                + d; }\n        while (x)\n        {   b = F(1,\n                2); }\n        switch (a)\n        {\n            case 1:\n            { a = 1; b = c\n                + d; break; }\n        }\n        Action f = () =>\n        { a = 1; b = c\n            + d; };\n        if (x) { a = 1; b = c\n            + d; }\n    }\n    int P\n    { get { return a\n            + b; } }\n}\n", "class C {\n    void M(bool x) {\n        if (x) {\n            a = 1; b = c\n                   ? d : e;\n        }\n        if (x) {\n            b = c\n                   ? d : e;\n        }\n        else {\n            a = 1; b = c\n                     + d;\n        }\n        while (x) {\n            b = F(1,\n                          2);\n        }\n        switch (a) {\n            case 1: {\n                    a = 1; b = c\n                        + d; break;\n                }\n        }\n        Action f = () => {\n            a = 1; b = c\n                             + d;\n        };\n        if (x) {\n            a = 1; b = c\n            + d;\n        }\n    }\n    int P {\n        get {\n            return a\n                  + b;\n        }\n    }\n}\n"),
    ];
    for (input, expected) in cases {
        assert_eq!(format_str(input, &options).formatted, expected);
    }
}

fn wrap_battery_options() -> FormatOptions {
    let mut options = test_options();
    options.preserve_single_line_statements = false;
    options.preserve_single_line_blocks = false;
    options.space_around_binary_operators = csfmt_config::BinaryOperatorSpacing::Ignore;
    options
}

#[test]
fn empty_initializer_after_new_is_an_object_initializer() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401), preserve options off: an
    // empty `{ }` after `new(...)` is an object initializer whose `{` gets the line
    // operation; `new T(...) { }` stays (`SuppressFormattingRule` suppresses the whole
    // creation, which `WrappingFormattingRule` only removes for `new(...)`, whose braces
    // `GetBraces` knows).
    let options = wrap_battery_options();
    assert_eq!(format_str("class C\n{\n    void M()\n    {\n        KernelArguments sut = new(executionSettings)\n        {\n        };\n        KernelArguments s2 = new K(executionSettings)\n        {\n        };\n        KernelArguments s3 = new()\n        {\n        };\n        F(new([]) { Kernel = kernel });\n        F(new K([]) { Kernel = kernel });\n        F(new() { Kernel = kernel });\n        F(new(1) { Kernel = kernel, B = 2 });\n        var x = new(1) { Kernel = kernel };\n        var y = new() { 1, 2 };\n        var z = new(1) { 1, 2 };\n    }\n}\n", &options).formatted, "class C\n{\n    void M()\n    {\n        KernelArguments sut = new(executionSettings)\n        {\n        };\n        KernelArguments s2 = new K(executionSettings)\n        {\n        };\n        KernelArguments s3 = new()\n        {\n        };\n        F(new([])\n        {\n            Kernel = kernel\n        });\n        F(new K([]) { Kernel = kernel });\n        F(new()\n        {\n            Kernel = kernel\n        });\n        F(new(1)\n        {\n            Kernel = kernel,\n            B = 2\n        });\n        var x = new(1)\n        {\n            Kernel = kernel\n        };\n        var y = new() { 1, 2 };\n        var z = new(1) { 1, 2 };\n    }\n}\n");
}

#[test]
fn is_pattern_expressions_and_case_pattern_labels_stay_on_one_line() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401), preserve options off:
    // `SuppressFormattingRule` suppresses wrapping over a one-line `IsPatternExpression`
    // (not an `o is T` IsExpression) and `CasePatternSwitchLabel`, which
    // `WrappingFormattingRule` never removes: initializers and anonymous methods inside
    // them are not expanded.
    let options = wrap_battery_options();
    for (input, expected) in [
        ("class C\n{\n    void M()\n    {\n        KernelArguments sut = new(executionSettings) { };\n        KernelArguments s2 = new K(executionSettings) { };\n        KernelArguments s3 = new() { };\n        KernelArguments s4 = new K() { };\n        KernelArguments s5 = new K { };\n        var s6 = new { };\n        F(new(e) { });\n        if (s.F?.G(new([]) { Kernel = kernel }).Functions is { Count: > 0 } functions)\n        {\n        }\n        if (s.F?.G(new([]) { Kernel = kernel }).Functions is { Count: > 0 })\n        {\n        }\n        if (s.F?.G(new([]) { Kernel = kernel }).Functions)\n        {\n        }\n        if (G(new([]) { Kernel = kernel }))\n        {\n        }\n        x = G(new([]) { Kernel = kernel }).Functions is { Count: > 0 };\n        x = G(new([]) { Kernel = kernel }) is { Count: > 0 };\n        x = G(new([]) { Kernel = kernel }) is C;\n    }\n}\n", "class C\n{\n    void M()\n    {\n        KernelArguments sut = new(executionSettings)\n        {\n        };\n        KernelArguments s2 = new K(executionSettings) { };\n        KernelArguments s3 = new()\n        {\n        };\n        KernelArguments s4 = new K() { };\n        KernelArguments s5 = new K { };\n        var s6 = new\n        {\n        };\n        F(new(e)\n        {\n        });\n        if (s.F?.G(new([]) { Kernel = kernel }).Functions is { Count: > 0 } functions)\n        {\n        }\n        if (s.F?.G(new([]) { Kernel = kernel }).Functions is { Count: > 0 })\n        {\n        }\n        if (s.F?.G(new([])\n        {\n            Kernel = kernel\n        }).Functions)\n        {\n        }\n        if (G(new([])\n        {\n            Kernel = kernel\n        }))\n        {\n        }\n        x = G(new([]) { Kernel = kernel }).Functions is { Count: > 0 };\n        x = G(new([]) { Kernel = kernel }) is { Count: > 0 };\n        x = G(new([])\n        {\n            Kernel = kernel\n        }) is C;\n    }\n}\n"),
        ("class C\n{\n    void M()\n    {\n        if (x is { } y) { a(); }\n        if (F(() => { a(); b(); }) is { } z) return;\n        var q = F(delegate { a(); }) is null;\n        var r = F(delegate { a(); }) is C;\n        var s = F(delegate { a(); }) is not C;\n        var t = F(new C() { A = 1 }) is C c;\n        var u = x switch { 1 => F(delegate { a(); }), _ => 0 };\n        var v = F(new() { A = 1 }) is > 1 and < 3;\n        var w = F(new() { A = 1 }) is [1, 2];\n        var w2 = F(new() { A = 1 }) is (1, 2);\n        var w3 = F(new() { A = 1 }) is var k;\n        var w4 = F(new() { A = 1 }) is int;\n        var w5 = F(new() { A = 1 }) is System.String;\n        var w6 = F(new() { A = 1 }) is int?;\n        var w7 = F(new() { A = 1 }) is List<int>;\n        var w8 = F(new() { A = 1 }) is A.B.C;\n        var w9 = F(new() { A = 1 }) is int[];\n        switch (o)\n        {\n            case C { A: 1 } when F(delegate { a(); }): break;\n        }\n    }\n}\n", "class C\n{\n    void M()\n    {\n        if (x is { } y)\n        {\n            a();\n        }\n        if (F(() => { a(); b(); }) is { } z)\n            return;\n        var q = F(delegate { a(); }) is null;\n        var r = F(delegate\n        {\n            a();\n        }) is C;\n        var s = F(delegate { a(); }) is not C;\n        var t = F(new C() { A = 1 }) is C c;\n        var u = x switch\n        {\n            1 => F(delegate { a(); }),\n            _ => 0\n        };\n        var v = F(new() { A = 1 }) is > 1 and < 3;\n        var w = F(new() { A = 1 }) is [1, 2];\n        var w2 = F(new() { A = 1 }) is (1, 2);\n        var w3 = F(new() { A = 1 }) is var k;\n        var w4 = F(new()\n        {\n            A = 1\n        }) is int;\n        var w5 = F(new()\n        {\n            A = 1\n        }) is System.String;\n        var w6 = F(new()\n        {\n            A = 1\n        }) is int?;\n        var w7 = F(new()\n        {\n            A = 1\n        }) is List<int>;\n        var w8 = F(new()\n        {\n            A = 1\n        }) is A.B.C;\n        var w9 = F(new()\n        {\n            A = 1\n        }) is int[];\n        switch (o)\n        {\n            case C { A: 1 } when F(delegate { a(); }):\n                break;\n        }\n    }\n}\n"),
        ("class C\n{\n    void M()\n    {\n        switch (o)\n        {\n            case C { A: 1 } when F(delegate { a(); }): break;\n            case int i when F(delegate { a(); }): break;\n            case [1] when F(delegate { a(); }): break;\n            case > 1 and < 5: F(delegate { a(); }); break;\n            case var v when F(delegate { a(); }): break;\n            case 1: F(delegate { a(); }); break;\n        }\n    }\n}\n", "class C\n{\n    void M()\n    {\n        switch (o)\n        {\n            case C { A: 1 } when F(delegate { a(); }):\n                break;\n            case int i when F(delegate { a(); }):\n                break;\n            case [1] when F(delegate { a(); }):\n                break;\n            case > 1 and < 5:\n                F(delegate\n                {\n                    a();\n                });\n                break;\n            case var v when F(delegate { a(); }):\n                break;\n            case 1:\n                F(delegate\n                {\n                    a();\n                });\n                break;\n        }\n    }\n}\n"),
    ] {
        assert_eq!(format_str(input, &options).formatted, expected);
    }
}

#[test]
fn joined_else_does_not_shift_an_embedded_statement_on_its_own_line() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): `else` joined to `}` moves
    // the continuation lines of its header (`else if (c &&\n d)`) with it, not those of an
    // embedded statement starting its own line: that statement gets a line operation and
    // anchors them itself.
    let mut options = test_options();
    options.new_line_before_open_brace = csfmt_config::NewLineBeforeOpenBrace::none();
    options.new_line_before_else = false;
    options.new_line_before_catch = false;
    options.new_line_before_finally = false;
    let input = "class C\n{\n    void M()\n    {\n        if (a)\n        {\n            b();\n        }\n        else\n            // c\n            x = F(\n                1,\n                2);\n        if (a)\n        {\n            b();\n        }\n        else if (c &&\n            d)\n            x = F(\n                1);\n        else\n            x = F(1, // e\n                  2); // f\n        // g\n        try\n        {\n        }\n        catch (E e) when (a ||\n                          b)\n        {\n        }\n        if (a)\n        {\n        }\n        else x = F(\n            1);\n    }\n}\n";
    assert_eq!(format_str(input, &options).formatted, "class C {\n    void M() {\n        if (a) {\n            b();\n        } else\n            // c\n            x = F(\n                1,\n                2);\n        if (a) {\n            b();\n        } else if (c &&\n              d)\n            x = F(\n                1);\n        else\n            x = F(1, // e\n                  2); // f\n        // g\n        try {\n        } catch (E e) when (a ||\n                            b) {\n        }\n        if (a) {\n        } else x = F(\n              1);\n    }\n}\n");
}

#[test]
fn property_pattern_after_its_type_in_a_list_or_positional_pattern() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401), `csharp_new_line_before_open_brace
    // = none`: once `{` joins `_, C`, the pattern's contents are one level past the first
    // token on that line and its `}` aligns with the line of the enclosing `[` or `(`
    // (the braces' alignment block relative to the recursive pattern's parent).
    let mut options = test_options();
    options.new_line_before_open_brace = csfmt_config::NewLineBeforeOpenBrace::none();
    let mut braces = options.clone();
    braces.indent_braces = true;
    for (input, expected, indented) in [
        ("class C\n{\n    void M()\n    {\n        if (x is\n            [\n                _, ConstantExpression\n                {\n                    Value: 1\n                }\n            ])\n        {\n        }\n        if (x is\n            [\n                ConstantExpression\n                {\n                    Value: 1\n                }\n            ])\n        {\n        }\n        if (x is [\n                _, ConstantExpression\n                {\n                    Value: 1\n                }\n            ])\n        {\n        }\n        if (x is\n            (\n                _, ConstantExpression\n                {\n                    Value: 1\n                }\n            ))\n        {\n        }\n    }\n}\n", "class C {\n    void M() {\n        if (x is\n            [\n                _, ConstantExpression {\n                    Value: 1\n                }\n            ]) {\n        }\n        if (x is\n            [\n                ConstantExpression {\n                    Value: 1\n                }\n            ]) {\n        }\n        if (x is [\n                _, ConstantExpression {\n                    Value: 1\n                }\n            ]) {\n        }\n        if (x is\n            (\n                _, ConstantExpression {\n                    Value: 1\n                }\n            )) {\n        }\n    }\n}\n", "class C {\n    void M() {\n        if (x is\n            [\n                _, ConstantExpression {\n                    Value: 1\n                    }\n            ]) {\n            }\n        if (x is\n            [\n                ConstantExpression {\n                    Value: 1\n                    }\n            ]) {\n            }\n        if (x is [\n                _, ConstantExpression {\n                    Value: 1\n                    }\n            ]) {\n            }\n        if (x is\n            (\n                _, ConstantExpression {\n                    Value: 1\n                    }\n            )) {\n            }\n        }\n    }\n"),
        ("class C\n{\n    void M()\n    {\n        if (x is\n            [\n                _, ConstantExpression\n                {\n                    Value: 1,\n                    Other: { A: 1 }\n                },\n                C { B: 2 }, D\n                {\n                    E: 3 }\n            ])\n        {\n        }\n        var y = x switch\n        {\n            [_, C\n            {\n                A: 1\n            }] => 1,\n            _ => 0\n        };\n        if (x is [\n            C\n            {\n                A: 1\n            }\n        ])\n        {\n        }\n    }\n}\n", "class C {\n    void M() {\n        if (x is\n            [\n                _, ConstantExpression {\n                    Value: 1,\n                    Other: { A: 1 }\n                },\n                C { B: 2 }, D {\n                    E: 3\n                }\n            ]) {\n        }\n        var y = x switch {\n            [_, C {\n                A: 1\n            }] => 1,\n            _ => 0\n        };\n        if (x is [\n            C {\n                A: 1\n            }\n        ]) {\n        }\n    }\n}\n", "class C {\n    void M() {\n        if (x is\n            [\n                _, ConstantExpression {\n                    Value: 1,\n                    Other: { A: 1 }\n                    },\n                C { B: 2 }, D {\n                    E: 3\n                    }\n            ]) {\n            }\n        var y = x switch {\n            [_, C {\n                A: 1\n                }] => 1,\n            _ => 0\n            };\n        if (x is [\n            C {\n                A: 1\n                }\n        ]) {\n            }\n        }\n    }\n"),
        ("class C\n{\n    void M()\n    {\n        var y = x switch\n        {\n            (_, C\n            {\n                A: 1\n            }) => 1,\n            _ => 0\n        };\n        if (x is (C\n            {\n                A: 1\n            }))\n        {\n        }\n        switch (x)\n        {\n            case (1, C\n            {\n                A: 1\n            }):\n                break;\n        }\n    }\n}\n", "class C {\n    void M() {\n        var y = x switch {\n            (_, C {\n                A: 1\n            }) => 1,\n            _ => 0\n        };\n        if (x is (C {\n            A: 1\n        })) {\n        }\n        switch (x) {\n            case (1, C {\n                A: 1\n            }):\n                break;\n        }\n    }\n}\n", "class C {\n    void M() {\n        var y = x switch {\n            (_, C {\n                A: 1\n                }) => 1,\n            _ => 0\n            };\n        if (x is (C {\n            A: 1\n            })) {\n            }\n        switch (x) {\n            case (1, C {\n                A: 1\n                }):\n                break;\n            }\n        }\n    }\n"),
    ] {
        assert_eq!(format_str(input, &options).formatted, expected);
        assert_eq!(format_str(input, &braces).formatted, indented);
    }
}

#[test]
fn parameter_attribute_with_a_directive_between_its_arguments_is_left_alone() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): a multi-line attributed
    // parameter is `AddSuppressAllOperationIfOnMultipleLine` from its first `[`; a directive
    // inside an attribute list (`[A(\n#if X\n a: 1\n#endif\n\t\t)] string s`) does not make the
    // attribute conditional, so the `)]` line keeps its tabs.
    // (Directives evaluated like dotnet format does, with no symbol defined.)
    let mut options = test_options();
    options.preprocessor_symbols = Some(Vec::new());
    let mut none = options.clone();
    none.new_line_before_open_brace = csfmt_config::NewLineBeforeOpenBrace::none();
    for (input, expected, joined) in [
        ("class C\n{\n\t[Test]\n\tpublic void M([A(\n#if X\n\t\ta: false\n#endif\n\t\t)] string context)\n\t{\n\t\tvar e = 1;\n\t}\n\tpublic void N([A(\n#if X\n\t\ta: false\n#endif\n\t\t)] string context) { }\n\tpublic void O(int a,\n#if X\n\t\tint b,\n#endif\n\t\tint c)\n\t{\n\t}\n}\n", "class C\n{\n    [Test]\n    public void M([A(\n#if X\n\t\ta: false\n#endif\n\t\t)] string context)\n    {\n        var e = 1;\n    }\n    public void N([A(\n#if X\n\t\ta: false\n#endif\n\t\t)] string context)\n    { }\n    public void O(int a,\n#if X\n\t\tint b,\n#endif\n        int c)\n    {\n    }\n}\n", "class C {\n    [Test]\n    public void M([A(\n#if X\n\t\ta: false\n#endif\n\t\t)] string context) {\n        var e = 1;\n    }\n    public void N([A(\n#if X\n\t\ta: false\n#endif\n\t\t)] string context) { }\n    public void O(int a,\n#if X\n\t\tint b,\n#endif\n        int c) {\n    }\n}\n"),
        ("class C\n{\n\tpublic void M([A(\n#if X\n\t\ta: false\n#endif\n\t\t)] string context)\n\t{\n\t}\n\tpublic void N(int a\n#if X\n\t\t, int b\n#endif\n\t\t)\n\t{\n\t}\n\tpublic void O()\n\t{\n\t\tF(a\n#if X\n\t\t\t, b\n#endif\n\t\t\t);\n\t\tF(a,\n#if X\n\t\t\tb,\n#endif\n\t\t\tc);\n\t}\n\t[A(1\n#if X\n\t\t, 2\n#endif\n\t\t)]\n\tpublic void P() { }\n}\n", "class C\n{\n    public void M([A(\n#if X\n\t\ta: false\n#endif\n\t\t)] string context)\n    {\n    }\n    public void N(int a\n#if X\n\t\t, int b\n#endif\n        )\n    {\n    }\n    public void O()\n    {\n        F(a\n#if X\n\t\t\t, b\n#endif\n            );\n        F(a,\n#if X\n\t\t\tb,\n#endif\n            c);\n    }\n    [A(1\n#if X\n\t\t, 2\n#endif\n        )]\n    public void P() { }\n}\n", "class C {\n    public void M([A(\n#if X\n\t\ta: false\n#endif\n\t\t)] string context) {\n    }\n    public void N(int a\n#if X\n\t\t, int b\n#endif\n        ) {\n    }\n    public void O() {\n        F(a\n#if X\n\t\t\t, b\n#endif\n            );\n        F(a,\n#if X\n\t\t\tb,\n#endif\n            c);\n    }\n    [A(1\n#if X\n\t\t, 2\n#endif\n        )]\n    public void P() { }\n}\n"),
        ("class C\n{\n\tpublic void M([A(\n#if X\n\t\ta: false\n#endif\n\t\t)] string context)\n\t{\n\t}\n\tpublic void N(\n#if X\n\t\t[A]\n#endif\n\t\tint a)\n\t{\n\t}\n\tpublic void O([A(\n#if X\n\t\ta: false,\n#else\n\t\ta: true,\n#endif\n\t\t   b: 1)] [B(\n#if Y\n\t\t\t1\n#endif\n\t\t\t)] string context, int d)\n\t{\n\t}\n\tpublic void P([A(\n#if X\n\t\ta: false\n#endif\n   )]   string    context)\n\t{\n\t}\n}\n", "class C\n{\n    public void M([A(\n#if X\n\t\ta: false\n#endif\n\t\t)] string context)\n    {\n    }\n    public void N(\n#if X\n\t\t[A]\n#endif\n        int a)\n    {\n    }\n    public void O([A(\n#if X\n\t\ta: false,\n#else\n\t\ta: true,\n#endif\n\t\t   b: 1)] [B(\n#if Y\n\t\t\t1\n#endif\n\t\t\t)] string context, int d)\n    {\n    }\n    public void P([A(\n#if X\n\t\ta: false\n#endif\n   )]   string    context)\n    {\n    }\n}\n", "class C {\n    public void M([A(\n#if X\n\t\ta: false\n#endif\n\t\t)] string context) {\n    }\n    public void N(\n#if X\n\t\t[A]\n#endif\n        int a) {\n    }\n    public void O([A(\n#if X\n\t\ta: false,\n#else\n\t\ta: true,\n#endif\n\t\t   b: 1)] [B(\n#if Y\n\t\t\t1\n#endif\n\t\t\t)] string context, int d) {\n    }\n    public void P([A(\n#if X\n\t\ta: false\n#endif\n   )]   string    context) {\n    }\n}\n"),
    ] {
        assert_eq!(format_str(input, &options).formatted, expected);
        assert_eq!(format_str(input, &none).formatted, joined);
    }
}

#[test]
fn parameter_attribute_suppress_holds_across_non_conditional_directives() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): `#pragma`, `#region` or
    // `#nullable` between a parameter's attributes and its type cannot disable the attribute:
    // the suppress-all span from `[` holds and the lines keep their whitespace.
    let mut options = test_options();
    options.preprocessor_symbols = Some(Vec::new());
    let input = "class C\n{\n\tpublic async Task<string> M(\n\t\t[Description(\"x\")]\n        // ReSharper disable once InconsistentNaming\n#pragma warning disable CA1707 // c\n        string email_address,\n#pragma warning restore CA1707 // c\n\t\tKernelArguments arguments)\n\t{\n\t}\n\tpublic void N(\n\t\t[A]\n#region r\n          int a,\n#endregion\n\t\t[B(1 ,2)]\n#nullable enable\n          string?   b)\n\t{\n\t}\n}\n";
    assert_eq!(format_str(input, &options).formatted, "class C\n{\n    public async Task<string> M(\n        [Description(\"x\")]\n        // ReSharper disable once InconsistentNaming\n#pragma warning disable CA1707 // c\n        string email_address,\n#pragma warning restore CA1707 // c\n        KernelArguments arguments)\n    {\n    }\n    public void N(\n        [A]\n#region r\n          int a,\n    #endregion\n        [B(1 ,2)]\n#nullable enable\n          string?   b)\n    {\n    }\n}\n");
    options.indent_style = IndentStyle::Tab;
    assert_eq!(format_str(input, &options).formatted, "class C\n{\n\tpublic async Task<string> M(\n\t\t[Description(\"x\")]\n        // ReSharper disable once InconsistentNaming\n#pragma warning disable CA1707 // c\n        string email_address,\n#pragma warning restore CA1707 // c\n\t\tKernelArguments arguments)\n\t{\n\t}\n\tpublic void N(\n\t\t[A]\n#region r\n          int a,\n\t#endregion\n\t\t[B(1 ,2)]\n#nullable enable\n          string?   b)\n\t{\n\t}\n}\n");
}

#[test]
fn initializer_members_holding_a_multi_line_string_stay_on_one_line() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): a line break inside a raw,
    // verbatim or interpolated string does not make an initializer multi-line, so
    // `new() { A = F("""\n...\n""") }` keeps its members where they are.
    let input = "class C\n{\n    async Task M()\n    {\n        await client.GetResponseAsync(messages, new() { ResponseFormat = ChatResponseFormat.ForJsonSchema(JsonElement.Parse(\"\"\"\n            {\"type\": \"string\"}\n            \"\"\")) });\n        var a = new C { A = \"\"\"\n            x\n            \"\"\", B = 1 };\n        var b = new { A = \"\"\"\n            x\n            \"\"\", B = 1 };\n        var c = new C { A = @\"\n            x\" };\n        var d = new C { A = $\"\"\"\n            {x}\n            \"\"\" };\n        var e = x with { A = \"\"\"\n            x\n            \"\"\", B = 2 };\n    }\n}\n";
    assert_eq!(format_str(input, &test_options()).formatted, "class C\n{\n    async Task M()\n    {\n        await client.GetResponseAsync(messages, new() { ResponseFormat = ChatResponseFormat.ForJsonSchema(JsonElement.Parse(\"\"\"\n            {\"type\": \"string\"}\n            \"\"\")) });\n        var a = new C { A = \"\"\"\n            x\n            \"\"\", B = 1 };\n        var b = new { A = \"\"\"\n            x\n            \"\"\", B = 1 };\n        var c = new C { A = @\"\n            x\" };\n        var d = new C { A = $\"\"\"\n            {x}\n            \"\"\" };\n        var e = x with { A = \"\"\"\n            x\n            \"\"\", B = 2 };\n    }\n}\n");
    let mut options = test_options();
    options.preserve_single_line_blocks = false;
    assert_eq!(format_str(input, &options).formatted, "class C\n{\n    async Task M()\n    {\n        await client.GetResponseAsync(messages, new() { ResponseFormat = ChatResponseFormat.ForJsonSchema(JsonElement.Parse(\"\"\"\n            {\"type\": \"string\"}\n            \"\"\")) });\n        var a = new C { A = \"\"\"\n            x\n            \"\"\", B = 1 };\n        var b = new { A = \"\"\"\n            x\n            \"\"\", B = 1 };\n        var c = new C { A = @\"\n            x\" };\n        var d = new C { A = $\"\"\"\n            {x}\n            \"\"\" };\n        var e = x with { A = \"\"\"\n            x\n            \"\"\", B = 2 };\n    }\n}\n");
}

#[test]
fn array_initializer_of_assignments_keeps_its_spacing_when_on_multiple_lines() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): an array creation's or a
    // declaration's initializer is an array initializer even when its elements are
    // assignments, so `SuppressFormattingRule` suppresses its spacing when it spans lines
    // (`AddSuppressAllOperationIfOnMultipleLine`); a one-line one is spaced.
    let options = test_options();
    assert_ws("class C\n{\n    string[] F = {\n        a     = \"x\",\n        b  =  \"y\" };\n    string[] P { get; } =\n    {\n        a     = \"x\",\n    };\n    void M()\n    {\n        string a, bbb;\n        var t = new[]\n        {\n            a     = \"x\",\n            bbb   = \"y\",\n        };\n        var t2 = new string[] {\n            a     = \"x\",\n              bbb   = \"y\" };\n        string[] l = { a  =  \"x\",\n            bbb   = \"y\" };\n        Foo(new[] {\n                a     = \"x\",\n                bbb = \"y\"\n            });\n        var o = new\n        {\n            A   = new[] { a  =  \"x\", bbb   = \"y\" },\n        };\n        Span<int> s = stackalloc[] {\n            i    = 1, j  = 2 };\n    }\n}\n", "class C\n{\n    string[] F = {\n        a     = \"x\",\n        b  =  \"y\" };\n    string[] P { get; } =\n    {\n        a     = \"x\",\n    };\n    void M()\n    {\n        string a, bbb;\n        var t = new[]\n        {\n            a     = \"x\",\n            bbb   = \"y\",\n        };\n        var t2 = new string[] {\n            a     = \"x\",\n              bbb   = \"y\" };\n        string[] l = { a  =  \"x\",\n            bbb   = \"y\" };\n        Foo(new[] {\n                a     = \"x\",\n                bbb = \"y\"\n            });\n        var o = new\n        {\n            A = new[] { a = \"x\", bbb = \"y\" },\n        };\n        Span<int> s = stackalloc[] {\n            i    = 1, j  = 2 };\n    }\n}\n", &options);
}

#[test]
fn nested_query_first_from_follows_its_clause_anchor() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): the first `from` of a query
    // nested in an outer query clause (`join e in (\n from e2 ...`, `where (\n from`, `let`,
    // `select`, a lambda in the clause) has no line operation (`IsFirstFromKeywordInExpression`):
    // it only follows the anchor of the clause (`QueryExpressionFormattingRule`), like any
    // continuation line of the clause, and the nested query's clauses align with it.
    let mut options = test_options();
    assert_ws("class C\n{\n    void M()\n    {\n        var r1 = from s in db.Shipper\n            join e in\n                from e2 in db.Employee\n                select e2\n            on s.ProductID equals e.ProductID\n            select s;\n        var r2 = from s in db.Shipper\n            where (\n                from e2 in db.Employee\n                select e2).Any()\n            select s;\n        var r3 = from s in db.Shipper\n            let q = (\n                from e2 in db.Employee\n                select e2\n            )\n            select s;\n        var r4 = from s in (\n                from e2 in db.Employee\n                select e2\n            )\n            select s;\n        var r5 = from s in db.Shipper\n            select (\n                from e2 in db.Employee\n                select e2\n            ).ToList();\n        var r6 = from s in db.Shipper\n            from t in (\n                    from e2 in db.Employee\n                    select e2)\n            select s;\n        var r7 = from s in db.Shipper\n            where s.Items.Any(i =>\n                    (\n                    from e2 in db.Employee\n                    select e2).Any())\n            select s;\n        var r8 = from s in db.Shipper\n          join e in (\n            // c\n            from e2 in db.Employee\n            select e2\n          ) on s.ProductID equals e.ProductID\n          select s;\n        var r9 = from s in db.Shipper\n            join e in (\n              from e2 in db.Employee\n                  where e2.X\n              select e2\n            ) on s.ProductID equals e.ProductID\n            select s;\n        F(from s in db.Shipper\n            join e in (\n                from e2 in db.Employee\n                select e2\n            ) on s.ProductID equals e.ProductID\n            select s);\n    }\n}\n", "class C\n{\n    void M()\n    {\n        var r1 = from s in db.Shipper\n                 join e in\n                     from e2 in db.Employee\n                     select e2\n                 on s.ProductID equals e.ProductID\n                 select s;\n        var r2 = from s in db.Shipper\n                 where (\n                     from e2 in db.Employee\n                     select e2).Any()\n                 select s;\n        var r3 = from s in db.Shipper\n                 let q = (\n                     from e2 in db.Employee\n                     select e2\n                 )\n                 select s;\n        var r4 = from s in (\n                from e2 in db.Employee\n                select e2\n            )\n                 select s;\n        var r5 = from s in db.Shipper\n                 select (\n                     from e2 in db.Employee\n                     select e2\n                 ).ToList();\n        var r6 = from s in db.Shipper\n                 from t in (\n                         from e2 in db.Employee\n                         select e2)\n                 select s;\n        var r7 = from s in db.Shipper\n                 where s.Items.Any(i =>\n                         (\n                         from e2 in db.Employee\n                         select e2).Any())\n                 select s;\n        var r8 = from s in db.Shipper\n                 join e in (\n                   // c\n                   from e2 in db.Employee\n                   select e2\n                 ) on s.ProductID equals e.ProductID\n                 select s;\n        var r9 = from s in db.Shipper\n                 join e in (\n                   from e2 in db.Employee\n                   where e2.X\n                   select e2\n                 ) on s.ProductID equals e.ProductID\n                 select s;\n        F(from s in db.Shipper\n          join e in (\n              from e2 in db.Employee\n              select e2\n          ) on s.ProductID equals e.ProductID\n          select s);\n    }\n}\n", &options);
    options.indent_size = 2;
    options.indent_braces = true;
    assert_ws("class C\n{\n    void M()\n    {\n        var r1 = from s in db.Shipper\n            join e in\n                from e2 in db.Employee\n                select e2\n            on s.ProductID equals e.ProductID\n            select s;\n        var r2 = from s in db.Shipper\n            where (\n                from e2 in db.Employee\n                select e2).Any()\n            select s;\n        var r3 = from s in db.Shipper\n            let q = (\n                from e2 in db.Employee\n                select e2\n            )\n            select s;\n        var r4 = from s in (\n                from e2 in db.Employee\n                select e2\n            )\n            select s;\n        var r5 = from s in db.Shipper\n            select (\n                from e2 in db.Employee\n                select e2\n            ).ToList();\n        var r6 = from s in db.Shipper\n            from t in (\n                    from e2 in db.Employee\n                    select e2)\n            select s;\n        var r7 = from s in db.Shipper\n            where s.Items.Any(i =>\n                    (\n                    from e2 in db.Employee\n                    select e2).Any())\n            select s;\n        var r8 = from s in db.Shipper\n          join e in (\n            // c\n            from e2 in db.Employee\n            select e2\n          ) on s.ProductID equals e.ProductID\n          select s;\n        var r9 = from s in db.Shipper\n            join e in (\n              from e2 in db.Employee\n                  where e2.X\n              select e2\n            ) on s.ProductID equals e.ProductID\n            select s;\n        F(from s in db.Shipper\n            join e in (\n                from e2 in db.Employee\n                select e2\n            ) on s.ProductID equals e.ProductID\n            select s);\n    }\n}\n", "class C\n  {\n  void M()\n    {\n    var r1 = from s in db.Shipper\n             join e in\n                 from e2 in db.Employee\n                 select e2\n             on s.ProductID equals e.ProductID\n             select s;\n    var r2 = from s in db.Shipper\n             where (\n                 from e2 in db.Employee\n                 select e2).Any()\n             select s;\n    var r3 = from s in db.Shipper\n             let q = (\n                 from e2 in db.Employee\n                 select e2\n             )\n             select s;\n    var r4 = from s in (\n            from e2 in db.Employee\n            select e2\n        )\n             select s;\n    var r5 = from s in db.Shipper\n             select (\n                 from e2 in db.Employee\n                 select e2\n             ).ToList();\n    var r6 = from s in db.Shipper\n             from t in (\n                     from e2 in db.Employee\n                     select e2)\n             select s;\n    var r7 = from s in db.Shipper\n             where s.Items.Any(i =>\n                     (\n                     from e2 in db.Employee\n                     select e2).Any())\n             select s;\n    var r8 = from s in db.Shipper\n             join e in (\n               // c\n               from e2 in db.Employee\n               select e2\n             ) on s.ProductID equals e.ProductID\n             select s;\n    var r9 = from s in db.Shipper\n             join e in (\n               from e2 in db.Employee\n               where e2.X\n               select e2\n             ) on s.ProductID equals e.ProductID\n             select s;\n    F(from s in db.Shipper\n      join e in (\n          from e2 in db.Employee\n          select e2\n      ) on s.ProductID equals e.ProductID\n      select s);\n    }\n  }\n", &options);
}

#[test]
fn query_clauses_in_a_lambda_body_take_the_late_lambda_shift() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): in a lambda body, a statement
    // is placed from the lambda line's original column before the anchors, and the last
    // pass shifts the body after them. A query's first `from` starting its own line has no
    // line operation (it moves with the statement's anchor-phase delta), but its clauses do:
    // they are placed at `from`'s original column, then shifted with the lambda body before
    // `from`'s delta reaches them. `into` follows the statement's anchor-phase delta. With
    // `csharp_space_around_declaration_statements = ignore`, the clauses stay at the column
    // `from` has before the last pass. (dotnet is not idempotent there.)
    let mut options = test_options();
    options.indent_size = 2;
    assert_ws_twice("class C\n{\n    void M()\n    {\n        F(() =>\n        {\n            return\n                from x in db.Person\n                where x\n                select x;\n        });\n        F(() =>\n        {\n            G(\n                from x in db.Person\n                select x);\n            var q = from x in db.Person\n                where x\n                group x by x.Id\n                    into g\n                select g;\n            H(y =>\n            {\n                var q3 =\n                    from x in db.Person\n                    orderby x\n                    select new\n                    {\n                        x.A,\n                    };\n            });\n        });\n        F(() => {\n            var q2 =\n                from x in db.Person\n                select x;\n        });\n    }\n}\n", "class C\n{\n  void M()\n  {\n    F(() =>\n    {\n      return\n              from x in db.Person\n            where x\n            select x;\n    });\n    F(() =>\n    {\n      G(\n              from x in db.Person\n            select x);\n      var q = from x in db.Person\n              where x\n              group x by x.Id\n                  into g\n              select g;\n      H(y =>\n          {\n          var q3 =\n                  from x in db.Person\n                orderby x\n                select new\n                {\n                  x.A,\n                };\n        });\n    });\n    F(() =>\n    {\n      var q2 =\n          from x in db.Person\n          select x;\n    });\n  }\n}\n", "class C\n{\n  void M()\n  {\n    F(() =>\n    {\n      return\n              from x in db.Person\n              where x\n              select x;\n    });\n    F(() =>\n    {\n      G(\n              from x in db.Person\n              select x);\n      var q = from x in db.Person\n              where x\n              group x by x.Id\n                  into g\n              select g;\n      H(y =>\n          {\n            var q3 =\n                    from x in db.Person\n                    orderby x\n                    select new\n                    {\n                      x.A,\n                    };\n          });\n    });\n    F(() =>\n    {\n      var q2 =\n          from x in db.Person\n          select x;\n    });\n  }\n}\n", &options);
    options.space_around_declaration_statements = DeclarationStatementSpacing::Ignore;
    assert_ws_twice("class C\n{\n    void M()\n    {\n        F(() =>\n        {\n            return\n                from x in db.Person\n                where x\n                select x;\n        });\n        F(() =>\n        {\n            G(\n                from x in db.Person\n                select x);\n            var q = from x in db.Person\n                where x\n                group x by x.Id\n                    into g\n                select g;\n            H(y =>\n            {\n                var q3 =\n                    from x in db.Person\n                    orderby x\n                    select new\n                    {\n                        x.A,\n                    };\n            });\n        });\n        F(() => {\n            var q2 =\n                from x in db.Person\n                select x;\n        });\n    }\n}\n", "class C\n{\n  void M()\n  {\n    F(() =>\n    {\n      return\n              from x in db.Person\n            where x\n            select x;\n    });\n    F(() =>\n    {\n      G(\n              from x in db.Person\n            select x);\n      var q = from x in db.Person\n                  where x\n                  group x by x.Id\n                    into g\n                  select g;\n      H(y =>\n          {\n          var q3 =\n                    from x in db.Person\n                    orderby x\n                    select new\n                    {\n                      x.A,\n                    };\n        });\n    });\n    F(() =>\n    {\n      var q2 =\n                from x in db.Person\n                select x;\n    });\n  }\n}\n", "class C\n{\n  void M()\n  {\n    F(() =>\n    {\n      return\n              from x in db.Person\n              where x\n              select x;\n    });\n    F(() =>\n    {\n      G(\n              from x in db.Person\n              select x);\n      var q = from x in db.Person\n              where x\n              group x by x.Id\n                    into g\n              select g;\n      H(y =>\n          {\n            var q3 =\n                    from x in db.Person\n                    orderby x\n                    select new\n                    {\n                      x.A,\n                    };\n          });\n    });\n    F(() =>\n    {\n      var q2 =\n                from x in db.Person\n                select x;\n    });\n  }\n}\n", &options);
}

#[test]
fn parenthesized_query_clauses_in_a_lambda_body_take_the_late_lambda_shift() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): a query whose `from` follows only
    // `(`s on a continuation line of a statement in a lambda body (`return\n    (from ...`) has
    // no line operation either: its clauses are placed at `from`'s original column, then shifted
    // with the lambda body. (dotnet is not idempotent there.)
    let mut options = test_options();
    options.indent_size = 2;
    assert_ws_twice("class C\n{\n    void M()\n    {\n        _ = db.GetCte<R>(cte =>\n        {\n            return\n                (from le in t1\n                    join l in t2 on le.F equals l.Id\n                    where le.F == id\n                    select le)\n                .Concat(\n                    from le in cte\n                    join l in t2 on le.F equals l.Id\n                    select le);\n        });\n    }\n}\n", "class C\n{\n  void M()\n  {\n    _ = db.GetCte<R>(cte =>\n    {\n      return\n              (from le in t1\n             join l in t2 on le.F equals l.Id\n             where le.F == id\n             select le)\n              .Concat(\n                  from le in cte\n                join l in t2 on le.F equals l.Id\n                select le);\n    });\n  }\n}\n", "class C\n{\n  void M()\n  {\n    _ = db.GetCte<R>(cte =>\n    {\n      return\n              (from le in t1\n               join l in t2 on le.F equals l.Id\n               where le.F == id\n               select le)\n              .Concat(\n                  from le in cte\n                  join l in t2 on le.F equals l.Id\n                  select le);\n    });\n  }\n}\n", &options);
    options.indent_size = 8;
    assert_ws_twice("class C\n{\n    void M()\n    {\n        _ = db.GetCte<R>(cte =>\n        {\n            return\n                (from le in t1\n                    join l in t2 on le.F equals l.Id\n                    where le.F == id\n                    select le)\n                .Concat(\n                    from le in cte\n                    join l in t2 on le.F equals l.Id\n                    select le);\n        });\n    }\n}\n", "class C\n{\n        void M()\n        {\n                _ = db.GetCte<R>(cte =>\n                {\n                        return\n                    (from le in t1\n                         join l in t2 on le.F equals l.Id\n                         where le.F == id\n                         select le)\n                    .Concat(\n                        from le in cte\n                            join l in t2 on le.F equals l.Id\n                            select le);\n                });\n        }\n}\n", "class C\n{\n        void M()\n        {\n                _ = db.GetCte<R>(cte =>\n                {\n                        return\n                    (from le in t1\n                     join l in t2 on le.F equals l.Id\n                     where le.F == id\n                     select le)\n                    .Concat(\n                        from le in cte\n                        join l in t2 on le.F equals l.Id\n                        select le);\n                });\n        }\n}\n", &options);
}

#[test]
fn initializer_brace_after_a_query_clause_in_a_lambda_body_aligns_with_the_clause() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): a query clause other than the first
    // `from` and `into` has a line operation (`QueryExpressionFormattingRule`): the `{` of an
    // initializer after `select new W` is aligned with the clause in the first pass and takes
    // the same shift of an outer lambda body, so it ends at the clause's final column.
    let mut options = test_options();
    options.indent_size = 2;
    assert_ws("class C\n{\n    void M()\n    {\n        F(() =>\n        {\n            var q = from p in qq\n                    select new W\n                    {\n                        A = p,\n                    };\n            var r = new W\n                    {\n                        A = p,\n                    };\n        });\n    }\n}\n", "class C\n{\n  void M()\n  {\n    F(() =>\n    {\n      var q = from p in qq\n              select new W\n              {\n                A = p,\n              };\n      var r = new W\n      {\n        A = p,\n      };\n    });\n  }\n}\n", &options);
    options.indent_braces = true;
    assert_ws("class C\n{\n    void M()\n    {\n        F(() =>\n        {\n            var q = from p in qq\n                    select new W\n                    {\n                        A = p,\n                    };\n            var r = new W\n                    {\n                        A = p,\n                    };\n        });\n    }\n}\n", "class C\n  {\n  void M()\n    {\n    F(() =>\n    {\n      var q = from p in qq\n              select new W\n                {\n                A = p,\n                };\n      var r = new W\n        {\n        A = p,\n        };\n    });\n    }\n  }\n", &options);
}

#[test]
fn lambda_continuation_in_a_select_initializer_keeps_its_anchor_phase_delta() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): a lambda continuation in an
    // initializer item after `select new` moves with the item's anchor-phase delta; the last pass
    // then shifts the clause, its braces and items with `from` (moved by its anchor), but not that
    // already-moved line.
    let mut options = test_options();
    options.indent_size = 2;
    assert_ws("class C\n{\n\tvoid M()\n\t{\n\t\tvar query =\n\t\t\tfrom t in table\n\t\t\tselect new\n\t\t\t{\n\t\t\t\tt.Id,\n\t\t\t\tPreceding = Sql.Window.Sum(t.IntValue, w => w\n\t\t\t\t\t.OrderBy(t.CategoryId)\n\t\t\t\t\t.CurrentRow),\n\t\t\t};\n\t}\n}\n", "class C\n{\n  void M()\n  {\n    var query =\n        from t in table\n        select new\n        {\n          t.Id,\n          Preceding = Sql.Window.Sum(t.IntValue, w => w\n                  .OrderBy(t.CategoryId)\n                  .CurrentRow),\n        };\n  }\n}\n", &options);
    options.indent_size = 8;
    assert_ws("class C\n{\n\tvoid M()\n\t{\n\t\tvar query =\n\t\t\tfrom t in table\n\t\t\tselect new\n\t\t\t{\n\t\t\t\tt.Id,\n\t\t\t\tPreceding = Sql.Window.Sum(t.IntValue, w => w\n\t\t\t\t\t.OrderBy(t.CategoryId)\n\t\t\t\t\t.CurrentRow),\n\t\t\t};\n\t}\n}\n", "class C\n{\n        void M()\n        {\n                var query =\n                    from t in table\n                    select new\n                    {\n                            t.Id,\n                            Preceding = Sql.Window.Sum(t.IntValue, w => w\n                        .OrderBy(t.CategoryId)\n                        .CurrentRow),\n                    };\n        }\n}\n", &options);
}

#[test]
fn parenthesized_query_clause_continuations_keep_the_clause_first_pass_delta() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): in `var q =\n    (from x in xs`,
    // `from` has no line operation, so its clauses are first aligned with its original column;
    // the lines anchored to a clause (`orderby\n    x.A`, `where\n    a &&\n    b`, an initializer
    // item's continuation in `select new`) move by that first shift, and the later move of
    // `from` (and of the clause with it) does not reach them.
    let mut options = test_options();
    options.indent_size = 2;
    assert_ws("class C\n{\n\tvoid M()\n\t{\n\t\tvar result =\n\t\t(from y in db.OrderDetail\n\t\t\torderby\n\t\t\ty.OrderID\n\t\t\twhere\n\t\t\t\ty.A &&\n\t\t\t\ty.B\n\t\t\tselect new X\n\t\t\t{\n\t\t\t\tE = Math.Round(y.U, 2,\n\t\t\t\t\tMid.Away),\n\t\t\t}).Distinct();\n\t\tvar r2 = from y in db.OrderDetail\n\t\t\torderby\n\t\t\ty.OrderID\n\t\t\tselect y;\n\t}\n}\n", "class C\n{\n  void M()\n  {\n    var result =\n    (from y in db.OrderDetail\n     orderby\n         y.OrderID\n     where\n             y.A &&\n             y.B\n     select new X\n     {\n       E = Math.Round(y.U, 2,\n                 Mid.Away),\n     }).Distinct();\n    var r2 = from y in db.OrderDetail\n             orderby\n             y.OrderID\n             select y;\n  }\n}\n", &options);
    options.indent_size = 8;
    assert_ws("class C\n{\n\tvoid M()\n\t{\n\t\tvar result =\n\t\t(from y in db.OrderDetail\n\t\t\torderby\n\t\t\ty.OrderID\n\t\t\twhere\n\t\t\t\ty.A &&\n\t\t\t\ty.B\n\t\t\tselect new X\n\t\t\t{\n\t\t\t\tE = Math.Round(y.U, 2,\n\t\t\t\t\tMid.Away),\n\t\t\t}).Distinct();\n\t\tvar r2 = from y in db.OrderDetail\n\t\t\torderby\n\t\t\ty.OrderID\n\t\t\tselect y;\n\t}\n}\n", "class C\n{\n        void M()\n        {\n                var result =\n                (from y in db.OrderDetail\n                 orderby\n         y.OrderID\n                 where\n             y.A &&\n             y.B\n                 select new X\n                 {\n                         E = Math.Round(y.U, 2,\n                 Mid.Away),\n                 }).Distinct();\n                var r2 = from y in db.OrderDetail\n                         orderby\n                         y.OrderID\n                         select y;\n        }\n}\n", &options);
    options.indent_size = 2;
    assert_ws("class C\n{\n    void M()\n    {\n        return\n            (from c in db.OrderDetail\n                where\n                    c.Order.Year == year\n                group new { c.Product, c } by new\n                {\n                    c.A,\n                    c.B\n                }\n                    into g\n                orderby\n                    g.Key.CategoryName,\n                    g.Key.ProductName\n                select new X { A = g.Key }).ToList();\n        F(a,\n            (from y in db.OrderDetail\n                join z in db.Z\n                    on y.Id equals z.Id\n                let k = y.A +\n                    y.B\n                select y),\n            ((from y in db.OrderDetail\n                orderby\n                    y.OrderID\n                select y)));\n        var q = (from y in db.OrderDetail\n                orderby\n                    y.OrderID\n                select y);\n        (from y in db.OrderDetail\n            orderby\n                y.OrderID\n            select y).ToList();\n    }\n}\n", "class C\n{\n  void M()\n  {\n    return\n        (from c in db.OrderDetail\n         where\n                 c.Order.Year == year\n         group new { c.Product, c } by new\n         {\n           c.A,\n           c.B\n         }\n                into g\n         orderby\n                 g.Key.CategoryName,\n                 g.Key.ProductName\n         select new X { A = g.Key }).ToList();\n    F(a,\n        (from y in db.OrderDetail\n         join z in db.Z\n                 on y.Id equals z.Id\n         let k = y.A +\n                 y.B\n         select y),\n        ((from y in db.OrderDetail\n          orderby\n                  y.OrderID\n          select y)));\n    var q = (from y in db.OrderDetail\n             orderby\n                 y.OrderID\n             select y);\n    (from y in db.OrderDetail\n     orderby\n         y.OrderID\n     select y).ToList();\n  }\n}\n", &options);
}

#[test]
fn nested_query_clause_continuations_keep_the_clause_first_pass_delta() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): a clause's first-pass column follows
    // its query's `from` there, which may itself be on a line an outer query's clause placed
    // (`join b in (from od in ...`, `from a in (from p in ...`): the clause continuations
    // (`orderby\n    p.UnitPrice`, `\n    on a equals b`) move by that first shift, and an
    // `into` of the nested query by its outer clause's.
    let mut options = test_options();
    options.indent_size = 2;
    options.indent_braces = true;
    assert_ws("class C\n{\n\t\tpublic static IQueryable<SalesByYear> VwSalesByYear(this NorthwindDB db, int year)\n\t\t{\n\t\t\tvar result =\n\t\t\t(from a in db.Order\n\t\t\t\tjoin b in (from OrderDetails in db.OrderDetail\n\t\t\t\t\tgroup OrderDetails by new\n\t\t\t\t\t{\n\t\t\t\t\t\tOrderDetails.OrderID,\n\t\t\t\t\t}\n\t\t\t\t\tinto g\n\t\t\t\t\tselect new\n\t\t\t\t\t{\n\t\t\t\t\t\tg.Key.OrderID,\n\t\t\t\t\t\tSubtotal = (decimal?) g.Sum(p => p.UnitPrice * p.Quantity * (1 - (decimal) p.Discount)),\n\t\t\t\t\t}).Distinct() on new {OrderID = a.OrderID} equals new {OrderID = b.OrderID}\n\t\t\t\twhere\n\t\t\t\ta.ShippedDate != null &&\n\t\t\t\ta.ShippedDate.Value.Year == year\n\t\t\t\torderby\n\t\t\t\ta.ShippedDate\n\t\t\t\tselect new SalesByYear\n\t\t\t\t{\n\t\t\t\t\tShippedDate = a.ShippedDate,\n\t\t\t\t\tOrderID = a.OrderID,\n\t\t\t\t\tSubtotal = b.Subtotal,\n\t\t\t\t\tYear = a.ShippedDate!.Value.Year,\n\t\t\t\t}).Distinct();\n\n\t\t\treturn result;\n\t\t}\n\n\t\t\t\t}).Distinct();\n\n\t\t\treturn result;\n\t\t}\n\n\t\tpublic static IQueryable<Northwind.SalesByCategory> VwSalesByCategory(this NorthwindDB db, int year)\n\t\t{\n\t\t\tvar result =\n\t\t\t\tfrom c in db.Category\n\t\t\t\tjoin p in (from p2 in db.Product\n\t\t\t\t\tjoin o in (from o2 in db.Order\n\t\t\t\t\t\tjoin ode in db.VwOrdersDetailsExtended() on o2.OrderID equals ode.OrderID\n\t\t\t\t\t\tselect new {Order = o2, OrderDetailsExtended = ode})\n\t\t\t\t\ton p2.ProductID equals o.OrderDetailsExtended.ProductID\n\t\t\t\t\tselect new {o.Order, o.OrderDetailsExtended, Product = p2}\n\t\t\t\t) on c.CategoryID equals p.Product.CategoryID\n\t\t\t\twhere p.Order.OrderDate!.Value.Year == year\n\t\t\t\tgroup new {c, p} by new\n\t\t\t\t{\n\t\t\t\t\tc.CategoryID,\n\t\t\t\t\tc.CategoryName,\n\t\t\t\t\tp.Product.ProductName,\n\t\t\t\t}\n\t\t\t\tinto g\n\t\t\t\tselect new Northwind.SalesByCategory\n\t\treturn result;\n\t}\n\t\tpublic static IQueryable<ProductAndPrice> TenMostExpensiveProducts(this NorthwindDB db)\n\t\t{\n\t\t\tvar result =\n\t\t\t\t(from a in (from p in db.Product\n\t\t\t\t\t\torderby\n\t\t\t\t\t\tp.UnitPrice descending\n\t\t\t\t\t\tselect new {p.ProductName, p.UnitPrice}).Distinct()\n\t\t\t\t\tselect new ProductAndPrice {ProductName = a.ProductName, UnitPrice = a.UnitPrice})\n\t\t\t\t.Take(10);\n\n\t\t\treturn result;\n\t\t}\n}\n", "class C\n  {\n  public static IQueryable<SalesByYear> VwSalesByYear(this NorthwindDB db, int year)\n    {\n    var result =\n    (from a in db.Order\n     join b in (from OrderDetails in db.OrderDetail\n                group OrderDetails by new\n                  {\n                  OrderDetails.OrderID,\n                  }\n                 into g\n                select new\n                  {\n                  g.Key.OrderID,\n                  Subtotal = (decimal?)g.Sum(p => p.UnitPrice * p.Quantity * (1 - (decimal)p.Discount)),\n                  }).Distinct() on new { OrderID = a.OrderID } equals new { OrderID = b.OrderID }\n     where\n             a.ShippedDate != null &&\n             a.ShippedDate.Value.Year == year\n     orderby\n             a.ShippedDate\n     select new SalesByYear\n       {\n       ShippedDate = a.ShippedDate,\n       OrderID = a.OrderID,\n       Subtotal = b.Subtotal,\n       Year = a.ShippedDate!.Value.Year,\n       }).Distinct();\n\n    return result;\n    }\n\n  }).Distinct();\n\nreturn result;\n\t\t}\n\n\t\tpublic static IQueryable<Northwind.SalesByCategory> VwSalesByCategory(this NorthwindDB db, int year)\n  {\n  var result =\n      from c in db.Category\n      join p in (from p2 in db.Product\n                 join o in (from o2 in db.Order\n                            join ode in db.VwOrdersDetailsExtended() on o2.OrderID equals ode.OrderID\n                            select new { Order = o2, OrderDetailsExtended = ode })\n                           on p2.ProductID equals o.OrderDetailsExtended.ProductID\n                 select new { o.Order, o.OrderDetailsExtended, Product = p2 }\n      ) on c.CategoryID equals p.Product.CategoryID\n      where p.Order.OrderDate!.Value.Year == year\n      group new { c, p } by new\n        {\n        c.CategoryID,\n        c.CategoryName,\n        p.Product.ProductName,\n        }\n      into g\n      select new Northwind.SalesByCategory\n\n        return result;\n  }\npublic static IQueryable<ProductAndPrice> TenMostExpensiveProducts(this NorthwindDB db)\n  {\n  var result =\n      (from a in (from p in db.Product\n                  orderby\n                            p.UnitPrice descending\n                  select new { p.ProductName, p.UnitPrice }).Distinct()\n       select new ProductAndPrice { ProductName = a.ProductName, UnitPrice = a.UnitPrice })\n      .Take(10);\n\n  return result;\n  }\n}\n", &options);
    options.indent_braces = false;
    options.indent_size = 8;
    assert_ws("class C\n{\n\t\tpublic static IQueryable<SalesByYear> VwSalesByYear(this NorthwindDB db, int year)\n\t\t{\n\t\t\tvar result =\n\t\t\t(from a in db.Order\n\t\t\t\tjoin b in (from OrderDetails in db.OrderDetail\n\t\t\t\t\tgroup OrderDetails by new\n\t\t\t\t\t{\n\t\t\t\t\t\tOrderDetails.OrderID,\n\t\t\t\t\t}\n\t\t\t\t\tinto g\n\t\t\t\t\tselect new\n\t\t\t\t\t{\n\t\t\t\t\t\tg.Key.OrderID,\n\t\t\t\t\t\tSubtotal = (decimal?) g.Sum(p => p.UnitPrice * p.Quantity * (1 - (decimal) p.Discount)),\n\t\t\t\t\t}).Distinct() on new {OrderID = a.OrderID} equals new {OrderID = b.OrderID}\n\t\t\t\twhere\n\t\t\t\ta.ShippedDate != null &&\n\t\t\t\ta.ShippedDate.Value.Year == year\n\t\t\t\torderby\n\t\t\t\ta.ShippedDate\n\t\t\t\tselect new SalesByYear\n\t\t\t\t{\n\t\t\t\t\tShippedDate = a.ShippedDate,\n\t\t\t\t\tOrderID = a.OrderID,\n\t\t\t\t\tSubtotal = b.Subtotal,\n\t\t\t\t\tYear = a.ShippedDate!.Value.Year,\n\t\t\t\t}).Distinct();\n\n\t\t\treturn result;\n\t\t}\n\n\t\t\t\t}).Distinct();\n\n\t\t\treturn result;\n\t\t}\n\n\t\tpublic static IQueryable<Northwind.SalesByCategory> VwSalesByCategory(this NorthwindDB db, int year)\n\t\t{\n\t\t\tvar result =\n\t\t\t\tfrom c in db.Category\n\t\t\t\tjoin p in (from p2 in db.Product\n\t\t\t\t\tjoin o in (from o2 in db.Order\n\t\t\t\t\t\tjoin ode in db.VwOrdersDetailsExtended() on o2.OrderID equals ode.OrderID\n\t\t\t\t\t\tselect new {Order = o2, OrderDetailsExtended = ode})\n\t\t\t\t\ton p2.ProductID equals o.OrderDetailsExtended.ProductID\n\t\t\t\t\tselect new {o.Order, o.OrderDetailsExtended, Product = p2}\n\t\t\t\t) on c.CategoryID equals p.Product.CategoryID\n\t\t\t\twhere p.Order.OrderDate!.Value.Year == year\n\t\t\t\tgroup new {c, p} by new\n\t\t\t\t{\n\t\t\t\t\tc.CategoryID,\n\t\t\t\t\tc.CategoryName,\n\t\t\t\t\tp.Product.ProductName,\n\t\t\t\t}\n\t\t\t\tinto g\n\t\t\t\tselect new Northwind.SalesByCategory\n\t\treturn result;\n\t}\n\t\tpublic static IQueryable<ProductAndPrice> TenMostExpensiveProducts(this NorthwindDB db)\n\t\t{\n\t\t\tvar result =\n\t\t\t\t(from a in (from p in db.Product\n\t\t\t\t\t\torderby\n\t\t\t\t\t\tp.UnitPrice descending\n\t\t\t\t\t\tselect new {p.ProductName, p.UnitPrice}).Distinct()\n\t\t\t\t\tselect new ProductAndPrice {ProductName = a.ProductName, UnitPrice = a.UnitPrice})\n\t\t\t\t.Take(10);\n\n\t\t\treturn result;\n\t\t}\n}\n", "class C\n{\n        public static IQueryable<SalesByYear> VwSalesByYear(this NorthwindDB db, int year)\n        {\n                var result =\n                (from a in db.Order\n                 join b in (from OrderDetails in db.OrderDetail\n                            group OrderDetails by new\n                            {\n                                    OrderDetails.OrderID,\n                            }\n                 into g\n                            select new\n                            {\n                                    g.Key.OrderID,\n                                    Subtotal = (decimal?)g.Sum(p => p.UnitPrice * p.Quantity * (1 - (decimal)p.Discount)),\n                            }).Distinct() on new { OrderID = a.OrderID } equals new { OrderID = b.OrderID }\n                 where\n             a.ShippedDate != null &&\n             a.ShippedDate.Value.Year == year\n                 orderby\n             a.ShippedDate\n                 select new SalesByYear\n                 {\n                         ShippedDate = a.ShippedDate,\n                         OrderID = a.OrderID,\n                         Subtotal = b.Subtotal,\n                         Year = a.ShippedDate!.Value.Year,\n                 }).Distinct();\n\n                return result;\n        }\n\n}).Distinct();\n\nreturn result;\n\t\t}\n\n\t\tpublic static IQueryable<Northwind.SalesByCategory> VwSalesByCategory(this NorthwindDB db, int year)\n{\n        var result =\n            from c in db.Category\n            join p in (from p2 in db.Product\n                       join o in (from o2 in db.Order\n                                  join ode in db.VwOrdersDetailsExtended() on o2.OrderID equals ode.OrderID\n                                  select new { Order = o2, OrderDetailsExtended = ode })\n                           on p2.ProductID equals o.OrderDetailsExtended.ProductID\n                       select new { o.Order, o.OrderDetailsExtended, Product = p2 }\n            ) on c.CategoryID equals p.Product.CategoryID\n            where p.Order.OrderDate!.Value.Year == year\n            group new { c, p } by new\n            {\n                    c.CategoryID,\n                    c.CategoryName,\n                    p.Product.ProductName,\n            }\n            into g\n            select new Northwind.SalesByCategory\n\n        return result;\n}\npublic static IQueryable<ProductAndPrice> TenMostExpensiveProducts(this NorthwindDB db)\n{\n        var result =\n            (from a in (from p in db.Product\n                        orderby\n                            p.UnitPrice descending\n                        select new { p.ProductName, p.UnitPrice }).Distinct()\n             select new ProductAndPrice { ProductName = a.ProductName, UnitPrice = a.UnitPrice })\n            .Take(10);\n\n        return result;\n}\n}\n", &options);
}

#[test]
fn query_nested_after_in_clause_continuations_keep_the_clause_first_pass_delta() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): a query nested after `from t in`
    // and a line break has a line operation, one level past the outer `from` as the first pass
    // leaves it (`AddIndentBlockOperationsForFromClause`); its clauses are aligned with it then,
    // and their continuations (`where a\n    .Where(...)`, `\n    && b`) keep that first shift.
    let mut options = test_options();
    options.indent_size = 2;
    assert_ws("class C\n{\n\tvoid M()\n\t{\n\t\tvar query =\n\t\t\tfrom a in db.Parent\n\t\t\tfrom t in\n\t\t\t\tfrom t in db.Child\n\t\t\t\twhere db.GrandChild\n\t\t\t\t\t.Where(c => c.ChildID == t.ChildID)\n\t\t\t\t\t.Contains(a.ParentID)\n\t\t\t\torderby\n\t\t\t\t\tt.X\n\t\t\t\tselect t\n\t\t\tselect a.ParentID;\n\t\tvar result =\n\t\t\t(\n\t\t\t\tfrom ch in db.Child\n\t\t\t\tgroup ch by ch.ParentID\n\t\t\t\tinto g\n\t\t\t\tselect g\n\t\t\t).ToList();\n\t}\n\tstatic Expression<Func<A, B>> SubTypeSummaryImpl()\n\t{\n\t\treturn (itemTypes, types, subTypes, item) => (\n\t\t\t\tfrom sub in\n\t\t\t\t\tfrom itemtype in itemTypes\n\t\t\t\t\tfrom type in types.LeftJoin(t => t.AppTypeId == itemtype.AppTypeId)\n\t\t\t\t\twhere itemtype.ItemId == item.ItemId\n\t\t\t\t\t\t  && type.AppTypeId == itemtype.AppTypeId\n\t\t\t\t\tselect new\n\t\t\t\t\t{\n\t\t\t\t\t\tA = 1,\n\t\t\t\t\t}\n\t\t\t\tselect sub);\n\t}\n}\n", "class C\n{\n  void M()\n  {\n    var query =\n        from a in db.Parent\n        from t in\n          from t in db.Child\n          where db.GrandChild\n                  .Where(c => c.ChildID == t.ChildID)\n                  .Contains(a.ParentID)\n          orderby\n                  t.X\n          select t\n        select a.ParentID;\n    var result =\n        (\n            from ch in db.Child\n            group ch by ch.ParentID\n            into g\n            select g\n        ).ToList();\n  }\n  static Expression<Func<A, B>> SubTypeSummaryImpl()\n  {\n    return (itemTypes, types, subTypes, item) => (\n            from sub in\n              from itemtype in itemTypes\n              from type in types.LeftJoin(t => t.AppTypeId == itemtype.AppTypeId)\n              where itemtype.ItemId == item.ItemId\n                        && type.AppTypeId == itemtype.AppTypeId\n              select new\n              {\n                A = 1,\n              }\n            select sub);\n  }\n}\n", &options);
    options.indent_size = 8;
    assert_ws("class C\n{\n\tvoid M()\n\t{\n\t\tvar query =\n\t\t\tfrom a in db.Parent\n\t\t\tfrom t in\n\t\t\t\tfrom t in db.Child\n\t\t\t\twhere db.GrandChild\n\t\t\t\t\t.Where(c => c.ChildID == t.ChildID)\n\t\t\t\t\t.Contains(a.ParentID)\n\t\t\t\torderby\n\t\t\t\t\tt.X\n\t\t\t\tselect t\n\t\t\tselect a.ParentID;\n\t\tvar result =\n\t\t\t(\n\t\t\t\tfrom ch in db.Child\n\t\t\t\tgroup ch by ch.ParentID\n\t\t\t\tinto g\n\t\t\t\tselect g\n\t\t\t).ToList();\n\t}\n\tstatic Expression<Func<A, B>> SubTypeSummaryImpl()\n\t{\n\t\treturn (itemTypes, types, subTypes, item) => (\n\t\t\t\tfrom sub in\n\t\t\t\t\tfrom itemtype in itemTypes\n\t\t\t\t\tfrom type in types.LeftJoin(t => t.AppTypeId == itemtype.AppTypeId)\n\t\t\t\t\twhere itemtype.ItemId == item.ItemId\n\t\t\t\t\t\t  && type.AppTypeId == itemtype.AppTypeId\n\t\t\t\t\tselect new\n\t\t\t\t\t{\n\t\t\t\t\t\tA = 1,\n\t\t\t\t\t}\n\t\t\t\tselect sub);\n\t}\n}\n", "class C\n{\n        void M()\n        {\n                var query =\n                    from a in db.Parent\n                    from t in\n                            from t in db.Child\n                            where db.GrandChild\n                        .Where(c => c.ChildID == t.ChildID)\n                        .Contains(a.ParentID)\n                            orderby\n                        t.X\n                            select t\n                    select a.ParentID;\n                var result =\n                    (\n                        from ch in db.Child\n                        group ch by ch.ParentID\n                        into g\n                        select g\n                    ).ToList();\n        }\n        static Expression<Func<A, B>> SubTypeSummaryImpl()\n        {\n                return (itemTypes, types, subTypes, item) => (\n                        from sub in\n                                from itemtype in itemTypes\n                                from type in types.LeftJoin(t => t.AppTypeId == itemtype.AppTypeId)\n                                where itemtype.ItemId == item.ItemId\n                              && type.AppTypeId == itemtype.AppTypeId\n                                select new\n                                {\n                                        A = 1,\n                                }\n                        select sub);\n        }\n}\n", &options);
}

#[test]
fn into_of_a_query_nested_after_in_follows_its_clause_first_pass_delta() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): `into` has no line operation; in a
    // query nested after `from ch in` and a line break, its anchor is that outer `from` clause,
    // which the first pass placed one level past its own `from`: `into` moves by that delta.
    let mut options = test_options();
    options.indent_size = 2;
    assert_ws("class C\n{\n\t\tpublic void Calculated2([DataSources] string context)\n\t\t{\n\t\t\tusing var db = GetDataContext(context);\n\t\t\tAreEqual(\n\t\t\t\tfrom p in\n\t\t\t\t\tfrom ch in\n\t\t\t\t\t\tfrom ch in Child\n\t\t\t\t\t\tgroup ch by ch.ParentID > 2 ? ch.ParentID > 3 ? \"1\" : \"2\" : \"3\"\n\t\t\t\t\tinto g\n\t\t\t\t\t\tselect g\n\t\t\t\t\tselect ch.Key + \"2\"\n\t\t\t\twhere p == \"22\"\n\t\t\t\tselect p,\n\n\t\t\t\tfrom p in\n\t\t\t\t\tfrom ch in\n\t\t\t\t\t\tfrom ch in db.Child\n\t\t\t\t\t\tgroup ch by ch.ParentID > 2 ? ch.ParentID > 3 ? \"1\" : \"2\" : \"3\"\n\t\t\t\t\tinto g\n\t\t\t\t\t\tselect g\n\t\t\t\t\tselect ch.Key + \"2\"\n\t\t\t\twhere p == \"22\"\n\t\t\t\tselect p\n\t\t\t);\n\t\t}\n\n}\n", "class C\n{\n  public void Calculated2([DataSources] string context)\n  {\n    using var db = GetDataContext(context);\n    AreEqual(\n        from p in\n          from ch in\n            from ch in Child\n            group ch by ch.ParentID > 2 ? ch.ParentID > 3 ? \"1\" : \"2\" : \"3\"\n                  into g\n            select g\n          select ch.Key + \"2\"\n        where p == \"22\"\n        select p,\n\n        from p in\n          from ch in\n            from ch in db.Child\n            group ch by ch.ParentID > 2 ? ch.ParentID > 3 ? \"1\" : \"2\" : \"3\"\n                  into g\n            select g\n          select ch.Key + \"2\"\n        where p == \"22\"\n        select p\n    );\n  }\n\n}\n", &options);
    options.indent_size = 8;
    assert_ws("class C\n{\n\t\tpublic void Calculated2([DataSources] string context)\n\t\t{\n\t\t\tusing var db = GetDataContext(context);\n\t\t\tAreEqual(\n\t\t\t\tfrom p in\n\t\t\t\t\tfrom ch in\n\t\t\t\t\t\tfrom ch in Child\n\t\t\t\t\t\tgroup ch by ch.ParentID > 2 ? ch.ParentID > 3 ? \"1\" : \"2\" : \"3\"\n\t\t\t\t\tinto g\n\t\t\t\t\t\tselect g\n\t\t\t\t\tselect ch.Key + \"2\"\n\t\t\t\twhere p == \"22\"\n\t\t\t\tselect p,\n\n\t\t\t\tfrom p in\n\t\t\t\t\tfrom ch in\n\t\t\t\t\t\tfrom ch in db.Child\n\t\t\t\t\t\tgroup ch by ch.ParentID > 2 ? ch.ParentID > 3 ? \"1\" : \"2\" : \"3\"\n\t\t\t\t\tinto g\n\t\t\t\t\t\tselect g\n\t\t\t\t\tselect ch.Key + \"2\"\n\t\t\t\twhere p == \"22\"\n\t\t\t\tselect p\n\t\t\t);\n\t\t}\n\n}\n", "class C\n{\n        public void Calculated2([DataSources] string context)\n        {\n                using var db = GetDataContext(context);\n                AreEqual(\n                    from p in\n                            from ch in\n                                    from ch in Child\n                                    group ch by ch.ParentID > 2 ? ch.ParentID > 3 ? \"1\" : \"2\" : \"3\"\n                        into g\n                                    select g\n                            select ch.Key + \"2\"\n                    where p == \"22\"\n                    select p,\n\n                    from p in\n                            from ch in\n                                    from ch in db.Child\n                                    group ch by ch.ParentID > 2 ? ch.ParentID > 3 ? \"1\" : \"2\" : \"3\"\n                        into g\n                                    select g\n                            select ch.Key + \"2\"\n                    where p == \"22\"\n                    select p\n                );\n        }\n\n}\n", &options);
}

#[test]
fn lambda_in_a_select_item_after_a_from_on_the_statement_line_moves_with_the_item() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): with `var q = from ...` the first pass
    // places `from`, its clauses, `select new {` and its items for good: nothing shifts them after
    // the anchors, so a lambda continuation in an item moves by the item's delta. (A clause
    // aligned with a `from` that starts its own line does move after the anchors, with it.)
    let mut options = test_options();
    options.indent_size = 2;
    assert_ws("class C\n{\n    void M()\n    {\n        var query = from i in items\n            select new\n            {\n                g.Key,\n                Value1Sum = g.Sum(x => x.Values\n                    .Where(v => v.ValueName == \"Value1\")\n                    .SingleOrDefault() ?? 0)\n            };\n        var q2 = from i in items\n            select new X\n            {\n                Value1Sum = g.Sum(x => x.Values\n                    .Where(v => v.ValueName == \"Value1\")\n                    .SingleOrDefault() ?? 0)\n            };\n        var q3 = new\n            {\n                Value1Sum = g.Sum(x => x.Values\n                    .Where(v => v.ValueName == \"Value1\")\n                    .SingleOrDefault() ?? 0)\n            };\n        var q4 = from i in items\n            select new\n            {\n                Value1Sum = g.Values\n                    .Where(v => v.ValueName == \"Value1\")\n                    .SingleOrDefault() ?? 0\n            };\n    }\n}\n", "class C\n{\n  void M()\n  {\n    var query = from i in items\n                select new\n                {\n                  g.Key,\n                  Value1Sum = g.Sum(x => x.Values\n                      .Where(v => v.ValueName == \"Value1\")\n                      .SingleOrDefault() ?? 0)\n                };\n    var q2 = from i in items\n             select new X\n             {\n               Value1Sum = g.Sum(x => x.Values\n                   .Where(v => v.ValueName == \"Value1\")\n                   .SingleOrDefault() ?? 0)\n             };\n    var q3 = new\n    {\n      Value1Sum = g.Sum(x => x.Values\n          .Where(v => v.ValueName == \"Value1\")\n          .SingleOrDefault() ?? 0)\n    };\n    var q4 = from i in items\n             select new\n             {\n               Value1Sum = g.Values\n                     .Where(v => v.ValueName == \"Value1\")\n                     .SingleOrDefault() ?? 0\n             };\n  }\n}\n", &options);
    options.indent_size = 8;
    assert_ws("class C\n{\n    void M()\n    {\n        var query = from i in items\n            select new\n            {\n                g.Key,\n                Value1Sum = g.Sum(x => x.Values\n                    .Where(v => v.ValueName == \"Value1\")\n                    .SingleOrDefault() ?? 0)\n            };\n        var q2 = from i in items\n            select new X\n            {\n                Value1Sum = g.Sum(x => x.Values\n                    .Where(v => v.ValueName == \"Value1\")\n                    .SingleOrDefault() ?? 0)\n            };\n        var q3 = new\n            {\n                Value1Sum = g.Sum(x => x.Values\n                    .Where(v => v.ValueName == \"Value1\")\n                    .SingleOrDefault() ?? 0)\n            };\n        var q4 = from i in items\n            select new\n            {\n                Value1Sum = g.Values\n                    .Where(v => v.ValueName == \"Value1\")\n                    .SingleOrDefault() ?? 0\n            };\n    }\n}\n", "class C\n{\n        void M()\n        {\n                var query = from i in items\n                            select new\n                            {\n                                    g.Key,\n                                    Value1Sum = g.Sum(x => x.Values\n                                        .Where(v => v.ValueName == \"Value1\")\n                                        .SingleOrDefault() ?? 0)\n                            };\n                var q2 = from i in items\n                         select new X\n                         {\n                                 Value1Sum = g.Sum(x => x.Values\n                                     .Where(v => v.ValueName == \"Value1\")\n                                     .SingleOrDefault() ?? 0)\n                         };\n                var q3 = new\n                {\n                        Value1Sum = g.Sum(x => x.Values\n                            .Where(v => v.ValueName == \"Value1\")\n                            .SingleOrDefault() ?? 0)\n                };\n                var q4 = from i in items\n                         select new\n                         {\n                                 Value1Sum = g.Values\n                                 .Where(v => v.ValueName == \"Value1\")\n                                 .SingleOrDefault() ?? 0\n                         };\n        }\n}\n", &options);
}

#[test]
fn member_line_after_attributes_is_not_anchored() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): after the `]` of a member's or
    // accessor's attribute list, `TokenBasedFormattingRule` gives the next token a line operation,
    // so the member's line is placed in the first pass and is no anchored line: the body of a
    // lambda on it is not shifted again in the last pass, and a statement's continuation moves by
    // the statement's delta.
    let mut options = test_options();
    options.indent_size = 2;
    options.indent_braces = true;
    assert_ws("namespace N\n{\n    public class C\n    {\n        [Fact]\n        [Trait(\"a\", \"b\")]\n        public async Task M() => await this.A(() => {\n            var p = Source.From(1)\n                .Ask(2)\n                .Run(3);\n            return Task.CompletedTask;\n        }, _m);\n\n        [Fact] public void M2() => F(x => {\n            var p = Source.From(1)\n                .Ask(2);\n        });\n\n        public int P\n        {\n            [Obsolete]\n            get => F(() => {\n                var p = Source.From(1)\n                    .Ask(2);\n                return 1;\n            });\n        }\n\n        [Fact]\n        public void M3()\n        {\n            F(x => {\n                var p = Source.From(1)\n                    .Ask(2);\n            });\n        }\n\n        [Fact]\n        public Func<int> M4 = () => {\n                var p = Source.From(1)\n                    .Ask(2);\n                return 1;\n            };\n    }\n}\n", "namespace N\n  {\n  public class C\n    {\n    [Fact]\n    [Trait(\"a\", \"b\")]\n    public async Task M() => await this.A(() =>\n    {\n      var p = Source.From(1)\n          .Ask(2)\n          .Run(3);\n      return Task.CompletedTask;\n    }, _m);\n\n    [Fact]\n    public void M2() => F(x =>\n    {\n      var p = Source.From(1)\n          .Ask(2);\n    });\n\n    public int P\n      {\n      [Obsolete]\n      get => F(() =>\n      {\n        var p = Source.From(1)\n            .Ask(2);\n        return 1;\n      });\n      }\n\n    [Fact]\n    public void M3()\n      {\n      F(x =>\n      {\n        var p = Source.From(1)\n            .Ask(2);\n      });\n      }\n\n    [Fact]\n    public Func<int> M4 = () =>\n    {\n      var p = Source.From(1)\n          .Ask(2);\n      return 1;\n    };\n    }\n  }\n", &options);
}

#[test]
fn switch_label_continuation_moves_by_its_anchor_phase_delta() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): a `case` label's continuation
    // (`when ...`) has no line operation and moves with its anchor (the `switch` statement, or the
    // section's first token when the section holds a block) by the delta that anchor's line has
    // in the anchor phase: in a lambda body the last pass shifts the anchor's line afterwards, but
    // not the continuation, already moved. A `case` label has a line operation itself, so its line
    // is no anchored line.
    let mut options = test_options();
    options.indent_size = 2;
    options.indent_braces = true;
    options.indent_switch_labels = false;
    options.indent_case_contents = false;
    options.indent_case_contents_when_block = false;
    assert_ws("namespace N\n{\n    class C\n    {\n        void M()\n        {\n            When(1, e =>\n            {\n                switch (e.FsmEvent)\n                {\n                    case A a\n                        when a.B(c):\n                    case Q q\n                        when q.Z:\n                        Log.Info(\"x\");\n                        return Stop();\n                    case D d when e.S is O od &&\n                                  d.M(\n                                      x):\n                        return Stay();\n                    case F f\n                        when f.X:\n                    {\n                        var y = f\n                            .G();\n                        return 1;\n                    }\n                    default:\n                        return F(1,\n                            2);\n                }\n            });\n            var r = list.Select(x =>\n                {\n                    switch (x)\n                    {\n                        case 1\n                          when y:\n                            break;\n                    }\n                    return x switch\n                    {\n                        A a\n                            when a.B => 1,\n                        _ => 2\n                    };\n                });\n        }\n    }\n}\n", "namespace N\n  {\n  class C\n    {\n    void M()\n      {\n      When(1, e =>\n      {\n        switch (e.FsmEvent)\n          {\n        case A a\n                      when a.B(c):\n        case Q q\n                      when q.Z:\n        Log.Info(\"x\");\n        return Stop();\n        case D d when e.S is O od &&\n                                d.M(\n                                    x):\n        return Stay();\n        case F f\n                  when f.X:\n          {\n          var y = f\n                    .G();\n          return 1;\n          }\n        default:\n        return F(1,\n                  2);\n          }\n      });\n      var r = list.Select(x =>\n          {\n            switch (x)\n              {\n            case 1\n                        when y:\n            break;\n              }\n            return x switch\n              {\n                A a\n                          when a.B => 1,\n                _ => 2\n                };\n          });\n      }\n    }\n  }\n", &options);
}

#[test]
fn query_clause_after_an_anchored_from_takes_the_outer_lambda_shift() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): a query clause keyword has a line
    // operation, aligned in the first pass with `from` where it is then; a `from` line left to
    // its anchor has not moved yet. The last pass takes the relative blocks in start order: an
    // outer lambda body whose `{` moved shifts the clause before the query's own alignment block
    // (relative to `from`) can, and that block shifts the lines after `from` (an initializer's
    // `{`) when only the `from` line moved. A nested query's `from` has a line operation too.
    // dotnet is not idempotent there.
    let mut options = test_options();
    options.indent_size = 2;
    options.indent_braces = true;
    assert_ws_twice("class C\n{\n        public static IEnumerable<D> S() =>\n            from spec in TestDataSpec.Specs\n            select new D(spec.Arguments)\n            {\n                Properties = // c\n                    {\n                        [\"E\"] = { 1 }\n                    }\n            }\n                .Set(spec.A);\n\n        void M()\n        {\n            F(f => a =>\n                       (from isect in\n                          from thing in a.Things\n                          select thing.I(a.Ray)\n                        where isect != null\n                        select isect));\n            Receive<L>(listens =>\n            {\n                var q2 =\n                    (from m in listens\n                    group m by m.A\n                          into g\n                    select g);\n            });\n        }\n}\n", "class C\n  {\n  public static IEnumerable<D> S() =>\n      from spec in TestDataSpec.Specs\n      select new D(spec.Arguments)\n        {\n        Properties = // c\n              {\n                        [\"E\"] = { 1 }\n              }\n        }\n          .Set(spec.A);\n\n  void M()\n    {\n    F(f => a =>\n               (from isect in\n                  from thing in a.Things\n                  select thing.I(a.Ray)\n                where isect != null\n                select isect));\n    Receive<L>(listens =>\n    {\n      var q2 =\n                  (from m in listens\n             group m by m.A\n                        into g\n             select g);\n    });\n    }\n  }\n", "class C\n  {\n  public static IEnumerable<D> S() =>\n      from spec in TestDataSpec.Specs\n      select new D(spec.Arguments)\n        {\n        Properties = // c\n              {\n                        [\"E\"] = { 1 }\n              }\n        }\n          .Set(spec.A);\n\n  void M()\n    {\n    F(f => a =>\n               (from isect in\n                  from thing in a.Things\n                  select thing.I(a.Ray)\n                where isect != null\n                select isect));\n    Receive<L>(listens =>\n    {\n      var q2 =\n                  (from m in listens\n                   group m by m.A\n                        into g\n                   select g);\n    });\n    }\n  }\n", &options);
}

#[test]
fn query_continuation_and_lambda_brace_move_by_anchor_phase_deltas() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): in a lambda body that the last pass
    // shifts, a query continuation (`into g`, anchored to the statement) and the `{` of a lambda
    // in a clause (anchored to the clause's line) move by the delta their anchor's line has in the
    // anchor phase, and are not moved again. The lambda's `}` has a line operation: it is placed
    // from the `{`'s first-pass column and then gets the late shift. dotnet is not idempotent
    // there.
    let mut options = test_options();
    options.indent_size = 2;
    options.indent_braces = true;
    assert_ws_twice("namespace N\n{\n    class C\n    {\n        void M()\n        {\n            Receive<L>(listens =>\n            {\n                var q = from m in listens\n                        group m by m.A\n                            into g\n                        select g;\n                var q2 =\n                    (from m in listens\n                    group m by m.A\n                          into g\n                    select new { g.Key }).Select(x =>\n                         {\n                             return 1;\n                         });\n                var q3 = from m in listens\n                         where m.Select(y =>\n                             {\n                                 return y;\n                             })\n                         select m;\n                F(from a in b\n                  let c = a.Where(z =>\n                     {\n                         return z;\n                     })\n                  select c);\n            });\n            var q4 = from m in listens\n                     group m by m.A\n                         into g\n                     select g;\n        }\n    }\n}\n", "namespace N\n  {\n  class C\n    {\n    void M()\n      {\n      Receive<L>(listens =>\n      {\n        var q = from m in listens\n                group m by m.A\n                          into g\n                select g;\n        var q2 =\n                  (from m in listens\n               group m by m.A\n                        into g\n               select new { g.Key }).Select(x =>\n                          {\n                     return 1;\n                   });\n        var q3 = from m in listens\n                 where m.Select(y =>\n                           {\n                         return y;\n                       })\n                 select m;\n        F(from a in b\n          let c = a.Where(z =>\n                   {\n                 return z;\n               })\n          select c);\n      });\n      var q4 = from m in listens\n               group m by m.A\n                   into g\n               select g;\n      }\n    }\n  }\n", "namespace N\n  {\n  class C\n    {\n    void M()\n      {\n      Receive<L>(listens =>\n      {\n        var q = from m in listens\n                group m by m.A\n                          into g\n                select g;\n        var q2 =\n                  (from m in listens\n                   group m by m.A\n                        into g\n                   select new { g.Key }).Select(x =>\n                              {\n                                return 1;\n                              });\n        var q3 = from m in listens\n                 where m.Select(y =>\n                           {\n                             return y;\n                           })\n                 select m;\n        F(from a in b\n          let c = a.Where(z =>\n                   {\n                     return z;\n                   })\n          select c);\n      });\n      var q4 = from m in listens\n               group m by m.A\n                   into g\n               select g;\n      }\n    }\n  }\n", &options);
}

#[test]
fn sized_array_creation_brace_moves_like_a_typed_one() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): `new int[32] {` is an array
    // creation with an `ArrayType` for Roslyn, like `new int[] {`: the `}` of its frozen
    // initializer is in the alignment block relative to `{` and moves with it, unlike the `}` of
    // `new[] {`.
    let mut options = test_options();
    options.indent_size = 2;
    assert_ws("namespace N\n{\n    class B\n    {\n        int[] T => new int[32]\n        {\n            1, 2\n        };\n        int[,] U => new int[2, 2]\n        {\n            { 1, 2 }, { 3, 4 }\n        };\n        void M()\n        {\n            var a = new int[3]\n            {\n                1, 2, 3\n            };\n            F(new byte[n]\n                {\n                    1, 2\n                });\n            var b = new int[3][]\n                    {\n                        null, null, null\n                    };\n        }\n    }\n}\n", "namespace N\n{\n  class B\n  {\n    int[] T => new int[32]\n    {\n            1, 2\n    };\n    int[,] U => new int[2, 2]\n    {\n            { 1, 2 }, { 3, 4 }\n    };\n    void M()\n    {\n      var a = new int[3]\n      {\n                1, 2, 3\n      };\n      F(new byte[n]\n          {\n                    1, 2\n          });\n      var b = new int[3][]\n              {\n                        null, null, null\n              };\n    }\n  }\n}\n", &options);
}

#[test]
fn frozen_initializer_brace_takes_an_outer_lambda_shift_first() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): the `}` of a frozen initializer and
    // the `{` of an object creation's initializer are not anchored; the last pass shifts them with
    // the first relative block around them whose base moved, in start order: a lambda body whose
    // `{` its anchor moved comes before the initializer's own block, relative to the line of
    // `new` (which moved by the statement's smaller anchor-phase delta). An array initializer's
    // `{` is anchored and keeps that delta.
    let mut options = test_options();
    options.indent_size = 2;
    options.indent_braces = true;
    assert_ws("namespace N\n{\n    class C\n    {\n        public async Task A()\n        {\n            await this.A(async() => {\n                RunnableGraph.FromGraph(GraphDsl.Create(b =>\n                {\n                    var source =\n                        Source.From(new[]\n                        {\n                            new K(1, \"a\"),\n                            new K(3, \"c\")\n                        });\n                    var s2 =\n                        Source.From(new int[]\n                        {\n                            1,\n                            3\n                        });\n                    var s3 =\n                        Source.From(new List<int>\n                        {\n                            1,\n                            3\n                        });\n                    var s4 = Source.From(new[]\n                        {\n                            1,\n                            3\n                        });\n                    F(new[]\n                    {\n                        1,\n                    });\n                    return 1;\n                }));\n            });\n        }\n    }\n}\n", "namespace N\n  {\n  class C\n    {\n    public async Task A()\n      {\n      await this.A(async () =>\n      {\n        RunnableGraph.FromGraph(GraphDsl.Create(b =>\n        {\n          var source =\n                      Source.From(new[]\n                      {\n                            new K(1, \"a\"),\n                            new K(3, \"c\")\n                });\n          var s2 =\n                      Source.From(new int[]\n                      {\n                            1,\n                            3\n                });\n          var s3 =\n                      Source.From(new List<int>\n                {\n                            1,\n                            3\n                });\n          var s4 = Source.From(new[]\n                      {\n                            1,\n                            3\n                });\n          F(new[]\n                  {\n                        1,\n            });\n          return 1;\n        }));\n      });\n      }\n    }\n  }\n", &options);
}

#[test]
fn switch_arm_continuation_in_a_lambda_body_switch_moves_by_the_arm_phase_delta() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): the `{` of a switch expression that
    // is a lambda's body is anchored when it already started a line, and the arms and `}` are an
    // alignment block relative to it: the last pass shifts them by the `{`'s anchor delta. An
    // arm's continuation moves with the arm's anchor by the arm's first-pass delta and is not
    // moved again. dotnet is not idempotent there.
    let mut options = test_options();
    options.indent_size = 2;
    options.indent_braces = true;
    assert_ws_twice("namespace N\n{\n    public class P\n    {\n        private static readonly M R = r => r switch\n        {\n            \"String\" => (\n                ToolTip: T.R,\n                ListItemText: \"String\"),\n            \"L\" => list.Select(x =>\n                {\n                    return x;\n                }),\n            \"N\" => new O\n            {\n                A = 1,\n            },\n            \"Q\" => r switch\n            {\n                1 => F(1,\n                    2),\n                _ => 0\n            },\n            _ => G(\n                1)\n        };\n\n        void M()\n        {\n            F(a => a switch\n            {\n                1 => F(1,\n                    2),\n                _ => (\n                    T: 1,\n                    U: 2)\n            });\n        }\n    }\n}\n", "namespace N\n  {\n  public class P\n    {\n    private static readonly M R = r => r switch\n    {\n      \"String\" => (\n              ToolTip: T.R,\n              ListItemText: \"String\"),\n      \"L\" => list.Select(x =>\n              {\n              return x;\n            }),\n      \"N\" => new O\n        {\n        A = 1,\n        },\n      \"Q\" => r switch\n        {\n          1 => F(1,\n                  2),\n          _ => 0\n          },\n      _ => G(\n              1)\n      };\n\n    void M()\n      {\n      F(a => a switch\n      {\n        1 => F(1,\n                  2),\n        _ => (\n                  T: 1,\n                  U: 2)\n        });\n      }\n    }\n  }\n", "namespace N\n  {\n  public class P\n    {\n    private static readonly M R = r => r switch\n    {\n      \"String\" => (\n              ToolTip: T.R,\n              ListItemText: \"String\"),\n      \"L\" => list.Select(x =>\n              {\n                return x;\n              }),\n      \"N\" => new O\n        {\n        A = 1,\n        },\n      \"Q\" => r switch\n        {\n          1 => F(1,\n                  2),\n          _ => 0\n          },\n      _ => G(\n              1)\n      };\n\n    void M()\n      {\n      F(a => a switch\n      {\n        1 => F(1,\n                  2),\n        _ => (\n                  T: 1,\n                  U: 2)\n        });\n      }\n    }\n  }\n", &options);
}

#[test]
fn frozen_initializer_after_member_attributes_stays() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): the member's line after its
    // attribute lists gets a line operation (`TokenBasedFormattingRule`), so it is no continuation
    // of the declaration that starts at `[`: the braces of a frozen initializer on it are not
    // moved with it, as without attributes.
    let mut options = test_options();
    options.indent_size = 2;
    options.indent_braces = true;
    assert_ws("namespace N\n{\n    public class P\n    {\n        [JsonIgnore]\n        public O<B> S { get; set; } = new()\n        {\n            new A(\"{c}\", 1),\n            new B(\"{a}\", 2)\n        };\n\n        [A]\n        public static int[] U = new[]\n        {\n            1,\n        };\n\n        [A]\n        public static List<int> V = new List<int>\n        {\n            1,\n        };\n\n        [A]\n        [B]\n        public static int[] W = new int[]\n        {\n            1,\n        };\n\n        public int X\n        {\n            [A]\n            get => new List<int>\n            {\n                1,\n            }.Count;\n        }\n    }\n}\n", "namespace N\n  {\n  public class P\n    {\n    [JsonIgnore]\n    public O<B> S { get; set; } = new()\n        {\n            new A(\"{c}\", 1),\n            new B(\"{a}\", 2)\n        };\n\n    [A]\n    public static int[] U = new[]\n    {\n            1,\n        };\n\n    [A]\n    public static List<int> V = new List<int>\n        {\n            1,\n        };\n\n    [A]\n    [B]\n    public static int[] W = new int[]\n    {\n            1,\n    };\n\n    public int X\n      {\n      [A]\n      get => new List<int>\n            {\n                1,\n            }.Count;\n      }\n    }\n  }\n", &options);
}

#[test]
fn continued_switch_expression_brace_starts_from_its_base_line_original_place() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): the `{` of a switch expression on a
    // continuation line gets its line operation in the first pass, relative to the first token
    // of the line where the switch starts, which its anchor has not moved yet; in a lambda body
    // the last pass then shifts it (and its arms) with the body, before the switch's own block.
    // dotnet is not idempotent there.
    let mut options = test_options();
    options.indent_size = 2;
    options.indent_braces = true;
    assert_ws_twice("namespace N;\n\nclass C\n{\n    public static D Capture() => S.Run(async () =>\n    {\n        foreach (DataFormat format in transfer.Formats)\n        {\n            string name = format == D.Text ? C.U :\n                format == D.File ? C.F : format.Identifier switch\n                {\n                    \"CF_DIB\" => C.Dib,\n                    _ => format.Identifier\n                };\n            var x = a\n                .B(c switch\n                {\n                    1 => 2,\n                });\n            var y = a switch\n            {\n                1 => 2,\n            };\n            var z =\n                a switch\n                {\n                    1 => b switch\n                    {\n                        2 => 3,\n                    },\n                };\n        }\n    });\n}\n", "namespace N;\n\nclass C\n  {\n  public static D Capture() => S.Run(async () =>\n  {\n    foreach (DataFormat format in transfer.Formats)\n      {\n      string name = format == D.Text ? C.U :\n            format == D.File ? C.F : format.Identifier switch\n                {\n                  \"CF_DIB\" => C.Dib,\n                  _ => format.Identifier\n                  };\n      var x = a\n            .B(c switch\n                {\n                  1 => 2,\n                  });\n      var y = a switch\n        {\n          1 => 2,\n          };\n      var z =\n            a switch\n                {\n                  1 => b switch\n                    {\n                      2 => 3,\n                      },\n                  };\n      }\n  });\n  }\n", "namespace N;\n\nclass C\n  {\n  public static D Capture() => S.Run(async () =>\n  {\n    foreach (DataFormat format in transfer.Formats)\n      {\n      string name = format == D.Text ? C.U :\n            format == D.File ? C.F : format.Identifier switch\n              {\n                \"CF_DIB\" => C.Dib,\n                _ => format.Identifier\n                };\n      var x = a\n            .B(c switch\n              {\n                1 => 2,\n                });\n      var y = a switch\n        {\n          1 => 2,\n          };\n      var z =\n            a switch\n              {\n                1 => b switch\n                  {\n                    2 => 3,\n                    },\n                };\n      }\n  });\n  }\n", &options);
}

#[test]
fn interpolation_hole_line_moves_by_its_anchor_phase_delta() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): a line starting inside an
    // interpolation hole has no line operation and moves with its anchor (the statement) by the
    // delta that line has in the anchor phase; in a lambda body the last pass shifts the
    // statement afterwards, but not this line, already moved.
    // dotnet is not idempotent there.
    let mut options = test_options();
    options.indent_size = 2;
    options.indent_braces = true;
    assert_ws_twice("namespace N\n{\n    class C\n    {\n        void M()\n        {\n            MsgAdapter = Context.ActorOf(act =>\n            {\n                act.ReceiveAny((_, ctx) =>\n                {\n                    var errorMessage =\n                        $\"Message was [{_.GetType()\n                            .Name}]\";\n                    var e2 = $\"Message was [{_.GetType()\n                        .Name}] and {F(1,\n                            2)}\";\n                    G($\"a {b\n                        .C} d\");\n                });\n            });\n            var e3 = $\"Message was [{_.GetType()\n                .Name}]\";\n        }\n    }\n}\n", "namespace N\n  {\n  class C\n    {\n    void M()\n      {\n      MsgAdapter = Context.ActorOf(act =>\n      {\n        act.ReceiveAny((_, ctx) =>\n              {\n            var errorMessage =\n                      $\"Message was [{_.GetType()\n                          .Name}]\";\n            var e2 = $\"Message was [{_.GetType()\n                      .Name}] and {F(1,\n                          2)}\";\n            G($\"a {b\n                      .C} d\");\n          });\n      });\n      var e3 = $\"Message was [{_.GetType()\n          .Name}]\";\n      }\n    }\n  }\n", "namespace N\n  {\n  class C\n    {\n    void M()\n      {\n      MsgAdapter = Context.ActorOf(act =>\n      {\n        act.ReceiveAny((_, ctx) =>\n              {\n                var errorMessage =\n                          $\"Message was [{_.GetType()\n                              .Name}]\";\n                var e2 = $\"Message was [{_.GetType()\n                          .Name}] and {F(1,\n                              2)}\";\n                G($\"a {b\n                          .C} d\");\n              });\n      });\n      var e3 = $\"Message was [{_.GetType()\n          .Name}]\";\n      }\n    }\n  }\n", &options);
}

#[test]
fn frozen_initializer_in_an_interpolation_hole_keeps_its_lines() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): a line starting inside a multi-line
    // array or collection initializer in an interpolation hole is suppressed
    // (`SuppressFormattingRule`) and keeps its place; one in an object initializer, or in a call's
    // arguments, moves with its anchor like other hole lines.
    let mut options = test_options();
    options.indent_size = 2;
    assert_ws("class C\n{\n        private static string E(int position) => position > O\n            ? $\"{position}|{I[position - O - 1]}\"\n            : $\"{position}|{new[] { \"\", \"open\",\n                \"before-completion\", \"before-close\" }[position]}\";\n        void M()\n        {\n                var s = $\"{position}|{new[] { \"\", \"open\",\n                    \"before-completion\", \"before-close\" }[position]}\";\n                var t = $\"{position}|{F(1,\n                    2)}\";\n                var u = $\"{new List<int> { 1,\n                    2 }.Count}\";\n                var v = $\"{new X { A = 1,\n                    B = 2 }.A}\";\n                var w = $\"{new int[2] { 1,\n                    2 }.Length}\";\n        }\n}\n", "class C\n{\n  private static string E(int position) => position > O\n      ? $\"{position}|{I[position - O - 1]}\"\n      : $\"{position}|{new[] { \"\", \"open\",\n                \"before-completion\", \"before-close\" }[position]}\";\n  void M()\n  {\n    var s = $\"{position}|{new[] { \"\", \"open\",\n                    \"before-completion\", \"before-close\" }[position]}\";\n    var t = $\"{position}|{F(1,\n        2)}\";\n    var u = $\"{new List<int> { 1,\n                    2 }.Count}\";\n    var v = $\"{new X\n    {\n      A = 1,\n      B = 2\n    }.A}\";\n    var w = $\"{new int[2] { 1,\n                    2 }.Length}\";\n  }\n}\n", &options);
}

#[test]
fn trivia_before_a_moved_frozen_close_brace_is_reformatted() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): the pair before the `}` of a frozen
    // array or collection initializer is not spacing-suppressed (it touches the edge of the
    // suppressed span), so when the `}` moves Roslyn rewrites the trivia before it: comments and
    // regions go to the base indentation of their position (the contents' level; an `#endregion`
    // to its `#region`'s), other directives and a bad `#endregion` to column 0. When the `}`
    // stays, the trivia stays too.
    let mut options = test_options();
    options.indent_size = 2;
    options.indent_braces = true;
    options.preprocessor_symbols = Some(Vec::new());
    assert_ws("namespace N\n{\n    class C\n    {\n        private static readonly T[] s = new T[]\n        {\n            #region A\n            /* x */ T.K,\n            #endregion A\n\n            #region B\n            /* y */ T.K,\n\n            #endregion B\n        };\n        private static readonly T[] s2 = new T[]\n        {\n            T.K,\n            // c\n        };\n        void M()\n        {\n            var a = new int[]\n            {\n                1,\n                #endregion\n            };\n        }\n    }\n}\n", "namespace N\n  {\n  class C\n    {\n    private static readonly T[] s = new T[]\n    {\n            #region A\n            /* x */ T.K,\n            #endregion A\n\n            #region B\n            /* y */ T.K,\n\n      #endregion B\n    };\n    private static readonly T[] s2 = new T[]\n    {\n            T.K,\n      // c\n    };\n    void M()\n      {\n      var a = new int[]\n      {\n                1,\n#endregion\n      };\n      }\n    }\n  }\n", &options);
}

#[test]
fn comments_before_statements_in_shifted_lambda_bodies_go_to_the_final_base_indentation() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401). A comment group before a token
    // with a new-line operation (a statement, a switch section or the `}` of a block) is placed
    // at `GetBaseIndentation` of its position once every phase is done: from the indentation
    // tree over the final token columns. In a lambda body that the last pass shifts, the
    // statements were placed before that shift and moved with their base token, so the
    // comments of nested blocks end up apart from them. (dotnet is not idempotent here.)
    let mut options = test_options();
    options.indent_size = 2;
    options.indent_braces = true;
    options.indent_case_contents = false;
    options.indent_switch_labels = false;
    assert_ws_twice(
        "class C\n{\n    void M()\n    {\n        RunOn(() =>\n        {\n            Within(T, () =>\n            {\n                AwaitAssert(() =>\n                {\n                    //var region = _region.Value;\n                    var probe = CreateTestProbe();\n                    // second\n                    foreach (var kv in originalLocations)\n                    {\n                        var id = kv.Key;\n                        // third\n                        if (a)\n                        {\n                            var newRef = 1;\n                            // have to log before we assert\n                            Sys.Log.Debug();\n                        }\n                    }\n                });\n            });\n        }, remainingRoles);\n    }\n}\n",
        "class C\n  {\n  void M()\n    {\n    RunOn(() =>\n    {\n      Within(T, () =>\n          {\n          AwaitAssert(() =>\n              {\n                //var region = _region.Value;\n              var probe = CreateTestProbe();\n                // second\n              foreach (var kv in originalLocations)\n                {\n                var id = kv.Key;\n                  // third\n                if (a)\n                  {\n                  var newRef = 1;\n                    // have to log before we assert\n                  Sys.Log.Debug();\n                  }\n                }\n            });\n        });\n    }, remainingRoles);\n    }\n  }\n",
        "class C\n  {\n  void M()\n    {\n    RunOn(() =>\n    {\n      Within(T, () =>\n          {\n            AwaitAssert(() =>\n                {\n                  //var region = _region.Value;\n                  var probe = CreateTestProbe();\n                  // second\n                  foreach (var kv in originalLocations)\n                    {\n                    var id = kv.Key;\n                    // third\n                    if (a)\n                      {\n                      var newRef = 1;\n                      // have to log before we assert\n                      Sys.Log.Debug();\n                      }\n                    }\n                });\n          });\n    }, remainingRoles);\n    }\n  }\n",
        &options,
    );
    assert_ws_twice(
        "class C\n{\n    void M()\n    {\n        var x = new Options\n        {\n            OnHedging = args =>\n            {\n                // first in lambda\n                var callback = args.Callback;\n                return async () =>\n                {\n                    try\n                    {\n                        // in try of nested\n                        var response = await Call();\n                        return response;\n                    }\n                    catch (Exception e)\n                    {\n                        // in catch of nested\n                        return null;\n                    }\n                    // before close of nested\n                };\n            },\n        };\n        Foo(a => {\n            // knr lambda\n            if (a)\n            {\n                // inside if\n                Bar();\n            }\n            else if (b)\n            {\n                // inside else if\n                Baz();\n            }\n            // before close\n        });\n        Task.Run(async () =>\n        {\n            while (true)\n            {\n                // in while\n                await Task.Delay(1);\n            }\n        }).ContinueWith(t =>\n        {\n            using (var s = Open())\n            {\n                // in using\n                s.Dispose();\n            }\n        });\n    }\n}\n",
        "class C\n  {\n  void M()\n    {\n    var x = new Options\n      {\n      OnHedging = args =>\n      {\n        // first in lambda\n        var callback = args.Callback;\n        return async () =>\n              {\n            try\n              {\n                  // in try of nested\n              var response = await Call();\n              return response;\n              }\n            catch (Exception e)\n              {\n                  // in catch of nested\n              return null;\n              }\n                // before close of nested\n          };\n      },\n      };\n    Foo(a =>\n    {\n      // knr lambda\n      if (a)\n        {\n        // inside if\n        Bar();\n        }\n      else if (b)\n        {\n        // inside else if\n        Baz();\n        }\n      // before close\n    });\n    Task.Run(async () =>\n    {\n      while (true)\n        {\n        // in while\n        await Task.Delay(1);\n        }\n    }).ContinueWith(t =>\n    {\n      using (var s = Open())\n        {\n        // in using\n        s.Dispose();\n        }\n    });\n    }\n  }\n",
        "class C\n  {\n  void M()\n    {\n    var x = new Options\n      {\n      OnHedging = args =>\n      {\n        // first in lambda\n        var callback = args.Callback;\n        return async () =>\n              {\n                try\n                  {\n                  // in try of nested\n                  var response = await Call();\n                  return response;\n                  }\n                catch (Exception e)\n                  {\n                  // in catch of nested\n                  return null;\n                  }\n                // before close of nested\n              };\n      },\n      };\n    Foo(a =>\n    {\n      // knr lambda\n      if (a)\n        {\n        // inside if\n        Bar();\n        }\n      else if (b)\n        {\n        // inside else if\n        Baz();\n        }\n      // before close\n    });\n    Task.Run(async () =>\n    {\n      while (true)\n        {\n        // in while\n        await Task.Delay(1);\n        }\n    }).ContinueWith(t =>\n    {\n      using (var s = Open())\n        {\n        // in using\n        s.Dispose();\n        }\n    });\n    }\n  }\n",
        &options,
    );
    let mut options = test_options();
    options.indent_size = 2;
    assert_ws_twice(
        "class C\n{\n    void M()\n    {\n        Receive<Unsubscribe>(unsubscribe =>\n        {\n            Run(() =>\n            {\n                var child = Context.Child(encodedTopic);\n                if (!child.IsNobody())\n                    child.Forward(unsubscribe);\n                else\n                {\n                    // no such topic here\n                    _cache.TryRemoveTopic(unsubscribe.Topic);\n                    // before close\n                }\n                // after if\n                // second line\n\n                // after blank\n                switch (x)\n                {\n                    // before case\n                    case 1:\n                        // in section\n                        Foo();\n                        break;\n                    default:\n                        {\n                            // block in section\n                            Bar();\n                        }\n                        break;\n                }\n                try\n                {\n                    // in try\n                    Foo();\n                }\n                catch (AggregateException ex)\n                {\n                    // in catch\n                    tcs.SetException(ex.Flatten());\n                }\n                finally\n                {\n                    /* block comment */\n                    Done();\n                }\n                for (int i = 3; i <= 9; i++)\n                {\n                    //each message\n                    actor.Tell(\"hit\");\n                }\n                Foo(); // trailing\n                       // aligned under trailing\n                Bar();\n            });\n        });\n    }\n}\n",
        "class C\n{\n  void M()\n  {\n    Receive<Unsubscribe>(unsubscribe =>\n    {\n      Run(() =>\n          {\n          var child = Context.Child(encodedTopic);\n          if (!child.IsNobody())\n            child.Forward(unsubscribe);\n          else\n          {\n              // no such topic here\n            _cache.TryRemoveTopic(unsubscribe.Topic);\n              // before close\n          }\n            // after if\n            // second line\n\n            // after blank\n          switch (x)\n          {\n              // before case\n            case 1:\n                // in section\n              Foo();\n              break;\n            default:\n              {\n                  // block in section\n                Bar();\n              }\n              break;\n          }\n          try\n          {\n              // in try\n            Foo();\n          }\n          catch (AggregateException ex)\n          {\n              // in catch\n            tcs.SetException(ex.Flatten());\n          }\n          finally\n          {\n              /* block comment */\n            Done();\n          }\n          for (int i = 3; i <= 9; i++)\n          {\n              //each message\n            actor.Tell(\"hit\");\n          }\n          Foo(); // trailing\n                 // aligned under trailing\n          Bar();\n        });\n    });\n  }\n}\n",
        "class C\n{\n  void M()\n  {\n    Receive<Unsubscribe>(unsubscribe =>\n    {\n      Run(() =>\n          {\n            var child = Context.Child(encodedTopic);\n            if (!child.IsNobody())\n              child.Forward(unsubscribe);\n            else\n            {\n              // no such topic here\n              _cache.TryRemoveTopic(unsubscribe.Topic);\n              // before close\n            }\n            // after if\n            // second line\n\n            // after blank\n            switch (x)\n            {\n              // before case\n              case 1:\n                // in section\n                Foo();\n                break;\n              default:\n                {\n                  // block in section\n                  Bar();\n                }\n                break;\n            }\n            try\n            {\n              // in try\n              Foo();\n            }\n            catch (AggregateException ex)\n            {\n              // in catch\n              tcs.SetException(ex.Flatten());\n            }\n            finally\n            {\n              /* block comment */\n              Done();\n            }\n            for (int i = 3; i <= 9; i++)\n            {\n              //each message\n              actor.Tell(\"hit\");\n            }\n            Foo(); // trailing\n                   // aligned under trailing\n            Bar();\n          });\n    });\n  }\n}\n",
        &options,
    );
}

#[test]
fn a_comment_at_its_statements_column_moves_with_the_statements_anchor_phase_delta() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401). An argument line that starts
    // with a block comment at the column of its statement moves when the anchors apply, by the
    // statement's delta then; the last pass, which shifts the enclosing lambda body, does not
    // move it again.
    let mut options = test_options();
    options.indent_size = 2;
    assert_ws(
        "class C\n{\n    void M()\n    {\n        Run(() =>\n        {\n            for (int i = 0; i < clauseCount; i++)\n            {\n                if (constValue is ScriptBlock)\n                {\n                    var call = Expression.Call(Expression.Constant(constValue),\n                                                CachedReflectionInfo.ScriptBlock_DoInvokeReturnAsIs,\n                    /*useLocalScope=*/         ExpressionCache.Constant(true),\n                    /*args=*/                  ExpressionCache.NullObjectArray);\n                    var x = Foo(a,\n                        /*b=*/ b,\n                        // line comment\n                        c);\n                }\n            }\n        });\n    }\n}\n",
        "class C\n{\n  void M()\n  {\n    Run(() =>\n    {\n      for (int i = 0; i < clauseCount; i++)\n      {\n        if (constValue is ScriptBlock)\n        {\n          var call = Expression.Call(Expression.Constant(constValue),\n                                          CachedReflectionInfo.ScriptBlock_DoInvokeReturnAsIs,\n              /*useLocalScope=*/         ExpressionCache.Constant(true),\n              /*args=*/                  ExpressionCache.NullObjectArray);\n          var x = Foo(a,\n                  /*b=*/ b,\n                  // line comment\n                  c);\n        }\n      }\n    });\n  }\n}\n",
        &options,
    );
}

#[test]
fn a_comment_below_a_trailing_comment_follows_it_on_a_tab_indented_line_after_a_joined_else() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401). Joining `}` and `else` shifts
    // the embedded statements of the `else if` (spaces before their tabs); the trailing
    // comment's column is measured from the line's indentation, so that the comment below it
    // follows it.
    let mut options = test_options();
    options.new_line_before_else = false;
    assert_ws(
        "class C\n{\n\tvoid M()\n\t{\n\t\twhile (current != null)\n\t\t{\n\t\t\tif (a)\n\t\t\t{\n\t\t\t\tx = 1;\n\t\t\t}\n\t\t\telse if (b)\n\t\t\t\t(c, d) = F(e, f);\n\t\t\telse if (b)\n\t\t\t\t(c, d) = F(e, f); // single-boundary form -> start\n\t\t\t// IAndExpected.And and IBoundaryExpected.Between are markers.\n\n\t\t\tframeSeen = true;\n\t\t}\n\t}\n}\n",
        "class C\n{\n    void M()\n    {\n        while (current != null)\n        {\n            if (a)\n            {\n                x = 1;\n            } else if (b)\n                (c, d) = F(e, f);\n            else if (b)\n                (c, d) = F(e, f); // single-boundary form -> start\n                                  // IAndExpected.And and IBoundaryExpected.Between are markers.\n\n            frameSeen = true;\n        }\n    }\n}\n",
        &options,
    );
}

#[test]
fn an_attributed_parameter_across_a_pragma_or_region_is_left_alone() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401). `#pragma`, `#nullable` and
    // `#region` inside a parameter whose attributes span several lines do not stop its
    // suppress operation: its lines and comments keep their text, even with tabs.
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    assert_ws(
        "public class C\n{\n    [KernelFunction(\"ConfigureEmailAddress\")]\n    public async Task<string> CollectEmailAsync(\n        [Description(\"The email address provided by the user\")]\n        // ReSharper disable once InconsistentNaming\n#pragma warning disable CA1707 // Identifiers should not contain underscores\n          string email_address,\n#pragma warning restore CA1707 // Identifiers should not contain underscores\n        KernelArguments arguments)\n    {\n        return \"\";\n    }\n\n    public void M2(\n            [Description(\"x\")]\n    #nullable enable\n            string? a,\n        [Foo]\n#region R\n        int b)\n#endregion\n    {\n    }\n}\n",
        "public class C\n{\n\t[KernelFunction(\"ConfigureEmailAddress\")]\n\tpublic async Task<string> CollectEmailAsync(\n\t\t[Description(\"The email address provided by the user\")]\n        // ReSharper disable once InconsistentNaming\n#pragma warning disable CA1707 // Identifiers should not contain underscores\n          string email_address,\n#pragma warning restore CA1707 // Identifiers should not contain underscores\n\t\tKernelArguments arguments)\n\t{\n\t\treturn \"\";\n\t}\n\n\tpublic void M2(\n\t\t\t[Description(\"x\")]\n    #nullable enable\n            string? a,\n\t\t[Foo]\n#region R\n        int b)\n\t#endregion\n\t{\n\t}\n}\n",
        &options,
    );
}

#[test]
fn comments_before_clause_keywords_and_in_other_blocks_of_a_shifted_lambda_body() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401), twice because it is not
    // idempotent. `else`, `catch` and `finally` after a `}` get a new-line operation from
    // their `csharp_new_line_before_*` option: a comment before them goes to the base
    // indentation of its position, even when it sits at the column of its `if` or `try`
    // (which a continuation token's comment would follow). So do the comments in `do`,
    // `lock`, local function and switch section blocks, and after labels.
    let mut options = test_options();
    options.indent_size = 2;
    assert_ws_twice(
        "class C\n{\n    void M()\n    {\n        Run(() =>\n        {\n            Inner(() =>\n            {\n                if (a)\n                {\n                    Foo();\n                    // before close brace\n\n                }\n                // before else\n                else\n                {\n                    Bar();\n                }\n                try\n                {\n                    Foo();\n                }\n                // before catch\n                catch\n                {\n                }\n                do\n                {\n                    // in do\n                    x++;\n                } while (x < 3);\n                lock (o)\n                {\n                    // in lock\n                    Foo();\n                }\n                void Local()\n                {\n                    // in local function\n                    Foo();\n                }\n                /* multi\n                   line */\n                Foo();\n                label:\n                // after label\n                Foo();\n                switch (x)\n                {\n                    case 1:\n                    case 2:\n                        // after two labels\n                        break;\n                    case 3:\n                        {\n                            // block section\n                            break;\n                        }\n                }\n            });\n        });\n    }\n}\n",
        "class C\n{\n  void M()\n  {\n    Run(() =>\n    {\n      Inner(() =>\n          {\n          if (a)\n          {\n            Foo();\n              // before close brace\n\n          }\n            // before else\n          else\n          {\n            Bar();\n          }\n          try\n          {\n            Foo();\n          }\n            // before catch\n          catch\n          {\n          }\n          do\n          {\n              // in do\n            x++;\n          } while (x < 3);\n          lock (o)\n          {\n              // in lock\n            Foo();\n          }\n          void Local()\n          {\n              // in local function\n            Foo();\n          }\n            /* multi\n               line */\n          Foo();\n        label:\n            // after label\n          Foo();\n          switch (x)\n          {\n            case 1:\n            case 2:\n                // after two labels\n              break;\n            case 3:\n              {\n                  // block section\n                break;\n              }\n          }\n        });\n    });\n  }\n}\n",
        "class C\n{\n  void M()\n  {\n    Run(() =>\n    {\n      Inner(() =>\n          {\n            if (a)\n            {\n              Foo();\n              // before close brace\n\n            }\n            // before else\n            else\n            {\n              Bar();\n            }\n            try\n            {\n              Foo();\n            }\n            // before catch\n            catch\n            {\n            }\n            do\n            {\n              // in do\n              x++;\n            } while (x < 3);\n            lock (o)\n            {\n              // in lock\n              Foo();\n            }\n            void Local()\n            {\n              // in local function\n              Foo();\n            }\n            /* multi\n               line */\n            Foo();\n          label:\n            // after label\n            Foo();\n            switch (x)\n            {\n              case 1:\n              case 2:\n                // after two labels\n                break;\n              case 3:\n                {\n                  // block section\n                  break;\n                }\n            }\n          });\n    });\n  }\n}\n",
        &options,
    );
}

#[test]
fn a_comment_between_a_switch_label_and_its_section_block_follows_the_brace_option() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401). A statement after a switch
    // label's `:` gets a new-line operation, so a comment before it goes to its base
    // indentation; a section's block `{` only gets one from
    // `csharp_new_line_before_open_brace`. Without it, the comment takes the `{`'s column.
    let mut options = test_options();
    options.indent_size = 2;
    options.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    assert_ws(
        "class C\n{\n    void M()\n    {\n        switch (c)\n        {\n            case 1:\n            case 2:\n            // between label and block\n            //case 3:\n            {\n                Go();\n                break;\n            }\n            case 4:\n                // before statement\n                Go();\n                break;\n        }\n        Run(() =>\n        {\n            switch (c)\n            {\n                case 1:\n                // in lambda between label and block\n                {\n                    Go();\n                    break;\n                }\n            }\n        });\n    }\n}\n",
        "class C {\n  void M() {\n    switch (c) {\n      case 1:\n      case 2:\n      // between label and block\n      //case 3:\n      {\n          Go();\n          break;\n        }\n      case 4:\n        // before statement\n        Go();\n        break;\n    }\n    Run(() => {\n      switch (c) {\n        case 1:\n        // in lambda between label and block\n        {\n            Go();\n            break;\n          }\n      }\n    });\n  }\n}\n",
        &options,
    );
    let mut options = test_options();
    options.indent_size = 2;
    assert_ws(
        "class C\n{\n    void M()\n    {\n        switch (c)\n        {\n            case 1:\n            case 2:\n            // between label and block\n            //case 3:\n            {\n                Go();\n                break;\n            }\n            case 4:\n                // before statement\n                Go();\n                break;\n        }\n        Run(() =>\n        {\n            switch (c)\n            {\n                case 1:\n                // in lambda between label and block\n                {\n                    Go();\n                    break;\n                }\n            }\n        });\n    }\n}\n",
        "class C\n{\n  void M()\n  {\n    switch (c)\n    {\n      case 1:\n      case 2:\n        // between label and block\n        //case 3:\n        {\n          Go();\n          break;\n        }\n      case 4:\n        // before statement\n        Go();\n        break;\n    }\n    Run(() =>\n    {\n      switch (c)\n      {\n        case 1:\n          // in lambda between label and block\n          {\n            Go();\n            break;\n          }\n      }\n    });\n  }\n}\n",
        &options,
    );
}

#[test]
fn line_breaks_inside_string_literals_do_not_make_an_initializer_multi_line() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): Roslyn decides whether an
    // initializer is on several lines (`AddSuppressAllOperationIfOnMultipleLine`,
    // `AddSuppressWrappingIfOnSingleLineOperation`) with `TwoTokensOriginallyOnSameLine`,
    // which only looks at the trivia between tokens: a multi-line verbatim or raw string
    // inside leaves the initializer one-line, so it is spaced and not wrapped.
    let options = test_options();
    assert_ws("class C\n{\n    void M()\n    {\n        F(new[] { A,B, G(@\"\n  x\n\") });\n        F(new() { A = G(\"\"\"\n            y\n            \"\"\") });\n        var y = new { A = 1,B = @\"\nx\"  };\n        int[] w = { 1,2,F(@\"\n\") };\n    }\n}\n", "class C\n{\n    void M()\n    {\n        F(new[] { A, B, G(@\"\n  x\n\") });\n        F(new() { A = G(\"\"\"\n            y\n            \"\"\") });\n        var y = new { A = 1, B = @\"\nx\" };\n        int[] w = { 1, 2, F(@\"\n\") };\n    }\n}\n", &options);
}

#[test]
fn switch_on_a_tuple_takes_the_control_flow_keyword_space_option() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): `switch (a, b)` has no
    // parentheses of its own (the `(` is the tuple's), and SpacingFormattingRule's rule for
    // a control flow keyword before `(` does not check the parent.
    let mut options = test_options();
    options.space_after_keywords_in_control_flow_statements = false;
    assert_ws("class C\n{\n    void M()\n    {\n        switch (a, b)\n        {\n            default: break;\n        }\n        switch ((a, b)) { default: break; }\n        if ((a, b) == (1, 2)) { }\n    }\n}\n", "class C\n{\n    void M()\n    {\n        switch(a, b)\n        {\n            default: break;\n        }\n        switch((a, b)) { default: break; }\n        if((a, b) == (1, 2)) { }\n    }\n}\n", &options);
}

#[test]
fn interpolation_holes_keep_only_edge_gaps_holding_a_comment() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): a hole is formatted even when
    // it holds `//` or `/*` in a string literal or a comment between its tokens; the gap
    // after `{` or before the hole's end is removed unless it holds a comment, which Roslyn
    // leaves as written (with the line break that ends a `//` comment).
    let options = test_options();
    assert_ws("class C\n{\n    void M()\n    {\n        var a = $\"{( !x.A ? \" // b\" : null )}\";\n        var b = $\"{F( \"/* x */\" ,1 )}\";\n        var c = $\"{F( 1 /* c */ ,2 )}\";\n        var d = $\"{ /* c */x+1 }\";\n        var e = $@\"{x+1 // c\n}\";\n        var f = $@\"{ // c\n            x+1}\";\n        var g = $\"{x+1/* c */,5}\";\n        var h = $@\"{\n            // c\n            F( 1 ,2 )\n        }\";\n    }\n}\n", "class C\n{\n    void M()\n    {\n        var a = $\"{(!x.A ? \" // b\" : null)}\";\n        var b = $\"{F(\"/* x */\", 1)}\";\n        var c = $\"{F(1 /* c */ , 2)}\";\n        var d = $\"{ /* c */x + 1}\";\n        var e = $@\"{x + 1 // c\n}\";\n        var f = $@\"{ // c\n            x + 1}\";\n        var g = $\"{x + 1/* c */,5}\";\n        var h = $@\"{\n            // c\n            F(1, 2)}\";\n    }\n}\n", &options);
}

#[test]
fn multi_line_parameter_attributes_with_directives_are_suppressed_when_symbols_are_known() {
    // Checked with `dotnet format whitespace --folder` (SDK 10.0.401, no symbols): the
    // parameter's suppress operation spans from its first attribute's `[` to its last token
    // whatever directives lie inside (a `#pragma`, a disabled branch in the arguments, or an
    // `#else` branch holding the attribute); with the symbols known, csfmt's tree matches.
    let mut options = test_options();
    options.preprocessor_symbols = Some(Vec::new());
    assert_ws("class C\n{\n    void M1([A(\n#if X\n        1 ,2\n#endif\n            )] int x , int y ) { }\n    void M2([A( 1 ,2 )]\n#pragma warning disable CA1\n        int x , int y ) { }\n    void M3(\n#if X\n        [A( 1 ,2 )]\n#else\n        [B( 1 ,2 )]\n#endif\n        int x , int y ) { }\n}\n", "class C\n{\n    void M1([A(\n#if X\n        1 ,2\n#endif\n            )] int x, int y)\n    { }\n    void M2([A( 1 ,2 )]\n#pragma warning disable CA1\n        int x, int y)\n    { }\n    void M3(\n#if X\n        [A( 1 ,2 )]\n#else\n        [B( 1 ,2 )]\n#endif\n        int x, int y)\n    { }\n}\n", &options);
}

#[test]
fn var_deconstruction_paren_joins_the_line_of_var() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): SpacingFormattingRule gives the
    // `(` of a deconstruction declaration's designation after `var`
    // (`IsOpenParenInVarDeconstructionDeclaration`) one space with `ForceSpaces`, which joins
    // the lines (not across a comment); a `var (e, f)` pattern has no such rule.
    let options = test_options();
    assert_ws("class C\n{\n    void M()\n    {\n        var\n            (a, b) = F();\n        if (o is var\n            (e, f)) { }\n        foreach (var\n            (g, h) in x) { }\n        var // c\n            (m, n) = F();\n        var\n            (o, (p, q)) = F();\n    }\n}\n", "class C\n{\n    void M()\n    {\n        var (a, b) = F();\n        if (o is var\n            (e, f)) { }\n        foreach (var (g, h) in x) { }\n        var // c\n            (m, n) = F();\n        var (o, (p, q)) = F();\n    }\n}\n", &options);
}

#[test]
fn switch_expression_binds_looser_than_await_and_unary_operators() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): Roslyn parses
    // `await y switch {}` and `-y switch {}` as a switch on `await y` / `-y`
    // (`Precedence.Switch` is below unary), so in a lambda body the switch expression is the
    // body itself and its `{` follows `lambdas` (NewLineUserSettingFormattingRule's lambda
    // rule, on the `{`'s grandparent), not `object_collection_array_initializers`.
    let mut options = test_options();
    options.new_line_before_open_brace = NewLineBeforeOpenBrace {
        object_collection_array_initializers: true,
        ..NewLineBeforeOpenBrace::none()
    };
    assert_ws("class C\n{\n    void M()\n    {\n        G(async y => await y switch {\n            1 => 2,\n            _ => 3\n        });\n        var z = await y switch {\n            1 => 2,\n            _ => 3\n        };\n        G(async y => -y switch {\n            _ => 3\n        });\n    }\n}\n", "class C {\n    void M() {\n        G(async y => await y switch {\n            1 => 2,\n            _ => 3\n        });\n        var z = await y switch\n        {\n            1 => 2,\n            _ => 3\n        };\n        G(async y => -y switch {\n            _ => 3\n        });\n    }\n}\n", &options);
}

#[test]
fn gap_holding_a_mid_line_directive_is_left_as_written() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): Roslyn's lexer reads a `#`
    // after other text on its line as a bad directive that takes the rest of the line
    // (`F(a #, b);` is `F(a` with missing tokens before `G`), and the trivia holding it is
    // not formatted: the next line keeps its indentation, the comment line before a
    // `/* c */ #if X` too.
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    assert_ws("class C\n{\n    void M()\n    {\n        F(a #, b);\n   G( 1 ,2 );\n        F(a); #x\n   I( 1 ,2 );\n        /* c */ #if X\n        L();\n    }\n}\n", "class C\n{\n\tvoid M()\n\t{\n\t\tF(a #, b);\n   G(1, 2);\n\t\tF(a); #x\n   I(1, 2);\n        /* c */ #if X\n        L();\n\t}\n}\n", &options);
}

#[test]
fn region_in_disabled_code_off_its_base_indentation_rewrites_the_trivia() {
    // Checked with `dotnet format whitespace --folder` (SDK 10.0.401, no symbols): a
    // `#region` in disabled code keeps its column (`LineColumnRule.Preserve`), but
    // `CodeShapeAnalyzer.OnRegion` still has the trivia formatted when that column is not
    // `GetBaseIndentation` of its position (0 at the end of the file), so the span's other
    // directives are formatted (`#if DEBUG||TESTING` under `none`, `#if A || B`); a region at
    // its base indentation leaves the span alone.
    let mut options = test_options();
    options.preprocessor_symbols = Some(Vec::new());
    assert_ws("class C\n{\n    int a;\n#if X\n        #region R\n    int b;\n        #endregion\n#endif\n#if A||B\n#endif\n    int c;\n}\n", "class C\n{\n    int a;\n#if X\n        #region R\n    int b;\n        #endregion\n#endif\n#if A || B\n#endif\n    int c;\n}\n", &options);
    assert_ws("class C\n{\n    int a;\n#if X\n    #region R\n    int b;\n    #endregion\n#endif\n#if A||B\n#endif\n    int c;\n}\n", "class C\n{\n    int a;\n#if X\n    #region R\n    int b;\n    #endregion\n#endif\n#if A||B\n#endif\n    int c;\n}\n", &options);
    options.space_around_binary_operators = BinaryOperatorSpacing::None;
    assert_ws("#if X\nnamespace N\n{\n    class C\n    {\n#if DEBUG || TESTING\n        int a;\n#endif\n\n        #region Role\n\n        #endregion\n    }\n}\n#endif\n", "#if X\nnamespace N\n{\n    class C\n    {\n#if DEBUG||TESTING\n        int a;\n#endif\n\n        #region Role\n\n        #endregion\n    }\n}\n#endif\n", &options);
}

#[test]
fn comment_lines_in_interpolation_hole_edges_align_to_the_next_token() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): in the gap after a hole's `{`
    // or before its end, a comment starting a line moves to the column of the token after
    // the gap (the first expression token, the hole's `}`), which keeps its own column; with
    // tabs, those columns are written with tabs.
    let mut options = test_options();
    let input = "class C\n{\n    void M()\n    {\n        var a = $@\"{x+1\n      // c\n  }\";\n        var c = $@\"{\n   /* c */\n         x+1}\";\n        var f = $\"\"\"\n            {F( 1 ,2 ) // c\n     }\n            \"\"\";\n    }\n}\n";
    assert_ws(input, "class C\n{\n    void M()\n    {\n        var a = $@\"{x + 1\n  // c\n  }\";\n        var c = $@\"{\n         /* c */\n         x + 1}\";\n        var f = $\"\"\"\n            {F(1, 2) // c\n     }\n            \"\"\";\n    }\n}\n", &options);
    options.indent_style = IndentStyle::Tab;
    assert_ws(input, "class C\n{\n\tvoid M()\n\t{\n\t\tvar a = $@\"{x + 1\n  // c\n  }\";\n\t\tvar c = $@\"{\n\t\t /* c */\n\t\t x + 1}\";\n\t\tvar f = $\"\"\"\n            {F(1, 2) // c\n\t }\n            \"\"\";\n\t}\n}\n", &options);
}

#[test]
fn comments_in_a_block_after_a_multi_line_string_use_the_line_where_the_string_starts() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): a comment before a statement
    // of a lambda body that follows a multi-line raw string goes to `GetBaseIndentation`,
    // whose base token line (`FirstTokenOfBaseTokenLine`) crosses the string back to the
    // line where it starts, as for the statements.
    let mut options = test_options();
    options.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    assert_eq!(
        format_str("class C\n{\n    async Task M()\n    {\n        await using var fixture = await F.CreateAsync(s => s.Map(\"/late\", \"\"\"\n            <p>x</p>\n            \"\"\"), configure: options =>\n            {\n                // This checks completion.\n                options.A = 1;\n                // second\n                options.B = 2;\n            });\n        Run(x => x.Map(\"\"\"\n            y\n            \"\"\"), o =>\n            {\n                // comment\n                o.A = 1;\n            });\n    }\n}\n", &options).formatted,
        "class C {\n    async Task M() {\n        await using var fixture = await F.CreateAsync(s => s.Map(\"/late\", \"\"\"\n            <p>x</p>\n            \"\"\"), configure: options => {\n            // This checks completion.\n            options.A = 1;\n            // second\n            options.B = 2;\n        });\n        Run(x => x.Map(\"\"\"\n            y\n            \"\"\"), o => {\n            // comment\n            o.A = 1;\n        });\n    }\n}\n"
    );
    assert_eq!(
        format_str("class C\n{\n    void M()\n    {\n        var s = Do(@\"a\nb\", x =>\n        {\n            // c1\n            x.A();\n        });\n        Do($\"\"\"\n            {a}\n            \"\"\", () => {\n                // c2\n                B();\n            }, y => y switch {\n                // c3\n                1 => 2,\n                _ => 3\n            });\n        if (Check(\"\"\"\n            z\n            \"\"\")) {\n            // c4\n            Q();\n        }\n    }\n}\n", &options).formatted,
        "class C {\n    void M() {\n        var s = Do(@\"a\nb\", x => {\n            // c1\n            x.A();\n        });\n        Do($\"\"\"\n            {a}\n            \"\"\", () => {\n            // c2\n            B();\n        }, y => y switch {\n            // c3\n            1 => 2,\n            _ => 3\n        });\n        if (Check(\"\"\"\n            z\n            \"\"\")) {\n            // c4\n            Q();\n        }\n    }\n}\n"
    );
}

#[test]
fn statement_at_end_of_file_gets_a_line_break_without_preserve_single_line_statements() {
    // `NewLineUserSettingFormattingRule` asks for a line after a statement's `;` before
    // `EndOfFileTokenFormattingRule` keeps the end of file where it is (probe.sh).
    let mut opts = test_options();
    opts.preserve_single_line_statements = false;
    for (input, expected) in [
        ("M();\nint t = 1;", "M();\nint t = 1;\n"),
        ("M(); M();", "M();\nM();\n"),
        ("if (x) M();", "if (x) M();\n"),
        ("for (;;) ;", "for (; ; );\n"),
        ("if (x) { M(); } else M();", "if (x) { M(); } else M();\n"),
        ("M();\t", "M();\n"),
        ("M();\r\nint t = 1;", "M();\r\nint t = 1;\r\n"),
        ("namespace N { class C { } }\nM();", "namespace N { class C { } }\nM();\n"),
        ("class C\n{\n    void M()\n    {\n        M();\n    }\n}\nint t = 1;", "class C\n{\n    void M()\n    {\n        M();\n    }\n}\nint t = 1;\n"),
        // Already on its own line, or a `}` missing after the `;`: no change.
        ("M();\n", "M();\n"),
        ("class C { void M() { M();", "class C { void M() { M();"),
        ("switch (x) { case 1: M();", "switch (x) { case 1: M();"),
    ] {
        assert_ws(input, expected, &opts);
    }
    assert_ws("M();\nint t = 1;", "M();\nint t = 1;", &test_options());
    // Without `end_of_line`, the line break is Roslyn's `NewLine`, the platform newline.
    opts.rewritten_whitespace_newline = Some("\n");
    assert_ws("M();\r\nint t = 1;", "M();\r\nint t = 1;\n", &opts);
    opts.end_of_line = csfmt_config::EndOfLine::CrLf;
    assert_ws("M();\r\nint t = 1;", "M();\r\nint t = 1;\r\n", &opts);
}

#[test]
fn query_clauses_in_an_interpolation_hole_align_with_from() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): a query's clauses are an alignment block
    // relative to its `from` (QueryExpressionFormattingRule), so in a hole they follow the
    // column of `from` in the line, wherever the hole starts (regular, verbatim and raw strings,
    // after another hole, nested in arguments).
    {
        let options = test_options();
        assert_ws("class C\n{\n    void M()\n    {\n        Log($\"{from a in b\n            where a\n            select a}\");\n        F($\"{from a in b\n            where a select a}\", 2);\n        var v = $@\"x {from a in b\n                where a\n                select a} y\";\n        var w = $\"\"\"\n            {from a in b\n            where a\n            select a}\n            \"\"\";\n        var z = $\"{x} {from a in b\n            orderby a\n            select a}\";\n        var n = $\"{F(from a in b\n            select a, from c in d\n            select c)}\";\n        var g = $\"{(from a in b\n            group a by a into g\n            select g).Count()}\";\n    }\n}\n", "class C\n{\n    void M()\n    {\n        Log($\"{from a in b\n               where a\n               select a}\");\n        F($\"{from a in b\n             where a\n             select a}\", 2);\n        var v = $@\"x {from a in b\n                      where a\n                      select a} y\";\n        var w = $\"\"\"\n            {from a in b\n             where a\n             select a}\n            \"\"\";\n        var z = $\"{x} {from a in b\n                       orderby a\n                       select a}\";\n        var n = $\"{F(from a in b\n                     select a, from c in d\n                               select c)}\";\n        var g = $\"{(from a in b\n                    group a by a into g\n                    select g).Count()}\";\n    }\n}\n", &options);
    }
    {
        let mut options = test_options();
        options.indent_style = IndentStyle::Tab;
        assert_ws("class C\n{\n    void M()\n    {\n        Log($\"{from a in b\n            where a\n            select a}\");\n        F($\"{from a in b\n            where a select a}\", 2);\n        var v = $@\"x {from a in b\n                where a\n                select a} y\";\n        var w = $\"\"\"\n            {from a in b\n            where a\n            select a}\n            \"\"\";\n        var z = $\"{x} {from a in b\n            orderby a\n            select a}\";\n        var n = $\"{F(from a in b\n            select a, from c in d\n            select c)}\";\n        var g = $\"{(from a in b\n            group a by a into g\n            select g).Count()}\";\n    }\n}\n", "class C\n{\n\tvoid M()\n\t{\n\t\tLog($\"{from a in b\n\t\t\t   where a\n\t\t\t   select a}\");\n\t\tF($\"{from a in b\n\t\t\t where a\n\t\t\t select a}\", 2);\n\t\tvar v = $@\"x {from a in b\n\t\t\t\t\t  where a\n\t\t\t\t\t  select a} y\";\n\t\tvar w = $\"\"\"\n            {from a in b\n\t\t\t where a\n\t\t\t select a}\n            \"\"\";\n\t\tvar z = $\"{x} {from a in b\n\t\t\t\t\t   orderby a\n\t\t\t\t\t   select a}\";\n\t\tvar n = $\"{F(from a in b\n\t\t\t\t\t select a, from c in d\n\t\t\t\t\t\t\t   select c)}\";\n\t\tvar g = $\"{(from a in b\n\t\t\t\t\tgroup a by a into g\n\t\t\t\t\tselect g).Count()}\";\n\t}\n}\n", &options);
    }
    {
        let mut options = test_options();
        options.indent_size = 2;
        options.indent_braces = true;
        assert_ws("class C\n{\n    void M()\n    {\n        Log($\"{from a in b\n            where a\n            select a}\");\n        F($\"{from a in b\n            where a select a}\", 2);\n        var v = $@\"x {from a in b\n                where a\n                select a} y\";\n        var w = $\"\"\"\n            {from a in b\n            where a\n            select a}\n            \"\"\";\n        var z = $\"{x} {from a in b\n            orderby a\n            select a}\";\n        var n = $\"{F(from a in b\n            select a, from c in d\n            select c)}\";\n        var g = $\"{(from a in b\n            group a by a into g\n            select g).Count()}\";\n    }\n}\n", "class C\n  {\n  void M()\n    {\n    Log($\"{from a in b\n           where a\n           select a}\");\n    F($\"{from a in b\n         where a\n         select a}\", 2);\n    var v = $@\"x {from a in b\n                  where a\n                  select a} y\";\n    var w = $\"\"\"\n            {from a in b\n             where a\n             select a}\n            \"\"\";\n    var z = $\"{x} {from a in b\n                   orderby a\n                   select a}\";\n    var n = $\"{F(from a in b\n                 select a, from c in d\n                           select c)}\";\n    var g = $\"{(from a in b\n                group a by a into g\n                select g).Count()}\";\n    }\n  }\n", &options);
    }
}

#[test]
fn comment_lines_below_a_trailing_comment_in_a_hole_continue_its_group() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): in the gap before a hole's end, a
    // `//` line right below a `//` comment takes its column in the output
    // (`PreserveLinesWithFollowingPrecedingIndentation`); a blank line or a block comment starts
    // a new group, at the column of the hole's `}`. The trivia is left as written when every
    // comment line sits at the base indentation (the statement's) without tabs
    // (`CodeShapeAnalyzer`).
    {
        let options = test_options();
        assert_ws("class C\n{\n    void M()\n    {\n        var s = $\"{x+1 // c\n                     // d\n         }\";\n        var t = $\"{x+1 // c\n               // d\n         }\";\n    }\n}\n", "class C\n{\n    void M()\n    {\n        var s = $\"{x + 1 // c\n                         // d\n         }\";\n        var t = $\"{x + 1 // c\n                         // d\n         }\";\n    }\n}\n", &options);
    }
    {
        let options = test_options();
        assert_ws("class C\n{\n    void M()\n    {\n        var s = $\"{x+1 // c\n                 // d\n                     // e\n         }\";\n        var t = $\"{x+1 // c\n         // d\n         }\";\n        var u = $\"{x+1 // c\n\n               // d\n         }\";\n        var v = $\"{ // c\n              // d\n             x+1}\";\n        var w = $\"{x+1 /* c */\n               // d\n         }\";\n        var y = $\"{a} {x+1 // c\n               // d\n         }\";\n        var z = $\"{F(a,\n            b) // c\n               // d\n         }\";\n    }\n}\n", "class C\n{\n    void M()\n    {\n        var s = $\"{x + 1 // c\n                         // d\n                         // e\n         }\";\n        var t = $\"{x + 1 // c\n                         // d\n         }\";\n        var u = $\"{x + 1 // c\n\n         // d\n         }\";\n        var v = $\"{ // c\n                    // d\n             x + 1}\";\n        var w = $\"{x + 1 /* c */\n         // d\n         }\";\n        var y = $\"{a} {x + 1 // c\n                             // d\n         }\";\n        var z = $\"{F(a,\n            b) // c\n               // d\n         }\";\n    }\n}\n", &options);
    }
    {
        let options = test_options();
        assert_ws("class C\n{\n    void M()\n    {\n        var s = $\"{x+1 // c\n        // d\n         }\";\n        var t = $\"{x+1 // c\n        // d\n        }\";\n        var u = $\"{x+1 /* a */ // c\n               // d\n         }\";\n        var v = $\"{x+1 // c\n               /* d */\n               // e\n         }\";\n    }\n}\n", "class C\n{\n    void M()\n    {\n        var s = $\"{x + 1 // c\n        // d\n         }\";\n        var t = $\"{x + 1 // c\n        // d\n        }\";\n        var u = $\"{x + 1 /* a */ // c\n                                 // d\n         }\";\n        var v = $\"{x + 1 // c\n         /* d */\n         // e\n         }\";\n    }\n}\n", &options);
    }
    {
        let mut options = test_options();
        options.indent_style = IndentStyle::Tab;
        assert_ws("class C\n{\n    void M()\n    {\n        var s = $\"{x+1 // c\n                     // d\n         }\";\n        var t = $\"{x+1 // c\n               // d\n         }\";\n    }\n}\n", "class C\n{\n\tvoid M()\n\t{\n\t\tvar s = $\"{x + 1 // c\n\t\t\t\t\t\t // d\n\t\t }\";\n\t\tvar t = $\"{x + 1 // c\n\t\t\t\t\t\t // d\n\t\t }\";\n\t}\n}\n", &options);
    }
    {
        let mut options = test_options();
        options.indent_style = IndentStyle::Tab;
        assert_ws("class C\n{\n    void M()\n    {\n        var s = $\"{x+1 // c\n                 // d\n                     // e\n         }\";\n        var t = $\"{x+1 // c\n         // d\n         }\";\n        var u = $\"{x+1 // c\n\n               // d\n         }\";\n        var v = $\"{ // c\n              // d\n             x+1}\";\n        var w = $\"{x+1 /* c */\n               // d\n         }\";\n        var y = $\"{a} {x+1 // c\n               // d\n         }\";\n        var z = $\"{F(a,\n            b) // c\n               // d\n         }\";\n    }\n}\n", "class C\n{\n\tvoid M()\n\t{\n\t\tvar s = $\"{x + 1 // c\n\t\t\t\t\t\t // d\n\t\t\t\t\t\t // e\n\t\t }\";\n\t\tvar t = $\"{x + 1 // c\n\t\t\t\t\t\t // d\n\t\t }\";\n\t\tvar u = $\"{x + 1 // c\n\n\t\t // d\n\t\t }\";\n\t\tvar v = $\"{ // c\n\t\t\t\t\t// d\n\t\t\t x + 1}\";\n\t\tvar w = $\"{x + 1 /* c */\n\t\t // d\n\t\t }\";\n\t\tvar y = $\"{a} {x + 1 // c\n\t\t\t\t\t\t\t // d\n\t\t }\";\n\t\tvar z = $\"{F(a,\n\t\t\tb) // c\n\t\t\t   // d\n\t\t }\";\n\t}\n}\n", &options);
    }
    {
        let mut options = test_options();
        options.indent_style = IndentStyle::Tab;
        assert_ws("class C\n{\n    void M()\n    {\n        var s = $\"{x+1 // c\n        // d\n         }\";\n        var t = $\"{x+1 // c\n        // d\n        }\";\n        var u = $\"{x+1 /* a */ // c\n               // d\n         }\";\n        var v = $\"{x+1 // c\n               /* d */\n               // e\n         }\";\n    }\n}\n", "class C\n{\n\tvoid M()\n\t{\n\t\tvar s = $\"{x + 1 // c\n\t\t\t\t\t\t // d\n\t\t }\";\n\t\tvar t = $\"{x + 1 // c\n\t\t\t\t\t\t // d\n\t\t}\";\n\t\tvar u = $\"{x + 1 /* a */ // c\n\t\t\t\t\t\t\t\t // d\n\t\t }\";\n\t\tvar v = $\"{x + 1 // c\n\t\t /* d */\n\t\t // e\n\t\t }\";\n\t}\n}\n", &options);
    }
    {
        let mut options = test_options();
        options.indent_size = 2;
        options.indent_braces = true;
        assert_ws("class C\n{\n    void M()\n    {\n        var s = $\"{x+1 // c\n                     // d\n         }\";\n        var t = $\"{x+1 // c\n               // d\n         }\";\n    }\n}\n", "class C\n  {\n  void M()\n    {\n    var s = $\"{x + 1 // c\n                     // d\n     }\";\n    var t = $\"{x + 1 // c\n                     // d\n     }\";\n    }\n  }\n", &options);
    }
    {
        let mut options = test_options();
        options.indent_size = 2;
        options.indent_braces = true;
        assert_ws("class C\n{\n    void M()\n    {\n        var s = $\"{x+1 // c\n                 // d\n                     // e\n         }\";\n        var t = $\"{x+1 // c\n         // d\n         }\";\n        var u = $\"{x+1 // c\n\n               // d\n         }\";\n        var v = $\"{ // c\n              // d\n             x+1}\";\n        var w = $\"{x+1 /* c */\n               // d\n         }\";\n        var y = $\"{a} {x+1 // c\n               // d\n         }\";\n        var z = $\"{F(a,\n            b) // c\n               // d\n         }\";\n    }\n}\n", "class C\n  {\n  void M()\n    {\n    var s = $\"{x + 1 // c\n                     // d\n                     // e\n     }\";\n    var t = $\"{x + 1 // c\n                     // d\n     }\";\n    var u = $\"{x + 1 // c\n\n     // d\n     }\";\n    var v = $\"{ // c\n                // d\n         x + 1}\";\n    var w = $\"{x + 1 /* c */\n     // d\n     }\";\n    var y = $\"{a} {x + 1 // c\n                         // d\n     }\";\n    var z = $\"{F(a,\n        b) // c\n           // d\n     }\";\n    }\n  }\n", &options);
    }
    {
        let mut options = test_options();
        options.indent_size = 2;
        options.indent_braces = true;
        assert_ws("class C\n{\n    void M()\n    {\n        var s = $\"{x+1 // c\n        // d\n         }\";\n        var t = $\"{x+1 // c\n        // d\n        }\";\n        var u = $\"{x+1 /* a */ // c\n               // d\n         }\";\n        var v = $\"{x+1 // c\n               /* d */\n               // e\n         }\";\n    }\n}\n", "class C\n  {\n  void M()\n    {\n    var s = $\"{x + 1 // c\n                     // d\n     }\";\n    var t = $\"{x + 1 // c\n                     // d\n    }\";\n    var u = $\"{x + 1 /* a */ // c\n                             // d\n     }\";\n    var v = $\"{x + 1 // c\n     /* d */\n     // e\n     }\";\n    }\n  }\n", &options);
    }
}


#[test]
fn a_block_left_open_at_the_end_of_the_file_is_formatted() {
    // Checked with `dotnet format whitespace --folder` (SDK 10.0.401, no symbols): the `}` of a
    // block that runs to the end of the file is a missing token for Roslyn, so the block's `{`
    // and statements are indented like any other. This is also what happens after a `#region`
    // opened in an inactive branch: the `#endif` after it does not close the `#if`
    // (`DirectiveParser`), so the rest of the file is disabled text.
    {
        let mut options = test_options();
        options.preprocessor_symbols = Some(Vec::new());
        assert_ws("class C\n{\n  void M()\n  {\n        int a = 1;\n        int b = 2;\n", "class C\n{\n    void M()\n    {\n        int a = 1;\n        int b = 2;\n", &options);
    }
    {
        let mut options = test_options();
        options.preprocessor_symbols = Some(Vec::new());
        assert_ws("class C\n{\n  void M()\n  {\n        int a = 1;\n        if (a)\n        {\n  b();\n", "class C\n{\n    void M()\n    {\n        int a = 1;\n        if (a)\n        {\n            b();\n", &options);
    }
    {
        let mut options = test_options();
        options.preprocessor_symbols = Some(Vec::new());
        assert_ws("namespace N\n{\nclass C\n{\n  void M()\n  {\n        int a = 1;\n#if X\n        #region R\n#endif\n        int b = 2;\n  }\n}\n}\n", "namespace N\n{\n    class C\n    {\n        void M()\n        {\n            int a = 1;\n#if X\n        #region R\n#endif\n        int b = 2;\n  }\n}\n}\n", &options);
    }
    {
        let mut options = test_options();
        options.preprocessor_symbols = Some(Vec::new());
        assert_ws("class C\n{\n    void M()\n    {\n        int a = 1;\n#if X\n        #region R\n#endif\n        int b = 2;\n    }\n\n    void N()\n    {\n    }\n}\n", "class C\n{\n    void M()\n    {\n        int a = 1;\n#if X\n        #region R\n#endif\n        int b = 2;\n    }\n\n    void N()\n    {\n    }\n}\n", &options);
    }
    {
        let mut options = test_options();
        options.preprocessor_symbols = Some(Vec::new());
        assert_ws("class C\n{\n  void M()\n  {\n        int a = 1;\n#if X\n        #region R\n#endif\n        int b = 2;\n  }\n\n  void N()\n  {\n  }\n}\n", "class C\n{\n    void M()\n    {\n        int a = 1;\n#if X\n        #region R\n#endif\n        int b = 2;\n  }\n\n  void N()\n  {\n  }\n}\n", &options);
    }
    {
        let mut options = test_options();
        options.preprocessor_symbols = Some(Vec::new());
        options.indent_style = IndentStyle::Tab;
        assert_ws("class C\n{\n  void M()\n  {\n        int a = 1;\n        int b = 2;\n", "class C\n{\n\tvoid M()\n\t{\n\t\tint a = 1;\n\t\tint b = 2;\n", &options);
    }
    {
        let mut options = test_options();
        options.preprocessor_symbols = Some(Vec::new());
        options.indent_style = IndentStyle::Tab;
        assert_ws("class C\n{\n  void M()\n  {\n        int a = 1;\n        if (a)\n        {\n  b();\n", "class C\n{\n\tvoid M()\n\t{\n\t\tint a = 1;\n\t\tif (a)\n\t\t{\n\t\t\tb();\n", &options);
    }
    {
        let mut options = test_options();
        options.preprocessor_symbols = Some(Vec::new());
        options.indent_style = IndentStyle::Tab;
        assert_ws("namespace N\n{\nclass C\n{\n  void M()\n  {\n        int a = 1;\n#if X\n        #region R\n#endif\n        int b = 2;\n  }\n}\n}\n", "namespace N\n{\n\tclass C\n\t{\n\t\tvoid M()\n\t\t{\n\t\t\tint a = 1;\n#if X\n\t\t#region R\n#endif\n        int b = 2;\n  }\n}\n}\n", &options);
    }
    {
        let mut options = test_options();
        options.preprocessor_symbols = Some(Vec::new());
        options.indent_style = IndentStyle::Tab;
        assert_ws("class C\n{\n    void M()\n    {\n        int a = 1;\n#if X\n        #region R\n#endif\n        int b = 2;\n    }\n\n    void N()\n    {\n    }\n}\n", "class C\n{\n\tvoid M()\n\t{\n\t\tint a = 1;\n#if X\n\t\t#region R\n#endif\n        int b = 2;\n    }\n\n    void N()\n    {\n    }\n}\n", &options);
    }
    {
        let mut options = test_options();
        options.preprocessor_symbols = Some(Vec::new());
        options.indent_style = IndentStyle::Tab;
        assert_ws("class C\n{\n  void M()\n  {\n        int a = 1;\n#if X\n        #region R\n#endif\n        int b = 2;\n  }\n\n  void N()\n  {\n  }\n}\n", "class C\n{\n\tvoid M()\n\t{\n\t\tint a = 1;\n#if X\n\t\t#region R\n#endif\n        int b = 2;\n  }\n\n  void N()\n  {\n  }\n}\n", &options);
    }
    {
        let mut options = test_options();
        options.preprocessor_symbols = Some(Vec::new());
        options.indent_size = 2;
        options.indent_braces = true;
        assert_ws("class C\n{\n  void M()\n  {\n        int a = 1;\n        int b = 2;\n", "class C\n  {\n  void M()\n    {\n    int a = 1;\n    int b = 2;\n", &options);
    }
    {
        let mut options = test_options();
        options.preprocessor_symbols = Some(Vec::new());
        options.indent_size = 2;
        options.indent_braces = true;
        assert_ws("class C\n{\n  void M()\n  {\n        int a = 1;\n        if (a)\n        {\n  b();\n", "class C\n  {\n  void M()\n    {\n    int a = 1;\n    if (a)\n      {\n      b();\n", &options);
    }
    {
        let mut options = test_options();
        options.preprocessor_symbols = Some(Vec::new());
        options.indent_size = 2;
        options.indent_braces = true;
        assert_ws("namespace N\n{\nclass C\n{\n  void M()\n  {\n        int a = 1;\n#if X\n        #region R\n#endif\n        int b = 2;\n  }\n}\n}\n", "namespace N\n  {\n  class C\n    {\n    void M()\n      {\n      int a = 1;\n#if X\n        #region R\n#endif\n        int b = 2;\n  }\n}\n}\n", &options);
    }
    {
        let mut options = test_options();
        options.preprocessor_symbols = Some(Vec::new());
        options.indent_size = 2;
        options.indent_braces = true;
        assert_ws("class C\n{\n    void M()\n    {\n        int a = 1;\n#if X\n        #region R\n#endif\n        int b = 2;\n    }\n\n    void N()\n    {\n    }\n}\n", "class C\n  {\n  void M()\n    {\n    int a = 1;\n#if X\n        #region R\n#endif\n        int b = 2;\n    }\n\n    void N()\n    {\n    }\n}\n", &options);
    }
    {
        let mut options = test_options();
        options.preprocessor_symbols = Some(Vec::new());
        options.indent_size = 2;
        options.indent_braces = true;
        assert_ws("class C\n{\n  void M()\n  {\n        int a = 1;\n#if X\n        #region R\n#endif\n        int b = 2;\n  }\n\n  void N()\n  {\n  }\n}\n", "class C\n  {\n  void M()\n    {\n    int a = 1;\n#if X\n        #region R\n#endif\n        int b = 2;\n  }\n\n  void N()\n  {\n  }\n}\n", &options);
    }
}

#[test]
fn a_lambda_body_left_open_at_the_end_of_the_file_aligns_with_its_brace_line() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): when a lambda body's `}` is
    // missing, the alignment block around its braces and its indent block span the same text
    // (both end at the missing tokens after it), and the alignment block, with no indentation
    // delta, places the statements at the column of the line holding `{`.
    {
        let options = test_options();
        assert_ws("class C\n{\n  void M()\n  {\n        Run(() =>\n        {\n   a();\n", "class C\n{\n    void M()\n    {\n        Run(() =>\n        {\n        a();\n", &options);
    }
    {
        let options = test_options();
        assert_ws("class C\n{\n  void M()\n  {\n        Run(() => {\n   a();\n", "class C\n{\n    void M()\n    {\n        Run(() =>\n        {\n        a();\n", &options);
    }
    {
        let options = test_options();
        assert_ws("class C\n{\n  void M()\n  {\n        Run(delegate\n        {\n   a();\n   if (b)\n   {\n  c();\n   }\n", "class C\n{\n    void M()\n    {\n        Run(delegate\n        {\n        a();\n        if (b)\n        {\n            c();\n        }\n", &options);
    }
    {
        let options = test_options();
        assert_ws("class C\n{\n  void M()\n  {\n        var f = x =>\n            {\n   a();\n", "class C\n{\n    void M()\n    {\n        var f = x =>\n            {\n            a();\n", &options);
    }
    {
        let mut options = test_options();
        options.indent_style = IndentStyle::Tab;
        assert_ws("class C\n{\n  void M()\n  {\n        Run(() =>\n        {\n   a();\n", "class C\n{\n\tvoid M()\n\t{\n\t\tRun(() =>\n\t\t{\n\t\ta();\n", &options);
    }
    {
        let mut options = test_options();
        options.indent_style = IndentStyle::Tab;
        assert_ws("class C\n{\n  void M()\n  {\n        Run(() => {\n   a();\n", "class C\n{\n\tvoid M()\n\t{\n\t\tRun(() =>\n\t\t{\n\t\ta();\n", &options);
    }
    {
        let mut options = test_options();
        options.indent_style = IndentStyle::Tab;
        assert_ws("class C\n{\n  void M()\n  {\n        Run(delegate\n        {\n   a();\n   if (b)\n   {\n  c();\n   }\n", "class C\n{\n\tvoid M()\n\t{\n\t\tRun(delegate\n\t\t{\n\t\ta();\n\t\tif (b)\n\t\t{\n\t\t\tc();\n\t\t}\n", &options);
    }
    {
        let mut options = test_options();
        options.indent_style = IndentStyle::Tab;
        assert_ws("class C\n{\n  void M()\n  {\n        var f = x =>\n            {\n   a();\n", "class C\n{\n\tvoid M()\n\t{\n\t\tvar f = x =>\n\t\t\t{\n\t\t\ta();\n", &options);
    }
    {
        let mut options = test_options();
        options.indent_size = 2;
        options.indent_braces = true;
        assert_ws("class C\n{\n  void M()\n  {\n        Run(() =>\n        {\n   a();\n", "class C\n  {\n  void M()\n    {\n    Run(() =>\n    {\n    a();\n", &options);
    }
    {
        let mut options = test_options();
        options.indent_size = 2;
        options.indent_braces = true;
        assert_ws("class C\n{\n  void M()\n  {\n        Run(() => {\n   a();\n", "class C\n  {\n  void M()\n    {\n    Run(() =>\n    {\n    a();\n", &options);
    }
    {
        let mut options = test_options();
        options.indent_size = 2;
        options.indent_braces = true;
        assert_ws("class C\n{\n  void M()\n  {\n        Run(delegate\n        {\n   a();\n   if (b)\n   {\n  c();\n   }\n", "class C\n  {\n  void M()\n    {\n    Run(delegate\n    {\n    a();\n    if (b)\n      {\n      c();\n      }\n", &options);
    }
    {
        let mut options = test_options();
        options.indent_size = 2;
        options.indent_braces = true;
        assert_ws("class C\n{\n  void M()\n  {\n        var f = x =>\n            {\n   a();\n", "class C\n  {\n  void M()\n    {\n    var f = x =>\n        {\n        a();\n", &options);
    }
    {
        let mut options = test_options();
        options.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
        assert_ws("class C\n{\n  void M()\n  {\n        Run(() =>\n        {\n   a();\n", "class C {\n    void M() {\n        Run(() => {\n        a();\n", &options);
    }
    {
        let mut options = test_options();
        options.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
        assert_ws("class C\n{\n  void M()\n  {\n        Run(() => {\n   a();\n", "class C {\n    void M() {\n        Run(() => {\n        a();\n", &options);
    }
    {
        let mut options = test_options();
        options.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
        assert_ws("class C\n{\n  void M()\n  {\n        Run(delegate\n        {\n   a();\n   if (b)\n   {\n  c();\n   }\n", "class C {\n    void M() {\n        Run(delegate {\n        a();\n        if (b) {\n            c();\n        }\n", &options);
    }
    {
        let mut options = test_options();
        options.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
        assert_ws("class C\n{\n  void M()\n  {\n        var f = x =>\n            {\n   a();\n", "class C {\n    void M() {\n        var f = x => {\n        a();\n", &options);
    }
}

#[test]
fn the_first_comment_after_a_missing_token_keeps_its_column() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): the first comment after a missing
    // token keeps its column (blank lines may come before it), written with the indent style; a
    // `//` line right below it follows it, and later comments go to the next token's column.
    // The same before the end of the file after a missing `}`.
    {
        let options = test_options();
        assert_ws("class C\n{\n    void M()\n    {\n        int x =\n\n     // c\n\n         // d\n  ;\n        int y =\n     // e\n         // f\n  ;\n    }\n}\n", "class C\n{\n    void M()\n    {\n        int x =\n\n     // c\n\n  // d\n  ;\n        int y =\n     // e\n     // f\n  ;\n    }\n}\n", &options);
    }
    {
        let options = test_options();
        assert_ws("class C\n{\n  void M()\n  {\n        int a = 1;\n     // trailing comment\n\n", "class C\n{\n    void M()\n    {\n        int a = 1;\n     // trailing comment\n\n", &options);
    }
    {
        let options = test_options();
        assert_ws("class C\n{\n  int a;\n     // c\n\n        // d\n  /* e */\n\t\t// f\n", "class C\n{\n    int a;\n     // c\n\n// d\n/* e */\n// f\n", &options);
    }
    {
        let options = test_options();
        assert_ws("class C\n{\n  void M()\n  {\n        Run(() =>\n        {\n   a();\n\n   // c\n", "class C\n{\n    void M()\n    {\n        Run(() =>\n        {\n        a();\n\n   // c\n", &options);
    }
    {
        let options = test_options();
        assert_ws("class C\n{\n  void M()\n  {\n        a();\n\n   // c\n", "class C\n{\n    void M()\n    {\n        a();\n\n   // c\n", &options);
    }
    {
        let options = test_options();
        assert_ws("class C\n{\n  void M()\n  {\n        Run(() =>\n        {\n   a();\n\n           // c\n\n  // d\n", "class C\n{\n    void M()\n    {\n        Run(() =>\n        {\n        a();\n\n           // c\n\n// d\n", &options);
    }
    {
        let mut options = test_options();
        options.indent_style = IndentStyle::Tab;
        assert_ws("class C\n{\n    void M()\n    {\n        int x =\n\n     // c\n\n         // d\n  ;\n        int y =\n     // e\n         // f\n  ;\n    }\n}\n", "class C\n{\n\tvoid M()\n\t{\n\t\tint x =\n\n\t // c\n\n  // d\n  ;\n\t\tint y =\n\t // e\n\t // f\n  ;\n\t}\n}\n", &options);
    }
    {
        let mut options = test_options();
        options.indent_style = IndentStyle::Tab;
        assert_ws("class C\n{\n  void M()\n  {\n        int a = 1;\n     // trailing comment\n\n", "class C\n{\n\tvoid M()\n\t{\n\t\tint a = 1;\n\t // trailing comment\n\n", &options);
    }
    {
        let mut options = test_options();
        options.indent_style = IndentStyle::Tab;
        assert_ws("class C\n{\n  int a;\n     // c\n\n        // d\n  /* e */\n\t\t// f\n", "class C\n{\n\tint a;\n\t // c\n\n// d\n/* e */\n// f\n", &options);
    }
    {
        let mut options = test_options();
        options.indent_style = IndentStyle::Tab;
        assert_ws("class C\n{\n  void M()\n  {\n        Run(() =>\n        {\n   a();\n\n   // c\n", "class C\n{\n\tvoid M()\n\t{\n\t\tRun(() =>\n\t\t{\n\t\ta();\n\n   // c\n", &options);
    }
    {
        let mut options = test_options();
        options.indent_style = IndentStyle::Tab;
        assert_ws("class C\n{\n  void M()\n  {\n        a();\n\n   // c\n", "class C\n{\n\tvoid M()\n\t{\n\t\ta();\n\n   // c\n", &options);
    }
    {
        let mut options = test_options();
        options.indent_style = IndentStyle::Tab;
        assert_ws("class C\n{\n  void M()\n  {\n        Run(() =>\n        {\n   a();\n\n           // c\n\n  // d\n", "class C\n{\n\tvoid M()\n\t{\n\t\tRun(() =>\n\t\t{\n\t\ta();\n\n\t\t   // c\n\n// d\n", &options);
    }
}

#[test]
fn function_pointer_element_types_in_array_creations() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): after `new` and `stackalloc`,
    // Roslyn's ParseType reads a function pointer type (`delegate* unmanaged[Cdecl]<...>`)
    // as the element type, so its `<`/`>` are no comparisons and its spacing is a type's.
    let options = test_options();
    assert_ws(
        "unsafe class C\n{\n    void M(int n)\n    {\n        var a = new delegate* unmanaged[Stdcall]<int, byte**, int>[n];\n        var b = new delegate*<int,void>[] { null };\n        var d = stackalloc delegate*<int, void>[n];\n        var o = new delegate*<int, void>*[n];\n        var q = new delegate*<int, delegate*<int, void>>[n][];\n    }\n}\n",
        "unsafe class C\n{\n    void M(int n)\n    {\n        var a = new delegate* unmanaged[Stdcall]<int, byte**, int>[n];\n        var b = new delegate*<int, void>[] { null };\n        var d = stackalloc delegate*<int, void>[n];\n        var o = new delegate*<int, void>*[n];\n        var q = new delegate*<int, delegate*<int, void>>[n][];\n    }\n}\n",
        &options,
    );
}

#[test]
fn comments_before_a_top_level_label_stay_at_the_statement_level() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): the `one_less_than_current`
    // unindent block covers only the label's identifier and `:`, so a comment before the
    // label sits at the statement level: column 0 in top-level code (or with
    // `csharp_indent_block_contents = false`), where the label cannot go further left.
    let mut options = test_options();
    let input = "using System;\n\ngoto Case1;\n\n    // Link: a\nCase1: // first\nConsole.WriteLine(1);\n/* block */\nCase3: Console.WriteLine(3);\nif (x)\n{\n// c1\nL1:\n    F();\n}\nclass C\n{\n    void M()\n    {\n// c2\n        L2: ;\n    }\n}\n";
    assert_ws(input, "using System;\n\ngoto Case1;\n\n// Link: a\nCase1: // first\nConsole.WriteLine(1);\n/* block */\nCase3: Console.WriteLine(3);\nif (x)\n{\n    // c1\nL1:\n    F();\n}\nclass C\n{\n    void M()\n    {\n        // c2\n    L2:;\n    }\n}\n", &options);
    options.indent_block_contents = false;
    assert_ws(input, "using System;\n\ngoto Case1;\n\n// Link: a\nCase1: // first\nConsole.WriteLine(1);\n/* block */\nCase3: Console.WriteLine(3);\nif (x)\n{\n// c1\nL1:\nF();\n}\nclass C\n{\n    void M()\n    {\n    // c2\nL2:;\n    }\n}\n", &options);
}

#[test]
fn a_comma_starting_a_line_in_an_enum_moves_with_the_enum_declaration() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): no rule gives the token pair
    // before an enum's `,` a line operation, and the enum members' anchors end before it,
    // so a `,` that starts a line (after a directive too) keeps its column, moved only with
    // the enum declaration's anchor.
    let options = test_options();
    let input = "enum E\n{\n    All =\n        A | B\n#if X\n        | C,\n#else\n        ,\n#endif\n    Std =\n        A\n#if X\n        | C\n#endif\n                ,\n    S\n  ,\n}\n";
    assert_ws(input, input, &options);
    assert_ws(
        "namespace N\n{\n      class C\n      {\n              [Flags]\n              enum E\n              {\n                  A = 1\n                      , B = 2\n                  // c\n                      ,\n                  C\n                      /* x */ , D\n              }\n          [Flags] enum G\n          {\n              P\n          ,\n              Q,\n          }\n      }\n}\n",
        "namespace N\n{\n    class C\n    {\n        [Flags]\n        enum E\n        {\n            A = 1\n                , B = 2\n                // c\n                ,\n            C\n                /* x */ , D\n        }\n        [Flags]\n        enum G\n        {\n            P\n        ,\n            Q,\n        }\n    }\n}\n",
        &options,
    );
}

#[test]
fn complex_trivia_inside_multi_line_initializers_keeps_its_line_breaks() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401) on Unix (platform newline `\n`).
    // Roslyn's `ComplexTrivia.ShouldFormat` returns false where spacing is suppressed
    // (`AddSuppressAllOperationIfOnMultipleLine` of a multi-line array or collection
    // initializer): misaligned comments, trailing whitespace and CRLF line breaks stay.
    {
        let mut options = test_options();
        options.end_of_line = EndOfLine::Preserve;
        options.rewritten_whitespace_newline = Some("\n");
        options.preprocessor_symbols = Some(Vec::new());
        assert_eq!(
            format_str("class C\r\n{\r\n    void M()\r\n    {\r\n        var x = new P(new[]\r\n        {\r\n            new A(1),\r\n               //misaligned\r\n            new A(2), \r\n            //trailing above\r\n            new A(3),\r\n\t\t\t//tabs\r\n            new A(4),  // trailing  \r\n            new A(5),\r\n            /* block */  \r\n            new A(6),\r\n        });\r\n        var y = new List<int> {\r\n            1, \r\n            // c\r\n            2 };\r\n    }\r\n}\r\n", &options).formatted,
            "class C\r\n{\r\n    void M()\r\n    {\r\n        var x = new P(new[]\r\n        {\r\n            new A(1),\r\n               //misaligned\r\n            new A(2), \r\n            //trailing above\r\n            new A(3),\r\n\t\t\t//tabs\r\n            new A(4),  // trailing  \r\n            new A(5),\r\n            /* block */  \r\n            new A(6),\r\n        });\r\n        var y = new List<int> {\r\n            1, \r\n            // c\r\n            2 };\r\n    }\r\n}\r\n"
        );
    }
    {
        let mut options = test_options();
        options.end_of_line = EndOfLine::Preserve;
        options.rewritten_whitespace_newline = Some("\n");
        options.preprocessor_symbols = Some(Vec::new());
        assert_eq!(
            format_str("class C\n{\n    int[] A => new int[]\n    {\n        #region Security\n        \n        1,\n        2,   \n        \n        3,\n        // c   \n        \n        4,\n    #endregion\n        \n        5,\n      #if DEBUG  \n        6,\n        #endif\n    };\n}\n", &options).formatted,
            "class C\n{\n    int[] A => new int[]\n    {\n        #region Security\n        \n        1,\n        2,\n\n        3,\n        // c   \n        \n        4,\n    #endregion\n        \n        5,\n      #if DEBUG  \n        6,\n        #endif\n    };\n}\n"
        );
    }
    {
        let mut options = test_options();
        options.end_of_line = EndOfLine::Preserve;
        options.rewritten_whitespace_newline = Some("\n");
        options.preprocessor_symbols = Some(Vec::new());
        assert_eq!(
            format_str("class C\r\n{\r\n    int[] a =\r\n    [\r\n        1, \r\n          // misaligned\r\n        2,\r\n        #region R\r\n        \r\n        3,\r\n        #endregion\r\n    ];\r\n    int[] b = [ // c\r\n        1,\r\n    ];\r\n    int[] c =   // before bracket\r\n      [\r\n        1,\r\n      ];\r\n    void M(\r\n        [A(1), \r\n          // misaligned\r\n         B] int x,\r\n        int y)\r\n    {\r\n        var d = new Dictionary<int, int>\r\n        {\r\n            [1] = 2, \r\n               /* c */\r\n            [3] = 4,\r\n        };\r\n        var e = new X\r\n        {\r\n            A = 1, \r\n              // obj init\r\n            B = 2,\r\n        };\r\n        var f = new X\r\n        {\r\n            Items =\r\n            {\r\n                1, \r\n                  // nested\r\n                2,\r\n            },\r\n        };\r\n    }\r\n}\r\n", &options).formatted,
            "class C\r\n{\r\n    int[] a =\r\n    [\r\n        1, \r\n          // misaligned\r\n        2,\r\n        #region R\r\n        \r\n        3,\r\n        #endregion\r\n    ];\r\n    int[] b = [ // c\r\n        1,\r\n    ];\r\n    int[] c =   // before bracket\r\n      [\r\n        1,\r\n      ];\r\n    void M(\r\n        [A(1), \r\n          // misaligned\r\n         B] int x,\r\n        int y)\r\n    {\r\n        var d = new Dictionary<int, int>\r\n        {\r\n            [1] = 2,\n            /* c */\n            [3] = 4,\r\n        };\r\n        var e = new X\r\n        {\r\n            A = 1,\n            // obj init\n            B = 2,\r\n        };\r\n        var f = new X\r\n        {\r\n            Items =\r\n            {\r\n                1, \r\n                  // nested\r\n                2,\r\n            },\r\n        };\r\n    }\r\n}\r\n"
        );
    }
    {
        let mut options = test_options();
        options.end_of_line = EndOfLine::Preserve;
        options.rewritten_whitespace_newline = Some("\n");
        options.preprocessor_symbols = Some(Vec::new());
        options.indent_style = IndentStyle::Tab;
        assert_eq!(
            format_str("class C\r\n{\r\n    int[] a =\r\n    [\r\n        1, \r\n          // misaligned\r\n        2,\r\n        #region R\r\n        \r\n        3,\r\n        #endregion\r\n    ];\r\n    int[] b = [ // c\r\n        1,\r\n    ];\r\n    int[] c =   // before bracket\r\n      [\r\n        1,\r\n      ];\r\n    void M(\r\n        [A(1), \r\n          // misaligned\r\n         B] int x,\r\n        int y)\r\n    {\r\n        var d = new Dictionary<int, int>\r\n        {\r\n            [1] = 2, \r\n               /* c */\r\n            [3] = 4,\r\n        };\r\n        var e = new X\r\n        {\r\n            A = 1, \r\n              // obj init\r\n            B = 2,\r\n        };\r\n        var f = new X\r\n        {\r\n            Items =\r\n            {\r\n                1, \r\n                  // nested\r\n                2,\r\n            },\r\n        };\r\n    }\r\n}\r\n", &options).formatted,
            "class C\r\n{\n\tint[] a =\n\t[\n\t\t1, \r\n          // misaligned\r\n        2,\r\n        #region R\r\n        \r\n        3,\r\n        #endregion\r\n    ];\n\tint[] b = [ // c\r\n        1,\n\t];\n\tint[] c =   // before bracket\n\t  [\n\t\t1,\n\t  ];\n\tvoid M(\n\t\t[A(1), \r\n          // misaligned\r\n         B] int x,\n\t\tint y)\n\t{\n\t\tvar d = new Dictionary<int, int>\n\t\t{\n\t\t\t[1] = 2,\n\t\t\t/* c */\n\t\t\t[3] = 4,\n\t\t};\n\t\tvar e = new X\n\t\t{\n\t\t\tA = 1,\n\t\t\t// obj init\n\t\t\tB = 2,\n\t\t};\n\t\tvar f = new X\n\t\t{\n\t\t\tItems =\n\t\t\t{\n\t\t\t\t1, \r\n                  // nested\r\n                2,\n\t\t\t},\n\t\t};\n\t}\r\n}\r\n"
        );
    }
}

#[test]
fn complex_trivia_in_suppressed_parameters_and_declarations_keeps_its_line_breaks() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401) on Unix (platform newline `\n`).
    // The same for a parameter with multi-line attributes (`[` to the parameter's last token)
    // and, under `csharp_space_around_declaration_statements = ignore`, a whole declaration
    // (`SuppressVariableDeclaration`), whitespace-only lines with a directive included.
    {
        let mut options = test_options();
        options.end_of_line = EndOfLine::Preserve;
        options.rewritten_whitespace_newline = Some("\n");
        options.preprocessor_symbols = Some(Vec::new());
        assert_eq!(
            format_str("class C\r\n{\r\n    void M(\r\n        [A(1),\r\n        \r\n        #region R\r\n         B] int x,\r\n        int y)\r\n    {\r\n        var d = new List<int>\r\n        {\r\n            1,\r\n#if FOO\r\n            2,\r\n   #endif  \r\n            \r\n            3, /* a */  \r\n            /// doc\r\n            4,\r\n        };\r\n        int z = 1 +\r\n          // c  \r\n             \r\n        2;\r\n        var e = new[] {\r\n           1, // t\r\n              // u\r\n           2 };\r\n    }\r\n}\r\n", &options).formatted,
            "class C\r\n{\r\n    void M(\r\n        [A(1),\r\n        \r\n        #region R\r\n         B] int x,\r\n        int y)\r\n    {\r\n        var d = new List<int>\r\n        {\r\n            1,\r\n#if FOO\r\n            2,\r\n   #endif  \r\n            \r\n            3, /* a */  \r\n            /// doc\r\n            4,\r\n        };\r\n        int z = 1 +\n        // c  \n\n        2;\r\n        var e = new[] {\r\n           1, // t\r\n              // u\r\n           2 };\r\n    }\r\n}\r\n"
        );
    }
    {
        let mut options = test_options();
        options.end_of_line = EndOfLine::Preserve;
        options.rewritten_whitespace_newline = Some("\n");
        options.preprocessor_symbols = Some(Vec::new());
        options.space_around_declaration_statements = DeclarationStatementSpacing::Ignore;
        assert_eq!(
            format_str("class C\r\n{\r\n    int[] a =\r\n    [\r\n        1, \r\n          // misaligned\r\n        2,\r\n        #region R\r\n        \r\n        3,\r\n        #endregion\r\n    ];\r\n    int[] b = [ // c\r\n        1,\r\n    ];\r\n    int[] c =   // before bracket\r\n      [\r\n        1,\r\n      ];\r\n    void M(\r\n        [A(1), \r\n          // misaligned\r\n         B] int x,\r\n        int y)\r\n    {\r\n        var d = new Dictionary<int, int>\r\n        {\r\n            [1] = 2, \r\n               /* c */\r\n            [3] = 4,\r\n        };\r\n        var e = new X\r\n        {\r\n            A = 1, \r\n              // obj init\r\n            B = 2,\r\n        };\r\n        var f = new X\r\n        {\r\n            Items =\r\n            {\r\n                1, \r\n                  // nested\r\n                2,\r\n            },\r\n        };\r\n    }\r\n}\r\n", &options).formatted,
            "class C\r\n{\r\n    int[] a =\r\n    [\r\n        1, \r\n          // misaligned\r\n        2,\r\n        #region R\r\n        \r\n        3,\r\n        #endregion\r\n    ];\r\n    int[] b = [ // c\r\n        1,\r\n    ];\r\n    int[] c =   // before bracket\r\n      [\r\n        1,\r\n      ];\r\n    void M(\r\n        [A(1), \r\n          // misaligned\r\n         B] int x,\r\n        int y)\r\n    {\r\n        var d = new Dictionary<int, int>\r\n        {\r\n            [1] = 2, \r\n               /* c */\r\n            [3] = 4,\r\n        };\r\n        var e = new X\r\n        {\r\n            A = 1, \r\n              // obj init\r\n            B = 2,\r\n        };\r\n        var f = new X\r\n        {\r\n            Items =\r\n            {\r\n                1, \r\n                  // nested\r\n                2,\r\n            },\r\n        };\r\n    }\r\n}\r\n"
        );
    }
}

#[test]
fn documentation_comment_then_blank_line_then_directive_is_not_rewritten() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401) on Unix (platform newline `\n`).
    // `CodeShapeAnalyzer.OnEndOfLine` resets the indentation after a blank line, so a directive
    // below a `///` comment and a blank line is at column 0: the span keeps its CRLF. Right
    // below the comment it looks indented and the span is rewritten (platform newline).
    {
        let mut options = test_options();
        options.end_of_line = EndOfLine::Preserve;
        options.rewritten_whitespace_newline = Some("\n");
        options.preprocessor_symbols = Some(Vec::new());
        assert_eq!(
            format_str("namespace N\r\n{\r\n    class A { }\r\n    /// <summary>x</summary>\r\n#if NET7\r\n    [Obsolete]\r\n#endif\r\n    class B { }\r\n}\r\n", &options).formatted,
            "namespace N\r\n{\r\n    class A { }\n    /// <summary>x</summary>\r\n#if NET7\r\n    [Obsolete]\r\n#endif\r\n    class B { }\r\n}\r\n"
        );
    }
    {
        let mut options = test_options();
        options.end_of_line = EndOfLine::Preserve;
        options.rewritten_whitespace_newline = Some("\n");
        options.preprocessor_symbols = Some(Vec::new());
        assert_eq!(
            format_str("/// <summary>file</summary>\r\n\r\n#if X\r\nclass Z { }\r\n#endif\r\nclass C\r\n{\r\n    int a;\r\n    /// <summary>x</summary>\r\n\r\n    #region R\r\n    int b;\r\n    #endregion\r\n    /// <summary>x</summary>\r\n    \r\n#pragma warning disable X\r\n    int c;\r\n    /// <summary>x</summary>\r\n    /// <remarks>y</remarks>\r\n\r\n#nullable enable\r\n    int d;\r\n    /// <summary>x</summary>\r\n    // plain\r\n\r\n#if X\r\n    int e;\r\n#endif\r\n    /// <summary>x</summary>\r\n\r\n\r\n#region S\r\n    int f;\r\n#endregion\r\n    /// <summary>x</summary>\r\n\r#if X\r\n    int g;\r\n#endif\r\n}\r\n", &options).formatted,
            "/// <summary>file</summary>\r\n\r\n#if X\r\nclass Z { }\r\n#endif\r\nclass C\r\n{\r\n    int a;\r\n    /// <summary>x</summary>\r\n\r\n    #region R\r\n    int b;\n    #endregion\r\n    /// <summary>x</summary>\r\n\n#pragma warning disable X\r\n    int c;\r\n    /// <summary>x</summary>\r\n    /// <remarks>y</remarks>\r\n\r\n#nullable enable\r\n    int d;\n    /// <summary>x</summary>\r\n    // plain\n\n#if X\r\n    int e;\r\n#endif\r\n    /// <summary>x</summary>\r\n\n\n    #region S\r\n    int f;\n    #endregion\r\n    /// <summary>x</summary>\r\n\n#if X\r\n    int g;\r\n#endif\r\n}\r\n"
        );
    }
}

#[test]
fn complex_trivia_before_a_collection_expression_bracket_is_formatted() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401) on Unix (platform newline `\n`).
    // A collection expression's suppression starts at its `[`: the trivia before it is not
    // suppressed (its whitespace-only lines are emptied, its line breaks rewritten).
    {
        let mut options = test_options();
        options.end_of_line = EndOfLine::Preserve;
        options.rewritten_whitespace_newline = Some("\n");
        options.preprocessor_symbols = Some(Vec::new());
        assert_eq!(
            format_str("class C\r\n{\r\n    int[] c = // before bracket\r\n      \r\n      [\r\n        1,\r\n      ];\r\n    int[] d =\r\n#if X\r\n#endif\r\n      \r\n    [\r\n        1, \r\n        \r\n        // e\r\n      ];\r\n    int[] e = new int[]\r\n#region R\r\n        \r\n    {\r\n        1,\r\n    };\r\n    int[] f =\r\n        // g\r\n        \r\n        [1, 2];\r\n}\r\n", &options).formatted,
            "class C\r\n{\r\n    int[] c = // before bracket\n\n      [\r\n        1,\r\n      ];\r\n    int[] d =\n#if X\r\n#endif\r\n\n    [\r\n        1, \r\n        \r\n        // e\r\n      ];\r\n    int[] e = new int[]\r\n#region R\r\n        \r\n    {\r\n        1,\r\n    };\r\n    int[] f =\n        // g\n\n        [1, 2];\r\n}\r\n"
        );
    }
    {
        let mut options = test_options();
        options.end_of_line = EndOfLine::Preserve;
        options.rewritten_whitespace_newline = Some("\n");
        options.preprocessor_symbols = Some(Vec::new());
        options.indent_style = IndentStyle::Tab;
        assert_eq!(
            format_str("class C\r\n{\r\n    int[] c = // before bracket\r\n      \r\n      [\r\n        1,\r\n      ];\r\n    int[] d =\r\n#if X\r\n#endif\r\n      \r\n    [\r\n        1, \r\n        \r\n        // e\r\n      ];\r\n    int[] e = new int[]\r\n#region R\r\n        \r\n    {\r\n        1,\r\n    };\r\n    int[] f =\r\n        // g\r\n        \r\n        [1, 2];\r\n}\r\n", &options).formatted,
            "class C\r\n{\n\tint[] c = // before bracket\n\n\t  [\n\t\t1,\n\t  ];\n\tint[] d =\n#if X\r\n#endif\r\n\n\t[\n\t\t1, \r\n        \r\n        // e\r\n      ];\n\tint[] e = new int[]\r\n#region R\r\n        \r\n    {\n\t\t1,\n\t};\n\tint[] f =\n\t\t// g\n\n\t\t[1, 2];\r\n}\r\n"
        );
    }
}

#[test]
fn directive_trailing_whitespace_is_trimmed_with_end_of_line_cr() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401): with `end_of_line = cr` the
    // lines end with lone CRs, and the directive's span is still rewritten.
    let mut options = test_options();
    options.end_of_line = EndOfLine::Cr;
    options.rewritten_whitespace_newline = Some("\n");
    options.preprocessor_symbols = Some(Vec::new());
    assert_eq!(
        format_str("class C\r\n{\n    /// <summary>\r\n    /// x\n    /// </summary>\r\n  #if DEBUG  \r\n    int a;\n#endif\r\n    string s = \"\"\"\r\n        raw\n        text\r\n        \"\"\";\r\n    string t = @\"a\r\nb\nc\";\r\n    void M()\r\n    {\n        var x = new[]\n        {\r\n            1, \n              // c\r\n            2,\r\n        };\r\n          // misaligned\n        int y = 1;  \r\n        /* block\r\n           more\n        */\r\n        int z = $\"\"\"\r\n            {y}\n            \"\"\";\r\n    }\r\n}\r\n", &options).formatted,
        "class C\r{\r    /// <summary>\r    /// x\r    /// </summary>\r#if DEBUG\r    int a;\r#endif\r    string s = \"\"\"\r        raw\r        text\r        \"\"\";\r    string t = @\"a\rb\rc\";\r    void M()\r    {\r        var x = new[]\r        {\r            1, \r              // c\r            2,\r        };\r        // misaligned\r        int y = 1;\r        /* block\r           more\r        */\r        int z = $\"\"\"\r            {y}\r            \"\"\";\r    }\r}\r"
    );
}

#[test]
fn trailing_whitespace_before_complex_trivia_in_multi_line_initializers_stays() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401) on Unix (platform newline `\n`).
    // Before a documentation comment or a directive too, not only a comment; not before a
    // collection expression's `[` (outside its suppression).
    {
        let mut options = test_options();
        options.end_of_line = EndOfLine::Preserve;
        options.rewritten_whitespace_newline = Some("\n");
        options.preprocessor_symbols = Some(Vec::new());
        assert_eq!(
            format_str("class C\r\n{\r\n    void M()\r\n    {\r\n        var a = new[]\r\n        {\r\n            1, \r\n             /// f\r\n            2, \r\n#if X\r\n            3,\r\n#endif\r\n            4, \r\n            #region R\r\n            5,\r\n            #endregion\r\n        };\r\n        int[] b = [ \r\n            // c\r\n            1, \r\n            /// d\r\n            2, \r\n            ];\r\n        int[] c = \r\n            // e\r\n            [\r\n            1,\r\n            ];\r\n    }\r\n}\r\n", &options).formatted,
            "class C\r\n{\r\n    void M()\r\n    {\r\n        var a = new[]\r\n        {\r\n            1, \r\n             /// f\r\n            2, \r\n#if X\r\n            3,\r\n#endif\r\n            4, \r\n            #region R\r\n            5,\r\n            #endregion\r\n        };\r\n        int[] b = [ \r\n            // c\r\n            1, \r\n            /// d\r\n            2,\n            ];\r\n        int[] c =\n            // e\n            [\r\n            1,\r\n            ];\r\n    }\r\n}\r\n"
        );
    }
    {
        let mut options = test_options();
        options.end_of_line = EndOfLine::Preserve;
        options.rewritten_whitespace_newline = Some("\n");
        options.preprocessor_symbols = Some(Vec::new());
        options.indent_style = IndentStyle::Tab;
        assert_eq!(
            format_str("class C\r\n{\r\n    void M()\r\n    {\r\n        var a = new[]\r\n        {\r\n            1, \r\n             /// f\r\n            2, \r\n#if X\r\n            3,\r\n#endif\r\n            4, \r\n            #region R\r\n            5,\r\n            #endregion\r\n        };\r\n        int[] b = [ \r\n            // c\r\n            1, \r\n            /// d\r\n            2, \r\n            ];\r\n        int[] c = \r\n            // e\r\n            [\r\n            1,\r\n            ];\r\n    }\r\n}\r\n", &options).formatted,
            "class C\r\n{\n\tvoid M()\n\t{\n\t\tvar a = new[]\n\t\t{\n\t\t\t1, \r\n             /// f\r\n            2, \r\n#if X\r\n            3,\r\n#endif\r\n            4, \r\n            #region R\r\n            5,\r\n            #endregion\r\n        };\n\t\tint[] b = [ \r\n            // c\r\n            1, \r\n            /// d\r\n            2,\n\t\t\t];\n\t\tint[] c =\n\t\t\t// e\n\t\t\t[\n\t\t\t1,\n\t\t\t];\n\t}\r\n}\r\n"
        );
    }
}


#[test]
fn switch_expression_braces_shift_with_a_line_their_anchor_moved() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401). The braces of a switch
    // expression are an alignment block relative to the first token on the line of its first
    // token (`: x switch` continuing a statement): Roslyn indents the arms from that line's
    // place before the anchors, anchors each arm's continuation lines to the arm, then shifts
    // `{`, the arms and `}` by the anchor delta of that line in its last pass
    // (`ApplyBaseTokenIndentationChangesFromTo`), skipping the lines the anchors already moved.
    // A nested switch whose `{` ends an arm's continuation line is indented from that line's
    // place before the anchors too, and moves with the outer shift.
    let options = test_options();
    assert_ws(
        "class C\n{\n    bool M(object x, object yi)\n    {\n        switch (x)\n        {\n            default:\n            {\n                return yi is int\n                           ? false\n                           : x switch\n                             {\n                                 string s when yi is string t =>\n                                     s == t,\n                                 string s =>\n                                     s == \"\",\n                                 _ => throw new System.Exception()\n                             };\n            }\n        }\n    }\n}\n",
        "class C\n{\n    bool M(object x, object yi)\n    {\n        switch (x)\n        {\n            default:\n                {\n                    return yi is int\n                               ? false\n                               : x switch\n                               {\n                                   string s when yi is string t =>\n                                   s == t,\n                                   string s =>\n                                   s == \"\",\n                                   _ => throw new System.Exception()\n                               };\n                }\n        }\n    }\n}\n",
        &options,
    );
    assert_ws_twice(
        "class C\n{\n    bool M(object x, object yi)\n    {\n            return yi is int\n                       ? false\n                       : x switch\n                         {\n                             string s when yi is string t =>\n                                 s == t,\n                             int i =>\n                                 i switch\n                                 {\n                                     1 =>\n                                         true,\n                                     _ => false\n                                 },\n                             _ =>\n                                 F(a =>\n                                     a + 1,\n                                   b),\n                             _ => throw new System.Exception()\n                         };\n    }\n    bool N(object x, object yi)\n    {\n            var r = F(1,\n                      x switch {\n                          string s =>\n                              s == \"\",\n                          _ => false\n                      });\n            var q = yi is int\n                ? false : x switch {\n                    string s =>\n                        s == \"\",\n                    // comment\n                    _ =>\n                        false\n                };\n            return r;\n    }\n    bool O(object x, object yi) =>\n            yi is int\n                ? false\n                : x switch\n                {\n                    string s when s.Length > 0\n                                  && s != \"\" =>\n                        s == \"\",\n                    _ => false\n                };\n}\n",
        "class C\n{\n    bool M(object x, object yi)\n    {\n        return yi is int\n                   ? false\n                   : x switch\n                   {\n                       string s when yi is string t =>\n                               s == t,\n                       int i =>\n                               i switch\n                             {\n                                 1 =>\n                                     true,\n                                 _ => false\n                             },\n                       _ =>\n                               F(a =>\n                                   a + 1,\n                                 b),\n                       _ => throw new System.Exception()\n                   };\n    }\n    bool N(object x, object yi)\n    {\n        var r = F(1,\n                  x switch\n                  {\n                      string s =>\n                          s == \"\",\n                      _ => false\n                  });\n        var q = yi is int\n            ? false : x switch\n            {\n                string s =>\n                    s == \"\",\n                // comment\n                _ =>\n                    false\n            };\n        return r;\n    }\n    bool O(object x, object yi) =>\n            yi is int\n                ? false\n                : x switch\n                {\n                    string s when s.Length > 0\n                                  && s != \"\" =>\n                        s == \"\",\n                    _ => false\n                };\n}\n",
        "class C\n{\n    bool M(object x, object yi)\n    {\n        return yi is int\n                   ? false\n                   : x switch\n                   {\n                       string s when yi is string t =>\n                               s == t,\n                       int i =>\n                               i switch\n                               {\n                                   1 =>\n                                       true,\n                                   _ => false\n                               },\n                       _ =>\n                               F(a =>\n                                   a + 1,\n                                 b),\n                       _ => throw new System.Exception()\n                   };\n    }\n    bool N(object x, object yi)\n    {\n        var r = F(1,\n                  x switch\n                  {\n                      string s =>\n                          s == \"\",\n                      _ => false\n                  });\n        var q = yi is int\n            ? false : x switch\n            {\n                string s =>\n                    s == \"\",\n                // comment\n                _ =>\n                    false\n            };\n        return r;\n    }\n    bool O(object x, object yi) =>\n            yi is int\n                ? false\n                : x switch\n                {\n                    string s when s.Length > 0\n                                  && s != \"\" =>\n                        s == \"\",\n                    _ => false\n                };\n}\n",
        &options,
    );
    let mut options = test_options();
    options.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    assert_ws_twice(
        "class C\n{\n    bool M(object x, object yi)\n    {\n            return yi is int\n                       ? false\n                       : x switch\n                         {\n                             string s when yi is string t =>\n                                 s == t,\n                             int i =>\n                                 i switch\n                                 {\n                                     1 =>\n                                         true,\n                                     _ => false\n                                 },\n                             _ =>\n                                 F(a =>\n                                     a + 1,\n                                   b),\n                             _ => throw new System.Exception()\n                         };\n    }\n    bool N(object x, object yi)\n    {\n            var r = F(1,\n                      x switch {\n                          string s =>\n                              s == \"\",\n                          _ => false\n                      });\n            var q = yi is int\n                ? false : x switch {\n                    string s =>\n                        s == \"\",\n                    // comment\n                    _ =>\n                        false\n                };\n            return r;\n    }\n    bool O(object x, object yi) =>\n            yi is int\n                ? false\n                : x switch\n                {\n                    string s when s.Length > 0\n                                  && s != \"\" =>\n                        s == \"\",\n                    _ => false\n                };\n}\n",
        "class C {\n    bool M(object x, object yi) {\n        return yi is int\n                   ? false\n                   : x switch {\n                       string s when yi is string t =>\n                               s == t,\n                       int i =>\n                               i switch {\n                                 1 =>\n                                     true,\n                                 _ => false\n                             },\n                       _ =>\n                               F(a =>\n                                   a + 1,\n                                 b),\n                       _ => throw new System.Exception()\n                   };\n    }\n    bool N(object x, object yi) {\n        var r = F(1,\n                  x switch {\n                      string s =>\n                          s == \"\",\n                      _ => false\n                  });\n        var q = yi is int\n            ? false : x switch {\n                string s =>\n                    s == \"\",\n                // comment\n                _ =>\n                    false\n            };\n        return r;\n    }\n    bool O(object x, object yi) =>\n            yi is int\n                ? false\n                : x switch {\n                    string s when s.Length > 0\n                                  && s != \"\" =>\n                        s == \"\",\n                    _ => false\n                };\n}\n",
        "class C {\n    bool M(object x, object yi) {\n        return yi is int\n                   ? false\n                   : x switch {\n                       string s when yi is string t =>\n                               s == t,\n                       int i =>\n                               i switch {\n                                   1 =>\n                                       true,\n                                   _ => false\n                               },\n                       _ =>\n                               F(a =>\n                                   a + 1,\n                                 b),\n                       _ => throw new System.Exception()\n                   };\n    }\n    bool N(object x, object yi) {\n        var r = F(1,\n                  x switch {\n                      string s =>\n                          s == \"\",\n                      _ => false\n                  });\n        var q = yi is int\n            ? false : x switch {\n                string s =>\n                    s == \"\",\n                // comment\n                _ =>\n                    false\n            };\n        return r;\n    }\n    bool O(object x, object yi) =>\n            yi is int\n                ? false\n                : x switch {\n                    string s when s.Length > 0\n                                  && s != \"\" =>\n                        s == \"\",\n                    _ => false\n                };\n}\n",
        &options,
    );
    // A comment before the `]` of a collection expression in an arm moves with the `]`.
    let options = test_options();
    assert_ws(
        "class C\n{\n    object M(object x, object yi)\n    {\n            F(a,\n              x switch\n              {\n                  1 =>\n                      2,\n                  _ => y switch\n                  {\n                      2 =>\n                          3,\n                      _ =>\n                          4\n                  }\n              });\n            var z = cond\n                ? 1\n                : x switch\n                {\n                    1 when a ||\n                           b =>\n                        new\n                        {\n                            A = 1\n                        },\n                    2 =>\n                        new[]\n                        {\n                            1\n                        },\n                    3 =>\n                        () =>\n                        {\n                            return 1;\n                        },\n                    _ => 0\n                };\n            return cond\n                       ? x switch\n                         {\n                             1 =>\n                                 2,\n                             _ => 3\n                         }\n                       : (x, y) switch\n                         {\n                             (1, _) =>\n                                 [1,\n                                  2\n                                     // c\n                                 ],\n                             _ => 3\n                         };\n    }\n}\n",
        "class C\n{\n    object M(object x, object yi)\n    {\n        F(a,\n          x switch\n          {\n              1 =>\n                  2,\n              _ => y switch\n              {\n                  2 =>\n                      3,\n                  _ =>\n                      4\n              }\n          });\n        var z = cond\n            ? 1\n            : x switch\n            {\n                1 when a ||\n                       b =>\n                    new\n                    {\n                        A = 1\n                    },\n                2 =>\n                    new[]\n                    {\n                            1\n                    },\n                3 =>\n                    () =>\n                    {\n                        return 1;\n                    }\n                ,\n                _ => 0\n            };\n        return cond\n                   ? x switch\n                   {\n                       1 =>\n                               2,\n                       _ => 3\n                   }\n                   : (x, y) switch\n                   {\n                       (1, _) =>\n                               [1,\n                                  2\n                               // c\n                               ],\n                       _ => 3\n                   };\n    }\n}\n",
        &options,
    );
}

#[test]
fn collection_expression_edge_trivia_is_rewritten_when_the_edge_moves() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401). The token pairs after `[` and
    // before `]` of a multi-line collection expression are not spacing-suppressed: when the
    // first element or the `]` moves with its anchor, Roslyn rewrites the complex trivia
    // before it (`ComplexTrivia.WithIndentation`), dropping the whitespace before each line
    // break and emptying whitespace-only lines. A `]` after a trailing `,` stays, and so does
    // that trivia.
    let options = test_options();
    assert_ws(
        "class C\n{\n      static int[] X =>\n        [ \n            //0\n            1,\n         2 \n   \n            //3\n   \n        ];\n      static int[] Y =>\n        [1,\n         2, \n            //3\n        ];\n      void M()\n      {\n            int[] z = [ \n                // c\n                1, \n                2 /* x */ \n                    // d\n                ];\n      }\n}\n",
        "class C\n{\n    static int[] X =>\n      [\n          //0\n          1,\n         2\n\n      //3\n\n      ];\n    static int[] Y =>\n      [1,\n         2, \n            //3\n        ];\n    void M()\n    {\n        int[] z = [\n            // c\n            1,\n                2 /* x */\n            // d\n            ];\n    }\n}\n",
        &options,
    );
    // In a switch expression arm, the `]` and its comment move by the arm's anchor delta.
    assert_ws(
        "class C\n{\n    object M(object x, object yi)\n    {\n            F(a,\n              x switch\n              {\n                  1 =>\n                      2,\n                  _ => y switch\n                  {\n                      2 =>\n                          3,\n                      _ =>\n                          4\n                  }\n              });\n            var z = cond\n                ? 1\n                : x switch\n                {\n                    1 when a ||\n                           b =>\n                        new\n                        {\n                            A = 1\n                        },\n                    2 =>\n                        new[]\n                        {\n                            1\n                        },\n                    3 =>\n                        () =>\n                        {\n                            return 1;\n                        },\n                    _ => 0\n                };\n            return cond\n                       ? x switch\n                         {\n                             1 =>\n                                 2,\n                             _ => 3\n                         }\n                       : (x, y) switch\n                         {\n                             (1, _) =>\n                                 [1,\n                                  2 \n                                     // c\n                                 ],\n                             _ => 3\n                         };\n    }\n}\n",
        "class C\n{\n    object M(object x, object yi)\n    {\n        F(a,\n          x switch\n          {\n              1 =>\n                  2,\n              _ => y switch\n              {\n                  2 =>\n                      3,\n                  _ =>\n                      4\n              }\n          });\n        var z = cond\n            ? 1\n            : x switch\n            {\n                1 when a ||\n                       b =>\n                    new\n                    {\n                        A = 1\n                    },\n                2 =>\n                    new[]\n                    {\n                            1\n                    },\n                3 =>\n                    () =>\n                    {\n                        return 1;\n                    }\n                ,\n                _ => 0\n            };\n        return cond\n                   ? x switch\n                   {\n                       1 =>\n                               2,\n                       _ => 3\n                   }\n                   : (x, y) switch\n                   {\n                       (1, _) =>\n                               [1,\n                                  2\n                               // c\n                               ],\n                       _ => 3\n                   };\n    }\n}\n",
        &options,
    );
    let mut options = test_options();
    options.indent_size = 2;
    options.indent_braces = true;
    options.indent_case_contents = false;
    options.indent_switch_labels = false;
    options.indent_labels = LabelIndentation::FlushLeft;
    options.indent_case_contents_when_block = false;
    assert_ws(
        "class C\n{\n    static int[] X =>\n        [1,\n         2 \n            //3\n        ];\n}\n",
        "class C\n  {\n  static int[] X =>\n      [1,\n         2\n      //3\n      ];\n  }\n",
        &options,
    );
}

#[test]
fn collection_expression_edge_trivia_with_directives_and_comments_is_rewritten() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401). Whatever the trivia before a
    // moved edge holds (documentation comments, multi-line comments, directives, disabled
    // text), Roslyn rewrites it: comments go to the edge token's column, `#region` and
    // `#endregion` to the base indentation of their position (the expression's contents),
    // other directives to column 0. Inside a nested collection expression, nothing changes.
    let mut options = test_options();
    options.preprocessor_symbols = Some(Vec::new());
    assert_ws(
        "class C\n{\n      void M()\n      {\n            int[] a = [ \n              /// d\n                1,\n                2 \n                ];\n            int[] b = \n                [ \n#if X\n                1,\n#endif\n                2 \n                    #region r\n                    #endregion\n                ];\n            int[][] c = [ \n                    // x\n                    [1, \n                     2 \n                    // y\n                    ],\n                [3] \n                   /* z */ \n                ];\n            F([ \n                  // p\n                  1 \n                  /* q\n                     r */\n              ]);\n            int[] d = [\t\n\t\t\t\t// t\n\t\t\t\t1\t\n\t\t\t\t];\n      }\n}\n",
        "class C\n{\n    void M()\n    {\n        int[] a = [\n            /// d\n            1,\n                2\n            ];\n        int[] b =\n            [\n#if X\n                1,\n#endif\n            2\n            #region r\n            #endregion\n            ];\n        int[][] c = [\n                // x\n                [1,\n                     2 \n                    // y\n                    ],\n                [3]\n            /* z */\n            ];\n        F([\n              // p\n              1\n          /* q\n             r */\n          ]);\n        int[] d = [\n            // t\n            1\n            ];\n    }\n}\n",
        &options,
    );
    assert_ws(
        "class C\n{\n      object M()\n      {\n            int[] b = \n                [ \n                    #region r\n                    // c \n                1,\n                2 \n                    #endregion\n                ];\n            return x switch\n                   {\n                       1 =>\n                           [ \n                              #region r\n                              1,\n                              2 \n                              #endregion\n   \n                           ],\n                       _ => [ \n#if X\n                              1\n#endif\n                            ]\n                   };\n      }\n}\n",
        "class C\n{\n    object M()\n    {\n        int[] b =\n            [\n            #region r\n            // c \n            1,\n                2\n            #endregion\n            ];\n        return x switch\n        {\n            1 =>\n                [\n                #region r\n                   1,\n                              2\n                #endregion\n\n                ],\n            _ => [\n#if X\n                              1\n#endif\n                 ]\n        };\n    }\n}\n",
        &options,
    );
    options.indent_size = 2;
    assert_ws(
        "class C\n{\n      void M()\n      {\n            int[] a = [ \n              /// d\n                1,\n                2 \n                ];\n            int[] b = \n                [ \n#if X\n                1,\n#endif\n                2 \n                    #region r\n                    #endregion\n                ];\n            int[][] c = [ \n                    // x\n                    [1, \n                     2 \n                    // y\n                    ],\n                [3] \n                   /* z */ \n                ];\n            F([ \n                  // p\n                  1 \n                  /* q\n                     r */\n              ]);\n            int[] d = [\t\n\t\t\t\t// t\n\t\t\t\t1\t\n\t\t\t\t];\n      }\n}\n",
        "class C\n{\n  void M()\n  {\n    int[] a = [\n        /// d\n        1,\n                2\n        ];\n    int[] b =\n        [\n#if X\n                1,\n#endif\n        2\n      #region r\n      #endregion\n        ];\n    int[][] c = [\n            // x\n            [1,\n                     2 \n                    // y\n                    ],\n                [3]\n        /* z */\n        ];\n    F([\n          // p\n          1\n      /* q\n         r */\n      ]);\n    int[] d = [\n        // t\n        1\n        ];\n  }\n}\n",
        &options,
    );
    assert_ws(
        "class C\n{\n      void M()\n      {\n            int[] b = \n                [1,\n                2\n                    #region r\n                    #endregion\n                ];\n            int[] c = [1,\n                2\n                    #region r\n                    #endregion\n                ];\n      }\n}\n",
        "class C\n{\n  void M()\n  {\n    int[] b =\n        [1,\n                2\n      #region r\n      #endregion\n        ];\n    int[] c = [1,\n                2\n      #region r\n      #endregion\n        ];\n  }\n}\n",
        &options,
    );
}

#[test]
fn switch_arms_starting_with_a_property_pattern_in_a_combinator_get_indented_braces() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401). With `csharp_indent_braces`, an
    // arm whose first token is a property pattern's `{` is a level deeper, also when that
    // pattern is the left operand of `or` / `and` (not after `not` or `(`).
    let mut options = test_options();
    options.indent_braces = true;
    assert_ws(
        "class C\n{\n    int M(V v)\n    {\n        return v switch\n        {\n            { Major: 1 } => 1,\n            { Major: > 9 } or { Major: 9 } => 2,\n            ({ Major: 3 }) => 3,\n            not { Major: 4 } => 4,\n            { Major: 5 } and { Minor: 2 } => 5,\n            { } x when x.A => 6,\n            _ => 0,\n        };\n    }\n}\n",
        "class C\n    {\n    int M(V v)\n        {\n        return v switch\n            {\n                    { Major: 1 } => 1,\n                    { Major: > 9 } or { Major: 9 } => 2,\n                ({ Major: 3 }) => 3,\n                not { Major: 4 } => 4,\n                    { Major: 5 } and { Minor: 2 } => 5,\n                    { } x when x.A => 6,\n                _ => 0,\n                };\n        }\n    }\n",
        &options,
    );
    assert_ws(
        "class C\n{\n    int M(V v)\n    {\n        return v switch\n        {\n            // c\n            { Major: > 9 } or { Major: 9 } => 2,\n            { Major: > 9 } or\n                { Major: 9 } => 3,\n            { Major: > 9,\n              Minor: 1 } or { Major: 9 } => 4,\n            { Major: > 9 } and not { Minor: 3 } when v.X =>\n                5,\n            { A: { B: 1 } or { B: 2 } } or null => 6,\n            ({ Major: 3 }) or { Major: 4 } => 7,\n            _ => 0,\n        };\n    }\n    bool N(V v) => v is { Major: > 9 } or { Major: 9 };\n}\n",
        "class C\n    {\n    int M(V v)\n        {\n        return v switch\n            {\n                // c\n                    { Major: > 9 } or { Major: 9 } => 2,\n                    { Major: > 9 } or\n                        { Major: 9 } => 3,\n                    {\n                        Major: > 9,\n                        Minor: 1\n                        } or { Major: 9 } => 4,\n                    { Major: > 9 } and not { Minor: 3 } when v.X =>\n                        5,\n                    { A: { B: 1 } or { B: 2 } } or null => 6,\n                ({ Major: 3 }) or { Major: 4 } => 7,\n                _ => 0,\n                };\n        }\n    bool N(V v) => v is { Major: > 9 } or { Major: 9 };\n    }\n",
        &options,
    );
    options.indent_size = 2;
    assert_ws(
        "class C\n{\n    int M(V v)\n    {\n        return v switch\n        {\n            // c\n            { Major: > 9 } or { Major: 9 } => 2,\n            { Major: > 9 } or\n                { Major: 9 } => 3,\n            { Major: > 9,\n              Minor: 1 } or { Major: 9 } => 4,\n            { Major: > 9 } and not { Minor: 3 } when v.X =>\n                5,\n            { A: { B: 1 } or { B: 2 } } or null => 6,\n            ({ Major: 3 }) or { Major: 4 } => 7,\n            _ => 0,\n        };\n    }\n    bool N(V v) => v is { Major: > 9 } or { Major: 9 };\n}\n",
        "class C\n  {\n  int M(V v)\n    {\n    return v switch\n      {\n        // c\n          { Major: > 9 } or { Major: 9 } => 2,\n          { Major: > 9 } or\n            { Major: 9 } => 3,\n          {\n            Major: > 9,\n            Minor: 1\n            } or { Major: 9 } => 4,\n          { Major: > 9 } and not { Minor: 3 } when v.X =>\n              5,\n          { A: { B: 1 } or { B: 2 } } or null => 6,\n        ({ Major: 3 }) or { Major: 4 } => 7,\n        _ => 0,\n        };\n    }\n  bool N(V v) => v is { Major: > 9 } or { Major: 9 };\n  }\n",
        &options,
    );
}

#[test]
fn collection_expression_close_after_a_trailing_comma_shifts_after_a_shifted_close() {
    // Verified with `dotnet format whitespace` (SDK 10.0.401). A collection expression's
    // alignment block is relative to the first token on the line of the token before `[`:
    // after `],\n[` that is the `]` of the collection before, which its own block shifted
    // earlier in the last pass (blocks go in start order), so this `]` after a trailing `,`
    // shifts by the same delta.
    let mut options = test_options();
    assert_ws(
        "class C\n{\n\t\tstatic (int[] a, int[] b) G() =>\n\t\t(\n\t\t\t[\n\t\t\t\t1,\n\t\t\t],\n\t\t\t[\n\t\t\t\t2,\n\t\t\t\t3,\n\t\t\t],\n\t\t\t[\n\t\t\t\t4\n\t\t\t]\n\t\t);\n\t\tvoid M()\n\t\t{\n\t\t\t\tF(\n\t\t\t\t\t[\n\t\t\t\t\t\t1,\n\t\t\t\t\t], [\n\t\t\t\t\t\t2,\n\t\t\t\t\t]);\n\t\t}\n}\n",
        "class C\n{\n    static (int[] a, int[] b) G() =>\n    (\n        [\n            1,\n        ],\n        [\n            2,\n                3,\n        ],\n        [\n            4\n        ]\n    );\n    void M()\n    {\n        F(\n            [\n                1,\n                    ], [\n                2,\n                    ]);\n    }\n}\n",
        &options,
    );
    options.indent_size = 2;
    assert_ws(
        "class C\n{\n\t\tstatic (int[] a, int[] b) G() =>\n\t\t(\n\t\t\t[\n\t\t\t\t1,\n\t\t\t],\n\t\t\t[\n\t\t\t\t2,\n\t\t\t\t3,\n\t\t\t],\n\t\t\t[\n\t\t\t\t4\n\t\t\t]\n\t\t);\n\t\tvoid M()\n\t\t{\n\t\t\t\tF(\n\t\t\t\t\t[\n\t\t\t\t\t\t1,\n\t\t\t\t\t], [\n\t\t\t\t\t\t2,\n\t\t\t\t\t]);\n\t\t}\n}\n",
        "class C\n{\n  static (int[] a, int[] b) G() =>\n  (\n      [\n          1,\n      ],\n      [\n          2,\n                3,\n      ],\n      [\n          4\n      ]\n  );\n  void M()\n  {\n    F(\n        [\n            1,\n                    ], [\n            2,\n                    ]);\n  }\n}\n",
        &options,
    );
}

#[test]
fn indent_braces_indents_the_first_of_several_property_patterns_starting_an_arm() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401; linq2db
    // PostgreSQLProviderDetector under `indent_size = 2`): `IndentUserSettingsFormattingRule`
    // indents the `{` of every property pattern clause by an indent block over the brace, so an
    // arm starting with `{` is one level right of the other arms, also when a binary pattern
    // holds several property patterns (`{ } or { }`).
    let mut options = test_options();
    options.indent_size = 2;
    options.indent_braces = true;
    let input = "class C\n{\n    int M(V v)\n    {\n        return v switch\n        {\n            { Major: >= 19 } => 1,\n            { Major: > 9 } or { Major: 9, Minor: > 4 } => 2,\n            { Major: > 9 } and { Minor: 3 } => 3,\n            not { Major: 3 } => 4,\n            ({ Major: 3 }) => 5,\n            { } or { } when true => 6,\n            V { Major: 3 } => 8,\n            { } or null => 9,\n            _ => 0,\n        };\n    }\n}\n";
    let expected = "class C\n  {\n  int M(V v)\n    {\n    return v switch\n      {\n          { Major: >= 19 } => 1,\n          { Major: > 9 } or { Major: 9, Minor: > 4 } => 2,\n          { Major: > 9 } and { Minor: 3 } => 3,\n        not { Major: 3 } => 4,\n        ({ Major: 3 }) => 5,\n          { } or { } when true => 6,\n        V { Major: 3 } => 8,\n          { } or null => 9,\n        _ => 0,\n        };\n    }\n  }\n";
    assert_ws(input, expected, &options);
}

#[test]
fn collection_close_bracket_follows_the_close_bracket_before_its_base_token() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401; linq2db ClickHouseTests and
    // LoadWithTests under `indent_size = 2`): the `]` of a multi-line collection expression
    // after a trailing `,` is only moved by the last pass, with the alignment block relative to
    // the first token on the line of the token before `[`. For the second element of a tuple,
    // that line starts with the first element's `]`, which the same pass moved earlier
    // (`previousChangesMap`): the second `]` moves by the same delta.
    let mut options = test_options();
    options.indent_size = 2;
    let input = "class C\n{\n    static (A[] a, B[] b, B[] c) G1() =>\n    (\n        [\n            1,\n            2,\n        ],\n        [\n            3,\n            4,\n        ],\n        [\n            5,\n            6,\n        ]\n    );\n}\n";
    let expected = "class C\n{\n  static (A[] a, B[] b, B[] c) G1() =>\n  (\n      [\n          1,\n            2,\n      ],\n      [\n          3,\n            4,\n      ],\n      [\n          5,\n            6,\n      ]\n  );\n}\n";
    assert_ws(input, expected, &options);
}

#[test]
fn collection_edges_in_a_multi_line_attributed_parameter_keep_their_column() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401; linq2db ConversionTypeTests under
    // `indent_size = 2`): the first element and the `]` of a multi-line collection expression
    // move with their anchor because the collection's suppress operation is looked up
    // edge-exclusively, but inside a parameter whose attributes span several lines the
    // parameter's own suppress operation covers those pairs: they keep their column.
    let mut options = test_options();
    options.indent_size = 8;
    let input = "class C\n{\n    [Test]\n    public void T([DataSources([\n            A.B,\n            A.C\n        ])] string context,\n        [Values] bool x)\n    {\n    }\n\n    [DataSources([\n            A.B,\n            A.C\n        ])]\n    public void U() { }\n}\n";
    let expected = "class C\n{\n        [Test]\n        public void T([DataSources([\n            A.B,\n            A.C\n        ])] string context,\n            [Values] bool x)\n        {\n        }\n\n        [DataSources([\n                A.B,\n            A.C\n            ])]\n        public void U() { }\n}\n";
    assert_ws(input, expected, &options);
}

#[test]
fn comma_after_a_comment_in_an_initializer_moves_with_its_anchor_phase_delta() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401; linq2db GroupByTests under
    // `indent_size = 2`): a `,` starting a line in an object initializer has no line operation
    // and is anchored to the line of the creation expression. It moves by the delta that line
    // has in the anchor phase: a `select new T` clause of a nested query is then where its
    // first-pass line operation put it (from the outer `from`'s original column), and a
    // statement in a lambda body has not been shifted with the body yet. The last pass does
    // not move the `,` again.
    let mut options = test_options();
    options.indent_size = 2;
    let input = "class C\n{\n    void M()\n    {\n        var a =\n            from e in\n                from c in Child\n                select new\n                {\n                    RandValue = rand//.Next(5)\n                    , c.ParentID\n                }\n            select e;\n        Run(x =>\n            {\n                var q = new T\n                {\n                    A = 1 // c\n                    ,\n                    B = 2\n                };\n            });\n        Run(x => new T\n            {\n                A = 1 // c\n                ,\n                B = 2\n            });\n        var r = Items.Select(x =>\n                    new T\n                    {\n                        A = 1 // c\n                        ,\n                        B = 2\n                    });\n        var s = from e in\n                    from c in Child\n                    select new T { A = 1 // c\n                        , B = 2 }\n                select e;\n    }\n}\n";
    let expected = "class C\n{\n  void M()\n  {\n    var a =\n        from e in\n          from c in Child\n          select new\n          {\n            RandValue = rand//.Next(5)\n                  ,\n            c.ParentID\n          }\n        select e;\n    Run(x =>\n        {\n          var q = new T\n          {\n            A = 1 // c\n                  ,\n            B = 2\n          };\n        });\n    Run(x => new T\n    {\n      A = 1 // c\n            ,\n      B = 2\n    });\n    var r = Items.Select(x =>\n                new T\n                {\n                  A = 1 // c\n                    ,\n                  B = 2\n                });\n    var s = from e in\n              from c in Child\n              select new T\n              {\n                A = 1 // c\n                  ,\n                B = 2\n              }\n            select e;\n  }\n}\n";
    assert_ws(input, expected, &options);
}

#[test]
fn brace_constructs_in_a_condition_continuation_place_their_own_lines() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401; linq2db
    // SelectQueryOptimizerVisitor under `indent_size = 2`): a line continuing the condition of
    // `if (`, `while (`, `} while (`, `switch (` or `using (` after a line break has no line
    // operation and moves with the statement's anchor, but the lines of a brace construct
    // nested in it keep their own rules: a lambda body's statements and `}` are placed from its
    // `{` (itself anchored), a switch expression's or an initializer's braces align with the
    // line where it starts.
    let input = "class C\n{\n    bool M()\n    {\n        if (\n            Items.Any(delegate (int gi)\n                {\n                    return false;\n                })\n        )\n            return true;\n        if (\n            x switch\n                {\n                    1 => true,\n                    _ => false\n                }\n        )\n            return true;\n        if (\n            new T\n                {\n                    A = 1,\n                    B = 2\n                }.Ok\n        )\n            return true;\n        if (\n            Items.Any(gi =>\n                {\n                    if (gi)\n                    {\n                        return false;\n                    }\n                    // comment\n                    return F(a,\n                        b);\n                })\n        )\n            return true;\n        while (a &&\n            Items.Any(gi =>\n                {\n                    return false;\n                }))\n            return true;\n        do\n        {\n        } while (\n            Items.Any(gi =>\n                {\n                    return false;\n                }));\n        switch (\n            Items.Any(gi =>\n                {\n                    return false;\n                }))\n        {\n        }\n        using (\n            Items.Any(gi =>\n                {\n                    return false;\n                }))\n        {\n        }\n        return true;\n    }\n}\n";
    let mut options = test_options();
    options.indent_size = 8;
    assert_ws(input, "class C\n{\n        bool M()\n        {\n                if (\n                    Items.Any(delegate (int gi)\n                        {\n                                return false;\n                        })\n                )\n                        return true;\n                if (\n                    x switch\n                    {\n                            1 => true,\n                            _ => false\n                    }\n                )\n                        return true;\n                if (\n                    new T\n                    {\n                            A = 1,\n                            B = 2\n                    }.Ok\n                )\n                        return true;\n                if (\n                    Items.Any(gi =>\n                        {\n                                if (gi)\n                                {\n                                        return false;\n                                }\n                                // comment\n                                return F(a,\n                            b);\n                        })\n                )\n                        return true;\n                while (a &&\n                    Items.Any(gi =>\n                        {\n                                return false;\n                        }))\n                        return true;\n                do\n                {\n                } while (\n                    Items.Any(gi =>\n                        {\n                                return false;\n                        }));\n                switch (\n                    Items.Any(gi =>\n                        {\n                                return false;\n                        }))\n                {\n                }\n                using (\n                    Items.Any(gi =>\n                        {\n                                return false;\n                        }))\n                {\n                }\n                return true;\n        }\n}\n", &options);
    options.indent_size = 2;
    options.new_line_before_open_brace = NewLineBeforeOpenBrace::none();
    assert_ws(input, "class C {\n  bool M() {\n    if (\n        Items.Any(delegate (int gi) {\n          return false;\n        })\n    )\n      return true;\n    if (\n        x switch {\n          1 => true,\n          _ => false\n        }\n    )\n      return true;\n    if (\n        new T {\n          A = 1,\n          B = 2\n        }.Ok\n    )\n      return true;\n    if (\n        Items.Any(gi => {\n          if (gi) {\n            return false;\n          }\n          // comment\n          return F(a,\n                  b);\n        })\n    )\n      return true;\n    while (a &&\n        Items.Any(gi => {\n          return false;\n        }))\n      return true;\n    do {\n    } while (\n        Items.Any(gi => {\n          return false;\n        }));\n    switch (\n        Items.Any(gi => {\n          return false;\n        })) {\n    }\n    using (\n        Items.Any(gi => {\n          return false;\n        })) {\n    }\n    return true;\n  }\n}\n", &options);
}

#[test]
fn lines_after_a_format_restore_are_placed_from_the_kept_line() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401; ILSpy TupleTests under the
    // `indent_size = 2` battery): the whitespace touching a `#pragma warning disable format`
    // region keeps its text, also the indentation of the first line after `restore`. The lines
    // Roslyn places relative to that line (the `{` of a lambda opened on it, a continuation of
    // its statement) take its kept column, not the one it would have had.
    let input = "class C\n{\n\tpublic (string, Action) T => (null, () => {\n#pragma warning disable format\n\t\t});\n#pragma warning restore format\n\n\tpublic object N => ((string)null, (Action)(() => {\n#pragma warning disable format\n\t\t}));\n#pragma warning restore format\n\n\tvoid M()\n\t{\n#pragma warning disable format\n\t\t\tint x =  1;\n#pragma warning restore format\n\t\t\tvar y = F(a,\n\t\t\t\tb);\n\t\t\tRun(() =>\n\t\t\t{\n\t\t\t\tG();\n\t\t\t});\n\t}\n}\n";
    let mut options = test_options();
    assert_ws(input, "class C\n{\n    public (string, Action) T => (null, () =>\n    {\n#pragma warning disable format\n\t\t});\n#pragma warning restore format\n\n\tpublic object N => ((string)null, (Action)(() =>\n    {\n#pragma warning disable format\n\t\t}));\n#pragma warning restore format\n\n\tvoid M()\n    {\n#pragma warning disable format\n\t\t\tint x =  1;\n#pragma warning restore format\n\t\t\tvar y = F(a,\n                b);\n        Run(() =>\n        {\n            G();\n        });\n    }\n}\n", &options);
    options.indent_size = 8;
    assert_ws(input, "class C\n{\n        public (string, Action) T => (null, () =>\n        {\n#pragma warning disable format\n\t\t});\n#pragma warning restore format\n\n\tpublic object N => ((string)null, (Action)(() =>\n    {\n#pragma warning disable format\n\t\t}));\n#pragma warning restore format\n\n\tvoid M()\n        {\n#pragma warning disable format\n\t\t\tint x =  1;\n#pragma warning restore format\n\t\t\tvar y = F(a,\n                b);\n                Run(() =>\n                {\n                        G();\n                });\n        }\n}\n", &options);
}

#[test]
fn clause_keyword_left_to_its_anchor_in_a_lambda_body_takes_the_anchor_phase_delta() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): with
    // `csharp_new_line_before_else/catch = false`, an `else` or `catch` kept on its own line by
    // a comment has no line operation and moves with its anchor, the `if` or `try`, by the delta
    // that statement has in the anchor phase. In a lambda body, the statement was placed from
    // the original column of the body's `{` and only shifted with it in the last pass, which
    // does not move the already moved keyword (nor its comment).
    let input = "class C\n{\n    void M()\n    {\n        Run(() =>\n        {\n            if (a)\n            {\n                F();\n            }\n            // comment\n            else\n            {\n                G();\n            }\n            try\n            {\n                F();\n            }\n            // comment\n            catch (E e)\n            {\n                G();\n            }\n        });\n    }\n}\n";
    let mut options = test_options();
    options.indent_size = 2;
    options.new_line_before_else = false;
    options.new_line_before_catch = false;
    assert_ws(input, "class C\n{\n  void M()\n  {\n    Run(() =>\n    {\n      if (a)\n      {\n        F();\n      }\n          // comment\n          else\n      {\n        G();\n      }\n      try\n      {\n        F();\n      }\n          // comment\n          catch (E e)\n      {\n        G();\n      }\n    });\n  }\n}\n", &options);
}

#[test]
fn queries_in_a_header_continuation_inside_a_lambda_body_keep_their_clause_rules() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): in `foreach (var z in\n    from
    // x ...` (or an `if`/`while` condition) only the query's first `from` continues the header
    // and moves with the statement's anchor-phase delta. Its clauses have line operations and
    // the query's alignment block: in a lambda body, they are placed from `from`'s original
    // column and shifted with the body in the last pass. A nested query after `in` is one
    // level past the outer `from`'s original column, then shifted with the body too.
    let input = "class C\n{\n    void M()\n    {\n        Run(() =>\n        {\n            foreach (var z in\n                from x in xs\n                where x > 1 &&\n                    x < 5\n                let y = x\n                orderby y\n                select x)\n            {\n                F(z);\n            }\n            if (\n                (from x in xs\n                 where x > 1\n                 select x).Any())\n                F();\n            while (Any(\n                from x in xs\n                where x > 1\n                select x))\n                F();\n            foreach (var z in from x in xs\n                              where x > 1\n                              select x)\n            {\n            }\n            foreach (var z in\n                from x in\n                    from w in ws\n                    select w\n                select x into q\n                select q)\n            {\n            }\n        });\n        foreach (var z in\n            from x in xs\n            where x > 1\n            select x)\n        {\n        }\n    }\n}\n";
    let mut options = test_options();
    options.indent_size = 2;
    assert_eq!(format_str(input, &options).formatted, "class C\n{\n  void M()\n  {\n    Run(() =>\n    {\n      foreach (var z in\n              from x in xs\n            where x > 1 &&\n                x < 5\n            let y = x\n            orderby y\n            select x)\n      {\n        F(z);\n      }\n      if (\n              (from x in xs\n             where x > 1\n             select x).Any())\n        F();\n      while (Any(\n              from x in xs\n            where x > 1\n            select x))\n        F();\n      foreach (var z in from x in xs\n                        where x > 1\n                        select x)\n      {\n      }\n      foreach (var z in\n              from x in\n              from w in ws\n              select w\n            select x into q\n            select q)\n      {\n      }\n    });\n    foreach (var z in\n        from x in xs\n        where x > 1\n        select x)\n    {\n    }\n  }\n}\n");
    options.indent_size = 8;
    assert_eq!(format_str(input, &options).formatted, "class C\n{\n        void M()\n        {\n                Run(() =>\n                {\n                        foreach (var z in\n                    from x in xs\n                        where x > 1 &&\n                            x < 5\n                        let y = x\n                        orderby y\n                        select x)\n                        {\n                                F(z);\n                        }\n                        if (\n                    (from x in xs\n                         where x > 1\n                         select x).Any())\n                                F();\n                        while (Any(\n                    from x in xs\n                        where x > 1\n                        select x))\n                                F();\n                        foreach (var z in from x in xs\n                                          where x > 1\n                                          select x)\n                        {\n                        }\n                        foreach (var z in\n                    from x in\n                                from w in ws\n                                select w\n                        select x into q\n                        select q)\n                        {\n                        }\n                });\n                foreach (var z in\n                    from x in xs\n                    where x > 1\n                    select x)\n                {\n                }\n        }\n}\n");
}

#[test]
fn joined_clause_header_lines_follow_the_keyword_when_the_close_brace_is_split_off() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401): with
    // `csharp_new_line_before_catch/else = false`, a `catch` or `else` that started a line is
    // joined to the `}` before it. The lines continuing its header are anchored to the keyword
    // (a catch block's anchor starts at `catch`; the `if` of an `else if` is on its line), so they
    // move by the keyword's column change, also when that `}` shared a line with a statement
    // (`+ d; }`) and is moved to its own line first.
    let mut options = test_options();
    options.new_line_before_catch = false;
    options.new_line_before_else = false;
    assert_eq!(format_str("class C\n{\n    void M()\n    {\n        Run(() =>\n        {\n            try { F(a,\n                    b); }\n            catch (E e) when (a ||\n                              b)\n            {\n            }\n        });\n        if (x) { y = a\n            + d; }\n        else if (a ||\n                 b && F(() =>\n                     1))\n            G();\n        try { y = a\n            + d; }\n        catch (E e)\n            when (e != null)\n        {\n        }\n    }\n}\n", &options).formatted, "class C\n{\n    void M()\n    {\n        Run(() =>\n        {\n            try\n            {\n                F(a,\n                    b);\n            } catch (E e) when (a ||\n                                b)\n            {\n            }\n        });\n        if (x)\n        {\n            y = a\n            + d;\n        } else if (a ||\n                   b && F(() =>\n                       1))\n            G();\n        try\n        {\n            y = a\n            + d;\n        } catch (E e)\n              when (e != null)\n        {\n        }\n    }\n}\n");
    assert_eq!(format_str("class C\n{\n    void M()\n    {\n        try { var x = a +\n                  d; }\n        catch (E e) when (a ||\n                          b)\n        {\n        }\n        try\n        {\n            F(); }\n            catch (E e) when (a ||\n                b)\n        {\n        }\n        try\n        {\n            var y = a\n                + d; } catch (E e) when (a ||\n                        b)\n        {\n        }\n        if (x) { y = a\n            + d; }\n        else if (a ||\n            b)\n        {\n        }\n    }\n}\n", &options).formatted, "class C\n{\n    void M()\n    {\n        try\n        {\n            var x = a +\n                  d;\n        } catch (E e) when (a ||\n                            b)\n        {\n        }\n        try\n        {\n            F();\n        } catch (E e) when (a ||\n              b)\n        {\n        }\n        try\n        {\n            var y = a\n                + d;\n        } catch (E e) when (a ||\n                        b)\n        {\n        }\n        if (x)\n        {\n            y = a\n            + d;\n        } else if (a ||\n              b)\n        {\n        }\n    }\n}\n");
}

#[test]
fn a_block_opened_by_a_kept_brace_is_indented_by_nesting_levels() {
    // Checked with `dotnet format whitespace` (SDK 10.0.401; YamlDotNet YamlSerializable under
    // the `indent_size = 2` + `csharp_indent_braces` battery): a `{` touching a
    // `#pragma warning disable format` (or `IDE0055`) region keeps its column, but the pair
    // after it is formatted: its block's contents and `}` get the levels of the indent blocks
    // around them (no base token), not a column relative to the kept `{`. A lambda in it is
    // still placed from its own line.
    let input = "class C\n{\n#pragma warning disable IDE0055\n        public C(int x)\n#pragma warning restore IDE0055\n        {\n        }\n\n    void K()\n    {\n#pragma warning disable format\n          if (a) {\n#pragma warning restore format\n          H();\n          }\n#pragma warning disable format\n          if (a)\n#pragma warning restore format\n          {\n          F(() =>\n          {\n          G();\n          });\n          }\n    }\n}\n";
    let mut options = test_options();
    assert_ws(input, "class C\n{\n#pragma warning disable IDE0055\n        public C(int x)\n#pragma warning restore IDE0055\n        {\n    }\n\n    void K()\n    {\n#pragma warning disable format\n          if (a) {\n#pragma warning restore format\n          H();\n        }\n#pragma warning disable format\n          if (a)\n#pragma warning restore format\n          {\n            F(() =>\n            {\n                G();\n            });\n        }\n    }\n}\n", &options);
    options.indent_size = 2;
    options.indent_braces = true;
    assert_ws(input, "class C\n  {\n#pragma warning disable IDE0055\n        public C(int x)\n#pragma warning restore IDE0055\n        {\n    }\n\n  void K()\n    {\n#pragma warning disable format\n          if (a) {\n#pragma warning restore format\n          H();\n      }\n#pragma warning disable format\n          if (a)\n#pragma warning restore format\n          {\n      F(() =>\n      {\n        G();\n      });\n      }\n    }\n  }\n", &options);
}

#[test]
fn a_query_cast_on_the_line_before_keeps_its_clauses_together() {
    // Verified with `dotnet format whitespace`: `(T)` then a query on the next lines is a cast
    // of the whole query (no missing token before its second clause, so no blank line when
    // the indentation changes).
    let mut options = test_options();
    options.indent_style = IndentStyle::Tab;
    let input = "class C\n{\n    void M()\n    {\n        var app = (T<int>)\n            from _1 in reset()\n            from _2 in innerLoop(3)\n            select r;\n    }\n}\n";
    let expected = "class C\n{\n\tvoid M()\n\t{\n\t\tvar app = (T<int>)\n\t\t\tfrom _1 in reset()\n\t\t\tfrom _2 in innerLoop(3)\n\t\t\tselect r;\n\t}\n}\n";
    assert_ws(input, expected, &options);
}

#[test]
fn a_query_operand_of_any_operator_is_the_whole_query() {
    // Verified with `dotnet format whitespace`: Roslyn reads a query at any precedence, so the
    // clauses of a query after `+`, `await` or `!` are aligned with its `from`.
    let input = "class C\n{\n    async void M()\n    {\n        var a = b ??\n            from x in xs\n            from y in ys\n            select y;\n        var c = d + from x in xs\n            from y in ys\n            select y;\n        var e = await from x in xs\n            from y in ys\n            select y;\n        var f = !from x in xs\n            from y in ys\n            select y;\n        var g = h is T && from x in xs\n            where x\n            select y;\n    }\n}\n";
    let expected = "class C\n{\n    async void M()\n    {\n        var a = b ??\n            from x in xs\n            from y in ys\n            select y;\n        var c = d + from x in xs\n                    from y in ys\n                    select y;\n        var e = await from x in xs\n                      from y in ys\n                      select y;\n        var f = !from x in xs\n                 from y in ys\n                 select y;\n        var g = h is T && from x in xs\n                          where x\n                          select y;\n    }\n}\n";
    assert_ws(input, expected, &test_options());
}

// =============================================================================
// `FormatMode::CodeStyle` (`csfmt style` = `dotnet format style`). Every expected output
// below is what `dotnet format style` (SDK 10.0.401, macOS) wrote for the input in a
// `net10.0` project with the listed `.editorconfig` lines.
// =============================================================================

/// Options as a `.editorconfig` with `indent_style = space`, `indent_size = 4` and
/// `lines` (`key = value` separated by `\n`) gives them, with the platform newline of
/// macOS for rewritten whitespace (like the CLI on macOS).
fn code_style_options(lines: &str) -> FormatOptions {
    let mut o = FormatOptions::default();
    o.apply_property("indent_style", "space");
    o.apply_property("indent_size", "4");
    for line in lines.split('\n').filter(|l| !l.trim().is_empty()) {
        let (k, v) = line.split_once('=').expect("key = value");
        o.apply_property(k.trim(), v.trim());
    }
    o.rewritten_whitespace_newline = Some("\n");
    o.preprocessor_symbols = Some(Vec::new());
    o
}

fn assert_code_style(input: &str, expected: &str, lines: &str) {
    let options = code_style_options(lines);
    let first = format_str_with_mode(input, &options, FormatMode::CodeStyle);
    assert_eq!(first.formatted, expected, "code style output mismatch");
    assert_eq!(apply_edits(input, first.edits.clone()), first.formatted);
    let second = format_str_with_mode(&first.formatted, &options, FormatMode::CodeStyle);
    assert_eq!(second.formatted, first.formatted, "code style is not idempotent");
}

#[test]
fn code_style_organizes_imports_and_fixes_line_ends_of_the_whole_document() {
    assert_code_style(
        "using Zed;\nusing System;\nusing Alpha;\n\nnamespace N\n{\n    class C   {\n        void M( ) { int x=1;   }\n    }\n}\nnamespace Zed { class Z {} }\nnamespace Alpha { class A {} }\n",
        "using System;\r\nusing Alpha;\r\nusing Zed;\r\n\r\nnamespace N\r\n{\r\n    class C   {\r\n        void M( ) { int x=1;   }\r\n    }\r\n}\r\nnamespace Zed { class Z {} }\r\nnamespace Alpha { class A {} }\r\n",
        "end_of_line = crlf\ndotnet_sort_system_directives_first = true",
    );
}

#[test]
fn code_style_formats_only_around_added_braces() {
    assert_code_style(
        "namespace N\n{\n    class C   {\n        int M(bool x) {\n            if (x) return  1;\n            int y=2;\n            if (x)\n                return y;\n            return 0;\n        }\n    }\n}\n",
        "namespace N\n{\n    class C   {\n        int M(bool x) {\n            if (x)\n            {\n                return  1;\n            }\n\n            int y=2;\n            if (x)\n            {\n                return y;\n            }\n\n            return 0;\n        }\n    }\n}\n",
        "csharp_prefer_braces = true:warning",
    );
}

#[test]
fn code_style_formats_around_added_braces_with_end_of_line() {
    assert_code_style(
        "namespace N\n{\n    class C   {\n        int M(bool x) {\n            if (x) return  1;\n            int y=2;\n            if (x)\n                return y;\n            return 0;\n        }\n    }\n}\n",
        "namespace N\n{\n    class C   {\n        int M(bool x) {\n            if (x)\r\n            {\r\n                return  1;\r\n            }\r\n\r\n            int y=2;\n            if (x)\r\n            {\r\n                return y;\r\n            }\r\n\r\n            return 0;\n        }\n    }\n}\n",
        "end_of_line = crlf\ncsharp_prefer_braces = true:warning",
    );
}

#[test]
fn code_style_indents_added_braces_with_the_configured_size() {
    assert_code_style(
        "namespace N\n{\n    class C   {\n        int M(bool x) {\n            if (x) return  1;\n            int y=2;\n            if (x)\n                return y;\n            return 0;\n        }\n    }\n}\n",
        "namespace N\n{\n    class C   {\n        int M(bool x) {\n            if (x)\n      {\n        return  1;\n      }\n\n      int y=2;\n            if (x)\n      {\n        return y;\n      }\n\n      return 0;\n        }\n    }\n}\n",
        "indent_size = 2\ncsharp_prefer_braces = true:warning",
    );
}

#[test]
fn code_style_writes_the_platform_newline_around_fixes_without_end_of_line() {
    assert_code_style(
        "namespace N\r\n{\r\n    class C   {\r\n        int M(bool x) {\r\n            if (x) return  1;\r\n            int y=2;\r\n            if (x)\r\n                return y;\r\n            return 0;\r\n        }\r\n    }\r\n}\r\n",
        "namespace N\r\n{\r\n    class C   {\r\n        int M(bool x) {\r\n            if (x)\n            {\n                return  1;\n            }\n\n            int y=2;\r\n            if (x)\n            {\n                return y;\n            }\n\n            return 0;\r\n        }\r\n    }\r\n}\r\n",
        "csharp_prefer_braces = true:warning",
    );
}

#[test]
fn code_style_compound_coalesce_assignment_is_ide0054() {
    assert_code_style(
        "namespace N\n{\n    class C\n    {\n        string s;\n        int i;\n        void M(string t)\n        {\n            s = s ?? \"a\";\n            i = i + 2;\n            t = t ?? (t = \"b\");\n        }\n    }\n}\n",
        "namespace N\n{\n    class C\n    {\n        string s;\n        int i;\n        void M(string t)\n        {\n            s ??= \"a\";\n            i += 2;\n            t ??= (t = \"b\");\n        }\n    }\n}\n",
        "dotnet_style_prefer_compound_assignment = true:warning\ndotnet_diagnostic.IDE0074.severity = none",
    );
}

#[test]
fn code_style_organizer_keeps_banner_comments_and_sorts_lowercase_first() {
    assert_code_style(
        "// Copyright header\n// second line\n\nusing Zeta.Collections;\nusing static System.Math;\nusing System.Text;\n// comment attached to Alpha\nusing Alpha;\nusing AliasB = System.Collections.Generic.List<int>;\nusing System;\n\nusing alpha.Lower;\nusing AliasA = Zeta.Collections.Thing;\nusing Microsoft.Win32;\nusing static Alpha.Helpers;\n\nnamespace N\n{\n    using Zeta.Collections;\n    using System.Linq;\n    class C { }\n}\nnamespace Zeta.Collections { class Thing { } }\nnamespace Alpha { static class Helpers { } }\nnamespace alpha.Lower { class X { } }\n",
        "// Copyright header\n// second line\n\nusing System;\nusing System.Text;\nusing alpha.Lower;\n// comment attached to Alpha\nusing Alpha;\nusing Microsoft.Win32;\nusing Zeta.Collections;\nusing static System.Math;\nusing static Alpha.Helpers;\nusing AliasA = Zeta.Collections.Thing;\nusing AliasB = System.Collections.Generic.List<int>;\n\nnamespace N\n{\n    using System.Linq;\n    using Zeta.Collections;\n    class C { }\n}\nnamespace Zeta.Collections { class Thing { } }\nnamespace Alpha { static class Helpers { } }\nnamespace alpha.Lower { class X { } }\n",
        "dotnet_sort_system_directives_first = true",
    );
}

#[test]
fn code_style_organizer_separates_groups_without_system_first() {
    assert_code_style(
        "// Copyright header\n// second line\n\nusing Zeta.Collections;\nusing static System.Math;\nusing System.Text;\n// comment attached to Alpha\nusing Alpha;\nusing AliasB = System.Collections.Generic.List<int>;\nusing System;\n\nusing alpha.Lower;\nusing AliasA = Zeta.Collections.Thing;\nusing Microsoft.Win32;\nusing static Alpha.Helpers;\n\nnamespace N\n{\n    using Zeta.Collections;\n    using System.Linq;\n    class C { }\n}\nnamespace Zeta.Collections { class Thing { } }\nnamespace Alpha { static class Helpers { } }\nnamespace alpha.Lower { class X { } }\n",
        "// Copyright header\n// second line\n\nusing alpha.Lower;\n// comment attached to Alpha\nusing Alpha;\n\nusing Microsoft.Win32;\n\nusing System;\nusing System.Text;\n\nusing Zeta.Collections;\n\nusing static Alpha.Helpers;\nusing static System.Math;\n\nusing AliasA = Zeta.Collections.Thing;\nusing AliasB = System.Collections.Generic.List<int>;\n\nnamespace N\n{\n    using System.Linq;\n\n    using Zeta.Collections;\n    class C { }\n}\nnamespace Zeta.Collections { class Thing { } }\nnamespace Alpha { static class Helpers { } }\nnamespace alpha.Lower { class X { } }\n",
        "dotnet_sort_system_directives_first = false\ndotnet_separate_import_directive_groups = true",
    );
}

#[test]
fn code_style_organizer_leaves_directives_spanning_preprocessor_directives() {
    assert_code_style(
        "using Zeta;\n#if DEBUG\nusing System.Diagnostics;\n#endif\nusing Alpha;\nusing System;\n\nnamespace Zeta { class Z { } }\nnamespace Alpha { class A { } }\n",
        "using Zeta;\n#if DEBUG\nusing System.Diagnostics;\n#endif\nusing Alpha;\nusing System;\n\nnamespace Zeta { class Z { } }\nnamespace Alpha { class A { } }\n",
        "dotnet_sort_system_directives_first = true",
    );
}

#[test]
fn code_style_organizer_only_separates_groups_when_already_sorted() {
    assert_code_style(
        "using System;\nusing System.Text;\nusing Alpha;\nusing Alpha.Beta;\nusing static System.Math;\nusing X = System.String;\nnamespace Alpha.Beta { class A { } }\n",
        "using System;\nusing System.Text;\n\nusing Alpha;\nusing Alpha.Beta;\n\nusing static System.Math;\n\nusing X = System.String;\nnamespace Alpha.Beta { class A { } }\n",
        "dotnet_separate_import_directive_groups = true",
    );
}

#[test]
fn code_style_organizer_with_groups_and_end_of_line() {
    assert_code_style(
        "// Copyright header\n// second line\n\nusing Zeta.Collections;\nusing static System.Math;\nusing System.Text;\n// comment attached to Alpha\nusing Alpha;\nusing AliasB = System.Collections.Generic.List<int>;\nusing System;\n\nusing alpha.Lower;\nusing AliasA = Zeta.Collections.Thing;\nusing Microsoft.Win32;\nusing static Alpha.Helpers;\n\nnamespace N\n{\n    using Zeta.Collections;\n    using System.Linq;\n    class C { }\n}\nnamespace Zeta.Collections { class Thing { } }\nnamespace Alpha { static class Helpers { } }\nnamespace alpha.Lower { class X { } }\n",
        "// Copyright header\r\n// second line\r\n\r\nusing System;\r\nusing System.Text;\r\n\r\nusing alpha.Lower;\r\n// comment attached to Alpha\r\nusing Alpha;\r\n\r\nusing Microsoft.Win32;\r\n\r\nusing Zeta.Collections;\r\n\r\nusing static System.Math;\r\nusing static Alpha.Helpers;\r\n\r\nusing AliasA = Zeta.Collections.Thing;\r\nusing AliasB = System.Collections.Generic.List<int>;\r\n\r\nnamespace N\r\n{\r\n    using System.Linq;\r\n\r\n    using Zeta.Collections;\r\n    class C { }\r\n}\r\nnamespace Zeta.Collections { class Thing { } }\r\nnamespace Alpha { static class Helpers { } }\r\nnamespace alpha.Lower { class X { } }\r\n",
        "dotnet_sort_system_directives_first = true\ndotnet_separate_import_directive_groups = true\nend_of_line = crlf",
    );
}

#[test]
fn code_style_does_no_whitespace_end_of_line_final_newline_or_charset_formatting() {
    // `dotnet format style` runs no formatter of the whitespace category: with nothing to
    // fix, a badly formatted LF file without final newline stays byte for byte.
    let input = "\u{feff}class C   {\r\n  void M( ) { int x=1;   }\n}";
    let options = code_style_options(
        "end_of_line = crlf\ninsert_final_newline = true\ncharset = utf-8\ntrim_trailing_whitespace = true",
    );
    let res = format_str_with_mode(input, &options, FormatMode::CodeStyle);
    assert_eq!(res.formatted, input);
    assert!(!res.changed);
}

#[test]
fn code_style_file_scoped_namespaces_need_csharp_10() {
    // Checked with a `<LangVersion>9</LangVersion>` project: no change.
    let input = "namespace N\n{\n    class C\n    {\n        void M() { }\n    }\n}\n";
    let mut options = code_style_options("csharp_style_namespace_declarations = file_scoped:warning");
    options.language_version = Some(90);
    assert_eq!(format_str_with_mode(input, &options, FormatMode::CodeStyle).formatted, input);
    options.language_version = Some(100);
    let res = format_str_with_mode(input, &options, FormatMode::CodeStyle);
    assert!(res.formatted.starts_with("namespace N;\n"), "{}", res.formatted);
}

#[test]
fn code_style_skips_rules_that_need_semantic_analysis() {
    // `this.` removal (IDE0003) needs binding: `csfmt style` leaves it, while the combined
    // whitespace + style mode keeps applying it.
    let input = "class C\n{\n    int x;\n    void M()\n    {\n        this.x = 1;\n    }\n}\n";
    let mut lines = String::from("dotnet_style_qualification_for_field = false:warning");
    lines.push_str("\ndotnet_diagnostic.IDE0003.severity = warning");
    let options = code_style_options(&lines);
    let res = format_str_with_mode(input, &options, FormatMode::CodeStyle);
    assert_eq!(res.formatted, input);
    let res = format_str_with_mode(input, &options, FormatMode::Style);
    assert!(res.formatted.contains("        x = 1;"), "{}", res.formatted);
}

#[test]
fn code_style_fixes_of_other_target_frameworks_apply_to_their_active_code() {
    // CsvHelper: code under `#if !NET` is inactive for the first target framework
    // (`net10.0`) but `dotnet format style` also runs the analyzers of the
    // `netstandard2.0` project and writes their fixes.
    let input = "#if !NET\nnamespace N\n{\n    class C\n    {\n        int M(bool x)\n        {\n            if (x) return 1;\n            return 0;\n        }\n    }\n}\n#endif\n";
    let mut first = code_style_options("csharp_prefer_braces = true:warning");
    first.preprocessor_symbols = Some(vec!["NET".to_string()]);
    let res = format_str_with_mode(input, &first, FormatMode::CodeStyle);
    assert_eq!(res.formatted, input);
    let mut other = first.clone();
    other.preprocessor_symbols = Some(vec!["NETSTANDARD".to_string()]);
    let fixed = crate::apply_code_style_fixes(&res.formatted, &other);
    assert_eq!(
        fixed,
        "#if !NET\nnamespace N\n{\n    class C\n    {\n        int M(bool x)\n        {\n            if (x)\n            {\n                return 1;\n            }\n\n            return 0;\n        }\n    }\n}\n#endif\n"
    );
}

#[test]
fn code_style_line_end_normalization_covers_every_sourcetext_line_break() {
    assert_eq!(
        crate::code_style::normalize_line_endings("a\rb\nc\r\nd\u{85}e\u{2028}f\u{2029}", "\r\n"),
        "a\r\nb\r\nc\r\nd\r\ne\r\nf\r\n"
    );
}

#[test]
fn code_style_file_scoped_namespace_dedents_like_roslyn_and_keeps_verbatim_string_lines() {
    assert_code_style(
        "using System;\n\nnamespace N\n{\n    /// <summary>doc</summary>\n    class C\n    {\n        string s = @\"line1\n    line2\";\n          int   x;\n\tint y;\n    }\n\n    #region R\n    class D { }\n    #endregion\n}\n",
        "using System;\n\nnamespace N;\n\n/// <summary>doc</summary>\nclass C\n{\n    string s = @\"line1\n    line2\";\n      int   x;\n\tint y;\n}\n\n#region R\nclass D { }\n#endregion\n",
        "csharp_style_namespace_declarations = file_scoped:warning",
    );
}

#[test]
fn code_style_file_scoped_namespace_semicolon_keeps_name_and_brace_trivia() {
    assert_code_style(
        "namespace N.M {\r\n  class C\r\n  {\r\n  }\r\n}\r\n",
        "namespace N.M; \r\nclass C\r\n{\r\n}\r\n",
        "csharp_style_namespace_declarations = file_scoped:warning",
    );
}

#[test]
fn code_style_file_scoped_namespace_keeps_a_missing_final_newline() {
    assert_code_style(
        "namespace N\n{\n    class C { }\n}",
        "namespace N;\n\nclass C { }",
        "csharp_style_namespace_declarations = file_scoped:warning",
    );
}

#[test]
fn code_style_file_scoped_namespace_dedents_raw_strings_and_interpolation_holes() {
    assert_code_style(
        "namespace N\n{\n    class C\n    {\n        string a = \"\"\"\n            raw\n            \"\"\";\n        string b = \"\"\"\n      raw2\n      \"\"\";\n        string c = $\"x{1\n    }y\";\n    }\n#if DEBUG\n    class D { }\n#endif\n}\n",
        "namespace N;\n\nclass C\n{\n    string a = \"\"\"\n        raw\n        \"\"\";\n    string b = \"\"\"\n  raw2\n  \"\"\";\n    string c = $\"x{1\n}y\";\n}\n#if DEBUG\nclass D { }\n#endif\n",
        "csharp_style_namespace_declarations = file_scoped:warning",
    );
}

#[test]
fn code_style_file_scoped_namespace_of_an_empty_namespace() {
    assert_code_style(
        "namespace N\n{\n}\n",
        "namespace N;\n",
        "csharp_style_namespace_declarations = file_scoped:warning",
    );
}

#[test]
fn code_style_file_scoped_namespace_dedents_one_tab() {
    assert_code_style(
        "namespace N\n{\n\tclass C\n\t{\n\t  int x;\n\t}\n}\n",
        "namespace N;\n\nclass C\n{\n  int x;\n}\n",
        "indent_style = tab\ncsharp_style_namespace_declarations = file_scoped:warning",
    );
}

#[test]
fn code_style_file_scoped_namespace_dedents_one_level_whatever_the_namespace_column() {
    assert_code_style(
        "    namespace N\n    {\n        class C { }\n    }\n",
        "    namespace N;\n\n    class C { }\n\n",
        "csharp_style_namespace_declarations = file_scoped:warning",
    );
}

#[test]
fn code_style_block_scoped_namespace_indents_like_roslyn() {
    assert_code_style(
        "namespace N;\n\nclass C\n{\n    string s = @\"a\nb\";\n}\n\nclass D { }\n",
        "namespace N\n{\n    class C\n    {\n        string s = @\"a\nb\";\n    }\n\n    class D { }\n}\n",
        "csharp_style_namespace_declarations = block_scoped:warning",
    );
}

#[test]
fn code_style_block_scoped_namespace_skips_raw_strings_and_directives_but_regions() {
    assert_code_style(
        "using System;\nnamespace N; // c\nclass C\n{\n    string a = \"\"\"\n        raw\n        \"\"\";\n#if DEBUG\n    int x;\n#endif\n#region R\n    int y;\n#endregion\n\n}\n// trailing comment\n",
        "using System;\nnamespace N\n{ // c\n    class C\n    {\n        string a = \"\"\"\n        raw\n        \"\"\";\n#if DEBUG\n        int x;\n#endif\n    #region R\n        int y;\n    #endregion\n\n    }\n    // trailing comment\n}\n",
        "csharp_style_namespace_declarations = block_scoped:warning",
    );
}

#[test]
fn code_style_block_scoped_namespace_keeps_a_missing_final_newline() {
    assert_code_style(
        "namespace N;\n\nclass C { }",
        "namespace N\n{\n    class C { }\n}",
        "csharp_style_namespace_declarations = block_scoped:warning",
    );
}

#[test]
fn code_style_block_scoped_namespace_moves_trailing_comments_inside_with_the_outer_indentation() {
    assert_code_style(
        "  namespace N;\nclass C { }\n/* end */ ",
        "  namespace N\n  {\n    class C { }\n\n    /* end */ \n  }",
        "csharp_style_namespace_declarations = block_scoped:warning",
    );
}

#[test]
fn code_style_block_scoped_namespace_indents_interpolation_holes_but_not_string_text() {
    assert_code_style(
        "namespace N;\r\n\r\nclass C\r\n{\r\n    string s = $@\"a{1 +\r\n2}b\r\nc\";\r\n}\r\n",
        "namespace N\n{\r\n    class C\r\n    {\r\n        string s = $@\"a{1 +\r\n    2}b\r\nc\";\r\n    }\r\n}\n",
        "csharp_style_namespace_declarations = block_scoped:warning",
    );
}

#[test]
fn code_style_block_scoped_namespace_brace_on_the_name_line_and_end_of_line() {
    assert_code_style(
        "using System;\nnamespace N; // c\nclass C\n{\n    string a = \"\"\"\n        raw\n        \"\"\";\n#if DEBUG\n    int x;\n#endif\n#region R\n    int y;\n#endregion\n\n}\n// trailing comment\n",
        "using System;\nnamespace N { // c\n    class C\n    {\n        string a = \"\"\"\n        raw\n        \"\"\";\n#if DEBUG\n        int x;\n#endif\n    #region R\n        int y;\n    #endregion\n\n    }\n    // trailing comment\n}\r\n",
        "csharp_style_namespace_declarations = block_scoped:warning\ncsharp_new_line_before_open_brace = methods\nend_of_line = crlf",
    );
}

#[test]
fn code_style_block_scoped_namespace_indents_with_tabs_and_spaces() {
    assert_code_style(
        "namespace N;\r\n\r\nclass C\r\n{\r\n    string s = $@\"a{1 +\r\n2}b\r\nc\";\r\n}\r\n",
        "namespace N\n{\r\n\t  class C\r\n\t  {\r\n\t      string s = $@\"a{1 +\r\n\t  2}b\r\nc\";\r\n\t  }\r\n}\n",
        "csharp_style_namespace_declarations = block_scoped:warning\nindent_style = tab\nindent_size = 6\ntab_width = 4",
    );
}

#[test]
fn code_style_formats_new_braces_of_a_chain_and_breaks_before_the_while_of_a_do() {
    assert_code_style(
        "namespace N\n{\n    class C\n    {\n        int M(int x)\n        {\n            if (x > 0) return 1; else if (x < 0) return -1; else return 0;\n        }\n        void L(int[] a)\n        {\n            foreach (var i in a) System.Console.WriteLine(i);\n            do System.Console.WriteLine(); while (false);\n            while (a.Length > 9) { if (a.Length > 10) break; }\n        }\n    }\n}\n",
        "namespace N\n{\n    class C\n    {\n        int M(int x)\n        {\n            if (x > 0)\n            {\n                return 1;\n            }\n            else if (x < 0)\n            {\n                return -1;\n            }\n            else\n            {\n                return 0;\n            }\n        }\n        void L(int[] a)\n        {\n            foreach (var i in a)\n            {\n                System.Console.WriteLine(i);\n            }\n\n            do\n            {\n                System.Console.WriteLine();\n            }\n            while (false);\n            while (a.Length > 9) { if (a.Length > 10)\n                {\n                    break;\n                }\n            }\n        }\n    }\n}\n",
        "csharp_prefer_braces = true:warning",
    );
}

#[test]
fn code_style_reindents_using_directives_moved_into_a_namespace() {
    assert_code_style(
        "using System;\nusing System.Text;\n\nnamespace N\n{\n    using System.Linq;\n\n    class C { }\n}\n",
        "namespace N\n{\n    using System;\n    using System.Text;\n    using System.Linq;\n\n    class C { }\n}\n",
        "csharp_using_directive_placement = inside_namespace:warning",
    );
}

#[test]
fn code_style_accessibility_of_partial_types_comes_from_their_other_parts() {
    // dotnet format style output: the second part of `X` takes `public` from the first,
    // `Z` (no part declares one) gets `internal`, nested `Q` `private`, and partial methods
    // are never touched.
    let options = code_style_options("dotnet_style_require_accessibility_modifiers = always:warning");
    let input = "public partial class X { }\npartial class X { }\npartial class Z { }\nclass Y\n{\n    partial void M();\n    partial void M() { }\n    partial class Q { }\n}\n";
    let res = format_str_with_mode(input, &options, FormatMode::CodeStyle);
    // `Z` could have a part with another accessibility in another file: csfmt leaves it.
    assert_eq!(res.formatted, "public partial class X { }\npublic partial class X { }\ninternal partial class Z { }\ninternal class Y\n{\n    partial void M();\n    partial void M() { }\n    private partial class Q { }\n}\n".replace("internal partial class Z", "partial class Z"));
}

#[test]
fn code_style_omit_if_default_removes_default_accessibility_and_reorders_the_rest() {
    // dotnet format style output (omit_if_default): `private` in classes, structs and records, `internal`
    // at namespace level, `public` in interfaces; never static constructors, destructors,
    // operators, `file` types or enum members. Like `SyntaxGenerator.WithAccessibility`, the
    // remaining modifiers take the generator's order (`static private readonly` -> `static readonly`).
    assert_code_style(
        "namespace A\n{\n    internal class C1\n    {\n        private int x;\n        private static readonly int y = 1;\n        static private int z;\n        public int p;\n        protected int q;\n        private protected int r;\n        protected internal int s;\n        internal int t;\n        private C1() { }\n        static C1() { }\n        private void M() { }\n        private int P { get; set; }\n        private int this[int i] => i;\n        private event System.Action E;\n        private event System.Action F { add { } remove { } }\n        public static C1 operator +(C1 a, C1 b) => a;\n        public static implicit operator int(C1 c) => 0;\n        ~C1() { }\n        private class N1 { private int k; }\n        private struct N2 { private int k; }\n        private interface N3 { public void M(); }\n        private enum N4 { A }\n        private delegate void N5();\n        private record N6 { private int k; }\n        private record struct N7 { private int k; }\n        private const int K = 1;\n    }\n    internal struct S1 { private int x; }\n    internal interface I1\n    {\n        public void M();\n        private void N() { }\n        internal void O();\n        public int P { get; }\n        public static int Q;\n        public class Nested { }\n    }\n    internal enum E1 { A }\n    internal delegate void D1();\n    internal record R1;\n    internal record struct R2;\n    public class Pub { }\n    internal static class St { }\n    internal partial class Pa { }\n    partial class Pa { }\n    internal sealed partial class Pb { }\n    file class Fi { }\n    internal abstract class Ab { }\n}\n",
        "namespace A\n{\n    class C1\n    {\n        int x;\n        static readonly int y = 1;\n        static int z;\n        public int p;\n        protected int q;\n        private protected int r;\n        protected internal int s;\n        internal int t;\n        C1() { }\n        static C1() { }\n        void M() { }\n        int P { get; set; }\n        int this[int i] => i;\n        event System.Action E;\n        event System.Action F { add { } remove { } }\n        public static C1 operator +(C1 a, C1 b) => a;\n        public static implicit operator int(C1 c) => 0;\n        ~C1() { }\n        class N1 { int k; }\n        struct N2 { int k; }\n        interface N3 { void M(); }\n        enum N4 { A }\n        delegate void N5();\n        record N6 { int k; }\n        record struct N7 { int k; }\n        const int K = 1;\n    }\n    struct S1 { int x; }\n    interface I1\n    {\n        void M();\n        private void N() { }\n        internal void O();\n        int P { get; }\n        static int Q;\n        class Nested { }\n    }\n    enum E1 { A }\n    delegate void D1();\n    record R1;\n    record struct R2;\n    public class Pub { }\n    static class St { }\n    partial class Pa { }\n    partial class Pa { }\n    sealed partial class Pb { }\n    file class Fi { }\n    abstract class Ab { }\n}\n",
        "dotnet_style_require_accessibility_modifiers = omit_if_default:warning\ndotnet_diagnostic.IDE0040.severity = warning",
    );
}

#[test]
fn code_style_omit_if_default_drops_the_trivia_of_the_removed_modifier() {
    // dotnet format style output: the declaration's leading trivia moves to the next token, the
    // removed modifier's own trivia goes with it (a comment after it, the indentation after an
    // attribute line) and nothing is formatted.
    assert_code_style(
        "internal class TopB\n{\n    // comment before\n    private int a;\n    /* block */ private int b;\n    private /* after */ int c;\n    private  int d;\n    [System.Obsolete] private int e;\n    [System.Obsolete]\n    private int f;\n    /// <summary>doc</summary>\n    private int g;\n    private\n        int h;\n    static private readonly int i = 1;\n    readonly private static int j = 1;\n    new private static int k;\n#if !NOPE\n    private int l;\n#endif\n    private int m; private int n;\n    private static void M1() { }\n    private async System.Threading.Tasks.Task M2() { await System.Threading.Tasks.Task.Yield(); }\n    private unsafe void M3() { }\n    private extern static void M4();\n}\n",
        "class TopB\n{\n    // comment before\n    int a;\n    /* block */ int b;\n    int c;\n    int d;\n    [System.Obsolete] int e;\n    [System.Obsolete]\nint f;\n    /// <summary>doc</summary>\n    int g;\n            int h;\n    static readonly int i = 1;\n    static readonly int j = 1;\n    new static int k;\n#if !NOPE\n    int l;\n#endif\n    int m; int n;\n    static void M1() { }\n    async System.Threading.Tasks.Task M2() { await System.Threading.Tasks.Task.Yield(); }\n    unsafe void M3() { }\n    static extern void M4();\n}\n",
        "dotnet_style_require_accessibility_modifiers = omit_if_default:warning\ndotnet_diagnostic.IDE0040.severity = warning",
    );
}

#[test]
fn code_style_omit_if_default_leaves_extension_members() {
    // dotnet format style output: members of an `extension` block have no default to omit.
    assert_code_style(
        "namespace C;\n\ninternal class FC\n{\n\tprivate int x;\n}\n\ninternal static class Ext\n{\n    extension(int i)\n    {\n        private void M() { }\n        public void N() { }\n    }\n}\n",
        "namespace C;\n\nclass FC\n{\n\tint x;\n}\n\nstatic class Ext\n{\n    extension(int i)\n    {\n        private void M() { }\n        public void N() { }\n    }\n}\n",
        "dotnet_style_require_accessibility_modifiers = omit_if_default:warning\ndotnet_diagnostic.IDE0040.severity = warning",
    );
}

#[test]
fn code_style_always_adds_accessibility_in_the_generator_modifier_order() {
    // dotnet format style output (always): `protected` for abstract members, `public` for virtual
    // and interface members, `private` in extension blocks; the other modifiers take the
    // generator's order (`readonly static` -> `static readonly`, `static new` -> `new static`).
    assert_code_style(
        "namespace A\n{\n    class C1\n    {\n        int x;\n        static readonly int y = 1;\n        readonly static int z = 1;\n        static new int w;\n        extern static void M4();\n        unsafe static void M5() { }\n        [System.Obsolete]\n        static int f;\n        [System.Obsolete]\n        int g;\n        [System.Obsolete] int h;\n        /* c */ int i;\n        static /* c */ readonly int j = 1;\n        static\n            readonly int k = 1;\n        int m; int n;\n        abstract class Ab { abstract void M(); virtual void N() { } }\n        partial struct PS { }\n        ref struct RS { }\n        readonly struct RO { }\n        static int operator +(C1 a, C1 b) => a;\n    }\n    interface I1\n    {\n        void M();\n        static int Q;\n        class Nested { }\n        static abstract int operator +(I1 a, I1 b);\n        int P { get; }\n        event System.Action E;\n    }\n    file class Fi { }\n    struct S { }\n    enum E { A }\n    delegate void D();\n    record R;\n    record struct RS2;\n    static class Ext\n    {\n        extension(int i)\n        {\n            void M() { }\n            static void N() { }\n            int P => 1;\n        }\n    }\n}\n",
        "namespace A\n{\n    internal class C1\n    {\n        private int x;\n        private static readonly int y = 1;\n        private static readonly int z = 1;\n        private new static int w;\n        private static extern void M4();\n        private static unsafe void M5() { }\n        [System.Obsolete]\n        private static int f;\n        [System.Obsolete]\n        private int g;\n        [System.Obsolete] private int h;\n        /* c */\n        private int i;\n        private static /* c */ readonly int j = 1;\n        private static\n            readonly int k = 1;\n        private int m; private int n;\n        private abstract class Ab { protected abstract void M(); public virtual void N() { } }\n        private partial struct PS { }\n        private ref struct RS { }\n        private readonly struct RO { }\n        private static int operator +(C1 a, C1 b) => a;\n    }\n    internal interface I1\n    {\n        public void M();\n        public static int Q;\n        public class Nested { }\n        public abstract static int operator +(I1 a, I1 b);\n        public int P { get; }\n        public event System.Action E;\n    }\n    file class Fi { }\n    internal struct S { }\n    internal enum E { A }\n    internal delegate void D();\n    internal record R;\n    internal record struct RS2;\n    internal static class Ext\n    {\n        extension(int i)\n        {\n            private void M() { }\n            private static void N() { }\n            private int P => 1;\n        }\n    }\n}\n",
        "dotnet_style_require_accessibility_modifiers = always:warning\ndotnet_diagnostic.IDE0040.severity = warning",
    );
}

#[test]
fn code_style_for_non_interface_members_removes_public_from_interface_members() {
    // dotnet format style output (for_non_interface_members, end_of_line = crlf): `public` is
    // removed from interface members, without formatting; added keywords are formatted.
    assert_code_style(
        "namespace F\r\n{\r\n    interface I\r\n    {\r\n        public void M();\r\n        /// doc\r\n        public int P { get; }\r\n        [System.Obsolete]\r\n        public void N();\r\n        public static int Q = 1;\r\n        public static abstract int operator +(I a, I b);\r\n        void K();\r\n        public class Nested { int x; }\r\n        protected void Pr() { }\r\n    }\r\n    class C\r\n    {\r\n\tint x;\r\n        static readonly int y = 1;\r\n        interface J { public void M(); void N(); }\r\n    }\r\n}\r\n",
        "namespace F\r\n{\r\n    internal interface I\r\n    {\r\n        void M();\r\n        /// doc\r\n        int P { get; }\r\n        [System.Obsolete]\r\nvoid N();\r\n        static int Q = 1;\r\n        abstract static int operator +(I a, I b);\r\n        void K();\r\n        class Nested { private int x; }\r\n        protected void Pr() { }\r\n    }\r\n    internal class C\r\n    {\r\n        private int x;\r\n        private static readonly int y = 1;\r\n        private interface J { void M(); void N(); }\r\n    }\r\n}\r\n",
        "dotnet_style_require_accessibility_modifiers = for_non_interface_members:warning\ndotnet_diagnostic.IDE0040.severity = warning\nend_of_line = crlf",
    );
}

#[test]
fn code_style_for_non_interface_members_in_regions_records_and_structs() {
    // dotnet format style output (for_non_interface_members).
    assert_code_style(
        "namespace F2\n{\n    #region R\n    class C\n    {\n        #region Inner\n        int x;\n        #endregion\n        // c\n        static int y;\n    }\n    #endregion\n    public interface IPub\n    {\n        public event System.Action E;\n        public int this[int i] { get; }\n    }\n    record Rec(int A)\n    {\n        int b;\n    }\n    struct S\n    {\n        S(int a) { }\n        int x;\n    }\n}\n",
        "namespace F2\n{\n    #region R\n    internal class C\n    {\n        #region Inner\n        private int x;\n        #endregion\n        // c\n        private static int y;\n    }\n    #endregion\n    public interface IPub\n    {\n        event System.Action E;\n        int this[int i] { get; }\n    }\n    internal record Rec(int A)\n    {\n        private int b;\n    }\n    internal struct S\n    {\n        private S(int a) { }\n        private int x;\n    }\n}\n",
        "dotnet_style_require_accessibility_modifiers = for_non_interface_members:warning\ndotnet_diagnostic.IDE0040.severity = warning\nend_of_line = crlf",
    );
}

#[test]
fn code_style_modifier_order_keeps_the_trivia_of_each_position() {
    // dotnet format style output (IDE0036): keywords are sorted stably (`partial` last), each
    // takes the trivia of the keyword at its position, and nothing is formatted (`public  static`).
    assert_code_style(
        "namespace A\n{\n    partial public class C1\n    {\n        static public int a;\n        static /* c */ public int b;\n        static\n            public int c;\n        readonly static public int d = 1;\n        [System.Obsolete] static public int e;\n        [System.Obsolete]\n        static public int f;\n        // lead\n        static public int g;\n        static  public int h;\n        public int P { get; private set; }\n        static public int Q { get => 1; }\n        new static public void M() { }\n        async static private System.Threading.Tasks.Task N() { await System.Threading.Tasks.Task.Yield(); }\n        static public implicit operator int(C1 c) => 0;\n        static public C1 operator -(C1 c) => c;\n        static extern public void X();\n        unsafe static void U() { }\n        void L() { static int Local() => 1; Local(); }\n        public static ref readonly int R => ref Fld;\n        static int Fld;\n        public static partial void PM();\n        partial static public void PN();\n        static public event System.Action E;\n        static public event System.Action F { add { } remove { } }\n        static internal protected int pi;\n        protected static internal int pj;\n        virtual public void V() { }\n        override public string ToString() => \"\";\n        sealed public override int GetHashCode() => 0;\n    }\n    readonly public ref partial struct RS { readonly public int x; }\n    unsafe public struct US { fixed public int buf[4]; unsafe public fixed int buf2[4]; }\n    static internal class SC { }\n    abstract public class AC { abstract public void M(); }\n    sealed internal class SeC { }\n    static file class FC { }\n    new public delegate void D();\n    public partial class C1 { public static partial void PM() { } public static partial void PN() { } }\n}\n",
        "namespace A\n{\n    public partial class C1\n    {\n        public static int a;\n        public /* c */ static int b;\n        public\n            static int c;\n        public static readonly int d = 1;\n        [System.Obsolete] public static int e;\n        [System.Obsolete]\n        public static int f;\n        // lead\n        public static int g;\n        public  static int h;\n        public int P { get; private set; }\n        public static int Q { get => 1; }\n        public static new void M() { }\n        private static async System.Threading.Tasks.Task N() { await System.Threading.Tasks.Task.Yield(); }\n        public static implicit operator int(C1 c) => 0;\n        public static C1 operator -(C1 c) => c;\n        public static extern void X();\n        static unsafe void U() { }\n        void L() { static int Local() => 1; Local(); }\n        public static ref readonly int R => ref Fld;\n        static int Fld;\n        public static partial void PM();\n        public static partial void PN();\n        public static event System.Action E;\n        public static event System.Action F { add { } remove { } }\n        protected internal static int pi;\n        protected internal static int pj;\n        public virtual void V() { }\n        public override string ToString() => \"\";\n        public sealed override int GetHashCode() => 0;\n    }\n    public readonly ref partial struct RS { public readonly int x; }\n    public unsafe struct US { fixed public int buf[4]; public unsafe fixed int buf2[4]; }\n    internal static class SC { }\n    public abstract class AC { public abstract void M(); }\n    internal sealed class SeC { }\n    file static class FC { }\n    public new delegate void D();\n    public partial class C1 { public static partial void PM() { } public static partial void PN() { } }\n}\n",
        "csharp_preferred_modifier_order = public,private,protected,internal,file,static,extern,new,virtual,abstract,sealed,override,readonly,unsafe,required,volatile,async:warning\ndotnet_diagnostic.IDE0036.severity = warning",
    );
}

#[test]
fn code_style_modifier_order_of_ref_struct_members_and_accessors() {
    // dotnet format style output (IDE0036): `ref` is a modifier only on a struct.
    assert_code_style(
        "public ref struct RF\n{\n    public ref int A;\n    ref readonly public int B => throw null;\n    readonly public ref int C;\n}\npublic enum E2 { A }\ninterface II { static abstract public void M(); abstract static public void N(); }\npublic class G { public int P { readonly get; set; } }\npublic struct S2 { public int P { readonly get => 1; set { } } }\n",
        "public ref struct RF\n{\n    public ref int A;\n    ref readonly public int B => throw null;\n    public readonly ref int C;\n}\npublic enum E2 { A }\ninterface II { public static abstract void M(); public static abstract void N(); }\npublic class G { public int P { readonly get; set; } }\npublic struct S2 { public int P { readonly get => 1; set { } } }\n",
        "csharp_preferred_modifier_order = public,private,protected,internal,file,static,extern,new,virtual,abstract,sealed,override,readonly,unsafe,required,volatile,async:warning\ndotnet_diagnostic.IDE0036.severity = warning",
    );
}

#[test]
fn code_style_block_body_fix_formats_the_header_of_the_rewritten_declaration() {
    // dotnet format style output: `UseExpressionBodyCodeFixProvider` annotates the rewritten
    // declaration with `Formatter.Annotation`, so the cleanup formats its header and the gap
    // before it (the whitespace-only line, the attribute line, the double spaces).
    assert_code_style(
        "namespace R1;\n\nstatic class Constants {\n    public const string DefaultRestClient = \"DefaultRestClient\";\n    \n    public  static string  GetConfigName( string name ) => $\"{name}RestClient\";\n    \n    public static int X;\n    \n  public  int  P  =>  1;\n    \n    /// doc\n    public int Q => 1;\n    \n    [System.Obsolete]  public int R => 1;\n}\n",
        "namespace R1;\n\nstatic class Constants {\n    public const string DefaultRestClient = \"DefaultRestClient\";\n\n    public static string GetConfigName(string name)\n    {\n        return $\"{name}RestClient\";\n    }\n\n    public static int X;\n\n    public int P\n    {\n        get\n        {\n            return 1;\n        }\n    }\n\n    /// doc\n    public int Q\n    {\n        get\n        {\n            return 1;\n        }\n    }\n\n    [System.Obsolete]\n    public int R\n    {\n        get\n        {\n            return 1;\n        }\n    }\n}\n",
        "csharp_style_expression_bodied_methods = false:warning\ncsharp_style_expression_bodied_properties = false:warning\ncsharp_style_expression_bodied_accessors = false:warning",
    );
}

#[test]
fn code_style_block_body_fix_keeps_the_lines_of_a_multi_line_expression() {
    // dotnet format style output: the lines of the moved expression keep their indentation
    // (Respawn, Mapster).
    assert_code_style(
        "namespace R5\n{\n    public class Table\n    {\n        public string Name { get; }\n\n        public string GetFullName(char q) =>\n            Name == null\n                ? $\"{q}{Name}{q}\"\n                : $\"{q}{Name}{q}.{q}\";\n\n        public string Message => \n            \"Error while compiling\\n\" +\n            $\"source={Name}\\n\" +\n            $\"type={Name}\";\n    }\n}\n",
        "namespace R5\n{\n    public class Table\n    {\n        public string Name { get; }\n\n        public string GetFullName(char q)\n        {\n            return Name == null\n                ? $\"{q}{Name}{q}\"\n                : $\"{q}{Name}{q}.{q}\";\n        }\n\n        public string Message\n        {\n            get\n            {\n                return \"Error while compiling\\n\" +\n            $\"source={Name}\\n\" +\n            $\"type={Name}\";\n            }\n        }\n    }\n}\n",
        "csharp_style_expression_bodied_methods = false:warning\ncsharp_style_expression_bodied_properties = false:warning\ncsharp_style_expression_bodied_accessors = false:warning",
    );
}

#[test]
fn code_style_skips_declarations_in_generated_code() {
    // dotnet format style output: no IDE0040 / IDE0036 fix in a declaration with
    // `[GeneratedCode]` or nested in one; `[return: GeneratedCode]` does not count, nor does
    // the attribute on a partial type with another part.
    assert_code_style(
        "using System.CodeDom.Compiler;\nnamespace G1\n{\n    [GeneratedCode(\"x\", \"1\")]\n    internal class Gen\n    {\n        private int a;\n        public static int b;\n        private class Nested { private int c; public static int d; }\n    }\n    internal class Normal\n    {\n        [GeneratedCode(\"x\", \"1\")]\n        private int e;\n        [System.CodeDom.Compiler.GeneratedCodeAttribute(\"x\", \"1\")]\n        public static int f;\n        [return: GeneratedCode(\"x\", \"1\")]\n        private int M() => 0;\n        private int g;\n        public static int h;\n    }\n    [global::System.CodeDom.Compiler.GeneratedCode(\"x\", \"1\")]\n    internal partial class Part { private int i; }\n    internal partial class Part { private int j; }\n}\n",
        "using System.CodeDom.Compiler;\nnamespace G1\n{\n    [GeneratedCode(\"x\", \"1\")]\n    internal class Gen\n    {\n        private int a;\n        public static int b;\n        private class Nested { private int c; public static int d; }\n    }\n    class Normal\n    {\n        [GeneratedCode(\"x\", \"1\")]\n        private int e;\n        [System.CodeDom.Compiler.GeneratedCodeAttribute(\"x\", \"1\")]\n        public static int f;\n        [return: GeneratedCode(\"x\", \"1\")]\nint M() => 0;\n        int g;\n        static public int h;\n    }\n    [global::System.CodeDom.Compiler.GeneratedCode(\"x\", \"1\")]\npartial class Part { int i; }\n    partial class Part { int j; }\n}\n",
        "dotnet_style_require_accessibility_modifiers = omit_if_default:warning\ndotnet_diagnostic.IDE0040.severity = warning\ncsharp_preferred_modifier_order = static,public,protected,internal,private,file,new,abstract,virtual,sealed,override,readonly,extern,unsafe,volatile,async,required:warning\ndotnet_diagnostic.IDE0036.severity = warning",
    );
}

#[test]
fn code_style_leaves_top_level_partial_types_another_file_may_declare() {
    // `partial class X` next to `public partial class X` in another file: dotnet format
    // style writes `public` (the merged symbol's accessibility), never `internal`, which
    // would not compile (CS0262). Without that file csfmt cannot know it, and leaves it.
    let options = code_style_options("dotnet_style_require_accessibility_modifiers = always:warning");
    let input = "partial class X { }\nnamespace N\n{\n    partial class Y { partial class Z { } }\n}\n";
    assert_eq!(format_str_with_mode(input, &options, FormatMode::CodeStyle).formatted, input);
}

#[test]
fn code_style_compound_assignment_of_one_is_increment_or_decrement() {
    // dotnet format style output, except `f = f + One`: dotnet writes `f++` (the constant's
    // value is 1), which needs binding; csfmt writes `f += One`.
    let options = code_style_options("dotnet_style_prefer_compound_assignment = true:warning");
    let input = "enum E { A, B }\nclass C\n{\n    const int One = 1;\n    int f; long l; double d; decimal m; string s = \"\"; E e; char c; float g;\n    int P { get; set; }\n    void M(int p, uint u)\n    {\n        var v = 0;\n        f = f + 1;\n        f = f - 1;\n        l = l + 1L;\n        l = l + 1;\n        d = d + 1.0;\n        d = d + 1;\n        m = m + 1m;\n        s = s + 1;\n        e = e + 1;\n        g = g + 1f;\n        p = p + 1;\n        u = u + 1u;\n        v = v + 1;\n        P = P + 1;\n        f = f + One;\n        f = f + 0x1;\n        f = f + -1;\n        f = f - -1;\n        f = f + 2;\n        f = f + (1);\n    }\n}\n";
    assert_eq!(format_str_with_mode(input, &options, FormatMode::CodeStyle).formatted, "enum E { A, B }\nclass C\n{\n    const int One = 1;\n    int f; long l; double d; decimal m; string s = \"\"; E e; char c; float g;\n    int P { get; set; }\n    void M(int p, uint u)\n    {\n        var v = 0;\n        f++;\n        f--;\n        l++;\n        l++;\n        d++;\n        d++;\n        m++;\n        s++;\n        e++;\n        g++;\n        p++;\n        u++;\n        v++;\n        P++;\n        f += One;\n        f++;\n        f--;\n        f++;\n        f += 2;\n        f++;\n    }\n}\n");
}

#[test]
fn code_style_modifier_takes_over_the_declaration_trivia_and_keeps_its_line_breaks() {
    // Bogus (`end_of_line = crlf`, LF files): IDE0040's `public` takes the member's leading
    // trivia; where the indentation already fits, dotnet leaves those line breaks alone.
    assert_code_style(
        "namespace N;\n\npublic interface I\n{\n   /// <summary>\n   /// x\n   /// </summary>\n   void M();\n\n   // c\n   void K();\n}\n\nclass C\n{\n   int x;\n}\n",
        "namespace N;\n\npublic interface I\n{\n   /// <summary>\n   /// x\n   /// </summary>\n   public void M();\n\n   // c\n   public void K();\n}\n\ninternal class C\n{\n   private int x;\n}\n",
        "indent_size = 3\nend_of_line = crlf\ndotnet_style_require_accessibility_modifiers = always:warning\ndotnet_diagnostic.IDE0040.severity = warning",
    );
}

#[test]
fn code_style_reindented_gaps_keep_the_line_breaks_of_documentation_comments() {
    // A gap the fix cleanup reindents takes the configured newline, but the lines of a
    // documentation comment (structured trivia) keep theirs.
    assert_code_style(
        "namespace N\n{\n   class C\n   {\n      /// <summary>\n      /// x\n      /// </summary>\n      int x;\n\n      void M() { }\n\n\n    int y;\n   }\n}\n",
        "namespace N\n{\r\n    internal class C\n   {\r\n        /// <summary>\n        /// x\n        /// </summary>\n        private int x;\r\n\r\n        private void M() { }\r\n\r\n\r\n        private int y;\n   }\n}\n",
        "end_of_line = crlf\ndotnet_style_require_accessibility_modifiers = always:warning\ndotnet_diagnostic.IDE0040.severity = warning",
    );
}

#[test]
fn code_style_blank_line_after_a_new_close_brace_goes_before_a_documentation_comment() {
    // `LineBreaksAfterCloseBrace` reaches past a documentation comment, not past `//`,
    // `/* */` or a directive.
    assert_code_style(
        "class C\n{\n    void M(bool b)\n    {\n        if (b)\n            M(b);\n        /// d\n        M(b);\n        if (b)\n            M(b);\n        /// d\n        /// e\n        M(b);\n        if (b)\n            M(b);\n        /** f */\n        M(b);\n        if (b)\n            M(b);\n        // c\n        M(b);\n    }\n}\n",
        "class C\n{\n    void M(bool b)\n    {\n        if (b)\n        {\n            M(b);\n        }\n\n        /// d\n        M(b);\n        if (b)\n        {\n            M(b);\n        }\n\n        /// d\n        /// e\n        M(b);\n        if (b)\n        {\n            M(b);\n        }\n\n        /** f */\n        M(b);\n        if (b)\n        {\n            M(b);\n        }\n        // c\n        M(b);\n    }\n}\n",
        "csharp_prefer_braces = true:warning\ndotnet_diagnostic.IDE0011.severity = warning",
    );
}

#[test]
fn code_style_moved_usings_end_with_roslyn_separator_line() {
    // `MisplacedUsingDirectivesCodeFixProvider`: the line break of the last using, a hard
    // `\r\n` when the first member's leading trivia (without the file banner) does not start
    // with a line break, then that trivia. Outside: plain, with a banner, after blank lines.
    // Inside: block namespace, a comment before the member, blank lines, file-scoped.
    assert_code_style(
        "namespace N\n{\n    using System;\n    using System.IO;\n\n    class C {}\n}\n",
        "using System;\nusing System.IO;\n\r\nnamespace N\n{\n    class C {}\n}\n",
        "end_of_line = lf\ncsharp_using_directive_placement = outside_namespace:warning\ndotnet_diagnostic.IDE0065.severity = warning",
    );
    assert_code_style(
        "// h\n\nnamespace N\n{\n    using System;\n    class C {}\n}\n",
        "// h\n\nusing System;\n\r\nnamespace N\n{\n    class C {}\n}\n",
        "end_of_line = lf\ncsharp_using_directive_placement = outside_namespace:warning\ndotnet_diagnostic.IDE0065.severity = warning",
    );
    assert_code_style(
        "\n\nnamespace N\n{\n    using System;\n    class C {}\n}\n",
        "using System;\n\n\nnamespace N\n{\n    class C {}\n}\n",
        "end_of_line = lf\ncsharp_using_directive_placement = outside_namespace:warning\ndotnet_diagnostic.IDE0065.severity = warning",
    );
    assert_code_style(
        "using System;\n\nnamespace N\n{\n    class C {}\n}\n",
        "namespace N\n{\n    using System;\n\r\n    class C {}\n}\n",
        "end_of_line = lf\ncsharp_using_directive_placement = inside_namespace:warning\ndotnet_diagnostic.IDE0065.severity = warning",
    );
    assert_code_style(
        "using System;\nnamespace N\n{\n    // c\n    class C {}\n}\n",
        "namespace N\n{\n    using System;\n\r\n    // c\n    class C {}\n}\n",
        "end_of_line = lf\ncsharp_using_directive_placement = inside_namespace:warning\ndotnet_diagnostic.IDE0065.severity = warning",
    );
    assert_code_style(
        "using System;\nnamespace N\n{\n\n\n    class C {}\n}\n",
        "namespace N\n{\n    using System;\n\n\n    class C {}\n}\n",
        "end_of_line = lf\ncsharp_using_directive_placement = inside_namespace:warning\ndotnet_diagnostic.IDE0065.severity = warning",
    );
    assert_code_style(
        "using System;\nnamespace N;\n\nclass C {}\n",
        "namespace N;\n\nusing System;\n\nclass C {}\n",
        "end_of_line = lf\ncsharp_using_directive_placement = inside_namespace:warning\ndotnet_diagnostic.IDE0065.severity = warning",
    );
    assert_code_style(
        "using System;\nnamespace N;\nclass C {}\n",
        "namespace N;\n\nusing System;\n\r\nclass C {}\n",
        "end_of_line = lf\ncsharp_using_directive_placement = inside_namespace:warning\ndotnet_diagnostic.IDE0065.severity = warning",
    );
    assert_code_style(
        "using System;\nnamespace N\n{\n\n    class C {}\n}\n",
        "namespace N\n{\n    using System;\n\n    class C {}\n}\n",
        "end_of_line = lf\ncsharp_using_directive_placement = inside_namespace:warning\ndotnet_diagnostic.IDE0065.severity = warning",
    );
}

// --- Expression-bodied members (IDE0021-IDE0027, IDE0061): each input is a probe file
// and each expected output what `dotnet format style --severity warn` wrote for it.

#[test]
fn code_style_expression_bodies_when_on_single_line() {
    assert_code_style(
        r#"using System;
class A
{
    int _x;
    public int P1 { get { return 1; } }
    public int P2
    {
        get { return 2; }
    }
    public int P3
    {
        get
        {
            return 3; // t
        }
    }
    public int P4
    {
        get => _x;
    }
    public int P5 { get { return _x; } set { _x = value; } }
    public int this[int i] { get { return i; } }
    public A() { _x = 1; }
    public int M1() { return 1; }
    public void M2() { Console.WriteLine(); }
    public int M3()
    {
        return 1 +
            2;
    }
    public void M4()
    {
        throw new Exception();
    }
    public static A operator +(A a, A b) { return a; }
    public static implicit operator int(A a) { return a._x; }
    public void M5()
    {
        int Local() { return 1; }
        void Local2()
        {
            Console.WriteLine();
        }
    }
    public event EventHandler E { add { Console.WriteLine(); } remove { Console.WriteLine(); } }
    // comment before
    public int M6() /* after */ { return 1; }
    public int M7()
    {
        // leading
        return 1;
    }
    ~A() { Console.WriteLine(); }
}
"#,
        r#"using System;
class A
{
    int _x;
    public int P1 => 1;
    public int P2 => 2;
    public int P3 => 3; // t
    public int P4 => _x;
    public int P5 { get => _x; set => _x = value; }
    public int this[int i] => i;
    public A() => _x = 1;
    public int M1() => 1;
    public void M2() => Console.WriteLine();
    public int M3()
    {
        return 1 +
            2;
    }
    public void M4() => throw new Exception();
    public static A operator +(A a, A b) => a;
    public static implicit operator int(A a) => a._x;
    public void M5()
    {
        int Local() => 1;
        void Local2() => Console.WriteLine();
    }
    public event EventHandler E { add => Console.WriteLine(); remove => Console.WriteLine(); }
    // comment before
    public int M6() => 1; /* after */
    public int M7() =>
        // leading
        1;
    ~A() { Console.WriteLine(); }
}
"#,
        r#"csharp_style_expression_bodied_methods = when_on_single_line:warning
csharp_style_expression_bodied_constructors = true:warning
csharp_style_expression_bodied_operators = when_on_single_line:warning
csharp_style_expression_bodied_properties = true:warning
csharp_style_expression_bodied_indexers = true:warning
csharp_style_expression_bodied_accessors = true:warning
csharp_style_expression_bodied_local_functions = when_on_single_line:warning
dotnet_diagnostic.IDE0021.severity = warning
dotnet_diagnostic.IDE0022.severity = warning
dotnet_diagnostic.IDE0023.severity = warning
dotnet_diagnostic.IDE0024.severity = warning
dotnet_diagnostic.IDE0025.severity = warning
dotnet_diagnostic.IDE0026.severity = warning
dotnet_diagnostic.IDE0027.severity = warning
dotnet_diagnostic.IDE0061.severity = warning"#,
    );
}

#[test]
fn code_style_expression_bodies_for_properties_and_accessors() {
    assert_code_style(
        r#"class B
{
    int _x;
    public int P1 { get { return 1; } } // trailing
    public int P2
    {
        get
        {
            // c
            return 2;
        }
    }
    public int P3
    {
        get { return _x; }
        set { _x = value; }
    }
    public int P4 { get { return _x; } private set { _x = value; } }
    public int M1() { return 1; } public int M2() { return 2; }
    public int M3() {
        return 3;
    }
}
"#,
        r#"class B
{
    int _x;
    public int P1 => 1;  // trailing
    public int P2 =>
        // c
        2;
    public int P3
    { get => _x; set => _x = value;
    }
    public int P4 { get => _x; private set => _x = value; }
    public int M1() => 1; public int M2() => 2;
    public int M3() => 3;
}
"#,
        r#"csharp_style_expression_bodied_methods = when_on_single_line:warning
csharp_style_expression_bodied_constructors = true:warning
csharp_style_expression_bodied_operators = when_on_single_line:warning
csharp_style_expression_bodied_properties = true:warning
csharp_style_expression_bodied_indexers = true:warning
csharp_style_expression_bodied_accessors = true:warning
csharp_style_expression_bodied_local_functions = when_on_single_line:warning
dotnet_diagnostic.IDE0021.severity = warning
dotnet_diagnostic.IDE0022.severity = warning
dotnet_diagnostic.IDE0023.severity = warning
dotnet_diagnostic.IDE0024.severity = warning
dotnet_diagnostic.IDE0025.severity = warning
dotnet_diagnostic.IDE0026.severity = warning
dotnet_diagnostic.IDE0027.severity = warning
dotnet_diagnostic.IDE0061.severity = warning"#,
    );
}

#[test]
fn code_style_expression_bodies_keep_comments_and_continuation_lines() {
    assert_code_style(
        r#"using System;
class A
{
    int _x;
    public int M1()
    {
      // odd indent
        return 1;
    }
    public int M2()
    {
        return 1 +
            2 +
               3;
    }
    public int M3()
    {
        return Foo(1,
                   2);
    }
    int Foo(int a, int b) { return a; }
    public int P1
    {
        get { return _x; }
        set
        {
            _x = value;
            _x++;
        }
    }
    public int P2
    {
        get
        {
            return _x;
        }
        set
        {
            _x = value;
        }
    }
    public int P3 { get
        {
            return _x;
        }
    }
    public int  M4( )  {  return  1 ;  }
    public void M5()
    {
        Console.WriteLine(); // c1
    }
    public int M6()
    {
        return 1;
        // after
    }
    public int M7()
    {
        return 1; /* a */ // b
    }
}
"#,
        r#"using System;
class A
{
    int _x;
    public int M1() =>
        // odd indent
        1;
    public int M2() => 1 +
            2 +
               3;
    public int M3() => Foo(1,
                   2);
    int Foo(int a, int b) => a;
    public int P1
    {
        get => _x;
        set
        {
            _x = value;
            _x++;
        }
    }
    public int P2
    {
        get => _x; set => _x = value;
    }
    public int P3 => _x;
    public int M4() => 1;
    public void M5() => Console.WriteLine(); // c1
    public int M6() => 1;// after
    public int M7() => 1; /* a */ // b
}
"#,
        r#"csharp_style_expression_bodied_methods = true:warning
csharp_style_expression_bodied_constructors = true:warning
csharp_style_expression_bodied_operators = true:warning
csharp_style_expression_bodied_properties = true:warning
csharp_style_expression_bodied_indexers = true:warning
csharp_style_expression_bodied_accessors = true:warning
csharp_style_expression_bodied_local_functions = true:warning
dotnet_diagnostic.IDE0021.severity = warning
dotnet_diagnostic.IDE0022.severity = warning
dotnet_diagnostic.IDE0023.severity = warning
dotnet_diagnostic.IDE0024.severity = warning
dotnet_diagnostic.IDE0025.severity = warning
dotnet_diagnostic.IDE0026.severity = warning
dotnet_diagnostic.IDE0027.severity = warning
dotnet_diagnostic.IDE0061.severity = warning"#,
    );
}

#[test]
fn code_style_expression_bodied_accessors_collapse_when_no_body_remains() {
    assert_code_style(
        r#"using System;
class C6
{
    int _x;
    public int P
    {
        get
        { return _x; }
        set { _x = value; }
    }
}
"#,
        r#"using System;
class C6
{
    int _x;
    public int P
    { get => _x; set => _x = value;
    }
}
"#,
        r#"csharp_style_expression_bodied_methods = true:warning
csharp_style_expression_bodied_constructors = true:warning
csharp_style_expression_bodied_operators = true:warning
csharp_style_expression_bodied_properties = true:warning
csharp_style_expression_bodied_indexers = true:warning
csharp_style_expression_bodied_accessors = true:warning
csharp_style_expression_bodied_local_functions = true:warning
dotnet_diagnostic.IDE0021.severity = warning
dotnet_diagnostic.IDE0022.severity = warning
dotnet_diagnostic.IDE0023.severity = warning
dotnet_diagnostic.IDE0024.severity = warning
dotnet_diagnostic.IDE0025.severity = warning
dotnet_diagnostic.IDE0026.severity = warning
dotnet_diagnostic.IDE0027.severity = warning
dotnet_diagnostic.IDE0061.severity = warning"#,
    );
}

#[test]
fn code_style_expression_bodied_accessors_keep_lines_after_their_keywords() {
    assert_code_style(
        r#"using System;
class C4
{
    int _x;
    public event EventHandler E
    {
        add
        {
            Console.WriteLine();
        }
        remove
        {
            Console.WriteLine();
        }
    }
}
"#,
        r#"using System;
class C4
{
    int _x;
    public event EventHandler E
    {
        add => Console.WriteLine(); remove => Console.WriteLine();
    }
}
"#,
        r#"csharp_style_expression_bodied_methods = true:warning
csharp_style_expression_bodied_constructors = true:warning
csharp_style_expression_bodied_operators = true:warning
csharp_style_expression_bodied_properties = true:warning
csharp_style_expression_bodied_indexers = true:warning
csharp_style_expression_bodied_accessors = true:warning
csharp_style_expression_bodied_local_functions = true:warning
dotnet_diagnostic.IDE0021.severity = warning
dotnet_diagnostic.IDE0022.severity = warning
dotnet_diagnostic.IDE0023.severity = warning
dotnet_diagnostic.IDE0024.severity = warning
dotnet_diagnostic.IDE0025.severity = warning
dotnet_diagnostic.IDE0026.severity = warning
dotnet_diagnostic.IDE0027.severity = warning
dotnet_diagnostic.IDE0061.severity = warning"#,
    );
}

#[test]
fn code_style_expression_bodied_accessors_keep_a_remaining_block_body() {
    assert_code_style(
        r#"using System;
class C1
{
    int _x;
    public int P
    {
        get
        {
            return _x;
        }
        set
        {
            _x = value;
            _x++;
        }
    }
}
"#,
        r#"using System;
class C1
{
    int _x;
    public int P
    {
        get => _x;
        set
        {
            _x = value;
            _x++;
        }
    }
}
"#,
        r#"csharp_style_expression_bodied_methods = true:warning
csharp_style_expression_bodied_constructors = true:warning
csharp_style_expression_bodied_operators = true:warning
csharp_style_expression_bodied_properties = true:warning
csharp_style_expression_bodied_indexers = true:warning
csharp_style_expression_bodied_accessors = true:warning
csharp_style_expression_bodied_local_functions = true:warning
dotnet_diagnostic.IDE0021.severity = warning
dotnet_diagnostic.IDE0022.severity = warning
dotnet_diagnostic.IDE0023.severity = warning
dotnet_diagnostic.IDE0024.severity = warning
dotnet_diagnostic.IDE0025.severity = warning
dotnet_diagnostic.IDE0026.severity = warning
dotnet_diagnostic.IDE0027.severity = warning
dotnet_diagnostic.IDE0061.severity = warning"#,
    );
}

#[test]
fn code_style_expression_bodied_accessors_keep_the_gap_before_the_list() {
    assert_code_style(
        r#"using System;
class C8
{
    int _x;
    public int P { get
        { return _x; }
        set { _x = value; }
    }
}
"#,
        r#"using System;
class C8
{
    int _x;
    public int P { get => _x; set => _x = value;
    }
}
"#,
        r#"csharp_style_expression_bodied_methods = true:warning
csharp_style_expression_bodied_constructors = true:warning
csharp_style_expression_bodied_operators = true:warning
csharp_style_expression_bodied_properties = true:warning
csharp_style_expression_bodied_indexers = true:warning
csharp_style_expression_bodied_accessors = true:warning
csharp_style_expression_bodied_local_functions = true:warning
dotnet_diagnostic.IDE0021.severity = warning
dotnet_diagnostic.IDE0022.severity = warning
dotnet_diagnostic.IDE0023.severity = warning
dotnet_diagnostic.IDE0024.severity = warning
dotnet_diagnostic.IDE0025.severity = warning
dotnet_diagnostic.IDE0026.severity = warning
dotnet_diagnostic.IDE0027.severity = warning
dotnet_diagnostic.IDE0061.severity = warning"#,
    );
}

#[test]
fn code_style_block_bodies_move_comments_and_space_members() {
    assert_code_style(
        r#"using System;
class A
{
    int _x;
    public string M1(int a, int b) => Foo(a,
        b);
    public string M2(int a, int b) =>
        Foo(a,
            b);
    public string M3(int a, int b)
        => Foo(a,
               b);
    string Foo(int a, int b) => "";
    public int P1 =>
        // c1
        _x;
    public int P2
        // c2
        => _x;
    public void M4() => // c3
        Console.WriteLine();
    public void M5() =>
        Console.WriteLine(
            1);
    public int M6() => _x; // t1
    public int M7() => _x;

    // between
    public int M8() => _x;
    /// <summary>doc</summary>
    public int M9() => _x;
    public int M10() => _x; public int M11() => _x;
    public int M12() => _x;
}
"#,
        r#"using System;
class A
{
    int _x;
    public string M1(int a, int b)
    {
        return Foo(a,
        b);
    }

    public string M2(int a, int b)
    {
        return Foo(a,
                b);
    }

    public string M3(int a, int b)
    {
        return Foo(a,
                   b);
    }

    string Foo(int a, int b)
    {
        return "";
    }

    public int P1
    {
        get
        {
            // c1
            return _x;
        }
    }

    public int P2
    {
        get
        {
            // c2
            return _x;
        }
    }

    public void M4()
    {
        // c3
        Console.WriteLine();
    }

    public void M5()
    {
        Console.WriteLine(
                1);
    }

    public int M6()
    {
        return _x; // t1
    }

    public int M7()
    {
        return _x;
    }

    // between
    public int M8()
    {
        return _x;
    }

    /// <summary>doc</summary>
    public int M9()
    {
        return _x;
    }

    public int M10()
    {
        return _x;
    }

    public int M11()
    {
        return _x;
    }

    public int M12()
    {
        return _x;
    }
}
"#,
        r#"csharp_style_expression_bodied_methods = false:warning
csharp_style_expression_bodied_constructors = false:warning
csharp_style_expression_bodied_operators = false:warning
csharp_style_expression_bodied_properties = false:warning
csharp_style_expression_bodied_indexers = false:warning
csharp_style_expression_bodied_accessors = false:warning
csharp_style_expression_bodied_local_functions = false:warning
csharp_style_expression_bodied_lambdas = false:warning
dotnet_diagnostic.IDE0021.severity = warning
dotnet_diagnostic.IDE0022.severity = warning
dotnet_diagnostic.IDE0023.severity = warning
dotnet_diagnostic.IDE0024.severity = warning
dotnet_diagnostic.IDE0025.severity = warning
dotnet_diagnostic.IDE0026.severity = warning
dotnet_diagnostic.IDE0027.severity = warning
dotnet_diagnostic.IDE0053.severity = warning
dotnet_diagnostic.IDE0061.severity = warning"#,
    );
}

#[test]
fn code_style_block_bodies_shift_continuation_lines_of_each_id_pass() {
    assert_code_style(
        r#"class A
{
    public string V2(int a, int b) =>
            Foo(a,
                b);
    public string V3(int a, int b)
            => Foo(a,
                   b);
    public string V4 =>
        Foo(1,
            2);
    public string V5 => Foo(1,
        2);
    public string V6(int a, int b) =>
      Foo(a,
          b);
    string Foo(int a, int b) { return ""; }
    void V7() { int L() =>
            Foo(1,
                2).Length; }
}
"#,
        r#"class A
{
    public string V2(int a, int b)
    {
        return Foo(a,
                b);
    }

    public string V3(int a, int b)
    {
        return Foo(a,
                       b);
    }

    public string V4
    {
        get
        {
            return Foo(1,
            2);
        }
    }

    public string V5
    {
        get
        {
            return Foo(1,
                2);
        }
    }

    public string V6(int a, int b)
    {
        return Foo(a,
          b);
    }

    string Foo(int a, int b) { return ""; }
    void V7() {
        int L()
        {
            return Foo(1,
                2).Length;
        }
    }
}
"#,
        r#"csharp_style_expression_bodied_methods = false:warning
csharp_style_expression_bodied_constructors = false:warning
csharp_style_expression_bodied_operators = false:warning
csharp_style_expression_bodied_properties = false:warning
csharp_style_expression_bodied_indexers = false:warning
csharp_style_expression_bodied_accessors = false:warning
csharp_style_expression_bodied_local_functions = false:warning
csharp_style_expression_bodied_lambdas = false:warning
dotnet_diagnostic.IDE0021.severity = warning
dotnet_diagnostic.IDE0022.severity = warning
dotnet_diagnostic.IDE0023.severity = warning
dotnet_diagnostic.IDE0024.severity = warning
dotnet_diagnostic.IDE0025.severity = warning
dotnet_diagnostic.IDE0026.severity = warning
dotnet_diagnostic.IDE0027.severity = warning
dotnet_diagnostic.IDE0053.severity = warning
dotnet_diagnostic.IDE0061.severity = warning"#,
    );
}

#[test]
fn code_style_block_bodies_shift_continuation_lines_after_a_new_brace() {
    assert_code_style(
        r#"class A
{
    string Foo(int a, int b) { return ""; }
    public string E4(int a, int b) =>
    Foo(a,
        b);
    public string E6(int a, int b) =>
      Foo(a,
          b);
    public string E8(int a, int b) =>
        Foo(a,
            b);
    public string E10(int a, int b) =>
          Foo(a,
              b);
    public string E12(int a, int b) =>
            Foo(a,
                b);
    public string E16(int a, int b) =>
                Foo(a,
                    b);
    public string B4(int a, int b) => Foo(a,
    b);
    public string B8(int a, int b) => Foo(a,
        b);
    public string B12(int a, int b) => Foo(a,
            b);
    public string B20(int a, int b) => Foo(a,
                    b);
    public string B30(int a, int b) => Foo(a,
                              b);
    public string C4(int a, int b) =>
        Foo(a,
    b);
    public string C8(int a, int b) =>
        Foo(a,
        b);
    public string C12(int a, int b) =>
        Foo(a,
            b);
    public string C20(int a, int b) =>
        Foo(a,
                    b);
}
"#,
        r#"class A
{
    string Foo(int a, int b) { return ""; }
    public string E4(int a, int b)
    {
        return Foo(a,
        b);
    }

    public string E6(int a, int b)
    {
        return Foo(a,
              b);
    }

    public string E8(int a, int b)
    {
        return Foo(a,
                b);
    }

    public string E10(int a, int b)
    {
        return Foo(a,
                  b);
    }

    public string E12(int a, int b)
    {
        return Foo(a,
                    b);
    }

    public string E16(int a, int b)
    {
        return Foo(a,
                        b);
    }

    public string B4(int a, int b)
    {
        return Foo(a,
        b);
    }

    public string B8(int a, int b)
    {
        return Foo(a,
            b);
    }

    public string B12(int a, int b)
    {
        return Foo(a,
                b);
    }

    public string B20(int a, int b)
    {
        return Foo(a,
                        b);
    }

    public string B30(int a, int b)
    {
        return Foo(a,
                                  b);
    }

    public string C4(int a, int b)
    {
        return Foo(a,
        b);
    }

    public string C8(int a, int b)
    {
        return Foo(a,
            b);
    }

    public string C12(int a, int b)
    {
        return Foo(a,
                b);
    }

    public string C20(int a, int b)
    {
        return Foo(a,
                        b);
    }
}
"#,
        r#"csharp_style_expression_bodied_methods = false:warning
csharp_style_expression_bodied_constructors = false:warning
csharp_style_expression_bodied_operators = false:warning
csharp_style_expression_bodied_properties = false:warning
csharp_style_expression_bodied_indexers = false:warning
csharp_style_expression_bodied_accessors = false:warning
csharp_style_expression_bodied_local_functions = false:warning
csharp_style_expression_bodied_lambdas = false:warning
dotnet_diagnostic.IDE0021.severity = warning
dotnet_diagnostic.IDE0022.severity = warning
dotnet_diagnostic.IDE0023.severity = warning
dotnet_diagnostic.IDE0024.severity = warning
dotnet_diagnostic.IDE0025.severity = warning
dotnet_diagnostic.IDE0026.severity = warning
dotnet_diagnostic.IDE0027.severity = warning
dotnet_diagnostic.IDE0053.severity = warning
dotnet_diagnostic.IDE0061.severity = warning"#,
    );
}

#[test]
fn code_style_block_bodies_shift_signature_continuation_lines() {
    assert_code_style(
        r#"class A
{
    string Foo(int a, int b) { return ""; }
    void X() => Foo(1, 2);
    public string B(int a,
        int b) => Foo(a,
            b);
    void Y() => Foo(1, 2);
    public string C(int a,
        int b) => Foo(a, b);
    void Z() => Foo(1, 2);
    public string D(int a, int b) => Foo(a, b) +
        Foo(a,
            b);
    void W() => Foo(1, 2);
    public string E(int a, int b)
        where T : class => Foo(a,
            b);
}
"#,
        r#"class A
{
    string Foo(int a, int b) { return ""; }
    void X()
    {
        Foo(1, 2);
    }

    public string B(int a,
            int b)
    {
        return Foo(a,
                b);
    }

    void Y()
    {
        Foo(1, 2);
    }

    public string C(int a,
            int b)
    {
        return Foo(a, b);
    }

    void Z()
    {
        Foo(1, 2);
    }

    public string D(int a, int b)
    {
        return Foo(a, b) +
            Foo(a,
                b);
    }

    void W()
    {
        Foo(1, 2);
    }

    public string E(int a, int b)
            where T : class
    {
        return Foo(a,
                b);
    }
}
"#,
        r#"csharp_style_expression_bodied_methods = false:warning
csharp_style_expression_bodied_constructors = false:warning
csharp_style_expression_bodied_operators = false:warning
csharp_style_expression_bodied_properties = false:warning
csharp_style_expression_bodied_indexers = false:warning
csharp_style_expression_bodied_accessors = false:warning
csharp_style_expression_bodied_local_functions = false:warning
csharp_style_expression_bodied_lambdas = false:warning
dotnet_diagnostic.IDE0021.severity = warning
dotnet_diagnostic.IDE0022.severity = warning
dotnet_diagnostic.IDE0023.severity = warning
dotnet_diagnostic.IDE0024.severity = warning
dotnet_diagnostic.IDE0025.severity = warning
dotnet_diagnostic.IDE0026.severity = warning
dotnet_diagnostic.IDE0027.severity = warning
dotnet_diagnostic.IDE0053.severity = warning
dotnet_diagnostic.IDE0061.severity = warning"#,
    );
}

#[test]
fn code_style_expression_bodies_from_any_statement_and_member_kind() {
    assert_code_style(
        r#"using System;
using System.Threading.Tasks;
class A
{
    int _x;
    event EventHandler _e;
    public A(int x) : this()
    {
        _x = x;
    }
    public A() { }
    public int M1()
        // before brace
    {
        return 1;
    }
    public int M2()
    { // after brace
        return 2;
    }
    public async Task M3()
    {
        await Task.Delay(1);
    }
    public void M4() { throw new InvalidOperationException(); }
    public static A operator +(A a, A b) { return a; }
    public static implicit operator int(A a) { return a._x; }
    public int this[int i] { get { return i; } }
    public int P1
    {
        // get comment
        get { return _x; }
        set { _x = value; }
    }
    public int P2 { get { return _x; } init { _x = value; } }
    public event EventHandler E { add { _e += value; } remove { _e -= value; } }
    public string S1() { return @"a
b"; }
    public string S2() { return """
        raw
        """; }
    public int M5()
    {
        return 1; // one
    } // two
    public int M6()
    {
        return 1;

    }
    public void M7()
    {
        int L() { return 1; }
        L();
    }
    public int M8() { return _x +
        1; }
}
"#,
        r#"using System;
using System.Threading.Tasks;
class A
{
    int _x;
    event EventHandler _e;
    public A(int x) : this() => _x = x;
    public A() { }
    public int M1() => 1;
    public int M2() => 2;
    public async Task M3() => await Task.Delay(1);
    public void M4() => throw new InvalidOperationException();
    public static A operator +(A a, A b) => a;
    public static implicit operator int(A a) => a._x;
    public int this[int i] => i;
    public int P1
    {
        // get comment
        get         // get comment
        => _x; set => _x = value;
    }
    public int P2 { get => _x; init => _x = value; }
    public event EventHandler E { add => _e += value; remove => _e -= value; }
    public string S1() => @"a
b";
    public string S2() => """
        raw
        """;
    public int M5() => 1; // one // two
    public int M6() => 1;
    public void M7()
    {
        int L() => 1;
        L();
    }
    public int M8() => _x +
        1;
}
"#,
        r#"csharp_style_expression_bodied_methods = true:warning
csharp_style_expression_bodied_constructors = true:warning
csharp_style_expression_bodied_operators = true:warning
csharp_style_expression_bodied_properties = true:warning
csharp_style_expression_bodied_indexers = true:warning
csharp_style_expression_bodied_accessors = true:warning
csharp_style_expression_bodied_local_functions = true:warning
dotnet_diagnostic.IDE0021.severity = warning
dotnet_diagnostic.IDE0022.severity = warning
dotnet_diagnostic.IDE0023.severity = warning
dotnet_diagnostic.IDE0024.severity = warning
dotnet_diagnostic.IDE0025.severity = warning
dotnet_diagnostic.IDE0026.severity = warning
dotnet_diagnostic.IDE0027.severity = warning
dotnet_diagnostic.IDE0061.severity = warning"#,
    );
}

#[test]
fn code_style_block_bodies_for_every_member_kind() {
    assert_code_style(
        r#"using System;
using System.Threading.Tasks;
using MyTask = System.Threading.Tasks.Task<int>;
class A
{
    int _x;
    event EventHandler _e;
    public A(int x) => _x = x;
    public async Task M1() => await Task.Delay(1);
    public async Task<int> M2() => await Task.FromResult(1);
    public async void M3() => await Task.Delay(1);
    public async ValueTask M4() => await Task.Delay(1);
    public async MyTask M5() => await Task.FromResult(1);
    public static A operator +(A a, A b) => a;
    public static implicit operator int(A a) => a._x;
    public int this[int i] => i;
    public int M6() => throw new InvalidOperationException();
    public int P1 => throw new InvalidOperationException();
    public void M7()
    {
        int L() => 1;
        L();
        void K() => L(); // after
    }
    public event EventHandler E { add => _e += value; remove => _e -= value; }
    public int P2
    {
        // get
        get => _x;

        // set
        set => _x = value;
    }
    public int P3
        => _x +
            1;
    void IDisposable.Dispose() => _x = 0;
    public int M8() => _x;


    public int M9() => _x;
    #region R
    public int M10() => _x;
    #endregion
    public int M11() => _x;
}
"#,
        r#"using System;
using System.Threading.Tasks;
using MyTask = System.Threading.Tasks.Task<int>;
class A
{
    int _x;
    event EventHandler _e;
    public A(int x)
    {
        _x = x;
    }

    public async Task M1()
    {
        await Task.Delay(1);
    }

    public async Task<int> M2()
    {
        return await Task.FromResult(1);
    }

    public async void M3()
    {
        await Task.Delay(1);
    }

    public async ValueTask M4()
    {
        await Task.Delay(1);
    }

    public async MyTask M5()
    {
        return await Task.FromResult(1);
    }

    public static A operator +(A a, A b)
    {
        return a;
    }

    public static implicit operator int(A a)
    {
        return a._x;
    }

    public int this[int i]
    {
        get
        {
            return i;
        }
    }

    public int M6()
    {
        throw new InvalidOperationException();
    }

    public int P1
    {
        get
        {
            throw new InvalidOperationException();
        }
    }

    public void M7()
    {
        int L()
        {
            return 1;
        }

        L();
        void K()
        {
            L(); // after
        }
    }
    public event EventHandler E
    {
        add
        {
            _e += value;
        }

        remove
        {
            _e -= value;
        }
    }
    public int P2
    {
        // get
        get
        {
            return _x;
        }

        // set
        set
        {
            _x = value;
        }
    }
    public int P3
    {
        get
        {
            return _x +
                1;
        }
    }

    void IDisposable.Dispose()
    {
        _x = 0;
    }

    public int M8()
    {
        return _x;
    }

    public int M9()
    {
        return _x;
    }
    #region R
    public int M10()
    {
        return _x;
    }
    #endregion
    public int M11()
    {
        return _x;
    }
}
"#,
        r#"csharp_style_expression_bodied_methods = false:warning
csharp_style_expression_bodied_constructors = false:warning
csharp_style_expression_bodied_operators = false:warning
csharp_style_expression_bodied_properties = false:warning
csharp_style_expression_bodied_indexers = false:warning
csharp_style_expression_bodied_accessors = false:warning
csharp_style_expression_bodied_local_functions = false:warning
csharp_style_expression_bodied_lambdas = false:warning
dotnet_diagnostic.IDE0021.severity = warning
dotnet_diagnostic.IDE0022.severity = warning
dotnet_diagnostic.IDE0023.severity = warning
dotnet_diagnostic.IDE0024.severity = warning
dotnet_diagnostic.IDE0025.severity = warning
dotnet_diagnostic.IDE0026.severity = warning
dotnet_diagnostic.IDE0027.severity = warning
dotnet_diagnostic.IDE0053.severity = warning
dotnet_diagnostic.IDE0061.severity = warning"#,
    );
}

/// The `#if`/`#else`/`#endif` around a `return` goes with the expression body
/// (`HasAcceptableDirectiveShape`), in a project that defines `DEBUG`.
#[test]
fn code_style_expression_bodies_take_an_if_else_chain_around_the_statement() {
    let mut options = code_style_options(r#"csharp_style_expression_bodied_methods = true:warning
csharp_style_expression_bodied_constructors = true:warning
csharp_style_expression_bodied_operators = true:warning
csharp_style_expression_bodied_properties = true:warning
csharp_style_expression_bodied_indexers = true:warning
csharp_style_expression_bodied_accessors = true:warning
csharp_style_expression_bodied_local_functions = true:warning
dotnet_diagnostic.IDE0021.severity = warning
dotnet_diagnostic.IDE0022.severity = warning
dotnet_diagnostic.IDE0023.severity = warning
dotnet_diagnostic.IDE0024.severity = warning
dotnet_diagnostic.IDE0025.severity = warning
dotnet_diagnostic.IDE0026.severity = warning
dotnet_diagnostic.IDE0027.severity = warning
dotnet_diagnostic.IDE0061.severity = warning"#);
    options.preprocessor_symbols = Some(vec!["DEBUG".to_string(), "TRACE".to_string()]);
    let input = r#"class B
{
    int _x;
    public int P1
    {
        // get comment
        get
        {
            return _x;
        }
    }
    public int P2
    {
        get
        {
            // in block
              // second
            return _x;
        }
    }
    public int P3 {
        get {
            return _x;
        }
    }
    public void M1() {
        _x = 1;
    }
    public int this[int i] { get { return i; } }

    public int M2()
    {
#if DEBUG
        return 1;
#else
        return 2;
#endif
    }
}
"#;
    let first = format_str_with_mode(input, &options, FormatMode::CodeStyle);
    assert_eq!(first.formatted, r#"class B
{
    int _x;
    public int P1
        // get comment
        => _x;
    public int P2 =>
        // in block
        // second
        _x;
    public int P3 => _x;
    public void M1() => _x = 1;
    public int this[int i] => i;

    public int M2() =>
#if DEBUG
        1;
#else
        return 2;
#endif

}
"#);
    let second = format_str_with_mode(&first.formatted, &options, FormatMode::CodeStyle);
    assert_eq!(second.formatted, first.formatted, "code style is not idempotent");
}

/// Other directives (`#pragma`, `#region`) around the statement go with the expression too;
/// an `#if` without `#else` keeps the block.
#[test]
fn code_style_expression_bodies_take_pragmas_and_regions_around_the_statement() {
    let mut options = code_style_options(r#"csharp_style_expression_bodied_methods = when_on_single_line:warning
csharp_style_expression_bodied_constructors = true:warning
csharp_style_expression_bodied_operators = when_on_single_line:warning
csharp_style_expression_bodied_properties = true:warning
csharp_style_expression_bodied_indexers = true:warning
csharp_style_expression_bodied_accessors = true:warning
csharp_style_expression_bodied_local_functions = when_on_single_line:warning
dotnet_diagnostic.IDE0021.severity = warning
dotnet_diagnostic.IDE0022.severity = warning
dotnet_diagnostic.IDE0023.severity = warning
dotnet_diagnostic.IDE0024.severity = warning
dotnet_diagnostic.IDE0025.severity = warning
dotnet_diagnostic.IDE0026.severity = warning
dotnet_diagnostic.IDE0027.severity = warning
dotnet_diagnostic.IDE0061.severity = warning
csharp_style_expression_bodied_properties = true:warning
csharp_style_expression_bodied_accessors = true:warning"#);
    options.preprocessor_symbols = Some(vec!["NET".to_string()]);
    let input = r#"using System;
using System.Reflection;

static class A
{
    public static MethodInfo M1(this Delegate d)
    {
#if NET
        return d.Method;
#else
        return d.GetMethodInfo();
#endif
    }

    public static MethodInfo M2(this Delegate d)
    {
#if NOTDEF
        return d.Method;
#else
        return d.GetMethodInfo();
#endif
    }

    public static void M3(Array array, int index)
    {
#pragma warning disable RCS1079 // Throwing.
        throw new NotImplementedException();
#pragma warning restore RCS1079 // Throwing.
    }

    public static void M4()
    {
#pragma warning disable 0618
        Console.WriteLine();
#pragma warning restore 0618
    }

    public static int M5()
    {
        #region r
        return 1;
        #endregion
    }

    public static int M6()
    {
#if NET
        return 1;
#endif
    }

    public static int M7()
    {
#if NOTDEF
        return 2;
#elif NET
        return 1;
#else
        return 3;
#endif
    }

    public static int M8() => 1;
}
"#;
    let first = format_str_with_mode(input, &options, FormatMode::CodeStyle);
    assert_eq!(first.formatted, r#"using System;
using System.Reflection;

static class A
{
    public static MethodInfo M1(this Delegate d) =>
#if NET
        d.Method;
#else
        return d.GetMethodInfo();
#endif


    public static MethodInfo M2(this Delegate d) =>
#if NOTDEF
        return d.Method;
#else
        d.GetMethodInfo();
#endif


    public static void M3(Array array, int index) =>
#pragma warning disable RCS1079 // Throwing.
        throw new NotImplementedException();
#pragma warning restore RCS1079 // Throwing.


    public static void M4() =>
#pragma warning disable 0618
        Console.WriteLine();
#pragma warning restore 0618


    public static int M5() =>
    #region r
        1;
    #endregion


    public static int M6()
    {
#if NET
        return 1;
#endif
    }

    public static int M7() =>
#if NOTDEF
        return 2;
#elif NET
        1;
#else
        return 3;
#endif


    public static int M8() => 1;
}
"#);
    let second = format_str_with_mode(&first.formatted, &options, FormatMode::CodeStyle);
    assert_eq!(second.formatted, first.formatted, "code style is not idempotent");
}

/// The line break after a doc comment that follows a new `}` keeps its text (LF in a CRLF file).
#[test]
fn code_style_block_bodies_keep_the_line_break_of_a_following_doc_comment() {
    assert_code_style(
        "class C\r\n{\r\n    public C(int x) => X = x;\r\n\r\n    /// <summary>X.</summary>\n    public int X { get; }\r\n}\r\n",
        "class C\r\n{\r\n    public C(int x)\r\n    {\r\n        X = x;\r\n    }\r\n\r\n    /// <summary>X.</summary>\n    public int X { get; }\r\n}\r\n",
        "end_of_line = crlf\ncsharp_style_expression_bodied_constructors = false:warning\ndotnet_diagnostic.IDE0021.severity = warning",
    );
}

/// After a member's new `}`, the comments and directives before the container's `}` keep
/// their lines; with only whitespace there, the `}` follows on the next line.
#[test]
fn code_style_block_bodies_keep_the_trivia_before_the_container_brace() {
    assert_code_style(
        r#"class A
{
    #region R1
    public int M() => 1;

    #endregion
}
class B
{
    public int M() => 1;

}
class C
{
    public int M() => 1;
    // c
}
class D
{
    public int M() => 1;

    // c

}
class E
{
    #region R
    public int M() => 1;
    #endregion
}
class F
{
    public int M() => 1;


    #region R
    #endregion
}
"#,
        r#"class A
{
    #region R1
    public int M()
    {
        return 1;
    }

    #endregion
}
class B
{
    public int M()
    {
        return 1;
    }
}
class C
{
    public int M()
    {
        return 1;
    }
    // c
}
class D
{
    public int M()
    {
        return 1;
    }

    // c

}
class E
{
    #region R
    public int M()
    {
        return 1;
    }
    #endregion
}
class F
{
    public int M()
    {
        return 1;
    }


    #region R
    #endregion
}
"#,
        r#"csharp_style_expression_bodied_methods = false:warning
csharp_style_expression_bodied_properties = false:warning
csharp_style_expression_bodied_accessors = false:warning
dotnet_diagnostic.IDE0022.severity = warning
dotnet_diagnostic.IDE0025.severity = warning
dotnet_diagnostic.IDE0027.severity = warning"#,
    );
}

/// Two fixes in a row: the kept `}` of the first type is not taken for a new one (no blank
/// line after it).
#[test]
fn code_style_block_bodies_leave_the_container_brace_alone() {
    assert_code_style(
        r#"class B
{
    public int M() => 1;

}
class C
{
    public int M() => 1;
}
"#,
        r#"class B
{
    public int M()
    {
        return 1;
    }
}
class C
{
    public int M()
    {
        return 1;
    }
}
"#,
        r#"csharp_style_expression_bodied_methods = false:warning
csharp_style_expression_bodied_properties = false:warning
csharp_style_expression_bodied_accessors = false:warning
dotnet_diagnostic.IDE0022.severity = warning
dotnet_diagnostic.IDE0025.severity = warning
dotnet_diagnostic.IDE0027.severity = warning"#,
    );
}

/// After IDE0160 re-indents the file, the member after a new `}` and its doc comment get the
/// indentation the cleanup computes, not the one they had.
#[test]
fn code_style_block_bodies_after_a_namespace_conversion_take_the_formatter_indentation() {
    assert_code_style(
        "namespace N;\n\npublic class V {\n\tconst string E = \"x\";\n\n\tpublic string Name => \"V\";\n\n\tpublic bool IsValid(string value) {\n\t\treturn true;\n\t}\n\n\t/// <summary>\n\t/// The expression.\n\t/// </summary>\n\tpublic string Expression => E;\n\n\tprotected string M(string c) {\n\t\treturn c;\n\t}\n}\n",
        "namespace N\n{\n  public class V {\n  \tconst string E = \"x\";\n\n\tpublic string Name\n\t{\n\t  get\n\t  {\n\t\treturn \"V\";\n\t  }\n\t}\n\n\tpublic bool IsValid(string value) {\n  \t\treturn true;\n  \t}\n\n\t/// <summary>\n\t/// The expression.\n\t/// </summary>\n\tpublic string Expression\n\t{\n\t  get\n\t  {\n\t\treturn E;\n\t  }\n\t}\n\n\tprotected string M(string c) {\n  \t\treturn c;\n  \t}\n  }\n}\n",
        "indent_style = tab\nindent_size = 2\ncsharp_style_namespace_declarations = block_scoped:warning\ndotnet_diagnostic.IDE0160.severity = warning\ncsharp_style_expression_bodied_methods = false:warning\ncsharp_style_expression_bodied_properties = false:warning\ncsharp_style_expression_bodied_accessors = false:warning\ndotnet_diagnostic.IDE0022.severity = warning\ndotnet_diagnostic.IDE0025.severity = warning\ndotnet_diagnostic.IDE0027.severity = warning",
    );
}
