# Benchmarks y Verificación Diferencial — `csfmt`

> **Entorno medido:** Apple Silicon (`osx-arm64`), `rustc 1.95.0` (`--release`), `.NET SDK 10.0.401` (runtime `10.0.12`), 0 dependencias externas en Rust (`std` puro, `unsafe_code = "forbid"`).  
> **Tamaño del binario `--release` (`csfmt` con los 8 crates):** **2.3 MiB**.

---

## 1. Prueba de fuego contra 6 repositorios C# reales y reconocidos (3,698 archivos · 24.45 MB)

Ejecutado con [`scripts/diff_oracle.py`](../scripts/diff_oracle.py) comparando `csfmt whitespace --folder` contra `dotnet format whitespace --folder` de `.NET SDK 10.0.401` (el modo más rápido de Microsoft, sin MSBuild):

### 1.1. Parseo CST lossless C# 1–14 (`csfmt parse-check`)

| Repositorio | Archivos `.cs` | Volumen | Lossless | Errores sintácticos | Tiempo | Throughput |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| **Dapper** | 165 | 1.27 MB | **165/165 (100 %)** | **0** | 22.78 ms | 55.54 MB/s |
| **Serilog** | 823 | 3.10 MB | **823/823 (100 %)** | **0** | 39.90 ms | 77.80 MB/s |
| **Newtonsoft.Json** | 951 | 7.30 MB | **951/951 (100 %)** | **0** | 67.75 ms | **107.72 MB/s** |
| **Polly** | 803 | 4.53 MB | **803/803 (100 %)** | **0** | 65.22 ms | 69.50 MB/s |
| **FluentValidation** | 219 | 1.14 MB | **219/219 (100 %)** | **0** | 18.55 ms | 61.46 MB/s |
| **Humanizer** *(C# 14 `extension`)* | 737 | 7.11 MB | **737/737 (100 %)** | **0** | 76.18 ms | **93.31 MB/s** |
| **TOTAL** | **3,698** | **24.45 MB** | **3,698/3,698 (100 %)** | **0 (0.00 %)** | **290.38 ms** | **~84.2 MB/s** |

### 1.2. Paridad diferencial y velocidad: `csfmt whitespace` vs `dotnet format whitespace`

Tras eliminar el cuello de botella $O(N^2)$ en `CstIndex` (el archivo de 792 KB `LocaleOrdinalizerMatrixData.cs` de Humanizer pasó de **3,753 ms → 92 ms**, **40.8× más rápido**):

| Repositorio | Archivos idénticos (byte-a-byte) | Líneas idénticas | `csfmt` tiempo | `dotnet format` tiempo | Speedup | Idempotente |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| **Polly** | **798 / 803 (99.4 %)** | **99.99 %** | **87.4 ms** | 2,376.8 ms | **27.2x** | **Sí** |
| **Humanizer** *(C# 14)* | **727 / 737 (98.6 %)** | **99.78 %** | **183.4 ms** | 4,264.8 ms | **23.2x** | **Sí** |
| **Newtonsoft.Json** | **925 / 951 (97.3 %)** | **99.82 %** | **163.4 ms** | 2,962.9 ms | **18.1x** | **Sí** |
| **Serilog** | **794 / 823 (96.5 %)** | **99.74 %** | **85.1 ms** | 2,226.9 ms | **26.2x** | **Sí** |
| **Dapper** | **137 / 165 (83.0 %)** | **99.30 %** | **67.1 ms** | 1,772.5 ms | **26.4x** | **Sí** |
| **FluentValidation*** | *1 tab intacto (127/219 vs repo)* | — | **35.8 ms** | 1,499.0 ms | **41.9x** | **Sí** |
| **TOTAL (6 repos)** | **3,381 / 3,479 (97.2 %)** *(5 repos espacios)* | **99.81 %** | **622.2 ms** | **15,102.9 ms** | **24.3x** | **100 % Sí** |

> **Notas técnicas:**
> - **FluentValidation:** su `.editorconfig` define `indent_style = tab`, `tab_width = 2`, `indent_size = tab`. `csfmt` respeta 1 tab por nivel (igual que los archivos reales del repo), mientras `dotnet format` en macOS emite 2 tabs por un bug conocido de Roslyn al combinar `indent_size = tab` con `tab_width = 2`.
> - **Dapper:** 52 de los 72 hunks restantes son `eol_crlf_vs_lf` causados por Roslyn en macOS convirtiendo `\r\n` → `\n` antes de comentarios XML cuando `end_of_line` está sin definir; `csfmt` preserva fielmente los finales de línea originales.
> - **Memoria pico RSS (medida con `/usr/bin/time -l`):** `csfmt` consume entre **2.3x y 12.2x menos RAM** que `dotnet format` (p. ej. Serilog: **36.5 MiB vs 444.0 MiB**).

---

## 2. Auto-descubrimiento de `.dll` (SDK `.NET 10` + `obj/project.assets.json`)

Ejecutado **sin ningún flag `--ref-dir`**:

```text
$ csfmt check-sema --check fixtures/csharp_corpus/Corpus.csproj
Workspace: 10 file(s), 167 assembly(ies), 300 symbol(s), 3981 DLL type(s), 708 extension method(s) (47.5 ms)
Unused usings: 0 total (0 confident, 0 unverified)
```

Y sobre los 172 ensamblados del runtime `.NET 10.0.12` (`System.Private.CoreLib.dll`, `System.Linq.dll`, etc.): **172/172 DLLs parseadas sin errores** (**13,342 tipos**, **1,045 extension methods**) en **55.7 ms**.
