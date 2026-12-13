"""Verify that every commit in a range carries a matching Signed-off-by trailer."""

import os
import re
import subprocess
import sys

BOT_AUTHOR = re.compile(r"\[bot\]@users\.noreply\.github\.com$", re.IGNORECASE)
TRAILER_EMAIL = re.compile(r"<([^<>]+)>")


def git(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run(["git", *args], capture_output=True, encoding="utf-8")


def main() -> int:
    base = os.environ.get("BASE_SHA")
    head = os.environ.get("HEAD_SHA")
    if base and head:
        pass
    elif base or head:
        print("::error::BASE_SHA and HEAD_SHA must both be set")
        return 1
    elif len(sys.argv) == 3:
        base, head = sys.argv[1], sys.argv[2]
    elif len(sys.argv) != 1:
        print("usage: dco-check.py [BASE HEAD]")
        return 1
    else:
        base, head = "origin/main", "HEAD"
    # pull_request base.sha can be stale while main moves on, and merge-base also excludes main commits a PR merged into itself.
    merged = git("merge-base", base, head)
    if merged.returncode != 0:
        print(f"::error::Cannot find merge base of {base} and {head}: {merged.stderr.strip()}")
        return 1
    base = merged.stdout.strip()
    rev_range = f"{base}..{head}"
    print(f"Checking sign-offs on {rev_range}")

    # Merge commits are skipped on purpose: main squash-merges, so they never
    # reach main, and the squash commit keeps the trailers.
    listing = git("rev-list", "--no-merges", "--reverse", rev_range)
    if listing.returncode != 0:
        print(f"::error::Cannot resolve {rev_range}: {listing.stderr.strip()}")
        return 1
    commits = [line for line in listing.stdout.splitlines() if line]

    signed = 0
    exempt = 0
    failures = []
    for sha in commits:
        # Trailers are multi-line, so they come last in the NUL-separated record.
        record = git(
            "show",
            "-s",
            "--format=%an%x00%ae%x00%s%x00%(trailers:key=Signed-off-by,valueonly)",
            sha,
        )
        if record.returncode != 0:
            print(f"::error::Cannot read {sha}: {record.stderr.strip()}")
            return 1
        _author_name, author_email, subject, trailer_block = record.stdout.split("\0", 3)
        trailer_emails = [
            match.group(1)
            for match in (TRAILER_EMAIL.search(line) for line in trailer_block.splitlines())
            if match
        ]
        if BOT_AUTHOR.search(author_email):
            # Dependabot and other GitHub Apps do not sign off.
            exempt += 1
        elif not trailer_emails:
            failures.append((sha, subject, "no Signed-off-by trailer"))
        elif any(email.lower() == author_email.lower() for email in trailer_emails):
            signed += 1
        else:
            failures.append((
                sha,
                subject,
                f"Signed-off-by emails ({', '.join(trailer_emails)}) "
                f"do not match author email ({author_email})",
            ))

    for sha, subject, reason in failures:
        print(f"::error::{sha[:12]} {subject}: {reason}")
    print(
        f"Checked {len(commits)} commits in {rev_range}: "
        f"{signed} signed, {exempt} exempt bot commits, "
        f"{len(failures)} missing or mismatched sign-offs"
    )
    if failures:
        print(
            f"Fix with git commit --amend -s for the last commit or "
            f"git rebase --signoff {base} for several, then force-push the branch."
        )
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
