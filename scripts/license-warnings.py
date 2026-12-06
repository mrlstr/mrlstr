"""Emit non-fatal review warnings for weak-copyleft dependencies."""

import json
import subprocess

metadata = json.loads(subprocess.check_output(
    ["cargo", "metadata", "--format-version", "1", "--locked"],
    text=True,
    encoding="utf-8",
))
for package in metadata["packages"]:
    if "MPL-2.0" in (package.get("license") or ""):
        print(
            f"::warning::MPL-2.0 dependency {package['name']} "
            f"{package['version']}: review file-level obligations"
        )
