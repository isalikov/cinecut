# Design decisions

Each entry: decision, why, trade-off. Newest last.

## D1. Lessons taken from Sculta (and what was not taken)

Sculta (wrong-nebula/sculta, GPL-3.0-or-later) was studied as an architectural reference only; no code was copied.

Adopted:
- **Tiny tool surface, language inside one tool.** Sculta's `eval/inspect/tx/export` with the spec embedded in the `eval` description keeps a whole domain in ~1k tokens. Cinecut keeps that shape and adds `watch`, because perception is the core of video editing.
- **Transactional eval with automatic rollback and strict mode.** A failed statement never leaves a half-edited project.
- **Delta-first observations** (`diff: +intro ~outro`) instead of dumping state, plus an explicit **staleness line** (`preview: stale (rev 3)`).
- **Progressive disclosure:** details in `inspect q=spec topic=...`.
- **Semantic selectors over indexed facts** (Sculta: `top_rim`; Cinecut: `shot(3)` from the shot index).
- **Deterministic lint with codes, object ids and ranges; silent when clean.**

Adapted:
- **Time is the hard part, not geometry.** Sculta's f64 is fine for meshes; Cinecut uses integer flicks and half-open ranges, frame quantization with ties-to-even, and cumulative sample counts.
- **The backend is a subprocess, not the kernel.** Sculta owns its kernel; Cinecut owns semantics/planning/verification and treats FFmpeg as a replaceable executor.
- **Verification is part of export.** Sculta reports invariants of a mesh it built; Cinecut must check what an external encoder produced, so every render is probed against the plan.

Rejected (after finding these problems in Sculta 0.4.x):
- Filesystem access open by default → Cinecut is rooted by default (`--root`, default cwd), fail-closed.
- Silent numeric "repairs" that change geometry without telling the agent → Cinecut never adjusts an edit silently; quantization rules are documented and visible in observations.
- Scalars shadowing selector keywords → Cine-Pipe forbids assigning built-in names and keeps selectors as functions/operations, not bare identifiers.
- Parse-and-evaluate without an AST → Cine-Pipe has a real AST with spans.
- Hash-map iteration order leaking into output → `BTreeMap` everywhere that reaches output.

## D2. Integer flicks as canonical time

705,600,000 ticks/s divides every common frame and sample duration, including NTSC rates, so conversions are exact; `i64` covers ±413 years. Alternative: per-object rationals — more general, but every operation needs gcd/normalization and overflow care. Trade-off: exotic rates round to the nearest flick (documented).

## D3. FFmpeg as a subprocess for v0.1

Simplest reliable option: no unsafe FFI, no build-time native deps, any FFmpeg build from 6.0 on works, crashes are isolated, cancellation is a kill. Costs: process start per operation (~10-30 ms), frame transfer through pipes, capability differences between builds (detected by `doctor`: version below the 6.0 minimum, encoders, filters). Bindings (`ffmpeg-next`), GStreamer and Rust-native decoders stay candidates for Milestone 5 behind the same `cinecut-media` interface.

## D4. Own MCP implementation instead of the Rust SDK

The protocol subset needed (stdio, initialize, tools/list, tools/call, cancellation, image content) is ~350 lines on `serde_json`; the official SDK brings an async runtime. Trade-off: protocol upgrades are manual. The 2026-07-28 "modern" protocol (`server/discover`, per-request metadata) is not implemented; the server answers `server/discover` with method-not-found, which the spec defines as the signal to fall back to `initialize`.

## D5. Perception computed in Rust from tiny decoded frames

Decoding at 64x36 luma and computing statistics in Rust (instead of FFmpeg `scdet`/`blackdetect` log parsing) makes the algorithms deterministic, testable without FFmpeg, and backend-independent. Sharpness (P6.3) is the Laplacian variance of a 320 px representative frame per shot, a cheap and common focus measure; the threshold was set from measurements on blurred test images and only warns. Gradual transitions (P6.2) were first planned as monotonic histogram drift; on test patterns with few distinct levels the 16-bin histogram jumped by 0.3–0.8 per frame inside a smooth blend, so the detector follows a 16x9 thumbnail instead and requires the frames to lie on the straight path between the ends, which a blend does and a camera move does not.

## D6. Labels drawn by Cinecut, not FFmpeg

`drawtext` needs libfreetype, which many FFmpeg builds (including the one this was developed on) lack. A built-in 5x7 bitmap font renders captions on sheets and frames with zero dependencies, legible for vision models after JPEG compression.

## D7. Project file = JSON, history in memory

Human-readable, diffable, versioned (`format`, `version`), backend-independent. Undo history is session-only; the project file is autosaved atomically after every change when a project path is bound. Trade-off: undo does not survive restarts (checkpoints could be persisted later).

## D8. Annotations live in the project

They are edit decisions and observations of this project, transactional with the edit. Since P6.4 every committed change is also mirrored into a library per source file (`<cache>/v1/media/<fingerprint>/notes.json`, entries tagged with the project), so another project that uses the same file sees them in `inspect q=annotations` as `source=library`; they stay read-only there (copy one with `annotate()` to make it part of the edit). The library is a convenience: a failed write never fails an edit.

## D9. Content-addressed cache with sampled fingerprints

Fingerprint = FNV-1a-64 over size + first/middle/last MiB. Fast on huge files, stable across copies. Not cryptographic; an edit confined to unsampled bytes with unchanged size is not detected (documented). Analysis keys include algorithm version and FFmpeg major version.

## D10. License: MIT

Chosen by the owner. Cinecut contains no Sculta code, so Sculta's GPL does not apply. FFmpeg is executed as a separate program, never linked; a distribution that ships an FFmpeg binary alongside Cinecut must comply with that binary's license (LGPL or GPL depending on its build flags).

## D11. Music on a positioned A2 track, sample-accurate, mixed without normalization

A music bed is placed by time (`Item::Placed { clip, at }`), not inserted into the magnetic V1: re-cutting the picture must not drag the music along, and beds usually start at a musical moment rather than at a cut. Beds play their exact source range in samples (no frame rounding) because audio edits are heard at sample resolution. The mix uses `amix` with `normalize=0`, so adding a bed never lowers V1 dialogue; the bed's level is explicit (`volume=`, default −18 dB). Fades are applied over the item's full length before a range render cuts it, so a range starting inside a fade continues it exactly. Trade-offs: one music track for now (overlapping beds are an error, no crossfades between beds), no ducking, and the summed mix can clip; the loudness target (P1.3) and lint are the guard.

## D12. Dissolves overlap their neighbours (no handles)

`dissolve(d)` overlaps the two clips by `d`: the next clip starts `d` before the previous one ends and the timeline gets `d` shorter, which is what FFmpeg's `xfade`/`acrossfade` do. The alternative — a dissolve centred on the cut that keeps the timeline length — needs `d/2` of source media beyond each trim (handles), so a trim at the very start or end of a file could not take a dissolve, and the agent would see frames it never chose. With the overlap model every frame in the cut comes from inside the clips' trims, and the only rule is that a clip is at least as long as its dissolves (`TRANSITION_TOO_LONG`; the plan's `NO_HANDLE` check is not needed). Trade-off: adding a dissolve moves everything after it `d` earlier (V1 is magnetic anyway); A2 music, which is positioned, does not move. Range renders never cut a dissolve: they render all of it and trim, so the blend keeps its exact progress.

## D13. Loudness: measure the mix in Rust, one gain for every render, a sample-peak limiter

The target is reached with a single gain computed from the integrated loudness of the whole timeline's mix, measured by Cinecut's BS.1770 analyzer on the same filter graph rendered to PCM (so `watch mode=audio` and the export agree, and the measurement is cached per mix). FFmpeg's `loudnorm` was not used: its single-pass mode adapts the gain over time (it changes the mix's dynamics) and its two-pass mode would need a second full decode anyway. Every render applies the same gain — range renders included — so a range sounds like that part of the export. Peaks are held at −1 dBFS by `alimiter` (`latency=1` keeps it in sync, `level=0` keeps it from re-normalizing). Because the mix is measured before encoding, codecs that drop energy (AAC's lowpass on noise-like material) can leave an export short; a final export that misses by more than 0.5 LU without touching the limiter is re-rendered once with the corrected gain. When the limiter is the cause, the export stays short and lint says so (`LOUDNESS_OFF_TARGET`) instead of limiting harder. Trade-offs: sample peak, not true peak; one corrective pass at most.

## D14. Transcripts: whisper.cpp as a subprocess, measured silence removed first

Speech recognition is an optional backend behind `Transcriber` in `cinecut-media`, like FFmpeg: the whisper.cpp CLI runs as a subprocess (no linking, no build-time dependency, any build and model work, cancellation is a kill). Without a configured model there is no transcript — never a guess. Transcripts belong to the source file (cached by content fingerprint and a key over backend version, model file fingerprint, language and format version), like analysis, not to the project. Whisper models place timestamps badly after long non-speech: with `ggml-tiny.en`, speech starting at 2.0 s after digital silence came back at 0.00 s. Cinecut therefore removes the silences it measured itself (RMS < −45 dBFS for ≥ 1 s, 0.2 s padding kept) before transcription and maps times back; on the same file the first word then came back at 2.01 s. Segment timestamps with one word per segment (`-ml 1 -sow`) are used; DTW token timestamps (`-dtw`, which also needs flash attention off) were measured lagging by up to 0.5 s and are not. Trade-off: speech quieter than −45 dBFS for a second or longer is not transcribed (the reply lists the skipped ranges).

## D15. Using transcripts never transcribes

`phrase()`, `inspect q=search`, the transcript lines of `watch mode=audio` and `CUT_IN_SPEECH` read cached transcripts only; transcription runs when the agent asks for it (`inspect q=transcript`). A language statement or a lint pass therefore never starts a model run that can take minutes, evaluation stays fast and deterministic, and "no transcript" is reported as such instead of being filled in. Matching works on the model's words, ignoring case and punctuation; when a phrase occurs more than once, `phrase()` requires `n=` rather than picking one. `CUT_IN_SPEECH` needs a cut to lie 50 ms inside a word, because word times are estimates (about 0.1 s measured with `ggml-tiny.en`).

## D16. Text: `ab_glyph` + one bundled OFL font, kerning from GPOS, no shaping engine

Titles and subtitles are rendered by Cinecut (not FFmpeg's `drawtext`, which many builds lack — D6) with `ab_glyph`, a pure-Rust rasterizer, and one embedded font: Inter 4.1 Bold (SIL OFL 1.1, 420 KB; Latin, Greek, Cyrillic; license in `assets/fonts/`). Bold reads best over arbitrary pictures, and one weight keeps the binary small; the font is embedded so a single binary renders identically everywhere. `ab_glyph` only reads the legacy `kern` table and Inter keeps its kerning in GPOS, so pairs like "AV" and "To" came out loose; Cinecut reads the GPOS `kern` pair adjustments itself through `ttf-parser` (already a dependency of `ab_glyph`). A full shaper (`rustybuzz`) was measured at +590 KB of binary and was not taken: its extra value (ligatures, mark positioning, Arabic/Indic shaping) needs fonts Cinecut does not ship. Trade-offs: no complex scripts or right-to-left text, no font fallback — characters the font lacks are reported by `missing_glyphs` (for lint) instead of drawn as boxes silently. Output is straight-alpha RGBA PNG for FFmpeg `overlay`.

## D17. Titles: positioned on T1, sized relative to the frame, rasterized per render

Titles live on their own track and are placed by time, like music (D11): re-cutting the picture does not move them. Their size and position are fractions of the frame, so the 640 px preview and the full-size export show the same composition; the image is rasterized for each render at its own resolution rather than scaled, so text stays sharp. They are drawn after V1 is joined, so a title spans cuts and dissolves. One layout function (`perception::text::title_layout`) serves rendering and lint, so `TEXT_OUTSIDE_SAFE_AREA` judges exactly what is drawn. Fades are applied on the title's full length before a range render cuts it (as for music), so ranges continue a fade. Text without a box gets a dark outline by default, because a title over unknown footage is otherwise easily unreadable. Measured cost: the release binary grows from 2.00 to 2.63 MB once titles link the rasterizer and the 420 KB font.

## D18. Subtitles reuse the title path; transcript cues are rebuilt on every edit

Burned-in cues are planned as titles without fades, so they inherit the tested renderer, layout and frame-exact overlay instead of a second text path (FFmpeg's `subtitles` filter needs libass, which builds often lack — the same reason as D6). Each cue is one overlay input; with very many cues a render can exceed the 300-input limit and must be done in ranges (documented limit, as for segments). Cues built from transcripts are recomputed from the final V1 at the end of every evaluation, so re-cutting never leaves subtitles behind; cues read from a file are kept as written, because they were timed for a specific cut. Cue building follows common readability limits (2 lines of 42 characters, ≤ 6 s, 20 characters per second for the lint) rather than inventing new ones.

## D19. Overlay tracks: positioned clips, the transform on the clip, geometry fitted and even

Overlay video tracks `V2`..`V9` hold positioned items (`place(clip, at=, track=)`), like A2 and T1, so re-cutting V1 never drags a cutaway or a picture in picture along; they are frame-quantized like V1 because pictures change at frame boundaries. The transform is a property of the clip (`| transform(...)`, like `volume()` and fades), so it composes in the pipe and re-running a bound statement updates it in place. Geometry is relative: the (cropped) source is fitted into the frame keeping its aspect ratio and multiplied by `scale`, the centre is given as fractions of the frame, and every size and position is rounded to even pixels for each render's resolution — 4:2:0 chroma stays aligned, and the preview shows the export's composition. One function (`Transform::rect` in core) serves rendering and lint, so `OVERLAY_OUTSIDE_FRAME` judges exactly what is drawn. A picture leaving the frame is a warning, not an error: sliding a picture in from the edge is a legitimate look. Fades on an overlay clip are alpha fades (fading to black would darken V1 under the picture), applied on the item's full length before a range cuts it, as for titles. Opacity uses `lut` on the alpha plane of `yuva420p`, which needs no RGB conversion; the graph was checked to give identical pixels on FFmpeg 6.1 and 9.0. The clip's source sound is mixed like an A2 bed, because a picture in picture or reaction usually needs its sound and `| mute` is one word for a silent cutaway. Trade-offs: no transform on V1 clips (V1 fills the frame; `BAD_TRANSFORM`), no rotation, no blend modes, no keyframed motion yet (P4.3), and each overlay is a separate render input (the 300-input limit applies).

## D20. Speed as an exact ratio; pitch-preserving `atempo`; ranges decode resampled clips from their start

`| speed(f)` stores the factor as a reduced ratio `num/den`, taken exactly from the decimal literal (`1.25` → 5/4), so a clip's frame count `round(src_len · den / num · fps)` and its source mapping are integer computations like everything else on the timeline; a float factor would make lengths depend on rounding. Picture: timestamps are scaled by the ratio (`setpts=(PTS-STARTPTS)*den/num`) and resampled with `fps`, the same nearest-timestamp rule as rate conversion; measured: 2x shows source frames 30, 32, 34…, 0.5x shows 30, 30, 31, 31…, identical on FFmpeg 6.1 and 9.0. Sound: `atempo` keeps the pitch (a 440 Hz tone stays at 440 Hz at −18.1 dB at 0.5x, 1.5x and 2x), chained in steps within 0.5..2, because a single `atempo` above 2 skips samples instead of blending them and below 0.5 is not accepted (FFmpeg documentation); apad/atrim pin the exact sample count. Seeking into a clip lands on the frame the full render shows only at normal speed with a source at the timeline rate: at 0.5x a range starting on an odd frame began one source frame late, and so did a range inside a 25 fps clip in a 30 fps timeline (a bug since v0.1, found here). Such ranges now decode the clip from its start through the same graph and drop the frames before the range, trading decode time for exactness. Trade-offs: no reverse playback, no speed ramps (keyframes, P4.3), and time-stretched sound at extreme factors sounds processed (`atempo` is a WSOLA stretch).

## D21. Keyframes: linear, clip-local, compiled to per-frame FFmpeg expressions

Keyframes are `(time, value)` pairs at clip-local timeline times, so moving or re-trimming a clip on the timeline carries its animation along, and they are stored with integer times like everything else. Only linear interpolation exists for now (values hold outside the keys); volume is linear in dB, which sounds even, and keys replace the constant gain instead of adding to it, so one number never hides another. The renderer turns them into piecewise-linear expressions (`if(lt(t,t1),…)`) evaluated per frame: `volume` with `eval=frame` on 256-sample frames (5 ms steps — a 20 dB ramp over 2 s moves 0.05 dB per step; measured −33.1/−28.1/−23.1/−18.1 dB at 0.5/1/1.5/2.4 s of a −20→0 dB ramp on a −18.1 dB tone), `scale` and `overlay` with `eval=frame` for size and position, rounded to even pixels with the same rule as `Transform::rect`. Opacity has no time-aware cheap filter (`lut` has no time variable), so `geq` scales the alpha plane (about 45 fps at 1080p measured); `geq` keeps the frame size it started with, which froze an animated `scale` behind it, so with animated scale it runs on the constant-size crop before scaling. Everything was checked to give identical pixels and levels on FFmpeg 6.1 and 9.0. `OVERLAY_OUTSIDE_FRAME` is checked at every key time because linear motion of position and size reaches its extremes at keys. Trade-offs: no easing curves or holds yet, no animated crop, and expressions are evaluated in floating point by FFmpeg (exact at key times).

## D22. Split replaces a clip by two halves; renders map time from the in point

`split(c, at=)` cuts at a timeline frame of the clip, creates `c_a`/`c_b` (stable names, so later statements can address them) and replaces every use of `c`, deleting it; keyframes are cut so both halves play the same curves and fades go to the outer ends. The requirement was that a split changes nothing in the render. At normal speed with a source at the timeline rate that held already; for a sped or rate-converted clip the second half starts between source frames (1.5x: source frame 55.5), and the renderer, which timed each clip from its first decoded frame (`setpts=PTS-STARTPTS`), shifted that half's sampling by one source frame. Inputs are now seeked 0.5 s before their in point and timed from the in point itself (`setpts=PTS-off/TB`, `fps=…:start_time=0`), so `fps` picks the frame nearest to `src_in + k · speed / fps` and receives the frame before the in point when that one is nearest; measured on FFmpeg 6.1 and 9.0, the halves then show exactly the unsplit clip's frames. This also makes every trim that falls between source frames follow the documented mapping. Range renders keep decoding sped or rate-converted clips from their start (D20), which avoids floating-point ties in the offset. Trade-offs: 0.5 s more decoding per input; a sped clip's sound is time-stretched per half, so a pure tone shows a phase jump at the cut (within 1 dB in the 40 ms across it).

## D23. Nested sequences expand in place

A sequence is a named list of V1 items that the layout expands in place (`Project::v1_flat`), so everything downstream — validation of dissolves, the render plan, transcripts, subtitles, lint, `watch` labels — sees the same flat V1 and needs no second code path; the render is identical to typing the items out. Each expanded item keeps the index of the V1 item it came from, so positions in `insert(at=)`/`remove(N)` still count top-level items, and observations show the members as `s/clip`. Re-assigning a sequence changes every use, like clips. Trade-offs: a sequence has no transform, fades or speed of its own (it is a list, not a rendered compound clip), and an unknown or cyclic sequence expands to nothing while validation reports it.

## D24. Hardware decoding only where it was measured to help

Analysis decodes every frame at 64x36, so the cost is decoding, and hardware decoding looked like an obvious win. Measured on an Apple M3 Pro (FFmpeg 9.0.2), it mostly is not: VideoToolbox plus the download to system memory was 1.5-6.5x slower than FFmpeg's multithreaded software decoders for 8-bit H.264 and HEVC at 1080p and 4K, and faster (1.3-1.8x) only for 10-bit HEVC, whose software decoder is slow — the format of phone HDR footage. The frames were byte-identical either way. So `Capabilities::analysis_hwaccel` picks VideoToolbox only for HEVC with more than 8 bits per sample, a failure falls back to software, and VAAPI is detected but not used, because it has not been measured. Rendering and frame extraction stay in software (exactness of the render graph comes first).

## D25. OpenTimelineIO export: centred transitions, losses in metadata

OTIO is the interchange format editors and pipelines read, so `export kind=otio` writes its JSON directly from the project (a pure function in core, like SRT/VTT) rather than through the Python library. Cinecut's dissolves overlap their clips; OTIO places a transition on a cut and lets it reach into the neighbours (`in_offset`/`out_offset`). Placing the cut `floor(d/2)` frames into the overlap and splitting d into those offsets blends exactly the frames Cinecut blends, and needs no media beyond Cinecut's trims. All times are rational times at the project rate (fractional values where a time falls between frames). What OTIO has no schema for — fades, gain, keyframes, transforms, titles — is kept in `metadata.cinecut` and listed in the documentation as a loss; speed uses OTIO's `LinearTimeWarp` with the timeline duration, because OTIO itself does not apply time effects to durations. Verified by loading the output with `opentimelineio` 0.18.1 (same duration as the Cinecut timeline); CI checks the structure without the Python package. The EDL (CMX3600) and FCPXML exports (P7.2) follow the same rules — the dissolve's cut in the middle of the overlap (FCPXML) or the outgoing clip held by a `D` event (EDL), so neither needs media beyond the trims — and were read back with OTIO's `cmx_3600` and `fcpx_xml` adapters; FCPXML has not been opened in Final Cut Pro.

