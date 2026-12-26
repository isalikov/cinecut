//! cinecut-lang: the Cine-Pipe editing language.
//!
//! `lexer` -> `parser` (AST with source locations) -> `eval` (validated execution against a
//! working copy of a project). Evaluation is pure apart from the `Host` trait, through which
//! the engine imports media and serves indexed analysis. There is no shell, file write or
//! network access in the language.

pub mod ast;
pub mod error;
pub mod eval;
pub mod fx;
pub mod lexer;
pub mod parser;

pub use error::LangError;
pub use eval::{Host, Outcome, TextFile, is_assignable};

use cinecut_model::Project;

/// Parse and evaluate `src` against `base`. Errors are rendered with line, column and a caret.
pub fn eval_source(base: &Project, src: &str, host: &mut dyn Host) -> Result<Outcome, String> {
    let program = parser::parse(src).map_err(|e| e.render(src))?;
    eval::eval_program_in(base, &program, src, host).map_err(|e| e.render(src))
}

/// Parse a time argument as used by tools and the CLI: `12.4s`, `500ms`, `48f` (frames at
/// `fps`), `1.5min`, `01:15.5` / `1:02:03.5`, or a bare number of seconds.
pub fn parse_time(text: &str, fps: cinecut_model::Rate) -> Result<cinecut_model::Time, String> {
    use cinecut_model::Time;
    let t = text.trim();
    if t.contains(':') {
        return eval::parse_clock(t);
    }
    let split = t.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(t.len());
    let (num, unit) = t.split_at(split);
    let num = num.trim();
    let secs = |n: &str| Time::parse_secs(n).map_err(|e| e.0);
    match unit.trim().to_ascii_lowercase().as_str() {
        "" | "s" => secs(num),
        "ms" => Ok(Time(
            cinecut_model::time::div_round(secs(num)?.0 as i128, 1000) as i64,
        )),
        "min" | "m" => secs(num)?
            .0
            .checked_mul(60)
            .map(Time)
            .ok_or_else(|| "time out of range".to_string()),
        "f" => num
            .parse::<i64>()
            .map(|n| fps.frames_to_time(n))
            .map_err(|_| format!("invalid frame count '{t}' (frames must be whole numbers)")),
        other => Err(format!(
            "unknown time unit '{other}' in '{t}' (use s, ms, f, min or MM:SS.mmm)"
        )),
    }
}

/// Compact language reference (shown in the MCP `eval` tool description and `cinecut-core spec`).
pub const SPEC: &str = r#"One statement per line; # comments; a leading | continues a line.
Time: 2.5s 500ms 48f (frames) 1.5min 01:15.5; bare numbers = seconds; ranges [from,to).
a = load("a.mp4")   import (read-only)
c = a | trim(from, to)   source time; trim(from, dur=3s); on a clip: clip-relative
c = a | shot(3)   3rd shot (needs watch mode="shots")
c = a | phrase("lazy dog", n=2)   spoken words (needs a transcript)
| mute | loudness(-21) | volume(-6db) | volume(keys=[(0s,-20db),(2s,0db)]) | fade_in(0.5s) | fade_out(1s) | speed(2) | trim_in(+0.5s) | trim_out(-1s) | grade(exposure=1) | lut("x.cube")
timeline(c1, gap(1s), c2, dissolve(0.5s), c3)   set V1 (asset = whole file); append(c3) insert(c, after=|before=|at=N) remove(c|N) split(c, at=1s) roll(a, b, 5f) slip(c, 5f)
s = sequence(a, b)   a nested V1 clip
pip = place(c | transform(scale=0.4, pos=(0.75,0.25)), at=1s, track="V2")   on V2..V9; scale/pos/opacity take keys too
bed = music(song, at=2s, duck=-12db)   music on A2..A9
t = title("Hi", at=2s, dur=3s, fade=0.3s)   text on T1
subtitles("x.srt") or subtitles(from=a)   burned-in cues; export kind=subtitles
annotate(a, from, to, "text", tags=[...])   annotate(c, "text")
marker(12s, "drop")   later: at=marker("drop")
project("Name", fps=30, size=(1920,1080), loudness=-14)   del("name")
dur(x) shots(a) beat(bed, 4); t0 = 12.4s persists
Re-assigning a name updates it. V1 is magnetic: clips butt together, gap() inserts black+silence, dissolve(d)/dip/wipe/slide overlap neighbours by d; V2+, A2+, T1 are positioned; at=start(c)+1s follows clip c (also end(c)). Topics: time, lint, watch, annotations, audio, transitions, speech, titles, subtitles, overlays, editing, color, effects (draw, effect)."#;

/// Progressive documentation topics.
pub fn topic(name: &str) -> Option<&'static str> {
    Some(match name.trim().to_ascii_lowercase().as_str() {
        "time" | "speed" => TOPIC_TIME,
        "lint" => TOPIC_LINT,
        "watch" => TOPIC_WATCH,
        "annotations" | "annotate" => TOPIC_ANNOTATIONS,
        "audio" | "music" => TOPIC_AUDIO,
        "transitions" | "transition" | "dissolve" => TOPIC_TRANSITIONS,
        "speech" | "transcript" | "phrase" => TOPIC_SPEECH,
        "titles" | "title" | "text" => TOPIC_TITLES,
        "subtitles" | "subtitle" | "srt" => TOPIC_SUBTITLES,
        "overlays" | "overlay" | "place" | "transform" | "pip" => TOPIC_OVERLAYS,
        "editing" | "edit" | "split" => TOPIC_EDITING,
        "color" | "colour" | "grade" | "lut" | "hdr" => TOPIC_COLOR,
        "effects" | "effect" | "draw" | "drawing" | "drawings" | "fx" => TOPIC_EFFECTS,
        _ => return None,
    })
}

pub const TOPICS: &[&str] = &[
    "time",
    "lint",
    "watch",
    "annotations",
    "audio",
    "transitions",
    "speech",
    "titles",
    "subtitles",
    "overlays",
    "editing",
    "color",
    "effects",
];

const TOPIC_TIME: &str = r#"Time semantics
- Canonical time is integer flicks (1/705600000 s): exact for 23.976/24/25/29.97/30/50/59.94/60 fps and 8-192 kHz audio. No floating-point seconds are stored.
- Source time 0 is the first presented frame of a file (container start offsets are removed).
- All ranges are half-open [from, to). A clip's timeline length is round((to-from)/speed*fps) whole frames, ties to even; the effective source out point is from + speed*frames/fps (speed 1 unless set).
- 48f means 48 frames at the project frame rate. 01:15.5 is 1 min 15.5 s; 1:02:03 is h:mm:ss.
- Sources at a different frame rate are resampled to the project rate (nearest frame); VFR sources likewise.
- Audio sample counts derive from cumulative frame positions, so A/V stay in sync within one sample at any length.
Speed: c | speed(2) plays twice as fast, speed(0.5) at half speed (0.1..10; BAD_SPEED otherwise). The factor is an exact ratio (1.25 = 5/4).
- A clip lasts round(source length / speed * fps) frames, ties to even; timeline frame k shows the source frame nearest to src_in + k*speed/fps (at 0.5x a source at the timeline rate shows each frame twice). trim/phrase still select source time; fades and dissolves are timeline durations; dur(c) is the timeline length.
- Sound is time-stretched with its pitch kept (FFmpeg atempo, in steps of 0.5..2) and cut to the exact sample count; works on V1, overlay and A2 clips.
- A range render that starts inside a sped or rate-converted clip decodes it from its start, so it shows exactly the frames of the full render."#;

const TOPIC_EFFECTS: &str = r##"Drawings and effects: pictures from SVG, and effects written in Cine-Pipe that a clip shows instead of its picture; computed by Cinecut frame by frame (resvg, no browser, no system fonts), the same in previews and exports.
  talk = load("talk.mp4")
  card = draw("""<svg viewBox="0 0 {w} {h}"><rect width="{w}" height="{h}" fill="#101820"/><text x="{w / 2}" y="{h / 2}" font-size="{h / 10}" fill="white" text-anchor="middle" opacity="{ramp(t, 0s, 0.5s)}">{title}</text></svg>""", dur=3s, title="Day two")
  effect tag(label="LIVE", color="#e03030") {
    k = ease_out(t, 0s, 0.3s)
    picture
    draw("""<svg viewBox="0 0 {w} {h}"><g opacity="{k}"><rect x="{w * 0.04}" y="{h * 0.05}" width="{w * 0.14}" height="{h * 0.08}" fill="{color}"/><text x="{w * 0.11}" y="{h * 0.105}" font-size="{h * 0.045}" font-weight="700" fill="white" text-anchor="middle">{label}</text></g></svg>""")
  }
  live = talk | trim(2s, 6s) | tag(label="ON AIR")
  timeline(card, live)
draw(svg, dur=, name=value...): a clip without sound over a drawing. svg: inline SVG (starts with "<"; write it in """...""", where nothing is escaped) or the path of an .svg file. dur= is required; each name given must be used in the template. On V1 over black; place() puts it on V2..V9 with its transparency. Re-running a script reuses the same drawings (assets d1, d2...).
effect NAME(param=default, ...) { lines }, one per line:
- name = expression   a local value, computed for every frame
- picture   the clip's picture, after its grade, lut, crop and the effects before this one
- draw(svg, name=value...)   a drawing as a layer; it sees the parameters and locals
- fill(color)   the whole frame: "#rrggbb", "#rrggbbaa", white black yellow red green blue gray
Layers are drawn bottom first and take | opacity(0..1) | grade(exposure=, contrast=, saturation=, temp=, tint=) | lut("x.cube", mix=). Where none covers, transparent: black on V1.
- clip | NAME(args): only for effects with picture; args by position or name; up to 8 per clip, in order, after the clip's grade, lut and crop; its scale, pos, opacity and fades come after. NAME(args, dur=3s): an effect without picture as a clip. clip | remove_effects() / remove_effects("NAME"). Not on sequences (put it on their clips).
- A parameter with a default takes that kind (number, text, true/false, list, image(), font()); without one it is required. Every parameter and local must be used. Defaults cannot use t, p, frame.
- t: seconds since the clip's start; dur: its length; p: 0 at the first frame, 1 at the last; frame; fps; w, h: the project's frame (draw in these units). Times are seconds: 2s = 2, 500ms = 0.5, 10f = 10 frames.
- split keeps the clock over both parts; trim, trim_in, trim_out, speed, slip, roll restart it. A second effect NAME replaces the first everywhere. A definition cannot use effects: combine them on the clip, clip | a() | b(x=1). Names: not a Cine-Pipe function, not a name or function below; effects and clips have separate names.
Expressions: + - * / ("text" + x joins), == != < <= > >=, and or not, if(c, a, b), mod(a, b) (no %), lists [...].
Functions: min max abs sign floor ceil sqrt exp sin cos pow(x, y) atan2(y, x) round(x, digits) clamp(x, lo=0, hi=1) lerp(a, b, k); ramp(x, from, to) progress 0..1; ease, ease_in, ease_out (x 0..1, or x, from, to); keys([(0s, 0), (1s, 1, "ease_out")], x=t); blink(x, period, on=0.5) true/false; random(seed, ...) 0..1, fixed per seed; noise(x, seed) smooth -1..1; timecode(x) HH:MM:SS:FF; fixed(x, digits); pad(n, width); upper lower len words chars lines slice(x, from, to) join(list, sep) item(list, i) range(n) range(a, b) (positions from 0); text_width(text, size, weight=, font=) and wrap(text, width, size, weight=, font=) in pixels of the frame (text_width of a text with line breaks is its widest line: text_width(join(wrap(…), "\n"), size) is the width of a wrapped text); mix(color, color, k).
Templates (SVG): {expr} inserts numbers (up to 4 decimals), true/false as 1/0, texts XML-escaped; {for x in list}...{end}, {for i, x in list}...{end}, {if c}...{else}...{end}; {{ and }} are literal braces.
SVG: shapes, paths, text, tspan, gradients, patterns, mask, clipPath, filters, use, style, image. Fonts: the bundled Inter (font-weight 400 500 600 700) or font-family="{font("fonts/My.ttf")}"; no system fonts. Pictures: href="{logo}" with logo=image("logo.png") (PNG, JPEG); an SVG reads no files or URLs itself. No animate (follow time with {...}), scripts or links. What cannot be drawn is an error that names it.
Packs: import("packs/x.cine") reads effect definitions and comments, nothing else; imports do not nest. Paths in a pack (and its SVG files) are relative to the pack, in a script to the project folder.
  # packs/lower.cine
  effect strap(name, role="") {
    k = ease_out(t, 0s, 0.4s)
    draw("""<svg viewBox="0 0 {w} {h}"><g opacity="{k}"><rect x="{w * 0.05}" y="{h * 0.74}" width="{w * 0.42}" height="{h * 0.13}" fill="black" fill-opacity="0.75"/><text x="{w * 0.07}" y="{h * 0.8}" font-size="{h * 0.045}" font-weight="700" fill="white">{upper(name)}</text>{if role != ""}<text x="{w * 0.07}" y="{h * 0.85}" font-size="{h * 0.03}" fill="#f5c400">{role}</text>{end}</g></svg>""")
  }
In the script:
  import("packs/lower.cine")
  ann = place(strap(name="Ann Lee", role="Director", dur=4s), at=start(live) + 0.5s)
Each run checks every new or changed drawing and effect use at its first, middle and last frame; an error names the call, the frame and the line:col inside the script, pack or SVG file. Nothing invalid is stored. To look while writing: watch target="effect:NAME" (3 s, defaults, over grey squares if it uses picture), a drawing's clip or asset (on grey), a clip with effects (alone: no transform, fades), "timeline" (the cut). inspect q=effects lists definitions and uses (id=NAME: source). Errors met most:
  x = talk | strap(name="A")
  ERR line 1:12: effect strap draws without a picture: use it as a clip of its own, strap(…, dur=3s)
  y = tag(dur=2s)
  ERR line 1:5: effect tag treats a picture: put it on a clip, clip | tag(…)
  z = talk | tag(lable="x")
  ERR line 1:16: tag(): tag has no parameter 'lable' (did you mean 'label'?); it takes label, color"##;

const TOPIC_COLOR: &str = r#"Colour (renders are SDR BT.709, limited range)
- Sources are converted: other sizes and aspects are fitted and letterboxed (non-square pixels stretched first), other frame rates resampled, BT.601 and full-range video converted, HDR (PQ/HLG) tone-mapped where FFmpeg has zscale (HDR_TONEMAPPED), refused where it has not (HDR_UNSUPPORTED).
- c = clip | grade(exposure=0.5, contrast=1.1, saturation=1.2, temp=0.2, tint=0): exposure in stops (-5..5); contrast around mid grey (1 unchanged, 0..4); saturation (1 unchanged, 0 grey, 0..4); temp -1 cooler .. 1 warmer; tint -1 greener .. 1 more magenta. Only the values given change; grade() resets.
- c = clip | lut("looks/film.cube", mix=0.8): a .cube LUT (1D or 3D, up to 129 points) after the grade, blended by mix (0..1, default 1); lut(mix=0.5) changes the mix, lut() removes it.
- grade(...) and lut(...) with no clip on the left grade the whole frame: after overlays, before titles.
- Order: white balance and exposure on linear light, contrast and saturation on BT.709 values, then the LUT. On V1 clips and overlays; split() keeps the look on both halves.
- Lint: BAD_GRADE (out of range), MISSING_LUT, LUT_CHANGED (the file changed since lut() read it: run it again)."#;

const TOPIC_LINT: &str = r#"Lint codes (ERROR blocks strict eval; WARN/INFO never block and can be ignored via lint_policy)
ERROR: BAD_RANGE OUT_OF_RANGE TOO_SHORT MISSING_ASSET MISSING_MEDIA SOURCE_CHANGED UNKNOWN_CLIP BAD_GAP BAD_FADE BAD_GAIN BAD_SPEED BAD_KEYS NO_VIDEO NO_AUDIO_STREAM AUDIO_OVERLAP BAD_PLACEMENT BAD_ITEM BAD_TRACK BAD_TRANSFORM VIDEO_OVERLAP BAD_TRANSITION TRANSITION_TOO_LONG BAD_TITLE UNKNOWN_TITLE BAD_SUBTITLES BAD_MARKER BAD_SEQUENCE UNKNOWN_SEQUENCE HDR_UNSUPPORTED BAD_GRADE MISSING_LUT LUT_CHANGED MISSING_FONT MISSING_IMAGE BAD_EFFECT EFFECT_UNKNOWN TOO_MANY_EFFECTS TOO_MANY_DRAWINGS RENDER_TOO_COMPLEX BAD_LOUDNESS BAD_SIZE BAD_FPS BAD_SAMPLE_RATE TOO_MANY_ITEMS TOO_MANY_ASSETS
WARN: SHORT_CLIP (below min_clip) BLACK_FRAMES FROZEN_FRAMES BLURRY_SHOT AUDIO_CLIPPING LOUD_AUDIO QUIET_AUDIO LOUDNESS_OFF_TARGET CUT_IN_SPEECH TEXT_OUTSIDE_SAFE_AREA TEXT_TOO_SMALL TEXT_MISSING_GLYPHS FONT_CHANGED IMAGE_CHANGED EFFECT_EMPTY FLASHING SUBTITLE_OVERFLOW SUBTITLE_UNCONFIRMED OVERLAY_OUTSIDE_FRAME ANCHOR_LOST TEXT_HEAVY (titles and burned subtitles over 30% of a film of 1 min or more)
INFO: NO_AUDIO RATE_CONVERSION VFR_SOURCE LETTERBOX GAP EMPTY_TIMELINE AUDIO_PAST_END TITLE_PAST_END VIDEO_PAST_END MARKER_PAST_END HDR_TONEMAPPED SUBTITLE_UNCHECKED
Analysis-based checks (BLACK_FRAMES, FROZEN_FRAMES, BLURRY_SHOT, AUDIO_CLIPPING, LOUD_AUDIO, QUIET_AUDIO) run only for assets that have been analyzed (watch mode="shots" or `cinecut-core scan`); CUT_IN_SPEECH only for transcribed ones (inspect q=transcript).
Drawings and effects: TEXT_TOO_SMALL and TEXT_OUTSIDE_SAFE_AREA also judge texts in drawings, at about 5 frames a second (at most 39 a clip), placed by the overlay's transform; a text is outside when it leaves the 90% area in more than half of the frames that show it, and its size is the one it shows longest. EFFECT_EMPTY: a drawing that shows nothing, or an effect that shows nothing or only its picture unchanged, in every frame checked (with the box of what lies outside the frame). BAD_EFFECT also: a frame lint checks cannot be drawn though eval's first, middle and last could; strict eval refuses it when the frame is one lint reads for texts (also on every eval), and a frame found only while drawing for flashes stops an export before writing. FLASHING: only in inspect q=lint and before an export, never on eval; more than 3 flashes a second over a tenth of the frame (WCAG 2.3.1), judged over neutral grey: the footage, what lies under an overlay and red flashes are not judged. The same problem of one effect's definition on several clips is one finding, at the first clip, naming the others ("also on 5 more clips: …").
SUBTITLE_UNCONFIRMED: a cue has words that a speech check (inspect q=transcript verify=true) of the V1 sound under it does not confirm; it names them and what the passes heard; re-checking another range does not clear it, unless the word was at the edge of the checked range. SUBTITLE_UNCHECKED: burned transcript cues with words that no check covers, with the call to make. The line "subtitles: N of M cues compared with speech checks" above the findings says how many were compared. Lint never runs a check itself.
Each finding names the object and its timeline range; fix it with trim/remove/volume or suppress it with lint_policy(ignore=[...])."#;

const TOPIC_WATCH: &str = r#"watch: actual images of source footage or of the rendered timeline
target: asset id, clip id, or "timeline" (renders a cached low-res preview of the current state first). A drawing (its clip or asset) is drawn directly, on grey where it is transparent; "effect:NAME" shows a definition alone, 3 s with its defaults, over a neutral picture of grey squares when it uses picture. A clip with effects is shown alone with them, without a render (no timeline scale, position, opacity or fades; on V2..V9 cropped, on grey); its times run from its first frame, captions add the source time.
mode: "sheet" (contact sheet, n frames, default) | "shots" (one frame per detected shot; analyzes on first use) | "frames" (individual larger frames at times=[...]) | "audio" (waveform, levels, silence).
from/to: limit the range (asset/clip: source time; timeline: timeline time). sampling: "uniform" (default) or "shots".
n: frames per sheet (1-48, default 12). times=[...]: 1 to 8 moments per call; for more, a sheet (n=, from/to).
size: px of a frame's longer side: sheet 96-640 (default 400, down to 160 as n grows), frames 96-1280 (default 960), never above the picture (the timeline's preview is 640); audio: image width 320-1600 (default 1200).
Every frame is labelled with its asset or clip id and exact time (MM:SS.mmm); the text part repeats the mapping, so times can be pasted straight into trim().
Narrow down progressively: shots -> sheet of one range -> frames around a cut point."#;

const TOPIC_ANNOTATIONS: &str = r#"Annotations: persistent, timestamped notes about source media, written by the agent after looking at it.
annotate(a, 12s, 15.5s, "subject enters room", tags=["action","best"], confidence=0.9, evidence=[13.2s], method="agent", model="...")
annotate(c, "usable b-roll") annotates a clip's source range.
Fields: asset, [start,end), text, tags, optional confidence, method (default "agent"), optional model, evidence frame times.
Query with inspect(q="annotations", tag="best") or text="room"; notes other projects wrote about the same files (matched by content fingerprint) follow, marked source=library (read-only; copy one with annotate() to keep it). Cinecut never invents semantic labels: shot boundaries and levels are measured; everything semantic comes from you."#;

const TOPIC_AUDIO: &str = r#"Audio tracks: V1 clips carry their source audio (A1); A2..A9 hold music and ambience, mixed together.
bed = music(source, at=0s, volume=-18db, fade_in=1s, fade_out=2s, track="A2")
- duck=-12db (duck_fade=0.25s): the bed is turned down while V1 is heard — under the words of transcribed clips, otherwise wherever V1 sound is above -45 dBFS — with linear ramps; pauses under two ramps keep it down. Computed at render time (analysis runs if missing). duck=false turns it off. BAD_DUCK: -60..0 dB, ramp 0..5s.
- c | loudness(-21): the clip (V1, overlay or bed) is brought to -21 LUFS — its whole source range is measured, so ranges and trims keep one gain; the gain replaces volume(db), volume keys keep their shape around it, and it never lifts the peak over -1 dBFS. Typical: speech -21..-23, ambience -28..-30, music beds via duck=. BAD_LEVEL: -60..-5. loudness(false) removes it.
- beat(x, n): the n-th beat (from 1) of an asset in source time, or of a placed clip (a bed, a V1 clip) in timeline time, counting the beats inside the clip; needs the audio analysis (inspect q=asset id=song analyze=true lists tempo and beats). Cut on the beat: c = a | trim(0, beat(bed, 9) - 1s), marker(beat(bed, 17), "drop").
- track: A2 (default) .. A9. Beds on different tracks may overlap (crossfade two beds: fade_out on one, fade_in on the other track); music(..., track="A3") moves a bed.
- source: an asset (its whole audio stream) or a clip (song | trim(30s, 60s)). A clip keeps its own volume()/fades unless volume=/fade_in=/fade_out= are given; otherwise the bed sits at -18 dB.
- at: timeline time of the bed's first sample. A2 items are positioned, not magnetic: V1 edits never move them.
- A bed plays its exact source range, sample-accurate (no frame rounding); fades are linear over the item's full length, also when a range render starts inside a fade.
- Rules: items on one audio track must not overlap (AUDIO_OVERLAP), other tracks may; audio track ids are A2..A9 (BAD_TRACK); the source needs an audio stream (NO_AUDIO_STREAM); audio past the timeline end is cut (AUDIO_PAST_END, info).
- Re-running `bed = music(...)` updates the clip and its position in place. remove_music(bed) takes it off its track (the clip stays; del("bed") deletes it); remove_music() clears every audio track. Put options inside music(): piping music() into other operations is an error.
- Volume keyframes (any clip: V1, overlay, A2): c | volume(keys=[(0s, -20db), (2s, 0db)]) — times from the clip's start on its track, values in dB, linear in dB between keys unless eased (a third element: (0s, -20db, "ease"); or ease= on the call for all keys: "linear", "ease" (slow start and end), "ease_in", "ease_out", "hold" (jump at the next key)), held before the first and after the last; they replace volume(db) (volume(-6db) drops them). Rendered per 256-sample frame (5 ms steps); a range render inside a ramp continues it. BAD_KEYS when times do not increase from 0 or values leave -100..40 dB.
- fade_in/fade_out on a clip fade its picture too; to fade the sound alone, use keys: c | volume(keys=[(0s, 0db), (3s, 0db), (4s, -40db)]) ends a 4 s clip quietly.
- Mix: A2..A9 are added to the V1 audio without normalization (levels add, V1 is not turned down). watch target="timeline" mode="audio" measures the rendered mix.
Loudness: project(loudness=-14) (LUFS, -50..-5; loudness=false turns it off). Every render (preview, export, ranges) gets one gain from the measured loudness of the whole timeline's mix, then a -1 dBFS sample-peak limiter; the export reply reports the measured loudness, peak and gain. A final export that misses by more than 0.5 LU without hitting the limiter is re-rendered once with the corrected gain. LOUDNESS_OFF_TARGET (WARN) when the last full render of the current state is more than 1 LU off (the limiter caps very dynamic or noisy mixes)."#;

const TOPIC_TRANSITIONS: &str = r#"Transitions between two V1 clips: dissolve(d) blends; dip(d, color="black"|"white") fades out to the colour over the first half and in from it over the second; wipe(d, dir="left"|"right"|"up"|"down") moves a straight edge in that direction, revealing the next clip; slide(d, dir=...) pushes the clip out in that direction with the next one. Sound always crossfades.
timeline(a, dissolve(0.5s), b)   append(dip(12f), c)   insert(wipe(1s, dir="up"), after=b)
- The clips overlap by d: b starts d before a ends, so the timeline is d shorter. The dissolve uses the last d of a and the first d of b (no media beyond the trims is needed).
- Picture: dissolve is a linear blend, wipes and slides are FFmpeg xfade transitions, dips are linear fades (half the span each; the middle frame is the colour). Sound: linear crossfade over the same span, sample-exact.
- Exports: OTIO keeps the kind (Custom_Transition with metadata.cinecut.kind); EDL and FCPXML write other kinds as a dissolve of the same span, named.
- Rules (all kinds): a transition must sit between two clips (BAD_TRANSITION: not first/last, not next to a gap or another dissolve, at least one frame); a clip must be at least as long as the dissolves on both its sides (TRANSITION_TOO_LONG).
- remove(clip)/del() also remove the dissolves touching that clip; remove(N) on a dissolve removes only it.
- Range renders that start or end inside a dissolve render the whole dissolve and trim it, so the blend continues exactly. watch target="timeline" labels frames inside a dissolve as a>b."#;

const TOPIC_SPEECH: &str = r#"Speech (optional backend: whisper.cpp with CINECUT_WHISPER_MODEL; inspect q=doctor shows it)
inspect(q="transcript", id="a", from=, to=)   transcribe on first use (cached per file and model); lines "00:02.010-00:04.800 The quick brown fox …"
inspect(q="transcript", id="a", from=12.1, to=15.4, verify=true)   check one line before captioning it (steps: topic subtitles): six passes over 0.2-25 s, cached; needs no transcript
inspect(q="search", text="lazy dog")          the phrase in every transcribed asset (and where V1 plays it) and in annotation texts
c = a | phrase("lazy dog")                    clip from the first matched word's start to the last one's end
c = a | phrase("lazy dog", n=2, pad=0.1s)     n picks an occurrence (required when there are several); pad widens both ends
c | phrase("dog")                             searches within a clip's range and keeps its volume/fades
- Matching ignores case and punctuation; words are the model's ("Seneca" for "Cinecut" happens), so check with inspect q=transcript (a single run: enough to find a place, not to caption it).
- verify=true: take the line with about 0.5 s more on both sides; a word that starts before from= is left out. Marks in the reading:
  ready               confirmed: 3 or more passes agree, at most one differs
  ship{5 of 6}        confirmed, but one pass heard another word
  ship{3 of 6}        THIN SUPPORT: the other passes heard no speech; listen to the place or ask the owner before captioning the line
  [? ship 3 | chip 3]   unknown: what the passes heard, and how many of them. It breaks the line: never join words across it
  [? ship 4 | (nothing) 2]   "(nothing) 2": two passes heard speech but no word here; that counts as differing, so ship is not confirmed
  (? so 1)            a word most passes do not have: leave it out; the words around it may be joined
  NO SPEECH           no pass heard a word (music, noise): no caption
  The line "confirmed, source seconds: 12.60-13.40 we are | 13.90-14.80 on Friday" gives the unbroken runs with their times, for the cue and the cut.
  Never pick a variant, not even the most frequent or the one that makes sense. Agreement is not proof: all passes share one model.
- phrase() never transcribes: without a transcript it is an error, never a guess.
- Words the model invents on noise are dropped and counted in the transcript header: subtitle-credit phrases, a phrase repeated 3+ times in a row, words over 2.5 s. A ggml-silero*.bin next to the model turns on VAD.
- watch mode="audio" adds transcript lines for the range (asset/clip: source time; timeline: words of the unmuted V1 clips at their timeline times).
- CUT_IN_SPEECH (WARN): a clip starts or ends inside a spoken word (by at least 50 ms); move the cut to a pause.
- Word times are the model's estimates (about 0.1 s with ggml-tiny.en on clean speech); long silences are skipped before transcription so they do not shift the times."#;

const TOPIC_TITLES: &str = r##"Titles: text drawn over the picture on track T1 (rendered by Cinecut with the bundled Inter or your font file, not drawtext)
t = title("Hello, world", at=2s, dur=3s, pos="bottom", size=0.07, color="white", bg="#000000aa", fade=0.3s)
- at/dur: timeline time, rounded to frames. Positioned, not magnetic: V1 edits never move titles. Later titles draw on top.
- style: "classic" (default: Inter Bold, dark outline or bg box) | "clean" (Inter Medium, white, soft shadow, no box or outline; the light look) | "boxed" (Inter Medium on a compact translucent rounded box). Any parameter below wins over the style. subtitles() takes the same style= and look parameters.
- pos: "center" (default) | "top" | "bottom" | (x, y): box centre at fractions of the frame. margin=0.08: distance of top/bottom from the edge (fraction of the frame height).
- size: font height as a fraction of the frame height (default 0.07, clean/boxed 0.066); previews and exports match. Vertical 9:16: about 0.037 for titles and 0.025 for subtitles, with margin=0.32 to clear the Shorts/Reels interface. Text wraps to 90% of the width; "
" breaks lines.
- color/bg: "#rrggbb", "#rrggbbaa" or white/black/yellow/red/green/blue/gray. bg=false: no box.
- weight: "regular" | "medium" | "semibold" | "bold" of Inter; or font="fonts/My.ttf" (.ttf .otf .ttc inside the roots), with face="Medium" or face=2 (from 0) for a collection. Not both.
- outline=false | 0.03, outline_color=; shadow=false | true | (blur, dy, opacity), true = (0.12, 0.04, 0.6); radius=, padding= of the box: all but opacity are fractions of the font height. line_height=1.1 multiplies the font's line distance.
- fade= (both), fade_in=, fade_out=: alpha fades, frame-exact; a range render that starts inside a fade continues it.
- Re-running `t = title(...)` updates it in place; remove_title(t) takes it off T1 (the title stays; del("t") deletes); remove_title() clears T1.
- Lint: TEXT_OUTSIDE_SAFE_AREA (box leaves the central 90%), TEXT_TOO_SMALL (< 3.5% of the shorter side), TEXT_MISSING_GLYPHS (the font lacks a character, e.g. emoji), MISSING_FONT (error), FONT_CHANGED (the file changed since title() read it), TITLE_PAST_END (info).
- Check placement with watch target="timeline" mode="frames" times=[...] (the preview includes titles)."##;

const TOPIC_SUBTITLES: &str = r##"Subtitles: cues in timeline time, drawn like titles and exported as SubRip/WebVTT.
subtitles("subs.srt", offset=0s)          read a .srt/.vtt file (times are timeline times, shifted by offset)
subtitles(from=a)                          build cues from a's transcript where V1 plays it (inspect q=transcript first)
subtitles(from="timeline")                 from the transcripts of every V1 clip
options: burn=true (draw into renders; false = export only), size=0.055 (clean/boxed 0.044), pos="bottom"|"top"|"center", and the look of titles: style="clean", color=, bg=, weight=, font=, shadow=, margin=, ... (topic titles)
remove_subtitles()                         export(kind="subtitles", out="x.srt"|"x.vtt", from=, to=) writes them (a range shifts them to 0)
- Transcript cues are rebuilt after every eval, so they follow the cut; a cue ends at a pause (0.5 s), a sentence end, 2 lines of 42 characters or 6 s.
- File cues are fixed: they belong to the edit they were written for. Markup (<i>, {n8}) is dropped.
- SUBTITLE_OVERFLOW (WARN): more than 2 lines, a line over 42 characters, or more than 20 characters per second.
From "caption this line" to a correct caption (a transcript is one run of a model and contains wrong words):
1. inspect(q="transcript", id="a")   find the line and its source times.
2. inspect(q="transcript", id="a", from=<start - 0.5>, to=<end + 0.5>, verify=true)   one call per line.
3. Read the marks (topic speech). Plain words are confirmed; [? ...] and (? ...) are not; word{3 of 6} needs a listen or the owner's word.
4. Write only confirmed words, unchanged and in order; case and punctuation are yours. Leave out (? ...), also from the middle of a line. [? ...] breaks the line: caption only an unbroken run on one side of it, never join across it, and only if the run makes sense on its own; otherwise ask the owner or leave the line without a caption. Names, numbers and dates: from the owner or the picture.
5. Put them on screen at timeline times: a .srt with subtitles("subs.srt"), or title("...", at=start(c)+1s, dur=2s) for a single line. subtitles(from=a) shows the transcript as it is, so check every line of it.
6. inspect(q="lint"): SUBTITLE_UNCONFIRMED names words that a check does not confirm (correct the text; re-checking another range does not clear it, except for a word at the edge of the checked range, which a wider one decides), SUBTITLE_UNCHECKED gives the next call for transcript cues. The line "subtitles: 1 of 1 cues compared with speech checks, all words confirmed" says what was compared; no such line, no comparison. Words you left out are not reported. Titles are not compared: check them against step 2 yourself.
Correct transcript cues as a file: export(kind="subtitles", out="fixed.srt"), fix the text, subtitles("fixed.srt") with the same options. They no longer follow the cut, so do it when the cut is final."##;

const TOPIC_OVERLAYS: &str = r#"Overlay video tracks V2..V9: clips drawn over V1 (cutaways, picture in picture, logos); higher tracks draw on top, titles and subtitles above all.
pip = place(cam | trim(5s, 12s) | transform(scale=0.3, pos=(0.82, 0.8)), at=4s)    V2 by default; track="V3" for another layer
cut = place(broll | trim(0, 3s) | mute, at=10s)    no transform: fitted into the frame like V1; V1 shows where it does not cover
- at: timeline time, rounded to a frame; the item lasts the clip's frame count. Positioned, not magnetic: V1 edits never move it.
- transform(scale=, pos=, opacity=, crop=) sets the picture: crop=(left, top, right, bottom) cuts fractions of the source first; the rest is fitted into the frame keeping its aspect ratio, times scale (1 = fitted); pos=(x, y) is its centre as fractions of the frame (default (0.5, 0.5)); opacity 0..1. Sizes and positions round to even pixels per render, so previews and exports match. Unspecified values keep the clip's current ones; transform() with no arguments removes it. V1 clips cannot have one (BAD_TRANSFORM).
- Keyframes: scale=, pos=, opacity= also take a list of (time, value) pairs, e.g. transform(scale=[(0s, 0.2), (1s, 0.6)], pos=[(0s, (0.25, 0.5)), (1s, (0.75, 0.5))], opacity=[(0s, 0), (0.5s, 1)]): times from the clip's start, linear between keys unless eased (per key: (1s, 0.6, "ease"), or transform(..., ease="ease_out")), held outside; a plain value drops that property's keys. Sizes and positions are even-rounded per frame like static ones. BAD_KEYS for times that do not increase from 0, values out of range, or picture keys on V1; OVERLAY_OUTSIDE_FRAME is checked at every key time.
- fade_in/fade_out on an overlay clip are alpha fades over the picture below, frame-exact; a range render that starts inside a fade continues it.
- Sound: the clip's source audio is mixed like V1 audio (volume/fades apply); | mute silences it.
- Re-running `pip = place(...)` moves it (also to another track); remove(pip) takes it off (the clip stays); del("pip") deletes it.
- Lint: VIDEO_OVERLAP (items on one track overlap), BAD_TRANSFORM (scale outside 0.01..4, opacity outside 0..1, pos outside -1..2, crop leaving nothing), NO_VIDEO, OVERLAY_OUTSIDE_FRAME (WARN: the picture leaves the frame), VIDEO_PAST_END (info).
- watch target="timeline" labels frames with the overlays on them (c1@00:02.000 +pip)."#;

const TOPIC_EDITING: &str = r#"Editing operations
split(c, at=1.5s)   cut the named clip c at 1.5 s from its start (timeline time, rounded to a frame) into c_a and c_b; they replace c everywhere it is used (V1, overlay tracks, A2) and c is deleted. Both keep the source, speed, gain, mute and transform; c_a keeps the fade-in, c_b the fade-out; keyframes are split so both halves play the same curves. The render does not change (a sped clip's time-stretched sound meets with a slight phase jump at the cut). Errors: at not inside the clip (1 frame .. length - 1 frame), c_a/c_b already taken, an unnamed or modified clip.
Then edit the halves by name: c_b = c_b | trim(0.5s), remove(c_a), insert(gap(1s), after=c_a), timeline(c_b, c_a).
Anchors: place/music/title at=start(c)+0.3s or end(c)-1s follows V1 clip c through every V1 edit (ANCHOR_LOST if c leaves V1). Whole-edit scripts: eval(file="edit.cine", replace=true) rebuilds from the script each time (assets and annotations kept).
Edits relative to the cut (amounts are timeline time, so at 2x speed 1s is 2 s of source; +/- signs as written):
c = c | trim_in(+0.5s)   start 0.5 s later (negative: earlier); V1 is magnetic, so everything after it moves (ripple). Keyframes stay with the material.
c = c | trim_out(-12f)   end 12 frames earlier (positive: later), rippling likewise.
roll(a, b, +5f)          move the cut between adjacent V1 clips a and b (a dissolve between them may stay): a ends 5 frames later, b starts 5 frames later; the timeline length stays.
slip(c, +10f)            play c's source 10 frames later (in and out move together); its length and position stay.
Errors when an edit leaves less than a frame; OUT_OF_RANGE/BAD_RANGE when it runs past the source.
Sequences: s = sequence(a, dissolve(0.5s), b, gap(1s)) names a list of V1 items; timeline(intro, s, outro) plays it in place (several times if used several times), and re-assigning s changes every use. Sequences nest (up to 8 deep, never themselves); a dissolve next to a sequence blends with its first/last clip. dur(s) is its length; remove(s) takes it off V1; del("s") deletes it and its uses; split() also works inside sequences. Observations show its clips as s/clip. BAD_SEQUENCE (empty, contains itself), UNKNOWN_SEQUENCE.
Markers: labelled timeline times, positioned (V1 edits never move them), listed in observations and inspect q=timeline.
marker(12s, "drop")      add one (the same time and label once); several may share a label
marker("drop")           its time, usable anywhere a time is: music(song, at=marker("drop")), place(c, at=marker("beat", n=3)); n= picks among markers with that label (required when there are several)
remove_markers("beat")   remove those with the label; remove_markers() removes all
BAD_MARKER (empty label, negative time), MARKER_PAST_END (info).
remove(c|N) takes a clip off V1 and the overlay tracks (the clip stays; del("c") deletes it); insert(item, at=N|before=c|after=c); append(...); timeline(...) replaces V1."#;

#[cfg(test)]
mod tests;
