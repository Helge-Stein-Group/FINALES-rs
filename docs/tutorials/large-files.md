# Tutorial 5: A result that is a large HDF5 file

You will write a tenant whose result is an HDF5 file, and read one
spectrum out of that file from another program without downloading it.
The whole program is `examples/tutorials/large_files.py`.

## Before you start

The demo must be running. Besides the client you need `h5py` and `numpy`:

```
pip install h5py numpy
python3 examples/tutorials/large_files.py http://127.0.0.1:13371 <demo password>
```

## 1. A capability whose result names files

The result schema carries a few numbers and the ids of files, not the
data itself:

```python
"json_schema_result_output": {
    "type": "object",
    "properties": {
        "strongest_peak": {"type": "number", "unit": "1 / centimeter"},
        "files": {"type": "array", "items": {"type": "string"}, "description": "Ids of the attached files."},
        "dataset": {"type": "string", "description": "Where the map is inside the file."},
    },
    "required": ["strongest_peak", "files"],
}
```

## 2. The tenant writes a file and uploads it

```python
def measure(request):
    points = request["parameters"].get("points", 2000)
    shifts = np.linspace(100, 3200, 1024)
    spectra = ...                                   # the instrument's data, (points, 1024)
    path = os.path.join(tempfile.mkdtemp(), f"{request['parameters']['sample']}.h5")
    with h5py.File(path, "w") as file:
        file.create_dataset("/map/counts", data=spectra, chunks=(100, 1024), compression="gzip")
        file.create_dataset("/map/raman_shift", data=shifts)

    record = client.upload_file(path, target_kind="request", target_id=request["uuid"])

    peak = float(shifts[spectra.mean(axis=0).argmax()])
    return {"strongest_peak": round(peak, 1), "files": [record["id"]], "dataset": "/map/counts"}
```

`upload_file` sends the file in parts of 8 MiB. Nothing but one part is in
memory on either side, and if the connection breaks it goes on where it
stopped. The file is attached to the request, so it is in the request's
*Notes and files*, in the record of a run and in a NOMAD export.

The dataset is written in chunks. That is what makes reading a slice of
it cheap later.

## 3. Ask for it

```python
result = asker.request_and_wait("spectrum", ["raman_map"],
                                {"sample": "wafer-17", "points": 2000},
                                qos="large_files", timeout=60)
# {'strongest_peak': 521.2, 'files': ['01a2…'], 'dataset': '/map/counts'}
```

`qos="large_files"` is a promise that the result will name files. The
server holds the tenant to it: result data above 1 MiB is refused.

## 4. Read one spectrum without downloading the file

```python
remote = ada.open_file(result["files"][0])
with h5py.File(remote, "r") as file:
    counts = file[result["dataset"]]
    print(counts.shape)                  # (2000, 1024)
    print(counts[1234, 136:141])         # five numbers; only their chunk was fetched
```

`open_file` returns a file object that fetches ranges of the file from the
server as h5py asks for them.

To have the whole file locally:

```python
ada.download_file(result["files"][0], "wafer-17.h5")
```

The copy is checked against the SHA-256 the server keeps.

## What you have seen

* Large data travels as files, in parts; results name them.
* HDF5 files on the server can be read in slices.

Limits, measured speeds and the HTTP calls behind these functions are in
[Fast and large data](../transport.md).
