# Verification and benchmarks

## What the tests check

- Frame accuracy: integration tests render real timelines and read back the source frame number encoded in each output frame (golden frames), the source identity, and the per-segment audio frequency.
- Titles: an integration test reads the pixel inside a title's box frame by frame — absent the frame before, alpha 0 on the first fade frame, 0.5 half way, fully drawn to its last frame, absent after — at the position the shared layout computes, and a range render that starts inside the fade continues it.
- Overlays: integration tests read the frame code of a full-frame cutaway on V2 (blue source frames 30–44 on timeline frames 15–29, red before and after), measure its tone in the mix (and its absence when muted), read the pixel of a half-size, half-transparent picture in picture frame by frame through its alpha fade (also in a range that starts inside the fade), check that V3 draws over V2 and that crop removes the cropped half, and check lint for a picture leaving the frame and for overlapping items.
- Speed: integration tests read the frame code of a 2x clip (every second source frame) and a 0.5x clip (every frame twice), measure that the sound keeps its pitch and level, and check that ranges starting inside a sped clip, or inside a 25 fps clip in a 30 fps timeline, show exactly the full render's frames; music and overlays at speed are checked the same way.
- Trim edits: an integration test reads the frame codes on both sides of the cut after `roll`, `slip`, `trim_in` and `trim_out`.
- Split: an integration test renders a sped clip with fades and a volume ramp and an overlay with keyed scale before and after `split()` and finds the same frame codes, pixels and levels.
- Keyframes: an integration test measures a −20→0 dB volume ramp along its way (−33.1/−28.1/−23.1/−18.1 dB on a −18.1 dB tone) and the box position, size and blend of a picture in picture with keyed scale, position and opacity on its key frames and half way, also in a range that starts inside the keys.
- Look of text: classic titles hash to the pixels 0.4.1 drew; letters with and without a shadow are the same pixels in the same place, the shadow falls to nothing before the image edge; collections draw the chosen face; rendered files are read back for the clean style (title and subtitles alike) and font files (the bundled Regular from a file equals `weight="regular"`, a changed file is drawn and flagged, a missing one is an error).
- Subtitles: burned-in cues are checked pixel by pixel on their first and last frames, the SRT/VTT export is compared byte for byte (also for a range), and transcript cues are checked to follow a re-trim.
- Loudness targets: an export with `project(loudness=-14)` measures −14.0 LUFS with FFmpeg's own `ebur128` (independent of Cinecut's analyzer); peaks are held at −1 dBFS, range renders get the whole timeline's gain, and a target the limiter cannot reach is reported by lint.
- Dissolves: integration tests read the frame code before, inside and after a dissolve (the midpoint is a red/blue blend, the frame count is the sum minus the overlap), measure the audio crossfade (both tones −6 dB at its midpoint), and render ranges that start or end inside a dissolve.
- Music on A2: integration tests measure each tone of the rendered mix separately (Goertzel): the bed starts at its sample position at the requested level, V1 keeps its level, linear fades read −6 dB at their midpoint, and a range render that starts inside a fade continues it.
- Every render is probed after encoding (frame count, duration, size, rate, audio stream); a render that does not match the plan is deleted and reported, never moved into place.
- Integrated loudness matches FFmpeg's `ebur128` filter on the demo output (−14.9 LUFS both).
- Transcripts: a stub `whisper-cli` in CI checks what whisper.cpp receives (16 kHz mono, long silences removed) and that word times map back to source time; with a real model (`CINECUT_WHISPER_MODEL`) a test finds the words of synthetic speech and the first word where the speech starts, after 2 s of silence, and `phrase("lazy dog")` selects exactly those words. A mock backend tests `phrase()`, `CUT_IN_SPEECH`, transcript lines in `watch` (including timeline times on a rendered preview) and search.
- Colour: integration tests read rendered pixels of an anamorphic source (720x576 at 64:45 fills a 1024x576 frame), a BT.601 source, an untagged HD source, a full-range source and a title over them (each converted to BT.709; outputs tagged BT.709, limited range), and of PQ and HLG sources tone-mapped on V1 and as an overlay (CI runs this on Ubuntu, whose FFmpeg has `zscale`; elsewhere `HDR_UNSUPPORTED` is checked); `watch` frames of the same sources match the render.
- MCP: protocol tests drive `cinecut mcp` over stdio like a client — the `initialize` versions and stateless 2026-07-28 requests (`server/discover`, caching hints, `-32022` for another version), tool errors, cancelling a 4K render (no partial output, no response for it), and `inspect` plus a source frame answered within 0.2 s during a 4K export while an `eval` waits for it.
- History: a second engine on the same project file undoes, redoes and rolls back what the first did; the stored states stay under a size cap with no leftover files; a project file changed outside Cinecut brings back only its checkpoints.
- Distribution: every release tag builds and smoke-tests (`--version`, `spec time`) the binaries for macOS arm64 and x86_64 (the latter cross-built and also run under Rosetta), Linux x86_64 and aarch64 (static musl) and Windows x86_64; `install.sh` was run in clean Ubuntu 24.04 containers for a source build, a release download (checksum-checked), a corrupted checksum (stops, nothing installed) and a missing release (falls back to the source build), with stub `claude`/`codex` CLIs recording the registration; shellcheck runs in CI.
- Renders in parts: with the input limit lowered, a timeline whose cuts, dissolve, title and music bed cross the part boundaries renders in three FFmpeg runs whose joined file matches the one-run render at every frame and in the decoded sound (largest sample difference below 0.001), the last clip after a dissolve is heard to the end (FFmpeg 6.1 had silenced it when picture and sound shared a run); previews and loudness gains go the same way.
- Grading: an integration test renders a colour through each grade control, a `.cube` LUT (a red/blue swap, full and half mix), a graded overlay and a grade of the whole frame, and compares the pixels with Cinecut's own arithmetic applied to the ungraded render (within 4 levels); a changed or missing LUT is an error.
- Audio tracks: beds on A2 and A3 overlap with a crossfade; the rendered mix has each tone at −18.1 dB alone and both at −6 dB half way through the crossfade, a range starting there continues both fades, and OTIO/FCPXML keep the tracks apart.
- Proxies: source frames from a proxy carry the same frame codes as from the original, analysis through a proxy finds the fixture's cuts at 2, 3 and 5 s, previews read proxies and say so while exports do not, and heavy sources get the hint until they have one.
- Ducking: a −12 dB bed with `duck=-12db` measures −42.1 dB under V1, −30.1 dB in a pause and −36.1 dB half way up a ramp, also in a range render; with a transcript it ducks under the words only.
- Beats: click tracks at 90, 120 and 150 BPM give their tempo within 1.5 BPM and every beat within 20 ms (also through AAC, where `beat()` of a bed placed at 1 s puts its third beat at 2.0 s); a steady tone gets no beats.
- Transitions: dips, wipes and slides render the expected colours at a quarter and the middle of the overlap (a dip is linear and its last outgoing frame is black or white), with the same frame counts as a dissolve.
- Easing: an eased volume ramp measures −33.75/−20/−6.25 dB of gain at a quarter, half and three quarters (within 0.7 dB), `hold` keeps its level, and a split inside the ramp keeps the same levels; an overlay on `ease_in` keys is a quarter of the way across at half the time.
- Part cache: a second unchanged preview takes every part picture and sound from the cache; after shortening one clip only the parts around it are rendered again, and the joined preview has every frame where it belongs.
- Field fixes: a sheet of a long timeline renders single frames and close frames one range, the audio watch of a range shows timeline times; read-only roots are read but never written and the refusal names the fix; likely hallucinated words (credit phrases, loops, over-long words) are dropped; render runs fit the machine and resource failures are recognised.
- Anchors: music, a title and an overlay placed at start(b)+0.5s, end(a)-1s and start(b) move with a V1 trim, stay with ANCHOR_LOST when the clip leaves V1, and a whole-edit script run twice with replace gives the same timeline; a script file rebuilt with replace drops removed clips and titles and keeps annotations.
- Loudness targets: clips at −30 and −24 LUFS measure within 0.6 LU on the rendered file (a clip's own −9 dB replaced), a click track held under its peak limit; speech over background measured at 20 dB and 4 dB on synthetic levels; TEXT_HEAVY at 50 % burned subtitles and not at 20 % or for sidecar-only subtitles.
- Config file: `CINECUT_*` lines are parsed (quotes, `export`, comments; other keys ignored), and the installer run in a clean home writes the footage folder and the speech settings that `cinecut doctor` then reads.
- 232 tests (`cargo test --workspace`, also run in Ubuntu 24.04 + FFmpeg 6.1 via `scripts/ci_linux.sh`), clippy with `-D warnings`, rustfmt.

## Benchmarks (measured)

Apple M3 Pro, macOS 27.0, FFmpeg 9.0.2, release build, synthetic demo media (`scripts/make_demo_media.sh`). Reproduce with `benchmarks/run.py`.

| measurement | result |
|---|---:|
| binary size (`target/release/cinecut`, stripped, thin LTO, incl. 1.67 MB of fonts; re-measured after P11.1: 3.60 MB in 0.4.1) | 4.97 MB |
| probe 4 files (cold cache) | 353 ms |
| scan: decode + analyze 1,563 frames + audio (cold) | 1.21 s (1,287 frames/s) |
| 48-frame sheet of a 60 s 1080p H.264 file (GOP 250), cold; one seek per frame before P6.1 | 0.85–0.9 s (3.1–3.75 s) |
| 12-frame contact sheet, cold / warm frame cache | 922 ms / 123 ms |
| eval a 4-clip timeline (process start to saved project) | 146 ms |
| preview render of a 13 s timeline at 640x360, verified | 0.79 s (16.4x realtime) |
| final render, 13 s at 1280x720 libx264 crf 18, verified | 2.74 s (4.7x realtime) |
| MCP tool schemas (`tools/list`, o200k) | 1,421 tokens |
| 20 s 4K 10-bit HEVC (debug build, loaded machine): proxy build; 12-frame sheet, analysis, 20 s preview without → with the proxy | 3.3 s; 2.42 → 0.44 s, 3.19 → 0.57 s, 3.59 → 0.69 s |

The render rows were measured before renders ran picture and sound in separate FFmpeg runs (P9.1); an A/B of the final render on a heavily loaded machine showed no measurable difference (medians 4.3 s before, 3.8 s after, very noisy). They will be re-measured on an idle machine.

No agent-efficiency comparison against raw FFmpeg has been run yet; the protocol for it is in [benchmarks/README.md](benchmarks/README.md).
