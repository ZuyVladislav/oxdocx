# OxDocx v2.2

**Pure Rust headless DOCX (OOXML) to PDF & PDF/A-2b direct layout engine — Microsoft Word fidelity with zero Microsoft Office, zero LibreOffice, zero Typst, and zero proprietary fonts.**

[![License](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](LICENSE)
[![CI](https://github.com/ZuyVladislav/oxdocx/actions/workflows/ci.yml/badge.svg)](https://github.com/ZuyVladislav/oxdocx/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/ZuyVladislav/oxdocx)](https://github.com/ZuyVladislav/oxdocx/releases)
[![Live WASM Demo](https://img.shields.io/badge/Demo-Client--Side%20WASM-10b981.svg)](https://zuyvladislav.github.io/oxdocx/)

[**Try the Live WebAssembly Demo**](https://zuyvladislav.github.io/oxdocx/) — drop any `.docx` directly in your browser (**0 bytes leave your machine**, enforced via strict `connect-src 'self'` CSP).

---

## What's New in v2.2 (Direct Layout M23–M27 Fidelity & NDB 2026-12)

Building on the pure Rust direct layout architecture introduced in v2.0 (`WordDocIR` + `rustybuzz` + `ttf-parser` + `unicode-bidi` + native OpenType `MATH` + Word Paginator + `krilla`, with **zero Typst / `comemo`** dependencies), **OxDocx v2.2.0** advances every benchmark and overtakes `jubarte-0.12.0` on raw score in the 400-document All Markup suite:

- **Higher fidelity across every benchmark (with 0 Microsoft fonts):**
  - **Blind Holdout (200 unseen docs):** **90.30%** Windows (**191 / 200** exact pages, median `99.70%`, `<70=223`) / **89.97%** Open World 73 (`190 / 200`) / **89.85%** Open 53 (`190 / 200`) — **+0.32 pp** Windows over v2.1.0, **+19.94 pp** over WordCraft v0.21.0, **+25.21 pp** over LibreOffice 26.2.7.1.
  - **9-Category Open Suite (800 docs):** **95.41%** Windows (**798 / 800** exact pages, median `99.88%`, `<70=390`) / **95.04%** Open World 73 (`795 / 800`) / **94.83%** Open 53 (`796 / 800`).
  - **Real-World Public (50 docs):** **97.71%** (**50 / 50** exact pages, median `99.91%`, `<70=2`).
  - **Real-World Blind (20 unseen docs):** **86.84%** and **20 / 20 (100%)** exact page count (median `99.21%`).
  - **Legacy 150 Regression Gate:** **150 / 150 (100%)** exact pages, **94.46%** Ink-F1 (median `99.91%`).
  - **All Markup Review Suite (NDB-400, 400 docs, Track Changes + Margin Comments):** **79.98 raw / 79.91 page-fidelity** (`388 / 400` exact pages, `0` failures — **+0.05 raw ahead of `jubarte-0.12.0` `79.93`**): `clean` `83.57/83.54`, `tracking_without_comments` `77.81/77.63` (`+0.12` vs `jubarte`), `with_comments_clean` `80.96/80.93` (`+1.25` vs `jubarte`), `with_comments_tracking` `77.58/77.53` (`+0.46` vs `jubarte`).
  - **NDB `convert_1000` (edition 2026-12, 1,000 docs, 5,429 pages):** **76.52 raw / 76.34 page-fidelity** (**941 / 1,000** exact pages, `0` failures, `~18s` total): **#1 on comments** (`with_comments_clean` `81.92`, `+4.06` vs `jubarte-0.21.0`; `with_comments_tracking` `77.02`, `+1.50` vs `jubarte-0.21.0`), **`+17.72`** vs LibreOffice 26.8.3 (`913W-87L`), **`+15.77`** vs rdocx 0.18.0 (`904W-92L`), **`+15.38`** vs WordCraft 0.19.1 (`840W-159L`), **`+10.51`** vs ONLYOFFICE 10.0 (`807W-192L`), **`+3.79`** vs docxide 0.23.2 (`658W-342L`).
- **Key Direct Layout M23–M27 improvements:** Implicit hanging list-tab and zero-position `numTab` thresholds, transitional `start`/`end` hanging lists, `contextualSpacing` before tables, page-anchored full-width float tables, even-odd polygon scanline wrapping, `vMerge` continue shared row `tcMar`, rotated anchor AABB alignment, `tblPrEx` row justification, centered `atLeast` row splitting, zero-height inline connectors, single-face CloudFonts (`notTrueType` filtering), textbox overflow clipping, table `effectExtent`, table-level `tblPrChange` revision change bars, mirrored margins/review bars, and `SimHei` SC sans-serif fallback priority.
- **Compact Pure Rust Footprint:** **14.58 MiB** stripped Linux `x86_64` ELF (**15.68 MiB** Windows EXE), **74.3 MB** hardened distroless Docker image (`512 MiB` RO, 30 open fonts), and built-in open-source fallback fonts for standalone binaries.

---

## Why OxDocx?

Converting Microsoft Word `.docx` files on Linux servers and containers usually forces an uncomfortable trade-off:
- **LibreOffice headless** is slow, heavy (~1+ GB), drifts from Word pagination, drops or misplaces OMML equations and floating text wraps, and struggles under tight container RAM limits.
- **Fast lightweight converters** skip Microsoft Word's complex layout semantics (compatibility modes, metric-matched font shaping, floating wraps, multi-column sections, RTL/BiDi, CJK `docGrid`, Track Changes + margin comment cards), causing page counts to diverge.

**OxDocx v2.2** parses OOXML directly into a typed `WordDocIR`, shapes text and native Office Math (`OMML`) via `rustybuzz` + OpenType `MATH`, runs a Word-compatible paginator, and serializes PDF 1.7 / archival PDF/A-2b directly via [krilla](https://github.com/LaurenzV/krilla) — in a **~15 MB single Rust binary**, a hardened **~74 MB distroless Docker container (`512 MiB` RAM, `--read-only`, `--network=none`)**, or **browser WebAssembly**.

### Key Capabilities

- **Word-faithful pagination on zero Microsoft fonts:** Metric-matched open-source shaping (`vendor/oxdocx-metrics`) aligns Liberation, Carlito, Caladea, DejaVu, and Noto metrics with Microsoft Word line breaks and page counts. On our 200-document strictly held-out blind suite, OxDocx v2.2 with **0 Microsoft fonts** achieves **89.97%** Ink-F1.
- **Rich OOXML feature coverage:** Native OpenType **OMML** equations, complex tables (`tblGrid`, nested tables, merged cells, repeating headers, `cantSplit`/`keepLines` row splitting), multi-column continuous sections, floating shapes/images/tables with even-odd polygon wrap geometry, headers/footers, footnotes/endnotes, DrawingML charts, WMF/EMF vector rendering, **RTL/BiDi** (Arabic Kashida & Hebrew), **CJK** (`docGrid`, ruby/kinsoku, `fitText`), Strict OOXML & non-Word generators (Google Docs, LibreOffice, WPS, Pandoc).
- **Track Changes & Word-style Margin Comments:** Full All Markup rendering (`--revisions markup --comments margin`) with author color coding, inline insertions/deletions/moves, table-level and row/cell change bars, OMML revision markup, mirrored review margins, and right-margin callout cards with connector lines.
- **Archival PDF/A-2b:** Export ISO 19005-2 PDF/A-2b (`--pdf-a`) with preserved `docProps/core.xml` XMP metadata, sRGB ICC intent, and PDF outline bookmarks.
- **Production-hardened Linux runtime:** Automatic cgroup v1/v2 memory detection, memory-bounded parallel batch waves, and glibc arena trimming (`malloc_trim`) — runs reliably inside `512 MiB` read-only, network-isolated distroless containers.
- **MCP Server & Agent Skill:** Includes a zero-dependency [MCP stdio server](mcp/README.md) and [`SKILL.md`](skills/oxdocx/SKILL.md).

---

## Visual Side-by-Side (MS Word vs OxDocx vs LibreOffice 26.2.7)

All visual comparisons below use open public documents rendered against Microsoft Word reference PDFs.

### 1. Native Office Math (OMML Equations)
Complex fractions, roots, integrals, and inline symbols stay aligned with Microsoft Word (`98.8%` Ink-F1 vs LibreOffice `43.1%`).

![OMML Math Comparison](docs/images/01_omml_math_equations.png)

### 2. Business Invoice Pagination (Zero Microsoft Fonts)
Exact 1-page layout (`99.9%` Ink-F1) using only open-source metric-matched fonts, while LibreOffice overflows onto a 2nd page and clips fields (`49.3%`).

![Business Invoice Comparison](docs/images/02_business_invoice_pagination.png)

### 3. Multi-Column Layout + Floating Image Wrap
Balanced multi-column flow around floating graphics (`98.2%`, 3 pages matching MS Word) where LibreOffice collapses the right column below the image (`44.4%`).

![Multi-Column Wrap Comparison](docs/images/03_multicolumn_floating_wrap.png)

### 4. Arabic RTL & BiDi Shaping
Exact 9-page pagination and right-to-left line wrapping (`99.7%`), vs LibreOffice losing a full page to metric drift (`20.8%`, 8 pages).

![Arabic RTL Comparison](docs/images/04_arabic_rtl_bidi.png)

---

## Benchmarks (1,070 General Docs + NDB-400 + NDB `convert_1000`)

Evaluated against Microsoft Word reference PDFs at 100 DPI using visual **Ink-F1 (±2 px tolerance)** and **Exact Page Count**. Full methodology, engine versions, and head-to-head breakdowns are in [docs/BENCHMARKS.md](docs/BENCHMARKS.md).

### Summary Across 4 General Corpora (1,070 Documents, 8,955 Pages)

| Corpus | Engine | Ink-F1 (±2px) | Exact Pages |
| --- | --- | ---: | ---: |
| **Blind Holdout (200 docs, 1,694p)** | **OxDocx v2.2 (Windows Native)** | **90.30%** | **191 / 200 (95.5%)** |
| *(strictly unseen)* | **OxDocx v2.2 (Open World 73, 0 MS)** | **89.97%** | **190 / 200 (95.0%)** |
| | **OxDocx v2.2 (Open 53, 0 MS)** | **89.85%** | **190 / 200 (95.0%)** |
| | OxDocx v2.1 (Windows / Open World 73) | 89.98% / 89.87% | 190 / 200 (95.0%) |
| | OxDocx v1.0 (Open World 73, legacy Typst) | 84.68% | 185 / 200 (92.5%) |
| | WordCraft v0.21.0 | 70.36% | 154 / 200 (77.0%) |
| | LibreOffice 26.2.7.1 | 65.09% | 142 / 200 (71.0%) |
| **9-Category Open Suite (800 docs, 6,947p)** | **OxDocx v2.2 (Windows Native)** | **95.41%** | **798 / 800 (99.8%)** |
| | **OxDocx v2.2 (Open World 73, 0 MS)** | **95.04%** | **795 / 800 (99.4%)** |
| | **OxDocx v2.2 (Open 53, 0 MS)** | **94.83%** | **796 / 800 (99.5%)** |
| | OxDocx v2.1 (Windows / Open World 73) | 95.31% / 94.94% | 798 / 800 (99.8%) |
| | OxDocx v1.0 (Windows / Open World 73) | 92.75% / 92.63% | 799 / 800 (99.9%) |
| | WordCraft v0.21.0 | 71.30% | 603 / 800 (75.4%) |
| | LibreOffice 26.2.7.1 | 67.47% | 579 / 800 (72.4%) |
| **Real-World Public (50 docs, 197p)** | **OxDocx v2.2 (Windows Native)** | **97.71%** | **50 / 50 (100%)** |
| | OxDocx v2.1 (Windows Native) | 97.70% | 50 / 50 (100%) |
| | OxDocx v1.0 (Windows / Open World 73) | 95.19% / 95.13% | 50 / 50 (100%) |
| | WordCraft v0.21.0 | 80.31% | 46 / 50 (92.0%) |
| | LibreOffice 26.2.7.1 | 71.55% | 42 / 50 (84.0%) |
| **Real-World Blind (20 docs, 117p)** | **OxDocx v2.2** | **86.84%** | **20 / 20 (100%)** |
| *(strictly unseen)* | OxDocx v2.1 | 86.84% | 20 / 20 (100%) |
| | OxDocx v1.0 (Open 73 / Windows) | 82.98% / 82.82% | 18 / 20 (90.0%) |
| | WordCraft v0.21.0 | 72.74% | 19 / 20 (95.0%) |
| | LibreOffice 26.2.7.1 | 63.49% | 16 / 20 (80.0%) |

### Track Changes & Margin Comments (NDB-400 & NDB `convert_1000` Edition 2026-12)

- **NDB-400 (400 docs, All Markup vs MS Word for Mac):** **`79.98 raw / 79.91 page-fidelity`** (**`388 / 400`** exact pages, `0` failures — **`+0.05 raw` above `jubarte-0.12.0` `79.93`**): `clean` `83.57/83.54`, `tracking_without_comments` `77.81/77.63` (`+0.12` vs `jubarte`), `with_comments_clean` `80.96/80.93` (`+1.25` vs `jubarte`), `with_comments_tracking` `77.58/77.53` (`+0.46` vs `jubarte`).
- **NDB `convert_1000` (edition 2026-12, 1,000 docs, 5,429 pages):** **`76.52 raw / 76.34 page-fidelity`** (**`941 / 1,000`** exact pages, `0` failures, `~18s` total): `clean` `79.18`, `tracking_without_comments` `73.39`, `with_comments_clean` **`81.92` (#1, `+4.06` vs `jubarte-0.21.0`)**, `with_comments_tracking` **`77.02` (#1, `+1.50` vs `jubarte-0.21.0`)**.

| NDB `convert_1000` Head-to-Head (raw) | Delta | Record (W-L) |
| --- | ---: | ---: |
| vs LibreOffice 26.8.3 | **+17.72** | 913W–87L |
| vs rdocx 0.18.0 | **+15.77** | 904W–92L |
| vs WordCraft 0.19.1 | **+15.38** | 840W–159L |
| vs ONLYOFFICE 10.0 | **+10.51** | 807W–192L |
| vs docxide 0.23.2 | **+3.79** | 658W–342L |
| vs jubarte-0.21.0 | -1.83 | 479W–520L |
| vs docx-editor 2.42.1 | -2.91 | 320W–679L |

### Footprint, Speed & Headless Linux Verification

- **Binary size (pure Rust, 0 Typst):** **14.58 MiB** (`15,288,528` B) stripped Linux `x86_64` ELF (`libc.so.6`, `libm.so.6`, `libgcc_s.so.1` only), **15.68 MiB** (`16,440,320` B) Windows `x86_64` EXE.
- **Throughput & cold start:** **250–530 pages/s** batch throughput (`~18s` for 1,000 documents / 5,429 pages), **1.4–16.9 ms** engine init.
- **Hardened Distroless Docker (`512 MiB` RO):** **74.3 MB** unpacked (`gcr.io/distroless/cc-debian12:nonroot`, 30 open-source fonts, `0` Microsoft fonts), verified `3/3` with `--read-only --network=none --memory=512m` across basic PDF, All Markup, and archival PDF/A-2b.

---

## Quick Start

### 1. Prebuilt Binaries

Download the latest binary for Linux (`x86_64` / `aarch64`), Windows (`x86_64`), or macOS (`aarch64` / `x86_64`) from [GitHub Releases](https://github.com/ZuyVladislav/oxdocx/releases).

```bash
# Single file -> PDF
oxdocx input.docx output.pdf

# Portable mode with zero Microsoft fonts
oxdocx --pure-rust --font-dir /usr/share/fonts/oxdocx input.docx output.pdf

# Archival PDF/A-2b (ISO 19005-2)
oxdocx --pdf-a input.docx archive.pdf

# Track Changes + Word-style margin comment cards (All Markup)
oxdocx --revisions markup --comments margin contract.docx review.pdf

# Refresh dynamic fields (PAGE, NUMPAGES, DATE, etc.)
oxdocx --eval-fields report.docx report.pdf

# Parallel batch conversion with shared FontIndex & JSON metrics
oxdocx --batch --parallel --metrics-json \
  a.docx=a.pdf \
  b.docx=b.pdf
```

### 2. Hardened Docker Image (~74 MB Distroless / ~120 MB Slim)

```bash
docker run --rm \
  --read-only \
  --network=none \
  --memory=512m \
  -v "$(pwd):/work" \
  ghcr.io/zuyvladislav/oxdocx:distroless \
  /work/input.docx /work/output.pdf
```

Or build locally (100% self-contained open-source Debian fonts, zero proprietary dependencies):

```bash
docker build --target runtime-distroless -t oxdocx:distroless .
```

### 3. Build from Source (Rust 1.85+ / Edition 2024)

```bash
cargo build --release -p oxdocx --bin oxdocx
cargo test -p oxdocx
```

### 4. WebAssembly Build

```bash
rustup target add wasm32-unknown-unknown
cargo build --target wasm32-unknown-unknown --profile wasm-release -p oxdocx-wasm
wasm-bindgen --target web --no-typescript --out-dir web/pkg \
  target/wasm32-unknown-unknown/wasm-release/oxdocx_wasm.wasm
```

### 5. MCP Server & Agent Skill

- **MCP Server:** Zero-dependency Python 3.10+ stdio wrapper in [`mcp/server.py`](mcp/server.py) exposing `oxdocx_convert_pdf`, `oxdocx_batch_convert`, and `oxdocx_version`. See [`mcp/README.md`](mcp/README.md).
- **Agent Skill:** Ready-to-use specification in [`skills/oxdocx/SKILL.md`](skills/oxdocx/SKILL.md).

---

## Architecture

```text
  .docx (ZIP / OOXML / Strict OOXML)
       │
       ▼
  OOXML Parser & Style/Theme Resolver (crates/oxdocx)
   ├─ styles, numbering, themes, compat modes, dynamic fields
   ├─ Track Changes & margin comment card preprocessing
   ├─ DrawingML charts, SmartArt, WordArt, WMF/EMF -> SVG/paths
   └─ WordDocIR (typed sections, tables, floats, OMML, footnotes)
       │
       ▼
  Native Rust Word Layout Engine (word_layout + vendor/oxdocx-metrics)
   ├─ metric-matched open-font shaping (rustybuzz + ttf-parser)
   ├─ RTL/BiDi + Arabic Kashida & CJK docGrid / kinsoku
   ├─ native OpenType MATH OMML typesetter
   └─ Word-compatible multi-column, float-wrap & table-split paginator
       │
       ▼
  Patched krilla PDF / PDF/A-2b Serializer (vendor/krilla + krilla-svg)
       │
       ▼
  PDF 1.7 / ISO 19005-2 PDF/A-2b
```

---

## Known Limitations

We prefer transparent trade-offs over marketing claims:
- **Macros, ActiveX, and OLE objects:** VBA macros, live Excel/ActiveX embedded controls, and legacy OLE binaries are not executed; cached preview bitmaps are rendered where present.
- **Exotic 3D WordArt / complex SmartArt diagrams:** Standard SmartArt layouts and DrawingML charts are supported natively; highly customized 3D shaders and legacy VML filters fall back gracefully to clean 2D equivalents.
- **Browser WASM demo font set:** The online demo bundles 21 compact OFL/Apache fonts (~8.3 MB raw) for fast page load; CJK and Arabic/Hebrew documents render best with the CLI or Docker image where Noto/Amiri/CJK open fonts are available.

---

## License & Third-Party Notices

Licensed under the **Apache License, Version 2.0** ([LICENSE](LICENSE)).

OxDocx includes a patched vendored copy of `krilla` (Apache-2.0 / MIT) and purely numeric open-font metric tables in `vendor/oxdocx-metrics`. Every third-party component and modification is documented in [NOTICE](NOTICE) in compliance with Apache-2.0 §4(b). No proprietary Microsoft fonts or binaries are included in this repository or its Docker images.
