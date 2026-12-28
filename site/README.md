# csfmt website

The public homepage of csfmt: one static page with no build step, no npm, no framework and no
external requests. It is served by Cloudflare Pages from this folder.

| File | What |
| --- | --- |
| `index.html` | The page. Every number is written into the markup (see [Where the numbers come from](#where-the-numbers-come-from)). |
| `og-template.html` | The source of `assets/og.png` (`noindex`). |
| `assets/site.css`, `assets/site.js` | Styles, plus the vanilla JS for the race, tabs, copy buttons and chart controls. `index.html` requests them as `?v=N`. |
| `assets/fonts/` | Self-hosted subset WOFF2 fonts and their OFL licenses (see [Fonts](#fonts)). |
| `assets/og.png` | The 1200×630 social image, rendered from `og-template.html`. |
| `assets/icon-64.*`, `favicon-32.png`, `apple-touch-icon.png` | Resized from `../assets/icon.png`. |
| `404.html` | Cloudflare Pages serves it for any missing URL. It is self-contained and links to `/`. |
| `_headers` | Cache and security headers (Cloudflare Pages reads this file and does not serve it). |
| `robots.txt` | Allows everything except the OG template. |

All paths in the page are relative, so it also works from a subpath or a local file server.
`404.html` is the one exception: Cloudflare serves it at whatever depth the missing URL has, so it
loads nothing and links home with `/`.

## Preview locally

```sh
python3 -m http.server 8000 --directory site
# open http://localhost:8000/
```

`python3 -m http.server` does not compress, so the transfer size it shows is larger than on Cloudflare
(about 170 KB here, about 99 KB with compression).

## Deploy on Cloudflare Pages

Checked against Cloudflare's docs on 2026-12-27. Cloudflare now suggests Workers Builds for new
Git-connected apps, but Pages Git integration is still supported and documented. Because this
folder is plain static files, a later move to Workers static assets is possible
([migration guide](https://developers.cloudflare.com/workers/static-assets/migration-guides/migrate-from-pages/)).

1. In the Cloudflare dashboard, open **Workers & Pages** and choose **Create application**. Use
   the **Pages** option at the bottom ("Get started" or "Continue to Pages"), then **Import an
   existing Git repository**.
2. Choose GitHub, authorize the Cloudflare app for `overjt/csfmt`, select the repository, and
   choose **Begin setup**.
3. Under **Set up builds and deployments**:
   - Project name: for example `csfmt`, which serves the site at `https://csfmt.pages.dev`.
   - Production branch: `main`.
   - Framework preset: **None**.
   - Build command: leave it empty, or `exit 0` if the form requires one.
   - Build output directory: `site`.
   - Root directory (advanced): leave it empty, which means the repository root.
4. **Save and Deploy**. Pull requests and other branches get preview deployments.
5. Pushes that touch only Rust code should not redeploy the site. Open **Settings > Build >
   Build watch paths** and set **Include paths** to `site/*`. In Cloudflare's syntax, `*` also
   matches `/`, so this is the equivalent of `site/**`. Leave **Exclude paths** empty. Builds
   still always run for a push with no file changes, with 3,000 or more changed files, or with 20
   or more commits.

A Git-connected Pages project cannot be switched to Direct Upload later.

Docs: [Git integration](https://developers.cloudflare.com/pages/get-started/git-integration/),
[build watch paths](https://developers.cloudflare.com/pages/configuration/build-watch-paths/),
[headers](https://developers.cloudflare.com/pages/configuration/headers/),
[serving pages](https://developers.cloudflare.com/pages/configuration/serving-pages/).

### Custom subdomain, later

1. In the Pages project, open **Custom domains** and choose **Set up a custom domain**. Enter the
   subdomain, for example `csfmt.example.com`, and choose **Continue**. Add it here before you
   touch DNS; otherwise visitors get error 522.
2. If the parent domain is a zone on the same Cloudflare account, Cloudflare creates the record.
   If it is not, add a CNAME at the DNS provider: name `csfmt` (the subdomain), target
   `<project>.pages.dev`. A subdomain does not need to be on Cloudflare; an apex domain does.
3. Once the domain is live, set an absolute URL for social previews: in `index.html`, change
   `og:image` and `twitter:image` from `assets/og.png` to `https://<domain>/assets/og.png`, and add
   `<meta property="og:url" content="https://<domain>/">` and
   `<link rel="canonical" href="https://<domain>/">`. Some crawlers (X/Twitter in particular)
   ignore relative image URLs, so previews may be missing until this is done. You can also add
   `Sitemap: https://<domain>/sitemap.xml` to `robots.txt` if you add a sitemap.

Docs: [custom domains](https://developers.cloudflare.com/pages/configuration/custom-domains/).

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
