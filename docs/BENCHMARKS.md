# OxDocx v2.1 Benchmarks & Methodology

This document records the complete benchmark methodology, engine versions, hardware/environment setup, and full quantitative results for **OxDocx v2.1.0 (Pure Rust Direct Layout Engine)** across **1,070 general documents (8,955 pages)**, a **150-document legacy regression suite**, a **22-document non-Word producer suite**, an **extended 300-document open training suite**, and a **400-document All Markup (Track Changes + Margin Comments) suite**.

---

## 1. Test Environment & Engine Versions

All measurements were collected in **December 2026** against Microsoft Word reference PDFs generated on the same host (or Microsoft Word for Mac for the All Markup review suite).

| Engine | Version / Build | Configuration |
| --- | --- | --- |
| **OxDocx v2.1 (Windows Native)** | `v2.1.0` (pure Rust direct layout, 0 Typst) | `--batch --parallel` (host Windows fonts) |
| **OxDocx v2.1 (Open World 73)** | `v2.1.0` (pure Rust direct layout, 0 Typst) | `--pure-rust --batch --parallel --font-dir <73 open fonts>` (**0 Microsoft fonts**) |
| **OxDocx v2.1 (Open 53)** | `v2.1.0` (pure Rust direct layout, 0 Typst) | `--pure-rust --batch --parallel --font-dir <53 open fonts>` (**0 Microsoft fonts**) |
| **OxDocx v2.1 (Headless Linux)** | `v2.1.0` (Debian 12 / Ubuntu, 0 MS fonts) | `--pure-rust` native ELF (`14.55 MiB`) & `512 MiB --read-only --network=none` distroless Docker (`76.1 MB`) |
| **OxDocx v2.0 (previous)** | `v2.0.0` (pure Rust direct layout, 0 Typst) | Previous minor release retained for v2.0 -> v2.1 comparison |
| **OxDocx v1.0 (baseline)** | `v1.0.x` (legacy patched Typst pipeline) | Previous major release retained for v1 -> v2 comparison |
| **WordCraft** | `v0.21.0` (`wordcraft-cli.exe`, windows-x64-portable) | Default CLI conversion (current release as of Dec 2026) |
| **LibreOffice** | `26.2.7.1` (`soffice --headless --convert-to pdf`) | Clean user profile per worker |

---

## 2. Evaluation Metrics

Every candidate PDF is rasterized at **100 DPI** alongside the Microsoft Word reference PDF and scored page-by-page:

- **Ink-F1 (±2 px):** Tolerance-aware F1 overlap of non-white ink pixels between candidate and reference pages (using morphological dilation of radius 2 px at 100 DPI, ≈ 1.44 pt). Extra or missing pages score `0%` on unmatched pages, directly penalizing pagination drift.
- **Exact Pages:** Fraction of documents where `candidate_pages == word_reference_pages`.
- **R1 (Composite Score):** Weighted combination of visual F1, text-line vertical alignment (`dy`), exact page match, and clipping/overlap penalties.
- **All Markup Raw / Page-Fidelity:** Visual similarity across the 400-document Track Changes + Margin Comments suite evaluated against Microsoft Word for Mac reference PDFs.

---

## 3. Blind Holdout Corpora (Strictly Unseen)

Documents in the blind corpora were never inspected, opened, or used during development or tuning; only aggregate metrics were read at evaluation gates.

### 3.1 Blind 200 Suite (200 documents, 1,694 pages)

Covers 9 document classes: floating graphics/wrap, complex tables, multi-column sections, OMML math & footnotes, forms/controls, long structured reports, headers/footers & numbering, CJK & RTL/BiDi scripts, and third-party/Strict OOXML producers (Google Docs, LibreOffice, WPS, Pandoc).

| Engine | Ink-F1 (±2px) | Exact Pages | Δ vs WordCraft v0.21.0 | Δ vs LibreOffice 26.2.7.1 |
| --- | ---: | ---: | ---: | ---: |
| **OxDocx v2.1 (Windows Native)** | **89.98%** | **190 / 200 (95.0%)** | **+19.62 pp** | **+24.89 pp** |
| **OxDocx v2.1 (Open World 73, 0 MS)** | **89.87%** | — | **+19.51 pp** | **+24.78 pp** |
| **OxDocx v2.1 (Open 53, 0 MS)** | **89.75%** | — | **+19.39 pp** | **+24.66 pp** |
| OxDocx v2.0 (Open World 73, 0 MS) | 88.89% | — | +18.53 pp | +23.80 pp |
| OxDocx v2.0 (Windows Native) | 88.30% | — | +17.94 pp | +23.21 pp |
| OxDocx v1.0 (Open World 73, legacy Typst) | 84.68% | 185 / 200 (92.5%) | +14.32 pp | +19.59 pp |
| WordCraft v0.21.0 | 70.36% | 154 / 200 (77.0%) | — | +5.27 pp |
| LibreOffice 26.2.7.1 | 65.09% | 142 / 200 (71.0%) | -5.27 pp | — |

*OxDocx v2.1.0 Blind 200 median page Ink-F1: **99.67%**, low-score pages `<70%`: `229`.*

### 3.2 Real-World Blind 20 Suite (20 documents, 117 pages)

| Engine | Ok | Exact Pages | Ink-F1 (±2px) | Median |
| --- | ---: | ---: | ---: | ---: |
| **OxDocx v2.1** | 20/20 | **20/20 (100.0%)** | **86.84%** | **99.21%** |
| OxDocx v2.0 | 20/20 | 20/20 (100.0%) | 87.38% | — |
| OxDocx v1.0 (Open World 73, legacy Typst) | 20/20 | 18/20 (90.0%) | 82.98% | — |
| WordCraft v0.21.0 | 20/20 | 19/20 (95.0%) | 72.74% | — |
| LibreOffice 26.2.7.1 | 20/20 | 16/20 (80.0%) | 63.49% | — |

---

## 4. Open Evaluation Corpora

### 4.1 9-Category Open Suite (800 documents, 6,947 pages)

| Engine | Ink-F1 (±2px) | Exact Pages | Δ vs WordCraft v0.21.0 | Δ vs LibreOffice 26.2.7.1 |
| --- | ---: | ---: | ---: | ---: |
| **OxDocx v2.1 (Windows Native)** | **95.31%** | **798 / 800 (99.8%)** | **+24.01 pp** | **+27.84 pp** |
| **OxDocx v2.1 (Open World 73, 0 MS)** | **94.94%** | — | **+23.64 pp** | **+27.47 pp** |
| **OxDocx v2.1 (Open 53, 0 MS)** | **94.73%** | — | **+23.43 pp** | **+27.26 pp** |
| OxDocx v2.0 (Windows Native) | 93.98% | — | +22.68 pp | +26.51 pp |
| OxDocx v2.0 (Open World 73, 0 MS) | 93.87% | — | +22.57 pp | +26.40 pp |
| OxDocx v1.0 (Windows Native, legacy Typst) | 92.75% | 799 / 800 (99.9%) | +21.45 pp | +25.28 pp |
| WordCraft v0.21.0 | 71.30% | 603 / 800 (75.4%) | — | +3.83 pp |
| LibreOffice 26.2.7.1 | 67.47% | 579 / 800 (72.4%) | -3.83 pp | — |

*OxDocx v2.1.0 9-Category Open Suite median page Ink-F1: **99.87%**, low-score pages `<70%`: `399`.*

### 4.2 Real-World Public 50 Suite (50 documents, 197 pages)

| Engine | Ink-F1 (±2px) | Exact Pages | Δ vs WordCraft v0.21.0 | Δ vs LibreOffice 26.2.7.1 |
| --- | ---: | ---: | ---: | ---: |
| **OxDocx v2.1 (Windows Native)** | **97.70%** | **50 / 50 (100.0%)** | **+17.39 pp** | **+26.15 pp** |
| OxDocx v2.0 (Windows Native) | 96.09% | — | +15.78 pp | +24.54 pp |
| OxDocx v2.0 (Open World 73, 0 MS) | 95.93% | — | +15.62 pp | +24.38 pp |
| OxDocx v1.0 (Windows Native, legacy Typst) | 95.19% | 50 / 50 (100.0%) | +14.88 pp | +23.64 pp |
| WordCraft v0.21.0 | 80.31% | 46 / 50 (92.0%) | — | +8.76 pp |
| LibreOffice 26.2.7.1 | 71.55% | 42 / 50 (84.0%) | -8.76 pp | — |

*OxDocx v2.1.0 Real-World Public 50 median page Ink-F1: **99.89%**, low-score pages `<70%`: `2`.*

### 4.3 Additional Open Suites & Regression Gates

- **Legacy 150 Regression Gate (150 documents):** **150 / 150 (100.0%)** exact pages, **94.55%** Ink-F1 (median **99.91%**, composite **R1 93.87%** vs v2.0 `149 / 150`, R1 `91.02%`).
- **Non-Word Producers Suite (22 documents — Google Docs, LibreOffice, WPS, Pandoc, Strict OOXML):** **99.17%** Ink-F1, **22 / 22 (100.0%)** exact pages, `<70% = 0`.
- **Extended Open Suite (281 scored documents):** **88.72%** Ink-F1, **272 / 281 (96.8%)** exact pages, median **99.42%**.

---

## 5. Track Changes & Margin Comments Suite (400 Documents)

A dedicated 400-document review benchmark comparing All Markup PDFs (`--revisions markup --comments margin`) against Microsoft Word for Mac reference renders across four subsets: clean contracts, tracked changes without comments, clean documents with margin comments, and tracked changes combined with margin comments.

| Engine | Overall Raw / PF | Exact Pages | `clean` | `track_no_comm` | `with_comm_clean` | `with_comm_track` |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| **OxDocx v2.1.0 (pure Rust)** | **79.90 / 79.83** | **388 / 400** | **83.41 / 83.38** | **77.69 / 77.50** | **80.96 / 80.93** | **77.56 / 77.51** |
| OxDocx v2.0.0 (pure Rust) | 77.38 / 77.28 | 400 scored | — | — | — | — |
| OxDocx v1.0 (Wave 71, legacy Typst) | 76.09 / 76.06 | 393 / 400 | 80.47 | 73.52 | 76.61 | 73.67 |
| OxDocx v1.0.0 (initial release) | 72.52 / 72.45 | 377 / 400 | 76.73 | 71.45 | 73.02 | 68.87 |
| LibreOffice | 54.82 | — | — | — | — | — |

*OxDocx v2.1.0 All Markup median: **82.29**, `0` failures (`400 / 400` scored). Versus `jubarte-0.12.0` (`79.93` overall): `-0.03` raw overall (virtual parity), leading in 3 of 4 modes (`tracking_without_comments`, `with_comments_clean` `+1.25`, `with_comments_tracking` `+0.44`).*

---

## 6. Performance, Binary Size & Headless Linux Verification

Removing Typst and `comemo` in v2 eliminated intermediate markup generation, AST parsing, VM evaluation, and global memoization overhead:

| Metric | OxDocx v1.0 (Typst) | OxDocx v2.0 (Direct Rust) | OxDocx v2.1.0 (Direct Rust) |
| --- | ---: | ---: | ---: |
| **Dependency graph (`typst`/`comemo`)** | Vendored `typst-layout` + `typst` + `comemo` | **0 crates** | **0 crates** |
| **Linux `x86_64` release ELF (stripped)** | ~44–53 MB | 13.84 MiB (14.51 MB) | **14.55 MiB (15.26 MB)** |
| **Windows `x86_64` release EXE** | ~55.6 MiB | 14.74 MiB (15.46 MB) | **15.64 MiB (16.40 MB)** |
| **Distroless Docker (`512 MiB` RO, 24 fonts)** | ~140–230 MB | 73.7 MB | **76.1 MB** |
| **Engine cold initialization** | ~150–400 ms | 1.4–16.9 ms | **1.4–16.9 ms** |
| **Batch rendering throughput** | ~130–155 pages/s | 250–530 pages/s | **250–530 pages/s** |

### Headless Linux & Container Checks (v2.1.0)

| Check | Environment | Result |
| --- | --- | --- |
| Linux headless unit tests | Clean Linux `x86_64`, zero MS fonts, `RUSTFLAGS="-D warnings"` | **589 / 589 passed**, 0 warnings |
| Windows native unit tests | Windows `x86_64`, `RUSTFLAGS="-D warnings"` | **591 / 591 passed**, 0 warnings |
| Distroless 512 MiB RO smoke tests | `gcr.io/distroless/cc-debian12:nonroot`, `--read-only --network=none --memory=512m` | **3 / 3 passed** (basic PDF `11.4 ms`, All Markup `5.0 ms`, PDF/A-2b `11.2 ms`) |
| Dynamic linking (`ldd`) | Linux `x86_64` release ELF | `libc.so.6`, `libm.so.6`, `libgcc_s.so.1` only |
