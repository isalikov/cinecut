<p align="center">
  <img src="assets/logo.svg" alt="Cinecut Core logo" width="88" height="88">
</p>

<h1 align="center">Cinecut Core</h1>

**The video editing engine for AI agents.** Give your coding agent a folder of footage and ask for a cut: Cinecut Core lets it watch real frames and waveforms, edit a frame-accurate timeline, preview the result, catch technical problems and export a verified MP4. It does not generate video and does not invent what is in the footage — the agent looks, decides and edits.

## Start

Paste this to your agent (Claude Code, Codex or another one that can run shell commands):

```text
Install Cinecut Core: curl -fsSL https://raw.githubusercontent.com/isalikov/cinecut-core/master/install.sh | sh
```

The installer adds FFmpeg if it is missing, downloads the `cinecut-core` binary of the latest release (or builds it from source where there is none), checks it with `cinecut-core doctor`, and registers it with Claude Code and Codex as an MCP server (plus the `cinecut-core` skill for Claude Code). Restart the agent in the folder with your clips and ask, for example:

- *Look at the clips in this folder and cut a 30-second teaser from the best shots, with a title at the start.*
- *Put music.mp3 under it at −18 dB, fade it out over the last two seconds and export final.mp4.*
- *Check the cut for problems and show me a storyboard of it.*

Manual installation, other MCP clients, requirements and optional speech transcripts: [docs/INSTALL.md](docs/INSTALL.md).

## What the agent gets

- **Eyes and ears**: contact sheets, a frame per shot, exact frames around a cut, waveforms — of the source clips and of the rendered timeline.
- **Fast looks at heavy footage**: a 720p proxy of 4K or 10-bit sources on request, about 5x faster sheets, analysis and previews; exports use the originals.
- **Measurements, not guesses**: hard cuts, dissolves and fades, black and frozen frames, blur, silence, clipping, loudness; optional word-level transcripts (local whisper.cpp) with phrase search and a check that shows which words of a line hold up before it is captioned.
- **A timeline it edits in a small language** (Cine-Pipe): trims, gaps, dissolves, fades, speed, split/roll/slip, overlays and picture in picture, titles, subtitles, music and ambience on several tracks (ducking under dialogue), keyframes, colour grades and `.cube` LUTs, a loudness target. Every edit is atomic and can be undone.
- **Effects and motion graphics it writes itself**: drawings in SVG that follow time and effects with parameters (a lower third, a viewfinder with a running timecode, a counter), written as text in the same language, looked at frame by frame without a render, kept in files that other projects import. There is no built-in collection: it is a tool for when the edit needs one ([docs/EFFECTS.md](docs/EFFECTS.md)).
- **Critique**: lint flags cuts inside words, text outside the safe area or too small, dangerous flashing, blurry shots, clipping and more.
- **Delivery**: an MP4 that is checked after encoding (frames, duration, audio), SRT/VTT subtitles, OpenTimelineIO, EDL and FCPXML for other editors.

Status: in active development; the [latest release](https://github.com/isalikov/cinecut-core/releases/latest) says what is new, [ROADMAP.md](ROADMAP.md) and [docs/STATUS.md](docs/STATUS.md) what is planned. To update, run the installer again and restart the agent.

Up to 0.6.0 this project was called Cinecut, and its command and MCP server `cinecut`. The installer moves an old install to the new name; project files (`.cinecut`), settings and caches stay as they are.

## Without an agent

The same engine is a command-line tool, and other applications can build on it: over MCP (stdio), through the CLI with `--json`, or as Rust crates (`cinecut-engine`):

```bash
cinecut-core scan footage/                                   # what is in the clips: shots, black, silence, loudness
cinecut-core watch footage/a.mp4 --mode shots --out a.jpg    # one frame per shot
cinecut-core eval edit.cine --project edit.cinecut --preview sheet.jpg
cinecut-core export edit.cinecut --out final.mp4
```

`cinecut-core --help` lists every command; [docs/INSTALL.md](docs/INSTALL.md#command-line) has a runnable example.

## Documentation

| | |
|---|---|
| [docs/INSTALL.md](docs/INSTALL.md) | requirements, manual install, connecting any MCP client, transcripts, uninstalling |
| [SKILL.md](SKILL.md) | how an agent should work with Cinecut Core |
| [docs/LANGUAGE.md](docs/LANGUAGE.md) | Cine-Pipe, the editing language |
| [docs/EFFECTS.md](docs/EFFECTS.md) | making drawings and effects, with examples to copy |
| [docs/MCP.md](docs/MCP.md) | the five MCP tools |
| [docs/PERCEPTION.md](docs/PERCEPTION.md) | what Cinecut measures and shows |
| [docs/VERIFICATION.md](docs/VERIFICATION.md) | what the tests check, measured benchmarks |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), [docs/DECISIONS.md](docs/DECISIONS.md) | design, security model, decisions |
| [docs/DEMO.md](docs/DEMO.md) | a recorded agent session |
| [AGENTS.md](AGENTS.md) | developing Cinecut Core |

## License

[MIT](LICENSE). The bundled fonts `assets/fonts/Inter-*.ttf` (Inter 4.1 by The Inter Project Authors) are under the SIL Open Font License 1.1 ([assets/fonts/Inter-LICENSE.txt](assets/fonts/Inter-LICENSE.txt)). Cinecut Core contains no code from Sculta (GPL-3.0-or-later); it is an independent implementation that only takes architectural ideas from it. FFmpeg is invoked as an external program and is not bundled; distributions that bundle FFmpeg must follow FFmpeg's own license (LGPL or GPL depending on the build).
