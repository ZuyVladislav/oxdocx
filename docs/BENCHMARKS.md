# OxDocx v2.0 Benchmarks & Methodology

This document records the complete benchmark methodology, engine versions, hardware/environment setup, and full quantitative results for **OxDocx v2.0 (Pure Rust Direct Layout Engine)** across **1,070 general documents (8,955 pages)**, a **150-document legacy regression suite**, and a **400-document All Markup (Track Changes + Margin Comments) suite**.

---

## 1. Test Environment & Engine Versions

All measurements were collected in **December 2026** against Microsoft Word reference PDFs generated on the same host (or Microsoft Word for Mac for the All Markup review suite).

| Engine | Version / Build | Configuration |
| --- | --- | --- |
| **OxDocx v2.0 (Windows Native)** | `v2.0.0` (pure Rust direct layout, 0 Typst) | `--batch --parallel` (host Windows fonts) |
| **OxDocx v2.0 (Open World 73)** | `v2.0.0` (pure Rust direct layout, 0 Typst) | `--pure-rust --batch --parallel --font-dir <73 open fonts>` (**0 Microsoft fonts**) |
| **OxDocx v2.0 (Open 53)** | `v2.0.0` (pure Rust direct layout, 0 Typst) | `--pure-rust --batch --parallel --font-dir <53 open fonts>` (**0 Microsoft fonts**) |
| **OxDocx v2.0 (Headless Linux)** | `v2.0.0` (Debian 12 / Ubuntu, 0 MS fonts) | `--pure-rust` native ELF (~13.8 MiB) & `512 MiB --read-only --network=none` distroless Docker (~68–74 MB) |
| **OxDocx v1.0 (baseline)** | `v1.0.x` (legacy patched Typst pipeline) | Previous major release retained for direct v1 -> v2 comparison |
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

| Engine | Ink-F1 (±2px) | Δ vs WordCraft v0.21.0 | Δ vs LibreOffice 26.2.7.1 |
| --- | ---: | ---: | ---: |
| **OxDocx v2.0 (Open World 73, 0 MS)** | **88.89%** | **+18.53 pp** | **+23.80 pp** |
| **OxDocx v2.0 (Open 53, 0 MS)** | **88.79%** | **+18.43 pp** | **+23.70 pp** |
| **OxDocx v2.0 (Windows Native)** | **88.30%** | **+17.94 pp** | **+23.21 pp** |
| OxDocx v1.0 (Open World 73, legacy Typst) | 84.68% | +14.32 pp | +19.59 pp |
| OxDocx v1.0 (Windows Native, legacy Typst) | 84.65% | +14.29 pp | +19.56 pp |
| WordCraft v0.21.0 | 70.36% | — | +5.27 pp |
| LibreOffice 26.2.7.1 | 65.09% | -5.27 pp | — |

### 3.2 Real-World Blind 20 Suite (20 documents, 117 pages)

| Engine | Ok | Exact Pages | Ink-F1 (±2px) |
| --- | ---: | ---: | ---: |
| **OxDocx v2.0** | 20/20 | **20/20 (100.0%)** | **87.38%** |
| OxDocx v1.0 (Open World 73, legacy Typst) | 20/20 | 18/20 (90.0%) | 82.98% |
| OxDocx v1.0 (Windows Native, legacy Typst) | 20/20 | 18/20 (90.0%) | 82.82% |
| WordCraft v0.21.0 | 20/20 | 19/20 (95.0%) | 72.74% |
| LibreOffice 26.2.7.1 | 20/20 | 16/20 (80.0%) | 63.49% |

---

## 4. Open Evaluation Corpora

### 4.1 9-Category Open Suite (800 documents, 6,947 pages)

| Engine | Ink-F1 (±2px) | Δ vs WordCraft v0.21.0 | Δ vs LibreOffice 26.2.7.1 |
| --- | ---: | ---: | ---: |
| **OxDocx v2.0 (Windows Native)** | **93.98%** | **+22.68 pp** | **+26.51 pp** |
| **OxDocx v2.0 (Open World 73, 0 MS)** | **93.87%** | **+22.57 pp** | **+26.40 pp** |
| **OxDocx v2.0 (Open 53, 0 MS)** | **93.66%** | **+22.36 pp** | **+26.19 pp** |
| OxDocx v1.0 (Windows Native, legacy Typst) | 92.75% | +21.45 pp | +25.28 pp |
| OxDocx v1.0 (Open World 73, legacy Typst) | 92.63% | +21.33 pp | +25.16 pp |
| WordCraft v0.21.0 | 71.30% | — | +3.83 pp |
| LibreOffice 26.2.7.1 | 67.47% | -3.83 pp | — |

### 4.2 Real-World Public 50 Suite (50 documents, 197 pages)

| Engine | Ink-F1 (±2px) | Δ vs WordCraft v0.21.0 | Δ vs LibreOffice 26.2.7.1 |
| --- | ---: | ---: | ---: |
| **OxDocx v2.0 (Windows Native)** | **96.09%** | **+15.78 pp** | **+24.54 pp** |
| **OxDocx v2.0 (Open World 73, 0 MS)** | **95.93%** | **+15.62 pp** | **+24.38 pp** |
| **OxDocx v2.0 (Open 53, 0 MS)** | **95.40%** | **+15.09 pp** | **+23.85 pp** |
| OxDocx v1.0 (Windows Native, legacy Typst) | 95.19% | +14.88 pp | +23.64 pp |
| OxDocx v1.0 (Open World 73, legacy Typst) | 95.13% | +14.82 pp | +23.58 pp |
| WordCraft v0.21.0 | 80.31% | — | +8.76 pp |
| LibreOffice 26.2.7.1 | 71.55% | -8.76 pp | — |

### 4.3 Legacy 150 Regression Gate (150 documents)

- **OxDocx v2.0:** `149 / 150` pass, composite **R1 `91.02%`** (Windows) / **`90.64%`** (Open).

---

## 5. Track Changes & Margin Comments Suite (400 Documents)

A dedicated 400-document review benchmark comparing All Markup PDFs (`--revisions markup --comments margin`) against Microsoft Word for Mac reference renders across four subsets: clean contracts, tracked changes without comments, clean documents with margin comments, and tracked changes combined with margin comments.

| Engine | Raw Score | Page-Fidelity | Scored / Failures |
| --- | ---: | ---: | ---: |
| **OxDocx v2.0 (pure Rust)** | **77.38** | **77.28** | **400 / 400 (0 fail)** |
| OxDocx v1.0 (Wave 71, legacy Typst) | 76.09 | 76.06 | 400 / 400 (0 fail) |
| OxDocx v1.0.0 (initial release) | 72.52 | 72.45 | 400 / 400 (0 fail) |
| LibreOffice | 54.82 | — | — |

---

## 6. Performance, Binary Size & Headless Linux Verification

Removing Typst and `comemo` in v2.0 eliminated intermediate markup generation, AST parsing, VM evaluation, and global memoization overhead:

| Metric | OxDocx v1.0 (Typst) | OxDocx v2.0 (Direct Rust) | Improvement |
| --- | ---: | ---: | ---: |
| **Dependency graph (`typst`/`comemo`)** | Vendored `typst-layout` + `typst` + `comemo` | **0 crates** | **100% pure Rust** |
| **Linux `x86_64` release ELF (stripped)** | ~44–53 MB | **13.84 MiB (14.51 MB)** | **-70%** |
| **Windows `x86_64` release EXE** | ~55.6 MiB | **14.74 MiB (15.46 MB)** | **-74%** |
| **Distroless Docker (`512 MiB` RO, 24+ fonts)** | ~140–230 MB | **~68–74 MB** | **-68%** |
| **Engine cold initialization** | ~150–400 ms | **1.4–16.9 ms** | **~20× faster** |
| **Batch rendering throughput** | ~130–155 pages/s | **250–530 pages/s** | **~2–3.5× faster** |

### Headless Linux & Container Checks (v2.0.0)

| Check | Environment | Result |
| --- | --- | --- |
| Linux headless unit tests | Clean Linux `x86_64`, zero MS fonts, `RUSTFLAGS="-D warnings"` | **476 / 476 passed**, 0 warnings |
| Distroless 512 MiB RO smoke tests | `gcr.io/distroless/cc-debian12:nonroot`, `--read-only --network=none --memory=512m` | **3 / 3 passed** (basic PDF `4.1 ms`, All Markup `5.4 ms`, PDF/A-2b `4.2 ms`) |
| Dynamic linking (`ldd`) | Linux `x86_64` release ELF | `libc.so.6` (`<= GLIBC_2.35`), `libm.so.6`, `libgcc_s.so.1` only |
