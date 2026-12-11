#!/usr/bin/env bash
# Original CI fixture inspired by the E5 composition: crisp graphics, a soft
# layer, a moving foreground and held intervals. No app, fonts or external art.
set -euo pipefail

ffmpeg -nostdin -hide_banner -loglevel error -filter_complex_threads 1 \
    -f lavfi -i 'color=0x16213c:s=1920x1080:r=30,drawgrid=w=96:h=96:t=1:c=0x384664' \
    -f lavfi -i 'color=0x4657A3:s=640x320:r=30,drawbox=x=22:y=22:w=596:h=276:t=3:c=0x8494e3,gblur=sigma=7' \
    -f lavfi -i 'color=0xf0cb67:s=240x144:r=30,drawbox=x=18:y=18:w=204:h=108:t=4:c=0x332424' \
    -f lavfi -i 'color=0xebeffa:s=448x104:r=30,drawbox=x=20:y=22:w=396:h=12:t=fill:c=0x2b395d,drawbox=x=20:y=50:w=260:h=8:t=fill:c=0x4a5a80,drawbox=x=20:y=70:w=308:h=8:t=fill:c=0x4a5a80' \
    -filter_complex "[0:v][1:v]overlay=x=142:y='680-240*min(t/2,1)'[bg];\
[bg][2:v]overlay=x='580+900*min(max(t-1,0)/2,1)':y='276+82*sin(2*t)'[mid];\
[mid][3:v]overlay=x=92:y='168-66*min(t,1)':enable='between(t,0.4,4.6)'[out]" \
    -map '[out]' -frames:v 150 -an -pix_fmt yuv420p \
    -color_range tv -colorspace bt709 -color_primaries bt709 -color_trc bt709 \
    -f yuv4mpegpipe "$1"
