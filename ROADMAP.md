# Roadmap

Status legend: ✅ done · 🟡 partial · ⬜ planned

## Milestone 0 — Foundation ✅
- ✅ Workspace (8 crates, acyclic), lints (`clippy -D warnings`, `unsafe_code = forbid`), rustfmt, CI workflow
- ✅ Exact time (flicks), rational frame rates, range/rounding rules
- ✅ Architecture, decisions, plan, status documents
- ✅ Linux CI parity (`scripts/ci_linux.sh`); minimum FFmpeg 6.0 documented, `cinecut-core doctor` warns below it

## Milestone 1 — Minimum complete agent editing loop ✅
- ✅ Import any number of sources with real metadata (ffprobe) and fingerprints
- ✅ Representative frames, timestamped contact sheets, actual images over MCP
- ✅ Source ranges, sequential timeline, trims, gaps, source audio (or silence)
- ✅ Save/load project (versioned JSON, autosave)
- ✅ Low-res preview render; watch the rendered timeline over MCP
- ✅ Revise, roll back invalid edits (atomic eval, strict mode), undo/redo/checkpoints
- ✅ Verified MP4 export (frames, duration, streams probed after encoding)
- ✅ Recorded agent session ([docs/DEMO.md](docs/DEMO.md))

## Milestone 2 — Perception and intelligence 🟡
- ✅ Shot (hard cut) detection, black, freeze, motion, exposure per shot
- ✅ Scene-aware sheets (one frame per shot), hierarchical inspection (shots → range → frames)
- ✅ Persistent content-addressed analysis cache (analyses, frames, previews)
- ✅ Waveforms, silence detection, sample peak, clipping, BS.1770 integrated loudness
- ✅ Agent-authored annotations; tag/text queries
- ✅ Optional transcription backend (whisper.cpp CLI), word timestamps, `inspect q=transcript`, cached per source and model
- ✅ Transcript search (`inspect q=search`, also annotations), `phrase()` selection, transcript lines in `watch mode=audio` (also on the timeline), `CUT_IN_SPEECH` lint
- ✅ Checked speech (`inspect q=transcript verify=true`): six passes over one line, votes per word, nothing chosen; lint `SUBTITLE_UNCONFIRMED`, `SUBTITLE_UNCHECKED`
- ✅ Dissolve and fade detection in source footage (shots split at their middle)
- ✅ Sharpness per shot (Laplacian variance at 320 px), `BLURRY_SHOT` lint
- ✅ Cross-project annotation library keyed by fingerprint (`source=library` in `inspect q=annotations`)
- ⬜ SQLite index when needed

## Milestone 3 — Nonlinear editing 🟡
- ✅ Music/ambience bed on A2: positioned, sample-accurate, mixed under V1 without normalization
- ✅ Overlay video tracks V2–V9 (`place()`): cutaways and picture in picture (`transform(scale=, pos=, opacity=, crop=)`), frame-exact alpha fades, source sound mixed, `OVERLAY_OUTSIDE_FRAME`/`VIDEO_OVERLAP` lint
- ✅ Audio tracks A2–A9 (overlapping beds across tracks, crossfades by fades)
- ✅ Ducking under dialogue (`duck=`: transcript words or measured sound, keyframed)
- ✅ Dissolves between V1 clips (picture `xfade` + sound `acrossfade`, frame- and sample-exact, range renders never cut one)
- ✅ Text rasterizer for titles/subtitles: bundled Inter (OFL), kerning, outline, box, wrapping, RGBA PNG (rendered by Cinecut, not `drawtext`)
- ✅ Titles on track T1 (`title()`: position, size relative to the frame, box or outline, frame-exact fades, safe-area/size/glyph lint)
- ✅ Look of titles and subtitles: styles (`classic`, `clean`, `boxed`), four Inter weights, font files, outline, soft shadow, rounded box, line height, margin
- ✅ Subtitles: from SRT/VTT or transcripts (following the cut), burned in or exported as SRT/VTT, `SUBTITLE_OVERFLOW` lint
- ✅ Clip speed (`speed()`: exact ratio, frame mapping like rate conversion, pitch-preserving `atempo`, frame-exact ranges)
- ✅ Other transitions (dip to black/white, wipes, slides)
- ✅ `split(clip, at=)` into stable halves on every track, render-identical
- ✅ Edits relative to the cut: `trim_in`/`trim_out` (ripple on V1), `roll`, `slip`
- ✅ Timeline markers (`marker()`), usable as times
- ✅ Nested sequences (`sequence()`), expanded in place
- ⬜ Revision-aware incremental render planning
- ✅ Effects made by agents in Cine-Pipe: drawings (`draw()`, SVG over time), effect definitions with parameters, layers with opacity, grade and LUT, files of effects (`import()`), `watch` without a render, lint of drawn text, empty effects and flashing; no built-in collection ([docs/EFFECTS.md](docs/EFFECTS.md))
- ✅ Long clips under an effect decoded once instead of once per part (docs/PLAN.md, P12.5b)
- ⬜ Picture operations in effects: transform, mask, blend, blur, sharpen, vignette, grain, channel shift (P12.6)
- ⬜ Freeze frames and speed ramps (P12.7); clips as effect parameters (split screen) and effects as transitions (P12.8)

## Milestone 4 — Professional workflow ⬜
- ✅ Proxies of heavy sources for watch, analysis and previews (`inspect q=proxy`)
- ✅ Segment render cache (previews: content-defined parts, keyed by their FFmpeg runs)
- ✅ Colour management for SDR BT.709 output: renders tagged BT.709, BT.601 and full-range sources converted, HDR (PQ/HLG) tone-mapped with `zscale`, non-square pixels honoured; `watch` shows sources the same way
- ✅ Colour grading (`grade()`: exposure, contrast, saturation, temperature, tint) and `.cube` LUTs on clips and on the whole frame
- ⬜ Curves, colour wheels, keyframed grades, HDR output
- ✅ Loudness normalization targets (`project(loudness=-14)`: measured mix, one gain, −1 dBFS limiter, verified export)
- ✅ Linear keyframes for volume and overlay scale/position/opacity
- ✅ Beat detection and `beat()` times for cutting to music
- ✅ Easing curves (ease, ease_in, ease_out, hold)
- ⬜ Downbeats
- ✅ SRT/WebVTT subtitle export
- ✅ OpenTimelineIO export (`export kind=otio`)
- ✅ EDL (CMX3600) and FCPXML 1.10 export
- ⬜ Agent benchmark against raw FFmpeg on licensed real footage

## Milestone 5 — Performance and distribution ⬜
- ✅ Dense contact sheets decoded in one sequential pass (3.7x faster on long-GOP 1080p)
- ✅ Hardware decode for analysis where measured faster (VideoToolbox for 10-bit HEVC), with a software fallback
- ⬜ Profiling; native bindings evaluation
- ✅ One-command install (`install.sh`: FFmpeg, the release binary or a source build, MCP server + skill for Claude Code and Codex)
- ✅ Release binaries on tags (macOS arm64/x86_64, Linux x86_64/aarch64 musl, Windows x86_64) with SHA256SUMS
- ✅ MCP 2026-07-28 (stateless requests, `server/discover`) next to the `initialize` versions; `inspect`/`watch` of sources answered while a render runs
- ✅ Undo history and checkpoints persist next to the project file (size-capped sidecar)
- ⬜ Stable API and project schema
