#!/bin/sh
# Stands in for `ciderd fingerprint --span-ms <ms> -- <file>`: marks <file> as
# asked for, in <file>.asked beside it, and answers no fingerprint.
: > "$5.asked"
exit 1
