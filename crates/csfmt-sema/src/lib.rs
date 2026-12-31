//! Lightweight C# semantic analysis & symbol index (Block 4b).
//!
//! Combines lossless CSTs from workspace `.cs` source files (`csfmt-syntax`) with
//! ECMA-335 `.dll` assembly metadata (`csfmt-metadata`) to power:
//! - Workspace symbol indexing (`WorkspaceIndex`)
//! - Smart unused `using` detection (including `.cs` and `.dll` extension methods)
//! - Basic type inference & `var` analysis
//! - IDE / LSP queries (`document_symbols`, `goto_definition`, `find_references`, `hover`, `stats`)

pub mod ide;
pub mod index;
pub mod types;
pub mod usings;

pub use ide::{HoverInfo, Location, WorkspaceStats};
pub use index::{
    ExtensionMethodInfo, IndexedType, Symbol, SymbolKind, TypeSource, UsingDirectiveInfo,
    UsingKind, WorkspaceIndex,
};
pub use types::VarTypeHint;
pub use usings::UnusedUsing;

#[cfg(test)]
mod tests {
    use csfmt_metadata::{AssemblyMetadata, AssemblyVersion, FieldInfo, MethodInfo, TypeInfo};

    use super::*;

    fn offset_of(src: &str, needle: &str) -> usize {
        src.find(needle)
            .unwrap_or_else(|| panic!("needle {needle:?} not found in source"))
    }

    fn nth_offset_of(src: &str, needle: &str, n: usize) -> usize {
        let mut start = 0;
        for idx in 0..=n {
            let rel = src[start..]
                .find(needle)
                .unwrap_or_else(|| panic!("occurrence #{idx} of {needle:?} not found"));
            if idx == n {
                return start + rel;
            }
            start += rel + needle.len();
        }
        unreachable!()
    }

    fn build_synthetic_metadata() -> AssemblyMetadata {
        AssemblyMetadata {
            name: "Synthetic.Linq".to_string(),
            version: AssemblyVersion::new(1, 0, 0, 0),
            runtime_version: "v4.0.30319".to_string(),
            assembly_refs: Vec::new(),
            types: vec![
                TypeInfo {
                    namespace: "System.Linq".to_string(),
                    name: "Enumerable".to_string(),
                    full_name: "System.Linq.Enumerable".to_string(),
                    generic_arity: 0,
                    is_public: true,
                    is_interface: false,
                    is_value_type: false,
                    is_static: true,
                    is_nested: false,
                    methods: vec![
                        MethodInfo {
                            name: "Where".to_string(),
                            is_public: true,
                            is_static: true,
                            is_extension: true,
                            parameter_count: 0,
                        },
                        MethodInfo {
                            name: "Select".to_string(),
                            is_public: true,
                            is_static: true,
                            is_extension: true,
                            parameter_count: 0,
                        },
                        MethodInfo {
                            name: "Range".to_string(),
                            is_public: true,
                            is_static: true,
                            is_extension: false,
                            parameter_count: 0,
                        },
                    ],
                    fields: Vec::new(),
                    interfaces: Vec::new(),
                },
                TypeInfo {
                    namespace: "System".to_string(),
                    name: "ObsoleteAttribute".to_string(),
                    full_name: "System.ObsoleteAttribute".to_string(),
                    generic_arity: 0,
                    is_public: true,
                    is_interface: false,
                    is_value_type: false,
                    is_static: false,
                    is_nested: false,
                    methods: Vec::new(),
                    fields: Vec::new(),
                    interfaces: Vec::new(),
                },
                TypeInfo {
                    namespace: "System".to_string(),
                    name: "Math".to_string(),
                    full_name: "System.Math".to_string(),
                    generic_arity: 0,
                    is_public: true,
                    is_interface: false,
                    is_value_type: false,
                    is_static: true,
                    is_nested: false,
                    methods: vec![MethodInfo {
                        name: "Sqrt".to_string(),
                        is_public: true,
                        is_static: true,
                        is_extension: false,
                        parameter_count: 0,
                    }],
                    fields: vec![FieldInfo {
                        name: "PI".to_string(),
                        is_public: true,
                        is_static: true,
                    }],
                    interfaces: Vec::new(),
                },
            ],
            namespaces: vec!["System".to_string(), "System.Linq".to_string()],
            extension_methods: vec![
                (
                    "System.Linq".to_string(),
                    "Enumerable".to_string(),
                    "Where".to_string(),
                ),
                (
                    "System.Linq".to_string(),
                    "Enumerable".to_string(),
                    "Select".to_string(),
                ),
            ],
        }
    }

    #[test]
    fn extracts_namespaces_usings_symbols_and_extension_methods() {
        let mut idx = WorkspaceIndex::new();
        let src = r#"global using System;
using static System.Math;
using MyList = System.Collections.Generic.List<int>;

namespace Demo.Core;

public interface IEntity
{
    int Id { get; }
}

public record User(int Id, string Name) : IEntity;

public struct Point
{
    public int X;
    public int Y;
}

public enum Status
{
    Active,
    Disabled
}

public delegate void NotifyHandler(string message);

public static class StringExtensions
{
    public static string Shout(this string input)
    {
        var upper = input;
        return upper;
    }
}
"#;
        idx.add_source_file("file:///Demo.cs", src);

        assert_eq!(idx.file_namespaces("file:///Demo.cs"), &["Demo.Core"]);
        let usings = idx.file_usings("file:///Demo.cs");
        assert_eq!(usings.len(), 3);
        assert!(usings[0].is_global);
        assert_eq!(usings[0].target, "System");
        assert_eq!(usings[1].kind, UsingKind::Static);
        assert_eq!(usings[1].target, "System.Math");
        assert_eq!(
            usings[2].kind,
            UsingKind::Alias {
                alias: "MyList".to_string()
            }
        );

        let symbols = idx.document_symbols("file:///Demo.cs");
        assert!(symbols
            .iter()
            .any(|s| s.name == "IEntity" && s.kind == SymbolKind::Interface));
        assert!(symbols
            .iter()
            .any(|s| s.name == "User" && s.kind == SymbolKind::Record));
        assert!(symbols
            .iter()
            .any(|s| s.name == "Point" && s.kind == SymbolKind::Struct));
        assert!(symbols
            .iter()
            .any(|s| s.name == "Status" && s.kind == SymbolKind::Enum));
        assert!(symbols
            .iter()
            .any(|s| s.name == "Active" && s.kind == SymbolKind::EnumMember));
        assert!(symbols
            .iter()
            .any(|s| s.name == "NotifyHandler" && s.kind == SymbolKind::Delegate));

        let shout = symbols
            .iter()
            .find(|s| s.name == "Shout")
            .expect("Shout method");
        assert_eq!(shout.kind, SymbolKind::Method);
        assert!(shout.is_static);
        assert!(shout.is_extension);
        assert_eq!(shout.qualified_name, "Demo.Core.StringExtensions.Shout");

        let exts = idx.extension_methods_in_namespace("Demo.Core");
        assert_eq!(exts.len(), 1);
        assert_eq!(exts[0].method_name, "Shout");
        assert_eq!(exts[0].declaring_type, "StringExtensions");

        // Block-scoped nested namespaces
        idx.add_source_file(
            "file:///Nested.cs",
            "namespace Outer { namespace Inner { public class Widget {} } }",
        );
        assert_eq!(idx.file_namespaces("file:///Nested.cs"), &["Outer", "Outer.Inner"]);
        let widget = idx
            .find_symbols_by_name("Widget")
            .into_iter()
            .next()
            .expect("Widget");
        assert_eq!(widget.namespace, "Outer.Inner");
        assert_eq!(widget.qualified_name, "Outer.Inner.Widget");

        // Incremental update (LSP didChange) & removal
        idx.add_source_file(
            "file:///Nested.cs",
            "namespace Outer.Inner; public class Gadget {}",
        );
        assert!(idx.find_symbols_by_name("Widget").is_empty());
        assert_eq!(idx.find_symbols_by_name("Gadget").len(), 1);

        assert!(idx.remove_source_file("file:///Nested.cs"));
        assert!(idx.find_symbols_by_name("Gadget").is_empty());
    }

    #[test]
    fn unused_usings_handles_workspace_types_attributes_extensions_static_aliases_and_unknown() {
        let mut idx = WorkspaceIndex::new();
        idx.add_assembly(build_synthetic_metadata());

        idx.add_source_file(
            "file:///Models.cs",
            r#"namespace App.Models;
public class Order {}
public class UnusedModel {}
"#,
        );
        idx.add_source_file(
            "file:///UnusedNs.cs",
            r#"namespace App.Dead;
public class Ghost {}
"#,
        );
        idx.add_source_file(
            "file:///Extensions.cs",
            r#"namespace App.Extensions;
public static class OrderExt
{
    public static string Describe(this App.Models.Order o) => "order";
}
"#,
        );
        idx.add_source_file(
            "file:///Helpers.cs",
            r#"namespace App.Helpers;
public static class Util
{
    public static int Magic() => 7;
}
"#,
        );

        idx.add_source_file(
            "file:///Consumer.cs",
            r#"using System;
using System.Linq;
using App.Models;
using App.Dead;
using App.Extensions;
using static System.Math;
using static App.Helpers.Util;
using UsedAlias = App.Models.Order;
using DeadAlias = App.Dead.Ghost;
using Acme.Unknown.Package;

namespace App.Consumer;

[Obsolete]
public class Runner
{
    public double Run(int[] nums)
    {
        var o = new UsedAlias();
        var desc = o.Describe();
        var filtered = nums.Where(x => x > 0);
        return Sqrt(PI);
    }
}
"#,
        );

        let unused = idx.unused_usings("file:///Consumer.cs");
        let names: Vec<(&str, bool)> = unused
            .iter()
            .map(|u| (u.namespace.as_str(), u.confident))
            .collect();

        // Used:
        // - System: [Obsolete] -> System.ObsoleteAttribute
        // - System.Linq: .Where(...) extension method from Synthetic.Linq
        // - App.Models: not referenced directly? Wait: `UsedAlias` is an alias, `Order` itself isn't named!
        //   So `using App.Models;` IS genuinely unused (`confident = true`)!
        // - App.Dead: unused (`confident = true`)
        // - App.Extensions: `.Describe()` extension method -> USED!
        // - using static System.Math: `Sqrt` and `PI` -> USED!
        // - using static App.Helpers.Util: `Magic` not called -> UNUSED (`confident = true`)!
        // - UsedAlias: USED!
        // - DeadAlias: UNUSED (`confident = true`)!
        // - Acme.Unknown.Package: UNUSED (`confident = false`)!
        assert!(names.contains(&("App.Dead", true)), "got: {names:?}");
        assert!(names.contains(&("App.Models", true)), "got: {names:?}");
        assert!(names.contains(&("App.Helpers.Util", true)), "got: {names:?}");
        assert!(names.contains(&("App.Dead.Ghost", true)), "got: {names:?}");
        assert!(
            names.contains(&("Acme.Unknown.Package", false)),
            "got: {names:?}"
        );

        assert!(!names.iter().any(|(ns, _)| *ns == "System"), "System should be used via [Obsolete]: {names:?}");
        assert!(!names.iter().any(|(ns, _)| *ns == "System.Linq"), "System.Linq should be used via .Where(): {names:?}");
        assert!(!names.iter().any(|(ns, _)| *ns == "App.Extensions"), "App.Extensions should be used via .Describe(): {names:?}");
        assert!(!names.iter().any(|(ns, _)| *ns == "System.Math"), "System.Math should be used via Sqrt/PI: {names:?}");
    }

    #[test]
    fn var_type_inference_covers_apparent_and_cross_file_method_return_types() {
        let mut idx = WorkspaceIndex::new();
        idx.add_source_file(
            "file:///Models.cs",
            r#"namespace App.Models;
public class User
{
    public string Name { get; set; }
}
"#,
        );
        idx.add_source_file(
            "file:///Repo.cs",
            r#"using App.Models;
namespace App.Data;
public class UserRepository
{
    public User GetUser(int id) => new User();
    public Task<User> GetUserAsync(int id) => Task.FromResult(new User());
}
"#,
        );
        idx.add_source_file(
            "file:///Service.cs",
            r#"using App.Models;
using App.Data;

namespace App.Services;

public class UserService
{
    public async Task Demo(object obj)
    {
        var repo = new UserRepository();
        var list = new List<User>();
        var casted = (User)obj;
        var asUser = obj as User;
        var s = "hello";
        var ch = 'a';
        var flag = true;
        var count = 123;
        var big = 123L;
        var dbl = 1.5;
        var flt = 1.5f;
        var dec = 1.5m;
        var def = default(User);
        var ty = typeof(User);
        var nm = nameof(User);
        var user = repo.GetUser(1);
        var userName = user.Name;
        var awaited = await repo.GetUserAsync(2);
    }
}
"#,
        );

        let hints = idx.var_type_hints("file:///Service.cs");
        let by_var = |name: &str| {
            hints
                .iter()
                .find(|h| h.variable_name == name)
                .unwrap_or_else(|| panic!("missing VarTypeHint for {name}; got {hints:?}"))
        };

        assert_eq!(by_var("repo").inferred_type, "UserRepository");
        assert!(by_var("repo").is_apparent);

        assert_eq!(by_var("list").inferred_type, "List<User>");
        assert!(by_var("list").is_apparent);

        assert_eq!(by_var("casted").inferred_type, "User");
        assert!(by_var("casted").is_apparent);

        assert_eq!(by_var("asUser").inferred_type, "User");
        assert!(by_var("asUser").is_apparent);

        assert_eq!(by_var("s").inferred_type, "string");
        assert!(by_var("s").is_apparent);

        assert_eq!(by_var("ch").inferred_type, "char");
        assert!(by_var("ch").is_apparent);

        assert_eq!(by_var("flag").inferred_type, "bool");
        assert!(by_var("flag").is_apparent);

        assert_eq!(by_var("count").inferred_type, "int");
        assert!(by_var("count").is_apparent);

        assert_eq!(by_var("big").inferred_type, "long");
        assert!(by_var("big").is_apparent);

        assert_eq!(by_var("dbl").inferred_type, "double");
        assert!(by_var("dbl").is_apparent);

        assert_eq!(by_var("flt").inferred_type, "float");
        assert!(by_var("flt").is_apparent);

        assert_eq!(by_var("dec").inferred_type, "decimal");
        assert!(by_var("dec").is_apparent);

        assert_eq!(by_var("def").inferred_type, "User");
        assert!(by_var("def").is_apparent);

        assert_eq!(by_var("ty").inferred_type, "Type");
        assert!(by_var("ty").is_apparent);

        assert_eq!(by_var("nm").inferred_type, "string");
        assert!(by_var("nm").is_apparent);

        // Indirect / semantic inference (is_apparent = false)
        assert_eq!(by_var("user").inferred_type, "User");
        assert!(!by_var("user").is_apparent);

        assert_eq!(by_var("userName").inferred_type, "string");
        assert!(!by_var("userName").is_apparent);

        assert_eq!(by_var("awaited").inferred_type, "User");
        assert!(!by_var("awaited").is_apparent);
    }

    #[test]
    fn ide_goto_definition_find_references_and_hover_across_multiple_files() {
        let mut idx = WorkspaceIndex::new();
        idx.add_assembly(build_synthetic_metadata());

        let models_src = r#"namespace App.Models;

public class User
{
    public string Name { get; set; }
}
"#;
        let repo_src = r#"using App.Models;

namespace App.Data;

public class UserRepository
{
    private readonly User _defaultUser = new User();

    public User GetUser(int id)
    {
        return _defaultUser;
    }
}
"#;
        let app_src = r#"using System.Linq;
using App.Models;
using App.Data;

namespace App;

public class Program
{
    public string Run(int userId)
    {
        var repo = new UserRepository();
        var user = repo.GetUser(userId);
        var nums = Enumerable.Range(0, 5).Where(n => n > 1);
        return user.Name;
    }

    public int Other()
    {
        var user = 42;
        return user;
    }
}
"#;

        idx.add_source_file("file:///Models.cs", models_src);
        idx.add_source_file("file:///Repo.cs", repo_src);
        idx.add_source_file("file:///Program.cs", app_src);

        // 1. Cross-file goto_definition: `UserRepository` in Program.cs -> Repo.cs
        let repo_ctor_offset = offset_of(app_src, "UserRepository()");
        let def = idx
            .goto_definition("file:///Program.cs", repo_ctor_offset)
            .expect("UserRepository definition");
        assert_eq!(def.uri, "file:///Repo.cs");
        assert_eq!(def.line, 5);

        // 2. Cross-file goto_definition: `repo.GetUser(userId)` -> `GetUser` in Repo.cs
        let get_user_call = offset_of(app_src, "GetUser(userId)");
        let def = idx
            .goto_definition("file:///Program.cs", get_user_call)
            .expect("GetUser definition");
        assert_eq!(def.uri, "file:///Repo.cs");
        assert_eq!(def.line, 9);

        // 3. Cross-file goto_definition via inferred `var`: `user.Name` -> `Name` in Models.cs
        let user_name_off = offset_of(app_src, "Name;");
        let def = idx
            .goto_definition("file:///Program.cs", user_name_off)
            .expect("User.Name definition");
        assert_eq!(def.uri, "file:///Models.cs");
        assert_eq!(def.line, 5);

        // 4. Local parameter goto_definition: `userId` in `GetUser(userId)` -> parameter `int userId`
        let param_use = nth_offset_of(app_src, "userId", 1);
        let def = idx
            .goto_definition("file:///Program.cs", param_use)
            .expect("userId param definition");
        assert_eq!(def.uri, "file:///Program.cs");
        assert_eq!(def.line, 9);

        // 5. Same-class field goto_definition: `_defaultUser` in Repo.cs
        let field_use = nth_offset_of(repo_src, "_defaultUser", 1);
        let def = idx
            .goto_definition("file:///Repo.cs", field_use)
            .expect("_defaultUser field definition");
        assert_eq!(def.uri, "file:///Repo.cs");
        assert_eq!(def.line, 7);

        // 6. Local variable find_references: `user` in `Run` does NOT include `user` in `Other`!
        let run_user_decl = offset_of(app_src, "user = repo");
        let refs = idx.find_references("file:///Program.cs", run_user_decl);
        assert_eq!(refs.len(), 2, "expected decl + return user.Name: {refs:?}");
        assert!(refs.iter().all(|r| r.uri == "file:///Program.cs" && r.line <= 15));

        // 7. Cross-file find_references for `GetUser`
        let get_user_refs = idx.find_references("file:///Repo.cs", offset_of(repo_src, "GetUser"));
        assert_eq!(get_user_refs.len(), 2, "got: {get_user_refs:?}");
        assert!(get_user_refs.iter().any(|r| r.uri == "file:///Repo.cs"));
        assert!(get_user_refs.iter().any(|r| r.uri == "file:///Program.cs"));

        // 8. Cross-file find_references for `User` class
        let user_type_refs = idx.find_references("file:///Models.cs", offset_of(models_src, "User"));
        assert!(
            user_type_refs.len() >= 4,
            "expected User in Models.cs + Repo.cs (field, new, return): {user_type_refs:?}"
        );

        // 9. Hover on `var` local variable shows inferred type `User`
        let hover_user = idx
            .hover("file:///Program.cs", offset_of(app_src, "user.Name"))
            .expect("hover on user");
        assert!(
            hover_user.contents.contains("User") && hover_user.contents.contains("user"),
            "unexpected hover: {}",
            hover_user.contents
        );

        // 10. Hover on `var` keyword itself
        let var_user_kw = offset_of(app_src, "var user = repo");
        let hover_var = idx
            .hover("file:///Program.cs", var_user_kw)
            .expect("hover on var keyword");
        assert!(
            hover_var.contents.contains("User"),
            "unexpected var hover: {}",
            hover_var.contents
        );

        // 11. Hover on `.dll` type `Enumerable`, static method `Range`, and extension method `Where`
        let hover_enum = idx
            .hover("file:///Program.cs", offset_of(app_src, "Enumerable"))
            .expect("hover on Enumerable");
        assert!(hover_enum.contents.contains("System.Linq.Enumerable"));
        assert!(hover_enum.contents.contains("Synthetic.Linq"));

        let hover_range = idx
            .hover("file:///Program.cs", offset_of(app_src, "Range"))
            .expect("hover on Range");
        assert!(hover_range.contents.contains("System.Linq.Enumerable.Range"));

        let hover_where = idx
            .hover("file:///Program.cs", offset_of(app_src, "Where"))
            .expect("hover on Where");
        assert!(hover_where.contents.contains("(extension)"));
        assert!(hover_where.contents.contains("System.Linq.Enumerable.Where"));

        // 12. Workspace stats
        let stats = idx.stats();
        assert_eq!(stats.file_count, 3);
        assert_eq!(stats.assembly_count, 1);
        assert_eq!(stats.dll_type_count, 3);
        assert_eq!(stats.extension_method_count, 2);
        assert!(stats.symbol_count >= 10);
    }

    #[test]
    fn real_dotnet_system_linq_dll_integration_unused_usings_and_hover() {
        let mut roots = Vec::new();
        if let Ok(r) = std::env::var("DOTNET_ROOT") {
            roots.push(std::path::PathBuf::from(r));
        }
        if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
            roots.push(std::path::PathBuf::from(home).join(".dotnet"));
        }
        roots.push(std::path::PathBuf::from("/usr/local/share/dotnet"));
        roots.push(std::path::PathBuf::from("/usr/share/dotnet"));
        let dll_path = roots.into_iter().find_map(|root| {
            let shared = root.join("shared").join("Microsoft.NETCore.App");
            let mut versions: Vec<_> = std::fs::read_dir(&shared)
                .ok()?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_dir())
                .collect();
            versions.sort();
            versions
                .into_iter()
                .rev()
                .map(|v| v.join("System.Linq.dll"))
                .find(|p| p.exists())
        });
        let Some(dll_path) = dll_path else {
            return;
        };

        let mut idx = WorkspaceIndex::new();
        idx.add_dll_file(&dll_path)
            .expect("load real .NET System.Linq.dll");

        assert!(idx.is_namespace_indexed("System.Linq"));
        let linq_exts = idx.extension_methods_in_namespace("System.Linq");
        assert!(
            linq_exts.iter().any(|e| e.method_name == "Where"),
            "expected Enumerable.Where in System.Linq.dll"
        );
        assert!(
            linq_exts.iter().any(|e| e.method_name == "Select"),
            "expected Enumerable.Select in System.Linq.dll"
        );

        // Case 1: `using System.Linq;` IS USED via `.Where(...)`
        let used_src = r#"using System.Linq;

namespace Demo;

public class QueryRunner
{
    public object Filter(int[] items)
    {
        return items.Where(x => x > 0).Select(x => x * 2);
    }
}
"#;
        idx.add_source_file("file:///UsedLinq.cs", used_src);
        let unused_when_used = idx.unused_usings("file:///UsedLinq.cs");
        assert!(
            unused_when_used.is_empty(),
            "expected `using System.Linq;` to be marked USED, got: {unused_when_used:?}"
        );

        // Hover on `.Where` resolves to real ECMA-335 `System.Linq.Enumerable.Where`
        let hover_where = idx
            .hover("file:///UsedLinq.cs", offset_of(used_src, "Where"))
            .expect("hover on real System.Linq Where");
        assert!(hover_where.contents.contains("System.Linq.Enumerable.Where"));
        assert!(hover_where.contents.contains("(extension)"));
        assert!(hover_where.contents.contains("System.Linq"));

        // Case 2: `using System.Linq;` is NOT used -> flagged with `confident = true`
        let unused_src = r#"using System.Linq;
using NonExistent.ThirdParty;

namespace Demo;

public class PlainMath
{
    public int Add(int a, int b) => a + b;
}
"#;
        idx.add_source_file("file:///UnusedLinq.cs", unused_src);
        let unused = idx.unused_usings("file:///UnusedLinq.cs");
        assert_eq!(unused.len(), 2, "got: {unused:?}");

        let linq_diag = unused
            .iter()
            .find(|u| u.namespace == "System.Linq")
            .expect("System.Linq should be flagged as unused");
        assert!(linq_diag.confident);
        assert_eq!(linq_diag.line, 1);

        let unknown_diag = unused
            .iter()
            .find(|u| u.namespace == "NonExistent.ThirdParty")
            .expect("NonExistent.ThirdParty should be flagged as unused");
        assert!(!unknown_diag.confident);
        assert_eq!(unknown_diag.line, 2);

        let stats = idx.stats();
        assert_eq!(stats.assembly_count, 1);
        assert!(stats.dll_type_count > 0);
        assert!(stats.extension_method_count > 20);
    }

    #[test]
    fn unused_usings_handles_global_usings_duplicates_generics_base_lists_and_linq_queries() {
        let mut idx = WorkspaceIndex::new();
        idx.add_assembly(build_synthetic_metadata());

        idx.add_source_file(
            "file:///TypesA.cs",
            "namespace Ns.A; public interface IBase {} public class Item {}",
        );
        idx.add_source_file(
            "file:///TypesB.cs",
            "namespace Ns.B; public class UnusedType {}",
        );
        idx.add_source_file(
            "file:///TypesC.cs",
            "namespace Ns.C; public class Shadowed {}",
        );
        idx.add_source_file(
            "file:///GlobalUsings.cs",
            r#"global using Ns.A;
global using Ns.B;
"#,
        );
        idx.add_source_file(
            "file:///Worker.cs",
            r#"using System.Linq;
using System.Linq;
using Ns.C;

namespace App;

public class Shadowed {}

public class Worker : IBase
{
    public object Query(Item[] items)
    {
        return from i in items where i != null select i;
    }
}
"#,
        );

        // `global using Ns.A;` is used in Worker.cs (`IBase`, `Item`); `global using Ns.B;` is unused everywhere.
        let global_unused = idx.unused_usings("file:///GlobalUsings.cs");
        assert_eq!(global_unused.len(), 1, "got: {global_unused:?}");
        assert_eq!(global_unused[0].namespace, "Ns.B");
        assert!(global_unused[0].confident);

        // In Worker.cs:
        // - First `using System.Linq;` is USED via LINQ query expression (`from ... where ... select ...`)
        // - Second `using System.Linq;` is a duplicate -> flagged unused (`confident = true`)
        // - `using Ns.C;` is NOT used even though Worker.cs declares its own `class Shadowed {}`!
        let worker_unused = idx.unused_usings("file:///Worker.cs");
        assert_eq!(worker_unused.len(), 2, "got: {worker_unused:?}");
        assert!(worker_unused
            .iter()
            .any(|u| u.namespace == "System.Linq" && u.line == 2 && u.confident));
        assert!(worker_unused
            .iter()
            .any(|u| u.namespace == "Ns.C" && u.line == 3 && u.confident));
    }

    #[test]
    fn var_inference_covers_using_var_for_loop_arrays_unary_hex_chained_and_extensions() {
        let mut idx = WorkspaceIndex::new();
        idx.add_source_file(
            "file:///Ext.cs",
            r#"namespace App.Ext;
public static class StrExt
{
    public static string Shout(this string s) => s;
}
"#,
        );
        idx.add_source_file(
            "file:///Domain.cs",
            r#"namespace App.Domain;
public class Config
{
    public static Config Load() => new Config();
    public string Env { get; set; }
}
"#,
        );
        idx.add_source_file(
            "file:///Use.cs",
            r#"using App.Ext;
using App.Domain;

namespace App;

public class Runner
{
    private int Compute() => 1;

    public void Go(bool flag)
    {
        using var cfg = Config.Load();
        var env = Config.Load().Env;
        var loud = "hi".Shout();
        var comp = Compute();
        var neg = -42;
        var negF = -3.14f;
        var notFlag = !flag;
        var hex = 0xFF;
        var hexLong = 0xFFL;
        var unsignedLong = 10UL;
        var arr = new int[5];
        var impArr = new[] { "a", "b" };
        int LocalHelper() => 99;
        var localRes = LocalHelper();
        for (var i = 0; i < 10; i++) {}
    }
}
"#,
        );

        let hints = idx.var_type_hints("file:///Use.cs");
        let get = |name: &str| {
            hints
                .iter()
                .find(|h| h.variable_name == name)
                .unwrap_or_else(|| panic!("missing hint for {name}; got {hints:?}"))
        };

        assert_eq!(get("cfg").inferred_type, "Config");
        assert!(!get("cfg").is_apparent);

        assert_eq!(get("env").inferred_type, "string");
        assert!(!get("env").is_apparent);

        assert_eq!(get("loud").inferred_type, "string");
        assert!(!get("loud").is_apparent);

        assert_eq!(get("comp").inferred_type, "int");
        assert!(!get("comp").is_apparent);

        assert_eq!(get("neg").inferred_type, "int");
        assert!(get("neg").is_apparent);

        assert_eq!(get("negF").inferred_type, "float");
        assert!(get("negF").is_apparent);

        assert_eq!(get("notFlag").inferred_type, "bool");
        assert!(get("notFlag").is_apparent);

        assert_eq!(get("hex").inferred_type, "int");
        assert_eq!(get("hexLong").inferred_type, "long");
        assert_eq!(get("unsignedLong").inferred_type, "ulong");

        assert_eq!(get("arr").inferred_type, "int[]");
        assert!(get("arr").is_apparent);

        assert_eq!(get("impArr").inferred_type, "string[]");
        assert!(!get("impArr").is_apparent);

        assert_eq!(get("localRes").inferred_type, "int");
        assert!(!get("localRes").is_apparent);

        assert_eq!(get("i").inferred_type, "int");
        assert!(get("i").is_apparent);
    }

    #[test]
    fn ide_handles_var_goto_def_workspace_extensions_aliases_enums_and_malformed_input() {
        let mut idx = WorkspaceIndex::new();
        idx.add_assembly(build_synthetic_metadata());

        let ext_src = r#"namespace App.Ext;
public static class StrExt
{
    public static string Shout(this string s) => s;
}
"#;
        let types_src = r#"namespace App.Types;
public enum Color { Red, Blue }
public class Widget {}
"#;
        let main_src = r#"using App.Ext;
using App.Types;
using static System.Math;
using W = App.Types.Widget;

namespace App;

public class MainApp
{
    public void Run()
    {
        var w = new W();
        var s = "ok".Shout();
        var c = Color.Red;
        var q = new App.Types.Widget();
        var r = Sqrt(PI);
    }
}
"#;

        idx.add_source_file("file:///Ext.cs", ext_src);
        idx.add_source_file("file:///Types.cs", types_src);
        idx.add_source_file("file:///Main.cs", main_src);

        // 1. goto_definition on `var` keyword jumps to inferred workspace type (`Widget`)
        let var_q = offset_of(main_src, "var q =");
        let def = idx
            .goto_definition("file:///Main.cs", var_q)
            .expect("var -> Widget");
        assert_eq!(def.uri, "file:///Types.cs");
        assert_eq!(def.line, 3);

        // 2. goto_definition & hover on workspace extension method `.Shout()`
        let shout_call = offset_of(main_src, "Shout()");
        let def = idx
            .goto_definition("file:///Main.cs", shout_call)
            .expect("Shout definition");
        assert_eq!(def.uri, "file:///Ext.cs");
        assert_eq!(def.line, 4);

        let hover_shout = idx
            .hover("file:///Main.cs", shout_call)
            .expect("hover on Shout");
        assert!(hover_shout.contents.contains("extension method"));

        let shout_refs = idx.find_references("file:///Ext.cs", offset_of(ext_src, "Shout"));
        assert_eq!(shout_refs.len(), 2, "got: {shout_refs:?}");

        // 3. goto_definition on alias usage `new W()` -> `Widget`
        let alias_use = offset_of(main_src, "W()");
        let def = idx
            .goto_definition("file:///Main.cs", alias_use)
            .expect("W alias -> Widget");
        assert_eq!(def.uri, "file:///Types.cs");
        assert_eq!(def.line, 3);

        // 4. goto_definition & find_references on enum member `Color.Red`
        let red_use = offset_of(main_src, "Red;");
        let def = idx
            .goto_definition("file:///Main.cs", red_use)
            .expect("Color.Red definition");
        assert_eq!(def.uri, "file:///Types.cs");
        assert_eq!(def.line, 2);

        let red_refs = idx.find_references("file:///Main.cs", red_use);
        assert_eq!(red_refs.len(), 2, "got: {red_refs:?}");

        // 5. Hover on `using static System.Math` members `Sqrt` and `PI`
        let hover_sqrt = idx
            .hover("file:///Main.cs", offset_of(main_src, "Sqrt"))
            .expect("hover on Sqrt");
        assert!(hover_sqrt.contents.contains("System.Math.Sqrt"));

        let hover_pi = idx
            .hover("file:///Main.cs", offset_of(main_src, "PI"))
            .expect("hover on PI");
        assert!(hover_pi.contents.contains("System.Math.PI"));

        // 6. End-of-token cursor position works ergonomically
        let end_of_shout = shout_call + "Shout".len();
        assert!(idx.goto_definition("file:///Main.cs", end_of_shout).is_some());

        // 7. Malformed & empty files never panic
        idx.add_source_file("file:///Broken.cs", "using ; namespace { class {{{ var = ;");
        idx.add_source_file("file:///Empty.cs", "");
        let _ = idx.document_symbols("file:///Broken.cs");
        let _ = idx.unused_usings("file:///Broken.cs");
        let _ = idx.var_type_hints("file:///Broken.cs");
        let _ = idx.goto_definition("file:///Broken.cs", 10);
        let _ = idx.find_references("file:///Broken.cs", 10);
        let _ = idx.hover("file:///Broken.cs", 10);
        assert!(idx.document_symbols("file:///Empty.cs").is_empty());
        assert!(idx.unused_usings("file:///Empty.cs").is_empty());
        assert!(idx.var_type_hints("file:///Empty.cs").is_empty());
    }

    #[test]
    fn remove_unused_usings_preserves_headers_cref_ifdef_and_unverified_namespaces() {
        let mut idx = WorkspaceIndex::new();
        idx.add_source_file(
            "file:///Alpha.cs",
            "namespace App.Alpha;\npublic class AlphaType {}\n",
        );
        idx.add_source_file(
            "file:///Beta.cs",
            "namespace App.Beta;\npublic class BetaType {}\n",
        );
        idx.add_source_file(
            "file:///Gamma.cs",
            "namespace App.Gamma;\npublic class GammaType {}\n",
        );
        idx.add_source_file(
            "file:///Delta.cs",
            "namespace App.Delta;\npublic class DeltaType {}\n",
        );

        let src = r#"// Copyright header
using App.Alpha;
using App.Beta;
using App.Gamma;
using Some.Unknown.Package;
#if NET8_0
using App.Delta;
#endif

namespace App;

/// <summary>Uses <see cref="BetaType"/> in XML docs.</summary>
public class Consumer
{
    public AlphaType? Value { get; set; }
}
"#;
        idx.add_source_file("file:///Consumer.cs", src);

        // Gamma is confident unused; Beta is used via XML cref; Delta is inside #if;
        // Some.Unknown.Package is unindexed (confident == false) so must NOT be deleted.
        let (updated, removed) = idx
            .remove_unused_usings("file:///Consumer.cs")
            .expect("indexed file");
        assert_eq!(removed, 1, "expected only App.Gamma removed; got:\n{updated}");
        assert!(updated.contains("// Copyright header"));
        assert!(updated.contains("using App.Alpha;"));
        assert!(updated.contains("using App.Beta;"));
        assert!(!updated.contains("using App.Gamma;"));
        assert!(updated.contains("using Some.Unknown.Package;"));
        assert!(updated.contains("using App.Delta;"));

        // Idempotent on second pass
        idx.add_source_file("file:///Consumer.cs", updated.clone());
        let (second, removed2) = idx
            .remove_unused_usings("file:///Consumer.cs")
            .expect("indexed file");
        assert_eq!(removed2, 0);
        assert_eq!(second, updated);
    }

    #[test]
    fn partial_classes_and_enhanced_var_inference_work_across_files() {
        let mut idx = WorkspaceIndex::new();
        idx.add_source_file(
            "file:///Order.Part1.cs",
            r#"namespace Shop;

public partial class OrderService
{
    public string FormatCode(int id) => $"ORD-{id}";
}
"#,
        );
        let part2 = r#"namespace Shop;

public partial class OrderService
{
    public void Process(int a, int b)
    {
        var code = FormatCode(a);
        var interpolated = $"items={a + b}";
        var same = a == b;
        var sum = a + b;
        var emptyArr = Array.Empty<string>();
        var emptySeq = Enumerable.Empty<int>();
        var task = Task.FromResult(42);
    }
}
"#;
        idx.add_source_file("file:///Order.Part2.cs", part2);

        // Cross-file goto_definition inside partial class
        let def = idx
            .goto_definition("file:///Order.Part2.cs", offset_of(part2, "FormatCode(a)"))
            .expect("FormatCode in Part1");
        assert_eq!(def.uri, "file:///Order.Part1.cs");

        let hints = idx.var_type_hints("file:///Order.Part2.cs");
        let get = |name: &str| {
            hints
                .iter()
                .find(|h| h.variable_name == name)
                .unwrap_or_else(|| panic!("missing hint for {name}; got {hints:?}"))
        };
        assert_eq!(get("code").inferred_type, "string");
        assert_eq!(get("interpolated").inferred_type, "string");
        assert_eq!(get("same").inferred_type, "bool");
        assert_eq!(get("sum").inferred_type, "int");
        assert_eq!(get("emptyArr").inferred_type, "string[]");
        assert_eq!(get("emptySeq").inferred_type, "IEnumerable<int>");
        assert_eq!(get("task").inferred_type, "Task<int>");
    }
}
