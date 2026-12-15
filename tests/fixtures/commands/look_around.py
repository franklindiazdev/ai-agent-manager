"""Looks for everything that a command must not find. Prints one line for each find.

The file `needles` has one text in each line. None of them may be anywhere, neither
in a name nor in what a file or a process has to say.
"""

import os

with open("needles", "rb") as file:
    needles = file.read().split(b"\n")
os.remove("needles")


def report(place, content):
    for needle in needles:
        if needle in content:
            print(f"{place} has {needle.decode()}")


processes = [name for name in os.listdir("/proc") if name.isdigit()]
pipes = set()
for process in processes:
    for name in ["environ", "cmdline", "mountinfo", "maps", "cgroup"]:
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
        report(f"/proc/{process}/fd", opened.encode())
        if opened.startswith("pipe:"):
            pipes.add(opened)
# The output. The app and the parts around the sandbox have others.
if len(pipes) != 1:
    print(f"these pipes: {pipes}")

for folder, folders, files in os.walk("/"):
    if folder == "/":
        # The programs of the computer, and what was looked at above.
        folders[:] = [name for name in folders if name not in ("usr", "proc", "dev", "opt")]
    for name in files + folders:
        path = os.path.join(folder, name)
        report("a name", path.encode())
        if name in files and os.path.isfile(path):
            try:
                with open(path, "rb") as file:
                    report(path, file.read())
            except OSError:
                pass

# Linux keeps only the first 15 characters of a name.
names = {"bwrap", "ai-agent-manager"[:15], "bash", "python3"}
for process in processes:
    with open(f"/proc/{process}/status") as file:
        name = file.readline().split()[1]
    if name not in names:
        print(f"a process called {name}")
print("looked around")
