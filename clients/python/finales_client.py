# SPDX-License-Identifier: MIT
# Copyright (c) 2026 Prof. Dr.-Ing. Helge Sören Stein. Part of finales-rs; see LICENSE and AUTHORS.md there.
"""A FINALES client and tenant loop for Python, without dependencies.

It speaks the FINALES2 HTTP API, so it works against the original FINALES2
server and against finales-rs. What only finales-rs has (offers, schedules,
attachments, registering a tenant over HTTP) is marked as such below.

A tenant in a few lines::

    from finales_client import Client, Tenant

    client = Client("http://127.0.0.1:13371", "my-instrument", "its-password")
    tenant = Tenant("My instrument", client)

    def measure(request):
        value = run_the_instrument(**request["parameters"])
        return {"density": {"values": [value]}}       # the result data

    tenant.method("density", "my_method", measure)
    tenant.find_registration()      # the administrator registered it before
    tenant.run()

And asking for something, from any script::

    data = tenant.request_and_wait("density", ["my_method"], {"temperature": 298.15})

Only the standard library is used (urllib, json), so the file can be copied
next to a script and imported. `https://` URLs work as they are: urllib
checks the server's certificate against the system's certificate store.

The name and password travel with the sign-in and the token with every
call, so use `https://` for anything but a server on the same machine; a
plain `http://` URL to another host gives a warning. A redirect is only
followed within the same server (scheme, host and port); anything else is
an error: give the URL of the server itself.
"""

from __future__ import annotations

import hashlib
import io
import json
import os
import time
import urllib.error
import urllib.parse
import urllib.request
import warnings
from datetime import datetime, timedelta, timezone

__all__ = ["Client", "FinalesError", "Quote", "RemoteFile", "Tenant"]


class FinalesError(Exception):
    """The server refused a call. `status` is the HTTP status (0 when the
    server could not be reached) and `detail` what it said."""

    def __init__(self, status, detail):
        super().__init__(f"{status}: {detail}" if status else str(detail))
        self.status = status
        self.detail = detail


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    """The token must not follow a redirect to another place, nor from
    https to http: only a redirect within the same server is followed
    (FINALES2 sends one when a path lacks its final slash)."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if _origin(newurl) != _origin(req.full_url):
            return None
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def _origin(url):
    """Scheme, host and port of a URL."""
    try:
        parts = urllib.parse.urlsplit(url)
        scheme = parts.scheme.lower()
        return scheme, (parts.hostname or "").lower(), parts.port or {"http": 80, "https": 443}.get(scheme)
    except ValueError:
        return None, url, None


_LOCAL = ("localhost", "127.0.0.1", "::1")
_CHUNK_MIN, _CHUNK_MAX = 64 << 10, 64 << 20


def _seg(value):
    """An id as one segment of a path."""
    return urllib.parse.quote(str(value), safe="")


def _chunk(value, default=8 << 20):
    """The size of an upload part: the server's wish, within bounds."""
    try:
        wanted = int(value or default)
    except (TypeError, ValueError):
        wanted = default
    return min(max(wanted, _CHUNK_MIN), _CHUNK_MAX)


class Client:
    """Signs in once and reuses the token; signs in again when it expires.

    `url` is `http://…` or `https://…`; anything else raises FinalesError.
    """

    def __init__(self, url, username, password, timeout=30.0):
        url = str(url).strip()
        try:
            parts = urllib.parse.urlsplit(url)
            host = parts.hostname
        except ValueError:
            parts, host = None, None
        if parts is None or parts.scheme.lower() not in ("http", "https") or not host:
            raise FinalesError(0, "the server URL must begin with http:// or https://")
        if parts.query or parts.fragment or parts.username is not None:
            raise FinalesError(0, "the server URL must not contain a user name, a query or a fragment")
        if parts.scheme.lower() == "http" and host.lower() not in _LOCAL:
            warnings.warn(f"{parts.scheme}://{parts.netloc} is not encrypted: the password and the token can be read on the way; use https://", stacklevel=2)
        self._opener = urllib.request.build_opener(_NoRedirect)
        self.url = url.rstrip("/")
        self.username = username
        self.password = password
        self.timeout = timeout
        self._token = None

    def authenticate(self):
        form = urllib.parse.urlencode({"grant_type": "password", "username": self.username, "password": self.password})
        answer = self._send("POST", "/user_management/authenticate", form.encode(), "application/x-www-form-urlencoded", signed=False)
        self._token = answer["access_token"]
        return self._token

    def _send(self, method, path, body=None, content_type=None, query=None, signed=True, raw=False, headers_out=None, headers=None):
        url = self.url + path
        if query:
            url += "?" + urllib.parse.urlencode({k: v for k, v in query.items() if v is not None})
        for attempt in (0, 1):
            headers = {"Accept": "application/json", **(headers or {})}
            if content_type:
                headers["Content-Type"] = content_type
            if signed:
                if self._token is None:
                    self.authenticate()
                headers["Authorization"] = f"Bearer {self._token}"
            request = urllib.request.Request(url, data=body, headers=headers, method=method)
            try:
                with self._opener.open(request, timeout=self.timeout) as response:
                    payload = response.read()
                    if headers_out is not None:
                        headers_out.update(response.headers.items())
                    if raw:
                        return payload
                    return json.loads(payload) if payload else None
            except urllib.error.HTTPError as error:
                if 300 <= error.code < 400:
                    error.close()
                    raise FinalesError(error.code, f"{self.url} answered with a redirect to another address, which is not followed; use the URL of the server itself") from None
                text = error.read().decode("utf-8", "replace")
                if error.code == 401 and signed and attempt == 0:
                    self._token = None  # expired: sign in once more
                    continue
                try:
                    detail = json.loads(text).get("detail", text)
                except (ValueError, AttributeError):
                    detail = text
                raise FinalesError(error.code, detail) from None
            except (urllib.error.URLError, OSError) as error:
                raise FinalesError(0, f"cannot reach {self.url}: {getattr(error, 'reason', error)}") from None
        raise FinalesError(401, "signing in again did not help")

    def _json(self, method, path, body=None, query=None):
        encoded = None if body is None else json.dumps(body).encode()
        return self._send(method, path, encoded, "application/json" if body is not None else None, query)

    def get(self, path, **query):
        return self._json("GET", path, query=query)

    def post(self, path, body=None, **query):
        return self._json("POST", path, {} if body is None else body, query)

    def put(self, path, body):
        return self._json("PUT", path, body)

    def patch(self, path, body):
        return self._json("PATCH", path, body)

    def delete(self, path):
        return self._json("DELETE", path)

    def download(self, path, **query):
        """Bytes of something that is not JSON: an attachment, an export."""
        return self._send("GET", path, query=query, raw=True)

    def attach(self, data, filename, content_type="application/octet-stream", target_kind="none", target_id="", caption=None):
        """Uploads a file as an attachment of a task, an instance or a
        request and returns its record. finales-rs only."""
        query = {"filename": filename, "target_kind": target_kind, "target_id": target_id, "caption": caption}
        return self._send("POST", "/api/v1/attachments", data, content_type, query)

    # ---- large files and waiting (finales-rs only)

    def changes(self, since=0, wait=20, topics=None):
        """Waits until something changed on the server after `since` (a
        number from an earlier call), or for `wait` seconds, and returns
        the number to pass next time. With `topics` ("requests,offers",
        "results") only changes to those tables end the wait. This is how
        to learn of a request or a result at once instead of asking in a
        loop."""
        answer = self._json("GET", "/api/v1/changes", query={"since": since, "wait": int(min(wait, 20)), "topics": topics})
        return answer["seq"]

    def upload_file(self, path, content_type="application/octet-stream", target_kind="none", target_id="", caption=None, progress=None):
        """Uploads the file at `path` in parts and returns its attachment
        record. For files of any size the server takes: nothing but one
        part is held in memory, and a broken connection is picked up
        where it broke. `progress(sent, size)` is called after each part.
        An HDF5 file is recognised as such."""
        size = os.path.getsize(path)
        begun = self.post("/api/v1/uploads", {
            "filename": os.path.basename(path), "content_type": content_type, "size": size,
            "target_kind": target_kind, "target_id": target_id, "caption": caption})
        place = f"/api/v1/uploads/{_seg(begun['id'])}"
        part = _chunk(begun.get("chunk_bytes"))
        digest, offset, failures = hashlib.sha256(), 0, 0
        with open(path, "rb") as file:
            while offset < size:
                file.seek(offset)
                data = file.read(part)
                try:
                    self._send("PUT", place, data, "application/octet-stream", {"offset": offset})
                except FinalesError as error:
                    # The connection broke, or the server is further
                    # along than we think: ask, and go on from there.
                    failures += 1
                    if failures > 5 or error.status not in (0, 409):
                        raise
                    time.sleep(0.2 * failures)
                    at = self.get(place)["offset"]
                    if at != offset:
                        digest, offset = hashlib.sha256(), 0
                        file.seek(0)
                        while offset < at:
                            block = file.read(min(part, at - offset))
                            digest.update(block)
                            offset += len(block)
                    continue
                digest.update(data)
                offset += len(data)
                failures = 0
                if progress:
                    progress(offset, size)
        return self.post(f"{place}/finish", {"sha256": digest.hexdigest()})

    def download_range(self, attachment_id, start, length):
        """`length` bytes of an attachment from `start`."""
        if length <= 0:
            return b""
        return self._send("GET", f"/api/v1/attachments/{_seg(attachment_id)}/content", raw=True,
                          headers={"Range": f"bytes={start}-{start + length - 1}"})

    def download_file(self, attachment_id, path, progress=None):
        """Fetches an attachment of any size into the file `path`, in
        parts, checks it against the SHA-256 the server keeps and returns
        its record."""
        about = self.get(f"/api/v1/attachments/{_seg(attachment_id)}")
        digest, offset = hashlib.sha256(), 0
        with open(path, "wb") as file:
            while offset < about["size"]:
                data = self.download_range(attachment_id, offset, min(8 << 20, about["size"] - offset))
                if not data:
                    raise FinalesError(0, "the server sent an empty part")
                file.write(data)
                digest.update(data)
                offset += len(data)
                if progress:
                    progress(offset, about["size"])
        if digest.hexdigest() != about["sha256"]:
            raise FinalesError(0, f"{path} arrived damaged; fetch it again")
        return about

    def open_file(self, attachment_id, block=1 << 20):
        """An attachment as a read-only, seekable file object that fetches
        only what is read. This is how to look into a large HDF5 file
        without downloading it::

            with h5py.File(client.open_file(file_id), "r") as f:
                spectrum = f["/scan_0012/counts"][:]
        """
        return io.BufferedReader(RemoteFile(self, attachment_id), buffer_size=block)


class RemoteFile(io.RawIOBase):
    """The bytes of an attachment, read from the server in ranges."""

    def __init__(self, client, attachment_id):
        super().__init__()
        self._client, self._id, self._at = client, attachment_id, 0
        self.record = client.get(f"/api/v1/attachments/{_seg(attachment_id)}")
        self.size = self.record["size"]
        self.name = self.record["filename"]

    def readable(self):
        return True

    def seekable(self):
        return True

    def tell(self):
        return self._at

    def seek(self, offset, whence=io.SEEK_SET):
        base = {io.SEEK_SET: 0, io.SEEK_CUR: self._at, io.SEEK_END: self.size}[whence]
        self._at = max(0, base + offset)
        return self._at

    def readinto(self, buffer):
        wanted = min(len(buffer), self.size - self._at)
        if wanted <= 0:
            return 0
        data = self._client.download_range(self._id, self._at, wanted)
        buffer[:len(data)] = data
        self._at += len(data)
        return len(data)


class Quote:
    """What a tenant asks for serving a request that is given by offers."""

    def __init__(self, price=None, currency=None, lead_time=None, note=None):
        self.price = price
        self.currency = currency
        self.lead_time = lead_time  # a timedelta, or None
        self.note = note


def _now():
    return datetime.now(timezone.utc)


class Tenant:
    """The tenant loop of FINALES2's reference tenant: look at the pending
    requests, reserve one this tenant can serve, run the method, post the
    result. A method is a function from the request to the result data.

    Unlike the reference tenant it keeps running when a method fails: the
    request goes back to pending with the error as its message, and this
    tenant leaves it alone from then on.

    Limitations are passed on to the server at registration but are not
    checked here against each request (FINALES2's reference tenant does
    not check them either). A method that cannot serve a request should
    raise; the request then goes back to pending.
    """

    def __init__(self, name, client, tenant_uuid=None, sleep=1.0, log=print, wake=False, prioritisation="priority"):
        self.name = name
        # The rule by which this tenant picks the next of several requests
        # waiting for it: "priority", "fifo", "lifo", "price", "deadline",
        # "random" or "select". It is advertised with the registration, and
        # a finales-rs server lists the pending requests in that order.
        # With "select", look at pending() and choose yourself.
        self.prioritisation = prioritisation
        self.client = client
        self.tenant_uuid = tenant_uuid
        self.sleep = sleep
        # Instead of pausing between two looks, wait for the server to say
        # that requests changed: a request then reaches this tenant within
        # milliseconds. FINALES2 servers cannot do that; there the tenant
        # pauses as before.
        self.wake = wake
        self._seen = 0
        self.log = log
        self._methods = {}  # (quantity, method) -> (run, limitations, quote)
        self._failed = set()
        self._stopped = False
        self._no_market = False

    # ---- setting up

    def method(self, quantity, method, run, limitations=None, quote=None):
        """Adds a method. `run(request)` returns the result data; `request`
        is a dict with uuid, quantity, method, parameters (for that
        method), requesting_tenant and terms. `quote(request)` returns a
        Quote (or None) for requests that ask for offers; finales-rs only."""
        self._methods[(quantity, method)] = (run, limitations or [], quote)
        return self

    def registration(self):
        """The document for `finales db add tenant`."""
        limitations = [{"quantity": q, "method": m, "limitations": lim} for (q, m), (_, lim, _) in self._methods.items()]
        return {"name": self.name, "limitations": limitations, "contact_person": self.client.username, "prioritisation": self.prioritisation}

    def find_registration(self):
        """Looks this tenant up by name and remembers its id."""
        for tenant in self.client.get("/tenants/"):
            if tenant.get("name") == self.name and tenant.get("is_active", True) is not False:
                self.tenant_uuid = tenant.get("tenant_uuid") or tenant.get("uuid")
                return self.tenant_uuid
        return None

    def register_with(self, administrator):
        """Registers this tenant and lets only its own account act for it.
        finales-rs only; on FINALES2 the administrator runs
        `finales db add tenant` with `registration()`."""
        document = dict(self.registration(), members=[self.client.username])
        self.tenant_uuid = administrator.post("/api/v1/tenants", document)["uuid"]
        return self.tenant_uuid

    # ---- asking

    def post_request(self, quantity, methods, parameters, **terms):
        """Posts a request of this tenant's own and returns its id. `terms`
        may set priority, budget, needed_by, allocation, award, offers_for
        and qos ("critical_latency" or "large_files") (finales-rs;
        FINALES2 ignores them)."""
        body = {"quantity": quantity, "methods": list(methods), "parameters": {m: parameters for m in methods}, "tenant_uuid": self.tenant_uuid}
        body.update({key: value for key, value in terms.items() if value is not None})
        return self.client.post("/requests/", body)

    def result_of(self, request_id):
        """The result data of a request, or None while there is none."""
        answer = self.client.get(f"/results_requested/{_seg(request_id)}")
        return answer["result"]["data"] if answer else None

    def request_and_wait(self, quantity, methods, parameters, timeout=None, poll=2.0, **terms):
        """Posts a request and waits for its result data."""
        request_id = self.post_request(quantity, methods, parameters, **terms)
        deadline = None if timeout is None else time.monotonic() + timeout
        while True:
            data = self.result_of(request_id)
            if data is not None:
                return data
            status = (self.client.get(f"/requests/{_seg(request_id)}") or {}).get("status")
            if status == "retracted":
                raise FinalesError(0, f"request {request_id} was retracted")
            if deadline is not None and time.monotonic() > deadline:
                raise TimeoutError(f"no result for request {request_id} after {timeout} s")
            self._pause(poll, "results,requests")

    def _pause(self, seconds, topics):
        """Until the server says that `topics` changed, where it can and
        this tenant asked for it (`wake`); otherwise for `seconds`."""
        if self.wake:
            try:
                self._seen = self.client.changes(self._seen, 5, topics)
                return
            except FinalesError as error:
                if error.status == 404:
                    self.wake = False
        time.sleep(seconds)

    # ---- answering, step by step (a bridge to a queue uses these directly)

    def _matching(self, info):
        """Narrows a request to the first method this tenant offers."""
        body = info.get("request", {})
        for method in body.get("methods", []):
            if (body.get("quantity"), method) in self._methods:
                return {
                    "uuid": info["uuid"], "ctime": info.get("ctime"), "quantity": body["quantity"], "method": method,
                    "parameters": body.get("parameters", {}).get(method, {}), "requesting_tenant": body.get("tenant_uuid"),
                    "terms": info.get("terms", {}),
                }
        return None

    def pending(self):
        """The pending requests this tenant can serve, in the order its
        prioritisation rule gives (on FINALES2: as the server lists them)."""
        found = [self._matching(info) for info in self.client.get("/pending_requests/", tenant_uuid=self.tenant_uuid)]
        return [request for request in found if request and request["uuid"] not in self._failed]

    def reserve(self, request):
        """Reserves a request. False when another tenant was quicker."""
        try:
            self.client.post(f"/requests/{_seg(request['uuid'])}/update_status/", request_id=request["uuid"], new_status="reserved", status_change_message=f"Reserved for {self.name}.")
            return True
        except FinalesError as error:
            if error.status == 400:
                return False
            raise

    def post_result(self, request, data):
        return self.client.post("/results/", {
            "data": data, "quantity": request["quantity"], "method": [request["method"]],
            "parameters": {request["method"]: request["parameters"]}, "tenant_uuid": self.tenant_uuid, "request_uuid": request["uuid"],
        })

    def give_back(self, request, message):
        """Sets a request this tenant could not serve back to pending."""
        self._failed.add(request["uuid"])
        try:
            self.client.post(f"/requests/{_seg(request['uuid'])}/update_status/", request_id=request["uuid"], new_status="pending", status_change_message=message[:500])
        except FinalesError as error:
            self.log(f"[{self.name}] could not give request {request['uuid']} back: {error}")

    def set_schedule(self, request_id, **fields):
        """Tells whoever asked what was booked and when to expect the
        result: resource, booked_from, booked_until, expected_at,
        booking_ref, note. finales-rs only."""
        body = {key: (value.isoformat() if isinstance(value, datetime) else value) for key, value in fields.items()}
        body["tenant_uuid"] = self.tenant_uuid
        return self.client.put(f"/api/v1/requests/{_seg(request_id)}/schedule", body)

    def awarded(self):
        """Makes offers where requests ask for them and returns the
        requests awarded to this tenant that wait to be served.
        finales-rs only; on FINALES2 this returns nothing."""
        if self._no_market or not self.tenant_uuid or not any(quote for _, _, quote in self._methods.values()):
            return []
        try:
            market = self.client.get("/api/v1/market", tenant_uuid=self.tenant_uuid)
        except FinalesError as error:
            if error.status in (404, 405):
                self._no_market = True
                return []
            raise
        offered = False
        for info in market.get("open", []):
            request = self._matching(info)
            if info.get("my_offer") or not request or request["uuid"] in self._failed:
                continue
            quote = self._methods[(request["quantity"], request["method"])][2]
            offer = quote(request) if quote else None
            if offer is None:
                continue
            expected = (_now() + offer.lead_time).isoformat() if offer.lead_time else None
            try:
                self.client.post(f"/api/v1/requests/{_seg(request['uuid'])}/offers", {"tenant_uuid": self.tenant_uuid, "price": offer.price, "currency": offer.currency, "expected_at": expected, "note": offer.note})
                self.log(f"[{self.name}] made an offer for request {request['uuid']}")
                offered = True
            except FinalesError as error:
                if error.status not in (400, 422):
                    raise
                self._failed.add(request["uuid"])
        if offered:
            # An offer may have been accepted on the spot.
            market = self.client.get("/api/v1/market", tenant_uuid=self.tenant_uuid)
        found = [self._matching(info) for info in market.get("awarded", [])]
        return [request for request in found if request and request["uuid"] not in self._failed]

    # ---- the loop

    def run_once(self):
        """Serves one request: one awarded to this tenant, else the first
        pending one it can reserve. Returns its id, or None."""
        request = next(iter(self.awarded()), None)
        if request is None:
            request = next((candidate for candidate in self.pending() if self.reserve(candidate)), None)
        if request is None:
            return None
        run = self._methods[(request["quantity"], request["method"])][0]
        self.log(f"[{self.name}] running {request['quantity']}/{request['method']} for request {request['uuid']}")
        try:
            self.post_result(request, run(request))
        except Exception as error:  # noqa: BLE001 - whatever went wrong, the request must not stay reserved
            self.log(f"[{self.name}] request {request['uuid']} failed: {error}")
            self.give_back(request, f"Processing of request {request['uuid']} failed: {error}")
            return None
        self.log(f"[{self.name}] posted the result for request {request['uuid']}")
        return request["uuid"]

    def run(self, until=None):
        """Runs until `stop()` is called or the time `until` has come.
        Connection problems are logged once and retried."""
        last_error = None
        while not self._stopped and (until is None or _now() < until):
            try:
                if self.run_once():
                    last_error = None
                    continue
                last_error = None
            except FinalesError as error:
                if str(error) != last_error:
                    self.log(f"[{self.name}] {error}")
                    last_error = str(error)
            self._pause(self.sleep, "requests,offers")

    def stop(self):
        self._stopped = True


def lead_time(**kwargs):
    """`lead_time(days=2)` for a Quote."""
    return timedelta(**kwargs)
