//! Zero-dependency Language Server Protocol (LSP 3.17) server for C# over JSON-RPC 2.0
//! (`Content-Length` framing via stdio).
//!
//! Deep module contract:
//! - Zero external crate dependencies (only workspace crates + Rust `std`) and `#![forbid(unsafe_code)]`.
//! - Clean I/O seam: [`run_stdio`] delegates to [`run_with_io`], enabling deterministic in-memory
//!   end-to-end LSP session testing.
//! - Combines `csfmt-syntax`, `csfmt-config` (`EditorConfigCache`), `csfmt-format`, `csfmt-lint`
//!   (including `IDE1006` naming rules), and `csfmt-sema` for diagnostics, formatting, code actions,
//!   go-to-definition, find-references, hover, and document symbols.

pub mod json;
pub mod server;
pub mod transport;
pub mod uri;

pub use json::{JsonError, JsonValue, parse_json};
pub use server::{LspServer, run_stdio, run_with_io};
pub use transport::{Incoming, read_incoming, read_message, write_message};
pub use uri::{path_to_file_uri, uri_to_path};

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::time::{SystemTime, UNIX_EPOCH};

    use csfmt_syntax::LineIndex;

    use super::*;
    use crate::server::{byte_offset_to_lsp_position, lsp_position_to_byte_offset};

    fn encode_messages(messages: &[JsonValue]) -> Vec<u8> {
        let mut buf = Vec::new();
        for msg in messages {
            write_message(&mut buf, msg).expect("write_message");
        }
        buf
    }

    fn decode_all_messages(raw: &[u8]) -> Vec<JsonValue> {
        let mut cursor = Cursor::new(raw);
        let mut out = Vec::new();
        while let Some(msg) = read_message(&mut cursor).expect("read_message") {
            out.push(msg);
        }
        out
    }

    fn request(id: i32, method: &str, params: JsonValue) -> JsonValue {
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::from(id)),
            ("method", JsonValue::from(method)),
            ("params", params),
        ])
    }

    fn notification(method: &str, params: JsonValue) -> JsonValue {
        JsonValue::object([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from(method)),
            ("params", params),
        ])
    }

    fn lsp_pos_of(source: &str, needle: &str) -> (usize, usize) {
        let offset = source
            .find(needle)
            .unwrap_or_else(|| panic!("needle {needle:?} not found in source"));
        let li = LineIndex::new(source);
        byte_offset_to_lsp_position(source, &li, offset)
    }

    fn find_response_by_id(messages: &[JsonValue], id: i64) -> &JsonValue {
        messages
            .iter()
            .find(|m| m.get("id").and_then(JsonValue::as_i64) == Some(id))
            .unwrap_or_else(|| panic!("missing response for id={id}; got {messages:#?}"))
    }

    #[test]
    fn end_to_end_lsp_session_full_workflow() {
        let models_uri = "file:///workspace/Models.cs";
        let models_src = r#"namespace App.Models
{
    public interface IEntity
    {
        int Id { get; }
    }

    public enum Role
    {
        Admin,
        Guest
    }

    public struct Point
    {
        public int X;
    }

    public class User : IEntity
    {
        private readonly int _id;

        public User(int id, string name)
        {
            _id = id;
            Name = name;
        }

        public int Id => _id;
        public string Name { get; set; }
    }
}

namespace App.Unused
{
    public class Ghost { }
}

namespace App
{
    public struct DateTime { public static DateTime Now; public static DateTime UtcNow; }
    public class Exception { public override string ToString() => ""; }
}
"#;

        let program_uri = "file:///workspace/Program.cs";
        let program_src = "using App.Models;\nusing App.Unused;\n\nnamespace App\n{\npublic class Program\n{\n    public string Run()\n    {\n        var user = new User(1, \"Ada\");\n        var now = DateTime.Now;\n        return user.Name;\n    }\n}\n}\n";

        let program_fixed_src = "using App.Models;\n\nnamespace App\n{\n    public class Program\n    {\n        public string Run()\n        {\n            var user = new User(1, \"Ada\");\n            var now = DateTime.UtcNow;\n            return user.Name;\n        }\n    }\n}\n";

        let (user_ctor_line, user_ctor_char) = lsp_pos_of(program_src, "User(1");
        let (name_use_line, name_use_char) = lsp_pos_of(program_src, "Name;");
        let (var_user_line, var_user_char) = lsp_pos_of(program_src, "user.Name");

        let client_messages = vec![
            // 1. initialize
            request(
                1,
                "initialize",
                JsonValue::object([("capabilities", JsonValue::object::<&str, _>([]))]),
            ),
            // 2. initialized
            notification("initialized", JsonValue::object::<&str, _>([])),
            // 3. didOpen Models.cs
            notification(
                "textDocument/didOpen",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([
                        ("uri", JsonValue::from(models_uri)),
                        ("languageId", JsonValue::from("csharp")),
                        ("version", JsonValue::from(1)),
                        ("text", JsonValue::from(models_src)),
                    ]),
                )]),
            ),
            // 4. didOpen Program.cs (has CSL006 lint + CS8019 unused using + bad indent)
            notification(
                "textDocument/didOpen",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([
                        ("uri", JsonValue::from(program_uri)),
                        ("languageId", JsonValue::from("csharp")),
                        ("version", JsonValue::from(1)),
                        ("text", JsonValue::from(program_src)),
                    ]),
                )]),
            ),
            // 5. formatting on Program.cs
            request(
                2,
                "textDocument/formatting",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([("uri", JsonValue::from(program_uri))]),
                    ),
                    (
                        "options",
                        JsonValue::object([
                            ("tabSize", JsonValue::from(4)),
                            ("insertSpaces", JsonValue::from(true)),
                        ]),
                    ),
                ]),
            ),
            // 6. definition (cross-file: `User` in Program.cs -> Models.cs)
            request(
                3,
                "textDocument/definition",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([("uri", JsonValue::from(program_uri))]),
                    ),
                    (
                        "position",
                        JsonValue::object([
                            ("line", JsonValue::from(user_ctor_line)),
                            ("character", JsonValue::from(user_ctor_char)),
                        ]),
                    ),
                ]),
            ),
            // 7. definition (cross-file via inferred `var`: `user.Name` -> `User.Name` in Models.cs)
            request(
                4,
                "textDocument/definition",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([("uri", JsonValue::from(program_uri))]),
                    ),
                    (
                        "position",
                        JsonValue::object([
                            ("line", JsonValue::from(name_use_line)),
                            ("character", JsonValue::from(name_use_char)),
                        ]),
                    ),
                ]),
            ),
            // 8. references (cross-file for `User`)
            request(
                5,
                "textDocument/references",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([("uri", JsonValue::from(program_uri))]),
                    ),
                    (
                        "position",
                        JsonValue::object([
                            ("line", JsonValue::from(user_ctor_line)),
                            ("character", JsonValue::from(user_ctor_char)),
                        ]),
                    ),
                    (
                        "context",
                        JsonValue::object([("includeDeclaration", JsonValue::from(true))]),
                    ),
                ]),
            ),
            // 9. hover on inferred `var` local `user`
            request(
                6,
                "textDocument/hover",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([("uri", JsonValue::from(program_uri))]),
                    ),
                    (
                        "position",
                        JsonValue::object([
                            ("line", JsonValue::from(var_user_line)),
                            ("character", JsonValue::from(var_user_char)),
                        ]),
                    ),
                ]),
            ),
            // 10. documentSymbol on Models.cs
            request(
                7,
                "textDocument/documentSymbol",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([("uri", JsonValue::from(models_uri))]),
                )]),
            ),
            // 11. didChange on Program.cs (fixes lint + removes unused using + formatted)
            notification(
                "textDocument/didChange",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([
                            ("uri", JsonValue::from(program_uri)),
                            ("version", JsonValue::from(2)),
                        ]),
                    ),
                    (
                        "contentChanges",
                        JsonValue::Array(vec![JsonValue::object([(
                            "text",
                            JsonValue::from(program_fixed_src),
                        )])]),
                    ),
                ]),
            ),
            // 12. formatting on already-formatted Program.cs -> []
            request(
                8,
                "textDocument/formatting",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([("uri", JsonValue::from(program_uri))]),
                )]),
            ),
            // 13. didClose on Program.cs -> publishes empty diagnostics
            notification(
                "textDocument/didClose",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([("uri", JsonValue::from(program_uri))]),
                )]),
            ),
            // 14. shutdown
            request(9, "shutdown", JsonValue::Null),
            // 15. exit
            notification("exit", JsonValue::Null),
        ];

        let input = encode_messages(&client_messages);
        let mut output = Vec::new();
        run_with_io(Cursor::new(input), &mut output).expect("run_with_io");

        let responses = decode_all_messages(&output);

        // Verify initialize capabilities
        let init_res = find_response_by_id(&responses, 1)
            .get("result")
            .expect("initialize result");
        let caps = init_res.get("capabilities").expect("capabilities");
        assert_eq!(caps.get("textDocumentSync").and_then(JsonValue::as_i64), Some(1));
        assert_eq!(
            caps.get("documentFormattingProvider").and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(
            caps.get("codeActionProvider").and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(
            caps.get("definitionProvider").and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(
            caps.get("referencesProvider").and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(
            caps.get("hoverProvider").and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(
            caps.get("documentSymbolProvider").and_then(JsonValue::as_bool),
            Some(true)
        );

        // Verify publishDiagnostics notifications for Program.cs
        let prog_diags: Vec<&JsonValue> = responses
            .iter()
            .filter(|m| {
                m.get("method").and_then(JsonValue::as_str)
                    == Some("textDocument/publishDiagnostics")
                    && m.get("params")
                        .and_then(|p| p.get("uri"))
                        .and_then(JsonValue::as_str)
                        == Some(program_uri)
            })
            .collect();
        assert_eq!(
            prog_diags.len(),
            3,
            "expected didOpen + didChange + didClose publishDiagnostics, got: {prog_diags:#?}"
        );

        // First publishDiagnostics (after didOpen): must have CSL006 lint AND CS8019 unused using!
        let open_diags = prog_diags[0]
            .get("params")
            .and_then(|p| p.get("diagnostics"))
            .and_then(JsonValue::as_array)
            .expect("diagnostics array");

        let csl006 = open_diags
            .iter()
            .find(|d| d.get("code").and_then(JsonValue::as_str) == Some("CSL006"))
            .expect("expected CSL006 lint diagnostic");
        assert_eq!(csl006.get("source").and_then(JsonValue::as_str), Some("csfmt-lint"));
        assert_eq!(csl006.get("severity").and_then(JsonValue::as_i64), Some(3));

        let cs8019 = open_diags
            .iter()
            .find(|d| d.get("code").and_then(JsonValue::as_str) == Some("CS8019"))
            .expect("expected CS8019 unused using diagnostic");
        assert_eq!(cs8019.get("source").and_then(JsonValue::as_str), Some("csfmt-sema"));
        assert_eq!(cs8019.get("severity").and_then(JsonValue::as_i64), Some(4));
        assert_eq!(
            cs8019
                .get("tags")
                .and_then(JsonValue::as_array)
                .and_then(|t| t.first())
                .and_then(JsonValue::as_i64),
            Some(1)
        );

        // Second publishDiagnostics (after didChange): clean!
        let change_diags = prog_diags[1]
            .get("params")
            .and_then(|p| p.get("diagnostics"))
            .and_then(JsonValue::as_array)
            .expect("didChange diagnostics");
        assert!(
            change_diags.is_empty(),
            "expected clean diagnostics after didChange, got: {change_diags:#?}"
        );

        // Third publishDiagnostics (after didClose): empty!
        let close_diags = prog_diags[2]
            .get("params")
            .and_then(|p| p.get("diagnostics"))
            .and_then(JsonValue::as_array)
            .expect("didClose diagnostics");
        assert!(close_diags.is_empty());

        // Verify formatting edit on messy Program.cs
        let fmt_edits = find_response_by_id(&responses, 2)
            .get("result")
            .and_then(JsonValue::as_array)
            .expect("formatting edits");
        // Minimal edits: several small ones, none spanning the whole document.
        assert!(fmt_edits.len() > 1, "{fmt_edits:#?}");
        let new_text = apply_lsp_edits(program_src, fmt_edits);
        assert!(
            new_text.contains("    public class Program"),
            "expected indented class in formatted text:\n{new_text}"
        );

        // Verify formatting on already-formatted document returns []
        let fmt_clean = find_response_by_id(&responses, 8)
            .get("result")
            .and_then(JsonValue::as_array)
            .expect("clean formatting result");
        assert!(fmt_clean.is_empty(), "expected no edits for clean doc: {fmt_clean:#?}");

        // Verify cross-file definition (`User` -> Models.cs)
        let def_user = find_response_by_id(&responses, 3)
            .get("result")
            .expect("definition result");
        assert_eq!(def_user.get("uri").and_then(JsonValue::as_str), Some(models_uri));
        let (expected_user_line, _) = lsp_pos_of(models_src, "class User");
        assert_eq!(
            def_user
                .get("range")
                .and_then(|r| r.get("start"))
                .and_then(|s| s.get("line"))
                .and_then(JsonValue::as_usize),
            Some(expected_user_line)
        );

        // Verify cross-file definition via inferred `var` (`user.Name` -> Models.cs)
        let def_name = find_response_by_id(&responses, 4)
            .get("result")
            .expect("Name definition result");
        assert_eq!(def_name.get("uri").and_then(JsonValue::as_str), Some(models_uri));
        let (expected_name_line, _) = lsp_pos_of(models_src, "public string Name");
        assert_eq!(
            def_name
                .get("range")
                .and_then(|r| r.get("start"))
                .and_then(|s| s.get("line"))
                .and_then(JsonValue::as_usize),
            Some(expected_name_line)
        );

        // Verify cross-file references for `User`
        let refs = find_response_by_id(&responses, 5)
            .get("result")
            .and_then(JsonValue::as_array)
            .expect("references array");
        assert!(
            refs.iter()
                .any(|r| r.get("uri").and_then(JsonValue::as_str) == Some(models_uri)),
            "expected reference in Models.cs: {refs:#?}"
        );
        assert!(
            refs.iter()
                .any(|r| r.get("uri").and_then(JsonValue::as_str) == Some(program_uri)),
            "expected reference in Program.cs: {refs:#?}"
        );

        // Verify hover on inferred `var` variable `user`
        let hover = find_response_by_id(&responses, 6)
            .get("result")
            .expect("hover result");
        assert_eq!(
            hover
                .get("contents")
                .and_then(|c| c.get("kind"))
                .and_then(JsonValue::as_str),
            Some("markdown")
        );
        let hover_val = hover
            .get("contents")
            .and_then(|c| c.get("value"))
            .and_then(JsonValue::as_str)
            .expect("hover markdown value");
        assert!(
            hover_val.contains("User") && hover_val.contains("user"),
            "unexpected hover markdown: {hover_val}"
        );
        assert!(hover.get("range").is_some());

        // Verify documentSymbol kinds in Models.cs
        let symbols = find_response_by_id(&responses, 7)
            .get("result")
            .and_then(JsonValue::as_array)
            .expect("document symbols");
        let kind_of = |name: &str| {
            symbols
                .iter()
                .find(|s| s.get("name").and_then(JsonValue::as_str) == Some(name))
                .and_then(|s| s.get("kind"))
                .and_then(JsonValue::as_i64)
        };
        assert_eq!(kind_of("IEntity"), Some(11)); // Interface
        assert_eq!(kind_of("Role"), Some(10)); // Enum
        assert_eq!(kind_of("Admin"), Some(22)); // EnumMember
        assert_eq!(kind_of("Point"), Some(23)); // Struct
        assert_eq!(kind_of("User"), Some(5)); // Class
        assert_eq!(kind_of("_id"), Some(8)); // Field
        assert_eq!(kind_of("Name"), Some(7)); // Property
        assert!(
            symbols
                .iter()
                .any(|s| s.get("name").and_then(JsonValue::as_str) == Some("User")
                    && s.get("kind").and_then(JsonValue::as_i64) == Some(9)),
            "expected Constructor (kind=9) in symbols: {symbols:#?}"
        );

        // Verify shutdown responds with null
        let shutdown_res = find_response_by_id(&responses, 9);
        assert_eq!(shutdown_res.get("result"), Some(&JsonValue::Null));
    }

    #[test]
    fn initialize_indexes_root_uri_and_formatting_respects_editorconfig() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!(
            "csfmt_lsp_test_{}_{}",
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&temp_dir).expect("create temp dir");

        let editorconfig_path = temp_dir.join(".editorconfig");
        std::fs::write(&editorconfig_path, "root = true\n\n[*.cs]\nindent_size = 2\n")
            .expect("write .editorconfig");

        let helper_path = temp_dir.join("Helper.cs");
        std::fs::write(
            &helper_path,
            "namespace Demo;\n\npublic class Helper\n{\n  public int Compute() => 42;\n}\n",
        )
        .expect("write Helper.cs");

        let main_path = temp_dir.join("Main.cs");
        let main_src = "namespace Demo;\n\npublic class MainApp\n{\npublic int Run()\n{\nvar h = new Helper();\nreturn h.Compute();\n}\n}\n";
        std::fs::write(&main_path, main_src).expect("write Main.cs");

        let root_uri = path_to_file_uri(&temp_dir);
        let helper_uri = path_to_file_uri(&helper_path);
        let main_uri = path_to_file_uri(&main_path);
        let (compute_line, compute_char) = lsp_pos_of(main_src, "Compute()");

        let msgs = vec![
            request(
                1,
                "initialize",
                JsonValue::object([("rootUri", JsonValue::from(root_uri.as_str()))]),
            ),
            notification("initialized", JsonValue::object::<&str, _>([])),
            // Notice: we did NOT send didOpen for Helper.cs OR Main.cs; both were indexed from rootUri!
            request(
                2,
                "textDocument/definition",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([("uri", JsonValue::from(main_uri.as_str()))]),
                    ),
                    (
                        "position",
                        JsonValue::object([
                            ("line", JsonValue::from(compute_line)),
                            ("character", JsonValue::from(compute_char)),
                        ]),
                    ),
                ]),
            ),
            request(
                3,
                "textDocument/formatting",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([("uri", JsonValue::from(main_uri.as_str()))]),
                )]),
            ),
            request(4, "shutdown", JsonValue::Null),
            notification("exit", JsonValue::Null),
        ];

        let mut output = Vec::new();
        run_with_io(Cursor::new(encode_messages(&msgs)), &mut output).expect("run_with_io");
        let responses = decode_all_messages(&output);

        // Cross-file definition resolved purely from rootUri indexing!
        let def = find_response_by_id(&responses, 2)
            .get("result")
            .expect("definition result");
        assert_eq!(
            def.get("uri").and_then(JsonValue::as_str),
            Some(helper_uri.as_str())
        );

        // Formatting applied `.editorconfig` `indent_size = 2`!
        let edits = find_response_by_id(&responses, 3)
            .get("result")
            .and_then(JsonValue::as_array)
            .expect("formatting edits");
        let formatted = apply_lsp_edits(main_src, edits);
        assert!(
            formatted.contains("  public int Run()\n  {\n    var h = new Helper();"),
            "expected 2-space indent from .editorconfig:\n{formatted}"
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn reports_syntax_errors_and_handles_protocol_errors_and_utf16_positions() {
        // UTF-16 position conversion check with emoji (surrogate pair = 2 UTF-16 units, 4 UTF-8 bytes)
        let sample = "var s = \"🚀\"; var x = 1;\n";
        let li = LineIndex::new(sample);
        let x_byte = sample.find("x = 1").unwrap();
        let (line, utf16_col) = byte_offset_to_lsp_position(sample, &li, x_byte);
        assert_eq!(line, 0);
        // "var s = \"" (9) + "🚀" (2 UTF-16 units) + "\"; var " (7) = 18
        assert_eq!(utf16_col, 18);
        assert_eq!(
            lsp_position_to_byte_offset(sample, &li, line, utf16_col),
            Some(x_byte)
        );

        let broken_uri = "file:///workspace/Broken.cs";
        let broken_src = "public class Broken { void M( { } }\n";

        let msgs = vec![
            // Request before initialize -> -32002
            request(
                1,
                "textDocument/hover",
                JsonValue::object::<&str, _>([]),
            ),
            request(2, "initialize", JsonValue::object::<&str, _>([])),
            // Unknown method -> -32601
            request(3, "workspace/nonExistentMethod", JsonValue::Null),
            // Broken C# file -> syntax error diagnostic (source: "csfmt-syntax", severity: 1)
            notification(
                "textDocument/didOpen",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([
                        ("uri", JsonValue::from(broken_uri)),
                        ("text", JsonValue::from(broken_src)),
                    ]),
                )]),
            ),
            request(4, "shutdown", JsonValue::Null),
            // Request after shutdown -> -32600
            request(5, "textDocument/documentSymbol", JsonValue::object::<&str, _>([])),
            notification("exit", JsonValue::Null),
        ];

        let mut output = Vec::new();
        run_with_io(Cursor::new(encode_messages(&msgs)), &mut output).expect("run_with_io");
        let responses = decode_all_messages(&output);

        assert_eq!(
            find_response_by_id(&responses, 1)
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(-32002)
        );
        assert_eq!(
            find_response_by_id(&responses, 3)
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(-32601)
        );
        assert_eq!(
            find_response_by_id(&responses, 5)
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(-32600)
        );

        let syntax_diags = responses
            .iter()
            .find(|m| {
                m.get("method").and_then(JsonValue::as_str)
                    == Some("textDocument/publishDiagnostics")
            })
            .and_then(|m| m.get("params"))
            .and_then(|p| p.get("diagnostics"))
            .and_then(JsonValue::as_array)
            .expect("publishDiagnostics for Broken.cs");
        assert!(
            syntax_diags.iter().any(|d| {
                d.get("source").and_then(JsonValue::as_str) == Some("csfmt-syntax")
                    && d.get("severity").and_then(JsonValue::as_i64) == Some(1)
            }),
            "expected csfmt-syntax error diagnostic, got: {syntax_diags:#?}"
        );
    }

    #[test]
    fn lsp_server_workspace_mut_allows_preloading_files() {
        let mut server = LspServer::new();
        server
            .workspace_mut()
            .add_source_file("file:///Preloaded.cs", "namespace Pre; public class Seed {}");

        let msgs = vec![
            request(1, "initialize", JsonValue::object::<&str, _>([])),
            request(
                2,
                "textDocument/documentSymbol",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([("uri", JsonValue::from("file:///Preloaded.cs"))]),
                )]),
            ),
            request(3, "shutdown", JsonValue::Null),
            notification("exit", JsonValue::Null),
        ];

        let mut output = Vec::new();
        server
            .run(Cursor::new(encode_messages(&msgs)), &mut output)
            .expect("server.run");
        let responses = decode_all_messages(&output);
        let syms = find_response_by_id(&responses, 2)
            .get("result")
            .and_then(JsonValue::as_array)
            .expect("symbols");
        assert!(
            syms.iter()
                .any(|s| s.get("name").and_then(JsonValue::as_str) == Some("Seed")
                    && s.get("kind").and_then(JsonValue::as_i64) == Some(5))
        );
    }

    #[test]
    fn malformed_json_gets_a_parse_error_and_the_session_continues() {
        let init = request(1, "initialize", JsonValue::object::<&str, _>([]));
        let mut wire = encode_messages(&[init]);
        let garbage = "{\"jsonrpc\": \"2.0\", \"id\": 2,";
        wire.extend_from_slice(format!("Content-Length: {}\r\n\r\n{garbage}", garbage.len()).as_bytes());
        wire.extend(encode_messages(&[
            request(3, "shutdown", JsonValue::Null),
            notification("exit", JsonValue::Null),
        ]));

        let mut output = Vec::new();
        run_with_io(Cursor::new(wire), &mut output).expect("run_with_io");
        let responses = decode_all_messages(&output);
        let parse_error = responses
            .iter()
            .find(|m| m.get("id").is_some_and(JsonValue::is_null))
            .expect("parse error response");
        assert_eq!(
            parse_error
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(JsonValue::as_i64),
            Some(-32700)
        );
        // The shutdown request after the bad message is still answered.
        assert!(find_response_by_id(&responses, 3).get("result").is_some());
    }

    #[test]
    fn formatting_returns_minimal_edits_and_range_formatting_only_touches_the_range() {
        let temp_dir = unique_temp_dir("csfmt_lsp_minimal");
        std::fs::write(
            temp_dir.join(".editorconfig"),
            "root = true\n[*.cs]\nindent_style = space\nindent_size = 4\n",
        )
        .unwrap();
        std::fs::write(
            temp_dir.join("App.csproj"),
            "<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><TargetFramework>net8.0</TargetFramework></PropertyGroup></Project>",
        )
        .unwrap();
        let file = temp_dir.join("A.cs");
        let source = "class C\n{\n    void A( ) {int x=1;}\n    void B( ) {int y=2;}\n#if NET5_0_OR_GREATER\n    int  p;\n#else\n    int  q;\n#endif\n}\n";
        std::fs::write(&file, source).unwrap();
        let uri = path_to_file_uri(&file);

        let doc = || JsonValue::object([("uri", JsonValue::from(uri.as_str()))]);
        let msgs = vec![
            request(1, "initialize", JsonValue::object::<&str, _>([])),
            notification(
                "textDocument/didOpen",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([
                        ("uri", JsonValue::from(uri.as_str())),
                        ("languageId", JsonValue::from("csharp")),
                        ("version", JsonValue::from(1)),
                        ("text", JsonValue::from(source)),
                    ]),
                )]),
            ),
            request(2, "textDocument/formatting", JsonValue::object([("textDocument", doc())])),
            request(
                3,
                "textDocument/rangeFormatting",
                JsonValue::object([
                    ("textDocument", doc()),
                    ("range", lsp_range_of(source, "void B( ) {int y=2;}")),
                ]),
            ),
            request(4, "shutdown", JsonValue::Null),
            notification("exit", JsonValue::Null),
        ];
        let mut output = Vec::new();
        run_with_io(Cursor::new(encode_messages(&msgs)), &mut output).expect("run_with_io");
        let responses = decode_all_messages(&output);

        let full = find_response_by_id(&responses, 2)
            .get("result")
            .and_then(JsonValue::as_array)
            .expect("formatting edits");
        assert!(full.len() > 2, "expected several small edits, got {full:#?}");
        let formatted = apply_lsp_edits(source, full);
        assert!(formatted.contains("    void A() { int x = 1; }\n"), "{formatted}");
        // The project targets net8.0, so the `#else` branch is inactive and left alone.
        assert!(formatted.contains("    int p;\n"), "{formatted}");
        assert!(formatted.contains("    int  q;\n"), "{formatted}");

        let ranged = find_response_by_id(&responses, 3)
            .get("result")
            .and_then(JsonValue::as_array)
            .expect("range formatting edits");
        let partly = apply_lsp_edits(source, ranged);
        assert!(partly.contains("void A( ) {int x=1;}"), "{partly}");
        assert!(partly.contains("    void B() { int y = 2; }\n"), "{partly}");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    fn apply_lsp_edits(source: &str, edits: &[JsonValue]) -> String {
        let li = LineIndex::new(source);
        let mut resolved: Vec<(usize, usize, &str)> = edits
            .iter()
            .map(|e| {
                let start = e.get("range").and_then(|r| r.get("start")).expect("start");
                let end = e.get("range").and_then(|r| r.get("end")).expect("end");
                let s_off = lsp_position_to_byte_offset(
                    source,
                    &li,
                    start.get("line").and_then(JsonValue::as_usize).unwrap(),
                    start.get("character").and_then(JsonValue::as_usize).unwrap(),
                )
                .unwrap();
                let e_off = lsp_position_to_byte_offset(
                    source,
                    &li,
                    end.get("line").and_then(JsonValue::as_usize).unwrap(),
                    end.get("character").and_then(JsonValue::as_usize).unwrap(),
                )
                .unwrap();
                let new_text = e.get("newText").and_then(JsonValue::as_str).expect("newText");
                (s_off, e_off, new_text)
            })
            .collect();
        resolved.sort_by_key(|e| std::cmp::Reverse(e.0));
        let mut out = source.to_string();
        for (start, end, new_text) in resolved {
            out.replace_range(start..end, new_text);
        }
        out
    }

    fn lsp_range_of(source: &str, needle: &str) -> JsonValue {
        let start_byte = source
            .find(needle)
            .unwrap_or_else(|| panic!("needle {needle:?} not found in source"));
        let end_byte = start_byte + needle.len();
        let li = LineIndex::new(source);
        let (sl, sc) = byte_offset_to_lsp_position(source, &li, start_byte);
        let (el, ec) = byte_offset_to_lsp_position(source, &li, end_byte);
        JsonValue::object([
            (
                "start",
                JsonValue::object([("line", JsonValue::from(sl)), ("character", JsonValue::from(sc))]),
            ),
            (
                "end",
                JsonValue::object([("line", JsonValue::from(el)), ("character", JsonValue::from(ec))]),
            ),
        ])
    }

    fn unique_temp_dir(prefix: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("{prefix}_{}_{}", std::process::id(), nanos));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn publish_diagnostics_emits_ide1006_from_real_editorconfig() {
        let temp_dir = unique_temp_dir("csfmt_lsp_ide1006");

        let editorconfig = r#"root = true

[*.cs]
dotnet_naming_style.interface_style.required_prefix = I
dotnet_naming_style.interface_style.capitalization = pascal_case
dotnet_naming_symbols.interface_symbols.applicable_kinds = interface
dotnet_naming_rule.interface_should_be_begins_with_i.severity = warning
dotnet_naming_rule.interface_should_be_begins_with_i.symbols = interface_symbols
dotnet_naming_rule.interface_should_be_begins_with_i.style = interface_style

dotnet_naming_style.private_field_style.required_prefix = _
dotnet_naming_style.private_field_style.capitalization = camel_case
dotnet_naming_symbols.private_field_symbols.applicable_kinds = field
dotnet_naming_symbols.private_field_symbols.applicable_accessibilities = private
dotnet_naming_rule.private_fields_underscore.severity = error
dotnet_naming_rule.private_fields_underscore.symbols = private_field_symbols
dotnet_naming_rule.private_fields_underscore.style = private_field_style
"#;
        std::fs::write(temp_dir.join(".editorconfig"), editorconfig)
            .expect("write .editorconfig");

        let unused_path = temp_dir.join("Unused.cs");
        std::fs::write(&unused_path, "namespace App.Unused;\npublic class Ghost {}\n")
            .expect("write Unused.cs");
        std::fs::write(
            temp_dir.join("DateTime.cs"),
            "namespace App;\npublic struct DateTime { public static DateTime Now; }\n",
        )
        .expect("write DateTime.cs");

        let sample_path = temp_dir.join("Sample.cs");
        let sample_src = r#"using App.Unused;

namespace App;

public interface UserService
{
    void Ping();
}

public class Worker
{
    private int count;

    public DateTime Now() => DateTime.Now;
}
"#;
        std::fs::write(&sample_path, sample_src).expect("write Sample.cs");

        let root_uri = path_to_file_uri(&temp_dir);
        let sample_uri = path_to_file_uri(&sample_path);

        let msgs = vec![
            request(
                1,
                "initialize",
                JsonValue::object([("rootUri", JsonValue::from(root_uri.as_str()))]),
            ),
            notification("initialized", JsonValue::object::<&str, _>([])),
            notification(
                "textDocument/didOpen",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([
                        ("uri", JsonValue::from(sample_uri.as_str())),
                        ("languageId", JsonValue::from("csharp")),
                        ("version", JsonValue::from(1)),
                        ("text", JsonValue::from(sample_src)),
                    ]),
                )]),
            ),
            request(2, "shutdown", JsonValue::Null),
            notification("exit", JsonValue::Null),
        ];

        let mut output = Vec::new();
        run_with_io(Cursor::new(encode_messages(&msgs)), &mut output).expect("run_with_io");
        let responses = decode_all_messages(&output);

        let diags = responses
            .iter()
            .find(|m| {
                m.get("method").and_then(JsonValue::as_str)
                    == Some("textDocument/publishDiagnostics")
                    && m.get("params")
                        .and_then(|p| p.get("uri"))
                        .and_then(JsonValue::as_str)
                        == Some(sample_uri.as_str())
            })
            .and_then(|m| m.get("params"))
            .and_then(|p| p.get("diagnostics"))
            .and_then(JsonValue::as_array)
            .expect("publishDiagnostics for Sample.cs");

        let ide1006_diags: Vec<&JsonValue> = diags
            .iter()
            .filter(|d| d.get("code").and_then(JsonValue::as_str) == Some("IDE1006"))
            .collect();
        assert_eq!(
            ide1006_diags.len(),
            2,
            "expected 2 IDE1006 diagnostics (UserService + count), got: {diags:#?}"
        );

        let iface_diag = ide1006_diags
            .iter()
            .find(|d| {
                d.get("message")
                    .and_then(JsonValue::as_str)
                    .is_some_and(|m| m == "Naming rule violation: Missing prefix: 'I'")
            })
            .expect("expected IDE1006 for UserService");
        assert_eq!(
            iface_diag.get("severity").and_then(JsonValue::as_i64),
            Some(2) // Warning
        );
        assert_eq!(
            iface_diag.get("source").and_then(JsonValue::as_str),
            Some("csfmt-lint")
        );

        let field_diag = ide1006_diags
            .iter()
            .find(|d| {
                d.get("message")
                    .and_then(JsonValue::as_str)
                    .is_some_and(|m| m == "Naming rule violation: Missing prefix: '_'")
            })
            .expect("expected IDE1006 for count");
        assert_eq!(
            field_diag.get("severity").and_then(JsonValue::as_i64),
            Some(1) // Error
        );

        // Combined diagnostics also include CSL006 and CS8019 in the same publishDiagnostics!
        assert!(
            diags
                .iter()
                .any(|d| d.get("code").and_then(JsonValue::as_str) == Some("CSL006")),
            "expected CSL006 alongside IDE1006: {diags:#?}"
        );
        assert!(
            diags
                .iter()
                .any(|d| d.get("code").and_then(JsonValue::as_str) == Some("CS8019")),
            "expected CS8019 alongside IDE1006: {diags:#?}"
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn code_action_returns_quickfixes_for_lint_rules_and_remove_unused_usings() {
        let models_uri = "file:///workspace/Models.cs";
        let models_src = r#"namespace App.Models
{
    public class User { public int Id { get; set; } }
}

namespace App.Unused
{
    public class Ghost { }
}

namespace App
{
    public struct DateTime { public static DateTime Now; public static DateTime UtcNow; }
    public class Exception { public override string ToString() => ""; }
}
"#;

        let service_uri = "file:///workspace/Service.cs";
        let service_src = "using App.Models;\nusing App.Unused;\nusing App.Models;\n\nnamespace App\n{\n    public class Service\n    {\n        public string Run(User u)\n        {\n            try\n            {\n                var now = DateTime.Now;\n                return $\"id={u.Id.ToString()}\";\n            }\n            catch (Exception ex)\n            {\n                throw ex;\n            }\n        }\n    }\n}\n";

        let throw_ex_range = lsp_range_of(service_src, "throw ex;");
        let (now_line, now_char) = lsp_pos_of(service_src, "DateTime.Now");
        // Zero-width cursor positioned directly inside `DateTime.Now`
        let now_cursor_range = JsonValue::object([
            (
                "start",
                JsonValue::object([
                    ("line", JsonValue::from(now_line)),
                    ("character", JsonValue::from(now_char + 4)),
                ]),
            ),
            (
                "end",
                JsonValue::object([
                    ("line", JsonValue::from(now_line)),
                    ("character", JsonValue::from(now_char + 4)),
                ]),
            ),
        ]);
        let tostring_range = lsp_range_of(service_src, ".ToString()");
        let unused_using_range = lsp_range_of(service_src, "using App.Unused;");
        let clean_line_range = lsp_range_of(service_src, "public class Service");

        let msgs = vec![
            request(1, "initialize", JsonValue::object::<&str, _>([])),
            notification("initialized", JsonValue::object::<&str, _>([])),
            notification(
                "textDocument/didOpen",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([
                        ("uri", JsonValue::from(models_uri)),
                        ("text", JsonValue::from(models_src)),
                    ]),
                )]),
            ),
            notification(
                "textDocument/didOpen",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([
                        ("uri", JsonValue::from(service_uri)),
                        ("text", JsonValue::from(service_src)),
                    ]),
                )]),
            ),
            // 2. codeAction on `throw ex;` (CSL004)
            request(
                2,
                "textDocument/codeAction",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([("uri", JsonValue::from(service_uri))]),
                    ),
                    ("range", throw_ex_range),
                    ("context", JsonValue::object([("diagnostics", JsonValue::Array(vec![]))])),
                ]),
            ),
            // 3. codeAction with point cursor inside `DateTime.Now` (CSL006)
            request(
                3,
                "textDocument/codeAction",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([("uri", JsonValue::from(service_uri))]),
                    ),
                    ("range", now_cursor_range),
                    ("context", JsonValue::object([("diagnostics", JsonValue::Array(vec![]))])),
                ]),
            ),
            // 4. codeAction on `.ToString()` inside interpolation (CSL013)
            request(
                4,
                "textDocument/codeAction",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([("uri", JsonValue::from(service_uri))]),
                    ),
                    ("range", tostring_range),
                    ("context", JsonValue::object([("diagnostics", JsonValue::Array(vec![]))])),
                ]),
            ),
            // 5. codeAction on `using App.Unused;` with only=["quickfix"]
            request(
                5,
                "textDocument/codeAction",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([("uri", JsonValue::from(service_uri))]),
                    ),
                    ("range", unused_using_range),
                    (
                        "context",
                        JsonValue::object([
                            ("diagnostics", JsonValue::Array(vec![])),
                            ("only", JsonValue::Array(vec![JsonValue::from("quickfix")])),
                        ]),
                    ),
                ]),
            ),
            // 6. codeAction on clean line with only=["quickfix"] -> []
            request(
                6,
                "textDocument/codeAction",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([("uri", JsonValue::from(service_uri))]),
                    ),
                    ("range", clean_line_range.clone()),
                    (
                        "context",
                        JsonValue::object([
                            ("diagnostics", JsonValue::Array(vec![])),
                            ("only", JsonValue::Array(vec![JsonValue::from("quickfix")])),
                        ]),
                    ),
                ]),
            ),
            // 7. codeAction with only=["source.organizeImports"]
            request(
                7,
                "textDocument/codeAction",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([("uri", JsonValue::from(service_uri))]),
                    ),
                    ("range", clean_line_range),
                    (
                        "context",
                        JsonValue::object([
                            ("diagnostics", JsonValue::Array(vec![])),
                            (
                                "only",
                                JsonValue::Array(vec![JsonValue::from("source.organizeImports")]),
                            ),
                        ]),
                    ),
                ]),
            ),
            request(8, "shutdown", JsonValue::Null),
            notification("exit", JsonValue::Null),
        ];

        let mut output = Vec::new();
        run_with_io(Cursor::new(encode_messages(&msgs)), &mut output).expect("run_with_io");
        let responses = decode_all_messages(&output);

        // Verify CSL004 quickfix (`throw ex;` -> `throw;`)
        let actions_throw = find_response_by_id(&responses, 2)
            .get("result")
            .and_then(JsonValue::as_array)
            .expect("codeAction result for throw ex");
        let csl004_action = actions_throw
            .iter()
            .find(|a| a.get("kind").and_then(JsonValue::as_str) == Some("quickfix"))
            .expect("expected CSL004 quickfix");
        let csl004_edits = csl004_action
            .get("edit")
            .and_then(|e| e.get("changes"))
            .and_then(|c| c.get(service_uri))
            .and_then(JsonValue::as_array)
            .expect("CSL004 TextEdits");
        let after_csl004 = apply_lsp_edits(service_src, csl004_edits);
        assert!(
            after_csl004.contains("                throw;\n")
                && !after_csl004.contains("throw ex;"),
            "unexpected source after CSL004 quickfix:\n{after_csl004}"
        );

        // Verify CSL006 quickfix (`DateTime.Now` -> `DateTime.UtcNow`)
        let actions_now = find_response_by_id(&responses, 3)
            .get("result")
            .and_then(JsonValue::as_array)
            .expect("codeAction result for DateTime.Now");
        let csl006_action = actions_now
            .iter()
            .find(|a| a.get("kind").and_then(JsonValue::as_str) == Some("quickfix"))
            .expect("expected CSL006 quickfix");
        let csl006_edits = csl006_action
            .get("edit")
            .and_then(|e| e.get("changes"))
            .and_then(|c| c.get(service_uri))
            .and_then(JsonValue::as_array)
            .expect("CSL006 TextEdits");
        let after_csl006 = apply_lsp_edits(service_src, csl006_edits);
        assert!(
            after_csl006.contains("var now = DateTime.UtcNow;"),
            "unexpected source after CSL006 quickfix:\n{after_csl006}"
        );

        // Verify CSL013 quickfix (remove redundant `.ToString()`)
        let actions_tostring = find_response_by_id(&responses, 4)
            .get("result")
            .and_then(JsonValue::as_array)
            .expect("codeAction result for .ToString()");
        let csl013_action = actions_tostring
            .iter()
            .find(|a| a.get("kind").and_then(JsonValue::as_str) == Some("quickfix"))
            .expect("expected CSL013 quickfix");
        let csl013_edits = csl013_action
            .get("edit")
            .and_then(|e| e.get("changes"))
            .and_then(|c| c.get(service_uri))
            .and_then(JsonValue::as_array)
            .expect("CSL013 TextEdits");
        let after_csl013 = apply_lsp_edits(service_src, csl013_edits);
        assert!(
            after_csl013.contains("return $\"id={u.Id}\";"),
            "unexpected source after CSL013 quickfix:\n{after_csl013}"
        );

        // Verify "Remove unused usings" when requesting quickfix directly on `using App.Unused;`
        let actions_unused_qf = find_response_by_id(&responses, 5)
            .get("result")
            .and_then(JsonValue::as_array)
            .expect("codeAction result for unused using");
        let remove_qf = actions_unused_qf
            .iter()
            .find(|a| a.get("title").and_then(JsonValue::as_str) == Some("Remove unused usings"))
            .expect("expected 'Remove unused usings' quickfix on CS8019 range");
        assert_eq!(
            remove_qf.get("kind").and_then(JsonValue::as_str),
            Some("quickfix")
        );

        // Verify clean line with only=["quickfix"] yields []
        let actions_clean = find_response_by_id(&responses, 6)
            .get("result")
            .and_then(JsonValue::as_array)
            .expect("codeAction result for clean line");
        assert!(
            actions_clean.is_empty(),
            "expected no quickfixes on clean line: {actions_clean:#?}"
        );

        // Verify "Remove unused usings" with only=["source.organizeImports"]
        let actions_organize = find_response_by_id(&responses, 7)
            .get("result")
            .and_then(JsonValue::as_array)
            .expect("codeAction result for organizeImports");
        assert_eq!(actions_organize.len(), 1);
        let organize = &actions_organize[0];
        assert_eq!(
            organize.get("title").and_then(JsonValue::as_str),
            Some("Remove unused usings")
        );
        assert_eq!(
            organize.get("kind").and_then(JsonValue::as_str),
            Some("source.organizeImports")
        );
        let organize_edits = organize
            .get("edit")
            .and_then(|e| e.get("changes"))
            .and_then(|c| c.get(service_uri))
            .and_then(JsonValue::as_array)
            .expect("organizeImports TextEdits");
        let after_organize = apply_lsp_edits(service_src, organize_edits);
        assert!(
            !after_organize.contains("using App.Unused;"),
            "expected App.Unused to be removed:\n{after_organize}"
        );
        assert_eq!(
            after_organize.matches("using App.Models;").count(),
            1,
            "expected single remaining `using App.Models;`:\n{after_organize}"
        );
    }

    #[test]
    fn editorconfig_cache_invalidates_on_did_save_for_formatting_and_diagnostics() {
        let temp_dir = unique_temp_dir("csfmt_lsp_cache_invalidation");
        let editorconfig_path = temp_dir.join(".editorconfig");
        let app_path = temp_dir.join("App.cs");

        let initial_editorconfig = r#"root = true

[*.cs]
indent_size = 2
dotnet_naming_style.iface_style.required_prefix = I
dotnet_naming_style.iface_style.capitalization = pascal_case
dotnet_naming_symbols.iface_syms.applicable_kinds = interface
dotnet_naming_rule.iface_rule.severity = warning
dotnet_naming_rule.iface_rule.symbols = iface_syms
dotnet_naming_rule.iface_rule.style = iface_style
"#;
        std::fs::write(&editorconfig_path, initial_editorconfig)
            .expect("write initial .editorconfig");

        let app_src = "namespace Demo\n{\npublic interface BadName\n{\nvoid Run();\n}\n}\n";
        std::fs::write(&app_path, app_src).expect("write App.cs");

        let root_uri = path_to_file_uri(&temp_dir);
        let editorconfig_uri = path_to_file_uri(&editorconfig_path);
        let app_uri = path_to_file_uri(&app_path);

        let mut server = LspServer::new();

        // Phase 1: initialize + didOpen App.cs + formatting -> populates cache with indent_size=2 & IDE1006
        let phase1 = vec![
            request(
                1,
                "initialize",
                JsonValue::object([("rootUri", JsonValue::from(root_uri.as_str()))]),
            ),
            notification("initialized", JsonValue::object::<&str, _>([])),
            notification(
                "textDocument/didOpen",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([
                        ("uri", JsonValue::from(app_uri.as_str())),
                        ("languageId", JsonValue::from("csharp")),
                        ("version", JsonValue::from(1)),
                        ("text", JsonValue::from(app_src)),
                    ]),
                )]),
            ),
            request(
                2,
                "textDocument/formatting",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([("uri", JsonValue::from(app_uri.as_str()))]),
                )]),
            ),
        ];
        let mut out1 = Vec::new();
        server
            .run(Cursor::new(encode_messages(&phase1)), &mut out1)
            .expect("phase 1");
        let resp1 = decode_all_messages(&out1);

        assert!(!server.config_cache().is_empty(), "expected EditorConfigCache to be populated");
        let phase1_diags = resp1
            .iter()
            .find(|m| {
                m.get("method").and_then(JsonValue::as_str)
                    == Some("textDocument/publishDiagnostics")
            })
            .and_then(|m| m.get("params"))
            .and_then(|p| p.get("diagnostics"))
            .and_then(JsonValue::as_array)
            .expect("phase 1 diagnostics");
        assert!(
            phase1_diags
                .iter()
                .any(|d| d.get("code").and_then(JsonValue::as_str) == Some("IDE1006")),
            "expected IDE1006 from initial .editorconfig: {phase1_diags:#?}"
        );

        let fmt1 = find_response_by_id(&resp1, 2)
            .get("result")
            .and_then(JsonValue::as_array)
            .expect("phase 1 formatting");
        let fmt1 = apply_lsp_edits(app_src, fmt1);
        let fmt1 = fmt1.as_str();
        assert!(
            fmt1.contains("\n  public interface BadName\n  {\n    void Run();"),
            "expected 2-space indent in phase 1:\n{fmt1}"
        );

        // Modify `.editorconfig` on disk (indent_size = 4, IDE1006 off: without naming
        // rules Roslyn's default ones apply) WITHOUT sending didSave yet.
        let updated_editorconfig =
            "root = true\n\n[*.cs]\nindent_size = 4\ndotnet_diagnostic.IDE1006.severity = none\n";
        std::fs::write(&editorconfig_path, updated_editorconfig)
            .expect("write updated .editorconfig");

        // Phase 2: Before didSave, formatting still hits the EditorConfigCache (indent_size = 2).
        let phase2 = vec![request(
            3,
            "textDocument/formatting",
            JsonValue::object([(
                "textDocument",
                JsonValue::object([("uri", JsonValue::from(app_uri.as_str()))]),
            )]),
        )];
        let mut out2 = Vec::new();
        server
            .run(Cursor::new(encode_messages(&phase2)), &mut out2)
            .expect("phase 2");
        let resp2 = decode_all_messages(&out2);
        let fmt2 = find_response_by_id(&resp2, 3)
            .get("result")
            .and_then(JsonValue::as_array)
            .expect("phase 2 formatting");
        let fmt2 = apply_lsp_edits(app_src, fmt2);
        let fmt2 = fmt2.as_str();
        assert!(
            fmt2.contains("\n  public interface BadName\n  {\n    void Run();"),
            "expected cached 2-space indent before didSave:\n{fmt2}"
        );

        // Phase 3: Send didSave for `.editorconfig` -> invalidates cache, republishes clean diagnostics,
        // and formatting switches to indent_size = 4!
        let phase3 = vec![
            notification(
                "textDocument/didSave",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([("uri", JsonValue::from(editorconfig_uri.as_str()))]),
                )]),
            ),
            request(
                4,
                "textDocument/formatting",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([("uri", JsonValue::from(app_uri.as_str()))]),
                )]),
            ),
            request(5, "shutdown", JsonValue::Null),
            notification("exit", JsonValue::Null),
        ];
        let mut out3 = Vec::new();
        server
            .run(Cursor::new(encode_messages(&phase3)), &mut out3)
            .expect("phase 3");
        let resp3 = decode_all_messages(&out3);

        // Must NOT publish bogus C# syntax diagnostics for `.editorconfig` itself.
        assert!(
            !resp3.iter().any(|m| {
                m.get("method").and_then(JsonValue::as_str)
                    == Some("textDocument/publishDiagnostics")
                    && m.get("params")
                        .and_then(|p| p.get("uri"))
                        .and_then(JsonValue::as_str)
                        == Some(editorconfig_uri.as_str())
            }),
            "must not publish C# diagnostics for .editorconfig: {resp3:#?}"
        );

        // Open `App.cs` receives refreshed diagnostics with IDE1006 cleared!
        let refreshed_diags = resp3
            .iter()
            .find(|m| {
                m.get("method").and_then(JsonValue::as_str)
                    == Some("textDocument/publishDiagnostics")
                    && m.get("params")
                        .and_then(|p| p.get("uri"))
                        .and_then(JsonValue::as_str)
                        == Some(app_uri.as_str())
            })
            .and_then(|m| m.get("params"))
            .and_then(|p| p.get("diagnostics"))
            .and_then(JsonValue::as_array)
            .expect("refreshed publishDiagnostics for App.cs after .editorconfig didSave");
        assert!(
            refreshed_diags.is_empty(),
            "expected IDE1006 to clear after .editorconfig update, got: {refreshed_diags:#?}"
        );

        // Formatting now reflects `indent_size = 4` from updated `.editorconfig`!
        let fmt3 = find_response_by_id(&resp3, 4)
            .get("result")
            .and_then(JsonValue::as_array)
            .expect("phase 3 formatting");
        let fmt3 = apply_lsp_edits(app_src, fmt3);
        let fmt3 = fmt3.as_str();
        assert!(
            fmt3.contains("\n    public interface BadName\n    {\n        void Run();"),
            "expected 4-space indent after .editorconfig didSave:\n{fmt3}"
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn lsp_session_handles_windows_uris_with_encoded_drive_spaces_and_unicode() {
        let models_uri = "file:///c%3A/Users/Jos%C3%A9%20Dev/My%20App/Models.cs";
        let app_uri = "file:///C:/Users/Jos%C3%A9%20Dev/My%20App/App.cs";

        assert_eq!(
            uri_to_path(models_uri),
            Some(std::path::PathBuf::from("C:/Users/José Dev/My App/Models.cs"))
        );
        assert_eq!(
            uri_to_path(app_uri),
            Some(std::path::PathBuf::from("C:/Users/José Dev/My App/App.cs"))
        );
        assert_eq!(
            path_to_file_uri(std::path::Path::new(r"C:\Users\José Dev\My App\App.cs")),
            app_uri
        );

        let models_src = "namespace WinDemo\n{\n    public class Greeter\n    {\n        public string Hello() => \"hi\";\n    }\n}\n";
        let app_src = "namespace WinDemo\n{\npublic class App\n{\npublic string Run() => new Greeter().Hello();\n}\n}\n";
        let (greeter_line, greeter_char) = lsp_pos_of(app_src, "Greeter()");

        let msgs = vec![
            request(1, "initialize", JsonValue::object::<&str, _>([])),
            notification("initialized", JsonValue::object::<&str, _>([])),
            notification(
                "textDocument/didOpen",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([
                        ("uri", JsonValue::from(models_uri)),
                        ("languageId", JsonValue::from("csharp")),
                        ("version", JsonValue::from(1)),
                        ("text", JsonValue::from(models_src)),
                    ]),
                )]),
            ),
            notification(
                "textDocument/didOpen",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([
                        ("uri", JsonValue::from(app_uri)),
                        ("languageId", JsonValue::from("csharp")),
                        ("version", JsonValue::from(1)),
                        ("text", JsonValue::from(app_src)),
                    ]),
                )]),
            ),
            request(
                2,
                "textDocument/definition",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([("uri", JsonValue::from(app_uri))]),
                    ),
                    (
                        "position",
                        JsonValue::object([
                            ("line", JsonValue::from(greeter_line)),
                            ("character", JsonValue::from(greeter_char)),
                        ]),
                    ),
                ]),
            ),
            request(
                3,
                "textDocument/formatting",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([("uri", JsonValue::from(app_uri))]),
                )]),
            ),
            request(4, "shutdown", JsonValue::Null),
            notification("exit", JsonValue::Null),
        ];

        let mut output = Vec::new();
        run_with_io(Cursor::new(encode_messages(&msgs)), &mut output).expect("run_with_io");
        let responses = decode_all_messages(&output);

        let def = find_response_by_id(&responses, 2)
            .get("result")
            .expect("definition result");
        assert_eq!(def.get("uri").and_then(JsonValue::as_str), Some(models_uri));

        let fmt_edits = find_response_by_id(&responses, 3)
            .get("result")
            .and_then(JsonValue::as_array)
            .expect("formatting edits");
        let formatted = apply_lsp_edits(app_src, fmt_edits);
        assert!(formatted.contains("    public class App"));
    }

    #[test]
    fn auto_refs_initialize_emits_cs8019_and_resolves_bcl_linq_hover() {
        if csfmt_config::find_dotnet_sdk_root().is_none() {
            return;
        }

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!(
            "csfmt_lsp_auto_refs_{}_{}",
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&temp_dir).expect("create temp dir");

        let app_path = temp_dir.join("LinqApp.cs");
        let app_src = r#"using System.Linq;
using System.Text;

namespace Demo;

public class LinqApp
{
    public object Run(int[] items)
    {
        return items.Where(x => x > 0);
    }
}
"#;
        std::fs::write(&app_path, app_src).expect("write LinqApp.cs");

        let root_uri = path_to_file_uri(&temp_dir);
        let app_uri = path_to_file_uri(&app_path);
        let (where_line, where_char) = lsp_pos_of(app_src, "Where(x => x > 0)");

        let msgs = vec![
            request(
                1,
                "initialize",
                JsonValue::object([("rootUri", JsonValue::from(root_uri.as_str()))]),
            ),
            notification("initialized", JsonValue::object::<&str, _>([])),
            notification(
                "textDocument/didOpen",
                JsonValue::object([(
                    "textDocument",
                    JsonValue::object([
                        ("uri", JsonValue::from(app_uri.as_str())),
                        ("languageId", JsonValue::from("csharp")),
                        ("version", JsonValue::from(1)),
                        ("text", JsonValue::from(app_src)),
                    ]),
                )]),
            ),
            request(
                2,
                "textDocument/hover",
                JsonValue::object([
                    (
                        "textDocument",
                        JsonValue::object([("uri", JsonValue::from(app_uri.as_str()))]),
                    ),
                    (
                        "position",
                        JsonValue::object([
                            ("line", JsonValue::from(where_line)),
                            ("character", JsonValue::from(where_char)),
                        ]),
                    ),
                ]),
            ),
            request(3, "shutdown", JsonValue::Null),
            notification("exit", JsonValue::Null),
        ];

        let mut server = LspServer::new_with_auto_refs(true);
        let mut output = Vec::new();
        server
            .run(Cursor::new(encode_messages(&msgs)), &mut output)
            .expect("server.run with auto_refs");

        let stats = server.workspace().stats();
        assert!(
            stats.assembly_count > 0,
            "expected auto_refs to load installed .NET SDK assemblies, stats={stats:?}"
        );

        let responses = decode_all_messages(&output);

        // 1. `publishDiagnostics` must emit `CS8019` on `System.Text`, and NOT on `System.Linq`.
        let diags = responses
            .iter()
            .find(|m| {
                m.get("method").and_then(JsonValue::as_str)
                    == Some("textDocument/publishDiagnostics")
                    && m.get("params")
                        .and_then(|p| p.get("uri"))
                        .and_then(JsonValue::as_str)
                        == Some(app_uri.as_str())
            })
            .and_then(|m| m.get("params"))
            .and_then(|p| p.get("diagnostics"))
            .and_then(JsonValue::as_array)
            .expect("publishDiagnostics for LinqApp.cs");

        let cs8019_msgs: Vec<&str> = diags
            .iter()
            .filter(|d| d.get("code").and_then(JsonValue::as_str) == Some("CS8019"))
            .filter_map(|d| d.get("message").and_then(JsonValue::as_str))
            .collect();
        assert!(
            cs8019_msgs.iter().any(|m| m.contains("System.Text")),
            "expected CS8019 diagnostic for unused System.Text, got: {diags:#?}"
        );
        assert!(
            !cs8019_msgs.iter().any(|m| m.contains("System.Linq")),
            "must NOT flag used System.Linq as CS8019, got: {diags:#?}"
        );

        // 2. `hover` on `.Where` must resolve to real ECMA-335 `System.Linq.Enumerable.Where`.
        let hover = find_response_by_id(&responses, 2)
            .get("result")
            .expect("hover result");
        let hover_val = hover
            .get("contents")
            .and_then(|c| c.get("value"))
            .and_then(JsonValue::as_str)
            .expect("hover markdown contents");
        assert!(
            hover_val.contains("System.Linq.Enumerable.Where"),
            "expected System.Linq.Enumerable.Where in hover markdown:\n{hover_val}"
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
