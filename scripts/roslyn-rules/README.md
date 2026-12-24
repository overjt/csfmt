# roslyn-rules

Regenerates `crates/csfmt-config/src/roslyn_rules.rs`: Roslyn's C# code-style rules, read from
the dotnet-format assemblies of an installed .NET SDK.

```sh
cd scripts/roslyn-rules
dotnet run -- ~/.dotnet/sdk/<version>/DotnetTools/dotnet-format > out.tsv
python3 gen_rust.py out.tsv <version> > ../../crates/csfmt-config/src/roslyn_rules.rs
```

Pass `-p:DotnetFormatDir=<dir>` to `dotnet run` when the SDK is not in `~/.dotnet`.
