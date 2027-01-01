# vork-mcp

Minimal, stdlib-only MCP server (stdio JSON-RPC 2.0) for [Vork](https://vork.world).

## Why

Vork is already declarative (`scene.json`) and CLI-first (`vork check`, `vork ask`, `vork render`), so a heavy scene-graph wrapper is unnecessary. `vork-mcp` wraps only what plain CLI cannot do cleanly:

- **Warm `Session` with idle auto-close** — keeps Vulkan pipelines and loaded assets alive across iterative look-dev edits, then auto-closes after `VORK_MCP_IDLE_SEC` (default `600` s) so forgotten agents never hold VRAM/RAM.
- **Single-GPU safety + CPU fallback** — respects `heavy_job.py` lock and automatically falls back to Mesa lavapipe CPU when a local LLM (e.g. `:8010` / `:8005`) holds the GPU.
- **Inline PNG return** — returns rendered PNGs directly as MCP image content (<= 4 MB) alongside render metadata.

## Tools

| Tool | Purpose |
|---|---|
| `vork_status` | Vork version, warm session state, GPU availability |
| `vork_check` | Validate `scene.json` (CPU-only) |
| `vork_ask` | Query screen bounds / node properties without rendering |
| `vork_render` | Open/update scene in warm `Session`, render, return metadata + inline PNG |
| `vork_session_close` | Close warm `Session` and release GPU/RAM |
| `vork_help` | Query `vork help [topic] [--all]` without shell access |

## Test

```bash
py -3.14 -m unittest -v
```

## Requirements

- Python 3.11+ (stdlib only — no `pip install` needed)
- [Vork](https://vork.world) installed (`%LOCALAPPDATA%\Programs\vork` on Windows, or `VORK_BIN` env var)

## MCP Config Example

```json
{
  "mcpServers": {
    "vork": {
      "command": "C:\\AI\\bin\\vork-mcp.cmd",
      "args": []
    }
  }
}
```
