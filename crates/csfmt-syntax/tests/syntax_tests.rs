use csfmt_syntax::{LineCol, LineIndex, SyntaxKind, parse, tokenize};

fn assert_clean_parse(src: &str) -> csfmt_syntax::Parse {
    let parsed = parse(src);
    assert_eq!(parsed.syntax().text(), src, "lossless round-trip failed");
    assert!(
        parsed.ok(),
        "expected clean parse, got errors: {:?}\nsource:\n{}",
        parsed.errors(),
        src
    );
    parsed
}

fn has_descendant(root: &csfmt_syntax::SyntaxNode, kind: SyntaxKind) -> bool {
    root.descendants().any(|n| n.kind() == kind)
}

fn count_descendants(root: &csfmt_syntax::SyntaxNode, kind: SyntaxKind) -> usize {
    root.descendants().filter(|n| n.kind() == kind).count()
}

// =============================================================================
// 1. Lexer: Trivia, Comments, XML Doc, Preprocessor Directives
// =============================================================================

#[test]
fn lexes_roslyn_trivia_comments_xml_doc_and_directives() {
    let src = concat!(
        "\u{feff}",
        "#define FOO\r\n",
        "#undef BAR\n",
        "#nullable enable\n",
        "#pragma warning disable CS0168\n",
        "#if FOO\n",
        "    #region Helpers\n",
        "/// <summary>Doc</summary>\n",
        "//// Regular 4-slash comment\n",
        "/* block\ncomment */\n",
        "class C {} // trailing\n",
        "#elif BAZ\n",
        "#else\n",
        "#warning check\n",
        "#error oops\n",
        "#line 42 \"file.cs\"\n",
        "#endregion\n",
        "#endif\n",
    );

    let tokens = tokenize(src);
    let mut reconstructed = String::new();
    for tok in &tokens {
        tok.write_full_text(&mut reconstructed);
    }
    assert_eq!(reconstructed, src);

    let all_trivia: Vec<_> = tokens
        .iter()
        .flat_map(|t| t.leading_trivia.iter().chain(t.trailing_trivia.iter()))
        .collect();

    assert!(all_trivia.iter().any(|t| t.kind == SyntaxKind::XmlDocComment && t.text.starts_with("/// <summary>")));
    assert!(all_trivia.iter().any(|t| t.kind == SyntaxKind::SingleLineComment && t.text.starts_with("////")));
    assert!(all_trivia.iter().any(|t| t.kind == SyntaxKind::SingleLineComment && t.text == "// trailing"));
    assert!(all_trivia.iter().any(|t| t.kind == SyntaxKind::MultiLineComment && t.text.contains("block\ncomment")));

    let directives: Vec<&str> = all_trivia
        .iter()
        .filter(|t| t.kind == SyntaxKind::PreprocessorDirective)
        .map(|t| t.text.as_str())
        .collect();
    assert_eq!(directives.len(), 13, "directives: {directives:?}");
    assert!(directives.contains(&"#region Helpers"));
    assert!(directives.contains(&"#nullable enable"));
    assert!(directives.contains(&"#pragma warning disable CS0168"));

    // Verify trailing newline attachment on `}` token
    let close_brace = tokens.iter().find(|t| t.kind == SyntaxKind::CloseBrace).unwrap();
    assert!(close_brace.has_trailing_newline());
    assert!(close_brace.trailing_trivia.iter().any(|t| t.kind == SyntaxKind::SingleLineComment));
}

#[test]
fn lexes_mixed_line_endings_and_trivia_helpers() {
    let src = "int a = 1;\r\n\nint b = 2;\r";
    let parsed = assert_clean_parse(src);
    let tokens: Vec<_> = parsed.syntax().tokens().collect();
    let semi1 = tokens.iter().find(|t| t.kind == SyntaxKind::Semicolon).unwrap();
    assert!(semi1.has_trailing_newline());
    assert!(!semi1.has_leading_newline());

    let second_int = tokens.iter().filter(|t| t.text == "int").nth(1).unwrap();
    assert!(second_int.has_leading_newline());
}

// =============================================================================
// 2. Lexer: All C# String Forms (Normal, Verbatim, Interpolated, Raw)
// =============================================================================

#[test]
fn lexes_regular_verbatim_and_utf8_strings() {
    let src = r#"
var a = "hello \"world\"\n";
var b = @"C:\dir\""quoted""
multiline";
var c = "utf8"u8;
var d = @"verbatim-utf8"U8;
"#;
    let parsed = assert_clean_parse(src);
    let strings: Vec<_> = parsed
        .syntax()
        .non_trivia_tokens()
        .into_iter()
        .filter(|(k, _)| *k == SyntaxKind::StringLiteral)
        .map(|(_, t)| t)
        .collect();
    assert_eq!(strings.len(), 4, "strings: {strings:?}");
    assert_eq!(strings[2], "\"utf8\"u8");
    assert_eq!(strings[3], "@\"verbatim-utf8\"U8");
}

#[test]
fn lexes_interpolated_strings_with_nested_braces_quotes_and_formats() {
    let src = r#"
var s1 = $"Hello, {name}!";
var s2 = $"Escaped {{braces}} and {dict["key"]}";
var s3 = $"Ternary: {(flag ? "yes" : "no")}";
var s4 = $"Nested: {$"inner {val:0.00}"}";
var s5 = $"Anon: {new { A = "hi", B = 42 }}";
var s6 = $@"Verbatim interp {Get(@"C:\foo")} ""quoted""";
var s7 = @$"Reverse prefix {x,10:yyyy-MM-dd}";
"#;
    let parsed = assert_clean_parse(src);
    let strings: Vec<_> = parsed
        .syntax()
        .non_trivia_tokens()
        .into_iter()
        .filter(|(k, _)| *k == SyntaxKind::StringLiteral)
        .map(|(_, t)| t)
        .collect();
    assert_eq!(strings.len(), 7, "strings: {strings:?}");
    assert!(strings[1].contains(r#"dict["key"]"#));
    assert!(strings[2].contains(r#""yes" : "no""#));
    assert!(strings[3].contains(r#"$"inner {val:0.00}""#));
    assert!(strings[4].contains(r#"new { A = "hi", B = 42 }"#));
    assert!(strings[5].contains(r#"@"C:\foo""#));
}

#[test]
fn lexes_raw_and_raw_interpolated_string_literals() {
    let src = r##"
var r1 = """
    Hello "world"
    """;
var r2 = """"
    Contains """ three quotes inside
    """";
var r3 = """utf8 raw"""u8;
var r4 = $$"""
    {
        "name": "{{user.Name}}",
        "nested": {{ """inner "raw" """ }},
        "triple": {{{count}}}
    }
    """;
"##;
    let parsed = assert_clean_parse(src);
    let strings: Vec<_> = parsed
        .syntax()
        .non_trivia_tokens()
        .into_iter()
        .filter(|(k, _)| *k == SyntaxKind::StringLiteral)
        .map(|(_, t)| t)
        .collect();
    assert_eq!(strings.len(), 4, "strings: {strings:?}");
    assert!(strings[1].contains(r#"""" three quotes"#));
    assert_eq!(strings[2], r#""""utf8 raw"""u8"#);
    assert!(strings[3].contains(r#""""inner "raw" """"#));
}

// =============================================================================
// 3. Lexer: Chars, Numbers, Unicode/Verbatim Idents, Keywords, Operators
// =============================================================================

#[test]
fn lexes_char_and_numeric_literals_accurately() {
    let src = r#"
char c1 = 'a', c2 = '\'', c3 = '\\', c4 = '\u0041';
var n1 = 1_000_000;
var n2 = 0xDEAD_BEEFuL;
var n3 = 0b1010_0101u;
var n4 = 1.5e-3f;
var n5 = .25d;
var n6 = 99.95m;
var n7 = 42L;
var s = 1.ToString();
var r = 1..5;
"#;
    let parsed = assert_clean_parse(src);
    let toks = parsed.syntax().non_trivia_tokens();

    let chars: Vec<_> = toks.iter().filter(|(k, _)| *k == SyntaxKind::CharLiteral).collect();
    assert_eq!(chars.len(), 4);

    let nums: Vec<&str> = toks
        .iter()
        .filter(|(k, _)| *k == SyntaxKind::NumericLiteral)
        .map(|(_, t)| *t)
        .collect();
    assert_eq!(
        nums,
        vec![
            "1_000_000",
            "0xDEAD_BEEFuL",
            "0b1010_0101u",
            "1.5e-3f",
            ".25d",
            "99.95m",
            "42L",
            "1",
            "1",
            "5",
        ]
    );
    // Verify `1.ToString()` has Dot and `1..5` has `..` operator
    assert!(toks.contains(&(SyntaxKind::Dot, ".")));
    assert!(toks.contains(&(SyntaxKind::Operator, "..")));
}

#[test]
fn lexes_unicode_and_verbatim_identifiers_and_distinguishes_keywords() {
    let src = r#"
int @class = 1;
string @event = "ok";
var π = 3.14;
var naïve_变量 = @class;
"#;
    let parsed = assert_clean_parse(src);
    let toks = parsed.syntax().non_trivia_tokens();

    assert!(toks.contains(&(SyntaxKind::Keyword, "int")));
    assert!(toks.contains(&(SyntaxKind::Keyword, "string")));
    assert!(toks.contains(&(SyntaxKind::ContextualKeyword, "var")));
    assert!(toks.contains(&(SyntaxKind::Identifier, "@class")));
    assert!(toks.contains(&(SyntaxKind::Identifier, "@event")));
    assert!(toks.contains(&(SyntaxKind::Identifier, "π")));
    assert!(toks.contains(&(SyntaxKind::Identifier, "naïve_变量")));

    // Check all required contextual keywords are classified as ContextualKeyword
    for kw in [
        "var", "async", "await", "record", "init", "required", "file", "scoped", "global",
        "partial", "where", "get", "set", "add", "remove", "yield", "from", "select", "orderby",
        "group", "join", "into", "let", "when", "and", "or", "not", "with", "nameof", "nint",
        "nuint", "extension", "union",
    ] {
        let t = tokenize(kw);
        assert_eq!(
            t[0].kind,
            SyntaxKind::ContextualKeyword,
            "expected ContextualKeyword for `{kw}`"
        );
    }

    // Reserved keywords stay Keyword
    for kw in ["class", "struct", "interface", "enum", "if", "else", "return", "using", "namespace"] {
        let t = tokenize(kw);
        assert_eq!(t[0].kind, SyntaxKind::Keyword, "expected Keyword for `{kw}`");
    }
}

#[test]
fn lexes_all_csharp_operators() {
    let ops = [
        "=>", "??", "??=", "?.", "?[", "::", "..", "<<=", ">>=", ">>>", ">>>=", "<=", ">=", "==",
        "!=", "&&", "||", "++", "--", "->", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "<<",
        ">>",
    ];
    for op in ops {
        let toks = tokenize(op);
        assert_eq!(
            (toks[0].kind, toks[0].text.as_str()),
            (SyntaxKind::Operator, op),
            "operator `{op}` mislexed as {:?}",
            toks[0]
        );
    }
}

// =============================================================================
// 4. Parser: Usings, Namespaces, Attributes, Top-Level Statements
// =============================================================================

#[test]
fn parses_using_directives_variants() {
    let src = r#"
global using System;
global using static System.Math;
using Collections = System.Collections.Generic;
using Pair = (int X, int Y);
using System.Linq;
"#;
    let parsed = assert_clean_parse(src);
    assert_eq!(count_descendants(parsed.syntax(), SyntaxKind::UsingDirective), 5);
    assert!(has_descendant(parsed.syntax(), SyntaxKind::QualifiedName));
    assert!(has_descendant(parsed.syntax(), SyntaxKind::TupleType));
}

#[test]
fn parses_block_and_file_scoped_namespaces_and_attributes() {
    let block_src = r#"
[assembly: System.Reflection.AssemblyVersion("1.0.0.0")]
namespace Outer.Inner
{
    using System;
    namespace Nested { public class A {} }
}
"#;
    let p1 = assert_clean_parse(block_src);
    assert_eq!(count_descendants(p1.syntax(), SyntaxKind::NamespaceDeclaration), 2);
    assert!(has_descendant(p1.syntax(), SyntaxKind::AttributeList));
    assert!(has_descendant(p1.syntax(), SyntaxKind::Attribute));
    assert!(has_descendant(p1.syntax(), SyntaxKind::ClassDeclaration));

    let file_scoped_src = r#"
namespace Demo.FileScoped;
using System;
[Serializable, Obsolete("old")]
public sealed class B {}
"#;
    let p2 = assert_clean_parse(file_scoped_src);
    assert_eq!(count_descendants(p2.syntax(), SyntaxKind::FileScopedNamespaceDeclaration), 1);
    assert_eq!(count_descendants(p2.syntax(), SyntaxKind::Attribute), 2);
    assert_eq!(count_descendants(p2.syntax(), SyntaxKind::ClassDeclaration), 1);
}

#[test]
fn parses_top_level_statements_and_local_functions() {
    let src = r#"
using System;

var total = Add(1, 2);
Console.WriteLine(total);

static int Add(int a, int b) => a + b;
"#;
    let parsed = assert_clean_parse(src);
    assert!(has_descendant(parsed.syntax(), SyntaxKind::UsingDirective));
    assert!(has_descendant(parsed.syntax(), SyntaxKind::LocalDeclarationStatement));
    assert!(has_descendant(parsed.syntax(), SyntaxKind::ExpressionStatement));
    assert!(has_descendant(parsed.syntax(), SyntaxKind::LocalFunctionStatement));
}

// =============================================================================
// 5. Parser: Type Declarations, Generics, Constraints, Primary Constructors
// =============================================================================

#[test]
fn parses_all_type_declaration_kinds_and_generic_constraints() {
    let src = r#"
public abstract class Base<in TIn, out TOut> : IDisposable
    where TIn : class, IComparable<TIn>, new()
    where TOut : allows ref struct
{
    public void Dispose() {}
}

public readonly struct Point(double x, double y) : IEquatable<Point>
{
    public double X { get; } = x;
    public double Y { get; } = y;
    public bool Equals(Point other) => X == other.X && Y == other.Y;
}

public record Person(string Name, int Age);
public record struct Metric(string Key, double Value);
public record class Employee(string Name, int Age, string Role) : Person(Name, Age), ICloneable
{
    public object Clone() => this with { };
}

public interface IRepo<T> where T : notnull
{
    T Get(int id);
}

public enum Status : byte
{
    None = 0,
    [Obsolete]
    Active = 1,
}

public delegate Task<TResult> Handler<in T, TResult>(T input) where T : class;
"#;
    let parsed = assert_clean_parse(src);
    let root = parsed.syntax();
    assert_eq!(count_descendants(root, SyntaxKind::ClassDeclaration), 1);
    assert_eq!(count_descendants(root, SyntaxKind::StructDeclaration), 1);
    assert_eq!(count_descendants(root, SyntaxKind::RecordDeclaration), 3);
    assert_eq!(count_descendants(root, SyntaxKind::InterfaceDeclaration), 1);
    assert_eq!(count_descendants(root, SyntaxKind::EnumDeclaration), 1);
    assert_eq!(count_descendants(root, SyntaxKind::EnumMemberDeclaration), 2);
    assert_eq!(count_descendants(root, SyntaxKind::DelegateDeclaration), 1);
    assert!(count_descendants(root, SyntaxKind::TypeParameterList) >= 3);
    assert!(count_descendants(root, SyntaxKind::TypeParameterConstraintClause) >= 4);
    assert!(count_descendants(root, SyntaxKind::BaseList) >= 4);
}

#[test]
fn parses_nested_generic_types_splitting_shift_tokens_losslessly() {
    let src = r#"
class GenericHolder
{
    Dictionary<string, List<int>> _map = new();
    Func<List<Tuple<int, string>>> _factory;
}
"#;
    let parsed = assert_clean_parse(src);
    assert_eq!(count_descendants(parsed.syntax(), SyntaxKind::GenericName), 5);
    assert_eq!(count_descendants(parsed.syntax(), SyntaxKind::TypeArgumentList), 5);
}

// =============================================================================
// 6. Parser: All Member Declarations
// =============================================================================

#[test]
fn parses_all_member_declarations() {
    let src = r#"
public class Widget : IEnumerable<int>
{
    private readonly int _id;
    private int _a = 1, _b = 2;

    public required string Title { get; init; } = "default";
    public int Computed => _id * 2;

    public Widget(int id) : this(id, "x") { }
    public Widget(int id, string name) => _id = id;
    ~Widget() { }

    public int this[int index]
    {
        get => index + _id;
        set { _a = value; }
    }

    public event Action? Changed;
    public event Action CustomEvent
    {
        add { Changed += value; }
        remove { Changed -= value; }
    }

    public static Widget operator +(Widget a, Widget b) => new(a._id + b._id);
    public static implicit operator int(Widget w) => w._id;
    public static explicit operator checked byte(Widget w) => (byte)w._id;

    IEnumerator<int> IEnumerable<int>.GetEnumerator() => throw new NotImplementedException();
    public T Echo<T>(T value) where T : struct => value;
}
"#;
    let parsed = assert_clean_parse(src);
    let root = parsed.syntax();
    assert_eq!(count_descendants(root, SyntaxKind::FieldDeclaration), 2);
    assert_eq!(count_descendants(root, SyntaxKind::PropertyDeclaration), 2);
    assert_eq!(count_descendants(root, SyntaxKind::ConstructorDeclaration), 2);
    assert_eq!(count_descendants(root, SyntaxKind::ConstructorInitializer), 1);
    assert_eq!(count_descendants(root, SyntaxKind::DestructorDeclaration), 1);
    assert_eq!(count_descendants(root, SyntaxKind::IndexerDeclaration), 1);
    assert_eq!(count_descendants(root, SyntaxKind::BracketedParameterList), 1);
    assert_eq!(count_descendants(root, SyntaxKind::EventDeclaration), 2);
    assert_eq!(count_descendants(root, SyntaxKind::OperatorDeclaration), 3);
    assert_eq!(count_descendants(root, SyntaxKind::MethodDeclaration), 2);
    assert!(count_descendants(root, SyntaxKind::AccessorList) >= 3);
    assert!(count_descendants(root, SyntaxKind::AccessorDeclaration) >= 6);
    assert!(count_descendants(root, SyntaxKind::ArrowExpressionClause) >= 7);
}

// =============================================================================
// 7. Parser: All Control-Flow & Statement Nodes
// =============================================================================

#[test]
fn parses_all_statement_kinds() {
    let src = r#"
class Statements
{
    async Task Run(IEnumerable<int> items, IAsyncEnumerable<int> asyncItems, object gate)
    {
        ;
        int x = 0;
        const int Limit = 10;

        if (x < Limit)
            x++;
        else if (x == Limit)
            x--;
        else
            x = 0;

        switch (x)
        {
            case 0:
            case > 1 when x < 5:
                break;
            default:
                goto case 0;
        }

        for (int i = 0; i < 3; i++)
        {
            if (i == 1) continue;
        }

        foreach (var item in items) { x += item; }
        await foreach (var item in asyncItems) { x += item; }

        while (x > 0) { x--; }
        do { x++; } while (x < 1);

        try
        {
            throw new InvalidOperationException();
        }
        catch (InvalidOperationException ex) when (ex.Message.Length > 0)
        {
            throw;
        }
        finally
        {
            x = 0;
        }

        using (var d = Create()) { }
        using var d2 = Create();
        await using var d3 = CreateAsync();

        lock (gate) { x++; }
        checked { x = x + 1; }
        unchecked { x = x - 1; }

        unsafe
        {
            int[] arr = [1, 2];
            fixed (int* p = arr) { *p = 3; }
        }

    done:
        goto done;

        static int LocalFn(int v) => v * 2;
        return;
    }

    IEnumerable<int> Gen()
    {
        yield return 1;
        yield break;
    }
}
"#;
    let parsed = assert_clean_parse(src);
    let root = parsed.syntax();

    for kind in [
        SyntaxKind::Block,
        SyntaxKind::EmptyStatement,
        SyntaxKind::LocalDeclarationStatement,
        SyntaxKind::IfStatement,
        SyntaxKind::ElseClause,
        SyntaxKind::SwitchStatement,
        SyntaxKind::SwitchSection,
        SyntaxKind::SwitchLabel,
        SyntaxKind::ForStatement,
        SyntaxKind::ForEachStatement,
        SyntaxKind::WhileStatement,
        SyntaxKind::DoStatement,
        SyntaxKind::TryStatement,
        SyntaxKind::CatchClause,
        SyntaxKind::FinallyClause,
        SyntaxKind::UsingStatement,
        SyntaxKind::LockStatement,
        SyntaxKind::CheckedStatement,
        SyntaxKind::UnsafeStatement,
        SyntaxKind::FixedStatement,
        SyntaxKind::LabeledStatement,
        SyntaxKind::GotoStatement,
        SyntaxKind::BreakStatement,
        SyntaxKind::ContinueStatement,
        SyntaxKind::ReturnStatement,
        SyntaxKind::ThrowStatement,
        SyntaxKind::YieldStatement,
        SyntaxKind::LocalFunctionStatement,
        SyntaxKind::ExpressionStatement,
    ] {
        assert!(has_descendant(root, kind), "missing expected node kind: {kind:?}");
    }
}

// =============================================================================
// 8. Parser: Expressions, Initializers, Collections, Casts, Tuples
// =============================================================================

#[test]
fn parses_object_collection_array_anonymous_and_spread_expressions() {
    let src = r#"
class Exprs
{
    void Demo()
    {
        var o1 = new Person("Ada", 36) { Role = "Lead" };
        Person o2 = new() { Name = "Grace" };
        var anon = new { A = 1, o1.Role };
        var dict = new Dictionary<string, int> { ["one"] = 1, ["two"] = 2 };
        var arr1 = new int[3];
        var arr2 = new[] { 1, 2, 3 };
        var matrix = new int[,] { { 1, 2 }, { 3, 4 } };
        Span<int> buf = stackalloc int[4];
        int[] col = [1, 2, ..arr2, 99];
        var elem = arr2?[0];
        var slice = arr2[1..^1];
        var member = o1?.Name!.Length;
        var tuple = (First: 1, Second: "two");
        (int a, string b) = tuple;
        var (c, d) = tuple;
    }
}
"#;
    let parsed = assert_clean_parse(src);
    let root = parsed.syntax();
    assert!(count_descendants(root, SyntaxKind::ObjectCreationExpression) >= 3);
    assert!(has_descendant(root, SyntaxKind::AnonymousObjectCreationExpression));
    assert!(count_descendants(root, SyntaxKind::ArrayCreationExpression) >= 4);
    assert!(has_descendant(root, SyntaxKind::CollectionExpression));
    assert!(count_descendants(root, SyntaxKind::InitializerExpression) >= 6);
    assert!(count_descendants(root, SyntaxKind::ElementAccessExpression) >= 2);
    assert!(count_descendants(root, SyntaxKind::MemberAccessExpression) >= 2);
    assert!(count_descendants(root, SyntaxKind::TupleExpression) >= 2);
}

#[test]
fn disambiguates_casts_from_parenthesized_binary_expressions() {
    let src = r#"
class CastTest
{
    void Demo(object x, int y)
    {
        var a = (int)x;
        var b = (int)-1;
        var c = (List<int>)x;
        var d = (string?)x;
        var e = (y) - 1;
        var f = (a + b) * 2;
    }
}
"#;
    let parsed = assert_clean_parse(src);
    let root = parsed.syntax();
    assert_eq!(count_descendants(root, SyntaxKind::CastExpression), 4);
    assert_eq!(count_descendants(root, SyntaxKind::ParenthesizedExpression), 2);
}

#[test]
fn parses_special_and_operator_expressions() {
    let src = r#"
class SpecialExprs
{
    async Task<object> Demo(object? x)
    {
        var t = typeof(Dictionary<,>);
        var n = nameof(SpecialExprs.Demo);
        int d1 = default;
        var d2 = default(Guid);
        var val = x ?? throw new ArgumentNullException(nameof(x));
        var cond = d1 == 0 ? 1 : 2;
        var awaited = await Task.FromResult(cond);
        var updated = new Point(1, 2) with { X = 10 };
        var shifted = (1 << 2) + (8 >> 1) + (16 >>> 2);
        d1 ??= 5;
        d1 >>>= 1;
        return global::System.String.Empty;
    }
}
"#;
    let parsed = assert_clean_parse(src);
    let root = parsed.syntax();
    assert!(has_descendant(root, SyntaxKind::TypeOfExpression));
    assert!(has_descendant(root, SyntaxKind::NameOfExpression));
    assert_eq!(count_descendants(root, SyntaxKind::DefaultExpression), 2);
    assert!(has_descendant(root, SyntaxKind::ThrowExpression));
    assert!(has_descendant(root, SyntaxKind::ConditionalExpression));
    assert!(has_descendant(root, SyntaxKind::AwaitExpression));
    assert!(has_descendant(root, SyntaxKind::WithExpression));
    assert!(has_descendant(root, SyntaxKind::AssignmentExpression));
    assert!(has_descendant(root, SyntaxKind::BinaryExpression));
    assert!(has_descendant(root, SyntaxKind::QualifiedName));
}

// =============================================================================
// 9. Parser: Lambdas, Pattern Matching, Switch Expressions, LINQ
// =============================================================================

#[test]
fn parses_lambdas_and_anonymous_methods() {
    let src = r#"
class Lambdas
{
    void Demo()
    {
        Func<int, int> f1 = x => x + 1;
        Func<int, int, int> f2 = (a, b) => { return a + b; };
        var f3 = static async (int x, string y = "a") => await Compute(x, y);
        var f4 = [Obsolete] int (int x) => x * 2;
        Func<int, int> f5 = delegate (int x) { return x; };
        Action f6 = delegate { };
    }
}
"#;
    let parsed = assert_clean_parse(src);
    assert_eq!(count_descendants(parsed.syntax(), SyntaxKind::LambdaExpression), 6);
}

#[test]
fn parses_switch_expressions_and_advanced_patterns() {
    let src = r#"
class Patterns
{
    string Classify(object? input, int[] nums)
    {
        bool ok = input is not null and not "";
        bool listMatch = nums is [1, > 2 and <= 10, .. var rest, 99];
        return input switch
        {
            null => "null",
            int n when n < 0 => "neg",
            >= 0 and <= 9 => "digit",
            string { Length: > 5 } s => s,
            (1, > 0) or (2, _) => "pair",
            Person("Ada", >= 18) p => p.Name,
            _ => "other",
        };
    }
}
"#;
    let parsed = assert_clean_parse(src);
    let root = parsed.syntax();
    assert_eq!(count_descendants(root, SyntaxKind::SwitchExpression), 1);
    assert_eq!(count_descendants(root, SyntaxKind::SwitchExpressionArm), 7);
}

#[test]
fn property_pattern_subpatterns_without_a_name_are_patterns() {
    // Roslyn's `ParseSubpatternElement` parses a pattern whether or not a `name:` comes first
    // (checked against Roslyn's tree: no missing token).
    assert_clean_parse(
        "class C { bool M(object o) => o is C { M(), (1, 2), > 0, [1], not null, var x, 1, \
         A.B: 2, P: { } } && o is { M() } y && o is C { M } && o is { P: 1, Q.R.S: 2 }; }",
    );

    // `this is (1, 2)\n{\n    M();`: the `{` opens a property pattern whose subpattern is
    // `M()`; its `}` is missing before `;`.
    let src = "class C\n{\n    void M() {\n_ = this is (1, 2)\n{\n    M();\n}\n}\n}";
    let parsed = parse(src);
    assert_eq!(parsed.syntax().text(), src);
    let first = &parsed.errors()[0];
    assert_eq!(first.message, "expected '}' to close property pattern");
    assert_eq!(first.recovery, csfmt_syntax::Recovery::MissingToken);
    assert_eq!(first.range.start, src.find(';').unwrap());
}

#[test]
fn incomplete_queries_end_with_missing_tokens_like_roslyn() {
    // Checked against Roslyn's tree: a body without `select`/`group` gets a missing
    // `select` clause, `into` without a name a missing identifier, and the query node ends
    // with a missing token whenever one is reported where the query ends.
    let query = |src: &str| -> (bool, Vec<String>) {
        let parsed = parse(src);
        assert_eq!(parsed.syntax().text(), src);
        let q = parsed
            .syntax()
            .descendants()
            .find(|n| n.kind() == SyntaxKind::QueryExpression)
            .expect("query")
            .ends_with_missing_token();
        (q, parsed.errors().iter().map(|e| e.message.clone()).collect())
    };
    let (ends, errors) = query("class C { void M() { var q = from x in xs select x into\n} }");
    assert!(ends);
    assert_eq!(
        errors,
        [
            "expected identifier after 'into'",
            "expected 'select' or 'group' clause",
            "expected ';' after local declaration"
        ]
    );
    assert!(query("class C { void M() { var q = from x in xs where x > 0; } }").0);
    assert!(query("class C { void M() { var q = from x in xs select F(x\n} }").0);
    // (The missing name of `into` is inside the query.)
    let (ends, errors) = query("class C { void M() { var q = from x in xs select x into select x; } }");
    assert!(!ends);
    assert_eq!(errors, ["expected identifier after 'into'"]);
    assert!(!query("class C { void M() { var q = from x in xs select x\n} }").0);
    assert!(!query("class C { void M() { F(from x in xs select x; } }").0);
    let (ends, errors) = query("class C { object M() => from x in xs select x into y select y; }");
    assert!(!ends);
    assert!(errors.is_empty());
}

#[test]
fn top_level_name_before_a_literal_is_a_declaration_with_a_missing_name() {
    // Checked against Roslyn's tree: a `LocalDeclarationStatement` of type `Line` with a
    // missing variable name, then the tokens up to `;`, `,`, `}`, the end of the file or a
    // namespace member as skipped tokens.
    let recoveries = |src: &str| -> Vec<(String, csfmt_syntax::Recovery)> {
        let parsed = parse(src);
        assert_eq!(parsed.syntax().text(), src);
        parsed
            .errors()
            .iter()
            .map(|e| (src[e.range.start..e.range.end].to_string(), e.recovery))
            .collect()
    };
    use csfmt_syntax::Recovery::{MissingToken as M, SkippedToken as S};
    let r = |pairs: &[(&str, csfmt_syntax::Recovery)]| -> Vec<(String, csfmt_syntax::Recovery)> {
        pairs.iter().map(|&(t, r)| (t.to_string(), r)).collect()
    };
    assert_eq!(recoveries("Line 43 + 0x5;"), r(&[("43", M), ("43", S), ("+", S), ("0x5", S)]));
    assert_eq!(recoveries("Line 43 , x;"), r(&[("43", M), ("43", S)]));
    assert_eq!(
        recoveries("Foo 1\nBar();\nclass D { }"),
        r(&[("1", M), ("1", S), ("Bar", S), ("(", S), (")", S)])
    );
    assert_eq!(recoveries("Foo { x"), r(&[("{", M), ("{", S), ("x", S), ("", M)]));
    // (`public` ends the declaration; what follows is not this recovery's.)
    assert_eq!(
        recoveries("Foo 1\npublic int x;")[..3],
        r(&[("1", M), ("1", S), ("public", M)])
    );
    // Only at the top level: in a block, `Line` and `43` are two expression statements.
    let parsed = parse("class C { void M() { Line 43; } }");
    assert_eq!(count_descendants(parsed.syntax(), SyntaxKind::LocalDeclarationStatement), 0);
}

#[test]
fn const_field_without_a_name_outside_a_type_is_a_field() {
    // Checked against Roslyn's tree: a `FieldDeclaration` with a missing declarator and `;`,
    // then a block `{0}` and an assignment with a missing left operand.
    let src = "public const string {0} = \"{1}\";";
    let parsed = parse(src);
    assert_eq!(parsed.syntax().text(), src);
    assert_eq!(count_descendants(parsed.syntax(), SyntaxKind::FieldDeclaration), 1);
    assert_eq!(count_descendants(parsed.syntax(), SyntaxKind::PropertyDeclaration), 0);
    assert_eq!(count_descendants(parsed.syntax(), SyntaxKind::Block), 1);
    // In a type, the declarators skip the tokens instead: not this recovery's.
    let parsed = parse("namespace N { public const string {0} = \"{1}\"; }");
    assert_eq!(count_descendants(parsed.syntax(), SyntaxKind::PropertyDeclaration), 0);
}

#[test]
fn switch_expression_arms_recover_like_roslyn() {
    // Checked against Roslyn's tree (`parseSwitchExpressionArms`).
    let arms = |src: &str| -> (usize, Vec<(String, csfmt_syntax::Recovery)>) {
        let parsed = parse(src);
        assert_eq!(parsed.syntax().text(), src);
        let errors = parsed
            .errors()
            .iter()
            .map(|e| (src[e.range.start..e.range.end].to_string(), e.recovery))
            .collect();
        (count_descendants(parsed.syntax(), SyntaxKind::SwitchExpressionArm), errors)
    };
    use csfmt_syntax::Recovery::{MissingToken as M, SkippedToken as S};
    // A statement after the last arm is one more arm; `;` is a missing `,` plus a skipped `;`.
    let (n, errors) = arms("class C { void M() { var s = x switch { 1 => 2, F(); } }");
    assert_eq!(n, 2);
    assert_eq!(errors[..4], [(";".into(), M), (";".into(), M), (";".into(), M), (";".into(), S)]);
    // Two arms without a `,` between them.
    assert_eq!(arms("class C { object M() => x switch { 1 => 2 3 => 4 }; }"), (2, vec![("3".into(), M)]));
    // An errant `case` is skipped and `:` is read as `=>`.
    assert_eq!(
        arms("class C { object M() => x switch { case 1: 2 }; }"),
        (1, vec![("case".into(), S), (":".into(), M), (":".into(), S)])
    );
}

#[test]
fn parses_linq_query_expressions() {
    let src = r#"
class Queries
{
    object Run(IEnumerable<Order> orders, IEnumerable<Customer> customers)
    {
        var q1 =
            from o in orders
            join c in customers on o.CustomerId equals c.Id into grp
            let total = o.Amount * 2
            where total > 100
            orderby total descending, o.Id ascending
            select new { o.Id, total, grp };

        var q2 =
            from int n in new[] { 1, 2, 3, 4 }
            group n by n % 2 into g
            select g.Key;

        var q3 =
            from o in orders
            where o.Status is OrderStatus.Confirmed or OrderStatus.Shipped
            let total = o.Amount * 2
            orderby total descending
            select total;

        return (q1, q2, q3);
    }
}
"#;
    let parsed = assert_clean_parse(src);
    let root = parsed.syntax();
    assert_eq!(count_descendants(root, SyntaxKind::QueryExpression), 3);
    assert!(count_descendants(root, SyntaxKind::QueryClause) >= 13);
}

// =============================================================================
// 10. Tree Ergonomic Helpers & LineIndex
// =============================================================================

#[test]
fn syntax_node_and_token_helpers_work_as_expected() {
    let src = "namespace App;\npublic class Foo\n{\n    public int Bar() => 1;\n}\n";
    let parsed = assert_clean_parse(src);
    let root = parsed.syntax();

    let ns = root
        .first_child_by_kind(SyntaxKind::FileScopedNamespaceDeclaration)
        .expect("file-scoped namespace");
    let cls = ns
        .first_child_by_kind(SyntaxKind::ClassDeclaration)
        .expect("class declaration");
    let method = cls
        .first_child_by_kind(SyntaxKind::MethodDeclaration)
        .expect("method declaration");

    assert_eq!(cls.first_token().unwrap().text, "public");
    assert_eq!(cls.last_token().unwrap().text, "}");
    assert_eq!(method.first_token().unwrap().text, "public");
    assert_eq!(method.last_token().unwrap().text, ";");
    assert_eq!(method.trimmed_text(), "public int Bar() => 1;");
    assert_eq!(&src[method.trimmed_range().start..method.trimmed_range().end], "public int Bar() => 1;");

    // child_nodes / tokens / descendants consistency
    assert!(cls.child_nodes().any(|n| n.kind() == SyntaxKind::MethodDeclaration));
    let mut from_tokens = String::new();
    for tok in root.tokens() {
        tok.write_full_text(&mut from_tokens);
    }
    assert_eq!(from_tokens, src);

    // Token full_range covers trivia + token
    let first_tok = root.first_token().unwrap();
    let fr = first_tok.full_range();
    assert_eq!(&src[fr.start..fr.end], first_tok.full_text());
}

#[test]
fn line_index_maps_offsets_bidirectionally_for_lf_crlf_and_cr() {
    let src = "abc\r\ndef\nghi\rjkl";
    let idx = LineIndex::new(src);
    assert_eq!(idx.line_count(), 4);
    assert_eq!(idx.len(), src.len());

    // Line 0: "abc\r\n" [0..5)
    assert_eq!(idx.line_col(0), LineCol::new(0, 0));
    assert_eq!(idx.line_col_one_based(0), (1, 1));
    assert_eq!(idx.line_col(2), LineCol::new(0, 2));
    assert_eq!(idx.offset(0, 2), Some(2));
    assert_eq!(idx.offset_one_based(1, 3), Some(2));

    // Line 1: "def\n" [5..9)
    assert_eq!(idx.line_col(5), LineCol::new(1, 0));
    assert_eq!(idx.line_col_one_based(6), (2, 2));
    assert_eq!(idx.offset(1, 1), Some(6));
    assert_eq!(idx.offset_one_based(2, 2), Some(6));

    // Line 2: "ghi\r" [9..13)
    assert_eq!(idx.line_col(9), LineCol::new(2, 0));
    assert_eq!(idx.offset(2, 3), Some(12));

    // Line 3: "jkl" [13..16)
    assert_eq!(idx.line_col(13), LineCol::new(3, 0));
    assert_eq!(idx.line_col(16), LineCol::new(3, 3));
    assert_eq!(idx.line_col(999), LineCol::new(3, 3)); // clamped
    assert_eq!(idx.offset(3, 3), Some(16));
    assert_eq!(idx.offset(3, 4), None);
    assert_eq!(idx.offset(4, 0), None);
    assert_eq!(idx.offset_one_based(0, 1), None);
    assert_eq!(idx.offset_one_based(1, 0), None);

    // Empty source
    let empty = LineIndex::new("");
    assert_eq!(empty.line_count(), 1);
    assert!(empty.is_empty());
    assert_eq!(empty.line_col(0), LineCol::new(0, 0));
    assert_eq!(empty.offset(0, 0), Some(0));
}

// =============================================================================
// 11. Error Recovery, Robustness, No-Panic, Lossless Property Tests
// =============================================================================

#[test]
fn recovers_gracefully_from_malformed_and_unterminated_inputs() {
    let broken_inputs = [
        "class {",
        "class Foo { void M(int x, { return; }",
        "namespace ; class { int x = ; }",
        "var x = \"unterminated string\nint y = 2;",
        "var x = @\"unterminated verbatim",
        "var x = $\"unterminated {interp + \"str",
        "var x = \"\"\"unterminated raw",
        "var x = $$\"\"\"unterminated {{ raw",
        "var c = 'unterminated\nint z = 1;",
        "/* unterminated comment",
        "List<Dictionary<string, int",
        "void M() { if (true) { switch (x) { case : default } } }",
        "((( ))) [[[ ]]] {{{ }}} ;;; ::: ??? >>>= <<<=",
        "🔥 § € — @@@ \\u12 \\U1234",
        "from x in",
        "x switch { => }",
        "new int[",
        "[assembly:",
        "try { } catch ( when (",
        "for (;;",
    ];

    for src in broken_inputs {
        let parsed = parse(src);
        assert_eq!(
            parsed.syntax().text(),
            src,
            "lossless invariant violated for broken input: {src:?}"
        );
    }
}

#[test]
fn handles_deeply_nested_inputs_without_stack_overflow() {
    let nested_parens = format!("var x = {}1{};", "(".repeat(400), ")".repeat(400));
    let nested_braces = format!("{}{}", "{".repeat(400), "}".repeat(400));
    let nested_interp = format!("var s = {}0{};", "$\"{".repeat(100), "}\"".repeat(100));

    for src in [nested_parens, nested_braces, nested_interp] {
        let parsed = parse(&src);
        assert_eq!(parsed.syntax().text(), src);
    }
}

#[test]
fn every_utf8_prefix_of_rich_csharp_file_is_lossless_and_terminates() {
    let rich = r#"#nullable enable
using System;
using System.Collections.Generic;
using static System.Math;

namespace Demo.Full;

/// <summary>Full C# sample.</summary>
[Serializable]
public sealed record Service<T>(string Name, IEnumerable<T> Items) : IDisposable
    where T : class, new()
{
    public async Task<string> RunAsync(CancellationToken ct = default)
    {
        var data = from x in Items where x is not null select x.ToString();
        int[] nums = [1, 2, ..new[] { 3, 4 }];
        var label = nums switch
        {
            [1, .. var rest] => $"rest={rest.Length} {$$"""{{Name}}"""}",
            _ => "empty",
        };
        using var scope = new MemoryStream();
        await Task.Delay(1, ct);
        return $"{label}: {(data is not null ? "ok" : "no")}";
    }

    public void Dispose() { }
}
"#;

    // Full file must parse cleanly
    assert_clean_parse(rich);

    // Every single UTF-8 prefix must parse without panic, without hanging, and losslessly
    for (byte_idx, _) in rich.char_indices() {
        let prefix = &rich[..byte_idx];
        let parsed = parse(prefix);
        assert_eq!(
            parsed.syntax().text(),
            prefix,
            "lossless round-trip failed at prefix byte {byte_idx}"
        );
    }
}

#[test]
fn contextual_keywords_work_as_identifiers_in_code() {
    let src = r#"
class ContextualNames
{
    void Demo()
    {
        int var = 1;
        int async = 2;
        int await = 3;
        int record = 4;
        int get = 5;
        int set = 6;
        int from = 7;
        int where = 8;
        int select = 9;
        int when = 10;
        int and = 11;
        int or = 12;
        int not = 13;
        int with = 14;
        int sum = var + async + await + record + get + set + from + where + select + when + and + or + not + with;
    }
}
"#;
    assert_clean_parse(src);
}

#[test]
fn parses_explicit_interface_indexer_and_generic_attributes_and_function_pointers() {
    let src = r#"
[MyAttr<int>(1, Label = "a")]
public unsafe class Advanced : IList<int>
{
    private delegate* unmanaged[Cdecl]<int, void> _callback;
    int IList<int>.this[int index]
    {
        get => index;
        set { }
    }
}
"#;
    let parsed = assert_clean_parse(src);
    assert!(has_descendant(parsed.syntax(), SyntaxKind::AttributeList));
    assert!(has_descendant(parsed.syntax(), SyntaxKind::FieldDeclaration));
    assert!(has_descendant(parsed.syntax(), SyntaxKind::IndexerDeclaration));
}

#[test]
fn parses_method_calls_with_ref_out_in_and_named_arguments() {
    let src = r#"
class Calls
{
    void Demo(int a)
    {
        TryGet(key: "k", value: out var result);
        TryParse("123", out int parsed);
        Mutate(ref a, in parsed);
        var x = GenericCall<int, List<string>>(1, 2);
    }
}
"#;
    let parsed = assert_clean_parse(src);
    assert_eq!(count_descendants(parsed.syntax(), SyntaxKind::InvocationExpression), 4);
    assert!(count_descendants(parsed.syntax(), SyntaxKind::Argument) >= 8);
    assert!(has_descendant(parsed.syntax(), SyntaxKind::GenericName));
}

#[test]
fn parses_csharp_11_to_14_modern_features() {
    let src = r#"
using IntArray = int[];
using PointTuple = (int X, int Y);

file sealed partial class Modern
{
    public partial string Name { get; set; }

    public string Backed
    {
        get => field;
        set => field = value ?? throw new ArgumentNullException(nameof(value));
    }

    public nint Sum(params ReadOnlySpan<nint> values)
    {
        nuint count = 0;
        nint total = 0;
        foreach (var v in values)
        {
            total += v;
            count++;
        }
        return total;
    }

    public Func<int, int> Pick(bool inc) => inc ? x => x + 1 : x => x - 1;
}

public readonly ref struct BufferView(scoped ref readonly int head)
{
    public readonly ref readonly int Head = ref head;
}
"#;
    let parsed = assert_clean_parse(src);
    let root = parsed.syntax();
    assert_eq!(count_descendants(root, SyntaxKind::UsingDirective), 2);
    assert_eq!(count_descendants(root, SyntaxKind::ClassDeclaration), 1);
    assert_eq!(count_descendants(root, SyntaxKind::StructDeclaration), 1);
    assert_eq!(count_descendants(root, SyntaxKind::LambdaExpression), 2);
    assert_eq!(count_descendants(root, SyntaxKind::ConditionalExpression), 1);
}

#[test]
fn disambiguates_generic_calls_from_relational_expressions() {
    let src = r#"
class GenericVsRelational
{
    void Demo(int a, int b, int c, int d)
    {
        bool r1 = a < b && c > d;
        var r2 = F(G<int, List<string>>(7));
        bool r3 = a < b || c > d;
    }
}
"#;
    let parsed = assert_clean_parse(src);
    let root = parsed.syntax();
    assert_eq!(count_descendants(root, SyntaxKind::GenericName), 2);
    assert!(count_descendants(root, SyntaxKind::BinaryExpression) >= 6);
}

#[test]
fn parses_csharp_14_extension_blocks() {
    let src = r#"
using System;
using System.Collections.Generic;
using System.Runtime.CompilerServices;

namespace Demo.Extensions;

static class PolyfillAndExtensions
{
    extension(ArgumentNullException)
    {
        public static void ThrowIfNull(
            object? argument,
            [CallerArgumentExpression(nameof(argument))] string? paramName = null)
            => _ = argument ?? throw new ArgumentNullException(paramName);
    }

    extension(double)
    {
        [MethodImpl(MethodImplOptions.AggressiveInlining)]
        public static bool IsFinite(double x)
        {
            var bits = (ulong)BitConverter.DoubleToInt64Bits(x);
            return (bits & 0x7FF0_0000_0000_0000UL) != 0x7FF0_0000_0000_0000UL;
        }
    }

    extension(string value)
    {
        public bool IsBlank => string.IsNullOrWhiteSpace(value);

        public string Repeat(int count) => new string('x', count);
    }

    extension(ref int target)
    {
        public void Increment() => target++;

        public void operator +=(int delta) => target += delta;
    }

    extension<T>(IEnumerable<T> source)
        where T : notnull
    {
        public bool IsEmpty => !source.GetEnumerator().MoveNext();

        public static IEnumerable<T> Identity => Array.Empty<T>();

        public static IEnumerable<T> operator +(IEnumerable<T> left, IEnumerable<T> right)
            => left;
    }

    extension<TKey, TValue>(Dictionary<TKey, TValue>)
        where TKey : notnull
        where TValue : class, new()
    {
        public static Dictionary<TKey, TValue> Empty => new();
    }
}
"#;
    let parsed = assert_clean_parse(src);
    let root = parsed.syntax();
    assert!(SyntaxKind::ExtensionDeclaration.is_member_declaration());
    assert!(!SyntaxKind::ExtensionDeclaration.is_type_declaration());
    assert_eq!(count_descendants(root, SyntaxKind::ExtensionDeclaration), 6);
    assert_eq!(count_descendants(root, SyntaxKind::MethodDeclaration), 4);
    assert_eq!(count_descendants(root, SyntaxKind::PropertyDeclaration), 4);
    assert_eq!(count_descendants(root, SyntaxKind::OperatorDeclaration), 2);
    assert_eq!(count_descendants(root, SyntaxKind::TypeParameterList), 2);
    assert_eq!(
        count_descendants(root, SyntaxKind::TypeParameterConstraintClause),
        3
    );
    assert_eq!(count_descendants(root, SyntaxKind::ConstructorDeclaration), 0);
}

#[test]
fn parses_csharp_15_unions_labeled_jumps_and_unsafe_expressions() {
    let src = r#"
public union Pet(Cat, Dog, Bird);
public partial union Shape<T>(Circle, (int a, int b), List<T>?) where T : class
{
    public double Area => 0;
}
internal union Empty { }
class C
{
    union Inner(int, long);
    int union;
    void M()
    {
        var union = 1;
        union.ToString();
        List<int> a = [with(capacity: 2), 1];
        outer: for (;;)
        {
            if (union > 0) break outer;
            continue outer;
        }
        var x = unsafe(*p);
    }
}
"#;
    let parsed = assert_clean_parse(src);
    let root = parsed.syntax();
    assert!(SyntaxKind::UnionDeclaration.is_type_declaration());
    assert_eq!(count_descendants(root, SyntaxKind::UnionDeclaration), 4);
    assert_eq!(count_descendants(root, SyntaxKind::FieldDeclaration), 1);
    assert_eq!(count_descendants(root, SyntaxKind::BreakStatement), 1);
    assert_eq!(count_descendants(root, SyntaxKind::ContinueStatement), 1);
}

#[test]
fn extension_contextual_keyword_works_as_identifier_and_type_name() {
    let src = r#"
class extension
{
    private readonly int _x;
    public string extensionField = ".cs";

    extension() { }

    public extension(int x)
    {
        _x = x;
    }

    extension(int x) : this()
    {
        _x = x;
    }

    extension(string s) => _x = s.Length;
}

class extension<T>
{
    public T? Value { get; set; }
}

class Usage
{
    private string extension = "txt";

    public string GetExtension(string extension)
    {
        var ext = extension;
        var extension2 = this.extension + ext;
        return extension2;
    }

    public extension Make() => new extension(1);

    public extension<int> MakeGeneric() => new extension<int>();

    public void CallExtension()
    {
        var extension = ".cs";
        _ = extension.Length;
    }
}
"#;
    let parsed = assert_clean_parse(src);
    let root = parsed.syntax();
    assert_eq!(count_descendants(root, SyntaxKind::ExtensionDeclaration), 0);
    assert_eq!(count_descendants(root, SyntaxKind::ConstructorDeclaration), 4);
    assert_eq!(count_descendants(root, SyntaxKind::ClassDeclaration), 3);
    assert_eq!(count_descendants(root, SyntaxKind::MethodDeclaration), 4);
}

#[test]
fn parses_multiline_null_conditional_access_and_csharp_14_assignment() {
    let src = r#"
class NullConditional
{
    void Demo(object? assembly, int[]? arr, bool flag, Box? box)
    {
        var run = assembly
            .GetType("Harness")?
            .GetMethod("Run")?
            .CreateDelegate<Func<int, int>>();

        var item = arr?
            [0];

        int[] picked = flag ? [1, 2] : [3, 4];
        var nested = flag ? box?
            .Value : 0;

        box?.Value = 42;
        box?
            .Value += 1;
    }
}
"#;
    let parsed = assert_clean_parse(src);
    let root = parsed.syntax();
    assert!(count_descendants(root, SyntaxKind::MemberAccessExpression) >= 6);
    assert_eq!(count_descendants(root, SyntaxKind::ElementAccessExpression), 1);
    assert_eq!(count_descendants(root, SyntaxKind::ConditionalExpression), 2);
    assert_eq!(count_descendants(root, SyntaxKind::CollectionExpression), 2);
    assert_eq!(count_descendants(root, SyntaxKind::AssignmentExpression), 2);
}

#[test]
fn parses_tuple_type_array_and_object_creation_vs_target_typed_new() {
    let src = r#"
class TupleNew
{
    void Demo(bool afterOnly)
    {
        var files = afterOnly
            ? new (string Label, string Path)[]
            {
                ("macOS-after", "a.json"),
                ("Linux-after", "b.json"),
            }
            : new (string Label, string Path)[]
            {
                ("macOS", "c.json"),
            };

        var dates = new (string Label, int Y, int M, int D)[]
        {
            ("2015-01-01", 2015, 1, 1),
        };

        var sized = new (int, string)[4];
        var nullableArr = new (int, string)?[] { null, (1, "a") };
        var vt = new (int, string)(1, "a");
        Point p = new(1, 2) { Z = 3 };
        Point p2 = new();
    }
}
"#;
    let parsed = assert_clean_parse(src);
    let root = parsed.syntax();
    assert_eq!(count_descendants(root, SyntaxKind::ArrayCreationExpression), 5);
    assert_eq!(count_descendants(root, SyntaxKind::ObjectCreationExpression), 3);
    assert_eq!(count_descendants(root, SyntaxKind::TupleType), 6);
    assert_eq!(count_descendants(root, SyntaxKind::ConditionalExpression), 1);
}


#[test]
fn interpolation_hole_expression_takes_the_commas_of_its_type_arguments() {
    let text = r#"$"{f.M<A, B>()} {F<A, B>(),5:N2} {a < b,5}""#;
    let holes: Vec<_> = csfmt_syntax::interpolation_holes(text)
        .iter()
        .map(|h| &text[h.start..h.expression_end])
        .collect();
    assert_eq!(holes, ["f.M<A, B>()", "F<A, B>()", "a < b"]);
}

#[test]
fn contextual_keyword_after_a_parenthesized_type_is_a_cast_operand() {
    // Roslyn's ScanCast reads contextual keywords as identifiers; only a query keyword inside
    // a query (IsCurrentTokenQueryKeywordInQuery) stops the cast.
    for src in [
        "class C { void M() { var x = c ? (string) group : U; } }",
        "class C { void M() { var x = c ? (string) group! : U; } }",
        "class C { void M() { byte r = unchecked((byte)and); } }",
        "class C { void M() { var x = (Foo)or.Bar(); } }",
    ] {
        let parsed = assert_clean_parse(src);
        assert!(has_descendant(parsed.syntax(), SyntaxKind::CastExpression), "{src}");
    }
    for src in [
        "class C { void M() { var q = from a in b where (a) select a; } }",
        "class C { void M() { var q = from a in b orderby (a) descending select a; } }",
    ] {
        let parsed = assert_clean_parse(src);
        assert!(!has_descendant(parsed.syntax(), SyntaxKind::CastExpression), "{src}");
    }
}

#[test]
fn branch_directives_follow_roslyns_directive_nesting() {
    let source = "#if false\n#region T\n#endif\n#else\n#endif\n#if true\n#endif\n#region A\n#if X\n#endregion\n#endif\n#endregion\n#endif\n#if X\n#else\n#else\n#elif Y\n#endif\n";
    let offset = |line: usize| {
        source.split_inclusive('\n').take(line - 1).map(str::len).sum::<usize>()
    };
    let branches = csfmt_syntax::branch_directives(source, &[]);
    let parse = csfmt_syntax::parse_with_symbols(source, Some(&[]));
    assert_eq!(parse.branch_directives(), &branches);
    // The `#region T` opened in `#if false` stays open: the `#endif`, `#else` and `#endif`
    // of lines 3-5 and 13 are bad and the rest of the file is inactive (no branch taken).
    // Line 10's `#endregion` is inside `#if X`; lines 16-17 follow an `#else`.
    assert_eq!(
        branches.bad,
        vec![offset(3), offset(4), offset(5), offset(10), offset(13), offset(16), offset(17)]
    );
    assert!(branches.taken.is_empty());
    let branches = csfmt_syntax::branch_directives(&source[offset(6)..], &[]);
    assert_eq!(branches.taken, vec![0, offset(15) - offset(6)]);
}

#[test]
fn a_cast_operand_can_be_a_whole_query() {
    // Roslyn's `ParseSubExpressionCore` reads a query at any precedence (a precedence
    // inversion is only a warning): the cast applies to the whole query, all its clauses.
    for src in [
        "class C { object M() => (T<U>)\n    from a in xs\n    from b in ys\n    select b; }",
        "class C { void M() { var q = (int)from x in xs let y = x group y by x into g select g; } }",
    ] {
        let parsed = assert_clean_parse(src);
        let cast = parsed
            .syntax()
            .descendants()
            .find(|n| n.kind() == SyntaxKind::CastExpression)
            .expect("cast");
        let query = cast
            .children_by_kind(SyntaxKind::QueryExpression)
            .next()
            .expect("query operand");
        assert!(query.text().ends_with("select b") || query.text().ends_with("select g"));
    }
}

#[test]
fn an_operator_operand_can_be_a_whole_query() {
    // Roslyn's `ParseSubExpressionCore` checks for a query before anything else at every
    // precedence: the right operand of a binary operator, and the operand of a prefix operator
    // or `await`, is the whole query.
    for (src, kind) in [
        ("class C { object M() => a ?? from x in xs from y in ys select y; }", SyntaxKind::BinaryExpression),
        ("class C { object M() => a + from x in xs from y in ys select y; }", SyntaxKind::BinaryExpression),
        ("class C { object M() => +from x in xs from y in ys select y; }", SyntaxKind::PrefixUnaryExpression),
        ("class C { async void M() { var q = await from x in xs from y in ys select y; } }", SyntaxKind::AwaitExpression),
    ] {
        let parsed = assert_clean_parse(src);
        let node = parsed.syntax().descendants().find(|n| n.kind() == kind).expect("operator");
        let query = node.children_by_kind(SyntaxKind::QueryExpression).next().expect("query operand");
        assert!(query.text().ends_with("select y"), "{src}");
    }
    // `from` without a query shape stays a name.
    assert_clean_parse("class C { void M(int from) { var a = b + from; var c = (T)from; F(-from * 2); } }");
}
