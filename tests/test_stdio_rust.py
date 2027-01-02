"""End-to-end stdio JSON-RPC integration tests for compiled Rust plugin binaries."""

from __future__ import annotations

import json
import os
import subprocess
import tempfile
import threading
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def find_bin(name: str) -> Path:
    ext = ".exe" if os.name == "nt" else ""
    env_dir = os.environ.get("WINC_TEST_BIN_DIR")
    candidates = []
    if env_dir:
        candidates.append(ROOT / env_dir / f"{name}{ext}")
    candidates.extend([
        ROOT / "target" / "release" / f"{name}{ext}",
        ROOT / "target" / "debug" / f"{name}{ext}",
    ])
    for cand in candidates:
        if cand.is_file():
            return cand
    raise FileNotFoundError(f"Compiled binary not found for {name}: checked {candidates}")


def encode_msg(obj: dict) -> bytes:
    body = json.dumps(obj, ensure_ascii=False).encode("utf-8")
    return f"Content-Length: {len(body)}\r\n\r\n".encode("ascii") + body


def read_frames(stream) -> list[dict]:
    frames: list[dict] = []
    while True:
        length = None
        while True:
            line = stream.readline()
            if not line:
                return frames
            stripped = line.strip()
            if not stripped:
                break
            k, _, v = stripped.partition(b":")
            if k.lower() == b"content-length":
                length = int(v)
        if length is None:
            return frames
        raw = stream.read(length)
        if len(raw) < length:
            return frames
        frames.append(json.loads(raw))


class RustPluginStdioTests(unittest.TestCase):
    def test_external_libraries_node_locate_and_open(self) -> None:
        exe = find_bin("winc-external-libraries")
        with tempfile.TemporaryDirectory() as tmp:
            ws = Path(tmp)
            pkg = ws / "node_modules" / "demo-lib"
            pkg.mkdir(parents=True)
            (pkg / "package.json").write_text('{"name":"demo-lib","version":"1.2.3"}', encoding="utf-8")
            index_js = pkg / "index.js"
            index_js.write_text("module.exports = 1;\n", encoding="utf-8")

            proc = subprocess.Popen(
                [str(exe)],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            )
            assert proc.stdin and proc.stdout and proc.stderr
            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/initialize", "params": {"locale": "zh-CN", "workspace": {"path": str(ws), "remote": None}}}))
            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/pageOpened", "params": {"page": "libraries"}}))
            proc.stdin.flush()
            time.sleep(0.5)
            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/activeEditorChanged", "params": {"document": 2, "path": str(index_js), "remote": None}}))
            proc.stdin.flush()
            time.sleep(0.4)
            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/exit", "params": {}}))
            proc.stdin.flush()
            proc.stdin.close()
            proc.wait(timeout=5)
            proc.stderr.close()
            self.assertEqual(proc.returncode, 0)

            frames = read_frames(proc.stdout)
            proc.stdout.close()
            methods = [f.get("method") for f in frames]
            self.assertIn("winc/render", methods)
            self.assertIn("winc/update", methods)
            self.assertIn("winc/reveal", methods)

            updates = [f for f in frames if f.get("method") == "winc/update"]
            tree_child = updates[-1]["params"]["node"]["children"][0]
            self.assertIs(tree_child["scrollX"], True)
            self.assertIsNotNone(tree_child.get("selected"))

    def test_spring_endpoints_fanout_and_url_lookup(self) -> None:
        exe = find_bin("winc-spring-endpoints")
        with tempfile.TemporaryDirectory() as tmp:
            ws = Path(tmp) / "ws"
            ws.mkdir()
            ctrl_file = ws / "ApiController.java"
            ctrl_file.write_text("public class ApiController {}\n", encoding="utf-8")
            ext_file = Path(tmp) / "ext" / "ExtraController.java"
            ext_file.parent.mkdir()
            ext_file.write_text("public class ExtraController {}\n", encoding="utf-8")

            proc = subprocess.Popen(
                [str(exe)],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            )
            assert proc.stdin and proc.stdout and proc.stderr
            outgoing: list[dict] = []
            seen_queries: list[str] = []
            got_tree = threading.Event()
            got_open = threading.Event()

            root_symbols = [
                {
                    "name": f"GET /api/item{i:03d}",
                    "containerName": "ApiController",
                    "location": {"uri": ctrl_file.as_uri(), "range": {"start": {"line": i, "character": 0}}},
                }
                for i in range(128)
            ]

            def responder() -> None:
                while True:
                    headers: dict[str, str] = {}
                    while True:
                        line = proc.stdout.readline()
                        if not line:
                            return
                        if line in (b"\r\n", b"\n"):
                            break
                        if b":" in line:
                            k, v = line.decode("ascii").split(":", 1)
                            headers[k.strip().lower()] = v.strip()
                    length = int(headers.get("content-length") or 0)
                    if not length:
                        return
                    msg = json.loads(proc.stdout.read(length))
                    outgoing.append(msg)
                    m = msg.get("method")
                    rid = msg.get("id")
                    p = msg.get("params") or {}
                    if m == "winc/lspServers":
                        proc.stdin.write(encode_msg({"jsonrpc": "2.0", "id": rid, "result": {"servers": [{"name": "java-analyzer", "encoding": "utf-16"}]}}))
                        proc.stdin.flush()
                    elif m == "winc/lspRequest" and p.get("method") == "workspace/symbol":
                        q = str((p.get("params") or {}).get("query") or "")
                        seen_queries.append(q)
                        if q == "/":
                            res = root_symbols
                        elif q == "/z":
                            res = [
                                {
                                    "name": "DELETE /z-extra/{id}",
                                    "containerName": "ExtraController",
                                    "location": {"uri": ext_file.as_uri(), "range": {"start": {"line": 9, "character": 2}}},
                                }
                            ]
                        else:
                            res = []
                        proc.stdin.write(encode_msg({"jsonrpc": "2.0", "id": rid, "result": {"result": res, "server": "java-analyzer", "encoding": "utf-16"}}))
                        proc.stdin.flush()
                    elif m in ("winc/render", "winc/update"):
                        if "/z-extra/{id}" in json.dumps(p, ensure_ascii=False):
                            got_tree.set()
                    elif m == "winc/showInput":
                        proc.stdin.write(encode_msg({"jsonrpc": "2.0", "id": rid, "result": {"value": "https://api.example.com/z-extra/99?debug=1"}}))
                        proc.stdin.flush()
                    elif m == "winc/openFile":
                        got_open.set()

            t = threading.Thread(target=responder, daemon=True)
            t.start()
            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/initialize", "params": {"locale": "zh-CN", "workspace": {"path": str(ws)}}}))
            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/pageOpened", "params": {"page": "endpoints", "tab": 1}}))
            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/documentOpened", "params": {"document": 5, "revision": 1, "path": str(ctrl_file), "remote": None, "language": "java"}}))
            proc.stdin.flush()

            self.assertTrue(got_tree.wait(timeout=5.0))
            self.assertIn("/", seen_queries)
            self.assertIn("/z", seen_queries)

            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/action", "params": {"action": "search-url"}}))
            proc.stdin.flush()
            self.assertTrue(got_open.wait(timeout=5.0))

            open_msg = [m for m in outgoing if m.get("method") == "winc/openFile"][-1]
            self.assertEqual(Path(open_msg["params"]["path"]), ext_file)
            self.assertEqual(open_msg["params"]["line"], 10)
            self.assertEqual(open_msg["params"]["column"], 3)
            self.assertEqual(open_msg["params"]["origin"], "workspace")
            self.assertTrue(open_msg["params"]["readOnly"])

            # Verify clicking "open_http" generates a temporary .http file and opens it editable in Winc
            got_open.clear()
            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/click", "params": {"page": "endpoints", "tab": 1, "id": "open_http"}}))
            proc.stdin.flush()
            self.assertTrue(got_open.wait(timeout=5.0))
            http_open_msg = [m for m in outgoing if m.get("method") == "winc/openFile"][-1]
            http_path = Path(http_open_msg["params"]["path"])
            self.assertEqual(http_path.suffix, ".http")
            self.assertTrue(http_path.is_file())
            self.assertNotIn("readOnly", http_open_msg["params"])
            http_text = http_path.read_text(encoding="utf-8")
            self.assertIn("http://localhost:8080/", http_text)

            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/exit", "params": {}}))
            proc.stdin.flush()
            proc.stdin.close()
            proc.wait(timeout=5)
            t.join(timeout=2)
            proc.stderr.close()
            proc.stdout.close()
            self.assertEqual(proc.returncode, 0)

    def test_type_navigation_lsp_and_mybatis_bidirectional(self) -> None:
        exe = find_bin("winc-type-navigation")
        with tempfile.TemporaryDirectory() as tmp:
            ws = Path(tmp)
            java_file = ws / "src" / "main" / "java" / "com" / "example" / "dao" / "ContractMapper.java"
            xml_file = ws / "src" / "main" / "resources" / "mapper" / "ContractMapper.xml"
            java_file.parent.mkdir(parents=True)
            xml_file.parent.mkdir(parents=True)
            java_file.write_text(
                "package com.example.dao;\n\npublic interface ContractMapper {\n    String selectById(Long id);\n}\n",
                encoding="utf-8",
            )
            xml_file.write_text(
                '<?xml version="1.0" encoding="UTF-8"?>\n'
                '<mapper namespace="com.example.dao.ContractMapper">\n'
                '    <select id="selectById" resultType="string">\n'
                "        SELECT 'ok'\n"
                "    </select>\n"
                "</mapper>\n",
                encoding="utf-8",
            )

            proc = subprocess.Popen(
                [str(exe)],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            )
            assert proc.stdin and proc.stdout and proc.stderr
            outgoing: list[dict] = []
            got_java_deco = threading.Event()
            got_xml_deco = threading.Event()
            got_open = threading.Event()

            def responder() -> None:
                while True:
                    headers: dict[str, str] = {}
                    while True:
                        line = proc.stdout.readline()
                        if not line:
                            return
                        if line in (b"\r\n", b"\n"):
                            break
                        if b":" in line:
                            k, v = line.decode("ascii").split(":", 1)
                            headers[k.strip().lower()] = v.strip()
                    length = int(headers.get("content-length") or 0)
                    if not length:
                        return
                    msg = json.loads(proc.stdout.read(length))
                    outgoing.append(msg)
                    m = msg.get("method")
                    rid = msg.get("id")
                    p = msg.get("params") or {}
                    if m == "winc/lspServers":
                        proc.stdin.write(encode_msg({"jsonrpc": "2.0", "id": rid, "result": {"servers": [{"name": "java-analyzer", "encoding": "utf-16"}]}}))
                        proc.stdin.flush()
                    elif m == "winc/lspRequest":
                        lsp_m = p.get("method")
                        if lsp_m == "textDocument/documentSymbol":
                            res = [
                                {
                                    "name": "ContractMapper",
                                    "kind": 11,
                                    "selectionRange": {"start": {"line": 2, "character": 17}},
                                    "children": [
                                        {
                                            "name": "selectById(Long)",
                                            "kind": 6,
                                            "selectionRange": {"start": {"line": 3, "character": 11}},
                                        }
                                    ],
                                }
                            ]
                        else:
                            res = []
                        proc.stdin.write(encode_msg({"jsonrpc": "2.0", "id": rid, "result": {"result": res, "server": "java-analyzer", "encoding": "utf-16"}}))
                        proc.stdin.flush()
                    elif m == "winc/setDecorations":
                        if p.get("document") == 10 and (p.get("items") or []):
                            got_java_deco.set()
                        elif p.get("document") == 20 and (p.get("items") or []):
                            got_xml_deco.set()
                    elif m == "winc/openFile":
                        got_open.set()

            t = threading.Thread(target=responder, daemon=True)
            t.start()
            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/initialize", "params": {"locale": "zh-CN", "workspace": {"path": str(ws)}}}))
            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/documentOpened", "params": {"document": 10, "revision": 1, "path": str(java_file), "remote": None, "language": "java"}}))
            proc.stdin.flush()

            self.assertTrue(got_java_deco.wait(timeout=5.0))
            java_deco = [m for m in outgoing if m.get("method") == "winc/setDecorations" and m["params"].get("document") == 10][-1]
            ids = {it["id"]: it for it in java_deco["params"]["items"]}
            self.assertIn("mybatis:3", ids)
            self.assertIn("mybatis:4", ids)
            self.assertEqual(ids["mybatis:4"]["icon"], "icons/mybatis-xml.svg")
            self.assertEqual(ids["mybatis:4"]["color"], "modified")

            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/decorationClicked", "params": {"document": 10, "revision": 1, "line": 4, "id": "mybatis:4"}}))
            proc.stdin.flush()
            self.assertTrue(got_open.wait(timeout=3.0))
            open_xml = [m for m in outgoing if m.get("method") == "winc/openFile"][-1]
            self.assertEqual(Path(open_xml["params"]["path"]), xml_file)
            self.assertEqual(open_xml["params"]["line"], 3)

            got_open.clear()
            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/documentOpened", "params": {"document": 20, "revision": 1, "path": str(xml_file), "remote": None, "language": "xml"}}))
            proc.stdin.flush()
            self.assertTrue(got_xml_deco.wait(timeout=5.0))
            xml_deco = [m for m in outgoing if m.get("method") == "winc/setDecorations" and m["params"].get("document") == 20][-1]
            xml_ids = {it["id"]: it for it in xml_deco["params"]["items"]}
            self.assertIn("xmljava:2", xml_ids)
            self.assertIn("xmljava:3", xml_ids)
            self.assertEqual(xml_ids["xmljava:3"]["icon"], "icons/mybatis-java.svg")
            self.assertEqual(xml_ids["xmljava:3"]["color"], "accent")

            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/decorationClicked", "params": {"document": 20, "revision": 1, "line": 3, "id": "xmljava:3"}}))
            proc.stdin.flush()
            self.assertTrue(got_open.wait(timeout=3.0))
            open_java = [m for m in outgoing if m.get("method") == "winc/openFile"][-1]
            self.assertEqual(Path(open_java["params"]["path"]), java_file)
            self.assertEqual(open_java["params"]["line"], 4)

            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/exit", "params": {}}))
            proc.stdin.flush()
            proc.stdin.close()
            proc.wait(timeout=5)
            t.join(timeout=2)
            proc.stderr.close()
            proc.stdout.close()
            self.assertEqual(proc.returncode, 0)

    def test_type_navigation_retries_when_lsp_warms_up(self) -> None:
        exe = find_bin("winc-type-navigation")
        with tempfile.TemporaryDirectory() as tmp:
            ws = Path(tmp)
            iface = ws / "src" / "main" / "java" / "demo" / "Greeter.java"
            impl = ws / "src" / "main" / "java" / "demo" / "GreeterImpl.java"
            iface.parent.mkdir(parents=True)
            iface.write_text("package demo;\npublic interface Greeter {\n    String hi(String name);\n}\n", encoding="utf-8")
            impl.write_text("package demo;\npublic class GreeterImpl implements Greeter {\n    public String hi(String name) { return name; }\n}\n", encoding="utf-8")

            proc = subprocess.Popen(
                [str(exe)],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            )
            assert proc.stdin and proc.stdout and proc.stderr
            outgoing: list[dict] = []
            got_impl_deco = threading.Event()
            sym_calls = [0]

            def responder() -> None:
                while True:
                    headers: dict[str, str] = {}
                    while True:
                        line = proc.stdout.readline()
                        if not line:
                            return
                        if line in (b"\r\n", b"\n"):
                            break
                        if b":" in line:
                            k, v = line.decode("ascii").split(":", 1)
                            headers[k.strip().lower()] = v.strip()
                    length = int(headers.get("content-length") or 0)
                    if not length:
                        return
                    msg = json.loads(proc.stdout.read(length))
                    outgoing.append(msg)
                    m = msg.get("method")
                    rid = msg.get("id")
                    p = msg.get("params") or {}
                    if m == "winc/lspServers":
                        proc.stdin.write(encode_msg({"jsonrpc": "2.0", "id": rid, "result": {"servers": [{"name": "java-analyzer", "encoding": "utf-16"}]}}))
                        proc.stdin.flush()
                    elif m == "winc/lspRequest":
                        lsp_m = p.get("method")
                        res: object = []
                        if lsp_m == "textDocument/documentSymbol":
                            sym_calls[0] += 1
                            res = [
                                {
                                    "name": "Greeter",
                                    "kind": 11,
                                    "location": {"uri": iface.as_uri(), "range": {"start": {"line": 1, "character": 17}}},
                                }
                            ]
                        elif lsp_m == "textDocument/implementation" and sym_calls[0] >= 2:
                            res = [{"uri": impl.as_uri(), "range": {"start": {"line": 1, "character": 13}}}]
                        proc.stdin.write(encode_msg({"jsonrpc": "2.0", "id": rid, "result": {"result": res, "server": "java-analyzer", "encoding": "utf-16"}}))
                        proc.stdin.flush()
                    elif m == "winc/setDecorations":
                        items = p.get("items") or []
                        if any(it.get("id") == "impl:2" for it in items):
                            got_impl_deco.set()

            t = threading.Thread(target=responder, daemon=True)
            t.start()
            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/initialize", "params": {"locale": "zh-CN", "workspace": {"path": str(ws)}}}))
            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/documentOpened", "params": {"document": 11, "revision": 1, "path": str(iface), "remote": None, "language": "java"}}))
            proc.stdin.flush()

            self.assertTrue(got_impl_deco.wait(timeout=5.0))
            self.assertGreaterEqual(sym_calls[0], 2)

            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/exit", "params": {}}))
            proc.stdin.flush()
            proc.stdin.close()
            proc.wait(timeout=5)
            t.join(timeout=2)
            proc.stderr.close()
            proc.stdout.close()
            self.assertEqual(proc.returncode, 0)

    def test_spring_endpoints_constant_module_and_open_http(self) -> None:
        exe = find_bin("winc-spring-endpoints")
        with tempfile.TemporaryDirectory() as tmp:
            ws = Path(tmp)
            mod_dir = ws / "order-api"
            const_file = mod_dir / "src" / "main" / "java" / "com" / "example" / "ApiUrlConstants.java"
            ctrl_file = mod_dir / "src" / "main" / "java" / "com" / "example" / "OrderController.java"
            app_yml = mod_dir / "src" / "main" / "resources" / "application.yml"
            for p in (const_file, ctrl_file, app_yml):
                p.parent.mkdir(parents=True, exist_ok=True)
            (mod_dir / "pom.xml").write_text("<project/>", encoding="utf-8")
            app_yml.write_text("server:\n  port: 9091\n", encoding="utf-8")
            const_file.write_text(
                'package com.example;\npublic interface ApiUrlConstants {\n    String ADMIN = "/resource/orders";\n}\n',
                encoding="utf-8",
            )
            ctrl_file.write_text(
                "package com.example;\n"
                "import org.springframework.web.bind.annotation.*;\n"
                "@RestController\n"
                '@RequestMapping(ApiUrlConstants.ADMIN + "/settlement")\n'
                "public class OrderController {\n"
                '    @PostMapping("/list")\n'
                "    public String list() { return \"\"; }\n"
                "}\n",
                encoding="utf-8",
            )

            proc = subprocess.Popen(
                [str(exe)],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            )
            assert proc.stdin and proc.stdout and proc.stderr
            outgoing: list[dict] = []
            got_resolved_tree = threading.Event()
            got_open_http = threading.Event()

            def responder() -> None:
                while True:
                    headers: dict[str, str] = {}
                    while True:
                        line = proc.stdout.readline()
                        if not line:
                            return
                        if line in (b"\r\n", b"\n"):
                            break
                        if b":" in line:
                            k, v = line.decode("ascii").split(":", 1)
                            headers[k.strip().lower()] = v.strip()
                    length = int(headers.get("content-length") or 0)
                    if not length:
                        return
                    msg = json.loads(proc.stdout.read(length))
                    outgoing.append(msg)
                    m = msg.get("method")
                    rid = msg.get("id")
                    p = msg.get("params") or {}
                    if m == "winc/lspServers":
                        proc.stdin.write(encode_msg({"jsonrpc": "2.0", "id": rid, "result": {"servers": [{"name": "java-analyzer", "encoding": "utf-16"}]}}))
                        proc.stdin.flush()
                    elif m == "winc/lspRequest" and p.get("method") == "workspace/symbol":
                        res = [
                            {
                                "name": "POST /settlement/list",
                                "containerName": "OrderController",
                                "location": {"uri": ctrl_file.as_uri(), "range": {"start": {"line": 6, "character": 18}}},
                            }
                        ]
                        proc.stdin.write(encode_msg({"jsonrpc": "2.0", "id": rid, "result": {"result": res, "server": "java-analyzer", "encoding": "utf-16"}}))
                        proc.stdin.flush()
                    elif m in ("winc/render", "winc/update"):
                        dump = json.dumps(p, ensure_ascii=False)
                        if "/resource/orders/settlement/list" in dump and "mod:order-api" in dump:
                            got_resolved_tree.set()
                    elif m == "winc/openFile" and str(p.get("path") or "").endswith(".http"):
                        got_open_http.set()

            t = threading.Thread(target=responder, daemon=True)
            t.start()
            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/initialize", "params": {"locale": "zh-CN", "workspace": {"path": str(ws)}}}))
            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/pageOpened", "params": {"page": "endpoints", "tab": 1}}))
            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/documentOpened", "params": {"document": 7, "revision": 1, "path": str(ctrl_file), "remote": None, "language": "java"}}))
            proc.stdin.flush()

            self.assertTrue(got_resolved_tree.wait(timeout=5.0))
            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/click", "params": {"page": "endpoints", "tab": 1, "id": "open_http"}}))
            proc.stdin.flush()
            self.assertTrue(got_open_http.wait(timeout=5.0))

            open_http_msg = [m for m in outgoing if m.get("method") == "winc/openFile"][-1]
            http_path = Path(open_http_msg["params"]["path"])
            self.assertTrue(http_path.is_file())
            self.assertEqual(open_http_msg["params"]["line"], 2)
            self.assertNotIn("readOnly", open_http_msg["params"])
            content = http_path.read_text(encoding="utf-8")
            self.assertIn("POST http://localhost:9091/resource/orders/settlement/list", content)
            self.assertIn("Content-Type: application/json", content)

            proc.stdin.write(encode_msg({"jsonrpc": "2.0", "method": "winc/exit", "params": {}}))
            proc.stdin.flush()
            proc.stdin.close()
            proc.wait(timeout=5)
            t.join(timeout=2)
            proc.stderr.close()
            proc.stdout.close()
            self.assertEqual(proc.returncode, 0)


if __name__ == "__main__":
    unittest.main()
