# csfmt website

The public homepage of csfmt: one static page with no build step, no npm, no framework and no
external requests. It is live at <https://csfmt.overjt.com/>, served from this folder by a Cloudflare
Worker with static assets.

| File | What |
| --- | --- |
| `index.html` | The page. Every number is written into the markup (see [Where the numbers come from](#where-the-numbers-come-from)). |
| `og-template.html` | The source of `assets/og.png` (`noindex`). |
| `assets/site.css`, `assets/site.js` | Styles, plus the vanilla JS for the race, tabs, copy buttons and chart controls. `index.html` requests them as `?v=N`. |
| `assets/fonts/` | Self-hosted subset WOFF2 fonts and their OFL licenses (see [Fonts](#fonts)). |
| `assets/og.png` | The 1200×630 social image, rendered from `og-template.html`. |
| `assets/icon-64.*`, `favicon-32.png`, `apple-touch-icon.png` | Resized from `../assets/icon.png`. |
| `404.html` | Cloudflare serves it for any missing URL (`not_found_handling` in `../wrangler.jsonc`). It is self-contained and links to `/`. |
| `_headers` | Cache and security headers (Cloudflare reads this file and does not serve it). |
| `.assetsignore` | Files that are not deployed: this README and the OG template. |
| `robots.txt` | Allows everything. |
| `../wrangler.jsonc` | The Worker's configuration, at the repository root. |

The page loads everything through relative paths, so it also works from a subpath or a local file
server. Only the canonical and social-preview URLs in its `<head>` are absolute. `404.html` is served
at whatever depth the missing URL has, so it loads nothing and links home with `/`.

## Preview locally

```sh
python3 -m http.server 8000 --directory site
# open http://localhost:8000/
```

`python3 -m http.server` does not compress, so the transfer size it shows is larger than on Cloudflare
(about 170 KB here, about 99 KB with compression).

## Deploy on Cloudflare Workers

Checked against Cloudflare's docs on 2026-12-27.

The site is the Worker `csfmt`: static assets only, with no script. Workers Builds is connected to
`overjt/csfmt` and deploys it on pushes to `main`. The settings live in two places:

- **`wrangler.jsonc`** at the repository root configures the Worker: the assets folder, the 404 page,
  the custom domain, the workers.dev URL and logs. Change these in the file, not in the dashboard,
  because the next deploy applies the file. `name` must match the Worker's name.
- **Settings > Build** in the Worker's dashboard configures the builds. `wrangler.jsonc` cannot set these.

| Build setting | Value |
| --- | --- |
| Production branch | `main` |
| Build command | Empty: there is nothing to build. |
| Deploy command | `npx wrangler deploy`, without `--assets` or `--name`, so that the file decides. |
| Root directory | Empty (the repository root), because Workers Builds expects it to be the folder that holds `wrangler.jsonc`. |
| Build watch paths | Include `site/*` and `wrangler.jsonc`; exclude nothing. |

With those watch paths, pushes that touch only Rust code do not redeploy the site. `*` also matches `/`,
so `site/*` covers subfolders. A push with no file changes, with 3,000 or more changed files, or with
20 or more commits always builds.

### Switching the dashboard to `wrangler.jsonc` (once)

The Worker was first connected with root directory `/site/` and no configuration file. Change the
dashboard **before** merging the pull request that adds `wrangler.jsonc`:

1. In the Cloudflare dashboard, open **Workers & Pages**, select `csfmt`, and go to **Settings > Build**.
2. Under **Build watch paths**, replace the include path `*` with `site/*` and `wrangler.jsonc`. Leave the
   exclude paths empty. Save.
3. Under **Build configuration**, clear **Root directory** (`/site/` becomes empty, or `/` if the form
   requires a value). Leave the build command empty and the deploy command as `npx wrangler deploy`. Save.
4. Merge the pull request soon after. Saving does not deploy: the new settings apply to the next build,
   which is the merge. Until then `main` has no configuration file at its root, so do not push other
   site changes or retry an old build.
5. When the build finishes, check that <https://csfmt.overjt.com/nope> shows the 404 page and that
   <https://csfmt.overjt.com/README.md> returns 404.

If the merge happened first, make the same changes and then use **Retry build** on the merge's build in
the build history. A retry uses the current settings.

To check the configuration and the list of deployed files without uploading anything:

```sh
WRANGLER_LOG=debug npx -y wrangler@latest deploy --dry-run
```

Cloudflare Pages would also work, with `site` as the build output directory.

Docs: [static assets](https://developers.cloudflare.com/workers/static-assets/),
[`.assetsignore`](https://developers.cloudflare.com/workers/static-assets/binding/#ignoring-assets),
[404 page](https://developers.cloudflare.com/workers/static-assets/routing/static-site-generation/#custom-404-pages),
[Wrangler configuration](https://developers.cloudflare.com/workers/wrangler/configuration/),
[Workers Builds](https://developers.cloudflare.com/workers/ci-cd/builds/configuration/),
[build watch paths](https://developers.cloudflare.com/workers/ci-cd/builds/build-watch-paths/).

### Domain

`csfmt.overjt.com` is a Worker custom domain in the `overjt.com` zone, on the same Cloudflare account.
Cloudflare manages its DNS record and certificate. <https://csfmt.overjt.workers.dev> also serves the
site, because `wrangler.jsonc` sets `workers_dev` to `true`.

To move the site to another domain:

1. Change `routes` in `wrangler.jsonc`. The new domain's zone must be active on the same Cloudflare
   account, and the hostname must not already have a CNAME record.
2. In `index.html`, change the four absolute URLs: `canonical`, `og:url`, `og:image` and
   `twitter:image`. The image URLs must stay absolute, because some crawlers ignore relative ones.
3. Change the link in the repository's `README.md` and the URLs in this file.
4. After the deploy, check **Settings > Domains & Routes** and remove the old domain if it is still
   there.

Docs: [custom domains](https://developers.cloudflare.com/workers/configuration/routing/custom-domains/).

### Headers and caching

`_headers` sends `max-age=0, must-revalidate` for HTML; one year, immutable, for fonts and for
`site.css`/`site.js`; and one week for images. It also sends a strict Content-Security-Policy
(`'self'` only), `nosniff`, `X-Frame-Options: DENY`, a referrer policy, a permissions policy and
HSTS.

**After editing `site.css` or `site.js`, bump `?v=N` on both references in `index.html`**, or
returning visitors keep the old file for a year. The CSP allows inline styles because the chart
bars are sized with `style="--c:…"` attributes and `404.html` carries its own `<style>`. Cloudflare
allows at most 100 header rules and 2,000 characters per line in `_headers`.

## Where the numbers come from

Every number is from `docs/BENCHMARKS.md` at v0.1.4 (commit `ad09f20`), except the install commands
(`README.md`, `scripts/`, `packaging/`, `.pre-commit-hooks.yaml`) and the editor details
(`editors/vscode/`). Change the page when those files change.

| Page element | Source |
| --- | --- |
| Title, meta description, OG tags, hero "42×", the hero's fine print, "6.66 s / 278.9 s", "median 90 ms / 5.4 s" | BENCHMARKS.md §2 *Whole solutions*, Total and Median rows. |
| Hero "15×", folder-mode chart and total (2.48 s / 36.4 s, 12,335 files), its "December 26, 2026" | §1, its table and the paragraph below it. |
| Race: the 8 solutions, file counts, both times, the speedup, and the SDK shown per solution | §2 table (columns `.cs files`, `csfmt`, `dotnet format`, `Speedup`, `SDK timed`). They are in the `<script type="application/json" id="race-data">` block at the end of `index.html`. The page shows the default solution (Newtonsoft.Json) statically in the markup too, so update that markup along with the JSON. |
| Race transcripts (`dout` / `cout` in the JSON) | Captured, not published: real output of `csfmt` 0.1.4 (release build of `ad09f20`) and `dotnet format` (SDK 10.0.401 or 11.0.101, as in the `SDK timed` column) for `whitespace <solution> --no-restore --verify-no-changes` at default verbosity. The trees were prepared with `ws_trees.py` from csfmt-parity-tools. Absolute paths are shortened to `…/`. Both tools exit with code 0 on all 8. Re-capture them if a release changes what either tool prints. |
| Race note "best of three, 8-core M1, Dec 27 2026" | §2 *Method* (Timing). |
| Whole-solutions chart: 37 rows, Total, Median | §2 table. |
| Peak-memory chart and the folder-mode memory note | §2 peak memory table (commit `183ebdc`); §1 for Serilog 29/270 MiB and EF Core 407/1,901 MiB. The "Ratio" column is dotnet format ÷ csfmt, rounded. |
| Method facts (machine, macOS 27.3.1, commit `e25bfa8`, SDKs, restore, best of three, the 17 SDK-11 solutions) | §2 *Method*. |
| Parity: 23,922/23,922, 6,573 changed, 36 of 37 trees, Visual Basic | §2 *Parity* and note [1]. |
| Parity: 150,915/150,916, 102 repositories, MessagePack lone `\r` | §1 (12,335) plus §3 (138,581, 1 file differs); §3 *Known difference*. Also the README feature matrix. |
| Parity: 99.82% first run, 138,335 of 138,581 | §3 table, First run column: the out-of-sample number. |
| Parity: 99.96% style, 9,371 of 9,375, 20 repositories, `IDE0003` | §4. |
| Parity: lossless C# 1–15 parser | §5, and `docs/ARCHITECTURE.md`. |
| Drop-in flags, exit code 2, MSBuild-style messages | README feature matrix (*CI drop-in flags*). |
| In the box / out of scope | README feature matrix and *Differences from dotnet format*; CHANGELOG 0.1.4; §2 (MediatR's build target, "1 of the 37"). |
| Version `v0.1.4`, pre-commit `rev: v0.1.4` | CHANGELOG / the release tag. |

### Updating the charts

Each chart row is a `<tr>` with `data-*` values (used for sorting) and four CSS variables (used for
the bar widths). For a csfmt time `c` and a dotnet format time `d` in milliseconds:

- whole solutions: `--c: c/30000`, `--d: d/30000` (linear axis 0–30 s), `--cl: log10(c/10)/log10(3000)`,
  `--dl: log10(d/10)/log10(3000)` (log axis 10 ms–30 s);
- folder mode: `--c: c/16000`, `--d: d/16000`, `--cl: log10(c/10)/log10(2000)`, `--dl: log10(d/10)/log10(2000)`
  (linear 0–16 s, log 10 ms–20 s);
- memory: `--c: MiB/1200`, `--d: MiB/1200`.

If a new time falls outside an axis, widen the axis and move its tick labels (`.axis i` with
`--p` = position from 0 to 1) to match. Rows start sorted by dotnet format time, slowest first,
because that sort button starts pressed.

The race's time ruler and the elapsed clocks are computed in `site.js` from the JSON, at real
speed: 6.2 s on the page is 6.2 s of wall-clock time.

## Fonts

Self-hosted, subset to Latin plus the few symbols the page uses (×, –, —, ·, arrows, curly quotes):

- **Csfmt Sans** and **Csfmt Sans Expanded**: Mona Sans v2.0.27 (OFL, github/mona-sans), instanced
  at width 100 / optical size 20 / weight 400–750 and width 125 / optical size 72 / weight 500–900.
  They are renamed because Mona Sans reserves the font name "Mona" for unmodified copies.
- **Martian Mono** v1.1.0 (OFL, evilmartians/mono): width 100, weight 300–700.

They were made with fontTools (`fonttools varLib.instancer`, then `pyftsubset --flavor=woff2`).
Their total size is about 74 KB. The CSS defines metric-matched local fallbacks (`size-adjust` and
overrides) so the swap does not move the layout.

## Social image

`assets/og.png` is a screenshot of `og-template.html` at 1200×630 in a headless browser, with the
local server running. With [agent-browser](https://github.com/vercel-labs/agent-browser), for example:

```sh
agent-browser set viewport 1200 630
agent-browser open http://localhost:8000/og-template.html
agent-browser screenshot site/assets/og.png
```

Its numbers come from the same §2 Total row as the hero.

## Checks run before release

At 375, 768 and 1440 px: no horizontal overflow, keyboard use of every control (arrow keys, Home
and End in the tablists), visible focus, and `prefers-reduced-motion` (the race shows its final
state and plays only on Replay). Lighthouse 12, served with gzip on 2026-12-27: 100 in
performance, accessibility, best practices and SEO, on both mobile and desktop. CLS was 0 on
both, and the page transferred 99 KiB.
