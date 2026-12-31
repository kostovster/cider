Small videos of a test picture (64x36, 5 frames a second, 10 seconds) and a
tone, for the tests that run ffprobe and ffmpeg (`cargo xtask test:media`).
Every text in them was written for cider.

text.mkv      four SubRip tracks: English for the deaf, which only its title
              says, English, Bulgarian, and a forced English one; Turkish sound
              before the English one
sdh.mkv       one English track, for the deaf by flag and title
movtext.mp4   one English track as MP4 files carry them
packed.mkv    one English track packed with zlib
captions.mkv  captions in the picture and no track of them
surround.mkv  4 seconds of six channels: a 440 Hz tone on the centre one, noise
              on the five others
nothing.mkv   a picture and sound without a language
paused.mkv    20 seconds of English sound, a tone that rests from the twelfth
              second to the thirteenth

`make-samples.sh` writes all of them anew, with captions.py beside it; it needs
a full ffmpeg, mkvmerge and Python 3, and is run by hand.
