"""Tutorial: a result that is a large HDF5 file. Needs h5py and numpy.

    python3 examples/tutorials/large_files.py http://127.0.0.1:13371 <demo password>
"""
import os
import sys
import tempfile
import threading

import h5py
import numpy as np

sys.path.insert(0, "clients/python")
from finales_client import Client, FinalesError, Tenant

url, password = sys.argv[1], sys.argv[2]
admin = Client(url, "admin", password)

# 1. A capability whose result names files instead of carrying the data.
capability = {
    "quantity": "spectrum",
    "method": "raman_map",
    "json_schema_specifications": {
        "type": "object",
        "properties": {"sample": {"type": "string"}, "points": {"type": "integer", "minimum": 1}},
        "required": ["sample"],
    },
    "json_schema_result_output": {
        "type": "object",
        "properties": {
            "strongest_peak": {"type": "number", "unit": "1 / centimeter"},
            "files": {"type": "array", "items": {"type": "string"}, "description": "Ids of the attached files."},
            "dataset": {"type": "string", "description": "Where the map is inside the file."},
        },
        "required": ["strongest_peak", "files"],
    },
}
for path, body in (("/api/v1/capabilities", capability),
                   ("/api/v1/users", {"username": "raman", "password": "a-long-password", "usergroups": ["lab"]})):
    try:
        admin.post(path, body)
    except FinalesError as error:
        print(path, error)  # there already, on a second run

client = Client(url, "raman", "a-long-password")
tenant = Tenant("Raman microscope", client, wake=True)


def measure(request):
    points = request["parameters"].get("points", 2000)
    # The instrument's data: one spectrum of 1024 channels per point.
    shifts = np.linspace(100, 3200, 1024)
    spectra = np.random.default_rng(1).normal(100, 5, (points, 1024)) + 900 * np.exp(-((shifts - 520.7) / 4) ** 2)
    path = os.path.join(tempfile.mkdtemp(), f"{request['parameters']['sample']}.h5")
    with h5py.File(path, "w") as file:
        file.create_dataset("/map/counts", data=spectra, chunks=(100, 1024), compression="gzip")
        file.create_dataset("/map/raman_shift", data=shifts)
    # The file goes up in parts and is attached to the request.
    record = client.upload_file(path, target_kind="request", target_id=request["uuid"])
    peak = float(shifts[spectra.mean(axis=0).argmax()])
    return {"strongest_peak": round(peak, 1), "files": [record["id"]], "dataset": "/map/counts"}


tenant.method("spectrum", "raman_map", measure)
if not tenant.find_registration():
    tenant.register_with(admin)
threading.Thread(target=tenant.run, daemon=True).start()

# 2. Ask for it, saying that the result will be large.
ada = Client(url, "ada", password)
research = next(t for t in ada.get("/api/v1/tenants") if t["name"] == "Research group")
asker = Tenant("Research group", ada, tenant_uuid=research["uuid"], wake=True)
result = asker.request_and_wait("spectrum", ["raman_map"], {"sample": "wafer-17", "points": 2000}, qos="large_files", timeout=60)
print("result:", result)

# 3. Look into the file on the server without downloading it.
remote = ada.open_file(result["files"][0])
with h5py.File(remote, "r") as file:
    counts = file[result["dataset"]]
    print("the map is", counts.shape, "in a file of", remote.raw.size // 1024, "KiB")
    print("spectrum 1234, around the peak:", counts[1234, 136:141].round(0))

# 4. Or fetch all of it; the copy is checked against the server's SHA-256.
ada.download_file(result["files"][0], os.path.join(tempfile.gettempdir(), "wafer-17.h5"))
tenant.stop()
