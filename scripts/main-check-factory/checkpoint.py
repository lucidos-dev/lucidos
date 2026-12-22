import json
import os
import re
from dataclasses import asdict, fields
from pathlib import Path
from tempfile import NamedTemporaryFile
from uuid import UUID

from ancestry import FoldDependencies
from state import State


VERSION = 2
FILE_NAME = "fold-checkpoint.json"
STAMP_FIELDS = ("generation", "restore_id", "restore_boundary_sequence")
SET_FIELDS = ("apply_resolved", "deleted", "archived", "seen_targets", "checked_targets")


def stamp_from(body):
    stamp = {key: body[key] for key in STAMP_FIELDS}
    if type(stamp["generation"]) is not int:
        raise ValueError("Missing history generation.")
    restore, boundary = stamp["restore_id"], stamp["restore_boundary_sequence"]
    if restore is not None:
        UUID(restore)
    if (restore is None) != (boundary is None) or (boundary is not None and type(boundary) is not int):
        raise ValueError("Invalid restore boundary.")
    return stamp


def encode_state(state):
    value = asdict(state)
    for name in SET_FIELDS:
        value[name] = sorted(value[name], key=str)
    return value


def decode_state(value, last_is_red):
    if set(value) != {item.name for item in fields(State)}:
        raise ValueError("Unexpected fold state fields.")
    for name in SET_FIELDS:
        if not isinstance(value[name], list):
            raise ValueError("Invalid fold state set.")
        value[name] = set(value[name])
    state = State(**value)
    if last_is_red:
        if state.red is None or state.last != state.red:
            raise ValueError("Invalid red result alias.")
        state.red = state.last
    return state


def encode(source, graph, state, dependencies, horizon, last):
    return json.dumps({
        "version": VERSION, "source": source, "main_tip": graph.head,
        "through_sequence": horizon, "last_event": last,
        "state": encode_state(state),
        "last_is_red": state.red is not None and state.red is state.last,
        "membership": list(dependencies.membership.items()),
        "ancestry": [[tip, sha, value] for (tip, sha), value in dependencies.ancestry.items()],
    })


def decode(text, source, graph):
    data = json.loads(text)
    if data["version"] != VERSION or data["source"] != source:
        raise ValueError("Incompatible checkpoint.")
    if not re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", data["main_tip"]):
        raise ValueError("Invalid checkpoint main tip.")
    horizon = data["through_sequence"]
    if type(horizon) is not int or horizon < 0:
        raise ValueError("Invalid checkpoint horizon.")
    last = data["last_event"]
    if last is not None:
        UUID(last["id"])
        if type(last["sequence"]) is not int or not 0 < last["sequence"] <= horizon:
            raise ValueError("Invalid checkpoint event sequence.")
        if not isinstance(last["created"], str):
            raise ValueError("Invalid checkpoint event time.")
    dependencies = FoldDependencies(
        graph, dict(data["membership"]),
        {(tip, sha): present for tip, sha, present in data["ancestry"]},
    )
    if not dependencies.valid():
        raise ValueError("Git history changed a prior fold decision.")
    return decode_state(data["state"], data["last_is_red"]), dependencies, horizon, last


def save(path, stamp, sealed):
    file = NamedTemporaryFile(mode="w", dir=path.parent, prefix=f".{path.name}.", delete=False)
    pending = Path(file.name)
    try:
        with file:
            json.dump({"version": VERSION, "stamp": stamp, "sealed": sealed}, file)
            file.flush()
            os.fsync(file.fileno())
        os.replace(pending, path)
    finally:
        pending.unlink(missing_ok=True)


def load(path, transform):
    body = json.loads(path.read_text())
    if body["version"] != VERSION or not isinstance(body["sealed"], str):
        raise ValueError("Incompatible checkpoint envelope.")
    stamp = stamp_from(body["stamp"])
    return stamp, transform("open", stamp, body["sealed"])
