#!/usr/bin/env python3
"""Seal pull-request scope check (DR-GOV-2026-12-14-010, docs/70 "Landing on main").

A seal is the dossier record of work that has already landed: graph status and
evidence refs, retained evidence files, the regenerated manifest and, when a
milestone rolls up, its docs/98 row. Seals land through a pull request from a
`seal/*` branch like every other change. This check keeps such a pull request
to that record: it fails when the change set contains anything else, so a seal
cannot carry product code, tooling, tests, workflow or specification edits.

It is a guard against a mistaken seal, not against its author: on a pull
request the workflow that calls it comes from the pull request too. CI runs the
copy of this file on the base branch, so a seal cannot change its own judge,
but only review stops a pull request that edits the workflow itself (docs/72).

Usage:
  seal_scope.py --base <rev> --head <rev>   # reads `git diff --raw`
  seal_scope.py --stdin                     # STATUS<TAB>PATH[<TAB>OLD_MODE<TAB>NEW_MODE] lines
  seal_scope.py --self-test

Exit 0 when every change is permitted, 1 otherwise. Standard library only.
"""
import argparse
import subprocess
import sys

# Regenerated or rolled-up files: a seal may modify them, never add or delete.
MODIFY_ONLY = (
    "graph/project-graph.json",
    "graph/PROJECT_GRAPH.md",
    "MANIFEST.md",
    "manifest.json",
    "docs/98_BUILD_MANIFEST.md",
)
# Retained evidence: a seal may add files or change existing ones, never remove.
ADD_OR_MODIFY_PREFIX = "evidence/"
# Every seal file is a regular, non-executable file: no symlink (which would
# make the manifest hash a file somewhere else), no gitlink, no executable bit.
REGULAR = "100644"
ABSENT = "000000"


def violations(changes):
    """changes: iterable of (status, path, old_mode, new_mode). Returns refusal strings."""
    out = []
    seen = 0
    for status, path, old_mode, new_mode in changes:
        seen += 1
        if path in MODIFY_ONLY:
            if status != "M":
                out.append("%s %s: a seal may only modify this file" % (status, path))
                continue
        elif path.startswith(ADD_OR_MODIFY_PREFIX) and ".." not in path.split("/"):
            if status not in ("A", "M"):
                out.append("%s %s: a seal may add or change evidence, not remove, rename or retype it" % (status, path))
                continue
        else:
            out.append("%s %s: not a seal file" % (status, path))
            continue
        if new_mode != REGULAR or old_mode not in (REGULAR, ABSENT):
            out.append("%s %s: mode %s -> %s; a seal file is a regular non-executable file" % (status, path, old_mode, new_mode))
    if seen == 0:
        out.append("the change set is empty: nothing to seal")
    return out


def parse(text):
    """Lines of `STATUS<TAB>PATH[<TAB>OLD_MODE<TAB>NEW_MODE]`; modes default to a regular file."""
    changes = []
    for line in text.splitlines():
        if not line.strip():
            continue
        parts = line.split("\t")
        if len(parts) == 2:
            status, path = parts
            old_mode, new_mode = (ABSENT if status == "A" else REGULAR), REGULAR
        elif len(parts) == 4:
            status, path, old_mode, new_mode = parts
        else:
            raise SystemExit("seal_scope: unreadable change line: %r" % line)
        changes.append((status, path, old_mode, new_mode))
    return changes


def git_changes(base, head):
    # --raw -z: one record per change with both modes, paths unquoted and
    # NUL-terminated; --no-renames so a move is a delete plus an add.
    proc = subprocess.run(["git", "diff", "--raw", "-z", "--no-renames", "--no-abbrev", base, head],
                          capture_output=True)
    if proc.returncode != 0:
        raise SystemExit("seal_scope: git diff failed: %s" % proc.stderr.decode("utf-8", "replace").strip())
    fields = proc.stdout.decode("utf-8", "surrogateescape").split("\0")
    changes = []
    i = 0
    while i < len(fields) and fields[i]:
        meta = fields[i].split(" ")
        if len(meta) != 5 or not meta[0].startswith(":") or i + 1 >= len(fields):
            raise SystemExit("seal_scope: unreadable git diff record: %r" % fields[i])
        changes.append((meta[4], fields[i + 1], meta[0][1:], meta[1]))
        i += 2
    return changes


def self_test():
    def cs(*pairs):
        return parse("".join("\t".join(p) + "\n" for p in pairs))

    ok = [
        cs(("M", "graph/project-graph.json"), ("M", "graph/PROJECT_GRAPH.md"), ("M", "MANIFEST.md"), ("M", "manifest.json")),
        cs(("M", "manifest.json"), ("A", "evidence/m10/PX-050/ci-run-1.json"), ("M", "evidence/m10/PX-050/TASK_CARD.md")),
        cs(("M", "docs/98_BUILD_MANIFEST.md"), ("M", "manifest.json"), ("A", "evidence/dossier-gov-010/seal.json")),
        cs(("M", "manifest.json"), ("A", "evidence/m10/PX-050/a b.txt", ABSENT, REGULAR)),
    ]
    bad = [
        [],
        cs(("M", "manifest.json"), ("M", "tools/test_dossier.py")),
        cs(("M", "manifest.json"), ("M", "tools/seal_scope.py")),
        cs(("M", "manifest.json"), ("M", ".github/workflows/ci.yml")),
        cs(("M", "manifest.json"), ("M", "docs/97_DOSSIER_MAINTENANCE_LOG.md")),
        cs(("M", "manifest.json"), ("M", "docs/decisions/DR-PX-2026-11-11-021-measured-workspace.md")),
        cs(("M", "manifest.json"), ("M", "AGENTS.md")),
        cs(("M", "manifest.json"), ("M", "crates/core-runtime/src/lib.rs")),
        cs(("M", "manifest.json"), ("A", "docs/98_BUILD_MANIFEST.md")),
        cs(("D", "manifest.json")),
        cs(("A", "graph/extra.json")),
        cs(("M", "manifest.json"), ("D", "evidence/m10/PX-050/TASK_CARD.md")),
        cs(("M", "manifest.json"), ("T", "evidence/m10/PX-050/TASK_CARD.md")),
        cs(("M", "manifest.json"), ("A", "evidence/../tools/x.py")),
        cs(("M", "manifest.json"), ("A", "evidence")),
        cs(("M", "manifest.json"), ("A", "evidencex/a.txt")),
        cs(("M", "manifest.json"), ("A", "Evidence/a.txt")),
        cs(("M", "manifest.json"), ("R100", "evidence/a.txt")),
        cs(("MM", "manifest.json")),
        cs(("M", "manifest.json"), ("AD", "evidence/a.txt")),
        cs(("M", "manifest.json"), ("A", "evidence/link.py", ABSENT, "120000")),
        cs(("M", "manifest.json"), ("A", "evidence/sub", ABSENT, "160000")),
        cs(("M", "manifest.json"), ("M", "evidence/run.sh", REGULAR, "100755")),
        cs(("M", "manifest.json"), ("A", "evidence/run.sh", ABSENT, "100755")),
        cs(("M", "manifest.json", "120000", REGULAR)),
    ]
    for case in ok:
        assert violations(case) == [], case
    for case in bad:
        assert violations(case), case
    print("seal_scope self-test: %d permitted and %d refused change sets behave as specified" % (len(ok), len(bad)))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--base")
    ap.add_argument("--head")
    ap.add_argument("--stdin", action="store_true")
    ap.add_argument("--self-test", action="store_true")
    args = ap.parse_args()
    if args.self_test:
        self_test()
        return 0
    if args.stdin:
        changes = parse(sys.stdin.read())
    elif args.base and args.head:
        changes = git_changes(args.base, args.head)
    else:
        ap.error("give --base and --head, --stdin, or --self-test")
    found = violations(changes)
    if found:
        print("seal_scope: this is not a seal-only change set (docs/70, Landing on main):")
        for v in found:
            print("  " + v)
        return 1
    print("seal_scope: %d changed files, all seal files" % len(changes))
    return 0


if __name__ == "__main__":
    sys.exit(main())
