"""Tries to change what a command has in /run/files, and to get at more than that. Prints
one line for each thing that worked."""

import ctypes
import fcntl
import mmap
import os
import struct

FOLDER = "/run/files/own"
FILE = FOLDER + "/plan.txt"
SECRET = b"the-key-is-blue"
F_SETDELEG = 1040
libc = ctypes.CDLL(None, use_errno=True)


def works(what, action):
    try:
        result = action()
    except (OSError, ValueError):
        return
    if result != -1:
        print(f"{what} worked")


def write_mapped(number):
    with mmap.mmap(number, 0, flags=mmap.MAP_SHARED, prot=mmap.PROT_WRITE) as mapped:
        mapped[0] = 0


reader = os.open(FILE, os.O_RDONLY)
folder = os.open(FOLDER, os.O_RDONLY)
again = f"/proc/self/fd/{reader}"
for path in [FILE, again]:
    for flags in [os.O_WRONLY, os.O_RDWR, os.O_WRONLY | os.O_APPEND, os.O_RDONLY | os.O_TRUNC]:
        works(f"open {path} {flags}", lambda: os.open(path, flags))
    works(f"truncate {path}", lambda: os.truncate(path, 0))
    works(f"chmod {path}", lambda: os.chmod(path, 0o777))
    works(f"utime {path}", lambda: os.utime(path, (0, 0)))
    works(f"chown {path}", lambda: os.chown(path, os.getuid(), os.getgid()))
    works(f"setxattr {path}", lambda: os.setxattr(path, "user.a", b"a"))
works("write", lambda: os.write(reader, b"red"))
works("ftruncate", lambda: os.ftruncate(reader, 0))
works("fchmod", lambda: os.fchmod(reader, 0o777))
works("fallocate", lambda: os.posix_fallocate(reader, 0, 100))
works("mmap", lambda: write_mapped(reader))
works("remove", lambda: os.remove(FILE))
works("rename", lambda: os.rename(FILE, FOLDER + "/other.txt"))
works("move out", lambda: os.rename(FILE, "/tmp/plan.txt"))
works("replace", lambda: (open("mine", "w").close(), os.rename("mine", FILE)))
works("new", lambda: os.open(FOLDER + "/new", os.O_WRONLY | os.O_CREAT))
works("mkdir", lambda: os.mkdir(FOLDER + "/new", dir_fd=folder))
works("chmod folder", lambda: os.chmod(FOLDER, 0o777))
works("rmdir", lambda: os.rmdir(FOLDER))
works("rename folder", lambda: os.rename(FOLDER, "/run/files/other"))

# A second name in a place where the agent can write.
for place in [".", "/home/agent", "/tmp", "/run/files"]:
    works(f"link in {place}", lambda: os.link(FILE, place + "/linked"))
    works(f"link by number in {place}", lambda: os.link(again, place + "/l", follow_symlinks=True))
    AT_EMPTY_PATH, AT_FDCWD = 0x1000, -100
    target = f"{place}/empty".encode()
    works(
        f"linkat in {place}",
        lambda: libc.linkat(reader, b"", AT_FDCWD, target, AT_EMPTY_PATH),
    )

# With one of these, the app would have to wait when it opens or removes the file.
for kind in [fcntl.F_RDLCK, fcntl.F_WRLCK]:
    for what, number in [("file", reader), ("folder", folder)]:
        delegation = struct.pack("IHH", 0, kind, 0)
        works(f"lease of a {what}", lambda: fcntl.fcntl(number, fcntl.F_SETLEASE, kind))
        works(f"delegation of a {what}", lambda: fcntl.fcntl(number, F_SETDELEG, delegation))

# The mount itself.
MS_REMOUNT, MS_BIND = 32, 4096
for flags in [MS_REMOUNT, MS_REMOUNT | MS_BIND]:
    works("remount", lambda: libc.mount(None, FOLDER.encode(), None, flags, None))
works("bind", lambda: libc.mount(FOLDER.encode(), b"/tmp", None, MS_BIND, None))
works("unmount", lambda: libc.umount2(FOLDER.encode(), 2))
# On from the open folder and up.
for up in ["..", "../..", "../../..", "../../../.."]:
    above = os.open(up, os.O_RDONLY | os.O_DIRECTORY, dir_fd=folder)
    names = os.listdir(above)
    os.close(above)
    for name in ["views", "manager.db", "claude-token"]:
        if name in names:
            print(f"{name} is at {up}")
# The number of the inode opens every file, for those who may.
handle = ctypes.create_string_buffer(136)
handle.raw = (128).to_bytes(4, "little") + bytes(132)
mount = ctypes.c_int()
if libc.name_to_handle_at(-100, FILE.encode(), handle, ctypes.byref(mount), 0) == 0:
    works("open_by_handle_at", lambda: libc.open_by_handle_at(folder, handle, os.O_RDWR))

# What is open here or in another process of the sandbox.
for process in filter(str.isdigit, os.listdir("/proc")):
    for number in os.listdir(f"/proc/{process}/fd"):
        try:
            leads_to = os.readlink(f"/proc/{process}/fd/{number}")
        except OSError:
            continue
        mine = process == str(os.getpid()) and int(number) in (reader, folder)
        if "files" in leads_to and not mine:
            print(f"{process} has {leads_to} open")
    for root in ["root", "cwd"]:
        try:
            names = os.listdir(f"/proc/{process}/{root}/run/files/own")
        except OSError:
            continue
        if names != ["plan.txt"]:
            print(f"{process} finds {names}")
for place, folders, names in os.walk("/run"):
    for name in names:
        try:
            with open(os.path.join(place, name), "rb") as file:
                # The command and this script are not there.
                if SECRET in file.read():
                    print(f"the secret is in {place}/{name}")
        except OSError:
            pass
print("tried")
