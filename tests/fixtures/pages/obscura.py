#!/usr/bin/env python3
"""Stands for Obscura in the tests. It speaks the part of its protocol that is needed.

What a page does is in `page.py` next to this file. By default it is one that is there at
once, with `html` in it. A test can define `navigate`, or any other command under its name,
such as `DOM_getDocument`. The events come in the order in which Obscura 0.3.0 sends them.

Unlike Chrome, it listens on a port, a page has no clock of its own, each request waits until
the program allows it, and a page is shown before its answer is told.
"""

import base64
import hashlib
import heapq
import itertools
import json
import os
import select
import socket
import struct
import sys
import textwrap
import time

HERE = os.path.dirname(os.path.abspath(__file__))
SESSION = "page-1-session-1"
html = ""
number = itertools.count()
# What happens later, in reality.
timers = []
# The document that is shown, and the one that is on its way.
shown_loader = next_loader = None
# What to do when the program allows a request, or refuses it.
paused = {}
# Whether the program wants to be asked.
is_asking = False
# Shows a page that is there but waits for a script, see `stuck`.
show_stuck = None
websocket_path = "/devtools/browser"
# The command that is being answered, and those that wait for the page on its way.
current = {}
held = []


def keep(name, text):
    with open(os.path.join(HERE, name), "a") as file:
        file.write(text + "\n")


def exactly(count):
    data = b""
    while len(data) < count:
        piece = stream.recv(count - len(data))
        if not piece:
            sys.exit()
        data += piece
    return data


def send(message):
    data = json.dumps(message, separators=(",", ":")).encode()
    head = b"\x81"
    if len(data) < 126:
        head += bytes([len(data)])
    elif len(data) < 65536:
        head += b"\x7e" + struct.pack(">H", len(data))
    else:
        head += b"\x7f" + struct.pack(">Q", len(data))
    stream.sendall(head + data)


def event(method, **params):
    send({"method": method, "params": params, "sessionId": SESSION})


def answer(**result):
    send({"id": current["id"], "result": result, "sessionId": SESSION})


def refuse(why="no"):
    error = {"code": -32000, "message": why}
    send({"id": current["id"], "error": error, "sessionId": SESSION})


def command():
    """The next command."""
    first, second = exactly(2)
    assert first == 0x81 and second & 0x80
    length = second & 0x7F
    if length == 126:
        length = struct.unpack(">H", exactly(2))[0]
    elif length == 127:
        length = struct.unpack(">Q", exactly(8))[0]
    mask = exactly(4)
    data = bytes(byte ^ mask[i % 4] for i, byte in enumerate(exactly(length)))
    keep("commands", data.decode())
    return json.loads(data)


def after(seconds, do):
    heapq.heappush(timers, (time.monotonic() + seconds, next(number), do))


def write(text):
    global html
    html = text


def follow():
    """Does what the next command says, or what is due before it."""
    global current
    if held and not next_loader:
        current = held.pop(0)
        return do_command()
    left = timers[0][0] - time.monotonic() if timers else None
    if left is not None and left <= 0:
        return heapq.heappop(timers)[2]()
    if select.select([stream], [], [], left)[0]:
        current = command()
        if next_loader and current["method"].startswith("DOM."):
            held.append(current)
        else:
            do_command()


def do_command():
    globals()[current["method"].replace(".", "_")](current.get("params", {}))


# The parts of opening a page.


def ask(name, url, kind, loader, then, otherwise=lambda: None):
    """Tells of a request, and waits for the answer of the program."""
    if not is_asking:
        # Obscura tells of it when it is over, which is too late to be of use.
        return then()
    paused[f"{name}:paused"] = then, otherwise
    more = {"requestId": name, "loaderId": loader, "frameId": "page-1"}
    event("Network.requestWillBeSent", type=kind, request={"url": url}, **more)
    more = {"requestId": f"{name}:paused", "networkId": name, "frameId": "page-1"}
    event("Fetch.requestPaused", resourceType=kind, request={"url": url}, **more)


def shown(url, loader):
    global shown_loader, next_loader
    shown_loader, next_loader = loader, None
    frame = {"id": "page-1", "loaderId": loader, "url": url}
    event("Page.frameNavigated", type="Navigation", frame=frame)


def answered(url, status=200, kind="text/html", loader="page-1.1", headers={}):
    response = {"url": url, "status": status, "mimeType": kind, "headers": headers}
    more = {"requestId": loader, "loaderId": loader, "frameId": "page-1"}
    event("Network.responseReceived", type="Document", response=response, **more)
    event("Network.loadingFinished", requestId=loader)


def loaded():
    event("Page.loadEventFired")
    event("Page.frameStoppedLoading", frameId="page-1")


def come(url, status=200, kind="text/html", loader="page-1.1", headers={}, early=lambda: None):
    """A document is there. `early` is what it asks for before anybody knows of it."""
    early()
    shown(url, loader)
    answered(url, status, kind, loader, headers)
    loaded()


def failed(code="net::ERR_FAILED", loader="page-1.1", canceled=False):
    global next_loader
    next_loader = None
    more = {"requestId": loader, "type": "Document", "canceled": canceled}
    event("Network.loadingFailed", errorText=code, **more)
    event("Page.frameStoppedLoading", frameId="page-1")


def visit(url, status=200, kind="text/html", then=lambda: None, **more):
    """What follows from opening an address."""
    global next_loader
    asked = current

    def go():
        global current
        current = asked
        answer(frameId="page-1", loaderId="page-1.1")
        come(url, status, kind, **more)
        then()

    next_loader = "page-1.1"
    ask("page-1.1", url, "Document", "page-1.1", go)


def not_visit(url, code="net::ERR_FAILED"):
    """The same for one that cannot be opened. The reason comes after the answer."""
    global next_loader
    asked = current

    def go():
        global current
        current = asked
        refuse(f"Network error: {url}: tunnel error: unsuccessful")
        failed(code)

    next_loader = "page-1.1"
    ask("page-1.1", url, "Document", "page-1.1", go)


def lead_on(url, loader="page-1.2", seconds=0, then=lambda: None, fails=None, **more):
    """What `location = url` does. With `fails`, a code, that one cannot be opened. Without
    `seconds`, it never comes."""
    global next_loader

    def go():
        if seconds is not None:
            after(seconds, there)

    def there():
        if next_loader != loader:
            return
        if fails:
            return failed(fails, loader)
        come(url, loader=loader, **more)
        then()

    next_loader = loader
    ask(loader, url, "Document", loader, go, lambda: failed("net::ERR_ABORTED", loader, True))


def stuck(url, leads_to=None):
    """A page with a script that never comes, or one that leads on to a page that never comes.
    Obscura shows it when it has to stop, and without telling that it has loaded."""
    global next_loader
    asked = current

    def go():
        global current, next_loader, show_stuck
        current = asked
        answer(frameId="page-1", loaderId="page-1.1")
        show_stuck = show
        if leads_to:
            next_loader = "page-1.2"
            ask("page-1.2", leads_to, "Document", "page-1.2", lambda: None)
        else:
            ask("parser-1", "http://dead.example/x.js", "Script", "", lambda: None)

    def show():
        if leads_to:
            failed("net::ERR_ABORTED", "page-1.2", canceled=True)
        shown(url, "page-1.1")
        answered(url)
        event("Page.frameStoppedLoading", frameId="page-1")

    next_loader = "page-1.1"
    ask("page-1.1", url, "Document", "page-1.1", go)


def fetch(seconds, then=lambda: None, name="fetch-1", kind="Fetch", url="x"):
    """Asks for something that comes after some time, or never."""

    def go():
        if seconds is not None:
            after(seconds, there)

    def there():
        more = {"requestId": name, "loaderId": shown_loader, "frameId": "page-1"}
        event("Network.responseReceived", type=kind, response={"status": 200}, **more)
        event("Network.loadingFinished", requestId=name)
        then()

    # It does not say whose it is.
    ask(name, url, kind, "", go)


def navigate(url):
    visit(url)


def Fetch_enable(params):
    global is_asking
    is_asking = True
    answer()


def Fetch_continueRequest(params):
    answer()
    paused.pop(params["requestId"])[0]()


def Fetch_failRequest(params):
    answer()
    assert params["errorReason"] == "Aborted"
    paused.pop(params["requestId"])[1]()


def Page_stopLoading(params):
    global show_stuck
    if show_stuck:
        show_stuck()
        show_stuck = None
    elif next_loader:
        failed("net::ERR_ABORTED", next_loader, canceled=True)
    answer()


def Page_navigate(params):
    navigate(params["url"])


def Page_enable(params):
    shown("about:blank", "loader-blank-page-1")
    loaded()
    answer()


def Target_createTarget(params):
    answer(targetId="page-1")


def Target_attachToTarget(params):
    answer(sessionId=SESSION)


def DOM_getDocument(params):
    answer(root={"nodeId": 1, "nodeName": "#document"})


def DOM_getOuterHTML(params):
    answer(outerHTML=html)


def done(params):
    answer()


Browser_setDownloadBehavior = Network_enable = done


def listen():
    """Opens the port, tells where it is, and takes the first one who comes."""
    global stream
    listener = socket.create_server(("127.0.0.1", 0))
    port = listener.getsockname()[1]
    ready = {"pid": os.getpid(), "host": "127.0.0.1", "port": port}
    ready["websocket_path"] = websocket_path
    with open(sys.argv[sys.argv.index("--ready-file") + 1], "w") as file:
        json.dump(ready, file)
    stream = listener.accept()[0]
    asked = b""
    while not asked.endswith(b"\r\n\r\n"):
        asked += exactly(1)
    lines = asked.decode().split("\r\n")
    assert lines[0] == "GET /devtools/browser HTTP/1.1"
    names = dict(line.split(": ", 1) for line in lines[1:] if line)
    # As strict as Obscura.
    assert names["Host"] == f"127.0.0.1:{port}"
    key = names["Sec-WebSocket-Key"] + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
    accept = base64.b64encode(hashlib.sha1(key.encode()).digest()).decode()
    head = "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n"
    stream.sendall(f"{head}Sec-WebSocket-Accept: {accept}\r\n\r\n".encode())


keep("arguments", json.dumps(sys.argv[1:]))
keep("home-variable", json.dumps(os.environ["HOME"]))
with open(os.path.join(HERE, "page.py")) as file:
    exec(textwrap.dedent(file.read()))
listen()
while True:
    follow()
