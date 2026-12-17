#!/usr/bin/env python3
"""Minimal zero-dependency MCP (Model Context Protocol) stdio server for OxDocx.

Exposes the local `oxdocx` CLI binary to AI agents over JSON-RPC 2.0 stdio transport:
  - oxdocx_convert_pdf: convert a DOCX file to PDF / PDF/A-2b (with optional Track Changes & Comments)
  - oxdocx_batch_convert: convert multiple DOCX files in one warmed FontStore process
  - oxdocx_emit_typst: export DOCX to editable or exact Typst source + media assets
  - oxdocx_version: report installed OxDocx binary path and version

Environment variables:
  - OXDOCX_BIN: explicit path to the `oxdocx` executable (defaults to `oxdocx` on PATH)
  - OXDOCX_FONTS_DIR: optional default font directory passed when font_dirs is omitted
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Any

SERVER_NAME = "oxdocx-mcp"
SERVER_VERSION = "1.0.0"
PROTOCOL_VERSION = "2024-11-05"

VALID_REVISIONS = {"accept", "reject", "markup", "markup-format"}
VALID_COMMENTS = {"hide", "inline", "endnotes", "margin"}


def resolve_binary() -> str:
    env_bin = os.environ.get("OXDOCX_BIN", "").strip()
    if env_bin:
        return env_bin
    found = shutil.which("oxdocx")
    if found:
        return found
    return "oxdocx"


def run_oxdocx(args: list[str], timeout: float = 300.0) -> tuple[int, str, str]:
    binary = resolve_binary()
    try:
        proc = subprocess.run(
            [binary, *args],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
            check=False,
        )
        return proc.returncode, proc.stdout.strip(), proc.stderr.strip()
    except FileNotFoundError:
        return (
            127,
            "",
            f"OxDocx binary not found: '{binary}'. Install oxdocx on PATH or set OXDOCX_BIN.",
        )
    except subprocess.TimeoutExpired:
        return 124, "", f"OxDocx timed out after {timeout:.0f}s."


def parse_json_output(stdout: str) -> dict[str, Any] | None:
    for line in reversed(stdout.splitlines()):
        line = line.strip()
        if line.startswith("{") and line.endswith("}"):
            try:
                parsed = json.loads(line)
                if isinstance(parsed, dict):
                    return parsed
            except json.JSONDecodeError:
                continue
    return None


def append_common_flags(args: list[str], params: dict[str, Any]) -> None:
    if params.get("pure_rust", False):
        args.append("--pure-rust")
    if params.get("pdf_a", False):
        args.append("--pdf-a")
    if params.get("eval_fields", False):
        args.append("--eval-fields")

    revisions = params.get("revisions")
    if revisions is not None:
        if revisions not in VALID_REVISIONS:
            raise ValueError(f"Invalid revisions mode '{revisions}' (expected one of {sorted(VALID_REVISIONS)})")
        args.extend(["--revisions", revisions])

    comments = params.get("comments")
    if comments is not None:
        if comments not in VALID_COMMENTS:
            raise ValueError(f"Invalid comments mode '{comments}' (expected one of {sorted(VALID_COMMENTS)})")
        args.extend(["--comments", comments])

    font_dirs = params.get("font_dirs")
    if isinstance(font_dirs, list):
        for fd in font_dirs:
            if isinstance(fd, str) and fd.strip():
                args.extend(["--font-dir", fd])
    elif os.environ.get("OXDOCX_FONTS_DIR"):
        args.extend(["--font-dir", os.environ["OXDOCX_FONTS_DIR"]])

    if params.get("max_memory_mb") is not None:
        args.extend(["--max-memory-mb", str(int(params["max_memory_mb"]))])
    if params.get("jobs") is not None:
        args.extend(["--jobs", str(int(params["jobs"]))])


def handle_convert_pdf(params: dict[str, Any]) -> dict[str, Any]:
    input_path = str(params.get("input_path", "")).strip()
    if not input_path:
        raise ValueError("input_path is required")
    in_p = Path(input_path)
    if not in_p.is_file():
        raise ValueError(f"Input DOCX not found: {input_path}")

    output_path = str(params.get("output_path", "")).strip()
    if not output_path:
        output_path = str(in_p.with_suffix(".pdf"))

    args = ["--metrics-json"]
    append_common_flags(args, params)
    args.extend([str(in_p), output_path])

    rc, stdout, stderr = run_oxdocx(args)
    parsed = parse_json_output(stdout)
    if parsed is not None:
        parsed["exit_code"] = rc
        if stderr:
            parsed["stderr"] = stderr
        return parsed
    return {
        "ok": rc == 0,
        "exit_code": rc,
        "input": str(in_p),
        "output": output_path,
        "stdout": stdout,
        "error": stderr or (None if rc == 0 else f"oxdocx exited with code {rc}"),
    }


def handle_batch_convert(params: dict[str, Any]) -> dict[str, Any]:
    items = params.get("items")
    if not isinstance(items, list) or not items:
        raise ValueError("items must be a non-empty list of {input_path, output_path}")

    pairs: list[str] = []
    for idx, item in enumerate(items):
        if not isinstance(item, dict):
            raise ValueError(f"items[{idx}] must be an object")
        inp = str(item.get("input_path", "")).strip()
        if not inp:
            raise ValueError(f"items[{idx}].input_path is required")
        out = str(item.get("output_path", "")).strip() or str(Path(inp).with_suffix(".pdf"))
        pairs.append(f"{inp}={out}")

    args = ["--batch", "--metrics-json"]
    if params.get("parallel", True):
        args.append("--parallel")
    append_common_flags(args, params)
    args.extend(pairs)

    rc, stdout, stderr = run_oxdocx(args, timeout=600.0)
    parsed = parse_json_output(stdout)
    if parsed is not None:
        parsed["exit_code"] = rc
        if stderr:
            parsed["stderr"] = stderr
        return parsed
    return {
        "ok": rc == 0,
        "exit_code": rc,
        "stdout": stdout,
        "error": stderr or (None if rc == 0 else f"oxdocx batch exited with code {rc}"),
    }


def handle_emit_typst(params: dict[str, Any]) -> dict[str, Any]:
    input_path = str(params.get("input_path", "")).strip()
    output_typ = str(params.get("output_typ_path", "")).strip()
    if not input_path or not output_typ:
        raise ValueError("input_path and output_typ_path are required")
    if not Path(input_path).is_file():
        raise ValueError(f"Input DOCX not found: {input_path}")

    flag = "--emit-typ-clean" if params.get("clean", True) else "--emit-typ"
    args = ["--metrics-json", flag, output_typ]
    append_common_flags(args, params)
    args.append(input_path)

    rc, stdout, stderr = run_oxdocx(args)
    parsed = parse_json_output(stdout)
    if parsed is not None:
        parsed["exit_code"] = rc
        parsed["typst_path"] = output_typ
        if stderr:
            parsed["stderr"] = stderr
        return parsed
    return {
        "ok": rc == 0,
        "exit_code": rc,
        "typst_path": output_typ,
        "stdout": stdout,
        "error": stderr or (None if rc == 0 else f"oxdocx exited with code {rc}"),
    }


def handle_version(_params: dict[str, Any]) -> dict[str, Any]:
    binary = resolve_binary()
    rc, stdout, stderr = run_oxdocx(["--version"], timeout=15.0)
    return {
        "ok": rc == 0,
        "binary": binary,
        "version": stdout if rc == 0 else None,
        "error": stderr or None,
    }


TOOLS: list[dict[str, Any]] = [
    {
        "name": "oxdocx_convert_pdf",
        "description": (
            "Convert a Microsoft Word .docx document into a high-fidelity PDF or archival PDF/A-2b "
            "using the native Rust OxDocx engine (zero Microsoft Office or LibreOffice required). "
            "Supports Track Changes (revisions) and margin comment balloons."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "input_path": {"type": "string", "description": "Path to the input .docx file."},
                "output_path": {
                    "type": "string",
                    "description": "Path to the output .pdf file (defaults to input path with .pdf extension).",
                },
                "pure_rust": {
                    "type": "boolean",
                    "description": "Disable OS proprietary font APIs and use portable open-font shaping.",
                    "default": False,
                },
                "pdf_a": {
                    "type": "boolean",
                    "description": "Export ISO 19005-2 archival PDF/A-2b.",
                    "default": False,
                },
                "revisions": {
                    "type": "string",
                    "enum": ["accept", "reject", "markup", "markup-format"],
                    "description": "Track Changes rendering mode (default: accept).",
                },
                "comments": {
                    "type": "string",
                    "enum": ["hide", "inline", "endnotes", "margin"],
                    "description": "Comments rendering mode (default: hide; use 'margin' for Word-style callout cards).",
                },
                "eval_fields": {
                    "type": "boolean",
                    "description": "Evaluate supported dynamic fields even when cached values exist.",
                    "default": False,
                },
                "font_dirs": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Additional font directories with highest priority.",
                },
                "max_memory_mb": {
                    "type": "integer",
                    "minimum": 64,
                    "description": "Optional memory budget in MiB.",
                },
            },
            "required": ["input_path"],
        },
    },
    {
        "name": "oxdocx_batch_convert",
        "description": (
            "Convert multiple .docx files to PDF in a single process with a shared warmed FontStore "
            "and memory-bounded parallel waves."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "items": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "input_path": {"type": "string"},
                            "output_path": {"type": "string"},
                        },
                        "required": ["input_path"],
                    },
                    "minItems": 1,
                },
                "parallel": {"type": "boolean", "default": True},
                "pure_rust": {"type": "boolean", "default": False},
                "pdf_a": {"type": "boolean", "default": False},
                "revisions": {
                    "type": "string",
                    "enum": ["accept", "reject", "markup", "markup-format"],
                },
                "comments": {
                    "type": "string",
                    "enum": ["hide", "inline", "endnotes", "margin"],
                },
                "font_dirs": {"type": "array", "items": {"type": "string"}},
                "max_memory_mb": {"type": "integer", "minimum": 64},
                "jobs": {"type": "integer", "minimum": 1},
            },
            "required": ["items"],
        },
    },
    {
        "name": "oxdocx_emit_typst",
        "description": (
            "Convert a .docx file into a standalone Typst (.typ) source file and extracted media assets."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "input_path": {"type": "string", "description": "Path to input .docx."},
                "output_typ_path": {"type": "string", "description": "Destination .typ file path."},
                "clean": {
                    "type": "boolean",
                    "description": "Emit clean human-editable Typst (true) or exact layout Typst (false).",
                    "default": True,
                },
                "revisions": {
                    "type": "string",
                    "enum": ["accept", "reject", "markup", "markup-format"],
                },
                "comments": {
                    "type": "string",
                    "enum": ["hide", "inline", "endnotes", "margin"],
                },
            },
            "required": ["input_path", "output_typ_path"],
        },
    },
    {
        "name": "oxdocx_version",
        "description": "Check the installed OxDocx CLI binary path and version.",
        "inputSchema": {"type": "object", "properties": {}},
    },
]

HANDLERS = {
    "oxdocx_convert_pdf": handle_convert_pdf,
    "oxdocx_batch_convert": handle_batch_convert,
    "oxdocx_emit_typst": handle_emit_typst,
    "oxdocx_version": handle_version,
}


def send_response(payload: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(payload, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def handle_request(req: dict[str, Any]) -> dict[str, Any] | None:
    req_id = req.get("id")
    method = req.get("method")
    params = req.get("params") or {}

    if method == "notifications/initialized" or req_id is None:
        return None

    if method == "initialize":
        return {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": SERVER_NAME, "version": SERVER_VERSION},
            },
        }

    if method == "ping":
        return {"jsonrpc": "2.0", "id": req_id, "result": {}}

    if method == "tools/list":
        return {"jsonrpc": "2.0", "id": req_id, "result": {"tools": TOOLS}}

    if method == "tools/call":
        name = params.get("name")
        arguments = params.get("arguments") or {}
        handler = HANDLERS.get(name)
        if handler is None:
            return {
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {"code": -32601, "message": f"Unknown tool: {name}"},
            }
        try:
            result = handler(arguments)
            is_error = not bool(result.get("ok", True))
            return {
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "content": [
                        {"type": "text", "text": json.dumps(result, ensure_ascii=False, indent=2)}
                    ],
                    "isError": is_error,
                },
            }
        except Exception as exc:
            return {
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "content": [
                        {"type": "text", "text": json.dumps({"ok": False, "error": str(exc)})}
                    ],
                    "isError": True,
                },
            }

    return {
        "jsonrpc": "2.0",
        "id": req_id,
        "error": {"code": -32601, "message": f"Method not found: {method}"},
    }


def main() -> None:
    for raw_line in sys.stdin:
        line = raw_line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
        except json.JSONDecodeError as exc:
            send_response(
                {
                    "jsonrpc": "2.0",
                    "id": None,
                    "error": {"code": -32700, "message": f"Parse error: {exc}"},
                }
            )
            continue
        if isinstance(req, dict):
            resp = handle_request(req)
            if resp is not None:
                send_response(resp)


if __name__ == "__main__":
    main()
