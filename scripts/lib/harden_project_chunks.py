#!/usr/bin/env python3
"""Chunk the tracked files for a project sweep and record each file's outcome.

INVARIANT: this file names no crate, module or source folder. Scope comes from
the caller, and structure comes from `git ls-files`.
"""
import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import re
import subprocess
import sys

LINE_CAP = 8000
RUN_CHUNKS = 8
PAYLOAD_LIMIT = 60 * 1024
SWEPT = "ProjectSweepCompleted"
CROSS_CHECKED = "ProjectCrossChecksCompleted"
COMMENT = re.compile(rb"\s*(?://+!?|/\*+|#+|<!--|--|;+)\s*(.*)")
GENERATED = re.compile(rb"(?i)auto-?generated\b|code generated\b|.*@generated\b")


def git(*args, stdin=None):
    return subprocess.run(["git", *args], input=stdin, stdout=subprocess.PIPE, check=True).stdout


def repo_root():
    return os.fsdecode(git("rev-parse", "--show-toplevel").removesuffix(b"\n"))


def refuse_dirty_tree():
    if git("status", "--porcelain"):
        raise ValueError("the tree has uncommitted changes, so its files do not match their recorded blob ids")


def generated_header(content):
    """True when the file's first comment opens with a generated marker."""
    for line in content.splitlines()[:20]:
        if not line.strip() or line.startswith(b"#!"):
            continue
        comment = COMMENT.match(line)
        return bool(comment and GENERATED.match(comment[1]))
    return False


def tracked(paths):
    """Return (files, skipped) for the tracked files under `paths`."""
    entries = {}
    for path in paths:
        listed = git("ls-files", "--full-name", "-s", "-z", "--", path).split(b"\0")[:-1]
        if not listed:
            raise ValueError(f"no tracked files at {path}")
        for entry in listed:
            meta, name = entry.split(b"\t", 1)
            mode, blob, _stage = meta.decode().split()
            entries[os.fsdecode(name)] = (mode, blob)
    root = Path(repo_root())
    names = b"".join(os.fsencode(name) + b"\0" for name in entries)
    fields = git("-C", str(root), "check-attr", "-z", "--stdin", "linguist-generated", stdin=names).split(b"\0")
    declared = {os.fsdecode(name) for name, value in zip(fields[::3], fields[2::3])
                if value in {b"set", b"true"}}
    files, skipped = [], []
    for name, (mode, blob) in sorted(entries.items()):
        if not mode.startswith("100"):
            skipped.append(dict(path=name, reason="not a regular file"))
            continue
        content = (root / name).read_bytes()
        if b"\0" in content[:8000]:
            skipped.append(dict(path=name, reason="binary"))
        elif name in declared or generated_header(content):
            skipped.append(dict(path=name, reason="generated"))
        else:
            files.append(dict(path=name, blob=blob, lines=len(content.splitlines())))
    return files, skipped


def query(event_type):
    """Yield every stored event of a type, newest first."""
    cursor = []
    while True:
        page = json.loads(subprocess.check_output(
            ["lucidos", "events", "query", "--type", event_type, "--limit", "1000", *cursor]))
        if not page:
            return
        yield from page
        following = ["--before-event-id", page[-1]["id"]]
        if following == cursor:
            raise ValueError("event pagination stopped advancing")
        cursor = following


def has_history():
    return bool(os.environ.get("LUCIDOS_THREAD_ID"))


def outcomes():
    """Map (path, blob) to (planned_at, is_open). The latest plan wins, then open."""
    latest = {}
    if not has_history():
        print("Not in a Lucidos thread: no sweep history, so every file counts as unread.", file=sys.stderr)
        return latest
    for event in query(SWEPT):
        payload = event["payload"]
        for file in payload["files"]:
            key = (file["path"], file["blob"])
            latest[key] = max(latest.get(key, ("", False)),
                              (payload["planned_at"], file["outcome"] == "open"))
    return latest


def folder_tree(files):
    root = dict(name="", lines=0, folders={}, files=[])
    for file in files:
        node = root
        node["lines"] += file["lines"]
        *folders, _name = file["path"].split("/")
        for folder in folders:
            node = node["folders"].setdefault(
                folder, dict(name=f"{node['name']}{folder}/", lines=0, folders={}, files=[]))
            node["lines"] += file["lines"]
        node["files"].append(file)
    return root


def everything(node):
    for folder in node["folders"].values():
        yield from everything(folder)
    yield from node["files"]


def units(node):
    """Yield the largest groups of whole files that fit one chunk."""
    if node["lines"] <= LINE_CAP:
        yield list(everything(node))
        return
    for folder in node["folders"].values():
        yield from units(folder)
    for file in node["files"]:
        yield [file]


def batches(files):
    """Yield lists of chunks that must stay in one run. Only a split file has several."""
    chunk, size = [], 0
    for unit in units(folder_tree(files)):
        lines = sum(f["lines"] for f in unit)
        if chunk and size + lines > LINE_CAP:
            yield [chunk]
            chunk, size = [], 0
        if lines > LINE_CAP:
            yield [[dict(unit[0], range=[start, min(start + LINE_CAP - 1, lines)])]
                   for start in range(1, lines + 1, LINE_CAP)]
        else:
            chunk += unit
            size += lines
    if chunk:
        yield [chunk]


def chunk_lines(chunk):
    return sum(f["range"][1] - f["range"][0] + 1 if "range" in f else f["lines"] for f in chunk)


def plan(opts):
    refuse_dirty_tree()
    planned_at = datetime.now(timezone.utc).isoformat(timespec="microseconds")
    if opts.continue_from:
        wanted = set(json.loads(opts.continue_from.read_text())["deferred"])
        files, skipped = tracked([repo_root()])
        files = [f for f in files if f["path"] in wanted]
        skipped = [s for s in skipped if s["path"] in wanted]
    elif opts.paths:
        files, skipped = tracked(opts.paths)
    else:
        raise ValueError("name at least one path, or pass --continue")
    known = outcomes()
    # Unread files first, then open ones, then clean ones. Oldest first in each.
    groups, swept = {}, []
    for file in files:
        planned, is_open = known.get((file["path"], file["blob"]), ("", None))
        rank = {None: 0, True: 1, False: 2}[is_open]
        if rank == 2 and not opts.again:
            swept.append(file["path"])
        else:
            groups.setdefault((rank, planned), []).append(file)
    pending = [batch for key in sorted(groups) for batch in batches(groups[key])]
    chunks = []
    while pending and (not chunks or len(chunks) + len(pending[0]) <= RUN_CHUNKS):
        chunks += pending.pop(0)
    print(json.dumps(dict(
        planned_at=planned_at,
        head=git("rev-parse", "HEAD").decode().strip(),
        chunks=[dict(id=n, lines=chunk_lines(chunk), files=chunk) for n, chunk in enumerate(chunks, 1)],
        deferred=sorted({f["path"] for batch in pending for chunk in batch for f in chunk}),
        swept=swept,
        skipped=skipped,
    ), indent=1))


def emit(event_type, summary, payload):
    subprocess.run(["lucidos", "events", "emit", event_type, "--summary", summary, "--payload",
                    json.dumps(payload)], stdout=subprocess.DEVNULL, check=True)


def file_outcomes(sweep, reports):
    chunks = {chunk["id"]: chunk["files"] for chunk in sweep["chunks"]}
    blobs = {f["path"]: f["blob"] for files in chunks.values() for f in files}
    reported, confirmed = set(), set()
    for path in sorted(reports.glob("*.json")):
        report = json.loads(path.read_text())
        if report["chunk"] is not None:
            if report["chunk"] not in chunks:
                raise ValueError(f"{path.name} reports chunk {report['chunk']}, which is not in the plan")
            reported.add(report["chunk"])
        confirmed.update(report["confirmed"])
    for name in confirmed - blobs.keys():
        found = git("ls-tree", "--full-tree", "-z", sweep["head"], "--", f":(literal){name}")
        meta, _tab, listed = found.removesuffix(b"\0").partition(b"\t")
        if listed != os.fsencode(name) or meta.split()[1] != b"blob":
            raise ValueError(f"a report names {name}, which is not a file as `git ls-files` prints it")
        blobs[name] = meta.split()[2].decode()
    partly_read = {f["path"] for n, files in chunks.items() if n not in reported for f in files}
    clean = blobs.keys() - partly_read - confirmed
    return [dict(path=name, blob=blobs[name], outcome="open" if name in confirmed else "clean")
            for name in sorted(clean | confirmed)]


def payloads(files):
    batch, size = [], 0
    for file in files:
        length = len(json.dumps(file)) + 2
        if batch and size + length > PAYLOAD_LIMIT:
            yield batch
            batch, size = [], 0
        batch.append(file)
        size += length
    if batch:
        yield batch


def record(opts):
    if not opts.cross_cutting and not (opts.plan and opts.reports):
        raise ValueError("pass --plan with --reports, or --cross-cutting")
    files = [] if opts.cross_cutting else file_outcomes(json.loads(opts.plan.read_text()), opts.reports)
    if not has_history():
        print("Not in a Lucidos thread: nothing was recorded. Use `plan --continue` for the next run.")
        return
    if opts.cross_cutting:
        emit(CROSS_CHECKED, "Whole-tree checks completed", dict(head=git("rev-parse", "HEAD").decode().strip()))
        return
    sweep = json.loads(opts.plan.read_text())
    for batch in payloads(files):
        emit(SWEPT, f"Project sweep: {len(batch)} files", dict(
            planned_at=sweep["planned_at"], head=sweep["head"], files=batch))
    still_open = sum(f["outcome"] == "open" for f in files)
    print(f"Recorded {len(files) - still_open} clean and {still_open} open files.")


def folders_to_show(node):
    if node["lines"] <= LINE_CAP or not node["folders"]:
        yield node
        return
    for folder in node["folders"].values():
        yield from folders_to_show(folder)
    if node["files"]:
        yield dict(node, folders={}, lines=sum(f["lines"] for f in node["files"]))


def status(opts):
    refuse_dirty_tree()
    files, _skipped = tracked(opts.paths or [repo_root()])
    known = outcomes()
    latest = next(iter(query(CROSS_CHECKED)), None) if has_history() else None
    print(f"Whole-tree checks last ran: {latest['created'] if latest else 'never on record'}")
    left = []
    for file in files:
        _planned, is_open = known.get((file["path"], file["blob"]), ("", None))
        if is_open is not False:
            left.append(dict(file, open=is_open is True))
    print(f"Lines left: {sum(f['lines'] for f in left)} of {sum(f['lines'] for f in files)}")
    print(f"{'unread':>9} {'open':>7}  folder")
    for node in folders_to_show(folder_tree(left)):
        still_open = sum(f["lines"] for f in everything(node) if f["open"])
        if node["files"] or node["folders"]:
            print(f"{node['lines'] - still_open:>9} {still_open:>7}  {node['name'] or './'}")


def main():
    parser = argparse.ArgumentParser(prog="harden-project-chunks.sh", description=__doc__.split("\n")[0])
    commands = parser.add_subparsers(dest="action", required=True)
    command = commands.add_parser("status", help="show what is unread, and what has an open finding")
    command.add_argument("paths", nargs="*")
    command.set_defaults(run=status)
    command = commands.add_parser("plan", help="print this run's chunks as JSON")
    command.add_argument("paths", nargs="*")
    command.add_argument("--again", action="store_true", help="include clean files")
    command.add_argument("--continue", dest="continue_from", type=Path, metavar="PLAN",
                         help="take the deferred files of an earlier plan")
    command.set_defaults(run=plan)
    command = commands.add_parser("record", help="post what a run read and found")
    command.add_argument("--plan", type=Path)
    command.add_argument("--reports", type=Path,
                         help='folder of {"chunk": <id>, "confirmed": [<path>, ...]} files. '
                              'A null chunk carries findings without counting anything as read')
    command.add_argument("--cross-cutting", action="store_true", help="post that the whole-tree checks ran")
    command.set_defaults(run=record)
    commands.add_parser("cap", help="print the line cap").set_defaults(run=lambda _opts: print(LINE_CAP))
    opts = parser.parse_args()
    try:
        opts.run(opts)
    except (OSError, ValueError, KeyError, TypeError, subprocess.CalledProcessError) as error:
        sys.exit(f"harden-project-chunks: {error}")


if __name__ == "__main__":
    main()
