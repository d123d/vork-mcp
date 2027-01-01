# vork-mcp

Rust MCP server (stdio JSON-RPC 2.0, `serde_json` and `image` only) for [Vork](https://vork.world),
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
| `vork_audit` | Geometry audit of a scene, GLB or glTF: floating parts, z-fighting, duplicates, inside-out or broken meshes, budget, diff against an earlier report |
| `vork_motion` | Motion audit: pops, foot slide, loop seams, peak speed, gravity of a jump |
| `vork_camera_move` | Fitted, keyed camera: static, orbit, turntable, push_in, pull_out, crane, truck, dolly_zoom; optional depth of field and handheld shake |
| `vork_light_rig` | Area lights placed from the camera side: three_point, rembrandt, butterfly, rim, product |
| `vork_gait` | Walk, run or jump for a rigged asset with planted IK feet; finds Mixamo joints by itself |
| `vork_photo_camera` | Camera of one photo from known 3D points, plus positions and heights measured in it |
| `vork_compare` | Render against reference: stops and tint per patch, pixel difference, side-by-side sheet |

The last seven are Blender-skill tools remade for vork ([credits](THIRD_PARTY.md)). They need no
GPU. Tools that change a scene write a new file (`scene.kit-orbit.json`) and never touch the source.

Every tool also runs from a shell; `-` reads the arguments from stdin:

```bash
vork-mcp vork_audit '{"scene": "scene.json", "report": "audit.json"}'
```

### Limits

- `vork_audit`: reads `.glb` and `.gltf` assets, not FBX or USD (reported in `notes`). Skinned parts are
  read in bind pose; they and nodes with more than 64 (or animated) instances
  get mesh checks but no contact tests. Material
  displacement is not applied. Contact tests stop above 12 million single-copy triangles.
- `vork_gait`: the actor must be a root node, standing on its origin. Flat ground only.
- `vork_photo_camera`: one uncropped photo without lens distortion. No video solving.

## Build / test

```bash
cargo build --release   # -> target/release/vork-mcp.exe
build.cmd               # the same on Windows while an old server is still running
cargo test              # unit tests + e2e (e2e skips when vork missing or GPU held)
```

## Requirements

- Rust 1.88+ and [Vork](https://vork.world) installed (`%LOCALAPPDATA%\Programs\vork`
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
