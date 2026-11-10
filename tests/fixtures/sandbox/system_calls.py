"""Tries the system calls that no sandbox allows, and prints what came of each one.

Only makes sockets, and connects none of them. For leases, it uses this file itself.
"""

import ctypes
import errno
import mmap
import os
import platform
import signal

libc = ctypes.CDLL(None, use_errno=True)
X86 = platform.machine() == "x86_64"
# On x86_64 and on aarch64.
NUMBERS = {
    "socket": (41, 198),
    "socketpair": (53, 199),
    "fcntl": (72, 25),
    "io_uring_setup": (425, 425),
    "io_uring_enter": (426, 426),
    "io_uring_register": (427, 427),
    "add_key": (248, 217),
    "request_key": (249, 218),
    "keyctl": (250, 219),
    "userfaultfd": (323, 282),
}
FAMILIES = {"UNIX": 1, "INET": 2, "INET6": 10, "NETLINK": 16, "PACKET": 17, "VSOCK": 40}
STREAM, RAW = 1, 3
SESSION_KEYRING = 2**64 - 3


def call(name, *arguments):
    number = NUMBERS[name][0 if X86 else 1]
    result = libc.syscall(ctypes.c_long(number), *map(ctypes.c_ulong, arguments))
    return "works" if result >= 0 else errno.errorcode[ctypes.get_errno()]


for name, family in FAMILIES.items():
    kind = RAW if name == "NETLINK" else STREAM
    print(f"socket {name}: {call('socket', family, kind, 0)}")
# The system looks only at the lower half of the number.
print(f"socket VSOCK and more: {call('socket', 1 << 32 | FAMILIES['VSOCK'], STREAM, 0)}")
pair = ctypes.create_string_buffer(8)
for name in ["UNIX", "VSOCK"]:
    result = call("socketpair", FAMILIES[name], STREAM, 0, ctypes.addressof(pair))
    print(f"socketpair {name}: {result}")

# Without the filter, each of these would find a mistake in its arguments, or work.
print(f"io_uring_setup: {call('io_uring_setup', 1, 0)}")
print(f"io_uring_enter: {call('io_uring_enter', 2**32 - 1, 0, 0, 0, 0, 0)}")
print(f"io_uring_register: {call('io_uring_register', 2**32 - 1, 0, 0, 0)}")
print(f"keyctl: {call('keyctl', 0, SESSION_KEYRING, 0)}")
print(f"add_key: {call('add_key', 0, 0, 0, 0, SESSION_KEYRING)}")
print(f"request_key: {call('request_key', 0, 0, 0, 0)}")
# Only for the program itself, which every kernel allows.
print(f"userfaultfd: {call('userfaultfd', 1)}")

# The owner of a file may ask for these, also if it is open only for reading.
file = os.open(__file__, os.O_RDONLY)
SETLEASE, SETDELEG = 1024, 1040
# Neither flags nor a type, which means one for reading.
delegation = ctypes.create_string_buffer(8)
print(f"lease: {call('fcntl', file, SETLEASE, 0)}")
print(f"lease and more: {call('fcntl', file, 1 << 32 | SETLEASE, 0)}")
print(f"delegation: {call('fcntl', file, SETDELEG, ctypes.addressof(delegation))}")
print(f"flags: {call('fcntl', file, 3, 0)}")

if X86:
    # getpid as a 32-bit program asks for it: mov eax, 20; int 0x80; ret
    code = mmap.mmap(-1, mmap.PAGESIZE, prot=mmap.PROT_READ | mmap.PROT_WRITE | mmap.PROT_EXEC)
    code.write(b"\xb8\x14\x00\x00\x00\xcd\x80\xc3")
    getpid = ctypes.CFUNCTYPE(ctypes.c_int)(ctypes.addressof(ctypes.c_char.from_buffer(code)))
    child = os.fork()
    if child == 0:
        libc.prctl(4, 0, 0, 0, 0)  # PR_SET_DUMPABLE: no report about a crash.
        os._exit(0 if getpid() > 0 else 1)
    status = os.waitpid(child, 0)[1]
    ended = signal.Signals(os.WTERMSIG(status)).name if os.WIFSIGNALED(status) else "works"
    print(f"32 bits: {ended}")
else:
    print("32 bits: SIGSYS")
