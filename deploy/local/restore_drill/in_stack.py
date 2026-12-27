"""Runs inside the stack's mock-product container, as `python3 -c`, with one JSON request on stdin.

`{"key": PATH}` answers the 32 key bytes the dstack simulator derives at PATH, in hex, as the
service derives its keys. `{"url", "method", "headers", "body"}` makes that HTTP request on the
compose network and answers its status, headers, and body.
"""

import http.client
import json
import socket
import sys
import urllib.error
import urllib.request


class Dstack(http.client.HTTPConnection):
    def connect(self) -> None:
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.connect("/run/dstack/dstack.sock")


def derived_key(path: str) -> str:
    connection = Dstack("dstack")
    connection.request(
        "POST",
        "/GetKey",
        json.dumps({"path": path, "purpose": "", "algorithm": "secp256k1"}),
        {"Content-Type": "application/json"},
    )
    response = connection.getresponse()
    if response.status != 200:
        sys.exit(f"GetKey answered {response.status}")
    key = str(json.loads(response.read())["key"])
    if len(bytes.fromhex(key)) != 32:
        sys.exit("the derived key is not 32 bytes")
    return key


def call(url: str, method: str, headers: dict[str, str], body: str) -> dict[str, object]:
    request = urllib.request.Request(url, body.encode() or None, headers, method=method)
    try:
        response = urllib.request.urlopen(request, timeout=10)
    except urllib.error.HTTPError as error:
        response = error
    with response:
        return {
            "status": response.status,
            "headers": {name.lower(): value for name, value in response.headers.items()},
            "body": response.read().decode(),
        }


arguments = json.load(sys.stdin)
print(json.dumps(derived_key(arguments["key"]) if "key" in arguments else call(**arguments)))
