# Tenants in Python, and bridges to other systems

All on the Python standard library alone:

| File | What it is |
|---|---|
| `../../clients/python/finales_client.py` | A FINALES client and the tenant loop. Works against FINALES2 and finales-rs. |
| `perqueue_bridge.py` | A tenant that hands its requests to PerQueue and posts what the tasks return. |
| `perqueue_tasks/ask_finales.py` | The other direction: a PerQueue task that asks FINALES for something and waits. |
| `elabftw_booking.py` | A tenant that books instrument time in the eLabFTW scheduler. |

`python3 tests/python/test_bridges.py` runs all of it against a finales-rs
server it starts, with stand-ins for PerQueue and eLabFTW
(`tests/python/stand_ins`). Neither system was available where this was
written. Each section says what to check when you connect the real one.

## The client

```python
from finales_client import Client, Tenant, Quote, lead_time

tenant = Tenant("pH meter", Client("http://127.0.0.1:13371", "ph-meter", "..."))
tenant.method("ph", "glass_electrode", lambda request: {"ph": measure(request["parameters"]["sample"])},
              quote=lambda request: Quote(price=12, lead_time=lead_time(hours=2)))
tenant.find_registration()
tenant.run()
```

`quote` is optional: with it the tenant makes offers where a request asks
for them and serves what it is awarded (finales-rs only). Asking is
`tenant.request_and_wait(quantity, methods, parameters, priority="high")`.
The docstrings in the file describe the rest.

The URL is `http://…` or `https://…` (anything else raises `FinalesError`);
`https://` needs nothing extra. A plain `http://` URL to another machine
gives one warning, because the password and the token can then be read
on the way. A redirect to another address is not followed.

## PerQueue

[PerQueue](https://asm-dtu.gitlab.io/perqueue/) runs workflows of Python
tasks on a queue. Both directions work, and neither needs anything from
PerQueue beyond what it already does.

**PerQueue serves FINALES requests.** `perqueue_bridge.py` is a tenant.
For each pending request of its capability it reserves the request and
submits one PerQueue task whose arguments are the request's parameters.
When the task has succeeded, the dict it returned is posted as the result;
when it has failed, the request goes back to pending with the reason. The
bridge does not block on a task and keeps no state: the task is named
`finales-<request id>`, so a restarted bridge finds its tasks in the queue
again. On finales-rs it also notes on the request that it is in the queue.

```
cd my-perqueue-project        # where `pq init` was run
export FINALES_PASSWORD=... FINALES_ADMIN_PASSWORD=...
python3 /path/to/perqueue_bridge.py --url http://127.0.0.1:13371 \
    --username perqueue --register admin \
    --quantity formation_energy --method perqueue_workflow \
    --task /path/to/perqueue_tasks/relax.py --resources 1:local:10m
```

`--register` adds the example capability and the tenant on a finales-rs
server; leave it out when an administrator has registered them. Replace
`relax.py` with your task: its `main(**parameters)` returns `(True, data)`
with `data` as the capability's result schema describes it.

Passwords are read from the environment (`FINALES_PASSWORD`, and
`FINALES_ADMIN_PASSWORD` for `--register`). `--password ...` and
`--register admin <password>` still work, but other users of the machine
can see them in the list of processes.

The task receives only the parameters that the capability's input schema
declares under `properties`; anything else in a request is left out and
logged. Declare every argument your task takes.

To check against your PerQueue version: the bridge calls
`PersistentQueue().submit(Workflow([Task(code, args, resources, name=...)]))`,
`get_entries()` and `get_data(key)`, and it reads `entry.name`,
`entry.key`, `entry.state` and `entry.err_txt`. It treats a state named
`succeeded` (or `done`) as finished and `failed`, `discarded`,
`cancelled`, `timeout` or `memory` as failed; adjust `SUCCEEDED` and
`FAILED` at the top of the file if yours are named differently. A workflow
of several tasks works if the last one is the one named after the request.

**A PerQueue workflow asks FINALES.** Put `perqueue_tasks/ask_finales.py`
into a workflow as a task. It posts a request and returns when the result
is there, so the steps after it get the lab's answer like the output of
any other task. Give the queue enough time for a person or an instrument
to answer.

## eLabFTW as a booking system

`elabftw_booking.py` serves `booking / calendar`: a request names a
resource and a duration; the tenant looks the resource up in eLabFTW,
finds the first free slot in its scheduler within working hours, books it
and answers with the slot and a reference. In a lab's internal workflow
that is a *Capability request* step followed by *Record schedule* (see
`../sdc-measurement.bpmn`, and `docs/people-and-labs.md`).

```
export FINALES_PASSWORD=... FINALES_ADMIN_PASSWORD=... ELABFTW_API_KEY=<key>
python3 elabftw_booking.py --url http://127.0.0.1:13371 \
    --username elabftw-booking --register admin \
    --elabftw https://eln.example.org --hours 8-18
```

The secrets are read from the environment; `--password`, `--api-key` and
`--register admin <password>` still work, but are visible to other users
of the machine. eLabFTW has to be given as `https://`; `--insecure-http`
allows `http://` for a test installation. A resource is booked, by title
or by id, only if booking is switched on for it, and a duration has to be
15 to 1440 minutes.

It offers the same capability as the simulated calendar of `finales demo`.
Do not run both against one server unless that is what you want: either
may take a request. `--method` gives it a method name of its own.

To check against your eLabFTW: it uses API v2 (`GET /items?q=`,
`GET /events`, `POST /events/<item id>` with `{title, start, end}`, the API
key in the `Authorization` header), as documented for version 5.3. The key
has to be allowed to write, and the resource has to be bookable for the
key's user. `GET /events` is documented to return the booked slots of the
team; if resources are shared across teams, slots booked by other teams
may be missing from it, and eLabFTW will then refuse an overlapping
booking, which shows up as the request going back to pending with
eLabFTW's message.

Another booking system is one more file of this shape: keep
`booking_tenant` and `first_free`, replace the three calls in `ELab`.
