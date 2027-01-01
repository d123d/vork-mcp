"""End-to-end stdio smoke test for vork_mcp.py."""
from __future__ import annotations

import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent
SERVER = REPO / "vork_mcp.py"


class TestVorkMcp(unittest.TestCase):
    def test_end_to_end(self) -> None:
        vork = shutil.which("vork")
        if vork is None:
            self.skipTest("vork CLI not on PATH")
        for port in (8010, 8005):  # Muse / Seppia holding the single GPU
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                    self.skipTest(f"local model on :{port} holds the GPU; render test must wait")
            except OSError:
                pass
        # On Windows `vork` is a .cmd shim; CreateProcess cannot run it directly.
        argv = ["cmd", "/c", vork] if vork.lower().endswith((".cmd", ".bat")) else [vork]
        with tempfile.TemporaryDirectory(prefix="vork_mcp_test_") as td:
            tmp = Path(td)
            subprocess.run([*argv, "init", str(tmp / "shot")], check=True, capture_output=True)
            scene = str(tmp / "shot" / "scene.json")
            out_png = str(tmp / "out.png")

            proc = subprocess.Popen(
                [sys.executable, "-u", str(SERVER)],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                encoding="utf-8",
            )
            assert proc.stdin is not None and proc.stdout is not None

            def rpc(req: dict) -> dict:
                proc.stdin.write(json.dumps(req) + "\n")
                proc.stdin.flush()
                return json.loads(proc.stdout.readline())

            try:
                r1 = rpc({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}})
                self.assertEqual(r1["result"]["serverInfo"]["name"], "vork-mcp")

                r2 = rpc({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}})
                names = [t["name"] for t in r2["result"]["tools"]]
                self.assertEqual(
                    names,
                    ["vork_status", "vork_check", "vork_ask", "vork_render", "vork_session_close", "vork_help"],
                )

                r3 = rpc({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "vork_status", "arguments": {}}})
                self.assertFalse(r3["result"]["isError"])

                r4 = rpc({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "vork_help", "arguments": {"topic": "session"}}})
                self.assertFalse(r4["result"]["isError"])
                self.assertIn("SESSION", r4["result"]["content"][0]["text"])

                r5 = rpc({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "vork_check", "arguments": {"scene": scene, "profile": "std/previs"}}})
                self.assertFalse(r5["result"]["isError"])

                r6 = rpc({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "vork_ask", "arguments": {"scene": scene, "questions": [{"node": "blue", "read": "screen"}]}}})
                self.assertFalse(r6["result"]["isError"])

                r7 = rpc({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "vork_render", "arguments": {"scene": scene, "out": out_png, "profile": "std/previs", "return_image": True}}})
                self.assertFalse(r7["result"]["isError"])
                self.assertEqual([c["type"] for c in r7["result"]["content"]], ["text", "image"])
                self.assertGreater(os.path.getsize(out_png), 1000)

                r8 = rpc({"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {"name": "vork_session_close", "arguments": {}}})
                self.assertFalse(r8["result"]["isError"])
                self.assertTrue(json.loads(r8["result"]["content"][0]["text"])["closed"])
            finally:
                proc.stdin.close()
                proc.wait(timeout=10)


if __name__ == "__main__":
    unittest.main()
