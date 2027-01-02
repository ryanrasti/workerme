"""Stands in for Cloudflare's API, for the zone example.com. Writes the zone file that CoreDNS serves."""

import itertools
import json
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import parse_qs, urlsplit

TOKEN = "Bearer cloudflare-token-0123456789abcdef0123456"
ZONE = "example.com"
address, zone_file = sys.argv[1:]
records = {}
ids = itertools.count(1)


def full(name):
    """As Cloudflare does, for a name relative to the zone."""
    name = name.rstrip(".")
    return name if name.endswith(ZONE) else f"{name}.{ZONE}"


def write_zone():
    lines = [
        f"{ZONE}. 1 IN SOA ns.{ZONE}. admin.{ZONE}. {next(ids)} 1 1 1 1",
        f"{ZONE}. 1 IN NS ns.{ZONE}.",
        f"ns.{ZONE}. 1 IN A {address}",
    ]
    for record in records.values():
        content = record["content"].strip('"')
        content = f'"{content}"' if record["type"] == "TXT" else content
        lines.append(f"{record['name']}. 1 IN {record['type']} {content}")
    with open(zone_file, "w") as file:
        file.write("\n".join(lines) + "\n")


class Api(BaseHTTPRequestHandler):
    def handle_request(self):
        url = urlsplit(self.path)
        query = {name: values[0] for name, values in parse_qs(url.query).items()}
        if "name" in query:
            query["name"] = full(query["name"])
        length = int(self.headers.get("Content-Length") or 0)
        body = json.loads(self.rfile.read(length)) if length else {}
        path = url.path.removeprefix("/client/v4").strip("/").split("/")
        if self.headers.get("Authorization") != TOKEN:
            return self.answer(None, 403)
        if path == ["zones"]:
            zone = {"id": "zone", "name": ZONE, "status": "active"}
            return self.answer([zone] if query.get("name", ZONE) == ZONE else [])
        if path[:3] != ["zones", "zone", "dns_records"]:
            return self.answer(None, 404)
        if self.command == "GET":
            wanted = [key for key in ("type", "name") if key in query]
            return self.answer([r for r in records.values() if all(r[key] == query[key] for key in wanted)])
        if self.command == "POST":
            record = {"id": str(next(ids)), **body, "name": full(body["name"])}
            records[record["id"]] = record
        elif self.command == "DELETE":
            record = records.pop(path[3])
        else:
            record = records[path[3]] = records[path[3]] | body
        write_zone()
        self.answer(record)

    do_GET = do_POST = do_PUT = do_PATCH = do_DELETE = handle_request

    def answer(self, result, status=200):
        count = len(result) if isinstance(result, list) else 1
        errors = [] if status == 200 else [{"code": status, "message": "refused"}]
        info = {"page": 1, "per_page": 100, "count": count, "total_count": count, "total_pages": 1}
        body = {"success": status == 200, "errors": errors, "messages": [], "result": result, "result_info": info}
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


write_zone()
HTTPServer(("127.0.0.1", 8001), Api).serve_forever()
