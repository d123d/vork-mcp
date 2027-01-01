"""Minimal Vork MCP server (stdio JSON-RPC 2.0, stdlib-only).

Keeps a warm `vork session` worker alive across look-dev edits, respects
C:\\AI\\shared-tools\\worldkit\\heavy_job.py on the single RTX 4090, falls back
to Mesa lavapipe CPU when a local LLM holds the GPU, and returns rendered PNGs
inline.
"""
from __future__ import annotations

import atexit
import base64
import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
from pathlib import Path
from typing import Any

VORK_HOME = Path(os.environ.get("LOCALAPPDATA", "")) / "Programs" / "vork"
VORK_EXE = Path(os.environ.get("VORK_BIN", str(VORK_HOME / "vork.exe")))
VORK_PY = VORK_HOME / "python"
WORLDKIT = Path(os.environ.get("AI_ROOT", "C:/AI")) / "shared-tools" / "worldkit"
LAVAPIPE_ICD = Path(os.environ.get("AI_ROOT", "C:/AI")) / "tools" / "mesa-lavapipe" / "lvp_icd.x86_64.json"

for _p in (VORK_PY, WORLDKIT):
    if _p.is_dir() and str(_p) not in sys.path:
        sys.path.insert(0, str(_p))

from vork.session import Session, SessionError  # noqa: E402

try:
    import heavy_job  # noqa: E402
except Exception:
    heavy_job = None

SERVER_INFO = {"name": "vork-mcp", "version": "0.2.0"}
PROTOCOL_VERSION = "2024-11-05"
MAX_INLINE_BYTES = 4 * 1024 * 1024
IDLE_CLOSE_SEC = float(os.environ.get("VORK_MCP_IDLE_SEC", "600"))


def _port_open(port: int) -> bool:
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=0.2):
            return True
    except OSError:
        return False


def _gpu_busy_reason() -> str | None:
    if _port_open(8010):
        return "Muse Glimmer serving on :8010"
    if _port_open(8005):
        return "Seppia serving on :8005"
    return None


class _WarmVork:
    def __init__(self) -> None:
        self.session: Session | None = None
        self.mode: str | None = None  # "gpu" or "cpu"
        self.scene: str | None = None
        self.revision: int | None = None
        self._lock = threading.Lock()
        self._timer: threading.Timer | None = None

    def _cancel_timer(self) -> None:
        if self._timer is not None:
            self._timer.cancel()
            self._timer = None

    def touch(self) -> None:
        with self._lock:
            self._cancel_timer()
            if self.session is not None and IDLE_CLOSE_SEC > 0:
                self._timer = threading.Timer(IDLE_CLOSE_SEC, self.close)
                self._timer.daemon = True
                self._timer.start()

    def close(self) -> None:
        with self._lock:
            self._cancel_timer()
            if self.session is not None:
                try:
                    self.session.close()
                except Exception:
                    pass
                self.session = None
                self.mode = None
                self.scene = None
                self.revision = None

    def ensure(self, mode: str) -> Session:
        if self.session is not None and self.mode == mode:
            self.touch()
            return self.session
        self.close()
        saved_env = {k: os.environ.get(k) for k in ("VK_ICD_FILENAMES", "VK_DRIVER_FILES", "VORK_GPU", "LP_NUM_THREADS")}
        try:
            if mode == "cpu":
                if LAVAPIPE_ICD.exists():
                    os.environ["VK_ICD_FILENAMES"] = str(LAVAPIPE_ICD)
                    os.environ["VK_DRIVER_FILES"] = str(LAVAPIPE_ICD)
                os.environ["VORK_GPU"] = "cpu"
                os.environ.setdefault("LP_NUM_THREADS", "12")
                self.session = Session(gpu="cpu")
            else:
                for k in ("VK_ICD_FILENAMES", "VK_DRIVER_FILES", "VORK_GPU"):
                    os.environ.pop(k, None)
                self.session = Session()
            self.mode = mode
            self.touch()
            return self.session
        finally:
            for k, v in saved_env.items():
                if v is None:
                    os.environ.pop(k, None)
                else:
                    os.environ[k] = v


WARM = _WarmVork()
atexit.register(WARM.close)


def _run_cli(args: list[str], stdin_text: str | None = None, timeout: int = 120) -> dict[str, Any]:
    proc = subprocess.run(
        [str(VORK_EXE), *args],
        input=stdin_text,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    )
    return {"returncode": proc.returncode, "stdout": proc.stdout.strip(), "stderr": proc.stderr.strip()}


def _tool_status(_args: dict[str, Any]) -> list[dict[str, Any]]:
    ver = _run_cli(["--version"], timeout=15)
    busy = _gpu_busy_reason()
    info = {
        "vork_exe": str(VORK_EXE),
        "version": ver["stdout"] or ver["stderr"],
        "session_open": WARM.session is not None,
        "session_mode": WARM.mode,
        "session_scene": WARM.scene,
        "session_revision": WARM.revision,
        "gpu_available_for_vork": busy is None,
        "gpu_busy_reason": busy,
        "lavapipe_available": LAVAPIPE_ICD.exists(),
    }
    return [{"type": "text", "text": json.dumps(info, indent=2)}]


def _tool_check(args: dict[str, Any]) -> list[dict[str, Any]]:
    scene = args["scene"]
    cmd = ["check", scene]
    if args.get("profile"):
        cmd += ["--profile", str(args["profile"])]
    res = _run_cli(cmd, timeout=120)
    return [{"type": "text", "text": json.dumps(res, indent=2)}]


def _tool_ask(args: dict[str, Any]) -> list[dict[str, Any]]:
    questions = args["questions"]
    scene = args.get("scene")
    if scene is None and WARM.session is not None:
        answers = WARM.session.ask(questions)
        return [{"type": "text", "text": json.dumps({"source": "session", "answers": answers}, indent=2)}]
    if not scene:
        raise ValueError("scene path required when no session is open")
    res = _run_cli(["ask", str(scene), "-"], stdin_text=json.dumps(questions), timeout=120)
    if res["returncode"] != 0:
        raise RuntimeError(res["stderr"] or res["stdout"] or f"vork ask exited {res['returncode']}")
    return [{"type": "text", "text": res["stdout"]}]


def _tool_render(args: dict[str, Any]) -> list[dict[str, Any]]:
    scene = str(Path(args["scene"]).resolve())
    req_gpu = str(args.get("gpu", "auto")).lower()
    busy = _gpu_busy_reason()
    if req_gpu == "cpu":
        mode = "cpu"
    elif req_gpu == "gpu":
        if busy:
            raise RuntimeError(f"GPU requested but busy: {busy}. Stop the model or pass gpu='cpu'.")
        mode = "gpu"
    else:
        mode = "cpu" if busy else "gpu"

    out_path = args.get("out")
    if not out_path:
        fd, tmp = tempfile.mkstemp(prefix="vork_mcp_", suffix=".png")
        os.close(fd)
        out_path = tmp
    out_resolved = str(Path(out_path).resolve())

    def _do_render() -> dict[str, Any]:
        sess = WARM.ensure(mode)
        open_res = sess.open(scene)
        WARM.scene = scene
        WARM.revision = open_res.get("revision")
        render_res = sess.render(
            out_resolved,
            at=args.get("at"),
            profile=args.get("profile"),
            set=args.get("set"),
            provisional=bool(args.get("provisional", False)),
        )
        return {"mode": mode, "gpu_busy_reason": busy, "out": out_resolved, "open": open_res, "render": render_res}

    if mode == "gpu" and heavy_job is not None:
        with heavy_job.hold(f"vork-mcp {Path(scene).name}", wait=120):
            meta = _do_render()
    else:
        meta = _do_render()

    content: list[dict[str, Any]] = [{"type": "text", "text": json.dumps(meta, indent=2)}]
    if args.get("return_image", True):
        p = Path(out_resolved)
        if p.is_file() and p.suffix.lower() == ".png" and p.stat().st_size <= MAX_INLINE_BYTES:
            b64 = base64.b64encode(p.read_bytes()).decode("ascii")
            content.append({"type": "image", "data": b64, "mimeType": "image/png"})
    return content


def _tool_session_close(_args: dict[str, Any]) -> list[dict[str, Any]]:
    was_open = WARM.session is not None
    WARM.close()
    return [{"type": "text", "text": json.dumps({"closed": was_open})}]


def _tool_help(args: dict[str, Any]) -> list[dict[str, Any]]:
    cmd = ["help"]
    if args.get("topic"):
        cmd.append(str(args["topic"]))
    if args.get("all"):
        cmd.append("--all")
    res = _run_cli(cmd, timeout=30)
    if res["returncode"] != 0:
        raise RuntimeError(res["stderr"] or res["stdout"] or f"vork help exited {res['returncode']}")
    return [{"type": "text", "text": res["stdout"]}]


TOOLS = [
    {
        "name": "vork_status",
        "description": "Report Vork version, warm session state, and whether RTX 4090 is free or busy (Muse/Seppia).",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "vork_check",
        "description": "Validate a Vork scene.json (CPU-only, no GPU lock needed).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "scene": {"type": "string", "description": "Path to scene.json"},
                "profile": {"type": "string", "description": "Optional profile, e.g. std/previs or std/final"},
            },
            "required": ["scene"],
        },
    },
    {
        "name": "vork_ask",
        "description": "Query screen bounds, node transforms, or properties from a Vork scene without rendering.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "scene": {"type": "string", "description": "Path to scene.json (optional if warm session is open)"},
                "questions": {
                    "type": "array",
                    "items": {"type": "object"},
                    "description": "Array of Vork ask queries, e.g. [{\"node\":\"blue\",\"read\":\"screen\"}]",
                },
            },
            "required": ["questions"],
        },
    },
    {
        "name": "vork_render",
        "description": "Open/update scene in a persistent warm Vork session, render to PNG/MP4, auto-fallback to CPU lavapipe if Muse/Seppia holds the RTX 4090, and return PNG inline.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "scene": {"type": "string", "description": "Path to scene.json"},
                "out": {"type": "string", "description": "Output file path (defaults to temp PNG)"},
                "profile": {"type": "string", "description": "Render profile (e.g. std/previs, std/path, std/final)"},
                "at": {"description": "Optional time (seconds) or frame"},
                "set": {"type": "object", "description": "Optional render-call overrides (e.g. {\"camera\":\"main\"})"},
                "gpu": {"type": "string", "enum": ["auto", "gpu", "cpu"], "default": "auto"},
                "provisional": {"type": "boolean", "default": False},
                "return_image": {"type": "boolean", "default": True},
            },
            "required": ["scene"],
        },
    },
    {
        "name": "vork_session_close",
        "description": "Close the persistent warm Vork session and release GPU/RAM.",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "vork_help",
        "description": "Query Vork built-in CLI help for a topic (e.g. 'render', 'materials', 'geo/terrain', 'sim/rigid').",
        "inputSchema": {
            "type": "object",
            "properties": {
                "topic": {"type": "string", "description": "Optional help topic"},
                "all": {"type": "boolean", "default": False, "description": "Include full schema (--all)"},
            },
        },
    },
]

DISPATCH = {
    "vork_status": _tool_status,
    "vork_check": _tool_check,
    "vork_ask": _tool_ask,
    "vork_render": _tool_render,
    "vork_session_close": _tool_session_close,
    "vork_help": _tool_help,
}


def _send(obj: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def main() -> None:
    for raw in sys.stdin:
        raw = raw.strip()
        if not raw:
            continue
        try:
            msg = json.loads(raw)
        except ValueError:
            continue
        req_id = msg.get("id")
        method = msg.get("method")
        params = msg.get("params") or {}
        if method == "initialize":
            _send({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {"tools": {}},
                    "serverInfo": SERVER_INFO,
                },
            })
        elif method == "notifications/initialized":
            continue
        elif method == "ping":
            _send({"jsonrpc": "2.0", "id": req_id, "result": {}})
        elif method == "tools/list":
            _send({"jsonrpc": "2.0", "id": req_id, "result": {"tools": TOOLS}})
        elif method == "tools/call":
            name = params.get("name")
            fn = DISPATCH.get(name)
            if fn is None:
                _send({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32601, "message": f"Unknown tool: {name}"}})
                continue
            try:
                content = fn(params.get("arguments") or {})
                _send({"jsonrpc": "2.0", "id": req_id, "result": {"content": content, "isError": False}})
            except (Exception, SessionError) as exc:
                _send({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {"content": [{"type": "text", "text": f"error: {exc}"}], "isError": True},
                })
        elif req_id is not None:
            _send({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32601, "message": f"Unknown method: {method}"}})


if __name__ == "__main__":
    main()
