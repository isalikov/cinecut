#!/usr/bin/env bash
# Generate a reproducible set of synthetic "raw footage" for the Cinecut demo.
#
# The clips are made with FFmpeg's built-in test sources, so they are license-free and
# deterministic. They are not real-world footage: they exercise technical behaviour
# (cuts, black, slates, clipping, silence, mixed rates/sizes/orientation) and give an agent
# visually distinct material to look at and choose from.
#
#   alpha.mp4    1280x720 30fps 20s  black [0,1.5) -> SMPTE slate + 1 kHz tone [1.5,3.5) -> fractal zoom + chord
#   bravo.mp4   1920x1080 25fps 15s  drifting colour gradients + ambience; silence [6,8)
#   charlie.mp4  1280x720 23.976 12s cellular-automaton "life" + 440 Hz tone, hard-clipped from 8 s
#   delta.mov    720x1280 30fps  10s  portrait perlin-noise texture, no audio
#
# Usage: scripts/make_demo_media.sh [OUT_DIR]   (default: demo/media)
set -euo pipefail
OUT="${1:-demo/media}"
mkdir -p "$OUT"
FF=(ffmpeg -nostdin -hide_banner -loglevel error -y)
VENC=(-c:v libx264 -preset veryfast -crf 20 -pix_fmt yuv420p)
AENC=(-c:a aac -b:a 160k)

"${FF[@]}" \
  -f lavfi -i "color=c=black:s=1280x720:r=30:d=1.5" \
  -f lavfi -i "smptehdbars=s=1280x720:r=30:d=2" \
  -f lavfi -t 16.5 -i "mandelbrot=s=1280x720:r=30:start_scale=3:end_scale=0.02" \
  -f lavfi -i "anullsrc=r=48000:cl=stereo:d=1.5" \
  -f lavfi -i "sine=f=1000:sample_rate=48000:d=2" \
  -f lavfi -i "aevalsrc=0.25*sin(2*PI*220*t)+0.18*sin(2*PI*277.18*t)+0.15*sin(2*PI*329.63*t):s=48000:d=16.5" \
  -filter_complex "[0:v][1:v][2:v]concat=n=3:v=1:a=0,format=yuv420p[v];[4:a]aformat=channel_layouts=stereo[t];[5:a]aformat=channel_layouts=stereo[m];[3:a][t][m]concat=n=3:v=0:a=1[a]" \
  -map "[v]" -map "[a]" "${VENC[@]}" "${AENC[@]}" "$OUT/alpha.mp4"

"${FF[@]}" \
  -f lavfi -i "gradients=s=1920x1080:r=25:d=15:speed=0.02:n=5" \
  -f lavfi -i "anoisesrc=color=pink:amplitude=0.12:sample_rate=48000:d=15" \
  -filter_complex "[1:a]volume=enable='between(t,6,8)':volume=0,aformat=channel_layouts=stereo[a]" \
  -map 0:v -map "[a]" "${VENC[@]}" "${AENC[@]}" -shortest "$OUT/bravo.mp4"

"${FF[@]}" \
  -f lavfi -i "life=s=320x180:r=24000/1001:mold=10:ratio=0.2:death_color=#102030:life_color=#f0c040,scale=1280:720:flags=neighbor" \
  -f lavfi -i "sine=f=440:sample_rate=44100:d=12" \
  -filter_complex "[1:a]volume=enable='gte(t,8)':volume=24dB,alimiter=limit=1:level=0,aformat=channel_layouts=stereo[a]" \
  -map 0:v -map "[a]" -t 12 "${VENC[@]}" "${AENC[@]}" "$OUT/charlie.mp4" 2>/dev/null || \
"${FF[@]}" \
  -f lavfi -i "life=s=320x180:r=24000/1001:mold=10:ratio=0.2:death_color=#102030:life_color=#f0c040,scale=1280:720:flags=neighbor" \
  -f lavfi -i "aevalsrc=clip(if(gte(t\,8)\,4\,0.4)*sin(2*PI*440*t)\,-1\,1):s=44100:d=12" \
  -map 0:v -map 1:a -t 12 "${VENC[@]}" "${AENC[@]}" "$OUT/charlie.mp4"

"${FF[@]}" \
  -f lavfi -i "perlin=s=720x1280:r=30:octaves=4:persistence=0.6:xscale=0.004:yscale=0.004:tscale=0.3,format=yuv420p,hue=h=30*t" \
  -t 10 "${VENC[@]}" -an "$OUT/delta.mov"

ls -l "$OUT"
