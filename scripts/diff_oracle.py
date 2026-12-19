#!/usr/bin/env python3
"""Differential oracle comparing `csfmt whitespace` against `dotnet format whitespace --folder`
across real-world open-source C# repositories.
"""

import collections
import difflib
import os
import re
import shutil
import subprocess
import sys
import time

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CSFMT_BIN = os.environ.get("CSFMT_BIN", os.path.join(REPO_ROOT, "target", "release", "csfmt"))
REPOS_ROOT = os.environ.get("CSFMT_REPOS_ROOT", "/tmp/csfmt_real_repos")
ORACLE_TMP = os.environ.get("CSFMT_ORACLE_TMP", "/tmp/csfmt_oracle_work")

DEFAULT_REPOS = [
    "Dapper",
    "serilog",
    "Newtonsoft.Json",
    "Polly",
    "FluentValidation",
    "Humanizer",
]


def collect_cs_files(root: str) -> list[str]:
    result = []
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = [
            d for d in dirnames if d not in (".git", "bin", "obj", "target", "node_modules")
        ]
        for f in sorted(filenames):
            if f.endswith(".cs"):
                full = os.path.join(dirpath, f)
                result.append(os.path.relpath(full, root))
    return sorted(result)


def classify_diff_hunk(roslyn_lines: list[str], rust_lines: list[str]) -> str:
    # Inspect paired line differences
    r_str = "".join(roslyn_lines)
    u_str = "".join(rust_lines)
    if r_str.replace("\r\n", "\n") == u_str.replace("\r\n", "\n"):
        return "eol_crlf_vs_lf"
    if r_str.rstrip("\r\n") == u_str.rstrip("\r\n"):
        return "final_newline"
    if r_str.lstrip("\ufeff") == u_str.lstrip("\ufeff"):
        return "utf8_bom"
    if len(roslyn_lines) == len(rust_lines):
        only_indent = True
        only_inline_space = True
        for a, b in zip(roslyn_lines, rust_lines):
            if a.lstrip(" \t") != b.lstrip(" \t"):
                only_indent = False
            if "".join(a.split()) != "".join(b.split()):
                only_inline_space = False
        if only_indent:
            return "indentation_only"
        if only_inline_space:
            return "horizontal_spacing"
    if any(l.lstrip().startswith("using ") for l in roslyn_lines + rust_lines):
        return "using_sorting"
    if any(l.lstrip().startswith("#") for l in roslyn_lines + rust_lines):
        return "preprocessor_directive"
    if any("{" in l or "}" in l for l in roslyn_lines + rust_lines):
        return "brace_or_newline"
    return "other_newline_or_wrap"


def run_repo(repo_name: str, show_samples: int = 8) -> dict:
    src_repo = os.path.join(REPOS_ROOT, repo_name)
    if not os.path.isdir(src_repo):
        print(f"[SKIP] {repo_name} not found at {src_repo}")
        return {}

    print(f"\n==================== {repo_name} ====================")

    # 1. parse-check
    p_parse = subprocess.run(
        [CSFMT_BIN, "parse-check", "--show-errors", "--max-errors", "10", src_repo],
        capture_output=True,
        text=True,
    )
    print(f"[parse-check] {p_parse.stdout.strip()}")
    if p_parse.stderr.strip():
        for line in p_parse.stderr.strip().splitlines()[:12]:
            print(f"  {line}")

    # 2. Prepare clean copies (without .git)
    work_roslyn = os.path.join(ORACLE_TMP, f"{repo_name}_roslyn")
    work_rust = os.path.join(ORACLE_TMP, f"{repo_name}_rust")
    shutil.rmtree(work_roslyn, ignore_errors=True)
    shutil.rmtree(work_rust, ignore_errors=True)
    ignore = shutil.ignore_patterns(".git", "bin", "obj", "packages", "node_modules")
    shutil.copytree(src_repo, work_roslyn, ignore=ignore)
    shutil.copytree(src_repo, work_rust, ignore=ignore)

    # Ensure root=true editorconfig exists if repo doesn't have one so dotnet doesn't walk into /tmp parent
    ec_path_r = os.path.join(work_roslyn, ".editorconfig")
    if not os.path.exists(ec_path_r):
        with open(ec_path_r, "w") as f:
            f.write("root = true\n")
        shutil.copy(ec_path_r, os.path.join(work_rust, ".editorconfig"))

    env = os.environ.copy()
    env["DOTNET_CLI_HOME"] = "/tmp"

    t0 = time.perf_counter()
    r_dn = subprocess.run(
        ["/usr/bin/time", "-l", "dotnet", "format", "whitespace", "--folder", work_roslyn],
        env=env,
        capture_output=True,
        text=True,
    )
    dn_ms = (time.perf_counter() - t0) * 1000.0
    m_dn = re.search(r"(\d+)\s+maximum resident set size", r_dn.stderr)
    dn_rss = int(m_dn.group(1)) / (1024 * 1024) if m_dn else 0.0

    t0 = time.perf_counter()
    r_cs = subprocess.run(
        ["/usr/bin/time", "-l", CSFMT_BIN, "whitespace", "--folder", work_rust],
        capture_output=True,
        text=True,
    )
    cs_ms = (time.perf_counter() - t0) * 1000.0
    m_cs = re.search(r"(\d+)\s+maximum resident set size", r_cs.stderr)
    cs_rss = int(m_cs.group(1)) / (1024 * 1024) if m_cs else 0.0

    # Idempotency check
    r_idem = subprocess.run(
        [CSFMT_BIN, "whitespace", "--folder", "--verify-no-changes", work_rust],
        capture_output=True,
        text=True,
    )

    files = collect_cs_files(work_roslyn)
    identical = 0
    differing = []
    categories = collections.Counter()
    total_lines = 0
    diff_lines = 0
    samples = []

    for rel in files:
        p1 = os.path.join(work_roslyn, rel)
        p2 = os.path.join(work_rust, rel)
        with open(p1, "rb") as f1, open(p2, "rb") as f2:
            b1 = f1.read()
            b2 = f2.read()
        if b1 == b2:
            identical += 1
            total_lines += b1.count(b"\n") + 1
            continue

        differing.append(rel)
        s1 = b1.decode("utf-8", errors="replace").splitlines(keepends=True)
        s2 = b2.decode("utf-8", errors="replace").splitlines(keepends=True)
        total_lines += max(len(s1), len(s2))

        sm = difflib.SequenceMatcher(None, s1, s2)
        file_cats = set()
        for tag, i1, i2, j1, j2 in sm.get_opcodes():
            if tag == "equal":
                continue
            diff_lines += max(i2 - i1, j2 - j1)
            cat = classify_diff_hunk(s1[i1:i2], s2[j1:j2])
            categories[cat] += 1
            file_cats.add(cat)
            if len(samples) < show_samples:
                samples.append((rel, cat, i1 + 1, s1[i1:min(i2, i1 + 4)], s2[j1:min(j2, j1 + 4)]))

    pct_files = (identical / len(files) * 100.0) if files else 100.0
    pct_lines = ((total_lines - diff_lines) / total_lines * 100.0) if total_lines else 100.0
    speedup = dn_ms / max(cs_ms, 0.01)

    print(
        f"[timing] dotnet={dn_ms:.1f} ms ({dn_rss:.1f} MiB, exit {r_dn.returncode}) | "
        f"csfmt={cs_ms:.1f} ms ({cs_rss:.1f} MiB, exit {r_cs.returncode}) | "
        f"speedup={speedup:.1f}x | ram={dn_rss/max(cs_rss,0.1):.1f}x less | "
        f"idempotent={'YES' if r_idem.returncode == 0 else 'NO!'}"
    )
    print(
        f"[parity] files: {identical}/{len(files)} ({pct_files:.1f}%) | "
        f"lines: {total_lines - diff_lines}/{total_lines} ({pct_lines:.2f}%)"
    )
    if categories:
        print(f"[diff categories] {dict(categories.most_common())}")
    if samples:
        print("[sample diffs (roslyn '-' vs csfmt '+')]")
        for rel, cat, line_no, a, b in samples:
            print(f"  -- {rel}:{line_no} [{cat}] --")
            for l in a:
                print(f"    - {l!r}")
            for l in b:
                print(f"    + {l!r}")

    return {
        "repo": repo_name,
        "files": len(files),
        "identical": identical,
        "pct_files": pct_files,
        "pct_lines": pct_lines,
        "dn_ms": dn_ms,
        "cs_ms": cs_ms,
        "dn_rss": dn_rss,
        "cs_rss": cs_rss,
        "speedup": speedup,
        "idempotent": r_idem.returncode == 0,
        "categories": dict(categories),
    }


def main():
    repos = sys.argv[1:] if len(sys.argv) > 1 else DEFAULT_REPOS
    os.makedirs(ORACLE_TMP, exist_ok=True)
    results = []
    for repo in repos:
        res = run_repo(repo)
        if res:
            results.append(res)

    print("\n==================== SUMMARY ====================")
    tot_f = sum(r["files"] for r in results)
    tot_id = sum(r["identical"] for r in results)
    for r in results:
        print(
            f"{r['repo']:16s} | files: {r['identical']:4d}/{r['files']:4d} ({r['pct_files']:5.1f}%) | "
            f"lines: {r['pct_lines']:6.2f}% | csfmt {r['cs_ms']:6.1f}ms ({r['cs_rss']:4.1f}MiB) vs "
            f"dotnet {r['dn_ms']:7.1f}ms ({r['dn_rss']:5.1f}MiB) ({r['speedup']:4.1f}x) | idem={r['idempotent']}"
        )
    if tot_f:
        print(f"TOTAL            | files: {tot_id:4d}/{tot_f:4d} ({tot_id/tot_f*100:.1f}%)")


if __name__ == "__main__":
    main()
