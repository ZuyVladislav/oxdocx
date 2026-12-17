# OxDocx

**Native headless Rust DOCX (OOXML) to PDF & PDF/A-2b layout engine — Microsoft Word fidelity with zero Microsoft Office, zero LibreOffice, and zero proprietary fonts.**

[![License](https://img.shields.io/badge/License-Apache--2.0-blue.svg)](LICENSE)
[![CI](https://github.com/ZuyVladislav/oxdocx/actions/workflows/ci.yml/badge.svg)](https://github.com/ZuyVladislav/oxdocx/actions/workflows/ci.yml)
[![Live WASM Demo](https://img.shields.io/badge/Demo-Client--Side%20WASM-10b981.svg)](https://zuyvladislav.github.io/oxdocx/)

[**Try the Live WebAssembly Demo**](https://zuyvladislav.github.io/oxdocx/) — drop any `.docx` directly in your browser (**0 bytes leave your machine**, enforced via strict `connect-src 'self'` CSP).

---

## Why OxDocx?

Converting Microsoft Word `.docx` files on Linux servers and containers usually forces an uncomfortable trade-off:
- **LibreOffice headless** is slow, heavy (~1+ GB), drifts from Word pagination, drops or misplaces OMML equations and floating text wraps, and struggles under tight container RAM limits.
- **Fast lightweight converters** skip Microsoft Word's complex layout semantics (compatibility modes, metric-matched font shaping, floating wraps, multi-column sections, RTL/BiDi, CJK `docGrid`, Track Changes + margin comment cards), causing page counts to diverge.

**OxDocx** compiles OOXML directly into a patched, in-memory [Typst](https://typst.app/) layout pipeline and renders PDF / archival PDF/A-2b via [krilla](https://github.com/LaurenzV/krilla) — in a single static Rust binary, a hardened **~192 MB Docker container (`512 MiB` RAM, `--read-only`, `--network=none`)**, or **browser WebAssembly**.

### Key Capabilities

- **Word-faithful pagination on zero Microsoft fonts:** Metric-matched open-source shaping aligns Liberation, Carlito, Caladea, DejaVu, and Noto metrics with Microsoft Word line breaks and page counts. On our 200-document strictly held-out blind suite, OxDocx with **0 Microsoft fonts** matches Windows native fonts (`84.66%` vs `84.63%`, `92.5%` exact page count).
- **Rich OOXML feature coverage:** Native Office Math (**OMML**), complex tables (`tblGrid`, nested tables, merged cells, repeating headers, split control), multi-column continuous sections, floating shapes/images with wrap geometry, headers/footers, footnotes/endnotes, DrawingML charts, **RTL/BiDi** (Arabic & Hebrew), **CJK** (`docGrid`, ruby/kinsoku), Strict OOXML & non-Word generators (Google Docs, LibreOffice, WPS, Pandoc).
- **Track Changes & Word-style Margin Comments:** Full All Markup rendering (`--revisions markup --comments margin`) with author color coding, inline insertions/deletions/moves, and right-margin callout cards with connector lines.
- **Archival PDF/A-2b & Editable Typst Export:** Export ISO 19005-2 PDF/A-2b (`--pdf-a`) with preserved `docProps/core.xml` XMP metadata and PDF outlines, or emit clean, human-editable Typst (`--emit-typ-clean`).
- **Production-hardened Linux runtime:** Automatic cgroup v1/v2 memory detection, memory-bounded parallel batch waves, and glibc arena trimming — runs 800-document batches inside `512 MiB` read-only containers with `0` OOMs.
- **AI Agent ready:** Includes a zero-dependency [MCP stdio server](mcp/README.md) and [`SKILL.md`](skills/oxdocx/SKILL.md).

---

## Visual Side-by-Side (MS Word vs OxDocx v1.0 vs LibreOffice 26.2.7)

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

## Benchmarks (1,070 Documents + 400-Doc All Markup Suite)

Evaluated against Microsoft Word reference PDFs at 100 DPI using visual **Ink-F1 (±2 px tolerance)**, **Exact Page Count**, and **Head-to-Head** document wins. All third-party engines tested on current releases (**WordCraft v0.21.0**, **LibreOffice 26.2.7.1**). Full methodology and breakdowns in [docs/BENCHMARKS.md](docs/BENCHMARKS.md).

### Summary Across 4 Corpora (1,070 Documents, 8,955 Pages)

| Corpus | Engine | Ink-F1 (±2px) | Median F1 | Exact Pages | Runtime |
| --- | --- | ---: | ---: | ---: | ---: |
| **Blind Holdout (200 docs, 1,694p)** | **OxDocx v1.0 (Open Fonts, 0 MS)** | **84.66%** | **96.23%** | **185 / 200 (92.5%)** | 14.4 s |
| *(strictly unseen)* | **OxDocx v1.0 (Windows Native)** | **84.63%** | **96.17%** | **184 / 200 (92.0%)** | 16.9 s |
| | WordCraft v0.21.0 | 70.36% | 79.21% | 154 / 200 (77.0%) | 9.4 s |
| | LibreOffice 26.2.7.1 | 65.09% | 64.80% | 142 / 200 (71.0%) | 59.9 s |
| **9-Category Open Suite (800 docs, 6,947p)** | **OxDocx v1.0 (Windows Native)** | **92.66%** | **98.62%** | **799 / 800 (99.9%)** | 52.0 s |
| | **OxDocx v1.0 (Open Fonts, 0 MS)** | **92.54%** | **98.40%** | **799 / 800 (99.9%)** | 44.9 s |
| | WordCraft v0.21.0 | 71.30% | 83.33% | 603 / 800 (75.4%) | 38.5 s |
| | LibreOffice 26.2.7.1 | 67.47% | 71.33% | 579 / 800 (72.4%) | 801.1 s |
| **Real-World Public (50 docs, 197p)** | **OxDocx v1.0 (Windows / Open)** | **95.14% / 95.06%** | — | **50 / 50 (100%)** | 2.7 s / 1.3 s |
| | WordCraft v0.21.0 | 80.31% | — | 46 / 50 (92.0%) | 2.0 s |
| | LibreOffice 26.2.7.1 | 71.55% | — | 42 / 50 (84.0%) | 25.3 s |
| **Real-World Blind (20 docs, 117p)** | **OxDocx v1.0 (Open / Windows)** | **82.92% / 82.71%** | — | **18 / 20 (90.0%)** | 0.6 s / 1.3 s |
| | WordCraft v0.21.0 | 72.74% | — | 19 / 20 (95.0%) | 1.3 s |
| | LibreOffice 26.2.7.1 | 63.49% | — | 16 / 20 (80.0%) | 16.8 s |

### Track Changes & Margin Comments (400-Document All Markup Suite)

Evaluated against Microsoft Word for Mac All Markup reference PDFs (insertions, deletions, formatting revisions, and margin comment cards):

- **OxDocx v1.0:** **`72.52`** raw / **`72.45`** page-fidelity, **`377 / 400 (94.3%)`** exact page count, **`0`** failures (`with_comments_clean: 73.01`, `with_comments_tracking: 68.87`).
- **LibreOffice:** `54.82` (**OxDocx wins 354–0–46** head-to-head).

### Headless Linux Parity & Container Budget

- **Linux vs Windows parity (0 MS fonts):** `92.52%` on clean headless Debian 12 vs `92.54%` on Windows across all 800 documents (Δ `0.02 pp`).
- **512 MiB Read-Only Docker:** `800 / 800` documents rendered with `--read-only --network=none --memory=512m` (`0` OOMs, `0` crashes).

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

# Parallel batch conversion with shared FontStore & JSON metrics
oxdocx --batch --parallel --metrics-json \
  a.docx=a.pdf \
  b.docx=b.pdf

# Export clean human-editable Typst + extracted media
oxdocx --emit-typ-clean output.typ input.docx
```

### 2. Hardened Docker Image (~192 MB Slim / ~140 MB Distroless)

```bash
docker run --rm \
  --read-only \
  --network=none \
  --memory=512m \
  -v "$(pwd):/work" \
  ghcr.io/zuyvladislav/oxdocx:latest \
  /work/input.docx /work/output.pdf
```

Or build locally (100% self-contained open-source Debian fonts, zero proprietary dependencies):

```bash
docker build -t oxdocx:local .
```

### 3. Build from Source (Rust 1.85+ / Edition 2024)

```bash
cargo build --release -p oxdocx --bin oxdocx
cargo test -p oxdocx
```

To build without bundled Typst fonts (smaller binary, uses system or `--font-dir` fonts):

```bash
cargo build --release --no-default-features --features cli -p oxdocx --bin oxdocx
```

### 4. WebAssembly Build

```bash
rustup target add wasm32-unknown-unknown
cargo build --target wasm32-unknown-unknown --profile wasm-release -p oxdocx-wasm
wasm-bindgen --target web --no-typescript --out-dir web/pkg \
  target/wasm32-unknown-unknown/wasm-release/oxdocx_wasm.wasm
```

### 5. AI Agents (MCP Server & Skill)

- **MCP Server:** Zero-dependency Python 3.10+ stdio wrapper in [`mcp/server.py`](mcp/server.py) exposing `oxdocx_convert_pdf`, `oxdocx_batch_convert`, `oxdocx_emit_typst`, and `oxdocx_version`. See [`mcp/README.md`](mcp/README.md).
- **Agent Skill:** Ready-to-use specification in [`skills/oxdocx/SKILL.md`](skills/oxdocx/SKILL.md).

---

## Architecture

```text
  .docx (ZIP / OOXML / Strict OOXML)
       │
       ▼
  oxdocx parser & resolver (crates/oxdocx)
   ├─ styles, numbering, themes, compat modes
   ├─ metric-matched open-font resolver & GDI/portable shaping
   ├─ OMML equations, tables, floating wraps, charts, WMF/EMF
   ├─ RTL/BiDi & CJK docGrid layout model
   └─ Track Changes & margin comment card layout
       │
       ▼
  Patched in-memory Typst layout engine (vendor/typst-layout)
       │
       ▼
  Patched krilla PDF / PDF/A-2b serializer (vendor/krilla)
       │
       ▼
  PDF 1.7 / ISO 19005-2 PDF/A-2b / Clean Typst (.typ)
```

---

## Known Limitations

We prefer transparent trade-offs over marketing claims:
- **Throughput vs lightweight PDF emitters:** On small, simple documents, WordCraft v0.21.0 can be faster (9.4 s vs 14.4 s on Blind 200) because it emits PDF primitives directly without full multi-pass pagination, while OxDocx trades a few milliseconds per document for +14–21 percentage points higher visual fidelity and +15–24 pp higher exact page-count accuracy.
- **Macros, ActiveX, and OLE objects:** VBA macros, live Excel/ActiveX embedded controls, and legacy OLE binaries are not executed; cached preview bitmaps are rendered where present.
- **Exotic 3D WordArt / complex SmartArt diagrams:** Basic SmartArt layouts and DrawingML charts are supported natively; highly customized 3D shaders and legacy VML filters fall back gracefully to clean 2D equivalents.
- **Browser WASM demo font set:** The online demo bundles 21 compact OFL/Apache fonts (~8.3 MB raw) for fast page load; CJK and Arabic/Hebrew documents render best with the CLI or Docker image where Noto/Amiri/CJK open fonts are available.

---

## License & Third-Party Notices

Licensed under the **Apache License, Version 2.0** ([LICENSE](LICENSE)).

OxDocx includes patched vendored copies of `typst-layout` (Apache-2.0) and `krilla` (Apache-2.0 / MIT). Every modified and added file is documented in [NOTICE](NOTICE) in compliance with Apache-2.0 §4(b). No proprietary Microsoft fonts or binaries are included in this repository or its Docker images.
