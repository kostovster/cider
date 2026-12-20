#!/bin/sh
# Stands in for `ciderd fingerprint --span-ms <ms> -- <file>`: runs <file> as
# the child's script. Never written by a test, so its exec never meets a
# write handle another test's fork still holds.
exec sh "$5"
