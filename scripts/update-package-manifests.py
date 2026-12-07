#!/usr/bin/env python3
"""更新 Scoop 清单与 Homebrew cask 的版本号和校验和。

发布后由 .github/workflows/package-repos.yml 调用，也可本地执行：
    python3 scripts/update-package-manifests.py --tag v0.1.22
"""

import argparse
import json
import pathlib
import re
import sys
import urllib.request

REPO = "fluxdb-alt/fluxDB"
ROOT = pathlib.Path(__file__).resolve().parent.parent
SCOOP_MANIFEST = ROOT / "bucket" / "fluxdb.json"
CASK = ROOT / "Casks" / "fluxdb.rb"


def asset_sha256(tag: str, name: str) -> str:
    """读取发布资产旁的 .sha256 文件，取第一个字段。"""
    url = f"https://github.com/{REPO}/releases/download/{tag}/{name}.sha256"
    with urllib.request.urlopen(url, timeout=30) as response:
        return response.read().decode("utf-8").split()[0]


def update_scoop(version: str, digest: str) -> None:
    manifest = json.loads(SCOOP_MANIFEST.read_text(encoding="utf-8"))
    manifest["version"] = version
    arch = manifest["architecture"]["64bit"]
    arch["url"] = (
        f"https://github.com/{REPO}/releases/download/v{version}/"
        f"FluxDB-{version}-windows-x64-setup.exe"
    )
    arch["hash"] = digest
    SCOOP_MANIFEST.write_text(
        json.dumps(manifest, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )


def update_cask(version: str, arm: str, intel: str) -> None:
    text = CASK.read_text(encoding="utf-8")
    text, version_hits = re.subn(
        r'^  version ".*"$', f'  version "{version}"', text, count=1, flags=re.M
    )
    text, arm_hits = re.subn(
        r'(  sha256 arm:\s+")[0-9a-f]{64}(")', rf"\g<1>{arm}\g<2>", text, count=1
    )
    text, intel_hits = re.subn(
        r'( +intel: ")[0-9a-f]{64}(")', rf"\g<1>{intel}\g<2>", text, count=1
    )
    if not (version_hits and arm_hits and intel_hits):
        raise SystemExit(f"{CASK} 格式不匹配，无法自动更新")
    CASK.write_text(text, encoding="utf-8")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tag", required=True, help="发布 tag，如 v0.1.22")
    args = parser.parse_args()

    version = args.tag.removeprefix("v")
    if not version:
        parser.error("tag 不能为空")

    update_scoop(
        version, asset_sha256(args.tag, f"FluxDB-{version}-windows-x64-setup.exe")
    )
    update_cask(
        version,
        asset_sha256(args.tag, f"FluxDB-{version}-macos-arm64.dmg"),
        asset_sha256(args.tag, f"FluxDB-{version}-macos-x64.dmg"),
    )
    print(f"updated package manifests to {version}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
