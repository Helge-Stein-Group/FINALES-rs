"""A FINALES tenant that hands its requests to PerQueue.

PerQueue (https://asm-dtu.gitlab.io/perqueue/) runs workflows of Python
tasks on a queue, locally or on a cluster through MyQueue. This bridge
makes such a workflow a FINALES capability: a request becomes a PerQueue
task, and what the task returns becomes the result of the request.

    cd my-perqueue-project            # where `pq init` was run
    export FINALES_PASSWORD=...
    python3 perqueue_bridge.py --url http://127.0.0.1:13371 \
        --username perqueue \
        --quantity formation_energy --method perqueue_workflow \
        --task perqueue_tasks/relax.py --resources 1:local:10m

The password is read from the environment (--password also works, where
other users of the machine can see it in the list of processes).

The task is an ordinary PerQueue task file. Its `main` receives the
parameters of the request that the capability's input schema declares as
keyword arguments (anything else in a request is left out and logged),
plus `finales_request` (the id of the request), and returns `(True, data)` where `data` is the
result as the capability's output schema describes it.

The bridge does not wait for a task: it reserves a request, submits the
task and looks at the queue again later, so many requests can be in the
queue at once. It keeps no state of its own. Which task belongs to which
request is in the task's name (`finales-<request id>`), so the bridge can
be stopped and started while tasks run.

Written against the PerQueue 0.3 documentation and tested against a
stand-in for the `perqueue` module (tests/python). It has not run against
a real PerQueue installation; check the three calls it makes (`submit`,
`get_entries`, `get_data`) and the names of the task states against your
version.

The other direction needs no bridge: a PerQueue task can ask FINALES for
something with `finales_client.Tenant.request_and_wait`. See
`perqueue_tasks/ask_finales.py`.
"""

import argparse
import os
import pathlib
import sys
import time
import urllib.parse

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[2] / "clients" / "python"))

from finales_client import Client, FinalesError, Tenant  # noqa: E402

PREFIX = "finales-"

# How PerQueue names the states a task ends in. Anything else counts as
# still on its way.
SUCCEEDED = ("succeeded", "done")
FAILED = ("failed", "discarded", "cancelled", "canceled", "timeout", "memory")


def state_of(entry):
    """The state of a PerQueue entry as lower-case text."""
    state = getattr(entry, "state", "")
    return str(getattr(state, "name", None) or getattr(state, "value", None) or state).lower()


class Bridge:
    def __init__(self, tenant, queue, task, resources, quantity, method):
        self.tenant = tenant
        self.queue = queue  # a function that returns an open PersistentQueue
        self.task = pathlib.Path(task)
        self.resources = resources
        self.quantity = quantity
        self.method = method
        self._settled = set()  # tasks whose requests need no more looking at
        self._declared = None  # the parameter names of the capability
        # The tenant offers the capability; the queue does the work.
        tenant.method(quantity, method, run=None)

    def declared(self):
        """The names of the parameters the capability's input schema
        declares, read from the server once. Only these reach the task."""
        if self._declared is None:
            found = [c for c in self.tenant.client.get("/capabilities/") or [] if c.get("quantity") == self.quantity and c.get("method") == self.method]
            if not found:
                raise FinalesError(0, f"the server has no capability {self.quantity}/{self.method}")
            schema = found[0].get("json_schema_specifications")
            properties = schema.get("properties") if isinstance(schema, dict) else None
            self._declared = frozenset(properties) if isinstance(properties, dict) else frozenset()
        return self._declared

    def arguments(self, request):
        """What the task is called with: the declared parameters of the
        request and its id."""
        declared = self.declared()
        parameters = request["parameters"] if isinstance(request["parameters"], dict) else {}
        dropped = sorted(str(key) for key in parameters if key not in declared)
        if dropped:
            self.tenant.log(f"[{self.tenant.name}] request {request['uuid']}: left out parameters the capability does not declare: {', '.join(dropped)[:300]}")
        return dict({key: value for key, value in parameters.items() if key in declared}, finales_request=request["uuid"])

    def submit_new(self):
        """Reserves the pending requests and submits a task for each."""
        from perqueue import Task, Workflow

        submitted = 0
        self.declared()  # before anything is reserved
        for request in self.tenant.pending():
            if not self.tenant.reserve(request):
                continue
            arguments = self.arguments(request)
            name = PREFIX + request["uuid"]
            try:
                with self.queue() as queue:
                    queue.submit(Workflow([Task(self.task, arguments, self.resources, name=name)]))
            except Exception as error:  # noqa: BLE001 - the request must not stay reserved
                self.tenant.give_back(request, f"The task could not be submitted to PerQueue: {error}")
                continue
            try:
                self.tenant.set_schedule(request["uuid"], resource=f"PerQueue ({self.resources})", booking_ref=name, note="Submitted to the queue")
            except FinalesError:
                pass  # a FINALES2 server has no schedules; the request is served all the same
            self.tenant.log(f"[{self.tenant.name}] submitted {name}")
            submitted += 1
        return submitted

    def collect(self):
        """Posts the results of finished tasks; gives failed ones back."""
        finished = 0
        with self.queue() as queue:
            entries = [entry for entry in queue.get_entries() if str(getattr(entry, "name", "") or "").startswith(PREFIX) and entry.name not in self._settled]
            outcomes = [(entry, state_of(entry), queue.get_data(entry.key) if state_of(entry) in SUCCEEDED else None) for entry in entries]
        for entry, state, data in outcomes:
            if state not in SUCCEEDED and state not in FAILED:
                continue
            request_id = entry.name[len(PREFIX):]
            info = self.tenant.client.get(f"/requests/{urllib.parse.quote(request_id, safe='')}")
            self._settled.add(entry.name)
            if not info or info.get("status") != "reserved":
                continue  # answered before, retracted, or not ours any more
            request = self.tenant._matching(info)
            if request is None:
                continue
            if state in SUCCEEDED and isinstance(data, dict):
                data = {key: value for key, value in data.items() if key != "finales_request"}
                try:
                    self.tenant.post_result(request, data)
                    self.tenant.log(f"[{self.tenant.name}] posted the result of {entry.name}")
                except FinalesError as error:
                    self.tenant.give_back(request, f"The result of the PerQueue task was not accepted: {error.detail}")
            else:
                reason = getattr(entry, "err_txt", None) or f"the task ended as {state}"
                self.tenant.give_back(request, f"The PerQueue task {entry.name} did not succeed: {reason}")
            finished += 1
        return finished

    def run(self, poll=5.0, rounds=None):
        done = 0
        while rounds is None or done < rounds:
            try:
                self.submit_new()
                self.collect()
            except FinalesError as error:
                self.tenant.log(f"[{self.tenant.name}] {error}")
            done += 1
            if rounds is None or done < rounds:
                time.sleep(poll)


def capability(quantity, method):
    """The example capability, for `--register`: a formation energy from a
    relaxation. Replace it with what your workflow determines."""
    return {
        "quantity": quantity, "method": method,
        "json_schema_specifications": {
            "title": "RelaxationInput", "type": "object", "description": "A composition to relax.",
            "properties": {
                "composition": {"type": "string", "description": "The composition, e.g. Pt3Ni."},
                "steps": {"type": "integer", "minimum": 1, "maximum": 100000, "description": "The most optimisation steps to take."},
            },
            "required": ["composition"],
        },
        "json_schema_result_output": {
            "title": "RelaxationOutput", "type": "object", "description": "The relaxed structure's energy.",
            "properties": {
                "composition": {"type": "string"},
                "formation_energy_eV_per_atom": {"type": "number", "unit": "eV"},
                "converged": {"type": "boolean"},
                "steps_run": {"type": "integer"},
            },
            "required": ["composition", "formation_energy_eV_per_atom", "converged"],
        },
    }


def main(argv=None):
    here = pathlib.Path(__file__).resolve().parent
    parser = argparse.ArgumentParser(description="Serve a FINALES capability with a PerQueue task.")
    parser.add_argument("--url", required=True, help="the FINALES server, e.g. http://127.0.0.1:13371")
    parser.add_argument("--username", required=True, help="the account of this tenant")
    parser.add_argument("--password", help="its password; better set FINALES_PASSWORD: an option is visible to other local users")
    parser.add_argument("--name", default="PerQueue", help="the name of the tenant")
    parser.add_argument("--quantity", default="formation_energy")
    parser.add_argument("--method", default="perqueue_workflow")
    parser.add_argument("--task", default=str(here / "perqueue_tasks" / "relax.py"), help="the PerQueue task file to run for each request")
    parser.add_argument("--resources", default="1:local:10m", help="the resources of the task, as PerQueue takes them")
    parser.add_argument("--poll", type=float, default=5.0, help="seconds between two looks at FINALES and the queue")
    parser.add_argument("--register", nargs="+", metavar="ADMIN", help="register the example capability and this tenant first (finales-rs), as this administrator; the password comes from FINALES_ADMIN_PASSWORD, or follows the name (visible to other local users)")
    parser.add_argument("--rounds", type=int, help="stop after this many looks (for trying it out)")
    args = parser.parse_args(argv)
    password = args.password or os.environ.get("FINALES_PASSWORD")
    if not password:
        parser.error("no password: set FINALES_PASSWORD")
    admin_password = None
    if args.register:
        if len(args.register) > 2:
            parser.error("--register takes the administrator's name, and at most the password")
        admin_password = args.register[1] if len(args.register) == 2 else os.environ.get("FINALES_ADMIN_PASSWORD")
        if not admin_password:
            parser.error("no administrator password: set FINALES_ADMIN_PASSWORD")

    from perqueue import PersistentQueue

    tenant = Tenant(args.name, Client(args.url, args.username, password))
    bridge = Bridge(tenant, PersistentQueue, args.task, args.resources, args.quantity, args.method)
    if args.register:
        administrator = Client(args.url, args.register[0], admin_password)
        known = administrator.get("/api/v1/capabilities")
        if not any(c["quantity"] == args.quantity and c["method"] == args.method for c in known):
            administrator.post("/api/v1/capabilities", capability(args.quantity, args.method))
        if tenant.find_registration() is None:
            tenant.register_with(administrator)
    elif tenant.find_registration() is None:
        sys.exit(f"The tenant {args.name!r} is not registered on {args.url}. Register it, or pass --register.")
    print(f"[{tenant.name}] serving {args.quantity}/{args.method} with {args.task}")
    bridge.run(args.poll, args.rounds)


if __name__ == "__main__":
    main()
