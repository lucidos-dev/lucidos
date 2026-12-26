"""Cargo workspace graph and target size checks (offline, without a build)."""

import argparse
from graphlib import CycleError, TopologicalSorter
import json
import os
from pathlib import Path
import re
import subprocess
import sys
try:
    import tomllib
except ModuleNotFoundError:
    tomllib = None

SOFT_CAP = 50_000
# Hard merge-gate ceiling gives 10% burst headroom over SOFT_CAP so ordinary
# feature work lands while async cleanup splits over-target crates (ADR 0738).
HARD_CAP = 55_000
# Legacy oversized ceilings may rise to this much above the crate's peak target.
HEADROOM_PERCENT = 10
# Kernel crates keep a shrink-only soft target row in CEILINGS (with 1% on
# --reset) and get 5% burst headroom before failing the hard merge gate.
KERNEL_CRATES = {"lucidos-engine"}
KERNEL_HEADROOM_PERCENT = 1
KERNEL_BURST_PERCENT = 5
DEPTH_CAP = 6
NEW_CRATE_RADIUS_CAP = 150_000
TURN_MARKERS_CRATE = "lucidos-turn-markers"
TURN_MARKERS_RADIUS_CAP = 160_000
FOUNDATION_SPLIT_SOURCE = "lucidos-core"
FOUNDATION_SPLIT_MAX_TIER = 2
CHURN_DAYS = 30
TIER_MAP = Path("crates/crate-tiers.tsv")
CEILINGS = Path("crates/crate-size-ceilings.tsv")
GRAPH_BASELINE = Path("crates/crate-graph-baseline.tsv")
ROOT_CRATE = "lucidos-engine-bin"
FRONT_DOOR = {"lucidos-gateway", "lucidos-cli"}
WIRE_LEAF_CRATES = {"lucidos-wire"}
TURN_MARKERS_DEPENDENTS = {"lucidos-agent-session", "lucidos-cli", ROOT_CRATE}
# Narrow guard (ADR 0845): engine-tier production code outside coding_agent.rs
# and agent_registry.rs may hold CodingAgent values, but must not branch on
# concrete CodingAgent variants for behaviour.
CODING_AGENT_VARIANT = r"CodingAgent::(?:ClaudeCode|Codex|Copilot|Pi)\b"
CODING_AGENT_BRANCH_RE = re.compile(
    rf"(?:"
    rf"{CODING_AGENT_VARIANT}[^\n]*=>|"
    rf"(?:==|!=)\s*{CODING_AGENT_VARIANT}|"
    rf"{CODING_AGENT_VARIANT}\s*(?:==|!=)|"
    rf"\bmatches!\s*\([^\n]*{CODING_AGENT_VARIANT}|"
    rf"\bif\s+let\s+[^\n]*{CODING_AGENT_VARIANT}"
    rf")"
)
CODING_AGENT_BRANCH_ALLOWLIST = {
    "crates/lucidos-events/src/core/coding_agent.rs",
    "crates/lucidos-engine/src/runtime/agent_registry.rs",
}
FILE_MODULE = re.compile(
    r'(?m)^[ \t]*(?P<attrs>(?:#\[[^\n]*\][ \t\r\n]*)*)'
    r'(?:pub(?:\([^)]*\))?[ \t]+)?mod[ \t]+(?P<name>\w+)[ \t]*;'
)
MODULE_PATH = re.compile(r'#\[path\s*=\s*"([^"]+)"\]')
INCLUDED_RUST = re.compile(r'\binclude!\(\s*"([^"]+\.rs)"\s*\)')


def command(*args):
    return subprocess.check_output(args, text=True)


def workspace_packages():
    metadata = json.loads(command("cargo", "metadata", "--format-version", "1",
                                  "--no-deps", "--offline", "--locked"))
    members = set(metadata["workspace_members"])
    return {p["name"]: p for p in metadata["packages"] if p["id"] in members}


def read_map(text, path, roles=()):
    rows = {}
    for number, line in enumerate(text.splitlines(), 1):
        if not line or line.startswith("#"):
            continue
        fields = line.split("\t")
        if len(fields) < 2:
            raise ValueError(f"{path}:{number}: expected a tab-separated row")
        name, value, *role = fields
        digits = value.removeprefix("-") if roles else value
        valid_role = not role or len(role) == 1 and role[0] in roles
        if (name in rows or not re.fullmatch(r"[A-Za-z0-9_-]+", name) or not valid_role
                or not digits.isascii() or not digits.isdecimal()):
            raise ValueError(f"{path}:{number}: invalid or duplicate row: {line}")
        rows[name] = (int(value), role[0] if role else "")
    return rows


def workspace_dependencies(package, packages):
    for dependency in package["dependencies"]:
        dest = dependency["name"]
        path = dependency.get("path")
        # A registry package with the same name is not a workspace edge.
        if (dest in packages and path is not None
                and Path(path) == Path(packages[dest]["manifest_path"]).parent):
            yield dest, dependency["kind"] or "normal"


def tier_errors(packages, tiers):
    for name in sorted(packages.keys() - tiers.keys()):
        yield f"{name}: missing tier in {TIER_MAP}"
    for name in sorted(tiers.keys() - packages.keys()):
        yield f"{name}: stale tier in {TIER_MAP}"
    for name in sorted(packages.keys() & tiers.keys()):
        source_tier, role = tiers[name]
        if Path(packages[name]["manifest_path"]).parent.name != name:
            yield f"{name}: expected manifest in a directory named {name}"
        if source_tier > 8 or source_tier < 0 and role:
            yield f"{name}: invalid tier {source_tier} for its role"
        if (source_tier == 7 and role != "leaf") or (role == "leaf" and source_tier != 7):
            yield f"{name}: tier 7 requires the leaf role"
        for dest, kind in workspace_dependencies(packages[name], packages):
            if dest not in tiers:
                continue
            dest_tier, dest_role = tiers[dest]
            edge = f"{name} -> {dest} ({kind})"
            if dest_tier >= source_tier:
                yield f"{edge}: tier {source_tier} must depend on a lower tier than itself"
            if dest_role == "leaf" and name != ROOT_CRATE:
                yield f"{edge}: only {ROOT_CRATE} may depend on a leaf"
            if dest_role in ("engine", "leaf") and (
                    name in FRONT_DOOR or role == "" and source_tier < 8):
                yield f"{edge}: non-engine support crates must stay outside the engine"


def physical_lines(path):
    with path.open("rb") as source:
        return sum(1 for _ in source)


def _bytes_line_count(data):
    return data.count(b"\n") + (1 if data and not data.endswith(b"\n") else 0)


def standalone_sources(entry, tracked, read_text=None):
    # Count potential cfg variants together. Libraries use the entire src tree
    # by policy. A standalone target follows file modules and literal includes.
    if read_text is None:
        read_text = lambda path: path.read_text(encoding="utf-8")
    seen = set()
    pending = [(entry, entry.parent)]
    while pending:
        path, module_dir = pending.pop()
        if path not in tracked or path in seen:
            continue
        seen.add(path)
        text = read_text(path)
        for declaration in FILE_MODULE.finditer(text):
            attrs, name = declaration.group("attrs", "name")
            explicit = MODULE_PATH.search(attrs)
            if explicit:
                resolved = (path.parent / explicit[1]).resolve()
                pending.append((resolved, resolved.parent))
            else:
                pending.append((module_dir / f"{name}.rs", module_dir / name))
                pending.append((module_dir / name / "mod.rs", module_dir / name))
        pending.extend(((path.parent / source).resolve(), module_dir)
                       for source in INCLUDED_RUST.findall(text))
    return seen


def target_sizes(package, tracked, read_text=None, count_lines=physical_lines):
    root = Path(package["manifest_path"]).parent
    src = root / "src"
    targets = package["targets"]
    libraries = {"lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"}
    shared_src = [p for p in tracked if p.is_relative_to(src)
                  and not p.is_relative_to(src / "bin")]
    for target in targets:
        entry = Path(target["src_path"])
        kind = set(target["kind"])
        if kind & libraries or (entry == src / "main.rs" and not any(
                set(other["kind"]) & libraries for other in targets)):
            files = shared_src
        else:
            files = standalone_sources(entry, tracked, read_text=read_text)
        yield target["name"], ", ".join(target["kind"]), sum(map(count_lines, files))


def _resolve_main_sha():
    proc = subprocess.run(["git", "rev-parse", "--verify", "main"],
                          text=True, capture_output=True)
    return proc.stdout.strip() if proc.returncode == 0 else None


def _main_tracked_sources(root, main_ref):
    ls = subprocess.run(
        ["git", "ls-tree", "-r", "-z", "--name-only", main_ref],
        text=True, capture_output=True,
    )
    if ls.returncode != 0:
        return None
    return {root / p for p in ls.stdout.split("\0") if p.endswith(".rs")}


def _toml_target_paths(toml_data, pkg_root):
    paths = {}
    lib = toml_data.get("lib")
    if isinstance(lib, dict) and "path" in lib:
        paths[("lib", lib.get("name"))] = (pkg_root / lib["path"]).resolve()
    for section in ("bin", "test", "bench", "example"):
        for entry in toml_data.get(section, ()):
            if isinstance(entry, dict) and "path" in entry:
                paths[(section, entry.get("name"))] = (pkg_root / entry["path"]).resolve()
    return paths


def _is_default_target_path(kind, name, path, pkg_root, pkg_name):
    if kind == "lib":
        return path == (pkg_root / "src/lib.rs").resolve()
    if kind == "bin":
        candidates = [(pkg_root / f"src/bin/{name}.rs").resolve(),
                      (pkg_root / f"src/bin/{name}/main.rs").resolve()]
        if name == pkg_name:
            candidates.append((pkg_root / "src/main.rs").resolve())
        return path in candidates
    folder = {"test": "tests", "bench": "benches", "example": "examples"}.get(kind)
    if folder:
        return path in ((pkg_root / f"{folder}/{name}.rs").resolve(),
                        (pkg_root / f"{folder}/{name}/main.rs").resolve())
    return False


def _unchanged_main_target_keys(package, root, main_ref):
    all_keys = {(t["name"], ", ".join(t["kind"])) for t in package["targets"]}
    manifest = Path(package["manifest_path"])
    if not manifest.is_file():
        return all_keys
    pkg_root = manifest.parent
    rel_manifest = manifest.relative_to(root).as_posix()
    main_toml_proc = subprocess.run(
        ["git", "show", f"{main_ref}:{rel_manifest}"], capture_output=True,
    )
    if main_toml_proc.returncode != 0:
        return set()
    branch_bytes = manifest.read_bytes()
    if main_toml_proc.stdout == branch_bytes:
        return all_keys
    if tomllib is None:
        return set()
    main_toml = tomllib.loads(main_toml_proc.stdout.decode("utf-8"))
    branch_toml = tomllib.loads(branch_bytes.decode("utf-8"))
    main_pkg = main_toml.get("package", {}) if isinstance(main_toml.get("package"), dict) else {}
    auto_keys = {"bin": "autobins", "test": "autotests",
                 "bench": "autobenches", "example": "autoexamples"}
    main_paths = _toml_target_paths(main_toml, pkg_root)
    branch_paths = _toml_target_paths(branch_toml, pkg_root)
    libraries = {"lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"}
    kept = set()
    for target in package["targets"]:
        changed = False
        for raw_kind in target["kind"]:
            kind = "lib" if raw_kind in libraries else raw_kind
            b_path = branch_paths.get((kind, target["name"]))
            m_path = main_paths.get((kind, target["name"]))
            if kind == "lib":
                b_path = b_path or branch_paths.get(("lib", None))
                m_path = m_path or main_paths.get(("lib", None))
            main_auto = main_pkg.get(auto_keys.get(kind), True)
            if m_path is None and not main_auto:
                changed = True
                break
            if b_path is None and m_path is not None and _is_default_target_path(
                    kind, target["name"], m_path, pkg_root, package["name"]):
                m_path = None
            elif m_path is None and b_path is not None and _is_default_target_path(
                    kind, target["name"], b_path, pkg_root, package["name"]):
                b_path = None
            if b_path != m_path:
                changed = True
                break
        if not changed:
            kept.add((target["name"], ", ".join(target["kind"])))
    return kept


def _main_package_target_sizes(package, root, main_ref, main_tracked):
    if not main_ref or main_tracked is None:
        return None
    unchanged_keys = _unchanged_main_target_keys(package, root, main_ref)
    if not unchanged_keys:
        return {}
    pkg_root = Path(package["manifest_path"]).parent
    rel_paths = [
        p.relative_to(root).as_posix()
        for p in main_tracked
        if p.is_relative_to(pkg_root)
    ]
    blobs = {}
    if rel_paths:
        batch_in = "".join(f"{main_ref}:{p}\n" for p in rel_paths).encode("utf-8")
        proc = subprocess.run(
            ["git", "cat-file", "--batch"], input=batch_in, capture_output=True, check=True,
        )
        out = proc.stdout
        pos = 0
        for rel in rel_paths:
            nl = out.index(b"\n", pos)
            header = out[pos:nl]
            pos = nl + 1
            if header.endswith(b" missing"):
                continue
            size = int(header.rsplit(b" ", 1)[1])
            blobs[root / rel] = out[pos:pos + size]
            pos += size + 1

    def load_blob(path):
        if path not in blobs:
            rel = path.relative_to(root).as_posix()
            shown = subprocess.run(
                ["git", "show", f"{main_ref}:{rel}"], capture_output=True, check=True,
            )
            blobs[path] = shown.stdout
        return blobs[path]

    return {
        (name, kind): count
        for name, kind, count in target_sizes(
            package,
            main_tracked,
            read_text=lambda p: load_blob(p).decode("utf-8"),
            count_lines=lambda p: _bytes_line_count(load_blob(p)),
        )
        if (name, kind) in unchanged_keys
    }


def tracked_sources(root):
    return {root / p for p in command("git", "ls-files", "-z", "--", "*.rs").split("\0")
            if p and (root / p).is_file()}


def read_graph_baseline(text):
    lines = [line for line in text.splitlines() if line and not line.startswith("#")]
    label, _, depth = lines[0].partition("\t") if lines else ("", "", "")
    if label != "depth" or not depth.isascii() or not depth.isdecimal():
        raise ValueError(f"{GRAPH_BASELINE}: expected a depth row")
    rows = {}
    for line in lines[1:]:
        name, tab, value = line.partition("\t")
        dependents = value.split(",") if value else []
        if (not tab or name in rows or not re.fullmatch(r"[A-Za-z0-9_-]+", name)
                or not all(re.fullmatch(r"[A-Za-z0-9_-]+", dep) for dep in dependents)):
            raise ValueError(f"{GRAPH_BASELINE}: invalid or duplicate row: {line}")
        rows[name] = set(dependents)
    return int(depth), rows


def main_baseline(path, ref="main"):
    committed = subprocess.run(["git", "show", f"{ref}:{path}"], text=True,
                               capture_output=True)
    if committed.returncode == 0:
        return committed.stdout
    if (subprocess.run(["git", "rev-parse", "--verify", ref],
                       capture_output=True).returncode
            or command("git", "ls-tree", ref, "--", str(path))):
        raise ValueError(f"cannot read {path} from {ref}: {committed.stderr.strip()}")
    return None


def graph_snapshot(packages, root):
    tiers = read_map(TIER_MAP.read_text(), TIER_MAP, ("engine", "leaf"))
    missing_tiers = packages.keys() - tiers.keys()
    if missing_tiers:
        raise ValueError(f"missing workspace tiers: {', '.join(sorted(missing_tiers))}")
    edges = sorted({(name, dest, kind) for name, package in packages.items()
                    for dest, kind in workspace_dependencies(package, packages)})
    dependencies = {name: set() for name in packages}
    propagated = {name: set() for name in packages}
    direct_dev = {name: set() for name in packages}
    for name, dest, kind in edges:
        dependencies[name].add(dest)
        if kind == "dev":
            direct_dev[dest].add(name)
        else:
            propagated[name].add(dest)
    try:
        order = list(TopologicalSorter(dependencies).static_order())
    except CycleError as error:
        raise ValueError("workspace dependency cycle: " + " -> ".join(error.args[1])) from error

    paths = {}
    for name in order:
        downstream = (paths[dest] for dest in sorted(dependencies[name]))
        paths[name] = (name,) + max(downstream, key=len, default=())
    longest = max((paths[name] for name in sorted(paths)), key=len, default=())

    normal_dependents = {name: set() for name in packages}
    for name in reversed(order):
        for dest in propagated[name]:
            normal_dependents[dest].add(name)
            normal_dependents[dest].update(normal_dependents[name])

    tracked = tracked_sources(root)
    sizes = {name: sum(count for _, _, count in target_sizes(package, tracked))
             for name, package in packages.items()}
    crates = {}
    for name, downstream in sorted(normal_dependents.items()):
        # A dev edge terminates propagation at the crate that owns its tests.
        dependents = downstream.union(*(direct_dev[dep] for dep in downstream | {name}))
        crates[name] = {
            "tier": tiers[name][0],
            "target_lines": sizes[name],
            "blast_radius": sum(sizes[dependent] for dependent in dependents),
            "dependents": sorted(dependents),
        }
    return {
        "depth": max(0, len(longest) - 1),
        "depth_cap": (read_graph_baseline(GRAPH_BASELINE.read_text())[0]
                      if GRAPH_BASELINE.exists() else DEPTH_CAP),
        "longest_path": longest,
        "crates": crates,
        "edges": [{"from": name, "to": dest, "kind": kind}
                  for name, dest, kind in edges],
    }


def graph_baseline(snapshot):
    return ("# Workspace dependency depth in edges and the transitive dependents of each crate\n"
            f"depth\t{snapshot['depth']}\n" +
            "".join(f"{name}\t{','.join(crate['dependents'])}\n"
                    for name, crate in snapshot["crates"].items()))


def add_change_frequency(snapshot, packages, root):
    directories = {Path(package["manifest_path"]).parent.relative_to(root): name
                   for name, package in packages.items()}
    history = command("git", "log", f"--since={CHURN_DAYS}.days", "--no-merges",
                      "--format=%x00", "--name-only", "--no-renames", "-z", "--", "*.rs")
    counts = dict.fromkeys(packages, 0)
    for commit in history.split("\0\0"):
        touched = set()
        for file in commit.lstrip("\0\n").split("\0"):
            for directory in Path(file).parents:
                if directory in directories:
                    touched.add(directories[directory])
                    break
        for name in touched:
            counts[name] += 1
    snapshot["change_window_days"] = CHURN_DAYS
    for name, crate in snapshot["crates"].items():
        crate["change_commits"] = counts[name]


def graph_errors(snapshot, packages, root):
    tiers = read_map(TIER_MAP.read_text(), TIER_MAP, ("engine", "leaf"))
    current_depth, current = read_graph_baseline(GRAPH_BASELINE.read_text())
    prior = main_baseline(GRAPH_BASELINE)
    prior_depth, previous = (DEPTH_CAP, {}) if prior is None else read_graph_baseline(prior)
    main_paths = set(command("git", "ls-tree", "-rz", "--name-only", "main").split("\0"))
    existing = previous.keys() | {
        name for name, package in packages.items()
        if Path(package["manifest_path"]).relative_to(root).as_posix() in main_paths}
    allowed_foundation = (
        {FOUNDATION_SPLIT_SOURCE} | previous[FOUNDATION_SPLIT_SOURCE]
        if FOUNDATION_SPLIT_SOURCE in previous
        else set()
    )

    depth_limit = min(DEPTH_CAP, prior_depth)
    depth = snapshot["depth"]
    if max(depth, current_depth) > depth_limit:
        path = " -> ".join(snapshot["longest_path"])
        yield f"dependency depth rose from {depth_limit} to {max(depth, current_depth)}: {path}"
    if current_depth != depth:
        yield f"dependency depth: record {depth} instead of {current_depth}"

    crates = snapshot["crates"]
    for name in sorted(current.keys() - crates.keys()):
        yield f"{name}: stale dependents baseline"
    for name, crate in crates.items():
        dependents = set(crate["dependents"])
        recorded = current.get(name)
        if recorded is None:
            yield f"{name}: missing dependents baseline"
        elif recorded != dependents:
            yield f"{name}: dependents differ from the baseline, record them with --baseline"
        declared = dependents | (recorded or set())
        tier_entry = tiers.get(name)
        radius_cap = NEW_CRATE_RADIUS_CAP
        if name == TURN_MARKERS_CRATE:
            if tier_entry != (-3, "") or packages[name]["dependencies"] or not declared <= TURN_MARKERS_DEPENDENTS:
                yield (f"{name}: expected a dependency-free tier -3 crate with dependents among "
                       f"{', '.join(sorted(TURN_MARKERS_DEPENDENTS))}")
            else:
                radius_cap = TURN_MARKERS_RADIUS_CAP
        if name in previous:
            gained = sorted((declared - previous[name]) & existing)
            if gained:
                yield f"{name}: gained dependents {', '.join(gained)}"
        elif name not in existing and crate["blast_radius"] > radius_cap:
            existing_dependents = declared & existing
            is_foundation_split = (
                tier_entry is not None
                and tier_entry[1] == "engine"
                and 0 <= tier_entry[0] <= FOUNDATION_SPLIT_MAX_TIER
                and bool(allowed_foundation)
                and existing_dependents.issubset(allowed_foundation)
            )
            is_wire_leaf = (
                name in WIRE_LEAF_CRATES
                and tier_entry == (-3, "")
                and not any(workspace_dependencies(packages[name], packages))
                and all(
                    dep == ROOT_CRATE
                    or dep in FRONT_DOOR
                    or tiers.get(dep) == (7, "leaf")
                    for dep in existing_dependents
                )
            )
            if not is_foundation_split and not is_wire_leaf:
                yield (f"{name}: new crate exceeds {radius_cap} dependent lines "
                       f"({crate['blast_radius']})")


def with_headroom(peak, percent=HEADROOM_PERCENT):
    return (peak * (100 + percent) + 99) // 100


def crate_limits(name, ceilings):
    row = ceilings.get(name)
    if name in KERNEL_CRATES:
        if row is None:
            return SOFT_CAP, HARD_CAP
        value = row[0]
        if value <= SOFT_CAP:
            return value, min(HARD_CAP, with_headroom(value, KERNEL_BURST_PERCENT))
        return SOFT_CAP, max(HARD_CAP, value)
    if row is not None:
        return SOFT_CAP, row[0]
    return SOFT_CAP, HARD_CAP


def size_snapshot(packages, root):
    current = read_map(CEILINGS.read_text(), CEILINGS) if CEILINGS.exists() else {}
    tracked = tracked_sources(root)
    crates = []
    for name, package in sorted(packages.items()):
        targets = list(target_sizes(package, tracked))
        peak_target, peak_kind, peak_lines = max(
            targets, key=lambda item: item[2], default=("", "", 0),
        )
        soft_target, hard_ceiling = crate_limits(name, current)
        over_soft_by = max(0, peak_lines - soft_target)
        crates.append({
            "name": name,
            "is_kernel": name in KERNEL_CRATES,
            "peak_target": peak_target,
            "peak_kind": peak_kind,
            "peak_lines": peak_lines,
            "soft_target": soft_target,
            "hard_ceiling": hard_ceiling,
            "over_soft": peak_lines > soft_target,
            "over_hard": peak_lines > hard_ceiling,
            "over_soft_by": over_soft_by,
            "hard_headroom": hard_ceiling - peak_lines,
        })
    crates.sort(key=lambda item: (-item["over_soft_by"], item["name"]))
    return {
        "soft_cap": SOFT_CAP,
        "hard_cap": HARD_CAP,
        "kernel_burst_percent": KERNEL_BURST_PERCENT,
        "over_soft_count": sum(1 for item in crates if item["over_soft"]),
        "over_hard_count": sum(1 for item in crates if item["over_hard"]),
        "crates": crates,
    }


def size_check(packages, root, reset=None):
    main_ref = _resolve_main_sha()
    committed = main_baseline(CEILINGS, ref=main_ref or "main")
    prior = read_map(committed or "", CEILINGS)
    current = read_map(CEILINGS.read_text(), CEILINGS) if CEILINGS.exists() else {}
    tracked = tracked_sources(root)
    sizes = {name: list(target_sizes(package, tracked))
             for name, package in packages.items()}

    if reset:
        if reset not in sizes:
            raise ValueError(f"unknown package: {reset}")
        peak = max(count for _, _, count in sizes[reset])
        if reset in KERNEL_CRATES:
            target = (min(SOFT_CAP, with_headroom(peak, KERNEL_HEADROOM_PERCENT))
                      if peak <= SOFT_CAP else with_headroom(peak))
            existing = [m[reset][0] for m in (prior, current) if reset in m]
            if existing and target > min(existing):
                raise ValueError(
                    f"{reset}: reset would raise kernel budget from {min(existing)} to {target}"
                )
            current[reset] = (target, "")
        elif peak <= HARD_CAP:
            current.pop(reset, None)
        else:
            if committed is not None and reset not in prior:
                raise ValueError(f"{reset}: reset would raise the {HARD_CAP} line hard cap")
            current[reset] = (with_headroom(peak), "")
        CEILINGS.write_text("# Package and maximum physical lines per compilation target\n" +
                            "".join(f"{name}\t{value}\n"
                                    for name, (value, _) in sorted(current.items())))
        return [], []

    errors = []
    soft_overruns = []
    for name in sorted(KERNEL_CRATES & sizes.keys()):
        if name not in current:
            errors.append(f"{name}: missing kernel budget row in {CEILINGS}")
    for name, (ceiling, _) in current.items():
        if name in KERNEL_CRATES:
            if name not in sizes or ceiling <= 0:
                errors.append(f"{name}: invalid ceiling {ceiling}")
            elif name in prior and ceiling > prior[name][0]:
                errors.append(f"{name}: kernel budget rose from {prior[name][0]} to {ceiling}")
        else:
            if name not in sizes or ceiling <= HARD_CAP:
                errors.append(f"{name}: invalid ceiling {ceiling}")
            if committed is not None and name not in prior:
                errors.append(
                    f"{name}: new ceiling {ceiling} would raise the {HARD_CAP} line hard cap"
                )
            elif name in prior and ceiling > prior[name][0] and name in sizes:
                allowed = with_headroom(max(count for _, _, count in sizes[name]))
                if ceiling > allowed:
                    errors.append(f"{name}: ceiling rose from {prior[name][0]} to {ceiling}, "
                                  f"past {allowed} ({HEADROOM_PERCENT}% over the largest target)")
    main_sizes_cache = {}
    main_tracked = None
    for name, targets in sorted(sizes.items()):
        soft_target, hard_ceiling = crate_limits(name, current)
        peak = max((count for _, _, count in targets), default=0)
        if peak > soft_target:
            soft_overruns.append((name, peak, soft_target))
        for target, kind, count in targets:
            if count <= hard_ceiling:
                continue
            if name not in main_sizes_cache:
                if main_tracked is None and main_ref:
                    main_tracked = _main_tracked_sources(root, main_ref)
                main_sizes_cache[name] = _main_package_target_sizes(
                    packages[name], root, main_ref, main_tracked,
                )
            main_targets = main_sizes_cache[name]
            main_count = (main_targets or {}).get((target, kind), 0)
            _, main_hard_ceiling = crate_limits(name, prior)
            if main_targets is not None and main_count > main_hard_ceiling:
                if count > main_count:
                    errors.append(
                        f"{name} {target} ({kind}): {count} lines exceeds {hard_ceiling} "
                        f"(grew from {main_count} on main)"
                    )
            else:
                errors.append(f"{name} {target} ({kind}): {count} lines exceeds {hard_ceiling}")
    return errors, soft_overruns


def _strip_cfg_test_blocks(source):
    out, i, n = [], 0, len(source)
    while i < n:
        match = re.search(r"#\[cfg\(test\)\]", source[i:])
        if not match:
            out.append(source[i:])
            break
        out.append(source[i:i + match.start()])
        j, depth, saw_brace = i + match.end(), 0, False
        while j < n:
            ch = source[j]
            if ch == "\n":
                out.append("\n")
            if ch == "{":
                depth += 1
                saw_brace = True
            elif ch == "}":
                depth -= 1
                if saw_brace and depth == 0:
                    j += 1
                    break
            elif ch == ";" and not saw_brace:
                j += 1
                break
            j += 1
        i = j
    return "".join(out)


def _strip_line_comments_and_strings(line):
    line = re.sub(r"//.*$", "", line)
    return re.sub(r'"(?:\\.|[^"\\])*"', '""', line)


def _is_test_rust_path(rel_posix):
    parts = Path(rel_posix).parts
    name = parts[-1]
    return (
        "tests" in parts
        or any(part.endswith("_tests") for part in parts[:-1])
        or name == "tests.rs"
        or name.endswith("_test.rs")
        or name.endswith("_tests.rs")
        or name.endswith("test_support.rs")
    )


def coding_agent_branch_errors(packages, tiers, root):
    for name, (_, role) in sorted(tiers.items()):
        if role != "engine" or name == ROOT_CRATE or name not in packages:
            continue
        src_dir = Path(packages[name]["manifest_path"]).parent / "src"
        if not src_dir.is_dir():
            continue
        for path in sorted(src_dir.rglob("*.rs")):
            rel = path.relative_to(root).as_posix()
            if rel in CODING_AGENT_BRANCH_ALLOWLIST or _is_test_rust_path(rel):
                continue
            prod = _strip_cfg_test_blocks(path.read_text(encoding="utf-8", errors="ignore"))
            for lineno, raw_line in enumerate(prod.splitlines(), 1):
                code = _strip_line_comments_and_strings(raw_line)
                if CODING_AGENT_BRANCH_RE.search(code):
                    yield (
                        f"{rel}:{lineno}: engine crate branches on CodingAgent variant "
                        "(behaviour belongs in CodingAgentDriver; see ADR 0845): "
                        f"{raw_line.strip()}"
                    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("check", choices=("tiers", "size", "graph", "engine-packages"))
    parser.add_argument("--reset", metavar="PACKAGE")
    parser.add_argument("--libraries", action="store_true")
    output = parser.add_mutually_exclusive_group()
    output.add_argument("--json", action="store_true")
    output.add_argument("--baseline", action="store_true")
    args = parser.parse_args()
    if args.reset and args.check != "size":
        parser.error("--reset requires the size check")
    if args.baseline and args.check != "graph":
        parser.error("--baseline requires the graph check")
    if args.json and args.check not in ("graph", "size"):
        parser.error("--json requires the graph or size check")
    if args.reset and args.json:
        parser.error("--reset and --json cannot be combined")
    try:
        root = Path(command("git", "rev-parse", "--show-toplevel").strip())
        # Run Cargo and git relative to the same checkout, including in fixtures.
        os.chdir(root)
        packages = workspace_packages()
        soft_overruns = []
        if args.check == "engine-packages":
            tiers = read_map(TIER_MAP.read_text(), TIER_MAP, ("engine", "leaf"))
            for name, (_, role) in tiers.items():
                if not role:
                    continue
                if name not in packages:
                    raise ValueError(f"{name}: no workspace package for its tier row")
                if not args.libraries or any(
                        "lib" in target["kind"] for target in packages[name]["targets"]):
                    print(name)
            return 0
        if args.check == "tiers":
            tiers = read_map(TIER_MAP.read_text(), TIER_MAP, ("engine", "leaf"))
            errors = list(tier_errors(packages, tiers))
            errors.extend(coding_agent_branch_errors(packages, tiers, root))
        elif args.check == "graph":
            snapshot = graph_snapshot(packages, root)
            if args.json:
                revision, date, subject = command(
                    "git", "log", "-1", "--format=%H%x00%aI%x00%s").strip().split("\0")
                snapshot.update(source=subject, source_date=date, revision=revision,
                                dirty=bool(command("git", "status", "--porcelain").strip()))
                add_change_frequency(snapshot, packages, root)
                print(json.dumps(snapshot, indent=2))
                return 0
            if args.baseline:
                print(graph_baseline(snapshot), end="")
                return 0
            errors = list(graph_errors(snapshot, packages, root))
        else:
            if args.json:
                print(json.dumps(size_snapshot(packages, root), indent=2))
                return 0
            errors, soft_overruns = size_check(packages, root, args.reset)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(error, file=sys.stderr)
        return 1
    if errors:
        print("\n".join(errors), file=sys.stderr)
        return 1
    if soft_overruns:
        summary = ", ".join(f"{name} {peak}/{soft}" for name, peak, soft in soft_overruns)
        print(f"Crate {args.check} check passed ({len(packages)} packages; "
              f"{len(soft_overruns)} over soft target: {summary})")
    else:
        print(f"Crate {args.check} check passed ({len(packages)} packages)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
