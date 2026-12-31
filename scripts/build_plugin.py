"""Package a compiled Rust binary for a Winc code plugin as a Registry native archive."""

from __future__ import annotations

import argparse
import hashlib
import json
import platform as py_platform
import subprocess
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

PLUGIN_BINARIES = {
    "external-libraries": "winc-external-libraries",
    "spring-endpoints": "winc-spring-endpoints",
    "type-navigation": "winc-type-navigation",
}

ROOT = Path(__file__).resolve().parent.parent


def verify_binary_header(payload: bytes, platform: str, arch: str) -> None:
    if platform == "windows":
        assert payload[:2] == b"MZ", "Expected PE MZ header"
        pe_off = int.from_bytes(payload[60:64], "little")
        assert payload[pe_off : pe_off + 4] == b"PE\x00\x00", "Expected PE signature"
        machine = int.from_bytes(payload[pe_off + 4 : pe_off + 6], "little")
        expected = {"x64": 0x8664, "arm64": 0xAA64}[arch]
        assert machine == expected, f"Expected Windows {arch} machine {hex(expected)}, got {hex(machine)}"
    elif platform == "macos":
        assert payload[:4] == bytes.fromhex("cffaedfe"), "Expected 64-bit Mach-O header"
        cputype = int.from_bytes(payload[4:8], "little")
        expected = {"arm64": 0x100000C, "x64": 0x1000007}[arch]
        assert cputype == expected, f"Expected macOS {arch} cputype {hex(expected)}, got {hex(cputype)}"
    elif platform == "linux":
        assert payload[:4] == b"\x7fELF", "Expected ELF header"
        assert payload[4] == 2, "Expected 64-bit ELF"
        e_machine = int.from_bytes(payload[18:20], "little")
        expected = {"x64": 0x3E, "arm64": 0xB7}[arch]
        assert e_machine == expected, f"Expected Linux {arch} e_machine {hex(expected)}, got {hex(e_machine)}"


def encode_frame(obj: dict) -> bytes:
    body = json.dumps(obj, ensure_ascii=False).encode("utf-8")
    return f"Content-Length: {len(body)}\r\n\r\n".encode("ascii") + body


def smoke_test_binary(exe_path: Path) -> None:
    proc = subprocess.Popen(
        [str(exe_path)],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    assert proc.stdin and proc.stdout
    stdin_bytes = encode_frame({"jsonrpc": "2.0", "method": "winc/initialize", "params": {"locale": "en-US"}})
    stdin_bytes += encode_frame({"jsonrpc": "2.0", "method": "winc/exit", "params": {}})
    _, stderr = proc.communicate(stdin_bytes, timeout=20)
    if proc.returncode != 0:
        raise RuntimeError(f"Binary smoke test failed ({proc.returncode}): {stderr.decode('utf-8', errors='replace')}")


def write_native_zip(out_zip: Path, bin_name: str, payload: bytes) -> dict[str, object]:
    out_zip.parent.mkdir(parents=True, exist_ok=True)
    with ZipFile(out_zip, "w") as zf:
        info = ZipInfo(bin_name)
        info.create_system = 3
        info.external_attr = 0o100755 << 16
        zf.writestr(info, payload, compress_type=ZIP_DEFLATED)
    raw_zip = out_zip.read_bytes()
    return {
        "file": out_zip.name,
        "sha256": hashlib.sha256(raw_zip).hexdigest(),
        "size": len(raw_zip),
    }


def package_one(
    plugin_dir_name: str,
    platform: str,
    arch: str,
    bin_dir: Path,
    out_dir: Path,
    skip_smoke: bool,
) -> dict[str, object]:
    plugin_path = ROOT / "plugins" / plugin_dir_name
    manifest = json.loads((plugin_path / "plugin.json").read_text(encoding="utf-8"))
    version = manifest["version"]
    bin_stem = PLUGIN_BINARIES[plugin_dir_name]
    ext = ".exe" if platform == "windows" else ""
    bin_name = bin_stem + ext
    built_exe = bin_dir / bin_name
    if not built_exe.is_file():
        raise FileNotFoundError(f"Expected compiled Rust binary at {built_exe}")

    payload = built_exe.read_bytes()
    verify_binary_header(payload, platform, arch)

    host_machine = py_platform.machine().lower()
    host_arch = "arm64" if host_machine in ("arm64", "aarch64") else ("x64" if host_machine in ("x86_64", "amd64") else host_machine)
    if not skip_smoke and host_arch == arch:
        smoke_test_binary(built_exe)

    zip_name = f"{bin_stem}-{version}-{platform}-{arch}-native.zip"
    meta = write_native_zip(out_dir / zip_name, bin_name, payload)
    meta.update({"plugin": plugin_dir_name, "version": version, "platform": platform, "arch": arch})
    return meta


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--plugin", choices=[*PLUGIN_BINARIES.keys(), "all"], default="all")
    parser.add_argument("--platform", choices=("macos", "linux", "windows"), required=True)
    parser.add_argument("--arch", choices=("arm64", "x64"), required=True)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=ROOT / "dist")
    parser.add_argument("--skip-smoke", action="store_true")
    args = parser.parse_args()

    targets = list(PLUGIN_BINARIES.keys()) if args.plugin == "all" else [args.plugin]
    results = []
    for name in targets:
        results.append(package_one(name, args.platform, args.arch, args.bin_dir, args.out, args.skip_smoke))
    print(json.dumps(results, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
