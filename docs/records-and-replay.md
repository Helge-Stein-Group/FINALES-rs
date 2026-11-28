# Records and replay

## What is kept

Nothing a process does is overwritten. For every instance the server keeps

* the process as it was deployed (each version is immutable),
* the forms as they were shown (copied onto each task when it is created),
* the data the instance started with,
* a history entry for every step: entered, left, waiting for what, which
  path was taken, incidents and retries, timers, messages,
* every request it posted, with terms, offers, schedule, status log and
  results,
* every task, with who completed it and what was entered,
* notes and files attached to the instance, its tasks and its requests.

The instance page shows this as a diagram. The *Timeline* slider under it
rewinds the diagram through the history.

## The record

*Download record* (or `GET /api/v1/instances/{key}/record`, or
`finales export record --instance <key>`) gives all of the above as one
JSON document, format `finales-record/1`:

| Key | Content |
|---|---|
| `instance` | key, process, version, state, who started it and when |
| `definition` | the deployed version, with the BPMN XML |
| `start_variables`, `variables` | the data at the start and at the end |
| `history` | the audit entries in order |
| `requests` | each request asked or answered, with `results`, `offers`, `schedule`, notes and files; a request that a tenant served with a process of its own carries that run as `served_by_run` |
| `tasks` | each task, with its form, what was submitted, notes and files |
| `capabilities` | the schemas of the capabilities that were asked for |
| `children` | the same, for each process the instance called |

Attached files are referred to by id and SHA-256; their bytes are in the
store (and in a NOMAD export), not in the record.

## Replay

*Replay* (or `POST /api/v1/instances/{key}/replay`) runs the process again
from its record:

* the same process version, started with the same data;
* every request is answered with the result that was recorded, every task
  with what was submitted, every message with its recorded content;
* timers that fired then fire at once;
* called processes are replayed the same way, in their recorded versions.

Nobody is asked: no tenant sees a request, no person a task, and nothing
is posted on the requests the original answered. The replay is an
instance of its own, marked as such, and the answer says whether it took
the same path and ended with the same variables, and if not, where it
parted.

This is what a replay is for: showing that the record is sufficient to
reproduce the run, and seeing what a run would have done with the same
inputs. What it is not: a re-execution of the measurements.

Limits:

* A replay runs on the server that holds the original run. A record file
  is complete, but there is no import of a record into another
  installation yet.
* Detours through incidents are not repeated: a step that failed and was
  retried is replayed once, with the answer it finally got.
* Timeouts on boundary events are not replayed. A run in which a timeout
  path was taken is reported as having taken a different path.
* A replay stops where the record ends: an instance that was still
  running is replayed up to where it stood.
