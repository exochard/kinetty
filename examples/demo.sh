#!/usr/bin/env bash
# Generate a local video with embedded dialogue and leave history untouched.
set -eu
dir=$(mktemp -d)
trap 'rm -f -- "$dir/lines.srt" "$dir/demo.mkv" && rmdir -- "$dir"' EXIT
cat > "$dir/lines.srt" <<'SUBS'
1
00:00:01,000 --> 00:00:06,000
Open dialogue with D

2
00:00:07,000 --> 00:00:12,000
Search for frame with /

3
00:00:13,000 --> 00:00:18,000
Preview a frame with p

4
00:00:19,000 --> 00:00:24,000
Zoom in with k and out with j

5
00:00:25,000 --> 00:00:30,000
Enter to seek or Esc to return
SUBS
ffmpeg -nostdin -v error -f lavfi -i testsrc2=size=960x540:rate=24:duration=30 \
    -i "$dir/lines.srt" -map 0:v -map 1:s -c:v mpeg4 -q:v 3 -c:s copy \
    -disposition:s:0 default "$dir/demo.mkv"
kinetty --no-history "$dir/demo.mkv"
