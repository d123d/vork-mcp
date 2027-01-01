# vork-mcp

Rust MCP server (stdio JSON-RPC 2.0, `serde_json` only) for [Vork](https://vork.world),
modelled on [rust-blender-mcp](https://github.com/EL4CTEO/rust-blender-mcp):
one native binary, no addon/bridge, no Python. The warm worker is `vork session`
itself, driven over its public JSON-lines stdin/stdout contract (`hello` / `open` /
`ask` / `render` / `close`).

## Why

Vork is already declarative (`scene.json`) and CLI-first (`vork check`, `vork ask`,
`vork render`), so a heavy scene-graph wrapper is unnecessary. `vork-mcp` wraps only
what plain CLI cannot do cleanly:

- **Warm `Session` with idle auto-close** — keeps Vulkan pipelines and loaded assets
  alive across iterative look-dev edits, then auto-closes after `VORK_MCP_IDLE_SEC`
  (default `600` s) so forgotten agents never hold VRAM/RAM.
- **Single-GPU safety + CPU fallback** — claims `C:\AI\state\heavy-job.lock` for GPU
  renders (stale-pid takeover, 120 s wait) and automatically falls back to Mesa
  lavapipe CPU when a local LLM (e.g. `:8010` / `:8005`) holds the GPU.
- **Inline PNG return** — returns rendered PNGs directly as MCP image content
  (<= 4 MB) alongside render metadata.

## Tools

| Tool | Purpose |
|---|---|
| `vork_status` | Vork version, warm session state, GPU availability |
| `vork_check` | Validate `scene.json` (CPU-only) |
| `vork_ask` | Query screen bounds / node properties without rendering |
| `vork_render` | Open/update scene in warm `Session`, render, return metadata + inline PNG |
| `vork_session_close` | Close warm `Session` and release GPU/RAM |
| `vork_help` | Query `vork help [topic] [--all]` without shell access |

## Build / test

```bash
cargo build --release   # -> target/release/vork-mcp.exe
cargo test              # unit tests + e2e (e2e skips when vork missing or GPU held)
```

## Requirements

- Rust 1.70+ and [Vork](https://vork.world) installed (`%LOCALAPPDATA%\Programs\vork`
  on Windows, or `VORK_BIN` env var)
- Env: `VORK_MCP_IDLE_SEC` (warm-session idle close, default 600), `VORK_MCP_REQUEST_TIMEOUT_SEC`
  (per-request session timeout, default 600), `VORK_BIN`, `AI_ROOT`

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

`C:\AI\bin\vork-mcp.cmd` points at `target/release/vork-mcp.exe` in this repo.
