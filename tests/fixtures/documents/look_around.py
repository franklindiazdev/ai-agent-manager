#!/usr/bin/python3 -I
"""In the place of MarkItDown: tells what a converter can see and do. The document has
the port of a server of this computer in it.
"""

import os
import socket
import sys

path = sys.argv[-1]
with open(path) as document:
    port = int(document.read())

print("arguments", *sys.argv[1:])
print("variables", *sorted(set(os.environ) - {"PWD", "TZ"}))
print("network", *[name for _, name in socket.if_nameindex()])
try:
    socket.create_connection(("127.0.0.1", port), timeout=5)
    print("reached the server")
except OSError as error:
    print("server:", error.strerror)

for file in [path, __file__]:
    try:
        open(file, "r+")
        print("can change", file)
    except OSError as error:
        print("change:", error.strerror)

# The name of the document, the token and the data of the app.
needles = [b"payroll", b"claude-token", b"manager.db"]


def report(place, content):
    for needle in needles:
        if needle in content:
            print(place, "has", needle.decode())


for process in filter(str.isdigit, os.listdir("/proc")):
    for name in ["environ", "cmdline", "mountinfo"]:
        try:
            with open(f"/proc/{process}/{name}", "rb") as file:
                report(f"/proc/{process}/{name}", file.read())
        except OSError:
            pass
    for number in os.listdir(f"/proc/{process}/fd"):
        try:
            opened = os.readlink(f"/proc/{process}/fd/{number}")
        except OSError:
            continue
        report(f"/proc/{process}/fd/{number}", opened.encode())

# The programs of the computer are in the others.
others = {"bin", "dev", "etc", "lib", "lib64", "proc", "usr"}
found = []
for folder, folders, files in os.walk("/"):
    if folder == "/":
        folders[:] = [name for name in folders if name not in others]
    found += [os.path.join(folder, name) for name in folders + files]
print(*sorted(found), sep="\n")
