"""Pin prebuilt GitHub Release binary URLs, SHA-256 digests, and sizes into plugin.json manifests."""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path

from build_plugin import PLUGIN_BINARIES, ROOT

ORDERED_TARGETS = (
    "macos-arm64",
    "macos-x64",
    "linux-arm64",
    "linux-x64",
    "windows-arm64",
    "windows-x64",
)


def pin_manifests(repo: str, tag: str, assets_dir: Path) -> None:
    files_by_name = {p.name: p for p in assets_dir.rglob("*-native.zip") if p.is_file()}
    for plugin_dir_name, bin_stem in PLUGIN_BINARIES.items():
        manifest_path = ROOT / "plugins" / plugin_dir_name / "plugin.json"
        data = json.loads(manifest_path.read_text(encoding="utf-8"))
        version = data["version"]

        binaries: dict[str, dict[str, object]] = {}
        platforms_seen: list[str] = []
        for target in ORDERED_TARGETS:
            platform, _ = target.split("-", 1)
            asset_name = f"{bin_stem}-{version}-{target}-native.zip"
            asset_path = files_by_name.get(asset_name)
            if asset_path is None:
                continue
            raw = asset_path.read_bytes()
            binaries[target] = {
                "url": f"https://github.com/{repo}/releases/download/{tag}/{asset_name}",
                "sha256": hashlib.sha256(raw).hexdigest(),
                "size": len(raw),
            }
            if platform not in platforms_seen:
                platforms_seen.append(platform)

        if not binaries:
            raise FileNotFoundError(f"No matching *-native.zip release assets found for {plugin_dir_name} {version}")

        expected = {f"{p}-{a}" for p in platforms_seen for a in ("arm64", "x64")}
        missing = sorted(expected - binaries.keys())
        if missing:
            raise RuntimeError(f"Missing target archives for {plugin_dir_name}: {', '.join(missing)}")

        bin_unix = f"${{plugin:dir}}/.winc-bin/{bin_stem}"
        bin_win = f"${{plugin:dir}}/.winc-bin/{bin_stem}.exe"
        cmd_map = {}
        for p in platforms_seen:
            cmd_map[p] = bin_win if p == "windows" else bin_unix

        old_main = data.get("main") or {}
        new_main: dict[str, object] = {
            "command": cmd_map,
            "platforms": platforms_seen,
            "binaries": binaries,
        }
        if "documents" in old_main:
            new_main["documents"] = old_main["documents"]
        data["main"] = new_main
        data["platforms"] = platforms_seen

        if plugin_dir_name != "external-libraries":
            perms: list[object] = [{"kind": "file", "scope": "all"}]
            if any(p in ("macos", "linux") for p in platforms_seen):
                perms.append({"kind": "process", "command": bin_unix})
            if "windows" in platforms_seen:
                perms.append({"kind": "process", "command": bin_win})
            data["permissions"] = perms

        manifest_path.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(f"Pinned {plugin_dir_name} ({version}): {', '.join(binaries.keys())}")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--repo", default="FantasyDream/winc-plugins")
    parser.add_argument("--tag", required=True)
    parser.add_argument("--assets-dir", type=Path, required=True)
    args = parser.parse_args()
    pin_manifests(args.repo, args.tag, args.assets_dir)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
