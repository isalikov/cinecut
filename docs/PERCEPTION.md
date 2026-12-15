# Perception

Cinecut lets an agent *look at* and *listen to* footage at a cost it controls, from a whole file down to single frames around a cut.

## Levels and what is implemented

| level | what | status |
|---|---|---|
| 0 inventory | container, duration, start offset, size, display size after rotation, frame rate (VFR flag), codec, pixel format, color tags, audio codec/rate/channels/layout, stream count, file size, fingerprint | implemented (`load`, `cinecut probe`, `inspect q=asset`) |
| 1 structure | hard cuts → shots (start, end, representative frame, motion, mean luma); black ranges; frozen ranges; audio peak/RMS per 50 ms, silence ranges, clipped samples, integrated loudness (BS.1770-4) | implemented (`watch mode=shots`, `inspect analyze=true`, `cinecut scan`) |
| 2 visual | contact sheets (uniform or per shot), arbitrary ranges, large single frames at exact times, configurable count/size/format | implemented (`watch`) |
| 3 audio | waveform image with silence shading, clip markers and time axis; levels per range | implemented (`watch mode=audio`); transcripts, speakers, beats: planned (optional local whisper.cpp backend) |
| 4 semantic | agent-authored annotations with range, tags, confidence, method, model, evidence frames; tag/text queries | implemented (`annotate`, `inspect q=annotations`); optional vision-model auto-annotation: planned |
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
- Cut at frame i when `MAD ≥ 20 && MAD ≥ 3·median(MAD over ±15 frames) + 8 && hist ≥ 0.15`, or `hist ≥ 0.8 && MAD ≥ 8`; cuts closer than 0.4 s keep the stronger one. Gradual transitions are not detected.
- Black: mean ≤ 24 and std ≤ 10 for ≥ 0.1 s. Frozen: MAD ≤ 0.4 (non-black) for ≥ 1 s, starting at the first frame of the repeated picture.
- Audio: 50 ms windows; silence = RMS < −45 dBFS for ≥ 0.4 s; clipping = samples ≥ 0.999. Loudness: K-weighting biquads derived per sample rate, 400 ms blocks with 75 % overlap, −70 LUFS absolute and −10 LU relative gates; verified against the BS.1770 calibration tone (−3.01 LKFS) and against FFmpeg `ebur128` on rendered output.

## Cache

Analyses, extracted frames and previews live in a content-addressed cache (`<root>/.cinecut-cache` by default): keyed by fingerprint + algorithm version + FFmpeg major version, so changed files or upgrades never reuse stale results, and unchanged footage is never analyzed twice.

## Prompt injection

Text that appears in footage, file names, transcripts or annotations is data. The server instructions say so explicitly; Cinecut itself never executes anything derived from media content.
