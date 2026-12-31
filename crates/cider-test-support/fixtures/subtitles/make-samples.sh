#!/bin/sh
# Writes the videos of this folder anew. Run by hand, on a machine with a full
# ffmpeg, mkvmerge (mkvtoolnix) and Python 3; README.txt says what each holds.
set -eu
cd "$(dirname "$0")"
made=$(mktemp -d)
trap 'rm -rf "$made"' EXIT

run() {
  ffmpeg -nostdin -v error -y -fflags +bitexact "$@"
}

# subtitle <name> <first line> <second line>
subtitle() {
  printf '1\n00:00:01,000 --> 00:00:03,500\n%s\n\n2\n00:00:05,000 --> 00:00:08,000\n%s\n' \
    "$2" "$3" > "$made/$1.srt"
}

subtitle plain 'The ferry leaves at <i>nine</i>.' 'Then we have an hour.'
subtitle deaf 'MARA: The ferry leaves at nine.' '[a horn blows]
Then we have an hour.'
subtitle bulgarian 'Фериботът тръгва в девет.' 'Значи имаме един час.'
subtitle forced 'HARBOR OFFICE' 'CLOSED'

run -f lavfi -i testsrc2=size=64x36:rate=5:duration=10 -c:v libx264 -bf 0 -g 50 \
  -crf 40 -pix_fmt yuv420p -x264-params slices=1 -flags:v +bitexact "$made/picture.h264"
picture() {
  run -r 5 -i "$made/$1.h264" -c copy "$made/$1.mkv"
}
picture picture

# sound <name> <pitch>
sound() {
  run -f lavfi -i "sine=frequency=$2:sample_rate=8000:duration=10" -c:a aac -b:a 8k \
    -flags:a +bitexact "$made/$1.mka"
}
sound low 220
sound high 440

run -i "$made/picture.mkv" -i "$made/low.mka" -i "$made/high.mka" \
  -i "$made/plain.srt" -i "$made/deaf.srt" -i "$made/bulgarian.srt" -i "$made/forced.srt" \
  -map 0:v -map 1:a -map 2:a -map 4:s -map 3:s -map 5:s -map 6:s -c copy -c:s srt \
  -metadata:s:a:0 language=tur -metadata:s:a:1 language=eng \
  -metadata:s:s:0 language=eng -metadata:s:s:0 title='English (SDH)' \
  -metadata:s:s:1 language=eng -metadata:s:s:2 language=bul -metadata:s:s:3 language=eng \
  -disposition:s:0 0 -disposition:s:1 0 -disposition:s:2 0 -disposition:s:3 forced text.mkv

run -i "$made/picture.mkv" -i "$made/high.mka" -i "$made/deaf.srt" -map 0:v -map 1:a -map 2:s \
  -c copy -c:s srt -metadata:s:a:0 language=eng -metadata:s:s:0 language=eng \
  -metadata:s:s:0 title='SDH' -disposition:s:0 hearing_impaired sdh.mkv

run -i "$made/picture.mkv" -i "$made/high.mka" -i "$made/plain.srt" -map 0:v -map 1:a -map 2:s \
  -c copy -c:s mov_text -metadata:s:a:0 language=eng -metadata:s:s:0 language=eng movtext.mp4

mkvmerge --quiet --deterministic cider --output packed.mkv "$made/picture.mkv" \
  --language 0:eng --compression 0:zlib "$made/plain.srt"

python3 captions.py "$made/picture.h264" "$made/captioned.h264" 5
picture captioned
run -i "$made/captioned.mkv" -i "$made/high.mka" -map 0:v -map 1:a -c copy \
  -metadata:s:a:0 language=eng captions.mkv

# A tone on the centre channel, noise on the five others.
run -i "$made/picture.mkv" -f lavfi \
  -i "sine=frequency=440:sample_rate=16000:duration=4" -f lavfi \
  -i "anoisesrc=sample_rate=16000:amplitude=0.5:duration=4:seed=1" -filter_complex \
  '[2:a]asplit=5[l][r][b][x][y];[l][r][1:a][b][x][y]join=inputs=6:channel_layout=5.1:map=0.0-FL|1.0-FR|2.0-FC|3.0-LFE|4.0-BL|5.0-BR[a]' \
  -map 0:v -map '[a]' -c:v copy -c:a aac -b:a 96k -t 4 -metadata:s:a:0 language=eng \
  -flags:a +bitexact surround.mkv

run -i "$made/picture.mkv" -i "$made/high.mka" -map 0:v -map 1:a -c copy nothing.mkv

run -i "$made/picture.mkv" -f lavfi \
  -i "sine=frequency=440:sample_rate=8000:duration=20,volume=0:enable='between(t,12,13)'" \
  -map 0:v -map 1:a -c:v copy -c:a aac -b:a 8k -metadata:s:a:0 language=eng \
  -flags:a +bitexact paused.mkv
