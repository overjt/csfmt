//! Language Server Protocol (LSP 3.17) server implementation for C# over JSON-RPC 2.0.

use std::collections::HashSet;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use csfmt_config::{
    DiskConfigFs, EditorConfigCache, FormatOptions, WorkspaceTarget, discover_workspace_references,
    is_managed_dll, parse_csproj,
};
use csfmt_format::format_str;
use csfmt_lint::{LintConfig, LintDiagnostic, LintSeverity, lint_str_with_options};
use csfmt_sema::{Location, SymbolKind, UnusedUsing, WorkspaceIndex};
use csfmt_syntax::{LineIndex, TextRange, parse};

use crate::json::JsonValue;
use crate::transport::{Incoming, read_incoming, write_message};
use crate::uri::{path_to_file_uri, uri_to_path};

// Standard JSON-RPC 2.0 / LSP error codes.
const ERR_PARSE_ERROR: i32 = -32700;
const ERR_INVALID_REQUEST: i32 = -32600;
const ERR_METHOD_NOT_FOUND: i32 = -32601;
const ERR_INVALID_PARAMS: i32 = -32602;
const ERR_SERVER_NOT_INITIALIZED: i32 = -32002;

// LSP 3.17 DiagnosticSeverity values.
const SEVERITY_ERROR: i32 = 1;
const SEVERITY_WARNING: i32 = 2;
const SEVERITY_INFO: i32 = 3;
const SEVERITY_HINT: i32 = 4;

// LSP 3.17 DiagnosticTag values.
const DIAGNOSTIC_TAG_UNNECESSARY: i32 = 1;

// LSP 3.17 TextDocumentSyncKind.Full.
const TEXT_DOCUMENT_SYNC_FULL: i32 = 1;

// LSP 3.17 CodeActionKind values.
const CODE_ACTION_QUICKFIX: &str = "quickfix";
const CODE_ACTION_SOURCE_ORGANIZE_IMPORTS: &str = "source.organizeImports";

/// Directories ignored when recursively scanning a workspace root for `.cs` files.
const IGNORED_DIRS: &[&str] = &[".git", ".vs", ".idea", "bin", "obj", "node_modules", "target"];

/// Stateful C# LSP 3.17 language server backed by [`WorkspaceIndex`], [`EditorConfigCache`],
/// `csfmt-format`, `csfmt-lint`, and `csfmt-syntax`.
#[derive(Debug, Default)]
pub struct LspServer {
    workspace: WorkspaceIndex,
    config_cache: EditorConfigCache,
    open_documents: HashSet<String>,
    root_path: Option<PathBuf>,
    lint_config: LintConfig,
    auto_refs: bool,
    initialized: bool,
    shutdown_requested: bool,
}

/// Runs a fresh [`LspServer`] over process `stdin`/`stdout` using JSON-RPC 2.0 `Content-Length`
/// framing with automatic `.NET` SDK and NuGet (`obj/project.assets.json`) reference discovery enabled.
pub fn run_stdio() -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut server = LspServer::new_with_auto_refs(true);
    server.run(stdin.lock(), stdout.lock())
}

/// Runs a fresh [`LspServer`] over arbitrary `BufRead`/`Write` streams (ideal for in-memory tests).
pub fn run_with_io<R: BufRead, W: Write>(reader: R, writer: W) -> io::Result<()> {
    let mut server = LspServer::new();
    server.run(reader, writer)
}

impl LspServer {
    /// Creates a new empty [`LspServer`] instance with automatic reference discovery disabled
    /// (fast default for in-memory unit tests).
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a new empty [`LspServer`] instance with automatic `.NET` SDK and NuGet
    /// (`obj/project.assets.json`) reference discovery explicitly enabled or disabled.
    pub fn new_with_auto_refs(auto_refs: bool) -> Self {
        Self {
            auto_refs,
            ..Self::default()
        }
    }

    /// Returns a shared reference to the underlying semantic [`WorkspaceIndex`].
    pub fn workspace(&self) -> &WorkspaceIndex {
        &self.workspace
    }

    /// Returns a mutable reference to the underlying semantic [`WorkspaceIndex`], allowing
    /// callers/tests to preload `.dll` assemblies or source files before running the server loop.
    pub fn workspace_mut(&mut self) -> &mut WorkspaceIndex {
        &mut self.workspace
    }

    /// Returns a shared reference to the server's `.editorconfig` directory cache.
    pub fn config_cache(&self) -> &EditorConfigCache {
        &self.config_cache
    }

    /// Runs the JSON-RPC 2.0 message loop on `self` until an `exit` notification or clean EOF.
    pub fn run<R: BufRead, W: Write>(&mut self, mut reader: R, mut writer: W) -> io::Result<()> {
        while let Some(incoming) = read_incoming(&mut reader)? {
            let message = match incoming {
                Incoming::Message(message) => message,
                Incoming::Malformed(err) => {
                    // JSON-RPC 2.0: a body that cannot be parsed gets a ParseError with a
                    // null id; the session continues.
                    send_error(&mut writer, &JsonValue::Null, ERR_PARSE_ERROR, &err)?;
                    continue;
                }
            };
            let should_exit = self.handle_message(&message, &mut writer)?;
            if should_exit {
                break;
            }
        }
        Ok(())
    }

    /// Dispatches a single decoded JSON-RPC 2.0 message. Returns `Ok(true)` if `exit` was received.
    fn handle_message<W: Write>(
        &mut self,
        message: &JsonValue,
        writer: &mut W,
    ) -> io::Result<bool> {
        let Some(method) = message.get("method").and_then(JsonValue::as_str) else {
            // Responses to server-initiated requests (no `method`) or malformed objects without id.
            if let Some(id) = message.get("id") {
                send_error(writer, id, ERR_INVALID_REQUEST, "missing method field")?;
            }
            return Ok(false);
        };

        let id = message.get("id");
        let params = message.get("params").unwrap_or(&JsonValue::Null);

        if method == "exit" {
            return Ok(true);
        }

        // Per LSP 3.17: after `shutdown`, any request other than `exit` fails with InvalidRequest.
        if self.shutdown_requested {
            if let Some(req_id) = id {
                send_error(
                    writer,
                    req_id,
                    ERR_INVALID_REQUEST,
                    "server is shutting down",
                )?;
            }
            return Ok(false);
        }

        // Per LSP 3.17: requests before `initialize` fail with ServerNotInitialized.
        if !self.initialized && method != "initialize" {
            if let Some(req_id) = id {
                send_error(
                    writer,
                    req_id,
                    ERR_SERVER_NOT_INITIALIZED,
                    "server not initialized",
                )?;
            }
            return Ok(false);
        }

        match id {
            Some(req_id) => self.handle_request(req_id, method, params, writer)?,
            None => self.handle_notification(method, params, writer)?,
        }

        Ok(false)
    }

    fn handle_request<W: Write>(
        &mut self,
        id: &JsonValue,
        method: &str,
        params: &JsonValue,
        writer: &mut W,
    ) -> io::Result<()> {
        let outcome = match method {
            "initialize" => Ok(self.on_initialize(params)),
            "shutdown" => {
                self.shutdown_requested = true;
                Ok(JsonValue::Null)
            }
            "textDocument/formatting" => self.on_formatting(params, None),
            "textDocument/rangeFormatting" => match extract_text_document_range(params) {
                Ok((_, range)) => self.on_formatting(params, Some(range)),
                Err(err) => Err(err),
            },
            "textDocument/codeAction" => self.on_code_action(params),
            "textDocument/definition" => self.on_definition(params),
            "textDocument/references" => self.on_references(params),
            "textDocument/hover" => self.on_hover(params),
            "textDocument/documentSymbol" => self.on_document_symbol(params),
            _ => Err((ERR_METHOD_NOT_FOUND, format!("method not found: {method}"))),
        };

        match outcome {
            Ok(result) => send_result(writer, id, result),
            Err((code, msg)) => send_error(writer, id, code, &msg),
        }
    }

    fn handle_notification<W: Write>(
        &mut self,
        method: &str,
        params: &JsonValue,
        writer: &mut W,
    ) -> io::Result<()> {
        match method {
            "initialized" | "$/cancelRequest" | "$/setTrace" => Ok(()),
            "textDocument/didOpen" => self.on_did_open(params, writer),
            "textDocument/didChange" => self.on_did_change(params, writer),
            "textDocument/didSave" => self.on_did_save(params, writer),
            "textDocument/didClose" => self.on_did_close(params, writer),
            _ => Ok(()),
        }
    }

    // =========================================================================
    // Lifecycle handlers
    // =========================================================================

    fn on_initialize(&mut self, params: &JsonValue) -> JsonValue {
        self.initialized = true;

        let root = params
            .get("rootUri")
            .and_then(JsonValue::as_str)
            .and_then(uri_to_path)
            .or_else(|| {
                params
                    .get("rootPath")
                    .and_then(JsonValue::as_str)
                    .map(PathBuf::from)
            })
            .or_else(|| {
                params
                    .get("workspaceFolders")
                    .and_then(JsonValue::as_array)
                    .and_then(|arr| arr.first())
                    .and_then(|folder| folder.get("uri"))
                    .and_then(JsonValue::as_str)
                    .and_then(uri_to_path)
            });

        if let Some(root_dir) = root {
            if root_dir.is_dir() {
                self.index_workspace_dir(&root_dir);
                if self.auto_refs {
                    self.load_auto_references(&root_dir);
                }
            }
            self.root_path = Some(root_dir);
        }

        JsonValue::object([
            (
                "capabilities",
                JsonValue::object([
                    ("textDocumentSync", JsonValue::from(TEXT_DOCUMENT_SYNC_FULL)),
                    ("documentFormattingProvider", JsonValue::from(true)),
                    ("documentRangeFormattingProvider", JsonValue::from(true)),
                    ("codeActionProvider", JsonValue::from(true)),
                    ("definitionProvider", JsonValue::from(true)),
                    ("referencesProvider", JsonValue::from(true)),
                    ("hoverProvider", JsonValue::from(true)),
                    ("documentSymbolProvider", JsonValue::from(true)),
                ]),
            ),
            (
                "serverInfo",
                JsonValue::object([
                    ("name", JsonValue::from("csfmt-lsp")),
                    ("version", JsonValue::from(env!("CARGO_PKG_VERSION"))),
                ]),
            ),
        ])
    }

    fn index_workspace_dir(&mut self, root: &Path) {
        let mut stack = vec![root.to_path_buf()];
        let mut cs_files = Vec::new();

        while let Some(dir) = stack.pop() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            let mut sub_entries: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .collect();
            sub_entries.sort();

            for path in sub_entries {
                if path.is_dir() {
                    let is_ignored = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|name| IGNORED_DIRS.contains(&name));
                    if !is_ignored {
                        stack.push(path);
                    }
                } else if path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("cs"))
                {
                    cs_files.push(path);
                }
            }
        }

        cs_files.sort();
        let sources: Vec<(String, String)> = cs_files
            .iter()
            .map(|path| (path_to_file_uri(path), path))
            .filter(|(uri, _)| !self.open_documents.contains(uri) && self.workspace.source_text(uri).is_none())
            .filter_map(|(uri, path)| Some((uri, fs::read_to_string(path).ok()?)))
            .collect();
        self.workspace.add_source_files(sources);
    }

    fn load_auto_references(&mut self, root: &Path) {
        let Ok(discovery) = WorkspaceTarget::discover(root)
            .or_else(|_| WorkspaceTarget::discover_folder(root))
        else {
            return;
        };
        let references = discover_workspace_references(&discovery);
        for (namespace, name) in &references.razor_components {
            self.workspace.add_generated_type(namespace, name);
        }
        for namespace in references.global_usings {
            self.workspace.add_project_using(namespace);
        }
        for file in &references.unresolved_files {
            self.workspace.mark_unresolved(path_to_file_uri(file));
        }
        for file in &references.razor_project_files {
            self.workspace.mark_hidden_global_usages(path_to_file_uri(file));
        }
        let outside = references.referenced_projects.iter().flat_map(|p| &p.files).filter_map(|path| {
            let uri = path_to_file_uri(path);
            (self.workspace.source_text(&uri).is_none()).then_some((uri, fs::read_to_string(path).ok()?))
        });
        let outside: Vec<(String, String)> = outside.collect();
        self.workspace.add_source_files(outside);
        let mut dll_paths = references.dll_paths;
        // Load primary/shallower BCL assemblies (e.g. `System.Linq.dll`, `System.Runtime.dll`)
        // before specialized extension assemblies (e.g. `System.Collections.Immutable.dll`) so
        // hover queries resolve canonical types like `System.Linq.Enumerable.Where` first.
        dll_paths.sort_by(|a, b| {
            let dots = |p: &Path| {
                p.file_stem()
                    .and_then(|s| s.to_str())
                    .map_or(usize::MAX, |s| s.bytes().filter(|&c| c == b'.').count())
            };
            dots(a).cmp(&dots(b)).then_with(|| a.cmp(b))
        });

        for dll_path in &dll_paths {
            if !is_managed_dll(dll_path) {
                continue;
            }
            // `add_dll_file` parses via `AssemblyMetadata::from_file`; ignore any
            // non-CLI or unreadable assemblies so workspace initialization never blocks.
            let _ = self.workspace.add_dll_file(dll_path);
        }
    }

    // =========================================================================
    // Document synchronization & diagnostics
    // =========================================================================

    fn on_did_open<W: Write>(&mut self, params: &JsonValue, writer: &mut W) -> io::Result<()> {
        let Some(td) = params.get("textDocument") else {
            return Ok(());
        };
        let (Some(uri), Some(text)) = (
            td.get("uri").and_then(JsonValue::as_str),
            td.get("text").and_then(JsonValue::as_str),
        ) else {
            return Ok(());
        };

        if uri_to_path(uri).is_some_and(|p| is_config_file_path(&p)) {
            return Ok(());
        }

        self.open_documents.insert(uri.to_string());
        self.workspace.add_source_file(uri, text);
        self.publish_diagnostics(uri, writer)
    }

    fn on_did_change<W: Write>(&mut self, params: &JsonValue, writer: &mut W) -> io::Result<()> {
        let Some(uri) = params
            .get("textDocument")
            .and_then(|td| td.get("uri"))
            .and_then(JsonValue::as_str)
        else {
            return Ok(());
        };
        if uri_to_path(uri).is_some_and(|p| is_config_file_path(&p)) {
            return Ok(());
        }
        let Some(changes) = params.get("contentChanges").and_then(JsonValue::as_array) else {
            return Ok(());
        };
        let Some(latest_text) = changes
            .last()
            .and_then(|c| c.get("text"))
            .and_then(JsonValue::as_str)
        else {
            return Ok(());
        };

        self.open_documents.insert(uri.to_string());
        self.workspace.add_source_file(uri, latest_text);
        self.publish_diagnostics(uri, writer)
    }

    fn on_did_save<W: Write>(&mut self, params: &JsonValue, writer: &mut W) -> io::Result<()> {
        let Some(uri) = params
            .get("textDocument")
            .and_then(|td| td.get("uri"))
            .and_then(JsonValue::as_str)
        else {
            return Ok(());
        };

        if let Some(path) = uri_to_path(uri)
            && is_config_file_path(&path)
        {
            if is_editorconfig_path(&path) {
                if let Some(dir) = path.parent() {
                    self.config_cache.invalidate_dir(dir);
                } else {
                    self.config_cache.clear();
                }
            } else {
                self.config_cache.clear();
            }
            return self.republish_open_diagnostics(writer);
        }

        if let Some(text) = params.get("text").and_then(JsonValue::as_str) {
            self.workspace.add_source_file(uri, text);
        } else if self.workspace.source_text(uri).is_none()
            && let Some(path) = uri_to_path(uri)
            && let Ok(text) = fs::read_to_string(&path)
        {
            self.workspace.add_source_file(uri, text);
        }

        self.publish_diagnostics(uri, writer)
    }

    fn on_did_close<W: Write>(&mut self, params: &JsonValue, writer: &mut W) -> io::Result<()> {
        let Some(uri) = params
            .get("textDocument")
            .and_then(|td| td.get("uri"))
            .and_then(JsonValue::as_str)
        else {
            return Ok(());
        };

        if uri_to_path(uri).is_some_and(|p| is_config_file_path(&p)) {
            self.open_documents.remove(uri);
            return Ok(());
        }

        self.open_documents.remove(uri);
        if let Some(path) = uri_to_path(uri)
            && let Ok(disk_text) = fs::read_to_string(&path)
        {
            self.workspace.add_source_file(uri, disk_text);
        } else {
            self.workspace.remove_source_file(uri);
        }

        send_notification(
            writer,
            "textDocument/publishDiagnostics",
            JsonValue::object([
                ("uri", JsonValue::from(uri)),
                ("diagnostics", JsonValue::Array(Vec::new())),
            ]),
        )
    }

    fn republish_open_diagnostics<W: Write>(&self, writer: &mut W) -> io::Result<()> {
        let mut uris: Vec<&str> = self.open_documents.iter().map(String::as_str).collect();
        uris.sort_unstable();
        for open_uri in uris {
            if uri_to_path(open_uri).is_some_and(|p| is_config_file_path(&p)) {
                continue;
            }
            self.publish_diagnostics(open_uri, writer)?;
        }
        Ok(())
    }

    fn resolve_options_for_uri(&self, uri: &str) -> FormatOptions {
        match uri_to_path(uri) {
            Some(path) => {
                let mut options = self.config_cache.resolve_options(&path, &DiskConfigFs);
                // Only the branches of `#if` that are active in the owning project's default
                // configuration are formatted, like `dotnet format` and the IDE.
                options.preprocessor_symbols = Some(project_preprocessor_symbols(&path));
                options
            }
            None => FormatOptions {
                preprocessor_symbols: Some(Vec::new()),
                ..FormatOptions::default()
            },
        }
    }

    fn publish_diagnostics<W: Write>(&self, uri: &str, writer: &mut W) -> io::Result<()> {
        let diagnostics = self.collect_diagnostics(uri);
        send_notification(
            writer,
            "textDocument/publishDiagnostics",
            JsonValue::object([
                ("uri", JsonValue::from(uri)),
                ("diagnostics", JsonValue::Array(diagnostics)),
            ]),
        )
    }

    fn collect_diagnostics(&self, uri: &str) -> Vec<JsonValue> {
        let Some(source) = self.workspace.source_text(uri) else {
            return Vec::new();
        };
        let line_index = self
            .workspace
            .line_index(uri)
            .cloned()
            .unwrap_or_else(|| LineIndex::new(source));

        let mut diags = Vec::new();

        // 1. Syntax diagnostics (`csfmt-syntax`).
        let parsed = parse(source);
        for err in parsed.errors() {
            diags.push(JsonValue::object([
                (
                    "range",
                    text_range_to_lsp_range(source, &line_index, err.range),
                ),
                ("severity", JsonValue::from(SEVERITY_ERROR)),
                ("source", JsonValue::from("csfmt-syntax")),
                ("message", JsonValue::from(err.message.as_str())),
            ]));
        }

        // 2. Lint & `.editorconfig` naming diagnostics (`csfmt-lint`, including `IDE1006`).
        let options = self.resolve_options_for_uri(uri);
        for lint in lint_str_with_options(source, &self.lint_config, &options) {
            diags.push(lint_diagnostic_to_json(source, &line_index, &lint));
        }

        // 3. Confident unused `using` directives (`csfmt-sema`, `CS8019`).
        for unused in self.workspace.unused_usings(uri) {
            if !unused.confident {
                continue;
            }
            diags.push(unused_using_diagnostic_to_json(source, &line_index, &unused));
        }

        diags
    }

    // =========================================================================
    // Formatting & IDE intelligence handlers
    // =========================================================================

    /// `textDocument/formatting` and, with `range`, `textDocument/rangeFormatting`.
    ///
    /// Returns minimal edits (one per changed whitespace run where possible) so the editor
    /// keeps cursors, selections, folds and breakpoints. For a range, the whole document is
    /// formatted (so indentation is computed with full context) and only the edits that
    /// touch the range are returned.
    fn on_formatting(
        &self,
        params: &JsonValue,
        range: Option<LspRange>,
    ) -> Result<JsonValue, (i32, String)> {
        let uri = extract_text_document_uri(params)?;

        let owned_fallback;
        let source = if let Some(src) = self.workspace.source_text(uri) {
            src
        } else if let Some(path) = uri_to_path(uri)
            && let Ok(text) = fs::read_to_string(&path)
        {
            owned_fallback = text;
            owned_fallback.as_str()
        } else {
            return Ok(JsonValue::Array(Vec::new()));
        };

        let options = self.resolve_options_for_uri(uri);

        let result = format_str(source, &options);
        if !result.changed {
            return Ok(JsonValue::Array(Vec::new()));
        }

        let line_index = self
            .workspace
            .line_index(uri)
            .cloned()
            .unwrap_or_else(|| LineIndex::new(source));

        let selected = range.map(|r| {
            let start = lsp_position_to_byte_offset_clamped(
                source,
                &line_index,
                r.start.line,
                r.start.character,
            );
            let end =
                lsp_position_to_byte_offset_clamped(source, &line_index, r.end.line, r.end.character);
            (start.min(end), start.max(end))
        });

        let edits = result
            .edits
            .iter()
            .filter(|edit| match selected {
                Some((start, end)) => edit.range.start <= end && edit.range.end >= start,
                None => true,
            })
            .map(|edit| {
                let (start_line, start_char) =
                    byte_offset_to_lsp_position(source, &line_index, edit.range.start);
                let (end_line, end_char) =
                    byte_offset_to_lsp_position(source, &line_index, edit.range.end);
                JsonValue::object([
                    (
                        "range",
                        JsonValue::object([
                            ("start", lsp_position_json(start_line, start_char)),
                            ("end", lsp_position_json(end_line, end_char)),
                        ]),
                    ),
                    ("newText", JsonValue::from(edit.replacement.as_str())),
                ])
            })
            .collect();

        Ok(JsonValue::Array(edits))
    }

    fn on_code_action(&self, params: &JsonValue) -> Result<JsonValue, (i32, String)> {
        let (uri, range) = extract_text_document_range(params)?;

        let Some(source) = self.workspace.source_text(uri) else {
            return Ok(JsonValue::Array(Vec::new()));
        };
        let line_index = self
            .workspace
            .line_index(uri)
            .cloned()
            .unwrap_or_else(|| LineIndex::new(source));

        let start_offset = lsp_position_to_byte_offset_clamped(
            source,
            &line_index,
            range.start.line,
            range.start.character,
        );
        let end_offset = lsp_position_to_byte_offset_clamped(
            source,
            &line_index,
            range.end.line,
            range.end.character,
        );
        let req_range = TextRange::new(
            start_offset.min(end_offset),
            start_offset.max(end_offset),
        );

        let only_filters: Option<Vec<&str>> = params
            .get("context")
            .and_then(|ctx| ctx.get("only"))
            .and_then(JsonValue::as_array)
            .map(|arr| arr.iter().filter_map(JsonValue::as_str).collect());

        let mut actions = Vec::new();

        // 1. Lint quick-fixes overlapping `params.range` (e.g. CSL004, CSL006, CSL009, CSL013).
        if code_action_kind_allowed(only_filters.as_deref(), CODE_ACTION_QUICKFIX) {
            let options = self.resolve_options_for_uri(uri);
            for lint in lint_str_with_options(source, &self.lint_config, &options) {
                let Some(ref fix) = lint.fix else {
                    continue;
                };
                if !(ranges_overlap(req_range, lint.range)
                    || ranges_overlap(req_range, fix.range))
                {
                    continue;
                }
                if fix.range.start > fix.range.end
                    || fix.range.end > source.len()
                    || !source.is_char_boundary(fix.range.start)
                    || !source.is_char_boundary(fix.range.end)
                {
                    continue;
                }

                let text_edit = JsonValue::object([
                    (
                        "range",
                        text_range_to_lsp_range(source, &line_index, fix.range),
                    ),
                    ("newText", JsonValue::from(fix.replacement.as_str())),
                ]);
                let diag_json = lint_diagnostic_to_json(source, &line_index, &lint);

                actions.push(JsonValue::object([
                    ("title", JsonValue::from(fix.description.as_str())),
                    ("kind", JsonValue::from(CODE_ACTION_QUICKFIX)),
                    ("diagnostics", JsonValue::Array(vec![diag_json])),
                    (
                        "edit",
                        JsonValue::object([(
                            "changes",
                            JsonValue::object([(uri, JsonValue::Array(vec![text_edit]))]),
                        )]),
                    ),
                ]));
            }
        }

        // 2. Remove confident unused `using` directives (`CS8019`) via `WorkspaceIndex::remove_unused_usings`.
        let confident_unused: Vec<UnusedUsing> = self
            .workspace
            .unused_usings(uri)
            .into_iter()
            .filter(|u| u.confident)
            .collect();

        if !confident_unused.is_empty()
            && let Some((updated_source, removed_count)) = self.workspace.remove_unused_usings(uri)
            && removed_count > 0
            && updated_source != source
        {
            let organize_allowed = code_action_kind_allowed(
                only_filters.as_deref(),
                CODE_ACTION_SOURCE_ORGANIZE_IMPORTS,
            );
            let quickfix_allowed = code_action_kind_allowed(
                only_filters.as_deref(),
                CODE_ACTION_QUICKFIX,
            );
            let overlaps_unused = confident_unused
                .iter()
                .any(|u| ranges_overlap(req_range, u.range));

            let action_kind = if organize_allowed {
                Some(CODE_ACTION_SOURCE_ORGANIZE_IMPORTS)
            } else if quickfix_allowed && overlaps_unused {
                Some(CODE_ACTION_QUICKFIX)
            } else {
                None
            };

            if let Some(kind) = action_kind {
                let (doc_end_line, doc_end_char) =
                    byte_offset_to_lsp_position(source, &line_index, source.len());
                let full_doc_edit = JsonValue::object([
                    (
                        "range",
                        JsonValue::object([
                            ("start", lsp_position_json(0, 0)),
                            ("end", lsp_position_json(doc_end_line, doc_end_char)),
                        ]),
                    ),
                    ("newText", JsonValue::from(updated_source)),
                ]);
                let unused_diags: Vec<JsonValue> = confident_unused
                    .iter()
                    .map(|u| unused_using_diagnostic_to_json(source, &line_index, u))
                    .collect();

                actions.push(JsonValue::object([
                    ("title", JsonValue::from("Remove unused usings")),
                    ("kind", JsonValue::from(kind)),
                    ("diagnostics", JsonValue::Array(unused_diags)),
                    (
                        "edit",
                        JsonValue::object([(
                            "changes",
                            JsonValue::object([(uri, JsonValue::Array(vec![full_doc_edit]))]),
                        )]),
                    ),
                ]));
            }
        }

        Ok(JsonValue::Array(actions))
    }

    fn on_definition(&self, params: &JsonValue) -> Result<JsonValue, (i32, String)> {
        let (uri, line, character) = extract_text_document_position(params)?;
        let Some(byte_offset) = self.position_to_offset(uri, line, character) else {
            return Ok(JsonValue::Null);
        };

        let Some(location) = self.workspace.goto_definition(uri, byte_offset) else {
            return Ok(JsonValue::Null);
        };

        Ok(self.location_to_json(&location))
    }

    fn on_references(&self, params: &JsonValue) -> Result<JsonValue, (i32, String)> {
        let (uri, line, character) = extract_text_document_position(params)?;
        let Some(byte_offset) = self.position_to_offset(uri, line, character) else {
            return Ok(JsonValue::Array(Vec::new()));
        };

        let include_declaration = params
            .get("context")
            .and_then(|c| c.get("includeDeclaration"))
            .and_then(JsonValue::as_bool)
            .unwrap_or(true);

        let def_loc = if !include_declaration {
            self.workspace.goto_definition(uri, byte_offset)
        } else {
            None
        };

        let locations: Vec<JsonValue> = self
            .workspace
            .find_references(uri, byte_offset)
            .into_iter()
            .filter(|loc| {
                def_loc
                    .as_ref()
                    .is_none_or(|def| !(def.uri == loc.uri && def.range == loc.range))
            })
            .map(|loc| self.location_to_json(&loc))
            .collect();

        Ok(JsonValue::Array(locations))
    }

    fn on_hover(&self, params: &JsonValue) -> Result<JsonValue, (i32, String)> {
        let (uri, line, character) = extract_text_document_position(params)?;
        let Some(byte_offset) = self.position_to_offset(uri, line, character) else {
            return Ok(JsonValue::Null);
        };

        let Some(hover) = self.workspace.hover(uri, byte_offset) else {
            return Ok(JsonValue::Null);
        };

        let Some(source) = self.workspace.source_text(uri) else {
            return Ok(JsonValue::Null);
        };
        let line_index = self
            .workspace
            .line_index(uri)
            .cloned()
            .unwrap_or_else(|| LineIndex::new(source));

        Ok(JsonValue::object([
            (
                "contents",
                JsonValue::object([
                    ("kind", JsonValue::from("markdown")),
                    ("value", JsonValue::from(hover.contents)),
                ]),
            ),
            (
                "range",
                text_range_to_lsp_range(source, &line_index, hover.range),
            ),
        ]))
    }

    fn on_document_symbol(&self, params: &JsonValue) -> Result<JsonValue, (i32, String)> {
        let uri = extract_text_document_uri(params)?;
        let Some(source) = self.workspace.source_text(uri) else {
            return Ok(JsonValue::Array(Vec::new()));
        };
        let line_index = self
            .workspace
            .line_index(uri)
            .cloned()
            .unwrap_or_else(|| LineIndex::new(source));

        let symbols: Vec<JsonValue> = self
            .workspace
            .document_symbols(uri)
            .into_iter()
            .filter(|sym| !matches!(sym.kind, SymbolKind::Parameter | SymbolKind::LocalVariable))
            .map(|sym| {
                // LSP invariant: `selectionRange` must be contained within `range`.
                let full_range = TextRange::new(
                    sym.range.start.min(sym.selection_range.start),
                    sym.range.end.max(sym.selection_range.end),
                );
                JsonValue::object([
                    ("name", JsonValue::from(sym.name)),
                    ("detail", JsonValue::from(sym.signature_preview)),
                    ("kind", JsonValue::from(lsp_symbol_kind(sym.kind))),
                    (
                        "range",
                        text_range_to_lsp_range(source, &line_index, full_range),
                    ),
                    (
                        "selectionRange",
                        text_range_to_lsp_range(source, &line_index, sym.selection_range),
                    ),
                ])
            })
            .collect();

        Ok(JsonValue::Array(symbols))
    }

    // =========================================================================
    // Coordinate conversion helpers
    // =========================================================================

    fn position_to_offset(&self, uri: &str, line: usize, character: usize) -> Option<usize> {
        let source = self.workspace.source_text(uri)?;
        let line_index = self.workspace.line_index(uri)?;
        lsp_position_to_byte_offset(source, line_index, line, character)
    }

    fn location_to_json(&self, loc: &Location) -> JsonValue {
        let range_json = if let (Some(src), Some(li)) = (
            self.workspace.source_text(&loc.uri),
            self.workspace.line_index(&loc.uri),
        ) {
            text_range_to_lsp_range(src, li, loc.range)
        } else {
            let zero_line = loc.line.saturating_sub(1);
            let zero_col = loc.column.saturating_sub(1);
            JsonValue::object([
                ("start", lsp_position_json(zero_line, zero_col)),
                ("end", lsp_position_json(zero_line, zero_col)),
            ])
        };

        JsonValue::object([("uri", JsonValue::from(loc.uri.as_str())), ("range", range_json)])
    }
}

// =============================================================================
// JSON-RPC / LSP utility helpers
// =============================================================================

fn send_result<W: Write>(writer: &mut W, id: &JsonValue, result: JsonValue) -> io::Result<()> {
    let response = JsonValue::object([
        ("jsonrpc", JsonValue::from("2.0")),
        ("id", id.clone()),
        ("result", result),
    ]);
    write_message(writer, &response)
}

/// Preprocessor symbols of the nearest `.csproj` above `path` (none outside a project).
fn project_preprocessor_symbols(path: &Path) -> Vec<String> {
    let mut dir = path.parent();
    while let Some(current) = dir {
        if let Ok(entries) = fs::read_dir(current) {
            let mut projects: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("csproj"))
                })
                .collect();
            projects.sort();
            if let Some(project) = projects.first() {
                return fs::read_to_string(project)
                    .ok()
                    .and_then(|content| parse_csproj(project, &content).ok())
                    .map(|info| info.preprocessor_symbols)
                    .unwrap_or_default();
            }
        }
        dir = current.parent();
    }
    Vec::new()
}

fn send_error<W: Write>(
    writer: &mut W,
    id: &JsonValue,
    code: i32,
    message: &str,
) -> io::Result<()> {
    let response = JsonValue::object([
        ("jsonrpc", JsonValue::from("2.0")),
        ("id", id.clone()),
        (
            "error",
            JsonValue::object([
                ("code", JsonValue::from(code)),
                ("message", JsonValue::from(message)),
            ]),
        ),
    ]);
    write_message(writer, &response)
}

fn send_notification<W: Write>(
    writer: &mut W,
    method: &str,
    params: JsonValue,
) -> io::Result<()> {
    let notification = JsonValue::object([
        ("jsonrpc", JsonValue::from("2.0")),
        ("method", JsonValue::from(method)),
        ("params", params),
    ]);
    write_message(writer, &notification)
}

fn extract_text_document_uri(params: &JsonValue) -> Result<&str, (i32, String)> {
    params
        .get("textDocument")
        .and_then(|td| td.get("uri"))
        .and_then(JsonValue::as_str)
        .ok_or_else(|| {
            (
                ERR_INVALID_PARAMS,
                "missing required parameter 'textDocument.uri'".to_string(),
            )
        })
}

#[derive(Debug, Clone, Copy)]
struct LspPosition {
    line: usize,
    character: usize,
}

#[derive(Debug, Clone, Copy)]
struct LspRange {
    start: LspPosition,
    end: LspPosition,
}

fn extract_text_document_position(
    params: &JsonValue,
) -> Result<(&str, usize, usize), (i32, String)> {
    let uri = extract_text_document_uri(params)?;
    let pos = extract_position_field(params, "position")?;
    Ok((uri, pos.line, pos.character))
}

fn extract_text_document_range(params: &JsonValue) -> Result<(&str, LspRange), (i32, String)> {
    let uri = extract_text_document_uri(params)?;
    let range = params.get("range").ok_or_else(|| {
        (
            ERR_INVALID_PARAMS,
            "missing required parameter 'range'".to_string(),
        )
    })?;
    let start = extract_position_field(range, "start")?;
    let end = extract_position_field(range, "end")?;
    Ok((uri, LspRange { start, end }))
}

fn extract_position_field(
    parent: &JsonValue,
    field: &str,
) -> Result<LspPosition, (i32, String)> {
    let pos = parent.get(field).ok_or_else(|| {
        (
            ERR_INVALID_PARAMS,
            format!("missing required parameter '{field}'"),
        )
    })?;
    let line = pos.get("line").and_then(JsonValue::as_usize).ok_or_else(|| {
        (
            ERR_INVALID_PARAMS,
            format!("missing or invalid '{field}.line'"),
        )
    })?;
    let character = pos
        .get("character")
        .and_then(JsonValue::as_usize)
        .ok_or_else(|| {
            (
                ERR_INVALID_PARAMS,
                format!("missing or invalid '{field}.character'"),
            )
        })?;
    Ok(LspPosition { line, character })
}

fn is_editorconfig_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case(".editorconfig"))
}

fn is_config_file_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| {
            name.eq_ignore_ascii_case(".editorconfig")
                || name.eq_ignore_ascii_case(".globalconfig")
        })
}

fn code_action_kind_allowed(only: Option<&[&str]>, kind: &str) -> bool {
    let Some(filters) = only else {
        return true;
    };
    if filters.is_empty() {
        return true;
    }
    filters.iter().any(|filter| {
        *filter == kind
            || (kind.starts_with(filter) && kind.as_bytes().get(filter.len()) == Some(&b'.'))
    })
}

fn ranges_overlap(a: TextRange, b: TextRange) -> bool {
    if a.is_empty() {
        b.start <= a.start && a.start <= b.end
    } else if b.is_empty() {
        a.start <= b.start && b.start <= a.end
    } else {
        a.start < b.end && b.start < a.end
    }
}

fn lint_diagnostic_to_json(
    source: &str,
    line_index: &LineIndex,
    lint: &LintDiagnostic,
) -> JsonValue {
    let severity = match lint.severity {
        LintSeverity::Error => SEVERITY_ERROR,
        LintSeverity::Warning => SEVERITY_WARNING,
        LintSeverity::Info => SEVERITY_INFO,
    };
    JsonValue::object([
        (
            "range",
            text_range_to_lsp_range(source, line_index, lint.range),
        ),
        ("severity", JsonValue::from(severity)),
        ("code", JsonValue::from(lint.rule_id)),
        ("source", JsonValue::from("csfmt-lint")),
        ("message", JsonValue::from(lint.message.as_str())),
    ])
}

fn unused_using_diagnostic_to_json(
    source: &str,
    line_index: &LineIndex,
    unused: &UnusedUsing,
) -> JsonValue {
    JsonValue::object([
        (
            "range",
            text_range_to_lsp_range(source, line_index, unused.range),
        ),
        ("severity", JsonValue::from(SEVERITY_HINT)),
        ("code", JsonValue::from("CS8019")),
        ("source", JsonValue::from("csfmt-sema")),
        (
            "message",
            JsonValue::from(format!(
                "Unnecessary using directive '{}'.",
                unused.namespace
            )),
        ),
        (
            "tags",
            JsonValue::Array(vec![JsonValue::from(DIAGNOSTIC_TAG_UNNECESSARY)]),
        ),
    ])
}

/// Maps `csfmt_sema::SymbolKind` to standard LSP 3.17 numeric `SymbolKind` values.
fn lsp_symbol_kind(kind: SymbolKind) -> i32 {
    match kind {
        SymbolKind::Namespace => 3,
        SymbolKind::Class | SymbolKind::Record | SymbolKind::Delegate => 5,
        SymbolKind::Method => 6,
        SymbolKind::Property => 7,
        SymbolKind::Field => 8,
        SymbolKind::Constructor => 9,
        SymbolKind::Enum => 10,
        SymbolKind::Interface => 11,
        SymbolKind::LocalFunction => 12,
        SymbolKind::Parameter | SymbolKind::LocalVariable => 13,
        SymbolKind::EnumMember => 22,
        SymbolKind::Struct => 23,
        SymbolKind::Event => 24,
    }
}

fn lsp_position_json(line: usize, character: usize) -> JsonValue {
    JsonValue::object([
        ("line", JsonValue::from(line)),
        ("character", JsonValue::from(character)),
    ])
}

/// Converts a UTF-8 byte offset to a 0-indexed LSP `(line, utf16_character)` position.
pub(crate) fn byte_offset_to_lsp_position(
    source: &str,
    line_index: &LineIndex,
    byte_offset: usize,
) -> (usize, usize) {
    let mut clamped = byte_offset.min(source.len());
    while clamped > 0 && !source.is_char_boundary(clamped) {
        clamped -= 1;
    }
    let lc = line_index.line_col(clamped);
    let line_start = line_index.line_starts()[lc.line];
    let utf16_col = source[line_start..clamped].encode_utf16().count();
    (lc.line, utf16_col)
}

/// Converts a 0-indexed LSP `(line, utf16_character)` position to a UTF-8 byte offset.
pub(crate) fn lsp_position_to_byte_offset(
    source: &str,
    line_index: &LineIndex,
    line: usize,
    character: usize,
) -> Option<usize> {
    let range = line_index.line_range(line)?;
    let raw_line = &source[range.start..range.end];
    let content = raw_line
        .strip_suffix("\r\n")
        .or_else(|| raw_line.strip_suffix('\n'))
        .or_else(|| raw_line.strip_suffix('\r'))
        .unwrap_or(raw_line);

    let mut utf16_seen = 0;
    for (byte_idx, ch) in content.char_indices() {
        if utf16_seen >= character {
            return Some(range.start + byte_idx);
        }
        utf16_seen += ch.len_utf16();
    }
    Some(range.start + content.len())
}

fn lsp_position_to_byte_offset_clamped(
    source: &str,
    line_index: &LineIndex,
    line: usize,
    character: usize,
) -> usize {
    lsp_position_to_byte_offset(source, line_index, line, character).unwrap_or(source.len())
}

fn text_range_to_lsp_range(source: &str, line_index: &LineIndex, range: TextRange) -> JsonValue {
    let (start_line, start_char) = byte_offset_to_lsp_position(source, line_index, range.start);
    let (end_line, end_char) = byte_offset_to_lsp_position(source, line_index, range.end);
    JsonValue::object([
        ("start", lsp_position_json(start_line, start_char)),
        ("end", lsp_position_json(end_line, end_char)),
    ])
}
