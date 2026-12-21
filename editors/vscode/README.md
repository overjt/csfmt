# csfmt Editor Integrations (VS Code, Zed, Neovim)

`csfmt` ships with a built-in, zero-dependency Language Server (`csfmt lsp`) speaking LSP 3.17 over `stdio`. It provides:

- **Formatting** aligned with `.editorconfig` / `.globalconfig`
- **Diagnostics** for C# syntax errors, built-in lint rules (`CSL001`–`CSL015`), `.editorconfig` naming rules (`IDE1006`), and unused `using` directives (`CS8019`)
- **Code Actions** (`quickfix` for auto-fixable lint rules and unused usings, plus `source.organizeImports`)
- **Navigation & Inspection** (go-to-definition, find-references, hover with `var` inference, document symbols)

---

## 1. Install the `csfmt` Binary

This extension can automatically download the latest verified `csfmt` binary from GitHub Releases on first launch (or via the **`csfmt: Download Binary`** command).

You can also install `csfmt` manually:

```bash
# .NET Global Tool (Windows / macOS / Linux)
dotnet tool install -g Csfmt.Tool

# Homebrew (macOS / Linux)
brew install overjt/tap/csfmt

# macOS / Linux installer (verifies SHA256)
curl -fsSL https://raw.githubusercontent.com/overjt/csfmt/main/scripts/install.sh | sh
```

```powershell
# Windows installer (PowerShell, verifies SHA256)
irm https://raw.githubusercontent.com/overjt/csfmt/main/scripts/install.ps1 | iex
```

Verify installation:

```bash
csfmt --version
```

---

## 2. Visual Studio Code

### Local Development / Installation

1. Install the minimal Node dependency (`vscode-languageclient`):
   ```bash
   cd editors/vscode
   npm install
   ```
2. Run locally in VS Code:
   - Open `editors/vscode` in VS Code and press **F5** to launch an Extension Development Host, **or**
   - Package and install a `.vsix`:
     ```bash
     npx @vscode/vsce package
     code --install-extension csfmt-0.1.0.vsix
     ```

### Configuration (`settings.json`)

| Setting | Type | Default | Description |
| --- | --- | --- | --- |
| `csfmt.path` | `string` | `"csfmt"` | Path to the `csfmt` binary (resolved from `PATH` by default). |
| `csfmt.enableLsp` | `boolean` | `true` | Enable/disable the built-in `csfmt lsp` server. |
| `csfmt.formatOnSave` | `boolean` | `false` | Automatically format C# files on save via `csfmt`. |

Example `.vscode/settings.json`:

```json
{
  "csfmt.path": "csfmt",
  "csfmt.enableLsp": true,
  "csfmt.formatOnSave": true,
  "[csharp]": {
    "editor.defaultFormatter": "OverJT.csfmt",
    "editor.codeActionsOnSave": {
      "source.organizeImports": "explicit"
    }
  }
}
```

### Commands

- **`csfmt: Download Binary`** (`csfmt.downloadBinary`) — downloads the latest platform release binary from GitHub Releases with SHA256 verification.
- **`csfmt: Restart Language Server`** (`csfmt.restartServer`) — restarts the `csfmt lsp` process and reloads workspace configuration.

---

## 3. Zed

Add `csfmt` as your C# formatter and/or language server in `~/.config/zed/settings.json`:

```json
{
  "lsp": {
    "csfmt": {
      "binary": {
        "path": "csfmt",
        "arguments": ["lsp"]
      }
    }
  },
  "languages": {
    "C#": {
      "language_servers": ["csfmt", "!omnisharp"],
      "format_on_save": "on",
      "formatter": {
        "external": {
          "command": "csfmt",
          "arguments": ["whitespace", "--stdin", "--assume-filename", "{buffer_path}"]
        }
      }
    }
  }
}
```

> **Tip:** To format purely via the `csfmt` LSP server in Zed instead of the external CLI stdin pipe, replace the `"formatter"` object with `"formatter": "language_server"`.

---

## 4. Neovim (`nvim-lspconfig`)

### Neovim 0.11+ (Native `vim.lsp.config`)

```lua
vim.lsp.config("csfmt", {
  cmd = { "csfmt", "lsp" },
  filetypes = { "cs" },
  root_markers = { ".editorconfig", "*.sln", "*.slnx", "*.csproj", ".git" },
})

vim.lsp.enable("csfmt")
```

### Classic `nvim-lspconfig` (`lspconfig.configs`)

```lua
local lspconfig = require("lspconfig")
local configs = require("lspconfig.configs")
local util = require("lspconfig.util")

if not configs.csfmt then
  configs.csfmt = {
    default_config = {
      cmd = { "csfmt", "lsp" },
      filetypes = { "cs" },
      root_dir = util.root_pattern(".editorconfig", "*.sln", "*.slnx", "*.csproj", ".git"),
      single_file_support = true,
    },
  }
end

lspconfig.csfmt.setup({
  on_attach = function(_, bufnr)
    vim.api.nvim_create_autocmd("BufWritePre", {
      buffer = bufnr,
      callback = function()
        vim.lsp.buf.format({ bufnr = bufnr, async = false })
      end,
    })
  end,
})
```

---

## 5. Git `pre-commit` Hooks

This repository provides `.pre-commit-hooks.yaml` with three hooks (`csfmt-whitespace`, `csfmt-style`, `csfmt-lint`). Add to your project's `.pre-commit-config.yaml`:

```yaml
repos:
  - repo: https://github.com/overjt/csfmt
    rev: v0.1.1
    hooks:
      - id: csfmt-whitespace
      - id: csfmt-style
      - id: csfmt-lint
```
