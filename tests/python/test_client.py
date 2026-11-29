"""The rules the Python client keeps whatever the server says, against
small stand-in servers. No finales binary is needed.

    python3 tests/python/test_client.py

test_bridges.py runs these as well.
"""

import json
import os
import pathlib
import sys
import tempfile
import threading
import unittest
import warnings
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "clients" / "python"))

import finales_client  # noqa: E402
from finales_client import Client, FinalesError, Tenant  # noqa: E402


class StandIn:
    """A server that signs anybody in, records every call and answers
    with what `answer(method, path)` returns: (status, body, headers)."""

    def __init__(self, answer=None):
        self.calls = []  # (method, path, authorization, body length)
        self.answer = answer or (lambda method, path: (200, {}, {}))
        stand_in = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def handle_call(self):
                body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
                stand_in.calls.append((self.command, self.path, self.headers.get("Authorization"), len(body)))
                if self.path == "/user_management/authenticate" and not stand_in.redirect_sign_in:
                    status, answer, headers = 200, {"access_token": "stand-in-token", "token_type": "bearer"}, {}
                else:
                    status, answer, headers = stand_in.answer(self.command, self.path)
                payload = answer if isinstance(answer, bytes) else json.dumps(answer).encode()
                self.send_response(status)
                self.send_header("Content-Length", str(len(payload)))
                for key, value in headers.items():
                    self.send_header(key, value)
                self.end_headers()
                self.wfile.write(payload)

            do_GET = do_POST = do_PUT = do_PATCH = do_DELETE = handle_call

        self.redirect_sign_in = False
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()


class ClientRules(unittest.TestCase):
    def stand_in(self, answer=None):
        server = StandIn(answer)
        self.addCleanup(server.close)
        return server

    def test_only_http_and_https_urls_are_taken(self):
        for url in ("file:///etc/passwd", "ftp://example.org", "127.0.0.1:13371", "", "javascript:alert(1)", "http://", "https://user:secret@example.org", "http://127.0.0.1:1/?x=1"):
            with self.assertRaises(FinalesError, msg=url):
                Client(url, "ada", "password")
        with warnings.catch_warnings():
            warnings.simplefilter("error")
            self.assertEqual(Client("https://finales.example.org/", "ada", "password").url, "https://finales.example.org")
            self.assertEqual(Client("HTTP://localhost:13371", "ada", "password").url, "HTTP://localhost:13371")
            Client("http://127.0.0.1:13371", "ada", "password")
            Client("http://[::1]:13371", "ada", "password")

    def test_plain_http_to_another_host_warns_once_per_client(self):
        with warnings.catch_warnings(record=True) as caught:
            warnings.simplefilter("always")
            Client("http://finales.example.org:13371", "ada", "password")
        self.assertEqual(len(caught), 1, [str(w.message) for w in caught])
        self.assertIn("not encrypted", str(caught[0].message))

    def test_redirects_to_another_address_are_not_followed_and_the_token_stays(self):
        other = self.stand_in()
        first = self.stand_in(lambda method, path: (302, {}, {"Location": other.url + "/elsewhere"}))
        client = Client(first.url, "ada", "the-password")
        for call in (lambda: client.get("/tenants/"), lambda: client.post("/requests/", {"quantity": "x"}), lambda: client.download("/api/v1/export/nomad")):
            with self.assertRaises(FinalesError) as refused:
                call()
            self.assertEqual(refused.exception.status, 302)
            self.assertIn("redirect", str(refused.exception))
        self.assertEqual(other.calls, [], "nothing went to the other server")
        # Signing in is not redirected either: the password stays here.
        first.redirect_sign_in = True
        first.answer = lambda method, path: (307, {}, {"Location": other.url + "/user_management/authenticate"})
        with self.assertRaises(FinalesError) as refused:
            Client(first.url, "ada", "the-password").get("/tenants/")
        self.assertEqual(refused.exception.status, 307)
        self.assertEqual(other.calls, [])
        # Not to another scheme or port of the same host either.
        first.redirect_sign_in = False
        for elsewhere in (first.url.replace("http://", "https://") + "/tenants/", "http://127.0.0.1:1/tenants/", "ftp://127.0.0.1/tenants/", "//example.org/tenants/"):
            first.answer = lambda method, path, elsewhere=elsewhere: (302, {}, {"Location": elsewhere})
            with self.assertRaises(FinalesError, msg=elsewhere) as refused:
                client.get("/tenants")
            self.assertIn(refused.exception.status, (302, 0), elsewhere)
            self.assertIn("redirect", str(refused.exception))
        # Within the same server it is (FINALES2 adds a final slash so).
        first.answer = lambda method, path: (200, [{"name": "T"}], {}) if path == "/tenants/" else (307, {}, {"Location": "/tenants/"})
        self.assertEqual(client.get("/tenants"), [{"name": "T"}])
        self.assertEqual(first.calls[-1][1:3], ("/tenants/", "Bearer stand-in-token"))

    def test_ids_are_one_path_segment(self):
        record = {"size": 4, "sha256": "", "filename": "x"}
        server = self.stand_in(lambda method, path: (200, b"data" if path.endswith("/content") else record if "attachments" in path else None if path.startswith("/results_requested") else {"status": "pending"}, {}))
        client = Client(server.url, "ada", "password")
        odd = "../../user_management?x=1#y z"
        encoded = "..%2F..%2Fuser_management%3Fx%3D1%23y%20z"
        client.download_range(odd, 0, 4)
        client.open_file(odd).read(1)
        with tempfile.TemporaryDirectory() as folder:
            with self.assertRaises(FinalesError):  # the checksum of the stand-in is empty
                client.download_file(odd, os.path.join(folder, "out"))
        tenant = Tenant("T", client, tenant_uuid="t", log=lambda *_: None)
        tenant.result_of(odd)
        tenant.reserve({"uuid": odd})
        tenant.give_back({"uuid": odd}, "no")
        tenant.set_schedule(odd, note="n")
        paths = [path for _, path, _, _ in server.calls if path != "/user_management/authenticate"]
        self.assertTrue(paths)
        for path in paths:
            self.assertIn(encoded, path)
            self.assertNotIn("/../", path)
        self.assertEqual({path.split(encoded)[0] for path in paths}, {"/api/v1/attachments/", "/results_requested/", "/requests/", "/api/v1/requests/"})

    def test_the_part_size_of_an_upload_is_bounded(self):
        self.assertEqual(finales_client._chunk(1), 64 << 10)
        self.assertEqual(finales_client._chunk(1 << 50), 64 << 20)
        self.assertEqual(finales_client._chunk(None), 8 << 20)
        self.assertEqual(finales_client._chunk("many"), 8 << 20)
        self.assertEqual(finales_client._chunk(1 << 20), 1 << 20)

        def answer(method, path):
            if method == "POST" and path == "/api/v1/uploads":
                return 200, {"id": "u/1", "chunk_bytes": 1}, {}
            return 200, {"id": "a1"}, {}

        server = self.stand_in(answer)
        with tempfile.TemporaryDirectory() as folder:
            path = os.path.join(folder, "data.bin")
            with open(path, "wb") as file:
                file.write(b"x" * 200_000)
            Client(server.url, "ada", "password").upload_file(path)
        parts = [(path, size) for method, path, _, size in server.calls if method == "PUT"]
        self.assertEqual([size for _, size in parts], [65536, 65536, 65536, 3392])
        self.assertTrue(all(path.startswith("/api/v1/uploads/u%2F1?offset=") for path, _ in parts), parts)


if __name__ == "__main__":
    unittest.main(verbosity=2)
