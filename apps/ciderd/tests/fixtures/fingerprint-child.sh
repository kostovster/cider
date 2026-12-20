#!/bin/sh
# Stands in for `ciderd fingerprint --span-ms <ms> -- <file>` in ciderd's own
# tests, which cannot run the binary: answers for <dir>/music/<path> with the
# print the test wrote at <dir>/prints/<path>, and fails where it wrote none.
exec cat "${5%%/music/*}/prints/${5#*/music/}"
