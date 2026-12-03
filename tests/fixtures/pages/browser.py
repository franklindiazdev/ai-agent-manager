#!/usr/bin/env python3
"""Stands for Chrome in the tests. It speaks the part of its protocol that is needed.

What a page does is in `page.py` next to this file. By default it is one that is there at
once, with `html` in it. A test can define `navigate`, or any other command under its name,
such as `DOM_getDocument`. The events come in the order in which Chrome 146 sends them.

As in Chrome, a page has a clock of its own once the program has given it some time. From
then on it only goes when the program gives it more, and then as fast as it can. While
another page is on its way, Chrome does nothing for the one that it shows: it holds the
commands about it back until the other page is there, or will not come.
"""

import heapq
import itertools
import json
import os
import select
import sys
import textwrap
import time

HERE = os.path.dirname(os.path.abspath(__file__))
html = ""
number = itertools.count()
# What the scripts of the page do later, and the time on its clock, in milliseconds.
timers = []
clock = 0
# Whether the page has that clock already.
has_clock = False
# What comes from sites later, in reality.
arrivals = []
# The document that is shown, and the one that is on its way.
shown_loader = next_loader = None
# The command that is being answered, and those that wait for the page on its way.
current = {}
held = []
unread = b""


def keep(name, text):
    with open(os.path.join(HERE, name), "a") as file:
        file.write(text + "\n")


def send(message):
    message = json.dumps(message).encode() + b"\0"
    while message:
        message = message[os.write(4, message) :]


def event(method, session="S", **params):
    send({"method": method, "params": params, "sessionId": session})


def answer(**result):
    message = {"id": current["id"], "result": result}
    if "sessionId" in current:
        message["sessionId"] = current["sessionId"]
    send(message)


def refuse():
    send({"id": current["id"], "error": {"code": -32000, "message": "no"}})


def command():
    """The next command."""
    global unread
    while b"\0" not in unread:
        piece = os.read(3, 65536)
        if not piece:
            sys.exit()
        unread += piece
    message, unread = unread.split(b"\0", 1)
    message = json.loads(message)
    keep("commands", json.dumps(message))
    # As strict as Chrome: everything about the page belongs to its session, and the rest
    # to none, which is not the same as `null`.
    is_known = message["method"].split(".")[0] in ("Browser", "Target")
    if message.get("sessionId", "none") != ("none" if is_known else "S"):
        send({"id": message["id"], "error": {"code": -32600, "message": "no session"}})
        return command()
    return message


def write(text):
    global html
    html = text


def after(milliseconds, do):
    """Does something later, by the clock of the page."""
    heapq.heappush(timers, (clock + milliseconds, next(number), do))


def arrive(seconds, do):
    """Does something later, in reality."""
    heapq.heappush(arrivals, (time.monotonic() + seconds, next(number), do))


def follow():
    """Does what the next command says, or what is due before it."""
    global current
    if held and not next_loader:
        current = held.pop(0)
        return do_command()
    left = arrivals[0][0] - time.monotonic() if arrivals else None
    if left is not None and left <= 0:
        return heapq.heappop(arrivals)[2]()
    if b"\0" in unread or select.select([3], [], [], left)[0]:
        current = command()
        if next_loader and current["method"].startswith(("Emulation.", "DOM.")):
            held.append(current)
        else:
            do_command()


def do_command():
    globals()[current["method"].replace(".", "_")](current.get("params", {}))


# The parts of opening a page. `loader` stands for the document, `frame` for its place.


def asked(url, loader="L", frame="T"):
    global next_loader
    if frame == "T":
        next_loader = loader
    request = {"url": url}
    more = {"requestId": loader, "loaderId": loader, "frameId": frame}
    event("Network.requestWillBeSent", type="Document", request=request, **more)


def answered(url, status=200, kind="text/html", loader="L", frame="T", headers={}):
    response = {"url": url, "status": status, "mimeType": kind, "headers": headers}
    more = {"requestId": loader, "loaderId": loader, "frameId": frame}
    event("Network.responseReceived", type="Document", response=response, **more)


def failed(code, loader="L", canceled=False):
    global next_loader
    if canceled and loader == next_loader:
        next_loader = None
    more = {"requestId": loader, "canceled": canceled}
    event("Network.loadingFailed", type="Document", errorText=code, **more)


def shown(url, loader="L", frame="T", **more):
    global shown_loader, next_loader, clock
    if frame == "T":
        shown_loader, next_loader, clock = loader, None, 0
        timers.clear()
    url, mark, fragment = url.partition("#")
    if fragment:
        more["urlFragment"] = mark + fragment
    event("Page.frameNavigated", frame={"id": frame, "loaderId": loader, "url": url, **more})


def not_shown(url, loader="L"):
    shown("chrome-error://chromewebdata/", loader, unreachableUrl=url)


def there(loader="L", loads=True):
    """All of the document has arrived. If `loads`, so has everything that it needs."""
    event("Network.loadingFinished", requestId=loader)
    event("Page.domContentEventFired")
    if loads:
        event("Page.loadEventFired")
        event("Page.frameStoppedLoading", frameId="T")


def visit(url, status=200, kind="text/html", loader="L", headers={}, loads=True):
    """What follows from opening an address, up to a page that is there."""
    asked(url, loader)
    come(url, status, kind, loader, headers, loads)


def come(url, status=200, kind="text/html", loader="L", headers={}, loads=True):
    answered(url, status, kind, loader, headers=headers)
    if loader == "L":
        answer(frameId="T", loaderId=loader, isDownload=False)
    shown(url, loader)
    if has_clock:
        # Not even its text is read while its clock stands still.
        after(0, lambda: there(loader, loads))
    else:
        there(loader, loads)


def lead_on(url, loader="M", seconds=0.1, then=lambda: None, **more):
    """What `location = url` does. `then` is the script of the other page."""

    def go():
        if next_loader == loader:
            come(url, loader=loader, **more)
            then()

    event("Page.frameScheduledNavigation", frameId="T", delay=0, url=url)
    asked(url, loader)
    event("Page.frameClearedScheduledNavigation", frameId="T")
    arrive(seconds, go)


def fetch(seconds, then=lambda: None, name="fetch", frame="T", kind="Fetch", url="x"):
    """Asks for something that comes after some time, or never. The page can only use it
    when its clock goes."""

    def finish():
        event("Network.responseReceived", type=kind, response={"status": 200}, **more)
        event("Network.loadingFinished", requestId=name)
        after(0, then)

    more = {"requestId": name, "loaderId": shown_loader, "frameId": frame}
    event("Network.requestWillBeSent", type=kind, request={"url": url}, **more)
    if seconds is not None:
        arrive(seconds, finish)


def connect(script, name="socket"):
    """A script with this address opens a WebSocket. Only that address tells whose it is."""
    stack = {"callFrames": [{"url": script, "functionName": "connect"}]}
    initiator = {"type": "script", "stack": stack}
    event("Network.webSocketCreated", requestId=name, url="ws://x/", initiator=initiator)


def dialog(kind):
    """Shows a dialog. The page stands still until it is answered."""
    dialogs = []
    globals()["Page_handleJavaScriptDialog"] = lambda params: (answer(), dialogs.append(params))
    event("Page.javascriptDialogOpening", type=kind, message="Hello", url="x")
    while not dialogs:
        follow()
    return dialogs[0]["accept"]


def navigate(url):
    visit(url)


def Emulation_setVirtualTimePolicy(params):
    global clock, has_clock
    assert params["policy"] == "advance"
    has_clock = True
    answer()
    loader = shown_loader
    end = clock + params["budget"]
    while timers and timers[0][0] <= end:
        clock, _, do = heapq.heappop(timers)
        do()
        if shown_loader != loader:
            # For the document before, nothing comes any more.
            return
    clock = end
    event("Emulation.virtualTimeBudgetExpired")


def Page_stopLoading(params):
    if next_loader:
        failed("net::ERR_ABORTED", next_loader, canceled=True)
    answer()
    # A page that has not loaded until now never does.
    event("Page.frameStoppedLoading", frameId="T")


def Page_navigate(params):
    navigate(params["url"])


def Target_createTarget(params):
    answer(targetId="T")


def Target_attachToTarget(params):
    answer(sessionId="S")


def DOM_getDocument(params):
    answer(root={"nodeId": 1, "nodeName": "#document"})


def DOM_getOuterHTML(params):
    answer(outerHTML=html)


def done(params):
    answer()


Browser_setDownloadBehavior = Page_enable = Network_enable = done


keep("arguments", json.dumps(sys.argv[1:]))
with open(os.path.join(HERE, "page.py")) as file:
    exec(textwrap.dedent(file.read()))
while True:
    follow()
