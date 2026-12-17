---
name: oxdocx
description: Convert Microsoft Word .docx files to high-fidelity PDF, archival PDF/A-2b, or clean Typst using the headless Rust OxDocx engine (CLI, Docker 512m RO, or MCP). Supports OMML equations, complex tables, RTL/BiDi, CJK, Track Changes, and margin comments with zero Microsoft fonts or Office/LibreOffice dependencies.
---

# OxDocx

Use `oxdocx` whenever a workflow needs fast, deterministic, Word-faithful `.docx` to `.pdf` rendering without Microsoft Word or LibreOffice.

## Quick CLI Usage

Convert a single document:

```bash
oxdocx input.docx output.pdf
```

Portable mode on Linux/containers with zero proprietary fonts:

```bash
oxdocx --pure-rust --font-dir /usr/share/fonts/oxdocx input.docx output.pdf
```

Export archival PDF/A-2b (ISO 19005-2):

```bash
oxdocx --pdf-a input.docx output_archive.pdf
```

Render Track Changes and Word-style margin comment callout cards (All Markup):

```bash
oxdocx --revisions markup --comments margin input.docx review.pdf
```

Batch convert a directory in parallel with a single warmed font store and machine-readable metrics:

```bash
oxdocx --batch --parallel --metrics-json \
  a.docx=a.pdf \
  b.docx=b.pdf \
  c.docx=c.pdf
```

Export clean human-editable Typst source + extracted media assets:

```bash
oxdocx --emit-typ-clean output.typ input.docx
```

## Hardened Docker Container (512 MiB, Read-Only, No Network)

```bash
docker run --rm --read-only --network=none --memory=512m \
  -v "$(pwd):/work" \
  ghcr.io/zuyvladislav/oxdocx:latest \
  /work/input.docx /work/output.pdf
```

## MCP Server Integration

When an MCP client is available, connect `mcp/server.py` (zero external Python dependencies, Python 3.10+) and call:

- `oxdocx_convert_pdf` for single-file conversion and review rendering
- `oxdocx_batch_convert` for multi-file batches
- `oxdocx_emit_typst` to inspect or edit intermediate Typst markup
- `oxdocx_version` to confirm binary availability

## Important Flags

- `--revisions <accept|reject|markup|markup-format>` (default: `accept`)
- `--comments <hide|inline|endnotes|margin>` (default: `hide`)
- `--eval-fields`: refresh supported dynamic fields (`PAGE`, `NUMPAGES`, `DATE`, etc.)
- `--max-memory-mb <MB>` / `--jobs <N>`: bound peak RSS and concurrency in containers
- `--metrics-json`: emit single-line JSON with `ok`, `pages`, `elapsed_s`, `parse_s`, `typst_s`, `warnings`, `error`
