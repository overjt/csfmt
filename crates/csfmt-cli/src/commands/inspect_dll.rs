//! `csfmt inspect-dll` subcommand implementation (Block 4a ECMA-335 inspector).

use std::process::ExitCode;

use csfmt_metadata::{AssemblyMetadata, TypeInfo};

use crate::args::InspectDllArgs;

pub fn run(args: InspectDllArgs) -> ExitCode {
    let meta = match AssemblyMetadata::from_file(&args.dll_path) {
        Ok(m) => m,
        Err(err) => {
            eprintln!("error: failed to inspect {}: {err}", args.dll_path.display());
            return ExitCode::from(1);
        }
    };

    println!("Assembly:          {}", meta.name);
    println!("Version:           {}", meta.version);
    println!("Runtime:           {}", meta.runtime_version);
    println!("References:        {}", meta.assembly_refs.len());
    println!("Namespaces:        {}", meta.namespaces.len());
    println!("Types:             {}", meta.types.len());
    println!("Extension methods: {}", meta.extension_methods.len());

    if !meta.assembly_refs.is_empty() && !args.extensions_only && args.namespace.is_none() {
        println!("\nAssembly References:");
        for aref in &meta.assembly_refs {
            println!("  - {} ({})", aref.name, aref.version);
        }
    }

    if args.extensions_only {
        println!("\nExtension Methods:");
        let mut count = 0usize;
        if let Some(ns) = &args.namespace {
            for (ty, method) in meta.extension_methods_in_namespace(ns) {
                println!("  {ns}.{ty}.{method}");
                count += 1;
            }
        } else {
            for (ns, ty, method) in &meta.extension_methods {
                if ns.is_empty() {
                    println!("  {ty}.{method}");
                } else {
                    println!("  {ns}.{ty}.{method}");
                }
                count += 1;
            }
        }
        if count == 0 {
            println!("  (none)");
        }
        return ExitCode::SUCCESS;
    }

    if let Some(ns) = &args.namespace {
        let types = meta.types_in_namespace(ns);
        println!("\nTypes in `{ns}` ({}):", types.len());
        if types.is_empty() {
            println!("  (none)");
        } else {
            for ty in &types {
                println!("  {}", format_type_summary(ty));
            }
        }

        let exts = meta.extension_methods_in_namespace(ns);
        if !exts.is_empty() {
            println!("\nExtension Methods in `{ns}` ({}):", exts.len());
            for (ty, method) in exts {
                println!("  {ty}.{method}");
            }
        }
    } else if !meta.namespaces.is_empty() {
        println!("\nNamespaces:");
        for ns in &meta.namespaces {
            let ty_count = meta.types_in_namespace(ns).len();
            let ext_count = meta.extension_methods_in_namespace(ns).len();
            if ext_count > 0 {
                println!("  {ns} ({ty_count} types, {ext_count} extensions)");
            } else {
                println!("  {ns} ({ty_count} types)");
            }
        }
    }

    ExitCode::SUCCESS
}

fn format_type_summary(ty: &TypeInfo) -> String {
    let vis = if ty.is_public { "public" } else { "internal" };
    let kind = if ty.is_interface {
        "interface"
    } else if ty.is_value_type {
        "struct"
    } else if ty.is_static {
        "static class"
    } else {
        "class"
    };
    let arity = if ty.generic_arity > 0 {
        format!("`{}", ty.generic_arity)
    } else {
        String::new()
    };
    format!(
        "{vis} {kind} {}{arity} ({} methods, {} fields)",
        ty.name,
        ty.methods.len(),
        ty.fields.len()
    )
}
