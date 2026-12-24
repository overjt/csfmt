// Dumps, for every C# code-style analyzer dotnet format can run, each diagnostic id with its
// category, default severity, enabled-by-default flag, whether a code fix exists, and the
// .editorconfig options mapped to it (IDEDiagnosticIdToOptionMappingHelper) with the default
// notification severity of each. Usage: dotnet run -- <dotnet-format dir>
using System.Collections;
using System.Reflection;
using System.Runtime.Loader;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.Diagnostics;

const BindingFlags All = BindingFlags.Instance | BindingFlags.Static | BindingFlags.Public | BindingFlags.NonPublic;
var dir = args[0];
AssemblyLoadContext.Default.Resolving += (ctx, name) =>
{
    var p = Path.Combine(dir, name.Name + ".dll");
    return File.Exists(p) ? ctx.LoadFromAssemblyPath(p) : null;
};
object Get(object o, string name)
{
    for (var t = o.GetType(); t != null; t = t.BaseType)
    {
        var p = t.GetProperties(All | BindingFlags.DeclaredOnly).FirstOrDefault(x => x.Name == name && x.GetIndexParameters().Length == 0);
        if (p != null) return p.GetValue(o);
        var f = t.GetFields(All | BindingFlags.DeclaredOnly).FirstOrDefault(x => x.Name == name); if (f != null) return f.GetValue(o);
    }
    return null;
}
Type[] Types(Assembly a) { try { return a.GetTypes(); } catch (ReflectionTypeLoadException e) { return e.Types.Where(t => t != null).ToArray(); } }

var asms = new[] { "Microsoft.CodeAnalysis.CSharp.Features", "Microsoft.CodeAnalysis.Features" }
    .Select(n => AssemblyLoadContext.Default.LoadFromAssemblyPath(Path.Combine(dir, n + ".dll"))).ToList();
var diags = new SortedDictionary<string, (string cat, string sev, bool on, string analyzer)>();
foreach (var a in asms)
foreach (var t in Types(a))
{
    if (t.IsAbstract || !typeof(DiagnosticAnalyzer).IsAssignableFrom(t)) continue;
    var attr = t.GetCustomAttribute<DiagnosticAnalyzerAttribute>();
    if (attr == null || !attr.Languages.Contains(LanguageNames.CSharp)) continue;
    DiagnosticAnalyzer inst;
    try { inst = (DiagnosticAnalyzer)Activator.CreateInstance(t, nonPublic: true); } catch { continue; }
    foreach (var d in inst.SupportedDiagnostics)
        if (!diags.ContainsKey(d.Id))
            diags[d.Id] = (d.Category, d.DefaultSeverity.ToString(), d.IsEnabledByDefault, t.Name);
}
// Code fixes: ExportCodeFixProvider(C#) types and their FixableDiagnosticIds.
var fixable = new HashSet<string>();
foreach (var a in asms)
foreach (var t in Types(a))
{
    if (t.IsAbstract || t.BaseType == null) continue;
    var exp = t.GetCustomAttributes().FirstOrDefault(x => x.GetType().Name == "ExportCodeFixProviderAttribute");
    if (exp == null) continue;
    var langs = (string[])Get(exp, "Languages");
    if (langs == null || !langs.Contains(LanguageNames.CSharp)) continue;
    try
    {
        var inst = Activator.CreateInstance(t, nonPublic: true);
        foreach (var id in (IEnumerable<string>)Get(inst, "FixableDiagnosticIds")) fixable.Add(id);
    }
    catch { }
}
var helper = Types(asms[1]).Concat(asms.SelectMany(Types)).First(t => t.Name == "IDEDiagnosticIdToOptionMappingHelper");
var tryGet = helper.GetMethods(All).First(m => m.Name == "TryGetMappedOptions");
foreach (var (id, d) in diags)
{
    var opts = new List<string>();
    var callArgs = new object[] { id, LanguageNames.CSharp, null };
    if ((bool)tryGet.Invoke(null, callArgs) && callArgs[2] is IEnumerable set)
        foreach (var o in set)
        {
            var def = Get(o, "Definition");
            var name = (string)Get(def, "ConfigName");
            var dv = Get(def, "DefaultValue");
            var note = dv == null ? null : Get(dv, "Notification");
            var sev = note == null ? "-" : Get(note, "Severity")?.ToString();
            opts.Add($"{name}={sev}");
        }
    opts.Sort();
    Console.WriteLine($"{id}\t{d.cat}\t{d.sev}\t{(d.on ? "on" : "off")}\t{(fixable.Contains(id) ? "fix" : "nofix")}\t{string.Join(",", opts)}\t{d.analyzer}");
}
