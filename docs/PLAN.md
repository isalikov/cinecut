# Cinecut Core — work plan (resume from here)

This file is the single source of truth for what remains to be built. It is written so that an
agent with **no prior context** can pick up the next unchecked item and finish it.

Status keys: `[ ]` todo · `[~]` in progress · `[x]` done. Update the box (and `docs/STATUS.md`)
when an item lands.

---

## 0. How to resume

1. Read, in order: `AGENTS.md` (rules, crate boundaries), `docs/STATUS.md` (snapshot),
   this file, `docs/ARCHITECTURE.md`, `docs/DECISIONS.md`. Skim `docs/LANGUAGE.md` and `docs/MCP.md`.
2. Verify the baseline before changing anything:
   ```bash
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets -- -D warnings
   CINECUT_REQUIRE_FFMPEG=1 cargo test --workspace
   scripts/ci_linux.sh            # same suite inside Ubuntu 24.04 (Docker), matches CI
   ```
3. Take the first unchecked item in section 2, in order (later items build on earlier ones).

### Conventions every item must follow
- **Time** is integer flicks (`cinecut_model::Time`); ranges are half-open; never store float seconds.
- **Layering**: model (no I/O) ← lang / perception (no I/O) ← media (only crate that spawns
  FFmpeg) ← engine (the one API) ← mcp / cli (translation only). No business logic in mcp/cli.
- **Language surface**: every new function/operation goes into `cinecut-lang/src/eval.rs`
  (`FUNCTIONS`/`PIPE_OPS`, `Ev::call`/`Ev::pipe`), the GBNF if syntax changes
  (`grammar/cine_pipe.gbnf`), `docs/LANGUAGE.md`, and either `SPEC` or a topic in
  `cinecut-lang/src/lib.rs`. Keep `SPEC` under ~1.7 KB (test `spec_is_compact`); put detail in topics.
- **MCP schema budget**: `tools/list` was 1,042 o200k tokens at v0.1, 1,115 after P1, 1,198 after P2 1,243 after P3.2, 1,252 after P3, 1,293 after P4.1, 1,289 after P4.2, 1,296 after P4 and P5.1, 1,307 after P5.2, 1,303 after P5.3, 1,310 after P5, 1,324 after P7.1, 1,345 after P7.2 and P7.3 (`SPEC` 1,688 bytes) (`SPEC` is at 1,688 of its 1,700 bytes; consolidate before adding more lines)
  (measure with `benchmarks/schema_tokens.py`); do not grow it by more than ~150 tokens per
  milestone. Prefer new `watch` modes / `inspect` queries / language functions over new tools.
- **Verification is mandatory**: renders are probed against the plan (`media/render.rs::verify`).
  New render features need FFmpeg-backed integration tests that read back real output
  (golden frames via the frame-code fixtures in `crates/cinecut-engine/tests/common/mod.rs`,
  audio via zero-crossing frequency / levels), not just exit codes.
- **No fake perception**: semantic information comes from the agent (`annotate`) or a named,
  optional model whose identity is recorded; never invented.
- **Docs only describe what exists**; move items in `ROADMAP.md` when they land.
- **Git**: branch `master`. Commit messages in the repo's style (`feat: ...`, `fix: ...`), no
  `Co-Authored-By` or any AI attribution. In this repository Claude commits and pushes itself.

---

## 1. Snapshot (v0.1, 2026-12-15)

Working end to end: import (ffprobe + fingerprint), structural analysis (cuts, black, freeze,
motion, exposure), audio analysis (peak, RMS, silence, clipping, BS.1770 LUFS), contact sheets /
storyboards / large frames / waveforms (`watch`), agent annotations, Cine-Pipe (trim, shot(n),
gap, fades, volume, mute, timeline/append/insert/remove/del, named values, clocks), one magnetic
video track with linked source audio, strict transactional eval, undo/redo/checkpoints, JSON
project with autosave, preview + final MP4 render with post-render verification, media-aware
lint, MCP server (eval/inspect/watch/tx/export, images, cancellation, journal), CLI with exit
codes, 83 tests, benchmarks, recorded agent demo (`docs/DEMO.md`).

---

## 2. Work items (in order)

### P0 — CI and robustness

- [x] **P0.1 Process runner kills the whole process tree and never blocks on inherited pipes.**
  Problem: on Linux `/bin/sh -c` forks its last command, so killing the direct child left a
  grandchild holding stdout; timeouts/cancel waited for it (CI failure
  `process::tests::times_out_and_cancels`). Same risk with shell wrappers/shims around `ffmpeg`.
  Fix in `crates/cinecut-media/src/process.rs`: spawn in a new process group (Unix
  `CommandExt::process_group(0)`), kill the group on timeout/cancel/early stop, read stdout on a
  thread through a bounded channel so the caller returns at the deadline even if a pipe stays
  open, and wait for stderr with a bounded grace period.
  Accept: unit tests with a forking shell script (`sh -c 'sleep 30; :'`) return within 2 s on
  timeout and on cancel; no orphan `sleep` remains (`pgrep -f` check); CI green on Linux and macOS.
- [x] **P0.2 Local Linux CI parity.** `scripts/ci_linux.sh` runs fmt/clippy/tests in
  `ubuntu:24.04` with apt FFmpeg (6.1). The minimum supported FFmpeg (6.0) is documented in
  README; `cinecut-core doctor` (and `inspect q=doctor`) prints `WARN` below it and a note for
  development builds whose version is not a release number (`media/backend.rs::parse_version`,
  `Capabilities::version_check`; JSON `ffmpeg_version_ok`). Tested with a wrapper script that
  reports 5.1.4 (`cli.rs::doctor_warns_below_minimum_ffmpeg`).
- [x] **P0.3 Cargo test robustness.** CI uses `cargo test --workspace --no-fail-fast` so one
  failing crate does not hide the others.

### P1 — Audio: music bed, crossfades, loudness

- [x] **P1.1 Second audio track (music/ambience bed).** Done: `TrackKind::Audio`,
  `Item::Placed { clip, at }`, track `A2` (exists only while it has items; `audio_layout()`);
  validation `NO_AUDIO_STREAM`, `AUDIO_OVERLAP`, `BAD_PLACEMENT`, `BAD_ITEM`, `BAD_TRACK`
  (errors), `AUDIO_PAST_END` (info); `music()` / `remove_music()`; plan `audio_layers` with
  exact sample offsets; render decodes each layer from its item start, fades on the full item,
  cuts the head, `adelay`, `amix=normalize=0:duration=longest` + `atrim` to the plan length
  (`duration=first` truncated the mix on FFmpeg 6.1). Tests read the mix with a
  Goertzel helper (`tests/common::tone_db`, `tests/music.rs`). Topic `audio`, decision D11.
  Schema 1,042 → 1,089 tokens. Original design notes:
  - Model (`core/project.rs`): `TrackKind::Audio`; audio-track items are *positioned*, not
    magnetic: `Item::Placed { clip, at: Time }` (or a dedicated `AudioItem`). Track id `A2`
    (V1 keeps its linked source audio as A1). Validation: items must not overlap on one audio
    track; clips must come from assets with audio (`NO_AUDIO_STREAM` error); items past the
    timeline end are trimmed at render (INFO `AUDIO_PAST_END`).
  - Language: `music(source, at=0s, volume=-18db, fade_in=, fade_out=)` (source = asset or clip;
    an asset means the whole file), `remove_music(name)`. Re-assigning a named music clip
    updates it in place like V1 clips.
  - Plan (`core/plan.rs`): add `audio_layers: Vec<AudioLayer>` with exact sample offsets
    (`Time::to_samples`) and lengths clipped to the plan range.
  - Render (`media/render.rs::compile`): per layer `atrim/asetpts/adelay` (or `apad` +
    `atrim` with sample-accurate offsets), fades, volume, then `amix=inputs=N:normalize=0:duration=first`
    after the V1 concat audio. `REQUIRED_FILTERS` += `amix`, `adelay`.
  - Observation/inspect: timeline line shows `A2: bed[00:00+13s -18dB]`.
  - Tests: fixture tone at 660 Hz as music under red/blue clips; read back that both 440/880 and
    660 Hz components are present (Goertzel instead of zero crossings — add a helper in
    `tests/common`); music fades measured by RMS at start/end; range renders offset music correctly.
- [x] **P1.2 Crossfades between V1 clips.** Done with the *overlap* model the acceptance test
  describes (frame count = sum − overlap): `Item::Transition { kind: Dissolve, duration }`,
  `PlacedKind::Transition`, layout moves the next clip back by d. Because the dissolve uses
  only frames inside the trims, no handles are needed: instead of `NO_HANDLE` the rules are
  `BAD_TRANSITION` (not between two clips, < 1 frame) and `TRANSITION_TOO_LONG` (a clip
  shorter than its dissolves); see D12. Render: hard-cut runs `concat` + `settb`, runs joined
  by `xfade=transition=fade` / `acrossfade=ns=…:c1=tri:c2=tri`; no dissolve keeps the single
  `concat`. Range boundaries inside a dissolve render the whole dissolve and trim
  (`pre_roll`/`post_roll`). `remove(clip)`/`del` drop adjacent dissolves. Tests:
  `tests/transitions.rs` (golden frames, midpoint blend, audio −6 dB at the midpoint, ranges).
  Topic `transitions`. Schema 1,089 → 1,110 tokens. Original design notes:
  - Model: `Item::Transition { kind: Dissolve, duration }` between two clips; layout overlaps the
    neighbours (timeline shortens by the duration); validation: both neighbours must be clips and
    each needs ≥ duration of handle (source media beyond the cut) → error `NO_HANDLE` otherwise.
  - Language: `timeline(a, dissolve(0.5s), b)`; also usable in `insert`/`append`.
  - Render: per transition `xfade=transition=fade:duration=D:offset=O` for video and
    `acrossfade=d=D` for audio; segment compilation must switch from one `concat` to a chain of
    `xfade` where transitions exist (keep `concat` when none, for speed).
  - Tests: red→blue dissolve; frame at the midpoint is a blend (R and B both ≈ half); total frame
    count = sum − overlap; audio continuous.
- [x] **P1.3 Loudness target.** Done: `Settings.loudness` (omitted when unset), `project(loudness=…|false)`,
  `BAD_LOUDNESS` (−50..−5). `media::render::measure_mix` builds the plan's graph without video
  and analyses the PCM in Rust; the engine caches it per mix (`Cache::loudness("mix", …)`, key
  ignores the target), sets `RenderPlan.master` (gain + `alimiter=limit=…:level=0:latency=1`,
  then exact length) for every render incl. ranges, measures the output and reports it
  (`RenderReport.loudness/peak_db/gain_db`). Beyond the original design: a full final export
  that misses by > 0.5 LU without hitting the limiter is re-rendered once with the corrected
  gain (AAC's lowpass makes noise-like mixes measure ~1 LU lower after encoding).
  `LOUDNESS_OFF_TARGET` (WARN) from the last full render of the current state. Tests:
  `tests/loudness.rs` (FFmpeg `ebur128` within ±0.5 LU, same gain for ranges, −1 dBFS peaks,
  unreachable target warned). Decision D13. Original design: `project(loudness=-14)` (LUFS). Final render measures the
  planned mix (render preview audio → `AudioAnalyzer`) and applies a single gain so the export
  lands within ±0.5 LU; peaks limited to −1 dBFS (`alimiter`). Lint `LOUDNESS_OFF_TARGET` (WARN)
  when the last measured mix differs by > 1 LU. Test: export measured by FFmpeg `ebur128` within ±0.5 LU.

### P2 — Speech

- [x] **P2.1 Optional transcription backend.** Done: `cinecut_model::transcript` (`Transcript`,
  `Word`, `speech_regions`, `map_back`), `cinecut_media::transcribe` (`Transcriber`, `WhisperCpp`
  with `from_env`/`new`, `parse_whisper_json`), engine `transcript()` + `set_transcriber()`,
  cache `media/<fp>/transcript-<key>.json`, `doctor` line, and — moved here from P2.2 as the
  first entry point — `inspect q=transcript id= from= to=`. Measured with whisper.cpp 1.9.6 /
  `ggml-tiny.en`: after 2 s of silence whisper put the first word at 0.00 s, so measured silence
  ≥ 1 s (0.2 s padding) is removed before transcription (first word then at 2.01 s); DTW
  timestamps lagged up to 0.5 s and are not used (D14). Tests: stub `whisper-cli` (CI) +
  real model gated on `CINECUT_WHISPER_MODEL` and macOS `say`. Schema 1,115 → 1,153. Original: Trait `Transcriber` in `cinecut-media`
  (`transcribe(path, range, cancel) -> Transcript { words: [{start,end,text,conf}], language, model }`).
  First implementation: whisper.cpp CLI subprocess (`whisper-cli` / `CINECUT_WHISPER` binary,
  model file via `CINECUT_WHISPER_MODEL`), audio extracted to 16 kHz mono WAV in a temp dir.
  Cache by fingerprint + model hash (`engine/cache.rs`). Absent backend → clear message, never a
  fake transcript. `cinecut-core doctor` reports it.
- [x] **P2.2 Use transcripts.** Done: `core::transcript::{tokens, find_phrase, word_cut_at}`;
  `Host::transcript` (cached only); `x | phrase("text", n=, pad=)` (asset or clip, errors for no
  transcript / no match / ambiguous); engine `watch_transcript` (asset in source time, timeline
  from V1 clips in timeline time, ≤ 12 lines), `inspect q=search` (speech with `on V1:` places +
  annotation texts, unsearched assets listed), lint `CUT_IN_SPEECH` (≥ 50 ms inside a word,
  unmuted clips). Nothing transcribes implicitly (D15). Tests: `tests/speech.rs` (mock
  `Transcriber`), lang `phrase_selects_spoken_words`, real-model `phrase("lazy dog")` in
  `tests/transcripts.rs`. Topic `speech`. Schema 1,153 → 1,198. Original: `watch mode=audio` adds transcript lines (timestamps, ≤ budget);
  (`inspect q=transcript id=asset from/to` is done in P2.1); text search `inspect q=search text="..."` across
  transcripts and annotations; language `a | phrase("text")` → clip covering the matched words
  (error if not transcribed or ambiguous; `n=` picks the occurrence); lint `CUT_IN_SPEECH` (WARN)
  when a cut lands inside a word.
  Tests: engine tests with a mock `Transcriber` returning fixed words (no model needed);
  an optional integration test gated on `CINECUT_WHISPER_MODEL`.

### P3 — Text: titles and subtitles

- [x] **P3.1 Real text rasterizer.** Done: `cinecut-perception::text` (`render`, `measure`,
  `layout_lines`, `missing_glyphs`, `TextStyle` with size = font height in px, color, outline,
  box + padding, alignment, wrapping) → straight-alpha `RgbaImage`; `encode::png_rgba`. Font:
  Inter 4.1 Bold, `assets/fonts/` with OFL text and README. `ab_glyph` ignores GPOS kerning, so
  pair kerning is read from GPOS with `ttf-parser`; `rustybuzz` measured at +590 KB and not
  used (D16). Verified by unit tests and by compositing a rendered PNG with FFmpeg `overlay`.
  Not yet used by the binary (titles come in P3.2). Original: The 5x7 bitmap font is for diagnostics only. Add a
  pure-Rust glyph rasterizer (`ab_glyph` or `fontdue`) with one bundled OFL font (e.g. Inter or
  Noto Sans, license file in `assets/fonts/`); render text to RGBA PNG (needs an RGBA path in
  `perception/encode.rs`). Record the decision in `docs/DECISIONS.md`.
- [x] **P3.2 Titles.** Done: `Project.titles` + track `T1` (`TrackKind::Text`, `Item::Title`),
  `title(text, at=, dur=, pos=, size=, color=, bg=, fade=, fade_in=, fade_out=)`, `remove_title()`,
  validation (`BAD_TITLE`, `UNKNOWN_TITLE`, `TITLE_PAST_END`), plan `titles` (head/offset,
  fades on full length), `media::render::title_images` (RGBA PNG at the render size via
  `perception::text::title_layout`) + looped `-loop 1` inputs and an `overlay` chain after the
  join (frame-exact, identical on FFmpeg 6.1 and 9.0), lint `TEXT_OUTSIDE_SAFE_AREA`,
  `TEXT_TOO_SMALL` (< 3.5 %), plus `TEXT_MISSING_GLYPHS`. Tests: `tests/titles.rs` (golden pixels
  per frame, fade alpha, range inside the fade, lint, persistence). Decision D17. Original: `title("text", at=, dur=, pos=center|top|bottom|(x,y), size=, color=, bg=)`
  on an overlay track; render as PNG inputs + `overlay=enable='between(t,a,b)'` (with fades).
  Lint `TEXT_OUTSIDE_SAFE_AREA` (WARN, 90 % title-safe), `TEXT_TOO_SMALL`.
- [x] **P3.3 Subtitles.** Done: `core::subtitle` (`Cue`, `Subtitles`, `SubtitleSource`, SRT/VTT
  `parse`/`to_srt`/`to_vtt`, `timeline_words`, `cues_from_words`, `overflow`); `Project.subtitles`;
  `subtitles("file", offset=)` / `subtitles(from=asset|"timeline")` with `burn`, `size`, `pos`,
  `color`, `bg`; `remove_subtitles()`; transcript cues rebuilt after every eval; burn-in planned as
  titles (D18); `export kind=subtitles` (.srt/.vtt, ranges shift); `Host::read_subtitles`
  (policy, .srt/.vtt, ≤ 2 MB); lint `SUBTITLE_OVERFLOW`, `BAD_SUBTITLES`. Tests:
  `tests/subtitles.rs`, lang `subtitles_from_files_and_transcripts`, core parser tests. Original: `subtitles("file.srt")` / from transcript (`subtitles(from=asset)`),
  burn-in via the same overlay path; export `.srt`/`.vtt` sidecar from `export kind=subtitles`.
  Lint `SUBTITLE_OVERFLOW` (line length / reading speed).

### P4 — Multitrack video and transforms

- [x] **P4.1 Overlay video tracks.** Done: tracks `V2`..`V9` (`TrackKind::Video`, `Item::Placed`,
  created in number order by `overlay_track_mut`, pruned when empty), `overlay_layout()`
  (frame-quantized like V1, drawing order by track number); `Clip.transform: Option<Transform>`
  (`scale` relative to the fitted source, centre `x`/`y` fractions, `opacity`, `crop` fractions)
  with `Transform::rect` (even pixels per render size; shared by render and lint);
  `place(source, at=, track=)` (moves an already placed clip), `| transform(...)` (keeps
  unspecified values, `transform()` removes), `remove(c)` also takes clips off overlay tracks;
  plan `overlays` (head/offset, alpha fades on the full length) plus the clip's sound as an
  `AudioLayer` at its frames' cumulative sample positions; render: decode from the item start
  (or the first shown frame when no fade reaches it), `crop`, `scale`, `yuva420p`, `fade
  alpha=1`, `lut=a=val*opacity`, `trim`, `setpts` offset, `overlay` chain before titles
  (identical pixels on FFmpeg 6.1 and 9.0). Validation `BAD_TRACK` (not V2..V9, duplicates),
  `BAD_TRANSFORM` (values, or on a V1 clip), `VIDEO_OVERLAP`, `NO_VIDEO`, WARN
  `OVERLAY_OUTSIDE_FRAME`, INFO `VIDEO_PAST_END`. Observations `V2: pip[...]`, `inspect
  q=timeline` lists overlays, `watch` timeline labels `+pip`. Tests: `tests/overlays.rs` (frame
  codes of a cutaway, its tone in the mix and muted, PiP pixels through the alpha fade and in a
  range, V3 over V2, crop, lint, persistence), core/lang/media unit tests. Topic `overlays`,
  decision D19. Schema 1,252 → 1,293 tokens. Original: overlay video tracks `V2+` with
  positioned items (`place(clip, track="V2", at=)`), picture-in-picture via
  `| transform(scale=, pos=, opacity=, crop=)`. Render: per-track composition, then `overlay`
  chain in track order. Validation: positions inside frame or WARN.
- [x] **P4.2 Speed.** Done: `cinecut_model::time::Speed` (reduced `num/den`, exact from the
  decimal literal: `1.25` = 5/4; `50%` = 1/2), `Clip.speed` (omitted at 1), `Clip::frames` =
  `round(src_len · den/num · fps)` in integers, `PlacedKind::Clip.speed`, source↔timeline
  mapping scaled everywhere (`locate`, lint, transcript words, search, subtitles); A2 items
  last `src_len / speed`; `| speed(f)`; `BAD_SPEED` (outside 0.1..10). Render: `setpts=(PTS-
  STARTPTS)*den/num` before `fps`, `atempo` chain in 0.5..2 steps (FFmpeg: one stage above 2
  skips samples), apad/atrim pin samples; V1, overlays and A2. Ranges starting inside a sped
  or rate-converted clip decode it from its start and drop `skip` frames/samples after
  resampling (`Segment.skip`, `PlannedOverlay.seekable`) — this also fixed ranges inside a
  25 fps clip in a 30 fps timeline, which started one source frame late since v0.1. On
  FFmpeg 6.1 `amix` cut the mix short (1.32 of 2 s) when a music layer met time-stretched V1
  sound; every mix input is now padded to the plan length (found by render verification in
  `scripts/ci_linux.sh`). Tests:
  `tests/speed.rs` (frame codes at 2x/0.5x, pitch and level, ranges vs full render incl. a
  25 fps fixture `red25.mp4`, music and overlay at speed, `BAD_SPEED`), unit tests. Rounding
  rules in topic `time` and PROJECT_FORMAT.md; decision D20. Schema 1,293 → 1,289 tokens.
  Original: `| speed(2)` / `| speed(0.5)` (setpts/atempo chain, atempo in 0.5–2 steps);
  timeline length = source length / speed; frame-accurate rounding rules documented.
- [x] **P4.3 Keyframes.** Done: `Key`/`PosKey`/`Keys` in `Clip.keys` (boxed; volume, scale,
  pos, opacity at clip-local times), `interpolate` (linear, held outside), `Clip::transform_at`;
  `volume(keys=[(t, db)...])` (replaces the gain; `volume(db)` drops keys), `transform(scale=,
  pos=, opacity=)` accept `[(t, v)...]` (a plain value drops that property's keys;
  `transform()` drops all); `BAD_KEYS`; `OVERLAY_OUTSIDE_FRAME` at every key time. Render:
  piecewise-linear expressions of item-local time — `asetnsamples=256` + `volume eval=frame`,
  `scale`/`overlay` with `eval=frame` (even rounding as `Transform::rect`), opacity via `geq`
  on alpha (before an animated `scale`: `geq` froze the size). Identical on FFmpeg 6.1/9.0.
  Tests: `tests/keys.rs` (ramp levels, box/blend at keys and half way, range inside keys,
  `BAD_KEYS`), unit tests. Decision D21. Schema 1,289 → 1,296 tokens. Original: keyframes for
  transform/volume (`volume(keys=[(0s,-20db),(2s,0db)])`), linear only first.

### P5 — Editing operations

- [x] **P5.1 Split.** Done: `Clip::split` (source cut at `speed.src(frames)`, fade-in to `_a`,
  fade-out to `_b`, `Keys::split` with the value at the cut on both sides), `split(c, at=)`
  (clip-local timeline time, rounded to a frame; replaces `c` on V1, overlay tracks — `_b` at
  `_a`'s end frame — and A2, deletes `c`; errors for a point outside, taken names, unnamed or
  modified clips). The render must not change: sped/rate-converted second halves start between
  source frames and were sampled one frame off, so inputs now seek 0.5 s early and are timed
  from the in point (`setpts=PTS-off/TB`, `fps=…:start_time=0`; checked identical on FFmpeg
  6.1/9.0). Tests: `tests/split.rs` (whole vs split render: frame codes, pixels, levels; the
  time-stretched sound meets with a phase jump within 1 dB at the cut), core/lang tests. Topic
  `editing`, decision D22. Original: `split(clip, at=)` (creates two clips with stable ids
  `name_a`/`name_b`).
- [x] **P5.2 Trim edits relative to the cut.** Done: unary `+` (parser, GBNF), `| trim_in(d)` /
  `| trim_out(d)` (timeline time scaled by speed; `trim_in` keeps keyframes on the material via
  `Keys::shifted`), `roll(a, b, d)` (adjacent on V1, a dissolve between allowed; length stays),
  `slip(c, d)`; errors when less than a frame is left. Ripple comes from the magnetic V1.
  Tests: `tests/trims.rs` (frame codes on both sides of the cut after each edit), lang/core
  tests. Topic `editing`. Original: `| trim_in(+0.5s)`, `| trim_out(-1s)`; ripple is the
  default on V1 (magnetic), roll/slip as explicit ops `roll(a, b, +5f)`, `slip(c, +10f)`.
- [x] **P5.3 Markers.** Done: `Project.markers` (sorted `{at, label}`, omitted when empty),
  `marker(t, "label")` (returns the time; duplicates stored once), `marker("label", n=)` (a
  marker's time anywhere a time goes), `remove_markers(label?)`; `BAD_MARKER`,
  `MARKER_PAST_END`; observations (`; N markers`, a `markers:` line on change), `inspect
  q=timeline`, `diff` `~markers`. OTIO export of markers is part of P7.1. Tests: lang
  `markers_label_times_and_resolve_them`, engine `markers_are_shown_listed_and_saved`.
  Original: markers `marker(at, "label")` on the timeline, listed in `inspect q=timeline`,
  exported to OTIO.
- [x] **P5.4 Nested sequences.** Done: `Project.sequences`, `Item::Sequence`, `v1_flat()`
  (expansion in place with top-level indices, depth 8, cycles expand to nothing),
  `layout()` and V1 validation on the flat list, `BAD_SEQUENCE`/`UNKNOWN_SEQUENCE`;
  `s = sequence(...)` (bound, updates in place), use in `timeline`/`append`/`insert`,
  `remove(s)`, `del("s")`, `dur(s)`, `split()` inside sequences; observations `s/clip`.
  Tests: core `sequence_rules`, lang `sequences_nest_and_follow_their_definition`, engine
  `sequences_render_in_place_and_follow_their_definition` (frame codes, redefinition).
  Decision D23. Original: nested sequences `s = sequence(a, b)` usable as a clip on V1.

### P6 — Perception extras and performance

- [x] **P6.1 Faster frame extraction.** Done: `decode::extract_frames` decodes dense picks
  (more than 8, ≤ 2 s apart on average, neighbours ≥ 0.1 s apart so no two share a frame) in
  one sequential pass (`-ss first`, `select` on `selected_n`/`t`, `-fps_mode passthrough`),
  falling back to one seek each when the pass yields a different frame count. Measured first:
  batching seeks into fewer processes gave nothing (3.46 vs 3.45 s; decoding from keyframes
  dominates), the sequential pass 0.75 s, byte-identical. `benchmarks/run.py` gained a 48-frame
  sheet of a 60 s 1080p file with 250-frame GOPs: 3.1–3.75 s before, 0.85–0.9 s after (cold).
  Tests: engine `dense_sheets_decode_in_one_pass_with_the_same_frames`, unit `select_expr`.
  Original: one FFmpeg process per sheet (`select` filter on a sorted frame list, or segment
  seeks) when n > 8; benchmark before/after in `benchmarks/run.py`.
- [x] **P6.2 Dissolve/fade detection.** Done: `FrameStat.thumb` (16x9), `detect_gradual`
  (6 frames to 3 s, MAD ≥ 0.5 per frame, monotonic thumbnail drift ≥ 8, collinear at a
  quarter/half/three quarters, slow ends trimmed; fade by a black end, dissolve by a contrast
  dip and blend luma), `VideoAnalysis.gradual` (analysis version 2), shots split at the middle,
  hard cuts inside dropped, `inspect q=asset` line. Histogram drift (the original design) was
  measured non-monotonic on test patterns, hence the thumbnail. Tests: unit
  `finds_dissolves_and_fades_but_not_motion` (dissolve, fade, pan, exposure ramp), engine
  `tests/gradual.rs` (FFmpeg `xfade`/`fade` at their frames; the hard-cut fixture gives none).
  Original: gradual change over ≥ 6 frames with monotonic histogram drift.
- [x] **P6.3 Sharpness.** Done: `video::sharpness` (Laplacian variance of luma, `None` for
  flat frames), `Shot.sharpness` (analysis version 3) measured by `decode::measure_sharpness`
  on representative frames fitted into 320x320, `BLURRY_LIMIT` = 30 from measurements (sharp
  1080p test images 235–1618, sigma 8 blur 15–33), lint `BLURRY_SHOT` (WARN), `inspect`
  and `watch` metadata. Tests: unit `sharpness_ranks_detail_and_skips_flat_frames`, engine
  `blurry_shots_are_measured_and_flagged`. Original: sharpness metric (Laplacian variance at
  320 px on representative frames) → lint `BLURRY_SHOT`.
- [x] **P6.4 Annotation library.** Done: `Cache::notes`/`put_notes`
  (`<cache>/v1/media/<fp>/notes.json`, `LibraryNote` with the project key = project file
  path or `(unsaved) name`); `Engine::sync_library` after every eval and state-changing `tx`
  mirrors the project's notes of each asset whose notes changed (deletions remove them);
  `inspect q=annotations` appends other projects' notes for the project's assets (filtered by
  id/tag/text, identical notes not repeated) as `source=library (file #id)`. Test:
  `tests/library.rs`. Original: cross-project annotation library keyed by fingerprint,
  merged into `inspect q=annotations` with `source=library`.
- [x] **P6.5 Hardware decode for analysis.** Done: `Capabilities.hwaccels` (`ffmpeg -hwaccels`),
  `analysis_hwaccel(codec, pix_fmt)` = VideoToolbox for HEVC with > 8 bits per sample only,
  `analyze_video(..., hwaccel)` retries in software when the hardware run fails (not on
  cancel), `CINECUT_HWACCEL=off`, `doctor` line. Measured first (M3 Pro, FFmpeg 9.0.2): faster
  only for 10-bit HEVC (1080p 1.9 vs 3.35 s, 4K 2.85 vs 3.7 s); 8-bit H.264/HEVC 1.5–6.5x
  slower in hardware; frames identical. VAAPI detected but unused (not measured). Tests: unit
  `hardware_decode_only_for_deep_hevc`, engine `hardware_decode_gives_the_same_analysis_or_falls_back`
  (10-bit HEVC: hardware = software = fallback from an unknown decoder). Decision D24.
  Original: hardware-accelerated decode for analysis where available
  (`-hwaccel videotoolbox|vaapi`) behind capability detection, with a fallback.

### P7 — Interop, platform, distribution

- [x] **P7.1 OpenTimelineIO export.** Done: `cinecut_model::otio::to_otio` (`Timeline.1` JSON:
  V1 clips/gaps at the project rate, dissolves as centred `SMPTE_Dissolve` transitions with
  `floor(d/2)`/`d − floor(d/2)` offsets, V2..V9 and A2 tracks with gaps, markers as `Marker.2`,
  speed as `LinearTimeWarp`, losses in `metadata.cinecut`), `export kind=otio` (`.otio` only),
  CLI by extension (`.otio`, also `.srt`/`.vtt`). Checked by loading with `opentimelineio`
  (same duration). Tests: core `v1_maps_clips_gaps_and_centred_dissolves`, engine
  `otio_export_matches_the_timeline`. Decision D25. Schema 1,310 → 1,324 tokens. Original:
  clips with source ranges in rational time, gaps, transitions, markers; document losses
  (fades → metadata).
- [x] **P7.2 EDL and FCPXML.** Done: `cinecut_model::edl::to_edl` (CMX3600: `C` events,
  dissolves as a held outgoing line + `D` event, A2 events, `M2` for speed, NDF timecode at
  the rounded rate from 01:00:00:00) and `cinecut_model::fcpxml::to_fcpxml` (1.10: storyline
  asset-clips/gaps, centred `Cross Dissolve`, overlays on lanes 1..8, A2 on lane −1, markers,
  `timeMap` for speed, exact rational seconds); `export kind=edl|fcpxml`, CLI by extension;
  limitations listed in MCP.md. Read back with OTIO's `cmx_3600` and `fcpx_xml` adapters.
  Tests: core `cuts_gaps_and_dissolves`, `rational_seconds_are_exact`, engine
  `edl_and_fcpxml_exports_hold_the_cut`. Schema 1,324 → 1,345 tokens. Original: EDL (CMX3600)
  and FCPXML export; document limitations per format.
- [x] **P7.3 Colour.** Done: `plan::SourcePicture`/`source_picture` (stretch to the display size
  for non-square pixels, `hdr` for PQ/HLG, `bt601` for tagged BT.601 or untagged standard
  definition — narrower than 1280 and at most 576 lines, the players' rule — and `full_range`);
  probe `display_width` includes the sample aspect ratio (probe cache entries versioned, so old
  ones are probed again); render stretches before fitting, converts with `scale`
  `in/out_color_matrix` and `in/out_range`, tone-maps HDR after `pad` (`zscale` to linear 100
  nits, BT.709 primaries, `tonemap=hable:desat=0`, BT.709 transfer), labels every V1 segment,
  gap, overlay and title `setparams` SDR BT.709/tv and the output again (+ `-color_*`); titles are
  converted to `yuva420p` with BT.709 before `overlay`, which otherwise blended the whole frame in
  RGB with a matrix chosen by the FFmpeg version. `Capabilities.tonemap`, `doctor` line, render
  refuses HDR without it; lint `HDR_UNSUPPORTED` (ERROR) / `HDR_TONEMAPPED` (INFO). `watch`
  extracts source frames through the same conversion (`decode::Look`, frame cache keyed by it).
  Measured (FFmpeg 6.1): PQ red 100 nits → (152, 0, 0) (untouched (118, 71, 46)), PQ 203-nit
  white → 201 (148), HLG red → (157, 0, 0) ((138, 56, 33)); BT.601 green (0, 192, 0) → 190–192
  converted, 160–162 passed through; untagged HD read by FFmpeg as BT.601 → (11, 224, 2).
  Tests: `tests/color.rs` (anamorphic, BT.601 + title, full range, untagged HD, render and
  `watch`; PQ/HLG on V1 and as an overlay where `zscale` exists — required in Linux CI via
  `CINECUT_EXPECT_TONEMAP=1` — else `HDR_UNSUPPORTED`), unit tests for `source_picture` and the
  probe cache version. Decision D26. Schema unchanged (1,345 tokens). Original: tag outputs
  BT.709; detect HDR (PQ/HLG) and tone-map via `zscale` when available, else ERROR
  `HDR_UNSUPPORTED`; honour SAR for anamorphic sources.
- [x] **P7.4 MCP 2026-07-28 and reads during renders.** Done: the server picks the era per
  request — `params._meta` with `io.modelcontextprotocol/protocolVersion` (`2026-07-28`) and
  `clientCapabilities` is served statelessly (`server/discover` with `supportedVersions`,
  capabilities, instructions, `ttlMs`/`cacheScope`; `tools/list` caching hints; `resultType` and
  `_meta` serverInfo on every result; `-32022` + `data.supported` for other versions, `-32602`
  for missing capabilities, `-32601` for the removed `ping`/`resources/list`/`prompts/list`),
  `initialize` keeps the older versions. The main loop owns the engine and an event channel; a
  call runs on a worker thread with the engine; while it keeps the project unchanged (`export`,
  `watch`, `inspect`), later read-only calls (`inspect`, `watch` of sources, `WatchReq::renders`)
  run on copies of `Engine::snapshot` (sessions cloneable, transcriber `Arc<dyn Transcriber +
  Sync>`), provided nothing earlier waits; others queue in order. Cancelled requests get no
  response (running: token, waiting: dropped); invalid arguments are `isError` results. Tests:
  `mcp_stdio.rs` `stateless_protocol_needs_no_handshake`, `reads_are_answered_while_a_render_runs`
  (inspect + a source frame during a 4K export in 0.2 s, an eval waits until the cancelled
  render stops, no response for it), the cancel test now uses a queued `tx` as the barrier;
  unit tests for `era_of` and the read-only rule. Spec read from modelcontextprotocol.io
  (2026-07-28: changelog, basic, versioning, discover, caching, stdio, cancellation, tools).
  Decision D27. Schema unchanged (1,345 tokens). Original: support the 2026-07-28 protocol
  (`server/discover`, per-request metadata); allow read-only requests (`inspect`, `watch` of
  sources) while a render runs.
- [x] **P7.5 History sidecar.** Done: core `HistoryIndex` (format `cinecut-history` v1: current
  content id, undo/redo entries, checkpoints with seq), `Session::history` (index + distinct
  states), `Session::restore` (undo/redo only when `current` matches the project, checkpoints
  always, missing states skipped, revisions clamped), `Session::forget_oldest` (undo, then redo,
  then the oldest checkpoint); snapshots carry their content id, computed once. Engine
  `history.rs`: `<file>.history/index.json` + `states/<id>.json`, written after every committed
  eval and every `tx` action but status/open (states first, index last, atomically; unreferenced
  states deleted), `HISTORY_MAX_BYTES` = 64 MiB (`set_history_cap` for tests), loaded by
  `Engine::new` and `tx open` (reply line), ids validated as 16 hex digits; `tx status` names
  the sidecar. Tests: engine `tests/history.rs` (restart keeps undo/redo/checkpoints and each
  state once; cap keeps the newest three states and no leftovers; a file changed outside keeps
  only checkpoints), core `history_round_trips_and_needs_the_same_current_state`. Decision D28.
  Original: persist undo history and checkpoints in a sidecar (`<project>.history/`) with a
  size cap.
- [x] **P7.6 Release workflow and install script.** Done: `.github/workflows/release.yml` — on a
  `v*` tag it builds `cinecut-core` for aarch64/x86_64-apple-darwin (one macOS runner for both:
  several macOS jobs at once were repeatedly left without a runner and cancelled after 15 min),
  x86_64/aarch64-unknown-linux-musl (static; the aarch64 one on `ubuntu-24.04-arm`) and
  x86_64-pc-windows-msvc, smoke-tests each native binary (`--version`, `spec time`), packages
  `cinecut-core-<target>.tar.gz`/`.zip` (binary, LICENSE, README), writes SHA256SUMS and publishes the
  release with the tag's annotation as its text (`--verify-tag`, generated change list after
  it); a push to master that changes only the workflow builds without publishing (CI skips
  such pushes). `install.sh` (POSIX sh, runs from `main()` so piped stdin is safe): FFmpeg
  (Homebrew/apt), then the latest release asset for the platform checked against SHA256SUMS
  (a mismatch stops it; `--version` must run) into `~/.local/bin` (or `~/.cargo/bin` after a
  source install), else a source build (C linker, Rust via rustup, `cargo install --git`);
  `doctor`; `claude mcp add --scope user` / `codex mcp add` + the skill;
  `CINECUT_FROM_SOURCE`, `CINECUT_SRC`, `CINECUT_RELEASE_URL`, `CINECUT_NO_AGENT`. Tested in clean
  `ubuntu:24.04` containers: source build (125 s from nothing), release download from a local
  server (1 s, no Rust), a corrupted checksum (stops, nothing installed), no release (falls back
  to the source build); shellcheck in CI; the x86_64 macOS cross build was run under Rosetta.
  README cut to the one-line start (details in docs/INSTALL.md, docs/VERIFICATION.md).
  v0.1.0 tagged and released. Original: release workflow: macOS (arm64/x86_64), Linux
  (x86_64/aarch64 musl), Windows binaries on tag; install script; README install section.
  FFmpeg stays external.

### P8 — Evaluation

- [ ] **P8.1** Agent benchmark vs. raw FFmpeg (protocol in `benchmarks/README.md`) on properly
  licensed real footage with reference annotations; publish transcripts (`cinecut-core mcp --log`) and
  measured results only.

### P9 — From real-footage feedback (2026-12-15)

The first session on real footage hit these; order agreed with the user.

- [x] **P9.1 Long timelines render without ranges.** Done as designed: `RenderPlan::inputs`, `plan::MAX_RENDER_INPUTS`, `plan::parts`, media `render_parts`/`compile_part`/multi-plan `measure_mix`, parts in a hidden directory beside the destination, `RenderReport.parts` and "in N parts, joined and verified" in the reply, `Engine::set_render_input_limit` for tests. Checked first on FFmpeg 6.1 and 9.0 that libx264 parts with B-frames join by concat copy with every frame in place at 30 and 30000/1001 fps. Beyond the design: picture and sound render in separate FFmpeg runs for every render (also one part) — in one run, FFmpeg 6.1 ended the sound early after a dissolve, in parts and in whole-timeline renders alike (found by this test in `scripts/ci_linux.sh`). Tests: `tests/parts.rs` (incl. the last clip heard to the end), core `long_ranges_split_into_parts_that_fit`. Decision D29. Original design: A render needs one FFmpeg input per segment,
  audio layer, overlay and title, capped at 300; longer timelines had to be exported in ranges
  and joined outside Cinecut, without verification. Design: core counts a plan's inputs
  (`RenderPlan::inputs`) and splits a range into consecutive parts that each fit
  (`plan::parts`: boundaries at hard cuts between V1 segments when possible, otherwise any
  frame; monotonic input counts, binary search). Media renders each part with the same graph
  as a range render — picture encoded with the final settings into an MP4 without sound, the
  mix (master stage included) as f32 PCM — then joins the pictures with the concat demuxer
  without re-encoding and encodes the joined PCM to AAC once (no codec priming at the joins),
  and verifies the joined file against the whole plan before moving it into place. The mix
  measurement for a loudness target streams the parts' PCM into one analyzer. Previews and
  range exports use the same path. Accept: with the input limit lowered in a test, a timeline
  with cuts, a dissolve, a title and a music bed across part boundaries renders in several
  parts with the same frame codes at every boundary and the same decoded sound as the
  one-part render (both FFmpeg 6.1 and 9.0); frame count, duration and audio verified; the
  reply says how many parts were rendered.
- [x] **P9.2 Colour grading and LUTs.** Done: `core::look` (`Look`, `Grade`, `Lut` with fingerprint and mix; on `Clip.look` and `Settings.look`, omitted when neutral), `BAD_GRADE`; `perception::look` (`grade_rgb`, `.cube` 1D/3D parsing with domains, trilinear sampling, `look_rgb`, `bake` to 33³); language `| grade(...)`, `| lut(...)` and the same without a clip for the whole frame, `Host::read_lut` (policy, `.cube`, ≤ 32 MB, parsed, fingerprinted); lint `MISSING_LUT`, `LUT_CHANGED`; render bakes each look (`bake_looks`) and applies `lut3d` (tetrahedral, `gbrp16le`/`gbrap16le` with explicit BT.709) in the V1 and overlay chains and on the joined frame before titles; OTIO metadata; topic `color`. FFmpeg filters were not used one by one (D30). Tests: `tests/grade.rs` (pixels vs. `look_rgb` within 4 levels; overlay; whole frame; lint), perception/core/lang unit tests. Schema 1,345 → 1,351. Original: `| grade(exposure=, contrast=, saturation=, temp=,
  tint=)` and `| lut("look.cube", mix=)` on clips (V1 and overlays) and the same on
  `project(...)` for the whole picture; applied in the SDR BT.709 stage after the conversions of
  P7.3 (FFmpeg `eq`/`colortemperature`/`lut3d`); `.cube` files go through `FsPolicy`, missing or
  unreadable LUTs are lint errors. Accept: pixels of known test colours after each control and
  after a known LUT (identity and a channel swap) on FFmpeg 6.1 and 9.0; `watch` of the
  timeline shows the grade; OTIO/FCPXML keep it in metadata.
- [x] **P9.3 More audio tracks.** Done: `audio_track_number`, `MAX_AUDIO_TRACK`, `Project::audio_track_id_mut` (tracks after the video tracks in number order), `BAD_TRACK` for other audio ids; `music(..., track=)` moving beds, `remove_music` on every track; observation per track; OTIO audio track per An, FCPXML lane −(n−1), EDL A2 only. Crossfades need no new rule (fades on two tracks). Tests: `tests/audio_tracks.rs` (levels alone and at the crossfade midpoint, a range continuing both fades, OTIO/FCPXML tracks), lang `music_goes_on_audio_tracks_a2_to_a9`. Original: Positioned audio tracks A2..A9 (`music(..., track="A3")`),
  overlapping beds on different tracks, crossfades between beds on one track; mix and lint
  per track. Accept: tones of overlapping beds measured in the mix at their levels, a crossfade
  measured at its midpoint, ranges continue both; exports map the tracks.
- [x] **P9.4 Proxies.** Done: `media::proxy` (`make_proxy`: the render's source conversions, fit into 1280x720, H.264 `-g 12 -bf 0`, passthrough timestamps, AAC; temp file then rename), engine `proxy.rs` (`inspect q=proxy id=`, cached at `<cache>/v1/media/<fp>/proxy-v1.mp4`, `use_proxies` on preview plans, `is_heavy`), analysis and watch source frames read the proxy, `RenderReport.proxies`, lint `HEAVY_SOURCE` + watch hint, CLI/MCP `proxy` query. Built on request, not automatically (D31). Tests: `tests/proxy.rs`, unit `proxies_fit_into_720p`; measured on 4K 10-bit HEVC (VERIFICATION.md). Schema 1,354 → 1,369. Original: Cinecut makes light proxies (e.g. 1280 px H.264 all-intra, cached by
  fingerprint) for heavy sources (4K, 10-bit HEVC) on demand, uses them for analysis, `watch`
  and previews, and the originals for final renders. Accept: the same shots/frames from proxy
  and original within measured tolerances; preview and analysis faster on 4K HEVC (measured);
  final renders unchanged.

### P10 — Editing depth (2026-12-15)

Open ROADMAP items, ordered by their use in editing real footage. P8.1 still waits for licensed
footage.

- [x] **P10.1 Ducking.** `music(..., duck=-12db, duck_fade=0.25s)`: `core::duck` (`Duck`,
  `merge`, `duck_keys`: own level plus an envelope with linear ramps, close regions merged),
  `Clip.duck`, `BAD_DUCK`; engine `duck.rs` (`heard`: transcript words, else sound outside
  measured silences, mapped through V1 placements and speed; `apply_ducking` on every plan and
  part), observation flag, OTIO metadata. Tests: `tests/duck.rs` (levels under V1, in a pause,
  half way up a ramp, in a range; words only with a transcript), core unit test. Decision D32.
- [x] **P10.2 Beats.** Done: `perception::beats` (three-band onset envelope at 100/s,
  autocorrelation tempo 60..200 BPM with a 120 BPM prior, phase, beats snapped to onsets; none
  without a clear pulse), `AudioAnalysis.tempo/beats` (analysis version 2), `inspect q=asset`
  line, `Host::beats`, `beat(x, n)` (asset: source time; placed clip: timeline time). Tests:
  unit click tracks at 90/120/150 BPM and a steady tone, lang `beats_are_times_in_the_source_or_on_the_timeline`,
  engine `tests/beats.rs` (AAC click track: 120 BPM, third beat of a bed at 1 s at 2.0 s).
  Downbeats and real-music accuracy not done/measured. Decision D33. Original: beat and
  downbeat detection for music (onset strength, tempo), shown in `inspect q=asset`/`watch
  mode=audio` and usable as times (`beat(bed, n)` or markers), so cuts land on the beat.
- [x] **P10.3 More transitions.** Done: `dip(d, color=)`, `wipe(d, dir=)`, `slide(d, dir=)` next
  to `dissolve`; `TransitionKind` (11 kinds, `xfade`, `dip`), `Segment.transition`; wipes and
  slides via `xfade`, dips as symmetric linear fades (trim + fade + concat); OTIO
  `Custom_Transition` with the kind, EDL/FCPXML as named dissolves. Tests:
  `dips_wipes_and_slides_draw_their_frames` (frame colours at a quarter and the middle of each
  kind, frame counts), lang `dips_wipes_and_slides_are_transitions`. Decision D34.
- [x] **P10.4 Easing.** Done: `Ease` (linear, ease, ease_in, ease_out, hold) and `Curve` (ease and
  the `span` a split leaves) on every key; `key_value`, exact `Keys::split`; eased FFmpeg
  expressions; per-key `(t, v, "ease")` and call-level `ease=`; `BAD_KEYS` for bad spans;
  ducking over eased beds. Tests: core `eased_keys_follow_their_curves_and_split_exactly`, lang
  `keys_take_an_ease_each_or_for_the_call`, engine `tests/easing.rs` (levels at 0.5/1/1.5 s of an
  eased ramp, hold, the same after a split; an `ease_in` overlay at a quarter of the way at half
  the time). Decision D35.
- [x] **P10.5 Segment render cache.** Done: previews are cut into content-defined parts
  (`plan::cache_parts`: a boundary at a V1 hard cut when the starting segment's hash is 0 mod 4,
  at most 30 s apart) and `media::render::PartCache` keeps each part's picture and sound under
  `<cache>/parts`, keyed by the FFmpeg arguments (temporary title/look files by content, inputs
  by size and mtime, the FFmpeg version), LRU-trimmed at 2 GiB; the report says how many came
  from the cache. Finals do not use it. Test: `tests/part_cache.rs` (unchanged preview: all parts
  reused; after shortening one clip all but the parts around it reused, frames checked). Measured
  on 72 s of 1080p in 48 clips: 3.96–4.48 s before, 4.7 s with an empty cache, 0.82 s unchanged,
  1.49 s after a local edit (12 of 14 parts reused). Decision D36.

### P11 — Text that fits the film (2026-12-25)

- [x] **P11.1 Look of titles and subtitles.** Done: `core::text` (`TextStyle`, `Preset`, `Weight`,
  `FontFile`, `Shadow`; shared by `Title`, `Subtitles`, `PlannedTitle`), `style=`, `weight=`,
  `font=`/`face=`, `outline=`, `outline_color=`, `shadow=`, `radius=`, `padding=`,
  `line_height=`, `margin=` in `title()` and `subtitles()`; `perception::text::Font` (bundled
  weights, faces of files), Gaussian shadow, rounded box; `media::fonts`; lint `MISSING_FONT`,
  `FONT_CHANGED`, glyph checks for burned-in subtitles, `TEXT_TOO_SMALL` by the shorter side.
  Tests: golden hashes of 0.4.1 titles, JSON byte for byte, weights, collections, shadow, box
  geometry, engine `tests/text_style.rs` (pixels of rendered files, reopened projects, preview
  caches after a style or font change). Decision D44.
- [x] **P11.2 Checked speech.** Done: `inspect(q="transcript", id=, from=, to=, verify=true)`;
  `core::hearing` (`agree`: alignment and votes), `Transcriber::hear` (six passes in one run),
  `media::lock` (one speech-model run at a time on the machine), engine `hearing.rs` (cache per
  range, reply, lint `SUBTITLE_UNCONFIRMED` and `SUBTITLE_UNCHECKED`), CLI `--verify`. Tests:
  core unit tests, engine `tests/hearing.rs` and `tests/transcripts.rs` (stub), CLI and MCP.
  Schema 1,421 → 1,446. Decision D45.

### P12 — Effects: an engine, not a collection (planned 2026-12-25)

**Goal.** An agent can make an effect Cinecut has never heard of, in Cine-Pipe, look at it,
correct it and use it in the edit: graphics over footage, full-frame cards between shots, inserts
with a treated picture, animated text. Cinecut ships the engine; collections are separate files.

**Owner's decisions.**
- Extend Cine-Pipe and the API; no second language.
- Effects are a tool that is there when needed. No text, lint or hint may suggest adding one.
- No built-in collection now. The effects in the tests prove that the engine is sufficient; they
  are not a product. A collection must be possible later without touching Cinecut (`import()`).
- Release and tag only when the owner says so.

**What 0.5.0 can and cannot do.** A mock-up (grey insert with a viewfinder frame, blinking REC and a
running timecode) worked with `grade(saturation=0)` and `place(fx, at=start(c))`: assembly, anchors,
transparency and `watch` of the timeline are there. The frame itself had to be drawn by an outside
script, one SVG per frame, and joined into a transparent MOV. Missing: drawing, anything that
depends on time except keyframes, user-defined operations, picture operations other than grade/LUT
(V1 clips cannot even be scaled), freeze and speed ramps. `watch target=<clip>` shows untouched
source frames (`engine/src/watch.rs`, `subject`), and the cache has no size limit.

**Target syntax** (adjust where the parser demands it, keep the meaning):

```python
effect viewfinder(label="REC", color="white") {
  k = ease_out(t / 0.35s)                       # a local value; may depend on time
  picture | grade(saturation=0)                 # layer 1: the clip's own picture
  draw("""<svg viewBox="0 0 {w} {h}">… opacity="{k}" … {label} {timecode(t)} …</svg>""")   # layer 2
}
aside = talk | trim(29.4s, 32.6s) | viewfinder(label="REC")   # any clip on any video track
card  = draw("cards/chapter.svg", dur=3s, title="Day two")    # a silent clip for V1 or V2..V9
timeline(a, card, aside, b)
import("packs/news.cine")                                     # effect definitions only
```

**Model.**
1. An effect is an ordered stack of layers: `picture` (may appear several times), `draw(...)`,
   `fill(color)`. Layers take operations (P12.6). Every number in it may be an expression.
2. Time: `t` from the clip's start, `dur`, `p` (0..1), `frame`, `fps`; `w`, `h` are the project's
   frame, so previews draw the same composition smaller (D17).
3. Frame n depends only on the definition, the arguments, the input frame and the settings: no
   state between frames, no clock, `random(seed)` is a hash. Hence exact ranges and parts,
   frames in parallel, a cheap `watch`, a content-addressed cache.
4. Order on a clip: source, speed, grade/LUT, effects as written, transform, fades. Sound untouched.
5. `split()` stays render-identical: the halves keep the effect's clock (offset and full length).
   Trims restart it: an effect belongs to the clip, not to the material.
6. Re-defining an effect changes every use, like a sequence. Its text and the text of its drawings
   are stored in the project, so editing or losing a pack never changes an old film; images and
   fonts stay files with fingerprints (missing: error, changed: warning, as for fonts).
7. A project that uses drawings or effects is written as format version 2, so an older Cinecut
   refuses it (`Project::from_json` already does) instead of rendering without them. Every other
   project stays version 1, byte for byte.
8. Errors name the effect and line:col, inside drawings too. Nothing is dropped silently: an
   unsupported SVG element is an error that names it.
9. Inputs of an effect are a list from the start (one `picture` until P12.8).

**Rendering.**
- Drawings: SVG through `resvg` (pure Rust, MIT/Apache-2.0, no browser; its README promises the same
  pixels on every platform). Default features off: no system fonts, only the bundled Inter and font
  files through `FsPolicy`. References to files or URLs inside an SVG are refused; images come in
  as parameters. tiny-skia pixels are premultiplied, overlays expect straight alpha.
- Picture operations are Cinecut's own arithmetic on RGBA frames in encoded BT.709 (as D5, D16,
  D30; the pipes carry 4:2:0, D46), not FFmpeg filters: equal on every FFmpeg, any parameter can follow time, testable without
  FFmpeg. Filter strings from an agent are never accepted.
- Baking: FFmpeg decodes the clip (after speed, rate and look) into a pipe, frames are computed on
  several threads, a second FFmpeg writes an intra-only intermediate at the render's fitted size,
  and the existing graph reads it like any source. Picture and sound already run apart (D29), so
  the sound keeps reading the original. Without effects no code path changes. `process.rs` gives
  processes nothing on stdin today: the new two-pipe function needs the same timeouts and
  cancellation, and no deadlock when either side dies.
- New pure crate `cinecut-effects` (templates, layers, pixel operations) on core and lang; media
  moves the frames, engine joins them. A panic in a third-party renderer must end as an error.
- Limits: evaluation steps, SVG size and nodes per frame, canvas size, blur radius.

**Considered and rejected.** HTML in headless Chrome inside Cinecut (a browser to install, results
tied to its version); raw FFmpeg filter strings (unsafe, differ between versions); an embedded
script language (a second language; reconsider only if expressions and loops prove too weak); GPU
shaders (differ between machines).

- [x] **P12.1 Measure, then decide.** Done; numbers and choices in D46. Gates met: drawing 36 to 990
  fps on one thread, pipe → drawing → pipe 149 to 414 fps at 1080p (gate 30; with real 2.7K HEVC the
  decoder is the limit, 21 to 26 fps, as it is without effects), binary +3.0 MB (gate 4). resvg with `text` and `raster-images`; 4:2:0 frames in the pipes with our own conversion,
  untouched samples copied; FFV1 intermediates; minimum Rust stays 1.89.
- [x] **P12.2 Expressions over time.** Done in `cinecut_lang::fx`: `mod(a, b)` instead of `%` (`10%` is a
  number), definitions do not use other effects (they are combined on the clip). Comparisons,
  `and`/`or`/`not`, `if(c, a, b)`; `min max
  abs floor ceil round sqrt pow sin cos clamp lerp`; `ease ease_in ease_out` with the curves of
  keyframes, `keys([(t, v, ease)...])`, `blink`, `random(seed)`, `noise(x, seed)`; `mix` of colours;
  `timecode fixed upper len words chars text_width`. Triple-quoted strings. Templates: `{expr}`,
  `{for i, x in list}`, `{if}`/`{else}`, `{end}`, `{{`/`}}`; inserted values are XML-escaped. `t`
  exists only inside effects and drawings. `text_width` comes through a trait like `Host`, because
  lang depends on core only. Accept: table tests, limits, error positions, every existing script
  evaluates as before.
- [x] **P12.3 Drawings as clips.** Done; the drawn frames are the same on macOS (arm64) and Linux (x86-64). `draw(svg or file, dur=, name=value...)` makes a generated source:
  a clip without sound for V1 (over black) and V2..V9, with trim, transform, keys, fades, grade,
  anchors, split, sequences and dissolves. The plan leaves its path to the engine, which draws at
  the render's size. First golden tests of old projects: framemd5 of a render, bytes of the JSON.
  Accept: hashes of drawn frames equal on macOS and Linux in CI; pixels of the exported file; a
  range and split parts equal the full render; preview and export show one composition; Cyrillic;
  reopened project; cancelling leaves no files.
- [x] **P12.4 Effects on clips.** Done, with FFmpeg 9.1 and 6.1. Long renders are split so that the
  painted pictures of one part take at most about 2 GB. `effect name(params) { }`, `| name(args)`, `import()`, layers
  `picture` (with grade/LUT), `draw`, `fill`; `Clip.fx`; baking; `inspect q=effects` (parameters
  and uses; with `id=` the source, to copy and change). Accept: the viewfinder written only in
  Cine-Pipe; an effect that only passes `picture` through moves no pixel by more than the rounding
  measured in P12.1 and leaves the sound bit-identical; dissolves into and out of an effect clip;
  sped and rate-converted clips; `split` identical; clear errors for unknown, recursive and unused
  parameters or names.
- [x] **P12.5 Seeing and checking.** Done. Also `BAD_EFFECT` for a frame that cannot be
  drawn between those eval checks, and one finding for one definition on many clips. `watch target=<clip>` shows a clip with effects as it will look,
  computing only the frames shown, without a render; `watch target="effect:name"` shows a definition
  with its default parameters over a neutral picture. Lint on computed frames:
  `TEXT_OUTSIDE_SAFE_AREA` and `TEXT_TOO_SMALL` for text inside drawings, `EFFECT_EMPTY` (draws
  nothing), `FLASHING` (more than three opposing brightness swings in a second). Unchanging frames
  are drawn once. The cache gets a size limit, least recently used first.
- [x] **P12.5b Long clips.** Footage that cannot be seeked to a frame (another rate than the timeline,
  a changed speed) is decoded from the clip's start in every part, so an effect over one clip of n
  parts (a part is about 45 s at 1080p) decodes about n²/2 parts. Measured (M2 Pro, 60 s of 2.7K HEVC
  at 59.94 fps in a 30 fps film, 2 parts): 33 of 112 s go into frames that are dropped. Decode it once: `painted::jobs`
  marks a job that continues the one of the previous part (same graph, `skip` = previous skip +
  count); the decoder stays alive across parts and blocks on its full pipe between them. The frames
  come from the one graph of a whole render, cut at the same numbers. A part taken from the cache
  reads and drops its frames, or ends the decoder. Accept: frames equal to today's, bit by bit;
  cancel and failures leave no process; time of a 5-minute 59.94 fps clip under an effect.
  Done (D49): `painted::link` and `painted::Painting`, `process::Decoder`, `run_continued`,
  `skip_frames`. Frames of V1 segments and overlays are those of a decoder per part, bit for bit,
  for every split tested (1.5x, variable rate with a gap, 25 fps, fades, dissolves); a decoder
  that waits ends with the render on an error, a panic, a cancel or a killed FFmpeg, and when
  Cinecut is killed. At most 4 wait (about 180 MB each at 1080p); a cached part passes the frames
  on when they are at most twice those decoded, else ends the decoder. Measured (M2 Pro, release,
  5 minutes of 1080p H.264 at 59.94 fps under an effect in a 30 fps film, export in 7 parts,
  same output bytes): 107.7 s → 91.6 s, processor time 654 → 521 s. Decoding this light footage
  once takes 4.8 s (39 s of processor time), and 7 parts decoded it 4 times over; the gain grows
  with the number of parts and with what the footage costs to decode. Not changed: the sound of such
  clips, music, and such footage without effects across parts are still decoded from their start in
  every part (an overlay of 2 minutes of that clip over 4 parts of a preview: 8.4 s, against 5.1 s
  for the same overlay cut at the parts; music: under 0.1 s); see P13.1.
- [ ] **P12.5c A seam that fails verification.** Found while testing P12.5b, older than it: a render
  in parts can end with "frame rate 30.01 != expected 30". The edit list of one part says 666 ms
  where its header says 667, so the joined picture is 0.65 ms short. Seen without effects: V1 25 fps
  footage 0-1000 ms, then a clip of a variable rate 300-1300 ms; V2 a clip at 1.5x with 200 ms fades,
  scale 0.5, from 300 ms; parts of 20 frames. Accept: that film renders in parts with the exact rate
  and frame count, on FFmpeg 6.1 and 9.1.
- [ ] **P12.6 Treating the picture.** Operations on layers, all parameters over time:
  `transform(scale, pos, rotate, opacity, crop)`, `mask(svg | round=)`, `blend(mode)`, `blur`,
  `sharpen`, `pixelate`, `vignette`, `grain`, `shift` of colour channels. Accept: a picture in a
  rounded frame over its own blurred copy; a glitch from shifted copies; a push-in on V1; each
  operation tested on synthetic frames; speed measured against P12.1.
- [ ] **P12.7 Time.** `freeze(at=, dur=)` and speed ramps on clips. Separate from drawing, because
  speed takes part in every time mapping (anchors, transcripts, subtitles, ducking, beats). Accept:
  exact frame counts, words and subtitles follow, `split` identical, the sound rule documented.
- [ ] **P12.8 Two pictures.** Clips as effect parameters (split screen) and effects as transitions
  between V1 clips (`from`, `to`, `p`). Accept: a split screen and a custom transition written in
  Cine-Pipe; frame counts of dissolves unchanged.
- [ ] **P12.9 Agents.** Documentation lands with every item; this is the final pass. First test on
  2026-12-25, before 0.6.0, with the public pages and the CLI only: a film leader, a colour change and a
  chat bubble with typed text were made without a failed eval, and the ordinary edit used no effect.
  Left from their reports: `inspect q=status` in a new process says `export: none` although the exported
  file is there; no maximum over a list; no name for the length of the film; no short list of reserved names;
  errors of the renderer point at the start of a `draw(` instead of the element; a pattern on a shape of
  1e-5 px ends in a panic of usvg, reported as an error. Topics `effects`
  and `drawing`, SPEC within its 1,700 bytes (2 left: consolidate first), MCP schema at most 1,490
  tokens, LANGUAGE, PROJECT_FORMAT, ARCHITECTURE, MCP, SKILL.md. Two fresh agents that know only the
  MCP texts: one is asked for an effect no document describes, and makes, watches, corrects and
  uses it; the other gets an ordinary edit without a word about effects, and uses none.

After P12.5 the engine is useful on its own: propose a release to the owner there.

**Not in P12:** a collection, tracking of moving objects, cutting people out of the background, 3D,
simulations with state, Lottie or After Effects import, sound effects. A finished video with
transparency from any tool still goes in through `place()`.

### P13 — After the effects (opened 2026-12-26)

- [ ] **P13.1 Exact seeking of footage at a constant rate.** Footage at another constant rate than the
  timeline's is decoded from the clip's start, because a seek does not say which frame it lands on.
  The plan knows both rates, so it can compute the source frame shown at each timeline frame and
  start there, with timestamps relative to the clip. That ends the repeated decoding of P12.5b's
  leftovers (plain overlays, plain clips split by a render with effects, sound) and the slow start of
  a range inside such a clip. Changed speeds and variable rates stay as they are. Accept: frames
  equal to today's, bit by bit, for 24, 25, 29.97, 50 and 59.94 fps footage in films of 24, 25, 30
  and 60 fps, ranges and parts included.

---

## 3. Definition of done (every item)

1. Code in the right crate; no new `unsafe`; no unwraps outside tests.
2. Unit tests + FFmpeg-backed integration test that inspects real output where media is involved.
3. `cargo fmt --check`, `cargo clippy -D warnings`, `CINECUT_REQUIRE_FFMPEG=1 cargo test --workspace`
   pass locally and in `scripts/ci_linux.sh`; GitHub CI green on Linux and macOS.
4. Docs updated: `docs/LANGUAGE.md` / `docs/MCP.md` / `docs/PERCEPTION.md` as relevant, `SPEC` or
   topics, `ROADMAP.md` status, `docs/STATUS.md` snapshot, this file's checkbox.
5. MCP schema size re-measured if tool descriptions changed (docs/MCP.md, docs/VERIFICATION.md).
