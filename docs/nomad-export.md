# Export for NOMAD (FAIRmat)

NOMAD is the research data infrastructure FAIRmat builds on. finales-rs
writes what it holds as a NOMAD upload: a ZIP file with a schema, one
entry per object, and the raw files next to them.

    Instance page, request page   Export for NOMAD
    Admin                         Export everything for NOMAD
    finales export nomad --out upload.zip [--instance <key>]... [--request <uuid>]... [--all] [--no-units]
    GET /api/v1/export/nomad?instance=<key>&request=<uuid>&all=true&units=false

Exporting an instance takes along the processes it called, the requests it
asked and answered with their results, the runs of the tenants that served
those requests with a process of their own, the tasks with what was
entered, and the notes and files of all of them.

**It has not been uploaded to a NOMAD installation.** It was written
against NOMAD's documentation of uploads, YAML/JSON schema packages and
`workflow2`, with no NOMAD at hand. The section below says what to look
at on a first upload. Use the test deployment or an Oasis for that, and
leave the upload unpublished: publishing in NOMAD cannot be undone.

## Is everything in it?

Yes, twice.

1. **As raw files**, complete and unabridged: the record of every run
   (`instances/*.record.json`, see [Records and replay](records-and-replay.md)), the process
   models as BPMN 2.0, the forms as form-js JSON, the capability schemas,
   and the attached photos, voice memos and files, up to a size (see
   [Large files](#large-files)). With these and finales-rs the runs can
   be shown and replayed again. This part does not depend on NOMAD
   understanding anything.
2. **As entries** NOMAD can search and link: requests, results, process
   instances, tasks, notes and process versions, typed by a schema that
   travels in the same upload. Parameters and result data are typed
   quantities with units, generated from the JSON Schemas of the
   capabilities. Process runs carry a `workflow2` section, so NOMAD shows
   a run as a workflow whose steps link to the requests, results, tasks
   and called processes.

Where typing is not possible (see below), the value is still there as
JSON text, and `finales-export.json` lists each such case under `remarks`.
Nothing is left out without being named.

## Large files

An export is one ZIP file that the server puts together in memory, so it
does not take files of any size:

| Limit | Default |
|---|---|
| One attachment | 256 MiB |
| The whole archive | 1 GiB |

An attachment above the first limit is not copied into the export.
Attachments are copied in until the archive would pass the second; the
ones after that are not. The entries, records, models, forms and schemas
are always complete.

Nobody has to guess what is missing. `finales-export.json` has
`"complete": false` and lists each file that was left out under
`omitted`, with its attachment id, file name, size, SHA-256, what it
belongs to and the reason (`not included: too large …` or `not included:
the archive is full …`). The same list is at the end of the `README.md`
in the ZIP.

Such a file is still on the server. Fetch it by its id and add it to the
NOMAD upload yourself:

```python
client.download_file(attachment_id, "map_17.h5")     # checked against the SHA-256
```

```rust
client.download_file(attachment_id, Path::new("map_17.h5"))?;
```

or `GET /api/v1/attachments/<id>/content`, which serves ranges (see
[Fast and large data](transport.md)).

The limits are the server settings `export_max_file_bytes` and
`export_max_total_bytes`. An archive cannot hold more than 4 GiB in any
case. The server builds one export at a time; a second request waits for
the first.

## What is in the ZIP

```
finales.schema.archive.json          the schema package
requests/<uuid>.archive.json         one entry per request
results/<uuid>.archive.json          one entry per result
instances/<key>.archive.json         one entry per process instance, with workflow2
instances/<key>.record.json          its complete record
tasks/<key>.archive.json             one entry per user task
tasks/<key>.form.json                the form as it was shown
notes/<id>.archive.json              one entry per note
processes/<id>.v<n>.bpmn             the process model
processes/<id>.v<n>.archive.json     an entry that points to it
forms/<id>.form.json                 the forms (when exporting everything)
capabilities/<quantity>__<method>.schema.json
attachments/<id>/<file name>         photos, voice memos, files (see Large files)
finales-export.json                  what was exported, what was left out, and the remarks
README.md                            this, in short, and how to upload
```

## The schema

`finales.schema.archive.json` defines, under `definitions.sections`:

* Fixed sections: `FinalesRequest`, `FinalesResult`, `FinalesOffer`,
  `FinalesStatusEntry`, `FinalesProcessInstance`, `FinalesHistoryEntry`,
  `FinalesUserTask`, `FinalesNote`, `FinalesProcessDefinition`. Entry
  sections extend `nomad.datamodel.data.EntryData`.
* Per capability, generated from its JSON Schemas:
  `<Quantity><Method>Request` (extends `FinalesRequest`, with a
  `parameters` sub-section), `<Quantity><Method>Result` (extends
  `FinalesResult`, with a `data` sub-section), and the sections those two
  need, e.g. `ConductivityTwoElectrodeParameters`, `CompositionEdxData`.

How a JSON Schema becomes a section:

| JSON Schema | NOMAD |
|---|---|
| `string`, `integer`, `number`, `boolean` | a quantity of type `str`, `int`, `np.float64`, `bool` |
| `format: date-time` | `Datetime` |
| an array of scalars | a quantity with `shape: ['*']` |
| an object with properties | a sub-section |
| an array of objects | a repeating sub-section |
| an object with free keys (`additionalProperties`) | a repeating sub-section of `key` and `value` |
| `unit` (as FINALES2_schemas gives it) | the quantity's `unit`, written as the capability gives it; NOMAD has to know the name |
| anything else: `anyOf`, tuples, mixed arrays | a `str` quantity holding the JSON |

Each entry refers to its section as
`../upload/raw/finales.schema.archive.json#<Section>`, and entries refer
to each other as `../upload/archive/mainfile/<path>#/data` or
`#/workflow2`.

A request entry carries, besides parameters and status log: priority,
budget, how it was given out, the offers, who served it at what price,
and what was booked and promised. Offers that were not accepted are in an
export only when whoever asked, or an administrator, makes it; the command
line exports everything. A result that does not match its
capability's schema (possible when the server runs with
`--result-validation warn` or `off`) is exported untyped, as JSON text,
with a remark.

## Uploading

The server speaks no TLS and therefore does not push to NOMAD itself.
Download the ZIP and drop it onto a new upload in NOMAD's web interface,
or:

```
curl -X POST "$NOMAD_URL/api/v1/uploads?file_name=finales-export.zip" \
     -H "Authorization: Bearer $NOMAD_TOKEN" -H "Accept: application/json" \
     -T finales-export.zip
```

`$NOMAD_URL` is, for the public test deployment,
`https://nomad-lab.eu/prod/v1/test`; for an Oasis, its own address.

## What to check on the first upload

In this order; each is a way the export could be wrong that only NOMAD can
tell.

1. **The schema is accepted.** If processing fails on
   `finales.schema.archive.json`, the message names the section. The
   likeliest cause is a unit NOMAD's registry does not know: export again
   with *without units* (`--no-units`, `units=false`) to confirm, then tell
   us the unit.
2. **Entries find their sections.** Every `*.archive.json` should process
   to an entry of its `Finales…` or capability type, not fail with an
   unresolved `m_def`.
3. **References resolve.** Open a process instance: its workflow should
   show the steps, and each step should link to the request, result, task
   or called process.
4. **Datetimes parse.** Times are written like
   `2026-12-02T09:00:00.000000+00:00`.
5. **Raw files are all there**, including `instances/*.record.json` and
   `attachments/`, except what `finales-export.json` lists under
   `omitted`.

Things that are deliberately simple for now and may want refining once it
runs against NOMAD: the schema is a JSON schema package in the upload, not
a NOMAD plugin with Python classes; results are not mapped onto NOMAD's
base sections for measurements and samples (`Measurement`, `CompositeSystem`
and their kin); and people are named by their finales-rs account, not
linked to NOMAD users.
