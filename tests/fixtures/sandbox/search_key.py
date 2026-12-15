"""Looks for a key of the test in the keyring of its session. Prints why it is not
there, or `found`. Ends with 1, so that the test gets to see that."""

import ctypes
import errno
import platform
import sys

SEARCH, SESSION_KEYRING = 10, -3
libc = ctypes.CDLL(None, use_errno=True)
keyctl = 250 if platform.machine() == "x86_64" else 219
key = libc.syscall(keyctl, SEARCH, SESSION_KEYRING, b"user", b"ai-agent-manager-test", 0)
print("found" if key >= 0 else errno.errorcode[ctypes.get_errno()])
sys.exit(1)
