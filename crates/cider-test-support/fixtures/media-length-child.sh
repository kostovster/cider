#!/bin/sh
# Stands in for `ciderd media-length -- <file>` where a test cannot run the
# binary: answers the milliseconds after the `length=` a test ended the file
# with (none after it: no length), and 100 minutes for any other file.
stated=$(tail -c 64 -- "$3" | grep -a -o 'length=[0-9]*$')
[ -n "$stated" ] || stated=length=6000000
printf %s "${stated#length=}"
