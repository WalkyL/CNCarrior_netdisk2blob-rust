#!/usr/bin/env python3
# SPDX-License-Identifier: LicenseRef-CCBG-Commercial
# Copyright (c) 2026 walky

"""Render Homebrew / winget package manifests from their Mustache-style templates.

Templates live under packaging/{homebrew,winget}/*.template and use {{VERSION}},
{{TAG}}, {{WINDOWS_X86_64_SHA256}}, {{MACOS_X86_64_SHA256}}, {{MACOS_ARM64_SHA256}}
placeholders. Artifact SHA256 values are read from ``<artifacts-dir>/<name>.sha256``
sidecars (the format written by scripts/release-local.sh).

Winget manifests are always renderable once a Windows x86_64 artifact exists. The
Homebrew formula additionally needs the macOS x86_64 and arm64 artifact hashes
(produced on a Darwin host / build-runner); when they are absent the formula is
reported as skipped rather than rendered with broken hashes.

Usage:
  scripts/render-package-manifests.py --tag <TAG> --version <VERSION> \
      --artifacts-dir <dir> [--out-dir <dir>]
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_PACKAGING = ROOT / "packaging"
DEFAULT_OUTPUT = ROOT / "target" / "package-manifests"

WINGET_MANIFESTS = [
    ("winget/AGI2030.CarrierCloudBlobGateway.yaml.template", "AGI2030.CarrierCloudBlobGateway.yaml"),
    ("winget/AGI2030.CarrierCloudBlobGateway.installer.yaml.template", "AGI2030.CarrierCloudBlobGateway.installer.yaml"),
    ("winget/AGI2030.CarrierCloudBlobGateway.locale.en-US.yaml.template", "AGI2030.CarrierCloudBlobGateway.locale.en-US.yaml"),
]
HOMEBREW_MANIFESTS = [
    ("homebrew/carrier-cloud-blob-gateway.rb.template", "carrier-cloud-blob-gateway.rb"),
]

# The SHA256 sidecars (with the .sha256 suffix) that each family needs.
WINDOWS_SIDECAR = "ccbg-windows-x86_64.zip.sha256"
MACOS_X86_SIDECAR = "ccbg-macos-x86_64.tar.gz.sha256"
MACOS_ARM64_SIDECAR = "ccbg-macos-arm64.tar.gz.sha256"

PLACEHOLDER_PATTERN = re.compile(r"\{\{[A-Z0-9_]+\}\}")


def read_sidecar_sha256(artifacts_dir: Path, sidecar_name: str) -> str | None:
    """Read the first whitespace-separated token of a .sha256 sidecar."""
    sidecar = artifacts_dir / sidecar_name
    if not sidecar.is_file():
        return None
    text = sidecar.read_text(encoding="utf-8", errors="replace").strip()
    if not text:
        return None
    return text.split()[0]


def render_text(text: str, placeholders: dict[str, str]) -> str:
    rendered = text
    for key, value in placeholders.items():
        rendered = rendered.replace(key, value)
    return rendered


def ensure_no_unresolved(text: str, source: str) -> None:
    unresolved = sorted(set(PLACEHOLDER_PATTERN.findall(text)))
    if unresolved:
        raise SystemExit(
            f"error: unresolved placeholders in {source}: {', '.join(unresolved)}"
        )


def validate_winget_yaml(path: Path) -> dict:
    """Validate a winget manifest YAML and return its parsed document."""
    try:
        import yaml  # type: ignore
    except ImportError:
        raise SystemExit("error: PyYAML is required to validate winget manifests")

    data = yaml.safe_load(path.read_text(encoding="utf-8"))
    if not isinstance(data, dict):
        raise SystemExit(f"error: {path.name} is not a YAML mapping")
    for field in ("PackageIdentifier", "PackageVersion", "ManifestType", "ManifestVersion"):
        if field not in data:
            raise SystemExit(f"error: {path.name} missing required field {field}")
    if data["ManifestType"] == "installer":
        installers = data.get("Installers", [])
        if not installers:
            raise SystemExit(f"error: {path.name} has no Installers")
        for inst in installers:
            if not inst.get("InstallerSha256"):
                raise SystemExit(f"error: {path.name} Installer missing InstallerSha256")
            if not re.fullmatch(r"[0-9a-f]{64}", inst["InstallerSha256"]):
                raise SystemExit(f"error: {path.name} InstallerSha256 is not 64 hex chars")
    return data


def validate_homebrew_formula(path: Path) -> None:
    text = path.read_text(encoding="utf-8")
    if "class CarrierCloudBlobGateway < Formula" not in text:
        raise SystemExit(f"error: {path.name} does not declare the expected formula class")
    if "version \"" not in text:
        raise SystemExit(f"error: {path.name} missing version")
    if "sha256 \"" not in text:
        raise SystemExit(f"error: {path.name} missing sha256")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tag", required=True, help="release tag, e.g. v0.1.13-rc1")
    parser.add_argument("--version", required=True, help="release version, e.g. 0.1.13")
    parser.add_argument(
        "--artifacts-dir",
        required=True,
        help="directory holding the .sha256 sidecars (release-local staging dir)",
    )
    parser.add_argument("--out-dir", default=str(DEFAULT_OUTPUT))
    parser.add_argument("--packaging-dir", default=str(DEFAULT_PACKAGING))
    args = parser.parse_args()

    packaging = Path(args.packaging_dir).resolve()
    artifacts_dir = Path(args.artifacts_dir).resolve()
    out_dir = Path(args.out_dir).resolve()
    if not artifacts_dir.is_dir():
        raise SystemExit(f"error: artifacts dir not found: {artifacts_dir}")

    windows_sha = read_sidecar_sha256(artifacts_dir, WINDOWS_SIDECAR)
    macos_x86_sha = read_sidecar_sha256(artifacts_dir, MACOS_X86_SIDECAR)
    macos_arm64_sha = read_sidecar_sha256(artifacts_dir, MACOS_ARM64_SIDECAR)

    placeholders = {
        "{{VERSION}}": args.version,
        "{{TAG}}": args.tag,
        "{{WINDOWS_X86_64_SHA256}}": windows_sha or "",
        "{{MACOS_X86_64_SHA256}}": macos_x86_sha or "",
        "{{MACOS_ARM64_SHA256}}": macos_arm64_sha or "",
    }

    # winget (Windows-only) — renderable whenever the Windows artifact exists.
    if not windows_sha:
        print("winget: skipped (missing " + WINDOWS_SIDECAR + ")", file=sys.stderr)
    else:
        for template_rel, out_name in WINGET_MANIFESTS:
            template = packaging / template_rel
            if not template.is_file():
                raise SystemExit(f"error: missing template {template}")
            rendered = render_text(template.read_text(encoding="utf-8"), placeholders)
            ensure_no_unresolved(rendered, str(template))
            out_file = out_dir / "winget" / out_name
            out_file.parent.mkdir(parents=True, exist_ok=True)
            out_file.write_text(rendered, encoding="utf-8")
            validate_winget_yaml(out_file)
            print(f"winget: wrote {out_file.relative_to(ROOT)} (validated)")
        print(f"winget: 3/3 manifests rendered + validated")

    # Homebrew — requires macOS artifacts (Darwin host / build-runner).
    if not (macos_x86_sha and macos_arm64_sha):
        print(
            "homebrew: skipped (need macOS x86_64 + arm64 hashes; "
            "built on a Darwin host / build-runner)",
            file=sys.stderr,
        )
    else:
        for template_rel, out_name in HOMEBREW_MANIFESTS:
            template = packaging / template_rel
            if not template.is_file():
                raise SystemExit(f"error: missing template {template}")
            rendered = render_text(template.read_text(encoding="utf-8"), placeholders)
            ensure_no_unresolved(rendered, str(template))
            out_file = out_dir / "homebrew" / out_name
            out_file.parent.mkdir(parents=True, exist_ok=True)
            out_file.write_text(rendered, encoding="utf-8")
            validate_homebrew_formula(out_file)
            print(f"homebrew: wrote {out_file.relative_to(ROOT)} (validated)")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
