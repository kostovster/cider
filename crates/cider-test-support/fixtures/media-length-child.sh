#!/bin/sh
# Stands in for `ciderd media-length -- <file>` where a test cannot run the
# binary: does what the `length=` a test ended the file with says, and answers
# 100 minutes for any other file.
end=$(tail -c 64 -- "$3" | grep -a -o 'length=[0-9a-z]*$')
case "$end" in
  "") printf 6000000 ;;
  length=garbled) printf 'no length' ;;
  length=panic) kill -ABRT $$ ;;
  length=failure)
    echo asked >> "$3.asked"
    exit 1
    ;;
  length=hang)
    : > "$3.hangs"
    exec sleep 120
    ;;
  *) printf %s "${end#length=}" ;;
esac
