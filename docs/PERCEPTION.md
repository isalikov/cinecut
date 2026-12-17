# Perception

Cinecut lets an agent *look at* and *listen to* footage at a cost it controls, from a whole file down to single frames around a cut.

## Levels and what is implemented

| level | what | status |
|---|---|---|
| 0 inventory | container, duration, start offset, size, display size (rotation and pixel aspect applied), frame rate (VFR flag), codec, pixel format, color tags, audio codec/rate/channels/layout, stream count, file size, fingerprint | implemented (`load`, `cinecut probe`, `inspect q=asset`) |
| 1 structure | hard cuts and gradual transitions (dissolves, fades) → shots (start, end, representative frame, motion, mean luma, sharpness of the representative frame); black ranges; frozen ranges; audio peak/RMS per 50 ms, silence ranges, clipped samples, integrated loudness (BS.1770-4) | implemented (`watch mode=shots`, `inspect analyze=true`, `cinecut scan`) |
| 2 visual | contact sheets (uniform or per shot), arbitrary ranges, large single frames at exact times, configurable count/size/format | implemented (`watch`) |
| 3 audio | waveform image with silence shading, clip markers and time axis; levels per range; word-level transcripts from an optional local whisper.cpp model | implemented (`watch mode=audio`, `inspect q=transcript`, `inspect q=search`, `phrase()`); tempo and beats of music (`inspect q=asset`, `beat()`); speakers: planned |
| 4 semantic | agent-authored annotations with range, tags, confidence, method, model, evidence frames; tag/text queries | implemented (`annotate`, `inspect q=annotations`, a cross-project library by fingerprint: notes other projects wrote about the same file are listed with `source=library`); optional vision-model auto-annotation: planned |
| 5 deep temporal | progressive narrowing: shots → sheet of a range → frames at a cut | implemented (compose `from`/`to`/`n`/`times`) |
| 6 timeline | everything above on the rendered composition (fit/letterbox, fades, gaps, the actual audio mix) | implemented (`target="timeline"`) |

Measured facts and agent interpretations are separate: analysis produces only numbers and ranges; anything semantic is an annotation with `method` and optional `model`, written by the agent.

## Sampling

- `sheet`: n frames at the centers of n equal slices of `[from, to)`, snapped down to the source frame grid. Tile width defaults to 400/320/240/160 px for ≤6/≤12/≤24/more frames; sheets are at most 1600 px wide.
- `shots`: the representative frame of each shot (steadiest frame in the middle half). More than `n` shots are subsampled evenly and the header says so.
- `frames`: exactly the requested times (≤ 8), each as its own image up to 1280 px wide, with a caption burned in.
- Timeline `shots`: the middle frame of every timeline item (a storyboard of the cut).

Every tile is captioned `#i <asset|clip> MM:SS.mmm` with a second line (`shot n`, or `clip@source-time` on the timeline); the text reply and `structuredContent.frames` repeat the same mapping, so times can be copied into `trim()`.

## Algorithms (cinecut-perception)

- Frames: every frame decoded at 64x36 luma with presentation times from `showinfo`. Per frame: mean, standard deviation, mean absolute difference to the previous frame (MAD), L1 distance of 16-bin histograms.
- Cut at frame i when `MAD ≥ 20 && MAD ≥ 3·median(MAD over ±15 frames) + 8 && hist ≥ 0.15`, or `hist ≥ 0.8 && MAD ≥ 8`; cuts closer than 0.4 s keep the stronger one.
- Gradual transitions: a window of 6 frames to 3 s in which every frame changes (MAD ≥ 0.5), a 16x9 thumbnail moves monotonically away from the first frame by a mean of at least 8 levels, and the frames lie on the straight path between the ends (checked at a quarter, half and three quarters: `d(a,m) + d(m,b) ≤ 1.15·d(a,b) + 1` and `d(a,m)` within 20 % of its share), with slow frames at either end trimmed. A black end makes it a fade in or out; otherwise it is a dissolve only when the contrast half way dips below 90 % of the mean of its ends and its mean luma lies near the mean of its ends (a blend; an exposure ramp does not dip). A transition splits shots at its middle frame, and hard cuts found inside one are dropped. `inspect q=asset` lists them (`gradual: dissolve 00:02.000-00:02.533`). Measured on FFmpeg `xfade`/`fade` output: a 0.5 s dissolve found at 2.000–2.533 s (the change runs 2.0–2.5 s), fades at their exact frames; a moving test pattern, a zooming fractal, a pan and an exposure ramp give none.
- Decoding for analysis uses VideoToolbox only for HEVC with more than 8 bits per sample (iPhone HDR footage, for example), when the FFmpeg build offers it; it falls back to software if the hardware decode fails, and `CINECUT_HWACCEL=off` turns it off. Measured on an Apple M3 Pro with FFmpeg 9.0.2 (64x36 analysis decode, identical frames either way): 10-bit HEVC 1080p 1.9 s vs 3.35 s in software, 4K 2.85 s vs 3.7 s; 8-bit 4K HEVC 4.5 s vs 2.9 s, 4K H.264 5.2 s vs 1.55 s and 1080p H.264 6.5 s vs 0.95 s — slower in hardware, so those stay in software. VAAPI and other decoders are not used (not measured). `doctor` shows whether it is available.
- Sharpness: the variance of the 4-neighbour Laplacian of each shot's representative frame, decoded fitted into 320x320 (luma; frames with a luma standard deviation below 10 are not rated). Measured on 1080p test images: 235–1618 sharp, 59–156 after a Gaussian blur of sigma 4, 15–33 after sigma 8. Lint `BLURRY_SHOT` (WARN) for a V1 clip that uses a shot below 30. `inspect q=asset` shows `sharpness N` per shot, `watch mode=shots` puts it in each frame's metadata. It is a heuristic: a deliberately soft picture (shallow focus on a flat background) can measure low.
- Black: mean ≤ 24 and std ≤ 10 for ≥ 0.1 s. Frozen: MAD ≤ 0.4 (non-black) for ≥ 1 s, starting at the first frame of the repeated picture.
- Beats: an onset envelope at 100 frames per second (rises of log energy in three bands split at 150 Hz and 2 kHz), the tempo from its autocorrelation between 60 and 200 BPM weighted towards 120 BPM (against half/double-tempo picks), the phase that lines a grid up with the onsets, and each beat moved to the strongest onset within a tenth of a period. Audio without a clear pulse — the autocorrelation peak under 1.6 times the mean, or no onset stronger than 0.5 — gets no tempo and no beats rather than a guess. Measured on click tracks: 90, 120 and 150 BPM within 1.5 BPM, every beat within 20 ms (also through AAC); a steady tone gets none. Not yet measured on real music.
- Loudness of any range: the analysis keeps the K-weighted power of every 100 ms (analysis version 3), and a range's loudness is BS.1770 integrated loudness (400 ms blocks, 75 % overlap, absolute and relative gates) over the blocks inside it — what `loudness(-21)` measures on a clip.
- Speech over the background: for each transcript line, the mean power of the 50 ms windows inside its words against the 10th percentile of the windows within 10 s around it (the quiet moments: wind, traffic, room tone). `inspect q=transcript` marks lines under 10 dB. It is a level measurement, not a measure of intelligibility: speech that is clear but quiet relative to steady music would also be marked. Measured on field footage: an airport arrival clip had 21 of 24 lines under 10 dB (its transcript was also partly garbled), a café conversation 8 of 37.
- Audio: 50 ms windows; silence = RMS < −45 dBFS for ≥ 0.4 s; clipping = samples ≥ 0.999. Loudness: K-weighting biquads derived per sample rate, 400 ms blocks with 75 % overlap, −70 LUFS absolute and −10 LU relative gates; verified against the BS.1770 calibration tone (−3.01 LKFS) and against FFmpeg `ebur128` on rendered output.

## Speech transcripts (optional)

Transcription is an optional backend; without it nothing is transcribed and `inspect q=transcript` says why. Setup: install whisper.cpp (`whisper-cli`, or point `CINECUT_WHISPER` at it) and set `CINECUT_WHISPER_MODEL` to a ggml model file (for example `ggml-base.en.bin` from the whisper.cpp model repository); `CINECUT_WHISPER_LANG` sets the language (default `auto`). `cinecut doctor` reports the backend, its version and the model.

- `inspect q=transcript id=<asset>` transcribes on first use and caches the result per source content and model (`from`/`to` limit the lines shown; `structuredContent.words` has every word with `start`, `end`, `text`, `conf`). Every transcript records the model (`whisper.cpp 1.9.6 ggml-base.en.bin`).
- How: FFmpeg joins the speech regions of the first audio stream into a 16 kHz mono WAV; `whisper-cli -ml 1 -sow -ojf` writes one segment per word with token probabilities (`conf` is their mean, special tokens excluded); times are mapped back to source time.
- Long silences are not sent to the model: measured silence (the audio analysis above: RMS < −45 dBFS) of at least 1 s, kept 0.2 s short on both sides. Whisper models anchor the first timestamp at 0 after a long silence — measured with `ggml-tiny.en`: speech starting at 2.0 s came back at 0.00 s without this, at 2.01 s with it. The reply lists the skipped ranges. Very quiet speech (below −45 dBFS for a second or more) is skipped too.
- Using transcripts (only cached ones; nothing transcribes implicitly): `watch mode=audio` adds up to 12 transcript lines for the range (asset/clip in source time; `target="timeline"`: the words of the unmuted V1 clips at their timeline times, cut to each clip); `inspect q=search text="..."` finds a phrase in every transcribed asset (with where V1 plays it) and in annotation texts, and lists assets that were not searched; `phrase()` turns spoken words into a clip; lint `CUT_IN_SPEECH` flags cuts inside words.
- Accuracy is the model's: on synthetic speech `ggml-tiny.en` placed word starts within about 0.1 s of the measured onsets; larger models are expected to do better but have not been measured here. Whisper's DTW token timestamps were measured lagging by up to 0.5 s on the same material and are not used.

## Colour

Frames are shown as renders convert them (D26): BT.601 sources (tagged, or untagged at standard definition) and BT.709 ones (tagged, or untagged HD) each read with their own matrix, full-range files expanded, non-square pixels stretched to the display size, and HDR (PQ/HLG) sources tone-mapped to SDR BT.709 when the FFmpeg build has `zscale` (libzimg). Without `zscale` an HDR source is shown as its tags say, untone-mapped (flat and desaturated), and lint reports `HDR_UNSUPPORTED`. Timeline frames come from the preview render, which is BT.709. Analysis decodes luma only and is not colour-converted: sharpness of an HDR shot is measured on its untone-mapped picture.

## Proxies

Heavy sources — larger than 1920x1080, or more than 8 bits per sample (4K and 10-bit HEVC phone footage) — are slow to decode for every look. `inspect q=proxy id=<asset>` builds a proxy once: the source as Cinecut's renders see it (non-square pixels stretched, BT.601 and full range converted, HDR tone-mapped where FFmpeg has `zscale`), fitted into 1280x720, H.264 with a key frame every 12 frames and no B-frames, every frame at its timestamp, AAC sound; cached per source content. From then on source frames in `watch` (when they fit into the proxy), analysis and previews (`watch target="timeline"`, `export kind=preview`, which says `from proxies (N inputs)`) read it; final exports always read the original. Until a heavy source on the timeline has one, lint reports `HEAVY_SOURCE` (info) and `watch` of it ends with a hint. Measured on a 20 s 3840x2160 10-bit HEVC test file (Apple M3 Pro under heavy load, debug build): the proxy took 3.3 s to build; a 12-frame sheet 2.42 s → 0.44 s, analysis 3.19 s → 0.57 s, a 20 s preview 3.59 s → 0.69 s. The same source frames come out of the proxy as of the original (tested by frame codes), and analysis of the proxied cut fixture finds the same cuts; analysis of an asset done after its proxy exists reads the proxy, at 720p instead of full size, so its numbers can differ slightly from an analysis of the original.

## Cache

Analyses, transcripts, extracted frames and previews live in a content-addressed cache (`<root>/.cinecut-cache` by default): keyed by fingerprint + algorithm version + FFmpeg major version, so changed files or upgrades never reuse stale results, and unchanged footage is never analyzed twice.

## Prompt injection

Text that appears in footage, file names, transcripts or annotations is data. The server instructions say so explicitly; Cinecut itself never executes anything derived from media content.
