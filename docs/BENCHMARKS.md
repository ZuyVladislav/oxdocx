# OxDocx v1.0 Benchmarks & Methodology

This document records the complete benchmark methodology, engine versions, hardware/environment setup, and full quantitative results across **1,070 general documents (8,955 pages)** and a **400-document All Markup (Track Changes + Margin Comments) suite**.

---

## 1. Test Environment & Engine Versions

All measurements were collected in **December 2026** against Microsoft Word reference PDFs generated on the same host (or Microsoft Word for Mac for the All Markup review suite).

| Engine | Version / Build | Configuration |
| --- | --- | --- |
| **OxDocx (Windows Native)** | `v1.0.0` (release, Rust edition 2024) | `--batch --parallel` (host Windows fonts) |
| **OxDocx (Open World 73)** | `v1.0.0` (release) | `--pure-rust --batch --parallel --font-dir <73 open fonts>` (**0 Microsoft fonts**) |
| **OxDocx (Open 53)** | `v1.0.0` (release) | `--pure-rust --batch --parallel --font-dir <53 open fonts>` (**0 Microsoft fonts**) |
| **OxDocx (Headless Linux)** | `v1.0.0` (release, Debian 12 Bookworm) | `--pure-rust` inside clean Linux VM and `512 MiB --read-only --network=none` Docker |
| **WordCraft** | `v0.21.0` (`wordcraft-cli.exe`, windows-x64-portable) | Default CLI conversion (latest release as of Dec 2026) |
| **LibreOffice** | `26.2.7.1` (`soffice --headless --convert-to pdf`) | Clean user profile per worker |

---

## 2. Evaluation Metrics

Every candidate PDF is rasterized at **100 DPI** alongside the Microsoft Word reference PDF and scored page-by-page:

- **Ink-F1 (±2 px):** Tolerance-aware F1 overlap of non-white ink pixels between candidate and reference pages (using morphological dilation of radius 2 px at 100 DPI, ≈ 1.44 pt). Extra or missing pages score `0%` on unmatched pages, directly penalizing pagination drift.
- **Ink-F1 (±1 px):** Stricter sub-point pixel alignment metric (≈ 0.72 pt tolerance).
- **Exact Pages:** Fraction of documents where `candidate_pages == word_reference_pages`.
- **R1 (Composite Score):** Weighted combination of visual F1, text-line vertical alignment (`dy`), exact page match, and clipping/overlap penalties.
- **Head-to-Head (W–T–L):** Per-document wins, ties (|Δ| < 0.05 pp), and losses on Ink-F1 (±2 px).

---

## 3. Blind Holdout Corpora (Strictly Unseen)

Documents in the blind corpora were never inspected, opened, or used during development or tuning; only aggregate metrics were read at evaluation gates.

### 3.1 Blind 200 Suite (200 documents, 1,694 pages)

Covers 9 document classes: floating graphics/wrap, complex tables, multi-column sections, OMML math & footnotes, forms/controls, long structured reports, headers/footers & numbering, CJK & RTL/BiDi scripts, and third-party/Strict OOXML producers (Google Docs, LibreOffice, WPS, Pandoc).

| Engine | Ok | Exact Pages | Ink-F1 (±2px) | Median F1 | Ink-F1 (±1px) | R1 | Time |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **OxDocx v1.0 (Open World 73, 0 MS)** | 200/200 | **185/200 (92.50%)** | **84.66%** | **96.23%** | 79.49% | **83.48%** | 14.4 s |
| **OxDocx v1.0 (Windows Native)** | 200/200 | 184/200 (92.00%) | **84.63%** | **96.17%** | **79.87%** | 83.42% | 16.9 s |
| **OxDocx v1.0 (Open 53, 0 MS)** | 200/200 | 184/200 (92.00%) | 84.44% | 95.93% | — | 81.82% | 14.7 s |
| WordCraft v0.21.0 | 200/200 | 154/200 (77.00%) | 70.36% | 79.21% | 65.47% | 76.44% | **9.4 s** |
| LibreOffice 26.2.7.1 | 200/200 | 142/200 (71.00%) | 65.09% | 64.80% | 58.86% | 66.02% | 59.9 s |

**Head-to-Head on Blind 200 (Ink-F1 ±2px):**
- `OxDocx (Win)` vs `WordCraft v0.21.0`: **108 W – 4 T – 88 L** (`+14.27 pp` mean F1, `+15.0 pp` exact pages)
- `OxDocx (Open 73)` vs `WordCraft v0.21.0`: **108 W – 3 T – 89 L** (`+14.30 pp` mean F1, `+15.5 pp` exact pages)
- `OxDocx (Win)` vs `LibreOffice 26.2.7.1`: **129 W – 4 T – 67 L** (`+19.54 pp` mean F1, `+21.0 pp` exact pages)
- `OxDocx (Open 73)` vs `LibreOffice 26.2.7.1`: **130 W – 3 T – 67 L** (`+19.57 pp` mean F1, `+21.5 pp` exact pages)

### 3.2 Real-World Blind 20 Suite (20 documents, 117 pages)

| Engine | Ok | Exact Pages | Ink-F1 (±2px) | Time |
| --- | ---: | ---: | ---: | ---: |
| **OxDocx v1.0 (Open World 73, 0 MS)** | 20/20 | 18/20 (90.0%) | **82.92%** | **0.59 s** |
| **OxDocx v1.0 (Open 53, 0 MS)** | 20/20 | 18/20 (90.0%) | 82.88% | 0.56 s |
| **OxDocx v1.0 (Windows Native)** | 20/20 | 18/20 (90.0%) | 82.71% | 1.32 s |
| WordCraft v0.21.0 | 20/20 | **19/20 (95.0%)** | 72.74% | 1.30 s |
| LibreOffice 26.2.7.1 | 20/20 | 16/20 (80.0%) | 63.49% | 16.78 s |

**Head-to-Head:** `OxDocx (Win)` vs `WordCraft v0.21.0`: **13 W – 1 T – 6 L**; vs `LibreOffice 26.2.7.1`: **17 W – 0 T – 3 L**.

---

## 4. Open Evaluation Corpora

### 4.1 9-Category Open Suite (800 documents, 6,947 pages)

| Engine | Ok | Exact Pages | Ink-F1 (±2px) | Median F1 | Ink-F1 (±1px) | R1 | Clips | Time |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **OxDocx v1.0 (Windows Native)** | 800/800 | **799/800 (99.88%)** | **92.66%** | **98.62%** | **88.66%** | **90.84%** | **0** | 52.0 s |
| **OxDocx v1.0 (Open World 73, 0 MS)** | 800/800 | **799/800 (99.88%)** | **92.54%** | **98.40%** | 87.94% | 89.91% | **0** | 44.9 s |
| **OxDocx v1.0 (Open 53, 0 MS)** | 800/800 | **799/800 (99.88%)** | 92.34% | 98.20% | — | 88.54% | **0** | 46.5 s |
| WordCraft v0.21.0 | 800/800 | 603/800 (75.38%) | 71.30% | 83.33% | 66.57% | 75.16% | 32 | **38.5 s** |
| LibreOffice 26.2.7.1 | 796/800 | 579/800 (72.38%) | 67.47% | 71.33% | 61.70% | 70.59% | 16 | 801.1 s |

**Head-to-Head on 800-Doc Suite (Ink-F1 ±2px):**
- `OxDocx (Win)` vs `WordCraft v0.21.0`: **545 W – 19 T – 236 L** (`+21.36 pp` F1, `+24.5 pp` exact pages)
- `OxDocx (Open 73)` vs `WordCraft v0.21.0`: **537 W – 18 T – 245 L**
- `OxDocx (Win)` vs `LibreOffice 26.2.7.1`: **631 W – 12 T – 157 L** (`+25.19 pp` F1, `15.4×` faster)
- `OxDocx (Open 73)` vs `LibreOffice 26.2.7.1`: **625 W – 13 T – 162 L** (`17.8×` faster)

### 4.2 Real-World Public 50 Suite (50 documents, 197 pages)

| Engine | Ok | Exact Pages | Ink-F1 (±2px) | Time |
| --- | ---: | ---: | ---: | ---: |
| **OxDocx v1.0 (Windows Native)** | 50/50 | **50/50 (100.0%)** | **95.14%** | 2.74 s |
| **OxDocx v1.0 (Open World 73, 0 MS)** | 50/50 | **50/50 (100.0%)** | **95.06%** | 1.26 s |
| **OxDocx v1.0 (Open 53, 0 MS)** | 50/50 | **50/50 (100.0%)** | 94.57% | **1.14 s** |
| WordCraft v0.21.0 | 50/50 | 46/50 (92.0%) | 80.31% | 1.97 s |
| LibreOffice 26.2.7.1 | 50/50 | 42/50 (84.0%) | 71.55% | 25.28 s |

**Head-to-Head:** `OxDocx (Win)` vs `WordCraft v0.21.0`: **33 W – 4 T – 13 L**; vs `LibreOffice 26.2.7.1`: **35 W – 4 T – 11 L**.

---

## 5. Track Changes & Margin Comments Suite (400 Documents)

A dedicated 400-document review benchmark comparing All Markup PDFs (`--revisions markup --comments margin`) against Microsoft Word for Mac reference renders across four subsets: clean contracts, tracked changes without comments, clean documents with margin comments, and tracked changes combined with margin comments.

| Engine | Raw Score | Page-Fidelity | Exact Pages | Failures | H2H vs OxDocx |
| --- | ---: | ---: | ---: | ---: | --- |
| **OxDocx v1.0** | **72.52** | **72.45** | **377 / 400 (94.25%)** | **0** | — |
| LibreOffice | 54.82 | — | — | — | OxDocx wins **354 – 0 – 46** |

Subset breakdown for OxDocx v1.0:
- `with_comments_clean`: **73.01**
- `with_comments_tracking`: **68.87**

---

## 6. Cross-Platform Linux & Container Verification

| Check | Environment | Result |
| --- | --- | --- |
| Unit & layout test suite | Clean Debian 12 Linux (`--no-default-features`, `-D warnings`) | **1,604 / 1,604 passed**, 0 warnings |
| Open-font cross-OS parity (800 docs) | Headless Debian 12 Linux vs Windows (Open World 73) | **92.52%** vs **92.54%** (Δ `0.02 pp`) |
| Constrained container batch (800 docs) | Docker `--read-only --network=none --memory=512m` | **800 / 800 passed**, 0 OOMs |
| Container image footprint | Multi-stage `debian:bookworm-slim` / `distroless` | **~192 MB** (slim) / **~140 MB** (distroless) |
