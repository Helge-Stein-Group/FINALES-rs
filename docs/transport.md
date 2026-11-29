# Fast and large data

Most requests are small and nobody minds a second. Two kinds are
different: a request whose answer must come within milliseconds, and a
result whose bulk is gigabytes. Both are handled by the server itself,
over the same HTTP port; there is no message broker to run beside it.

A request opts in with a quality of service:

| `qos` | For | What changes |
|---|---|---|
| `standard` | everything else | nothing |
| `critical_latency` | control loops, interlocks, anything a person or an instrument waits on | listed before all other pending requests; its commits do not wait for the disk |
| `large_files` | maps, image stacks, raw detector data | the result's JSON must stay under 1 MiB; the bulk travels as files |

Set it in the body of the request (`"qos": "critical_latency"`; the
spellings `criticalLatency` and `critical-latency` are accepted), under
*Priority and price*, *Service* in the interface, or as the task header
`qos` of a *Capability request* step in a process. Leaving it out is
`standard`, and such a request looks exactly as in FINALES2.

## Low latency

FINALES2 tenants ask for pending requests in a loop, typically once a
second, and requesters ask for results the same way. That is where the
latency is: up to a second each way, however fast the server.

finales-rs lets a client wait instead:

```
GET /api/v1/changes?since=<seq>&wait=20&topics=requests,offers
```

answers as soon as one of the named tables changed after `since`, or after
`wait` seconds (at most 55). It returns `{"seq": n, "topics": [...]}`;
pass `seq` as the next `since`. A tenant waits on `requests,offers`, a
requester on `results`.

Both client libraries do this for you:

```rust
let mut tenant = Tenant::new("Raman", client)
    .method("spectrum", "raman", limitations, measure)
    .woken_by_server();
tenant.run();

// the requester
let result = client.wait_for_result(&request_id, Duration::from_secs(10))?;
```

```python
tenant = Tenant("Raman", client, wake=True)
tenant.method("spectrum", "raman", measure)
tenant.run()

data = tenant.request_and_wait("spectrum", ["raman"], parameters, qos="critical_latency")
```

Against a FINALES2 server, which has no such route, a tenant falls back to
its pause.

A waiting request holds a connection, so there is a limit: 6 waiting
requests per user (one per open browser tab or tenant program is plenty)
and 256 for all users together. A request beyond that is not refused. It
is answered within a second with the current `seq`, exactly as if its
time had run out, and the client asks again. Nothing is lost that way; a
seventh tab is merely a second behind. The server settings are
`max_long_polls_per_user` and `max_long_polls`.

### What it costs

Measured on one machine (Apple silicon laptop, release build, store on
disk, loopback), request posted to result received, with the Python
client on both sides and a method that returns at once:

| Setup | Median |
|---|---|
| Tenant asks every second (FINALES2 behaviour) | 1019 ms |
| Tenant woken by the server, `standard` | 19 ms |
| Tenant woken by the server, `critical_latency` | 4 ms |

The difference between the last two is the disk. Normally every change is
synced to disk before the server answers. For a `critical_latency`
request the change is written but the sync is left to a background step
that runs within half a second. If the machine loses power in that
window, the last such requests or results can be lost; a crash of the
server process alone loses nothing. Do not use it for results you cannot
produce again.

What it is not: hard real time. It is HTTP over TCP with one thread per
connection. Expect a few milliseconds on a local network, not
microseconds, and no guaranteed upper bound. A control loop that needs
those belongs on the instrument; the broker is for what is asked between
systems.

## Large files

A request body is limited to 32 MB and is held in memory, so a large file
is sent in parts:

| Step | Call |
|---|---|
| Begin | `POST /api/v1/uploads` with `{filename, content_type, size, target_kind, target_id, caption}` (all optional). Answers `{id, offset: 0, chunk_bytes}`. |
| Send | `PUT /api/v1/uploads/{id}?offset=<n>` with the next bytes as the body, `chunk_bytes` (8 MiB) at a time. Answers the new `offset`. |
| Ask | `GET /api/v1/uploads/{id}` answers how far the server got. |
| Finish | `POST /api/v1/uploads/{id}/finish`, optionally with `{"sha256": "..."}`. Answers the attachment. |
| Give up | `DELETE /api/v1/uploads/{id}` |

The server appends each part to a file on disk and never holds more than
one part in memory. A part that does not start where the file ends is
refused with `409` and the offset to go on from, so after a broken
connection the client asks and continues. An upload that is begun
survives a restart of the server; one that nobody finishes is removed
after seven days. If a `size` or `sha256` was given and what arrived does
not match, the upload is not accepted.

The result is an ordinary attachment: it belongs to a request, an
instance or a task, appears under *Notes and files*, and is part of the
run's record and, up to 256 MiB, of its NOMAD export (see
[Export for NOMAD](nomad-export.md#large-files)). Files are stored once by
their SHA-256 under `<data dir>/blobs`. A server without a data directory
keeps them in a temporary directory while it runs.

### How much the server keeps

| Limit | Default | Server setting |
|---|---|---|
| One file | 16 GiB | `max_file_bytes` (`finales server start --max-file-gib <n>`) |
| All files of one user | 50 GiB | `finales server start --user-quota-gib <n>`; 0 for no limit |
| Uploads one user has open at a time | 8 | `max_open_uploads_per_user`; 0 for no limit |

What counts for a user is every attachment they added, at its full size
even where two attachments share one stored file, plus their open
uploads: for each the announced `size`, or what has arrived if that is
more. Administrators have no quota. The quota is checked when a file is
sent in one piece, when an upload begins (so give the `size`: an upload
that will not fit is refused before the first byte), with every part,
and on finishing. Whatever goes over a limit is answered with `413` and a
sentence that names the limit. Removing attachments
(`DELETE /api/v1/attachments/{id}`) or cancelling uploads makes room.

Removing an attachment removes its file from the disk, unless another
attachment has the same content. An upload nobody sends anything to for
seven days is removed; the server looks for those when it starts and
every hour.

A file is synced to disk before its attachment is recorded, so an
attachment the server lists has its bytes also after a power cut. The
server cannot ask how much room the disk has left. If the disk is full a
part is refused with `507`, nothing of that part is kept, and the upload
can go on from the same offset once there is room; so watch the disk, or
set the quota so that all users together fit.

The data directory and everything in it (the store, `blobs/`,
`uploads/`) can be read by the account the server runs as and nobody
else: directories have mode 0700 and files 0600. A data directory from an
older version that others could get into is closed when the server
starts, which it says once on start. On Windows the files take the access
rules of the folder the data directory is in.

Reading goes in ranges:

```
GET /api/v1/attachments/{id}/content
Range: bytes=1048576-2097151
```

answers `206` with just those bytes, straight from the disk.
`GET /api/v1/attachments/{id}` gives the size, type and SHA-256.

The clients wrap all of it:

```python
record = client.upload_file("map_17.h5", target_kind="request", target_id=request_id)
tenant.post_result(request, {"peak": 520.7, "files": [record["id"]]})

client.download_file(record["id"], "copy.h5")        # checked against the SHA-256
```

```rust
let record = client.upload_file(Path::new("map_17.h5"), "application/x-hdf5", ("request", &request_id))?;
client.download_file(record.str_at("id").unwrap(), Path::new("copy.h5"))?;
let slice = client.download_range(id, 1 << 20, 4096)?;
```

In the browser, files above 24 MB that are attached anywhere (a file field
of a form, *Notes and files*, *Capture*) are sent this way automatically.

Measured as above: 1 GiB uploaded at 135 MiB/s and downloaded at
272 MiB/s through the Python client; 4 KiB from the middle of that file
in 1.4 ms.

### What a `large_files` request changes

Its result must name files instead of carrying the data: result JSON
above 1 MiB is refused with a message that points here. Everything else
about uploads works for any request, with or without the flag. The flag
is a promise between requester and tenant, enforced at the one place
where it matters: the journal of the broker stays small.

## HDF5

Use HDF5 (or any other container: NeXus, Zarr archives, TIFF stacks) as
the format of the files. The server stores a file as it is and does not
look inside; it recognises HDF5 by its signature and marks it
`application/x-hdf5`.

Because files are read in ranges, a client can open a large HDF5 file on
the server and read one dataset, or one slice of one, without downloading
the rest:

```python
import h5py

with h5py.File(client.open_file(file_id), "r") as f:
    row = f["/scan/counts"][1234, 5000:5010]
```

`open_file` returns a read-only, seekable file object that fetches what
is read (1 MiB at a time by default). In the measurement above, such a
slice of a 381 MiB chunked dataset took 17 ms. Store datasets chunked if
they are to be read this way; a contiguous dataset works too but reads
whole blocks.

A convention that works well for results: put the numbers a requester
decides on into the result data, and the ids of the files with everything
else next to them.

```json
{"peak": 520.7, "files": ["0199…"], "datasets": {"counts": "/scan/counts"}}
```

What the server does not do:

* It does not parse HDF5. It cannot list datasets, show a preview, or
  check a file against a schema. That needs an HDF5 reader, and writing
  one from scratch for this project would be a large piece of work with a
  long tail of format variants. `h5py` through `open_file` covers reading
  today.
* It does not write into a file on the server. A file is immutable once
  uploaded; a new version is a new file.
* It does not deduplicate inside files, only whole files.

## Behind a reverse proxy

Allow request bodies of 32 MB and requests held open for 55 seconds, and
turn off buffering for the upload and attachment routes, or the proxy
will hold each part in memory or on its own disk first. With nginx:

```
location /api/v1/ {
    proxy_pass http://127.0.0.1:13371;
    client_max_body_size 32m;
    proxy_request_buffering off;
    proxy_buffering off;
    proxy_read_timeout 75s;
}
```
