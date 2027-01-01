from dataclasses import dataclass, field


PREFIX = "FactoryMainCheck"
LEGACY_PREFIX = "MainCheck"
TERMINAL = ("Passed", "Failed", "Abandoned", "Superseded")
CHECK_EVENTS = ("Started", "RunLinked", *TERMINAL, "RepairStarted", "RedClosed")
FACTORY_EVENTS = ("BranchDeleted", "StandingApplyResolved")
LANDINGS = ("ChangeApplied", "MainFollowed", "RemoteChangesLanded")
EVENTS = (
    *LANDINGS, "SuccessorThreadSpawned", "ThreadsDeleted", "ThreadArchived", "ThreadUnarchived",
    *(LEGACY_PREFIX + name for name in CHECK_EVENTS),
    *(PREFIX + name for name in (*CHECK_EVENTS, *FACTORY_EVENTS)),
)


@dataclass
class State:
    running: dict | None = None
    queued: dict | None = None
    red: dict | None = None
    flaky: dict | None = None
    last: dict | None = None
    closures: dict = field(default_factory=dict)
    branches: dict = field(default_factory=dict)
    reservations: dict = field(default_factory=dict)
    apply_resolved: set = field(default_factory=set)
    successors: dict = field(default_factory=dict)
    deleted: set = field(default_factory=set)
    archived: set = field(default_factory=set)
    owner_sequence: dict = field(default_factory=dict)
    seen_targets: set = field(default_factory=set)
    checked_targets: set = field(default_factory=set)

    @property
    def repair(self):
        return self.red or self.flaky

    def latest_thread(self, thread_id):
        seen = set()
        while thread_id in self.successors and thread_id not in seen:
            seen.add(thread_id)
            thread_id = self.successors[thread_id]
        return thread_id


def movement(row, source, source_commits):
    payload = row["payload"]
    if row["event_type"] == "ChangeApplied":
        sha = payload.get("landing_merge_sha")
        if sha in source_commits:
            return payload.get("pre_merge_sha"), sha
    else:
        data = payload["data"]
        if data["repo"] == source:
            return data["from_sha"], data["to_sha"]
    return None


def close_red(state, reason):
    if state.red:
        check_id = state.red["check_id"]
        state.closures[check_id] = {
            "check_id": check_id, "fix_thread_id": state.red["fix_thread_id"], "reason": reason,
        }
        state.red = None


def findings_union(previous, incoming):
    findings = {(item.get("suite"), item["name"]): item for item in previous}
    findings.update({(item.get("suite"), item["name"]): item for item in incoming})
    return list(findings.values())


def fold(rows, source, source_commits, source_head=None, contains=lambda tip, sha: tip == sha):
    state = State()
    reduce_events(state, rows, source, source_commits, contains)
    reconcile_head(state, source_commits, source_head, contains)
    return state


def reduce_events(state, rows, source, source_commits, contains):
    for row in rows:
        kind, data = row["event_type"], row["payload"]
        if kind in LANDINGS:
            change = movement(row, source, source_commits)
            if change is None:
                continue
            before, after = change
            thread = row.get("thread_id")
            if thread:
                state.owner_sequence[thread] = row.get("sequence", 0)
            if thread and state.red and state.latest_thread(state.red["fix_thread_id"]) == thread:
                if not contains(state.red["to_sha"], after):
                    close_red(state, "fix-landed")
                    if state.running and not contains(state.running["to_sha"], after):
                        state.running["superseded_by_fix"] = thread
            if thread and state.flaky and state.latest_thread(state.flaky["fix_thread_id"]) == thread:
                state.flaky = None
            if after not in state.seen_targets:
                start = state.queued["from_sha"] if state.queued else before
                state.queued = {"from_sha": start or after, "to_sha": after}
                state.seen_targets.add(after)
            continue
        if kind == "SuccessorThreadSpawned":
            state.successors[row["thread_id"]] = data["successor_thread_id"]
            continue
        if kind == "ThreadsDeleted":
            state.deleted.update(data["data"]["thread_ids"])
            continue
        if kind == "ThreadArchived":
            state.archived.add(row["thread_id"])
            state.owner_sequence[row["thread_id"]] = row.get("sequence", 0)
            continue
        if kind == "ThreadUnarchived":
            state.archived.discard(row["thread_id"])
            state.owner_sequence[row["thread_id"]] = row.get("sequence", 0)
            continue
        if kind.startswith(PREFIX):
            name = kind[len(PREFIX):]
            factory = True
        else:
            name = kind[len(LEGACY_PREFIX):]
            data = data["data"]
            factory = False
        if name == "Superseded" and data.get("factory_handoff") is True:
            continue
        check_id = data["check_id"]
        active = state.running if state.running and state.running["check_id"] == check_id else None
        if name == "Started":
            state.running = {**data, "created": row["created"], "factory": factory}
            target = data["to_sha"]
            state.seen_targets.add(target)
            state.checked_targets.add(target)
            if state.queued and state.queued["to_sha"] == target:
                state.queued = None
        elif name == "RunLinked" and active:
            active.update(run_url=data["run_url"], branch=data["branch"])
        elif name in TERMINAL and active:
            result = {**active, **data, "verdict": name}
            state.last = result
            state.running = None
            if name == "Abandoned" and active["factory"] and not active.get("run_url"):
                target, base = active["to_sha"], active["from_sha"]
                state.checked_targets.discard(target)
                if state.queued:
                    if not contains(base, state.queued["from_sha"]):
                        state.queued["from_sha"] = base
                else:
                    state.queued = {"from_sha": base, "to_sha": target}
            if factory and active.get("branch") and not data.get("dispatch_refusal"):
                state.branches[check_id] = active["branch"]
            if name == "Failed" and not result.get("superseded_by_fix"):
                previous = state.red
                if previous and previous["fix_thread_id"] == result["fix_thread_id"]:
                    # Phase and shard outcomes describe this check, not the repair's history.
                    result["failures"] = findings_union(previous.get("failures", []),
                                                        result.get("failures", []))
                state.red = result
            elif name == "Passed":
                close_red(state, "passed-on-newer-main")
                owner = data.get("flaky_fix_thread_id")
                if owner:
                    previous = state.flaky.get("flaky", []) if state.flaky else []
                    state.flaky = {**result, "fix_thread_id": owner,
                                   "flaky": findings_union(previous, data["flaky"])}
        elif name == "RedClosed":
            if state.red and state.red["check_id"] == check_id:
                state.red = None
            state.closures.pop(check_id, None)
        elif name == "RepairStarted":
            owner = data["fix_thread_id"]
            state.reservations[owner] = {**data, "factory": factory}
            if state.red and state.red["check_id"] == check_id:
                if state.flaky and state.flaky["fix_thread_id"] == state.red["fix_thread_id"]:
                    state.flaky["fix_thread_id"] = owner
                state.red["fix_thread_id"] = owner
            if state.flaky and state.flaky["check_id"] == check_id:
                state.flaky["fix_thread_id"] = owner
        elif name == "BranchDeleted":
            state.branches.pop(check_id, None)
        elif name == "StandingApplyResolved":
            state.apply_resolved.add(data["fix_thread_id"])


def reconcile_head(state, source_commits, source_head, contains):
    if not source_head:
        return
    latest = state.running or state.last
    if not state.queued:
        if source_head not in state.checked_targets and latest:
            checked = latest["to_sha"]
            if checked in state.checked_targets and checked in source_commits and checked != source_head:
                state.queued = {"from_sha": checked, "to_sha": source_head}
        return
    # Lane members can report intermediate commits after main has advanced.
    if source_head in state.checked_targets:
        state.queued = None
    else:
        state.queued["to_sha"] = source_head
        if latest:
            checked = latest["to_sha"]
            base = state.queued["from_sha"]
            if (checked in state.checked_targets and checked in source_commits
                    and base in source_commits and checked != base):
                if contains(checked, base):
                    state.queued["from_sha"] = checked
