"""A stand-in for the part of the eLabFTW API v2 that booking uses.

    GET  /api/v2/items?q=<text>     resources whose title contains the text
    GET  /api/v2/items/<id>
    GET  /api/v2/events             the booked slots
    POST /api/v2/events/<item id>   {title, start, end} -> 201, Location header

The API key travels in the `Authorization` header, bare, as in eLabFTW.
Bookings that overlap an existing one of the same resource are refused, so
that a test notices a slot finder that double-books.
"""

import json
import threading
import urllib.parse
from datetime import datetime
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class ELabStandIn:
    def __init__(self, api_key="3-stand-in-key"):
        self.api_key = api_key
        self.items = {
            7: {"id": 7, "title": "SDC 1", "is_bookable": 1},
            8: {"id": 8, "title": "Glovebox 2", "is_bookable": 0},
            9: {"id": 9, "title": "SDC 10", "is_bookable": 1},
        }
        self.events = []
        self.redirect_to = None  # set to a URL to answer everything with a redirect
        stand_in = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def reply(self, status, body=None, headers=None):
                payload = b"" if body is None else json.dumps(body).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(payload)))
                for key, value in (headers or {}).items():
                    self.send_header(key, value)
                self.end_headers()
                self.wfile.write(payload)

            def handle_call(self, method):
                if stand_in.redirect_to:
                    return self.reply(302, None, {"Location": stand_in.redirect_to})
                if self.headers.get("Authorization") != stand_in.api_key:
                    return self.reply(401, {"description": "No API key received."})
                url = urllib.parse.urlparse(self.path)
                parts = [part for part in url.path.split("/") if part]
                if parts[:2] != ["api", "v2"]:
                    return self.reply(404)
                rest = parts[2:]
                if method == "GET" and rest == ["items"]:
                    wanted = urllib.parse.parse_qs(url.query).get("q", [""])[0].lower()
                    return self.reply(200, [item for item in stand_in.items.values() if wanted in item["title"].lower()])
                if method == "GET" and len(rest) == 2 and rest[0] == "items" and rest[1].isdigit():
                    item = stand_in.items.get(int(rest[1]))
                    return self.reply(200, item) if item else self.reply(404)
                if method == "GET" and rest == ["events"]:
                    return self.reply(200, stand_in.events)
                if method == "POST" and len(rest) == 2 and rest[0] == "events" and rest[1].isdigit():
                    item = stand_in.items.get(int(rest[1]))
                    if not item or not item["is_bookable"]:
                        return self.reply(403, {"description": "This resource cannot be booked."})
                    body = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"{}")
                    start, end = datetime.fromisoformat(body["start"]), datetime.fromisoformat(body["end"])
                    for event in stand_in.events:
                        if event["item_title"] == item["title"] and datetime.fromisoformat(event["start"]) < end and start < datetime.fromisoformat(event["end"]):
                            return self.reply(400, {"description": "Overlapping booking."})
                    event = {"id": len(stand_in.events) + 101, "title": body.get("title", "Untitled"), "start": body["start"], "end": body["end"], "userid": 1, "item_title": item["title"]}
                    stand_in.events.append(event)
                    return self.reply(201, None, {"Location": f"{stand_in.url}/api/v2/event/{event['id']}"})
                return self.reply(404)

            def do_GET(self):
                self.handle_call("GET")

            def do_POST(self):
                self.handle_call("POST")

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self):
        self.server.shutdown()
