"""Reject restricted paths or content unless an exact tracked path is approved."""

from pathlib import Path
import re
import subprocess
import sys


def main() -> int:
    # Split tokens prevent this public guard's source from matching itself.
    words = [
        "busi" + "ness", "pri" + "cing", "custo" + "mers",
        "hand" + "off", "questio" + "nnaire", "open-" + "questions",
    ]
    pattern = re.compile("|".join(words).encode("ascii"), re.IGNORECASE)
    allow_path = ".github/private-content-allow.txt"
    approved = {
        line.strip()
        for line in Path(allow_path).read_text(encoding="utf-8").splitlines()
        if line.strip() and not line.lstrip().startswith("#")
    }
    paths = subprocess.check_output(["git", "ls-files", "-z"]).split(b"\0")
    violations = []
    for raw_path in paths:
        if not raw_path:
            continue
        path = raw_path.decode("utf-8")
        if path == allow_path or path in approved:
            continue
        # Scan staged/tracked bytes, not an ignored file or an outside symlink target.
        content = subprocess.check_output(["git", "show", f":{path}"])
        if pattern.search(raw_path) or pattern.search(content):
            violations.append(path)
    for path in violations:
        print(f"::error file={path}::Restricted material requires explicit approval")
    print(f"Scanned {len(paths) - 1} tracked paths; {len(violations)} violations")
    return int(bool(violations))


if __name__ == "__main__":
    sys.exit(main())
