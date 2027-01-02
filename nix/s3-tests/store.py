"""A store whose answer depends on the object's name, for answers.sh. usage: store.py <port>"""

import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs


PARTS = 1000  # In each page of a list.


def part(number, etag="e"):
    checksum = "<ChecksumCRC32>AAAAAA==</ChecksumCRC32>"
    return f"<Part><PartNumber>{number}</PartNumber><ETag>{etag}</ETag><Size>68</Size>{checksum}</Part>"


class Store(BaseHTTPRequestHandler):
    kept = b""
    protocol_version = "HTTP/1.1"

    def date_time_string(self, timestamp=None):
        return "Sat, 01 Jan 2000 00:00:00 GMT"

    def answer(self):
        path, _, query = self.path.partition("?")
        name = path.split("/")[-1]
        if "uploadId=" in query:
            return self.multipart(name, parse_qs(query))
        if name == "kept" or (name, self.command) == ("stall", "PUT"):  # Has what was last PUT there.
            if self.command == "PUT":
                Store.kept = self.rfile.read(int(self.headers["Content-Length"]))
            return self.send(200, Store.kept)
        if name == "stall" and self.command == "GET":  # Sends half, then waits for seal to leave.
            self.send_response(200)
            self.send_header("Content-Length", str(len(Store.kept)))
            self.end_headers()
            self.wfile.write(Store.kept[: len(Store.kept) // 2])
            self.connection.recv(1)
            self.close_connection = True
            return self.log_message("seal left a download")
        if name == "cut":  # Says it succeeded, but not all of what it says arrives.
            self.close_connection = True
            self.send_response(200)
            self.send_header("Content-Length", "100")
            self.end_headers()
            self.wfile.write(b"<InitiateMultipartUploadResult>")
            return
        if name == "drop":
            self.rfile.read(int(self.headers["Content-Length"]))
            self.close_connection = True
            return
        if name == "failed":  # As S3 can, after it began to answer.
            return self.send(200, b"<Error><Code>InternalError</Code></Error>")
        if name == "planted":  # An upload ID that only some readers of XML would take.
            planted = f"<!--<UploadId>planted.{'07' * 16}</UploadId>-->"
            tag = "InitiateMultipartUploadResult"
            xml = f"\ufeff<{tag}>{planted}<UploadId>x</UploadId></{tag}>"
            return self.send(200, xml.encode())
        if name == "101":
            self.send_response(101)
            self.send_header("Connection", "Upgrade")
            self.send_header("Upgrade", "other")
            return self.end_headers()
        if name == "hop":
            self.send_response(404)
            self.send_header("Connection", "X-Listed")
            for header in ("X-Listed", "Upgrade", "Trailer", "Proxy-Authenticate"):
                self.send_header(header, "hop")
            self.send_header("Content-Length", "0")
            return self.end_headers()
        if name == "form":
            self.rfile.read(int(self.headers["Content-Length"]))
            is_form = self.headers["Content-Type"] == "multipart/form-data; boundary=b"
            return self.send(200 if is_form else 400)
        if name == "412":  # Answers before it reads the body, of which it must not get all.
            self.send(412)
            time.sleep(0.5)  # For seal to read that.
            self.close_connection = True
            left = int(self.headers["Content-Length"])
            try:
                while data := self.rfile.read1():
                    left -= len(data)
            except ConnectionResetError:
                pass
            return self.log_message("seal left an upload" if left else "got all of an upload")
        self.rfile.read(int(self.headers.get("Content-Length", 0)))
        self.send(int(name))

    def multipart(self, name, query):
        """Completes an upload, or lists its parts: one, or for some names, a list without an end."""
        if b"Checksum" in self.rfile.read(int(self.headers.get("Content-Length", 0))):
            return self.send(400)
        checksum = "<ChecksumCRC32>AAAAAA==</ChecksumCRC32><ChecksumType>COMPOSITE</ChecksumType>"
        if self.command == "POST":
            tag = "CompleteMultipartUploadResult"
            answer = f"<ETag>e</ETag>{checksum}"
            if name == "cut":  # As above, but only the XML shows it.
                self.send_response(200)
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(f"<{tag}".encode())
                return
        else:
            tag = "ListPartsResult"
            marker = int(query.get("part-number-marker", ["0"])[0])
            if name == "endless":
                following = marker + PARTS
            elif name == "stuck":
                following = PARTS
            else:
                following = None
            if following is None:
                etag = "e" * 2000 if name == "huge" else "e"
                answer = f"<IsTruncated>false</IsTruncated><NextPartNumberMarker/>{part(1, etag)}"
            else:
                parts = "".join(part(marker + i + 1) for i in range(PARTS))
                marker = f"<NextPartNumberMarker>{following}</NextPartNumberMarker>"
                answer = f"<IsTruncated>true</IsTruncated>{marker}{parts}"
        self.send(200, f"<{tag}>{answer}</{tag}>".encode())

    def send(self, status, body=b""):
        self.send_response(status)
        self.send_header("ETag", '"e"')
        self.send_header("x-amz-checksum-crc32", "AAAAAA==")
        if b"<ListPartsResult" in body:  # What seal writes isn't in this.
            self.send_header("Content-Type", "application/xml; charset=utf-7")
            self.send_header("Content-Encoding", "gzip")
        self.send_header("Content-Length", str(len(body) if self.command != "PUT" else 0))
        self.end_headers()
        if self.command in ("GET", "POST"):
            self.wfile.write(body)

    do_GET = do_HEAD = do_PUT = do_DELETE = do_POST = answer


ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), Store).serve_forever()
