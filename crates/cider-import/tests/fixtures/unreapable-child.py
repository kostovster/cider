#!/usr/bin/env python3
# Stands in for a child stuck in a read that its disk never answers: once killed
# it is not reaped until `<file>.let-go` exists, or for 20 seconds. A helper
# traces it, and the end of a traced process is its tracer's until that is gone.
# `<file>.hangs` holds its process id once that is so.
import ctypes
import os
import sys
import time

ANY_TRACER = (0x59616D61, ctypes.c_ulong(-1).value)
PTRACE_SEIZE = 0x4206

file = sys.argv[-1]
libc = ctypes.CDLL(None, use_errno=True)
libc.ptrace.argtypes = [ctypes.c_long, ctypes.c_long, ctypes.c_void_p, ctypes.c_void_p]
libc.ptrace.restype = ctypes.c_long
libc.prctl(ANY_TRACER[0], ctypes.c_ulong(ANY_TRACER[1]), 0, 0, 0)
child = os.getpid()
if os.fork() == 0:
    os.close(1)
    if libc.ptrace(PTRACE_SEIZE, child, None, None) != 0:
        sys.exit(os.strerror(ctypes.get_errno()))
    with open(file + ".writing", "w") as pid:
        pid.write(str(child))
    os.rename(file + ".writing", file + ".hangs")
    until = time.monotonic() + 20
    while not os.path.exists(file + ".let-go") and time.monotonic() < until:
        time.sleep(0.01)
    os._exit(0)
time.sleep(120)
