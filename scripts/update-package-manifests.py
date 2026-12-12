#!/usr/bin/env python3
"""更新 Scoop 清单与 Homebrew cask 的版本号和校验和。

发布后由 .github/workflows/package-repos.yml 调用，也可本地执行：
    python3 scripts/update-package-manifests.py --tag v0.1.22
"""

import argparse
import json
import os
import pathlib
import re
import sys
import urllib.request

REPO = "fluxdb-alt/fluxDB"
ROOT = pathlib.Path(__file__).resolve().parent.parent
SCOOP_MANIFEST = ROOT / "bucket" / "fluxdb.json"
CASK = ROOT / "Casks" / "fluxdb.rb"


def release_digests(tag: str) -> dict[str, str]:
    """返回发布资产名到 sha256 摘要的映射。

    发布资产不再附带 .sha256 文件，摘要取自 GitHub Release API 的 digest 字段。
    """
    request = urllib.request.Request(
        f"https://api.github.com/repos/{REPO}/releases/tags/{tag}",
        headers={"Accept": "application/vnd.github+json"},
    )
    token = os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN")
    if token:
        request.add_header("Authorization", f"Bearer {token}")
    with urllib.request.urlopen(request, timeout=30) as response:
        release = json.load(response)
    return {
        asset["name"]: asset.get("digest") or "" for asset in release.get("assets", [])
    }


def asset_sha256(digests: dict[str, str], name: str) -> str:
    digest = digests.get(name, "")
    if not digest.startswith("sha256:"):
        raise SystemExit(f"发布资产 {name} 缺少 sha256 摘要")
    value = digest.removeprefix("sha256:").lower()
    if len(value) != 64 or any(character not in "0123456789abcdef" for character in value):
        raise SystemExit(f"发布资产 {name} 的 sha256 摘要无效")
    return value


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

    digests = release_digests(args.tag)
    update_scoop(
        version, asset_sha256(digests, f"FluxDB-{version}-windows-x64-setup.exe")
    )
    update_cask(
        version,
        asset_sha256(digests, f"FluxDB-{version}-macos-arm64.dmg"),
        asset_sha256(digests, f"FluxDB-{version}-macos-x64.dmg"),
    )
    print(f"updated package manifests to {version}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
