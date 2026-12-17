# OxDocx MCP Server

Zero-dependency Python 3.10+ [Model Context Protocol (MCP)](https://modelcontextprotocol.io/) stdio server that exposes the local `oxdocx` binary to any MCP-compatible client.

## Tools

| Tool | Description |
| --- | --- |
| `oxdocx_convert_pdf` | Convert a `.docx` file to PDF or archival PDF/A-2b (`--revisions`, `--comments`, `--pure-rust`, `--eval-fields`) |
| `oxdocx_batch_convert` | Convert a batch of `.docx` files in one warmed process with `--batch --parallel` |
| `oxdocx_emit_typst` | Export a `.docx` file to clean or exact Typst (`.typ`) source plus extracted media assets |
| `oxdocx_version` | Verify the resolved `oxdocx` binary path and version |

## Configuration

Add the following entry to your MCP client configuration:

```json
{
  "mcpServers": {
    "oxdocx": {
      "command": "python3",
      "args": ["/path/to/oxdocx/mcp/server.py"],
      "env": {
        "OXDOCX_BIN": "/usr/local/bin/oxdocx"
      }
    }
  }
}
```

If `oxdocx` is already on your `PATH`, you can omit `env`.
