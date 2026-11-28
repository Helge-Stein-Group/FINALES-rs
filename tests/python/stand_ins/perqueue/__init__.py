"""A stand-in for the `perqueue` module, for testing the bridge without
PerQueue installed.

It has the classes and calls that examples/tenants/perqueue_bridge.py
uses, with the signatures the PerQueue 0.3 documentation gives:
`Task(code, args, resources, func="main", name=None)`, `Workflow(tasks)`,
and a `PersistentQueue` context manager with `submit`, `get_entries` and
`get_data`. Entries have `key`, `name`, `state`, `data` and `err_txt`.

It is not PerQueue: nothing is queued anywhere. Submitted tasks wait in
memory until a test calls `run_queued()`, which runs each task's function
in this process.
"""

import enum
import importlib.util
import itertools
import pathlib


class EntryState(enum.Enum):
    queued = "q"
    running = "r"
    succeeded = "s"
    failed = "f"
    discarded = "d"


class Task:
    def __init__(self, code, args, resources, func="main", name=None):
        self.code = pathlib.Path(code)
        self.args = args or {}
        self.resources = resources
        self.func = func
        self.name = name


class Workflow:
    def __init__(self, tasks):
        self.tasks = list(tasks)


class Entry:
    def __init__(self, key, task):
        self.key = key
        self.task = task
        self.name = task.name
        self.state = EntryState.queued
        self.data = None
        self.err_txt = None


_entries = []
_keys = itertools.count(1)


class PersistentQueue:
    def __enter__(self):
        return self

    def __exit__(self, *exc):
        return False

    def submit(self, workflow):
        # Like the real one, this returns nothing: the entry is found by name.
        for task in workflow.tasks:
            _entries.append(Entry(next(_keys), task))

    def get_entries(self, keys=None, selection=None):
        return [entry for entry in _entries if keys is None or entry.key in keys]

    def get_entry(self, key):
        return next(entry for entry in _entries if entry.key == key)

    def get_data(self, key):
        return self.get_entry(key).data


def run_queued():
    """Runs every queued task, as the queue would in its own time."""
    ran = 0
    for entry in _entries:
        if entry.state is not EntryState.queued:
            continue
        spec = importlib.util.spec_from_file_location(f"perqueue_task_{entry.key}", entry.task.code)
        module = importlib.util.module_from_spec(spec)
        try:
            spec.loader.exec_module(module)
            success, data = getattr(module, entry.task.func)(**entry.task.args)
        except Exception as error:  # noqa: BLE001 - a task may fail in any way
            entry.state, entry.err_txt = EntryState.failed, f"{type(error).__name__}: {error}"
        else:
            entry.state = EntryState.succeeded if success else EntryState.discarded
            entry.data = data
        ran += 1
    return ran


def forget():
    _entries.clear()
