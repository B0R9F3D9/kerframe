# Offline audio fixture

`offline-tones.mp4` contains two synthetic mono AAC tones at 48 kHz.
The first stream starts at zero; the second starts after the first one-second window.
Tests read the checked-in fixture through the linked FFmpeg libraries.

To regenerate it with FFmpeg 8:

```sh
ffmpeg -hide_banner -loglevel error -nostdin -n \
  -f lavfi -i 'sine=frequency=997.25:sample_rate=48000:duration=5.1' \
  -itsoffset 1.25 -f lavfi -i 'sine=frequency=433.5:sample_rate=48000:duration=3.0' \
  -map 0:a:0 -map 1:a:0 -c:a aac -b:a 32k -map_metadata -1 \
  -fflags +bitexact -flags:a +bitexact -movflags +faststart offline-tones.mp4
```
