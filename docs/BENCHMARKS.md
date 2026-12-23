# OxDocx v2.3 Benchmarks & Methodology

This document records the complete benchmark methodology, engine versions, hardware/environment setup, and quantitative results for **OxDocx v2.3.0 (Pure Rust Direct Layout Engine)** alongside the previous **v2.2.0** full breakdown across **1,070 general documents (8,955 pages)**, a **150-document legacy regression suite**, a **22-document non-Word producer suite**, an **extended 300-document open training suite**, the **400-document NDB-400 All Markup suite**, and **NDB `convert_1000` (edition 2026-12, 1,000 documents / 5,429 pages)**.

---

## 1. Test Environment & Engine Versions

All measurements were collected in **December 2026** against Microsoft Word reference PDFs generated on the same host (or Microsoft Word for Mac for the All Markup review suites).

| Engine | Version / Build | Configuration |
| --- | --- | --- |
| **OxDocx v2.3 (Windows Native)** | `v2.3.0` (pure Rust direct layout, 0 Typst) | `--batch --parallel` (host Windows fonts) |
| **OxDocx v2.3 (Open World 73)** | `v2.3.0` (pure Rust direct layout, 0 Typst) | `--pure-rust --batch --parallel --font-dir <73 open fonts>` (**0 Microsoft fonts**) |
| **OxDocx v2.3 (Headless Linux)** | `v2.3.0` (Debian 12 / Ubuntu, 0 MS fonts) | `--pure-rust` native ELF (`14.60 MiB`) & `512 MiB --read-only --network=none` distroless Docker (`80.5 MB`, 60 open fonts) |
| **OxDocx v2.2 (previous)** | `v2.2.0` (pure Rust direct layout, 0 Typst) | Previous minor release retained for v2.2 -> v2.3 comparison |
| **OxDocx v2.1 (previous)** | `v2.1.0` (pure Rust direct layout, 0 Typst) | Previous minor release retained for v2.1 -> v2.2 comparison |
| **OxDocx v2.0 (previous)** | `v2.0.0` (pure Rust direct layout, 0 Typst) | Initial direct layout release retained for progression comparison |
| **OxDocx v1.0 (baseline)** | `v1.0.x` (legacy patched Typst pipeline) | Previous major release retained for v1 -> v2 comparison |
| **WordCraft** | `v0.21.0` (general) / `0.19.1` (NDB `convert_1000`) | Default CLI conversion |
| **LibreOffice** | `26.2.7.1` (general) / `26.8.3` (NDB `convert_1000`) | Clean user profile per worker |

---

## 2. Evaluation Metrics

Every candidate PDF is rasterized at **100 DPI** alongside the Microsoft Word reference PDF and scored page-by-page:

- **Ink-F1 (±2 px):** Tolerance-aware F1 overlap of non-white ink pixels between candidate and reference pages (using morphological dilation of radius 2 px at 100 DPI, ≈ 1.44 pt). Extra or missing pages score `0%` on unmatched pages, directly penalizing pagination drift.
- **Exact Pages:** Fraction of documents where `candidate_pages == word_reference_pages`.
- **All Markup Raw / Page-Fidelity:** Visual similarity across the NDB Track Changes + Margin Comments suites evaluated against Microsoft Word for Mac reference PDFs.

---

## 3. Blind Holdout Corpora (Strictly Unseen)

Documents in the blind corpora were never inspected, opened, or used during development or tuning; only aggregate metrics were read at evaluation gates.

### 3.1 Blind 200 Suite (200 documents, 1,694 pages)

Covers 9 document classes: floating graphics/wrap, complex tables, multi-column sections, OMML math & footnotes, forms/controls, long structured reports, headers/footers & numbering, CJK & RTL/BiDi scripts, and third-party/Strict OOXML producers (Google Docs, LibreOffice, WPS, Pandoc).

| Engine | Ink-F1 (±2px) | Exact Pages | Δ vs WordCraft v0.21.0 | Δ vs LibreOffice 26.2.7.1 |
| --- | ---: | ---: | ---: | ---: |
| **OxDocx v2.3 (Windows Native)** | **90.33%** | — | **+19.97 pp** | **+25.24 pp** |
| **OxDocx v2.3 (Open World 73, 0 MS)** | **90.00%** | — | **+19.64 pp** | **+24.91 pp** |
| OxDocx v2.2 (Windows Native) | 90.30% | 191 / 200 (95.5%) | +19.94 pp | +25.21 pp |
| OxDocx v2.2 (Open World 73, 0 MS) | 89.97% | 190 / 200 (95.0%) | +19.61 pp | +24.88 pp |
| OxDocx v2.2 (Open 53, 0 MS) | 89.85% | 190 / 200 (95.0%) | +19.49 pp | +24.76 pp |
| OxDocx v2.1 (Windows Native) | 89.98% | 190 / 200 (95.0%) | +19.62 pp | +24.89 pp |
| OxDocx v2.1 (Open World 73, 0 MS) | 89.87% | — | +19.51 pp | +24.78 pp |
| OxDocx v2.1 (Open 53, 0 MS) | 89.75% | — | +19.39 pp | +24.66 pp |
| OxDocx v2.0 (Open World 73, 0 MS) | 88.89% | — | +18.53 pp | +23.80 pp |
| OxDocx v1.0 (Open World 73, legacy Typst) | 84.68% | 185 / 200 (92.5%) | +14.32 pp | +19.59 pp |
| WordCraft v0.21.0 | 70.36% | 154 / 200 (77.0%) | — | +5.27 pp |
| LibreOffice 26.2.7.1 | 65.09% | 142 / 200 (71.0%) | -5.27 pp | — |

*OxDocx v2.2.0 Blind 200 median page Ink-F1: **99.70%**, low-score pages `<70%`: `223` (down from `229` in v2.1.0).*

### 3.2 Real-World Blind 20 Suite (20 documents, 117 pages)

| Engine | Ok | Exact Pages | Ink-F1 (±2px) | Median |
| --- | ---: | ---: | ---: | ---: |
| **OxDocx v2.2** | 20/20 | **20/20 (100.0%)** | **86.84%** | **99.21%** |
| OxDocx v2.1 | 20/20 | 20/20 (100.0%) | 86.84% | 99.21% |
| OxDocx v2.0 | 20/20 | 20/20 (100.0%) | 87.38% | — |
| OxDocx v1.0 (Open World 73, legacy Typst) | 20/20 | 18/20 (90.0%) | 82.98% | — |
| WordCraft v0.21.0 | 20/20 | 19/20 (95.0%) | 72.74% | — |
| LibreOffice 26.2.7.1 | 20/20 | 16/20 (80.0%) | 63.49% | — |

---

## 4. Open Evaluation Corpora

### 4.1 9-Category Open Suite (800 documents, 6,947 pages)

| Engine | Ink-F1 (±2px) | Exact Pages | Δ vs WordCraft v0.21.0 | Δ vs LibreOffice 26.2.7.1 |
| --- | ---: | ---: | ---: | ---: |
| **OxDocx v2.3 (Windows Native)** | **95.55%** | — | **+24.25 pp** | **+28.08 pp** |
| OxDocx v2.2 (Windows Native) | 95.41% | 798 / 800 (99.8%) | +24.11 pp | +27.94 pp |
| OxDocx v2.2 (Open World 73, 0 MS) | 95.04% | 795 / 800 (99.4%) | +23.74 pp | +27.57 pp |
| OxDocx v2.2 (Open 53, 0 MS) | 94.83% | 796 / 800 (99.5%) | +23.53 pp | +27.36 pp |
| OxDocx v2.1 (Windows Native) | 95.31% | 798 / 800 (99.8%) | +24.01 pp | +27.84 pp |
| OxDocx v2.0 (Windows Native) | 93.98% | — | +22.68 pp | +26.51 pp |
| OxDocx v1.0 (Windows Native, legacy Typst) | 92.75% | 799 / 800 (99.9%) | +21.45 pp | +25.28 pp |
| WordCraft v0.21.0 | 71.30% | 603 / 800 (75.4%) | — | +3.83 pp |
| LibreOffice 26.2.7.1 | 67.47% | 579 / 800 (72.4%) | -3.83 pp | — |

*OxDocx v2.2.0 9-Category Open Suite median page Ink-F1: **99.88%**, low-score pages `<70%`: `390` (down from `399` in v2.1.0).*

### 4.2 Real-World Public 50 Suite (50 documents, 197 pages)

| Engine | Ink-F1 (±2px) | Exact Pages | Δ vs WordCraft v0.21.0 | Δ vs LibreOffice 26.2.7.1 |
| --- | ---: | ---: | ---: | ---: |
| **OxDocx v2.2 (Windows Native)** | **97.71%** | **50 / 50 (100.0%)** | **+17.40 pp** | **+26.16 pp** |
| OxDocx v2.1 (Windows Native) | 97.70% | 50 / 50 (100.0%) | +17.39 pp | +26.15 pp |
| OxDocx v2.0 (Windows Native) | 96.09% | — | +15.78 pp | +24.54 pp |
| OxDocx v1.0 (Windows Native, legacy Typst) | 95.19% | 50 / 50 (100.0%) | +14.88 pp | +23.64 pp |
| WordCraft v0.21.0 | 80.31% | 46 / 50 (92.0%) | — | +8.76 pp |
| LibreOffice 26.2.7.1 | 71.55% | 42 / 50 (84.0%) | -8.76 pp | — |

*OxDocx v2.2.0 Real-World Public 50 median page Ink-F1: **99.91%**, low-score pages `<70%`: `2`.*

### 4.3 Additional Open Suites & Regression Gates

- **Legacy 150 Regression Gate (150 documents):** **150 / 150 (100.0%)** exact pages, **94.46%** Ink-F1 (median **99.91%**; subset breakdown: `BLIND50` `94.40%`, `HOLDOUT24` `96.31%`, `CORPUS12` `94.96%`, `MEGA64` `93.60%`).
- **Non-Word Producers Suite (22 documents — Google Docs, LibreOffice, WPS, Pandoc, Strict OOXML):** **99.17%** Ink-F1, **22 / 22 (100.0%)** exact pages, `<70% = 0`.
- **Extended Open Training Suite (`OPEN_TRAIN_300`):** **OxDocx v2.3.0** achieves **90.07%** (**+1.19 pp** over v2.2.0 `88.88%`, `272 / 281` exact pages, median `99.45%`).

---

## 5. Track Changes & Margin Comments Suites

### 5.1 NDB-400 (400 Documents, All Markup)

Evaluated with `--direct-layout --revisions markup --comments margin` against Microsoft Word for Mac reference renders across four subsets:

| Engine | Overall Raw / PF | Exact Pages | `clean` | `track_no_comm` | `with_comm_clean` | `with_comm_track` |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| **OxDocx v2.3.0 (pure Rust)** | **79.989 raw** | — | — | — | — | — |
| OxDocx v2.2.0 (pure Rust) | 79.98 / 79.91 | 388 / 400 | 83.57 / 83.54 | 77.81 / 77.63 | 80.96 / 80.93 | 77.58 / 77.53 |
| OxDocx v2.1.0 (pure Rust) | 79.90 / 79.83 | 388 / 400 | 83.41 / 83.38 | 77.69 / 77.50 | 80.96 / 80.93 | 77.56 / 77.51 |
| OxDocx v2.0.0 (pure Rust) | 77.38 / 77.28 | 400 scored | — | — | — | — |
| OxDocx v1.0 (Wave 71, legacy Typst) | 76.09 / 76.06 | 393 / 400 | 80.47 | 73.52 | 76.61 | 73.67 |
| LibreOffice | 54.82 | — | — | — | — | — |

*OxDocx v2.3.0 NDB-400 verified raw score: **`79.989`** (above `jubarte-0.12.0` `79.93`). Previous full v2.2.0 breakdown: `79.9813 raw / 79.9069 pf`, `0` failures.*

### 5.2 NDB `convert_1000` (Edition 2026-12, 1,000 Documents, 5,429 Pages)

Evaluated with CUDA scoring across 1,000 documents (`0` failures). **OxDocx v2.3.0 overall verified raw score: `76.526`**. Previous v2.2.0 full breakdown retained below:

| Subset | Docs | OxDocx v2.2.0 Raw | Notes |
| --- | ---: | ---: | --- |
| **Overall** | **1,000** | **76.52 raw / 76.34 pf** (`76.519 / 76.335`) | **941 / 1,000 exact pages**, `0` failures |
| `clean` | 442 | 79.18 | — |
| `tracking_without_comments` | 436 | 73.39 | — |
| `with_comments_clean` | 26 | **81.92** | **#1 overall (`+4.06` vs `jubarte-0.21.0`)** |
| `with_comments_tracking` | 96 | **77.02** | **#1 overall (`+1.50` vs `jubarte-0.21.0`)** |

| Head-to-Head vs Competitor (raw) | Mean Δ | Wins–Losses |
| --- | ---: | ---: |
| LibreOffice 26.8.3 | **+17.72** | 913W–87L |
| rdocx 0.18.0 | **+15.77** | 904W–92L |
| WordCraft 0.19.1 | **+15.38** | 840W–159L |
| ONLYOFFICE 10.0 | **+10.51** | 807W–192L |
| docxide 0.23.2 | **+3.79** | 658W–342L |
| jubarte-0.21.0 | -1.83 | 479W–520L |
| docx-editor 2.42.1 | -2.91 | 320W–679L |

---

## 6. Performance, Binary Size & Headless Linux Verification

Removing Typst and `comemo` in v2 eliminated intermediate markup generation, AST parsing, VM evaluation, and global memoization overhead:

| Metric | OxDocx v1.0 (Typst) | OxDocx v2.1.0 | OxDocx v2.2.0 | OxDocx v2.3.0 |
| --- | ---: | ---: | ---: | ---: |
| **Dependency graph (`typst`/`comemo`)** | Vendored Typst + `comemo` | **0 crates** | **0 crates** | **0 crates** |
| **Linux `x86_64` release ELF (stripped)** | ~44–53 MB | 14.55 MiB | 14.58 MiB (15.29 MB) | **14.60 MiB (15.30 MB)** |
| **Windows `x86_64` release EXE** | ~55.6 MiB | 15.64 MiB | 15.68 MiB (16.44 MB) | **15.70 MiB (16.47 MB)** |
| **Distroless Docker (`512 MiB` RO)** | ~140–230 MB | 76.1 MB | 74.3 MB | **80.5 MB (60 fonts)** |
| **Engine cold initialization** | ~150–400 ms | 1.4–16.9 ms | 1.4–16.9 ms | **1.4–16.9 ms** |
| **Batch rendering throughput** | ~130–155 pages/s | 250–530 pages/s | 250–530 pages/s | **250–530 pages/s** |

### Headless Linux & Container Checks (v2.3.0)

| Check | Environment | Result |
| --- | --- | --- |
| Linux headless unit tests | Clean Linux `x86_64`, zero MS fonts, `RUSTFLAGS="-D warnings"` | **644 / 644 passed** (`630` lib + `14` bin), 0 warnings |
| Windows native unit tests | Windows `x86_64`, `RUSTFLAGS="-D warnings"` | **646 / 646 passed** (`632` lib + `14` bin), 0 warnings |
| Distroless 512 MiB RO smoke tests | `gcr.io/distroless/cc-debian12:nonroot`, `--read-only --network=none --memory=512m` | **3 / 3 passed** (basic `402.7 ms`, All Markup `285.0 ms`, PDF/A-2b `294.3 ms`) |
| Dynamic linking (`ldd`) | Linux `x86_64` release ELF | `libc.so.6`, `libm.so.6`, `libgcc_s.so.1` only |
