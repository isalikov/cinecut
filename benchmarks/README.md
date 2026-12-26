# Benchmarks

## Engine performance (measured)

`benchmarks/run.py` measures probing, analysis, contact sheets, evaluation and rendering on the synthetic demo media (`scripts/make_demo_media.sh`). Every figure is measured; medians of 3 runs where noted.

Results, 2026-12-15 — Apple M3 Pro (12 logical CPUs), macOS 27.0, FFmpeg 9.0.2 (Homebrew), Rust 1.100.1, release build:

| measurement | result |
|---|---:|
| binary size (`target/release/cinecut-core`, incl. the 420 KB font; re-measured after P3.2, 1.77 MB at v0.1) | 2.63 MB |
| probe 4 files (cold cache, median of 3) | 353 ms |
| scan: decode + analyze 1,563 frames + audio (cold) | 1.21 s (1,287 frames/s) |
| scan again (analysis cached) | 153 ms |
| 12-frame contact sheet, cold / warm frame cache | 922 ms / 123 ms (177 KB JPEG) |
| eval a 4-clip timeline script (process start to saved project) | 146 ms |
| preview render, 13 s timeline at 640x360 (incl. verification) | 0.79 s (16.4x realtime) |
| final render, 13 s at 1280x720 libx264 crf 18 (incl. verification) | 2.74 s (4.7x realtime) |
| peak RSS, max over cinecut-core + FFmpeg children: probe / scan / sheet / preview / final | 22 / 130 / 85 / 243 / 576 MB |
| MCP `tools/list` schema, o200k tokens (tiktoken, `benchmarks/schema_tokens.py`) | 1,462 (eval 761, inspect 237, watch 214, export 157, tx 95) |

The schema figure was re-measured in P12.5 (drawings and effects; 1,446 after P11.2, 1,421 after P11.1, 1,345 after P7.2, 1,324 after P7.1, 1,310 after P5.4, 1,303 after P5.3, 1,307 after P5.2, 1,296 after P4.3 and P5.1, 1,289 after P4.2, 1,293 after P4.1, 1,252 after P3.3, 1,243 after P3.2, 1,198 after P2.2, 1,153 after P2.1, 1,115 after P1.3, 1,110 after P1.2, 1,089 after P1.1, 1,042 at v0.1). `benchmarks/schema_tokens.py` serializes `tools/list` as compact JSON, as clients receive it, and counts o200k tokens.

Peak memory comes from `getrusage` and is dominated by FFmpeg encode/decode; the Rust process itself streams frames and samples and holds only per-frame statistics.

Correctness checks performed alongside (not timings): golden-frame and audio-frequency integration tests; output loudness equals FFmpeg `ebur128` (−14.9 LUFS on the demo export); BS.1770 calibration tone reads −3.01 LKFS.

## Agent efficiency (not yet measured)

No comparison against an agent using raw FFmpeg has been run. Protocol for when it is:

- Tasks: trim+concatenate; montage from 4+ sources; remove silences from dialogue; find and cut a described visual moment; interview + B-roll; subtitles; music-synced montage; repair an intentionally broken timeline.
- Arms: (a) Cinecut MCP tools; (b) shell + `ffmpeg`/`ffprobe` with the same footage and an image viewer tool.
- Metrics: completion (verified by frame/duration/stream checks and a human or model judge), total tokens, schema tokens, tool calls, failed calls, correction cycles, wall time, time to first preview, temporal accuracy of cuts against reference annotations.
- Footage: properly licensed real-world clips with reference annotations; synthetic fixtures only for technical checks.
- Report hardware, software versions, model ids, settings, and raw transcripts (`cinecut-core mcp --log`).
