//! Painted pictures through real FFmpeg (P12.3/P12.4): the clip's own picture decoded with the
//! filters of a render without effects, painted on several threads, kept losslessly and read
//! by the render's graph instead of the source.
//!
//! - A painter that copies its picture changes nothing: bit-exact on V1 (letterboxed, sped,
//!   graded, cut between source frames, through a dissolve, in ranges) and on overlays that fill
//!   the frame; smaller overlays are scaled twice (fitted, then to their size) and stay within
//!   2 in luma and 8 in chroma (measured for P12.1).
//! - A painter that writes the clip frame it is asked for shows exactly those frames in whole
//!   renders, ranges and renders in parts.
//! - Errors of painters, FFmpeg killed on either side and a cancel leave no process and no file.
//! - The part cache keeps painted pictures under their own keys and a cached part paints nothing.
//! - Footage that cannot be seeked to a frame is decoded once across the parts of a render, its
//!   frames the same bit for bit as with a decoder in every part; cached parts pass its frames on
//!   or end it, a bound limits the decoders that wait, and none outlives a failed render.

use cinecut_media::painted::{self, NoPainters, Painter, Painters, Picture, Rect, frame_len};
use cinecut_media::render::{self, PartCache, Profile};
use cinecut_media::{Backend, CancelToken, MediaError};
use cinecut_model::Project;
use cinecut_model::effect::{Drawing, DrawingSource, EffectDef, EffectUse};
use cinecut_model::look::{Grade, Look};
use cinecut_model::plan::{Paint, RenderPlan, cache_parts_within, parts_within, plan};
use cinecut_model::project::{Asset, Clip, Item, Transform, TransitionKind};
use cinecut_model::time::{Rate, Speed, Time};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

const W: u32 = 320;
const H: u32 = 180;

fn backend() -> Option<Backend> {
    match Backend::detect() {
        Ok(b) => Some(b),
        Err(e) if std::env::var_os("CINECUT_REQUIRE_FFMPEG").is_some() => {
            panic!("CINECUT_REQUIRE_FFMPEG is set but FFmpeg is not usable: {e}")
        }
        Err(e) => {
            eprintln!("SKIPPED: {e} (set CINECUT_REQUIRE_FFMPEG=1 to fail instead)");
            None
        }
    }
}

fn ffmpeg(args: &[&str]) {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .output()
        .expect("ffmpeg runs");
    assert!(
        out.status.success(),
        "ffmpeg {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A fresh folder with `red.mp4` (320x180, 30 fps, 3 s, the source frame number as 8 blocks in
/// the top half, a 440 Hz sine; untagged, so taken as BT.601), `hd.mp4` (the same picture tagged
/// BT.709, as camera footage is) and `pal.mp4` (640x480, 4:3, 25 fps, 3 s, a test pattern).
fn workdir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cinecut-painted-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("out")).expect("a work folder");
    let dir = dir.canonicalize().expect("canonical");
    let code = "color=c=red:s=320x180:r=30:d=3,format=yuv444p,geq=lum='if(lt(Y,H/2),255*mod(floor(N/pow(2,floor(X*8/W))),2),lum(X,Y))':cb='if(lt(Y,H/2),128,cb(X,Y))':cr='if(lt(Y,H/2),128,cr(X,Y))'";
    let red = dir.join("red.mp4");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        code,
        "-f",
        "lavfi",
        "-i",
        "sine=f=440:sample_rate=48000:d=3",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-crf",
        "16",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "aac",
        "-shortest",
        &red.to_string_lossy(),
    ]);
    let hd = dir.join("hd.mp4");
    ffmpeg(&[
        "-i",
        &red.to_string_lossy(),
        "-an",
        "-vf",
        "setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709:range=tv",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-crf",
        "16",
        "-pix_fmt",
        "yuv420p",
        &hd.to_string_lossy(),
    ]);
    let pal = dir.join("pal.mp4");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc=s=640x480:r=25:d=3",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-pix_fmt",
        "yuv420p",
        &pal.to_string_lossy(),
    ]);
    dir
}

fn footage(b: &Backend, id: &str, path: &Path) -> Asset {
    Asset {
        id: id.into(),
        path: path.to_string_lossy().into_owned(),
        fingerprint: cinecut_media::probe::fingerprint(path).expect("fingerprint"),
        media: cinecut_media::probe::probe(b, path, &CancelToken::new()).expect("probe"),
        drawing: None,
    }
}

fn project(b: &Backend, dir: &Path) -> Project {
    let mut p = Project::new("painted");
    p.settings.width = W;
    p.settings.height = H;
    p.settings.fps = Rate::fps(30);
    p.assets
        .insert("red".into(), footage(b, "red", &dir.join("red.mp4")));
    p.assets
        .insert("pal".into(), footage(b, "pal", &dir.join("pal.mp4")));
    p.assets
        .insert("hd".into(), footage(b, "hd", &dir.join("hd.mp4")));
    p.effects
        .insert("vf".into(), EffectDef::new("effect vf() {\n  picture\n}"));
    let drawing = Drawing {
        source: DrawingSource::Svg {
            text: "<svg viewBox=\"0 0 {w} {h}\"/>".into(),
            file: None,
            images: BTreeMap::new(),
            fonts: BTreeMap::new(),
        },
        args: BTreeMap::new(),
    };
    let d = Asset::drawn("card", drawing, Time::from_secs(3), &p.settings);
    p.assets.insert("card".into(), d);
    p
}

fn fx() -> Vec<EffectUse> {
    vec![EffectUse::new("vf", BTreeMap::new())]
}

fn ms(n: i64) -> Time {
    Time::from_millis(n)
}

fn add(p: &mut Project, c: Clip) {
    p.clips.insert(c.id.clone(), c);
}

/// What the test painters do.
#[derive(Clone)]
enum Mode {
    /// Copy the picture.
    Identity,
    /// Write the clip frame number (see `code`).
    Code,
    /// Fail at this clip frame.
    FailAt(i64),
    /// Panic at this clip frame.
    PanicAt(i64),
    /// Kill the processes whose command line matches this pattern at this clip frame.
    KillAt(i64, String),
    /// Cancel at this clip frame.
    CancelAt(i64, CancelToken),
    /// The mode for this clip; the others copy their picture.
    In(String, Box<Mode>),
}

struct Test {
    mode: Mode,
    version: &'static str,
    calls: AtomicUsize,
    /// The `inside` each clip's painter saw.
    insides: Mutex<BTreeMap<String, Rect>>,
    /// The first picture of each clip.
    first: Mutex<BTreeMap<String, Vec<u8>>>,
    /// Hashes of the pictures each clip frame got (two when two decoders gave it different ones).
    pictures: Mutex<Pictures>,
}

type Pictures = BTreeMap<(String, i64), BTreeSet<u64>>;

impl Test {
    fn new(mode: Mode) -> Test {
        Test {
            mode,
            version: "test-1",
            calls: AtomicUsize::new(0),
            insides: Mutex::new(BTreeMap::new()),
            first: Mutex::new(BTreeMap::new()),
            pictures: Mutex::new(BTreeMap::new()),
        }
    }
}

struct One<'a> {
    t: &'a Test,
    clip: String,
    size: (u32, u32),
    alpha: bool,
}

impl Painters for Test {
    fn painter(
        &self,
        paint: &Paint,
        size: (u32, u32),
        alpha: bool,
    ) -> Result<Box<dyn Painter + '_>, String> {
        Ok(Box::new(One {
            t: self,
            clip: paint.clip.clone(),
            size,
            alpha,
        }))
    }

    fn key(&self, paint: &Paint) -> String {
        format!("{}-{}", self.version, paint.key())
    }
}

impl Painter for One<'_> {
    fn paint(&self, n: i64, picture: Option<Picture>, out: &mut [u8]) -> Result<(), String> {
        self.t.calls.fetch_add(1, Ordering::Relaxed);
        assert_eq!(out.len(), frame_len(self.size, self.alpha));
        if let Some(p) = &picture {
            assert_eq!((p.w, p.h, p.alpha), (self.size.0, self.size.1, self.alpha));
            let mut insides = self.t.insides.lock().expect("insides");
            insides.insert(self.clip.clone(), p.inside);
            if n == 0 {
                let mut first = self.t.first.lock().expect("first");
                first.insert(self.clip.clone(), p.yuv.to_vec());
            }
            let mut pictures = self.t.pictures.lock().expect("pictures");
            let hash = cinecut_model::project::fnv1a64(p.yuv);
            pictures
                .entry((self.clip.clone(), n))
                .or_default()
                .insert(hash);
        }
        let mode = match &self.t.mode {
            Mode::In(clip, mode) if *clip == self.clip => mode.as_ref(),
            Mode::In(..) => &Mode::Identity,
            mode => mode,
        };
        match mode {
            Mode::FailAt(k) if n == *k => return Err("no such layer".into()),
            Mode::PanicAt(k) if n == *k => panic!("a painter panics"),
            Mode::KillAt(k, pattern) if n == *k => {
                let _ = Command::new("pkill").args(["-9", "-f", pattern]).status();
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Mode::CancelAt(k, tok) if n == *k => tok.cancel(),
            _ => {}
        }
        match (mode, picture) {
            (Mode::Code, _) => code(&self.clip, n, self.size, self.alpha, out),
            (_, Some(p)) => out.copy_from_slice(p.yuv),
            (_, None) => code(&self.clip, n, self.size, self.alpha, out),
        }
        Ok(())
    }
}

/// U of the clip's code picture, which names the clip.
fn tint(clip: &str) -> u8 {
    match clip {
        "x" => 60,
        "card" => 100,
        _ => 200,
    }
}

/// A picture that names clip frame `n` of `clip`. V1: the frame number as 8 blocks (bit 0 on
/// the left, 235 for one, 16 for nought) and U = the clip's tint in the top half, grey below.
/// Overlays: the same in the bottom half, opaque there; the top half transparent but for a ramp
/// of alpha along its first eighth.
fn code(clip: &str, n: i64, (w, h): (u32, u32), alpha: bool, out: &mut [u8]) {
    let (w, h) = (w as usize, h as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let (y, rest) = out.split_at_mut(w * h);
    let (u, rest) = rest.split_at_mut(cw * ch);
    let (v, a) = rest.split_at_mut(cw * ch);
    let blocks = |r: usize| (alpha && r >= h / 2) || (!alpha && r < h / 2);
    for r in 0..h {
        for x in 0..w {
            let bit = (n >> (x * 8 / w)) & 1 == 1;
            y[r * w + x] = match (blocks(r), bit) {
                (true, true) => 235,
                (true, false) => 16,
                _ => 126,
            };
        }
    }
    for r in 0..ch {
        let t = if (r >= ch / 2) == alpha {
            tint(clip)
        } else {
            128
        };
        u[r * cw..(r + 1) * cw].fill(t);
    }
    v.fill(128);
    if alpha {
        for r in 0..h {
            for x in 0..w {
                a[r * w + x] = if r >= h / 2 {
                    255
                } else if r < h / 8 {
                    (x * 255 / (w - 1)) as u8
                } else {
                    0
                };
            }
        }
    }
}

/// The raw yuv420p frames of the picture run of `plan` (its graph, without the lossy encoder).
fn graph_frames(b: &Backend, plan: &RenderPlan, dir: &Path, painters: &dyn Painters) -> Vec<u8> {
    let tag = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let work = dir.join(format!("graph-{tag}"));
    std::fs::create_dir_all(&work).expect("graph folder");
    let looks = render::bake_looks(std::slice::from_ref(plan), &work).expect("looks");
    let files = painted::make_pictures(
        b,
        plan,
        Profile::Final,
        &looks,
        &work,
        painters,
        &CancelToken::new(),
    )
    .expect("painted pictures");
    let args = render::compile_part_picture_painted(
        plan,
        Profile::Final,
        "libx264",
        &work.join("unused.mp4"),
        &[],
        &looks,
        &files,
    )
    .expect("arguments");
    let at = args
        .windows(2)
        .position(|w| w[0] == "-map" && w[1] == "[vtag]")
        .expect("the picture is mapped");
    let mut args: Vec<OsString> = args[..at + 2].to_vec();
    args.extend(["-f", "rawvideo", "-pix_fmt", "yuv420p", "pipe:1"].map(OsString::from));
    let out = Command::new(&b.ffmpeg)
        .args(&args)
        .output()
        .expect("ffmpeg");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = std::fs::remove_dir_all(&work);
    let frame = frame_len((W, H), false);
    assert_eq!(out.stdout.len(), plan.total_frames as usize * frame);
    out.stdout
}

/// Largest differences in Y and in U, V between two runs of frames.
fn max_diff(a: &[u8], b: &[u8]) -> (u8, u8) {
    let frame = frame_len((W, H), false);
    let luma = (W * H) as usize;
    let (mut y, mut c) = (0, 0);
    for (fa, fb) in a.chunks(frame).zip(b.chunks(frame)) {
        for (i, (p, q)) in fa.iter().zip(fb).enumerate() {
            let d = p.abs_diff(*q);
            if i < luma {
                y = y.max(d);
            } else {
                c = c.max(d);
            }
        }
    }
    (y, c)
}

fn without_fx(p: &Project) -> Project {
    let mut q = p.clone();
    for c in q.clips.values_mut() {
        c.fx.clear();
    }
    q
}

#[test]
fn copying_the_picture_on_v1_changes_nothing() {
    let Some(b) = backend() else { return };
    let dir = workdir("v1");
    let mut p = project(&b, &dir);
    // Cut between source frames, graded; a dissolve; 4:3 at 25 fps, letterboxed, at 1.5x.
    let mut x = Clip::new("x", "red", ms(510), ms(1510));
    x.fx = fx();
    x.look = Some(Box::new(Look {
        grade: Grade {
            exposure: 0.3,
            saturation: 1.4,
            ..Grade::default()
        },
        lut: None,
    }));
    let mut y = Clip::new("y", "pal", ms(200), ms(1700));
    y.fx = fx();
    y.speed = Speed::new(3, 2).expect("a speed");
    add(&mut p, x);
    add(&mut p, y);
    p.main_track_mut().items = vec![
        Item::Clip { clip: "x".into() },
        Item::Transition {
            kind: TransitionKind::Dissolve,
            duration: ms(200),
        },
        Item::Clip { clip: "y".into() },
    ];
    let plain = without_fx(&p);
    for range in [None, Some((10, 40)), Some((35, 50))] {
        let painted = plan(&p, range).expect("a plan");
        assert!(painted.segments.iter().all(|s| s.paint.is_some()));
        let t = Test::new(Mode::Identity);
        let got = graph_frames(&b, &painted, &dir, &t);
        let want = graph_frames(&b, &plan(&plain, range).expect("a plan"), &dir, &NoPainters);
        assert!(got == want, "{range:?}: {:?}", max_diff(&got, &want));
        // The sound does not depend on the picture.
        let audio = dir.join("sound.wav");
        assert_eq!(
            render::compile_part_sound(&painted, &audio).expect("sound"),
            render::compile_part_sound(&plan(&plain, range).expect("plan"), &audio).expect("sound")
        );
        if range.is_none() {
            // Where the picture lies: all of it, and the 4:3 source between bars.
            let insides = t.insides.lock().expect("insides").clone();
            assert_eq!(
                insides["x"],
                Rect {
                    x: 0,
                    y: 0,
                    w: W,
                    h: H
                }
            );
            assert_eq!(
                insides["y"],
                Rect {
                    x: 40,
                    y: 0,
                    w: 240,
                    h: H
                }
            );
            let first = t.first.lock().expect("first");
            let yp = &first["y"][..(W * H) as usize];
            for r in 0..H as usize {
                let row = &yp[r * W as usize..(r + 1) * W as usize];
                assert!(
                    row[..40].iter().chain(&row[280..]).all(|&v| v == 16),
                    "bars"
                );
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// How each overlay of `copying_the_picture_of_an_overlay_changes_nothing_or_little` compares.
enum Expect {
    Exact,
    /// Within Y 2 and chroma 8 (one scaling in both).
    Close,
    /// Resampled twice: converted or fitted to the frame for the effect, then scaled to the
    /// overlay's size. Only the place is checked: the frames match best where they lie, not one
    /// pixel beside it.
    Placed,
}

#[test]
fn copying_the_picture_of_an_overlay_changes_nothing_or_little() {
    let Some(b) = backend() else { return };
    let dir = workdir("overlays");
    let mut base = project(&b, &dir);
    add(&mut base, Clip::new("bg", "red", ms(1000), ms(2500)));
    base.main_track_mut().items = vec![Item::Clip { clip: "bg".into() }];
    // Footage of the frame's size filling it (fading in, graded), BT.709 footage of the frame's
    // size smaller (placed, see-through); then footage that the effect's decode converts or fits
    // and the graph scales again: BT.601 and 4:3 cropped, smaller.
    let mut full = Clip::new("full", "red", ms(500), ms(1500));
    full.fx = fx();
    full.fade_in = ms(200);
    full.look = Some(Box::new(Look {
        grade: Grade {
            contrast: 1.2,
            ..Grade::default()
        },
        lut: None,
    }));
    let placed = Transform {
        scale: 0.5,
        x: 0.3,
        y: 0.6,
        opacity: 0.8,
        crop: [0.0; 4],
    };
    let mut small = Clip::new("small", "hd", ms(0), ms(1000));
    small.fx = fx();
    small.transform = Some(placed);
    // Sped up, so not seekable to a frame: decoded from its start, kept from the first frame
    // shown.
    let mut sped = Clip::new("sped", "hd", ms(0), ms(2000));
    sped.fx = fx();
    sped.speed = Speed::new(2, 1).expect("a speed");
    sped.transform = Some(placed);
    let mut converted = Clip::new("converted", "red", ms(0), ms(1000));
    converted.fx = fx();
    converted.transform = Some(placed);
    let mut cropped = Clip::new("cropped", "pal", ms(0), ms(1000));
    cropped.fx = fx();
    cropped.transform = Some(Transform {
        crop: [0.1, 0.05, 0.1, 0.05],
        ..placed
    });
    let cases = [
        (full, Expect::Exact),
        (small, Expect::Close),
        (sped, Expect::Close),
        (converted, Expect::Placed),
        (cropped, Expect::Placed),
    ];
    for (clip, expect) in cases {
        let mut p = base.clone();
        let id = clip.id.clone();
        add(&mut p, clip);
        p.overlay_track_mut("V2").items.push(Item::Placed {
            clip: id.clone(),
            at: ms(200),
        });
        for range in [None, Some((12, 40))] {
            let painted = plan(&p, range).expect("a plan");
            assert!(painted.overlays[0].paint.is_some());
            let got = graph_frames(&b, &painted, &dir, &Test::new(Mode::Identity));
            let want = graph_frames(
                &b,
                &plan(&without_fx(&p), range).expect("a plan"),
                &dir,
                &NoPainters,
            );
            let (dy, dc) = max_diff(&got, &want);
            match expect {
                Expect::Exact => assert!(got == want, "{id} {range:?}: Y {dy}, chroma {dc}"),
                Expect::Close => assert!(dy <= 2 && dc <= 8, "{id} {range:?}: Y {dy}, chroma {dc}"),
                Expect::Placed => {
                    let shifts = shifted_luma(&got, &want);
                    let here = shifts[4];
                    assert!(
                        shifts.iter().enumerate().all(|(i, &d)| i == 4 || d > here),
                        "{id} {range:?}: mean |dY| by shift {shifts:?}"
                    );
                    eprintln!("{id} {range:?}: Y {dy}, chroma {dc}, mean |dY| {here:.2}");
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Mean |dY| of the frames of `a` shifted by -1, 0 and 1 pixel in y, then x (row-major, centre at
/// 4) against `b`, two pixels in from the edges.
fn shifted_luma(a: &[u8], b: &[u8]) -> [f64; 9] {
    let (w, h) = (W as usize, H as usize);
    let frame = frame_len((W, H), false);
    let mut out = [0.0; 9];
    for (i, o) in out.iter_mut().enumerate() {
        let (dy, dx) = (i as isize / 3 - 1, i as isize % 3 - 1);
        let (mut sum, mut n) = (0u64, 0u64);
        for (fa, fb) in a.chunks(frame).zip(b.chunks(frame)) {
            for y in 2..h - 2 {
                for x in 2..w - 2 {
                    let ya = (y as isize + dy) as usize;
                    let xa = (x as isize + dx) as usize;
                    sum += u64::from(fa[ya * w + xa].abs_diff(fb[y * w + x]));
                    n += 1;
                }
            }
        }
        *o = sum as f64 / n as f64;
    }
    out
}

/// V1: `x` (footage with an effect, 30 frames) dissolving over 6 frames into `card` (a drawing
/// at double speed, 30 frames): x at 0..30, card at 24..54. V2: `p` (footage with an effect,
/// fading in and out over 6 frames) at 9..39.
fn coded(b: &Backend, dir: &Path) -> Project {
    let mut p = project(b, dir);
    let mut x = Clip::new("x", "red", ms(510), ms(1510));
    x.fx = fx();
    let mut card = Clip::new("card", "card", ms(0), ms(2000));
    card.speed = Speed::new(2, 1).expect("a speed");
    let mut o = Clip::new("p", "red", ms(1000), ms(2000));
    o.fx = fx();
    o.fade_in = ms(200);
    o.fade_out = ms(200);
    for c in [x, card, o] {
        add(&mut p, c);
    }
    p.main_track_mut().items = vec![
        Item::Clip { clip: "x".into() },
        Item::Transition {
            kind: TransitionKind::Dissolve,
            duration: ms(200),
        },
        Item::Clip {
            clip: "card".into(),
        },
    ];
    p.overlay_track_mut("V2").items.push(Item::Placed {
        clip: "p".into(),
        at: ms(300),
    });
    p
}

/// Reads the frames of a rendered file: per frame, the V1 code and tint, and the overlay's
/// code and tint (bottom half).
fn read(file: &Path) -> Vec<(u32, u8, u32, u8)> {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(file)
        .args(["-f", "rawvideo", "-pix_fmt", "yuv420p", "pipe:1"])
        .output()
        .expect("ffmpeg");
    assert!(out.status.success());
    let (w, h) = (W as usize, H as usize);
    let cw = w / 2;
    out.stdout
        .chunks(frame_len((W, H), false))
        .map(|f| {
            let bits = |row: usize| {
                (0..8).fold(0, |n, b| {
                    let x = w * (2 * b + 1) / 16;
                    n | (u32::from(f[row * w + x] > 128) << b)
                })
            };
            let u = |row: usize| f[w * h + row * cw + cw / 2];
            (bits(h / 4), u(h / 8), bits(3 * h / 4), u(3 * h / 8))
        })
        .collect()
}

/// What timeline frame `t` shows: V1 clip frame and tint (`None` inside the dissolve), overlay
/// item frame (`None` where it fades or is absent).
fn expected(t: i64) -> (Option<(u32, u8)>, Option<u32>) {
    let v1 = match t {
        0..24 => Some((t as u32, tint("x"))),
        30..54 => Some(((t - 24) as u32, tint("card"))),
        _ => None,
    };
    let o = (15..33).contains(&t).then(|| (t - 9) as u32);
    (v1, o)
}

fn check(frames: &[(u32, u8, u32, u8)], from: i64) {
    for (i, &(v, vt, o, ot)) in frames.iter().enumerate() {
        let t = from + i as i64;
        let (v1, over) = expected(t);
        if let Some((n, tint)) = v1 {
            assert_eq!(v, n, "V1 at timeline frame {t}");
            assert!(vt.abs_diff(tint) < 12, "V1 tint at {t}: {vt}");
        }
        if let Some(n) = over {
            assert_eq!(o, n, "overlay at timeline frame {t}");
            assert!(ot.abs_diff(200) < 12, "overlay tint at {t}: {ot}");
        }
        if !(9..39).contains(&t) {
            assert!(ot.abs_diff(200) > 40, "no overlay at {t}");
        }
    }
}

#[test]
fn painted_frames_are_the_clip_frames_in_wholes_ranges_and_parts() {
    let Some(b) = backend() else { return };
    let dir = workdir("frames");
    let p = coded(&b, &dir);
    let whole = plan(&p, None).expect("a plan");
    assert_eq!(whole.total_frames, 54);
    let t = Test::new(Mode::Code);
    let cancel = CancelToken::new();
    let out = dir.join("out/whole.mp4");
    let r = render::render_parts_painted(
        &b,
        &whole,
        std::slice::from_ref(&whole),
        Profile::Final,
        &out,
        None,
        &t,
        &cancel,
    )
    .expect("a render");
    assert!(r.ok(), "{:?}", r.problems);
    check(&read(&out), 0);
    // Each painted frame once: 30 + 30 on V1, 30 on the overlay.
    assert_eq!(t.calls.load(Ordering::Relaxed), 90);

    let range = plan(&p, Some((20, 45))).expect("a plan");
    let out = dir.join("out/range.mp4");
    let r = render::render_parts_painted(
        &b,
        &range,
        std::slice::from_ref(&range),
        Profile::Final,
        &out,
        None,
        &t,
        &cancel,
    )
    .expect("a range");
    assert!(r.ok(), "{:?}", r.problems);
    assert_eq!(read(&out).len(), 25);
    check(&read(&out), 20);

    // Parts cut inside the overlay's fade in, inside the dissolve and inside the overlay.
    let cuts = [(0, 12), (12, 27), (27, 54)];
    let plans: Vec<RenderPlan> = cuts
        .iter()
        .map(|&c| plan(&p, Some(c)).expect("a part"))
        .collect();
    let out = dir.join("out/parts.mp4");
    let r =
        render::render_parts_painted(&b, &whole, &plans, Profile::Final, &out, None, &t, &cancel)
            .expect("parts");
    assert!(r.ok(), "{:?}", r.problems);
    assert_eq!(r.parts, cuts.len());
    check(&read(&out), 0);
    // Nothing is left beside the outputs.
    let mut left: Vec<String> = std::fs::read_dir(dir.join("out"))
        .expect("out")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["parts.mp4", "range.mp4", "whole.mp4"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parts_are_split_by_the_size_of_their_painted_pictures() {
    let Some(b) = backend() else { return };
    let dir = workdir("split");
    let p = coded(&b, &dir);
    let whole = plan(&p, None).expect("a plan");
    let bytes = |pl: &RenderPlan| painted::painted_bytes(pl, Profile::Final);
    // A third of the whole: at least three parts, each within it, together the whole.
    let limit = bytes(&whole) / 3;
    let cuts = parts_within(&p, None, 32, &|pl| bytes(pl) <= limit).expect("parts");
    assert!(cuts.len() >= 3, "{cuts:?}");
    assert_eq!((cuts[0].0, cuts[cuts.len() - 1].1), (0, 54));
    assert!(cuts.windows(2).all(|w| w[0].1 == w[1].0), "{cuts:?}");
    let plans: Vec<RenderPlan> = cuts
        .iter()
        .map(|&c| plan(&p, Some(c)).expect("a part"))
        .collect();
    for (c, pl) in cuts.iter().zip(&plans) {
        assert!(bytes(pl) <= limit, "{c:?}: {} > {limit}", bytes(pl));
    }
    let cancel = CancelToken::new();
    let out = dir.join("out/split.mp4");
    let r = render::render_parts_painted(
        &b,
        &whole,
        &plans,
        Profile::Final,
        &out,
        None,
        &Test::new(Mode::Code),
        &cancel,
    )
    .expect("parts");
    assert!(r.ok(), "{:?}", r.problems);
    check(&read(&out), 0);
    // Below a single frame: one frame per part, still rendered.
    let tiny = parts_within(&p, Some((22, 26)), 32, &|pl| bytes(pl) <= 1).expect("parts");
    assert_eq!(tiny, [(22, 23), (23, 24), (24, 25), (25, 26)]);
    let range = plan(&p, Some((22, 26))).expect("a range");
    let plans: Vec<RenderPlan> = tiny
        .iter()
        .map(|&c| plan(&p, Some(c)).expect("a part"))
        .collect();
    let out = dir.join("out/frames.mp4");
    let r = render::render_parts_painted(
        &b,
        &range,
        &plans,
        Profile::Final,
        &out,
        None,
        &Test::new(Mode::Code),
        &cancel,
    )
    .expect("single frames");
    assert!(r.ok(), "{:?}", r.problems);
    check(&read(&out), 22);
    // Without paints the limit changes nothing: today's parts.
    let mut q = project(&b, &dir);
    for (i, at) in [0, 500, 1000, 1500].iter().enumerate() {
        add(
            &mut q,
            Clip::new(format!("c{i}"), "red", ms(*at), ms(at + 400)),
        );
    }
    q.main_track_mut().items = (0..4)
        .map(|i| Item::Clip {
            clip: format!("c{i}"),
        })
        .collect();
    for n in [1, 2, 3] {
        assert_eq!(
            parts_within(&q, None, n, &|pl| bytes(pl) <= 1).expect("parts"),
            cinecut_model::plan::parts(&q, None, n).expect("parts")
        );
        assert_eq!(
            cache_parts_within(&q, None, n, &|pl| bytes(pl) <= 1).expect("parts"),
            cinecut_model::plan::cache_parts(&q, None, n).expect("parts")
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn painted_overlays_that_cannot_be_seeked_are_the_same_in_parts() {
    let Some(b) = backend() else { return };
    let dir = workdir("unseekable");
    let mut base = project(&b, &dir);
    add(&mut base, Clip::new("bg", "red", ms(0), ms(2000)));
    base.main_track_mut().items = vec![Item::Clip { clip: "bg".into() }];
    // BT.709 footage at 1.5x, fading in and out, smaller; 25 fps footage on the 30 fps timeline.
    let mut fast = Clip::new("fast", "hd", ms(0), ms(1800));
    fast.fx = fx();
    fast.speed = Speed::new(3, 2).expect("a speed");
    fast.fade_in = ms(200);
    fast.fade_out = ms(200);
    fast.transform = Some(Transform {
        scale: 0.5,
        x: 0.7,
        y: 0.6,
        ..Transform::default()
    });
    let mut slow = Clip::new("pal", "pal", ms(0), ms(1200));
    slow.fx = fx();
    for clip in [fast, slow] {
        let mut p = base.clone();
        let id = clip.id.clone();
        add(&mut p, clip);
        p.overlay_track_mut("V2").items.push(Item::Placed {
            clip: id.clone(),
            at: ms(300),
        });
        let whole = plan(&p, None).expect("a plan");
        assert!(!whole.overlays[0].seekable, "{id}");
        assert_eq!(whole.total_frames, 60);
        // The overlay is at 9..45: cut inside its fade in, in the middle, inside its fade out.
        let want = graph_frames(&b, &whole, &dir, &Test::new(Mode::Identity));
        let mut got = Vec::new();
        for c in [(0, 14), (14, 30), (30, 41), (41, 60)] {
            let part = plan(&p, Some(c)).expect("a part");
            if c == (30, 41) {
                // Its painted picture holds its own 11 frames, not the 21 before them too.
                let frame = frame_len((W, H), true) as u64;
                assert_eq!(
                    painted::painted_bytes(&part, Profile::Final),
                    11 * frame / 2
                );
            }
            got.extend(graph_frames(&b, &part, &dir, &Test::new(Mode::Identity)));
        }
        assert!(got == want, "{id}: {:?}", max_diff(&got, &want));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parts_of_a_frame_or_two_join_at_the_right_rate() {
    let Some(b) = backend() else { return };
    let dir = workdir("short");
    let cancel = CancelToken::new();
    // Without and with an effect: a part too short for B-frames beside long ones.
    for painted in [false, true] {
        let mut p = project(&b, &dir);
        let mut x = Clip::new("x", "red", ms(0), ms(2000));
        if painted {
            x.fx = fx();
        }
        add(&mut p, x);
        p.main_track_mut().items = vec![Item::Clip { clip: "x".into() }];
        let whole = plan(&p, None).expect("a plan");
        for cuts in [
            vec![(0, 58), (58, 60)],
            vec![(0, 1), (1, 60)],
            vec![(0, 29), (29, 31), (31, 60)],
        ] {
            let plans: Vec<RenderPlan> = cuts
                .iter()
                .map(|&c| plan(&p, Some(c)).expect("a part"))
                .collect();
            let out = dir.join("out/short.mp4");
            let r = render::render_parts_painted(
                &b,
                &whole,
                &plans,
                Profile::Final,
                &out,
                None,
                &Test::new(Mode::Identity),
                &cancel,
            )
            .unwrap_or_else(|e| panic!("painted {painted}, {cuts:?}: {e}"));
            assert!(r.ok(), "painted {painted}, {cuts:?}: {:?}", r.problems);
            assert_eq!(r.frames, Some(60), "painted {painted}, {cuts:?}");
            let codes: Vec<u32> = read(&out).iter().map(|f| f.0).collect();
            assert_eq!(codes, (0..60).collect::<Vec<u32>>(), "{cuts:?}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// True while a process whose command line matches `pattern` is alive.
fn running(pattern: &str) -> bool {
    Command::new("pgrep")
        .args(["-f", pattern])
        .output()
        .is_ok_and(|o| o.status.success())
}

fn assert_gone(pattern: &str) {
    for _ in 0..50 {
        if !running(pattern) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("a process matching '{pattern}' survived");
}

#[test]
fn failures_leave_no_process_and_no_file() {
    let Some(b) = backend() else { return };
    let dir = workdir("failures");
    let mut p = project(&b, &dir);
    let mut x = Clip::new("x", "red", ms(0), ms(2000));
    x.fx = fx();
    add(&mut p, x);
    p.main_track_mut().items = vec![Item::Clip { clip: "x".into() }];
    let whole = plan(&p, None).expect("a plan");
    let out = dir.join("out/film.mp4");
    let source = regex(&dir.join("red.mp4"));
    let ours = regex(&dir);
    let cancel = CancelToken::new();
    type Expect = Box<dyn Fn(&MediaError) -> bool>;
    let cases: Vec<(Mode, Expect)> = vec![
        (
            Mode::FailAt(10),
            Box::new(|e| {
                *e == MediaError::Painter {
                    clip: "x".into(),
                    frame: 10,
                    message: "no such layer".into(),
                }
            }),
        ),
        (
            Mode::PanicAt(7),
            Box::new(
                |e| matches!(e, MediaError::Painter { frame: 7, message, .. } if message.contains("a painter panics")),
            ),
        ),
        (
            Mode::KillAt(10, format!("{source}.*rawvideo")),
            Box::new(
                |e| matches!(e, MediaError::Failed { what, .. } if what == "clip 'x': decoding frames for painting"),
            ),
        ),
        (
            Mode::KillAt(10, format!("pipe:0.*{ours}")),
            Box::new(
                |e| matches!(e, MediaError::Failed { what, .. } if what == "clip 'x': encoding painted frames"),
            ),
        ),
        (
            Mode::CancelAt(10, cancel.clone()),
            Box::new(|e| *e == MediaError::Cancelled),
        ),
    ];
    for (mode, ok) in cases {
        let t = Test::new(mode.clone());
        let r = render::render_parts_painted(
            &b,
            &whole,
            std::slice::from_ref(&whole),
            Profile::Final,
            &out,
            None,
            &t,
            &cancel,
        );
        let e = r.expect_err("a failure");
        assert!(ok(&e), "{e:?}");
        assert_gone(&ours);
        let left: Vec<_> = std::fs::read_dir(dir.join("out")).expect("out").collect();
        assert!(left.is_empty(), "left: {left:?}");
    }
    // Without painters a painted plan is an error too.
    let r = render::render(&b, &whole, Profile::Final, &out, &CancelToken::new());
    assert!(matches!(r, Err(MediaError::Painter { .. })), "{r:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Bytes of the files in `dir` (pending ones included).
fn folder_bytes(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter_map(|e| e.metadata().ok())
                .map(|m| m.len())
                .sum()
        })
        .unwrap_or(0)
}

#[test]
fn a_long_preview_keeps_its_cache_within_the_cap_and_one_part() {
    let Some(b) = backend() else { return };
    let dir = workdir("trim");
    let mut p = project(&b, &dir);
    // Noise, so that painted pictures are large next to the parts' sound.
    let noise = dir.join("noise.mp4");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=c=gray:s=320x180:r=30:d=3,noise=alls=80:allf=t+u",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-crf",
        "10",
        "-pix_fmt",
        "yuv420p",
        &noise.to_string_lossy(),
    ]);
    p.assets
        .insert("noise".into(), footage(&b, "noise", &noise));
    let mut x = Clip::new("x", "noise", ms(0), ms(3000));
    x.fx = fx();
    add(&mut p, x);
    p.main_track_mut().items = vec![Item::Clip { clip: "x".into() }];
    let whole = plan(&p, None).expect("a plan");
    let plans: Vec<RenderPlan> = [(0, 30), (30, 60), (60, 90)]
        .iter()
        .map(|&r| plan(&p, Some(r)).expect("a part"))
        .collect();
    let cancel = CancelToken::new();
    let render = |cache: &PartCache, name: &str| {
        render::render_parts_painted(
            &b,
            &whole,
            &plans,
            Profile::Preview,
            &dir.join("out").join(name),
            Some(cache),
            &Test::new(Mode::Identity),
            &cancel,
        )
        .expect("a render")
    };
    // What one render leaves in a cache without a limit: three painted pictures, three part
    // pictures and their sound.
    let roomy = PartCache::new(dir.join("roomy"), 1 << 30);
    render(&roomy, "a.mp4");
    let sizes = |ext: &str| -> Vec<u64> {
        std::fs::read_dir(&roomy.dir)
            .expect("cache")
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|x| x == ext))
            .filter_map(|e| e.metadata().ok())
            .map(|m| m.len())
            .collect()
    };
    let (mkv, mp4, wav) = (sizes("mkv"), sizes("mp4"), sizes("wav"));
    // The three sounds are the same silence: one file.
    assert_eq!((mkv.len(), mp4.len(), wav.len()), (3, 3, 1));
    let parts: u64 = mp4.iter().chain(&wav).sum();
    let max = |v: &[u64]| v.iter().copied().max().unwrap_or(0);
    let one_part = max(&mkv) + max(&mp4) + max(&wav);
    // A cap that holds the parts but not the painted pictures.
    let cap = parts;
    assert!(
        parts + mkv.iter().sum::<u64>() > cap + one_part,
        "the painted pictures are too small to tell: {mkv:?}, {parts}"
    );
    let tight = PartCache::new(dir.join("tight"), cap);
    let done = std::sync::atomic::AtomicBool::new(false);
    let (r, peak) = std::thread::scope(|s| {
        let watch = s.spawn(|| {
            let mut peak = 0;
            while !done.load(Ordering::Relaxed) {
                peak = peak.max(folder_bytes(&tight.dir));
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            peak
        });
        let r = render(&tight, "b.mp4");
        done.store(true, Ordering::Relaxed);
        (r, watch.join().expect("the watcher"))
    });
    assert!(r.ok(), "{:?}", r.problems);
    assert_eq!((r.parts, r.frames), (3, Some(90)));
    assert!(
        peak <= cap + one_part,
        "peak {peak} above the cap {cap} and one part {one_part}"
    );
    assert!(folder_bytes(&tight.dir) <= cap);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `path` as a pattern for `pgrep -f`.
fn regex(path: &Path) -> String {
    let mut s = String::new();
    for c in path.to_string_lossy().chars() {
        if ".[]()*+?^$|\\{}".contains(c) {
            s.push('\\');
        }
        s.push(c);
    }
    s
}

#[test]
fn the_cache_keeps_painted_pictures_and_its_limit() {
    let Some(b) = backend() else { return };
    let dir = workdir("cache");
    let p = coded(&b, &dir);
    let whole = plan(&p, None).expect("a plan");
    let cache = PartCache::new(dir.join("cache"), 1 << 30);
    let cancel = CancelToken::new();
    let render = |t: &Test, cache: &PartCache, name: &str| {
        render::render_parts_painted(
            &b,
            &whole,
            std::slice::from_ref(&whole),
            Profile::Preview,
            &dir.join("out").join(name),
            Some(cache),
            t,
            &cancel,
        )
        .expect("a render")
    };
    let first = Test::new(Mode::Code);
    let r = render(&first, &cache, "a.mp4");
    assert_eq!(r.reused, (0, 0));
    assert_eq!(first.calls.load(Ordering::Relaxed), 90);
    let kept = |ext: &str| {
        std::fs::read_dir(&cache.dir)
            .expect("cache")
            .filter(|e| {
                e.as_ref()
                    .is_ok_and(|e| e.path().extension().is_some_and(|x| x == ext))
            })
            .count()
    };
    assert_eq!(kept("mkv"), 3, "one per painted picture");
    // The same render again: the part comes from the cache, nothing is painted.
    let again = Test::new(Mode::Code);
    let r = render(&again, &cache, "b.mp4");
    assert_eq!(r.reused, (1, 1));
    assert_eq!(again.calls.load(Ordering::Relaxed), 0);
    // A part that is not cached reuses the painted pictures.
    std::fs::remove_file(cache_file(&cache.dir, "mp4")).expect("the cached picture");
    let third = Test::new(Mode::Code);
    let r = render(&third, &cache, "c.mp4");
    assert_eq!(r.reused, (0, 1));
    assert_eq!(third.calls.load(Ordering::Relaxed), 0);
    // Painters that draw differently paint again, and the part follows.
    let other = Test {
        version: "test-2",
        ..Test::new(Mode::Code)
    };
    let r = render(&other, &cache, "d.mp4");
    assert_eq!(r.reused, (0, 1));
    assert_eq!(other.calls.load(Ordering::Relaxed), 90);
    assert_eq!(kept("mkv"), 6);
    // A cache of one byte keeps nothing, and the render is still whole.
    let tiny = PartCache::new(dir.join("tiny"), 1);
    let r = render(&Test::new(Mode::Code), &tiny, "e.mp4");
    assert!(r.ok(), "{:?}", r.problems);
    let left = std::fs::read_dir(&tiny.dir).expect("tiny").count();
    assert_eq!(left, 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The one cached file with extension `ext`.
fn cache_file(dir: &Path, ext: &str) -> PathBuf {
    std::fs::read_dir(dir)
        .expect("cache")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|x| x == ext))
        .expect("a cached file")
}

/// `vfr.mp4` in `dir`: 320x180 at 30 fps but for a gap of 0.7 s (source frames 20 to 40 left
/// out), so of a variable rate; the gap is longer than the 0.5 s an input runs past its last frame.
fn vfr(dir: &Path) -> PathBuf {
    let vfr = dir.join("vfr.mp4");
    if !vfr.exists() {
        ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc=s=320x180:r=30:d=3,select='not(between(n,20,40))'",
            "-fps_mode",
            "vfr",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-pix_fmt",
            "yuv420p",
            &vfr.to_string_lossy(),
        ]);
    }
    vfr
}

/// V1: `v` (footage at 1.5x, 30 frames), then `w` (footage of a variable rate from 0.3 s, 30
/// frames), with a dissolve of 6 frames between them or none. V2: `o` (25 fps footage, fading in
/// and out over 6 frames, smaller) at 9..45. All with effects; none can be seeked to a frame.
fn unseekable(b: &Backend, dir: &Path, dissolve: bool) -> Project {
    let mut p = project(b, dir);
    p.assets.insert("vfr".into(), footage(b, "vfr", &vfr(dir)));
    let mut v = Clip::new("v", "red", ms(0), ms(1500));
    v.fx = fx();
    v.speed = Speed::new(3, 2).expect("a speed");
    let mut w = Clip::new("w", "vfr", ms(300), ms(1300));
    w.fx = fx();
    let mut o = Clip::new("o", "pal", ms(0), ms(1200));
    o.fx = fx();
    o.fade_in = ms(200);
    o.fade_out = ms(200);
    o.transform = Some(Transform {
        scale: 0.5,
        x: 0.7,
        y: 0.6,
        ..Transform::default()
    });
    for c in [v, w, o] {
        add(&mut p, c);
    }
    let mut items = vec![Item::Clip { clip: "v".into() }];
    if dissolve {
        items.push(Item::Transition {
            kind: TransitionKind::Dissolve,
            duration: ms(200),
        });
    }
    items.push(Item::Clip { clip: "w".into() });
    p.main_track_mut().items = items;
    p.overlay_track_mut("V2").items.push(Item::Placed {
        clip: "o".into(),
        at: ms(300),
    });
    p
}

/// The pictures painters get in the parts `plans` at `profile` when every part decodes its
/// footage itself, as every render in parts did before P12.5b.
fn pictures_by_part(b: &Backend, plans: &[RenderPlan], profile: Profile, dir: &Path) -> Pictures {
    let t = Test::new(Mode::Identity);
    for (i, plan) in plans.iter().enumerate() {
        let work = dir.join(format!("by-part{i}"));
        std::fs::create_dir_all(&work).expect("a folder");
        let looks = render::bake_looks(std::slice::from_ref(plan), &work).expect("looks");
        painted::make_pictures(b, plan, profile, &looks, &work, &t, &CancelToken::new())
            .expect("painted pictures");
        let _ = std::fs::remove_dir_all(&work);
    }
    t.pictures.into_inner().expect("pictures")
}

/// The clip frames whose pictures differ between `a` and `b` (the first few).
fn differences(a: &Pictures, b: &Pictures) -> Vec<(String, i64)> {
    let keys: BTreeSet<&(String, i64)> = a.keys().chain(b.keys()).collect();
    keys.into_iter()
        .filter(|k| a.get(*k) != b.get(*k))
        .take(8)
        .cloned()
        .collect()
}

/// `b` with an FFmpeg that writes its arguments into the returned log, a line for each run.
fn logging(b: &Backend, dir: &Path) -> (Backend, PathBuf) {
    let log = dir.join("ffmpeg.log");
    let script = dir.join("ffmpeg-logged");
    let text = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
        log.display(),
        b.ffmpeg.display()
    );
    std::fs::write(&script, text).expect("a script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(&script, mode).expect("mode");
    }
    // The system checks a new program once: before anything that has a deadline runs it.
    let out = Command::new(&script)
        .arg("-version")
        .output()
        .expect("it runs");
    assert!(out.status.success());
    let _ = std::fs::remove_file(&log);
    let logged = Backend {
        ffmpeg: script,
        ..b.clone()
    };
    (logged, log)
}

/// The decoders of `source` (a file name) in the log: runs that write raw frames of it.
fn decoders(log: &Path, source: &str) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains("rawvideo") && l.contains(source))
        .map(String::from)
        .collect()
}

#[test]
fn footage_that_cannot_be_seeked_is_decoded_once_across_parts() {
    let Some(b) = backend() else { return };
    let dir = workdir("once");
    let (logged, log) = logging(&b, &dir);
    let cancel = CancelToken::new();
    // Cut inside the overlay's fade in, between the V1 clips (inside their dissolve), in the gap
    // of the footage of a variable rate, inside the overlay's fade out.
    for (dissolve, cuts) in [
        (false, vec![(0, 14), (14, 30), (30, 44), (44, 60)]),
        (true, vec![(0, 14), (14, 27), (27, 38), (38, 54)]),
    ] {
        let p = unseekable(&b, &dir, dissolve);
        let whole = plan(&p, None).expect("a plan");
        assert_eq!(whole.total_frames, cuts[cuts.len() - 1].1);
        let unseekable = |paint: &Option<Box<Paint>>| {
            paint
                .as_ref()
                .is_some_and(|p| p.inputs.iter().all(|i| !i.seekable))
        };
        assert!(whole.segments.iter().all(|s| unseekable(&s.paint)));
        assert!(!whole.overlays[0].seekable);
        let plans: Vec<RenderPlan> = cuts
            .iter()
            .map(|&c| plan(&p, Some(c)).expect("a part"))
            .collect();
        let want = pictures_by_part(&b, &plans, Profile::Final, &dir);
        let _ = std::fs::remove_file(&log);
        let t = Test::new(Mode::Identity);
        let out = dir.join("out/once.mp4");
        let r = render::render_parts_painted(
            &logged,
            &whole,
            &plans,
            Profile::Final,
            &out,
            None,
            &t,
            &cancel,
        )
        .expect("a render");
        assert!(r.ok(), "{:?}", r.problems);
        assert_eq!(r.parts, cuts.len());
        let got = t.pictures.into_inner().expect("pictures");
        assert!(got.values().all(|h| h.len() == 1), "dissolve {dissolve}");
        assert!(
            got == want,
            "dissolve {dissolve}: {:?}",
            differences(&got, &want)
        );
        // Decoders of each clip (a decoder in every part: 2, 2, 4 and 3, 3, 4). Without the
        // dissolve the V1 clips are decoded once; the overlay's part after its fade in continues
        // into the next, but its first part and the one inside its fade out overlap their
        // neighbours. With it, the parts at the dissolve read its frames before their own.
        let counts = if dissolve { [2, 2, 2] } else { [1, 1, 3] };
        for (source, n) in ["red.mp4", "vfr.mp4", "pal.mp4"].into_iter().zip(counts) {
            let d = decoders(&log, source);
            assert_eq!(d.len(), n, "dissolve {dissolve}, {source}: {d:#?}");
        }
        std::fs::remove_file(&out).expect("the render");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 25 fps footage with an effect on the 30 fps timeline: 60 frames on V1, as `v`.
fn rate_converted(b: &Backend, dir: &Path) -> Project {
    let mut p = project(b, dir);
    let mut v = Clip::new("v", "pal", ms(0), ms(2000));
    v.fx = fx();
    add(&mut p, v);
    p.main_track_mut().items = vec![Item::Clip { clip: "v".into() }];
    p
}

#[test]
fn a_cached_part_passes_the_frames_of_a_decoder_on_or_ends_it() {
    let Some(b) = backend() else { return };
    let dir = workdir("pass");
    let (logged, log) = logging(&b, &dir);
    let p = rate_converted(&b, &dir);
    let cancel = CancelToken::new();
    let plans = |cuts: &[(i64, i64)]| -> Vec<RenderPlan> {
        cuts.iter()
            .map(|&c| plan(&p, Some(c)).expect("a part"))
            .collect()
    };
    let render = |cuts: &[(i64, i64)], cache: &PartCache, t: &Test| {
        let range = (cuts[0].0, cuts[cuts.len() - 1].1);
        let whole = plan(&p, Some(range)).expect("a plan");
        let out = dir.join("out/pass.mp4");
        let r = render::render_parts_painted(
            &logged,
            &whole,
            &plans(cuts),
            Profile::Preview,
            &out,
            Some(cache),
            t,
            &cancel,
        )
        .expect("a render");
        assert!(r.ok(), "{cuts:?}: {:?}", r.problems);
        std::fs::remove_file(&out).expect("the render");
        r
    };
    let frames = |pictures: &Pictures| -> Vec<i64> { pictures.keys().map(|(_, n)| *n).collect() };
    // Part 14..30 is cached; the decoder of 0..14 has decoded 14 frames, so it passes the 16 of
    // the cached part on to 30..45 rather than a new decoder decoding 30 again.
    let cuts = [(0, 14), (14, 30), (30, 45), (45, 60)];
    let want = pictures_by_part(&b, &plans(&cuts), Profile::Preview, &dir);
    let cache = PartCache::new(dir.join("cache-pass"), 1 << 30);
    render(&cuts[1..2], &cache, &Test::new(Mode::Identity));
    let _ = std::fs::remove_file(&log);
    let t = Test::new(Mode::Identity);
    let r = render(&cuts, &cache, &t);
    assert_eq!(r.reused.0, 1);
    let got = t.pictures.into_inner().expect("pictures");
    assert_eq!(frames(&got), (0..14).chain(30..60).collect::<Vec<i64>>());
    assert!(got.iter().all(|(k, h)| want.get(k) == Some(h)));
    let d = decoders(&log, "pal.mp4");
    assert_eq!(d.len(), 1, "{d:#?}");
    // Its pictures cached as well, no part needs frames: no decoder starts.
    std::fs::remove_dir_all(&cache.dir).expect("the cache");
    let cache = PartCache::new(dir.join("cache-pictures"), 1 << 30);
    render(&cuts, &cache, &Test::new(Mode::Identity));
    for f in std::fs::read_dir(&cache.dir)
        .expect("cache")
        .filter_map(Result::ok)
    {
        if f.path().extension().is_some_and(|x| x != "mkv") {
            std::fs::remove_file(f.path()).expect("a part");
        }
    }
    let _ = std::fs::remove_file(&log);
    let t = Test::new(Mode::Identity);
    assert_eq!(render(&cuts, &cache, &t).reused.0, 0);
    assert_eq!(t.calls.load(Ordering::Relaxed), 0);
    assert_eq!(decoders(&log, "pal.mp4").len(), 0);
    // Part 4..30 cached after 4 frames decoded: passing 26 costs more than decoding 30 again, so
    // the decoder of 0..4 stops there, as before.
    let cuts = [(0, 4), (4, 30), (30, 60)];
    let want = pictures_by_part(&b, &plans(&cuts), Profile::Preview, &dir);
    let cache = PartCache::new(dir.join("cache-end"), 1 << 30);
    render(&cuts[1..2], &cache, &Test::new(Mode::Identity));
    let _ = std::fs::remove_file(&log);
    let t = Test::new(Mode::Identity);
    assert_eq!(render(&cuts, &cache, &t).reused.0, 1);
    let got = t.pictures.into_inner().expect("pictures");
    assert_eq!(frames(&got), (0..4).chain(30..60).collect::<Vec<i64>>());
    assert!(got.iter().all(|(k, h)| want.get(k) == Some(h)));
    let d = decoders(&log, "pal.mp4");
    assert_eq!(d.len(), 2, "{d:#?}");
    assert!(d[0].contains("trim=end_frame=4,"), "{}", d[0]);
    assert!(
        d[1].contains("trim=start_frame=30:end_frame=60,"),
        "{}",
        d[1]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn decoders_waiting_between_parts_are_bounded() {
    let Some(b) = backend() else { return };
    let dir = workdir("bound");
    let (logged, log) = logging(&b, &dir);
    // V1: footage at 1.5x; V2 to V6: 25 fps footage, small, side by side. Six clips that cannot be
    // seeked to a frame cross both part boundaries, two more than may wait at once.
    let mut p = project(&b, &dir);
    let mut v = Clip::new("v", "red", ms(0), ms(3000));
    v.fx = fx();
    v.speed = Speed::new(3, 2).expect("a speed");
    add(&mut p, v);
    p.main_track_mut().items = vec![Item::Clip { clip: "v".into() }];
    for k in 0..5 {
        let id = format!("o{k}");
        let mut o = Clip::new(&id, "pal", ms(0), ms(2000));
        o.fx = fx();
        o.transform = Some(Transform {
            scale: 0.2,
            x: 0.1 + 0.2 * k as f64,
            y: 0.5,
            ..Transform::default()
        });
        add(&mut p, o);
        p.overlay_track_mut(&format!("V{}", k + 2))
            .items
            .push(Item::Placed {
                clip: id,
                at: ms(0),
            });
    }
    let whole = plan(&p, None).expect("a plan");
    assert_eq!((whole.total_frames, whole.overlays.len()), (60, 5));
    let plans: Vec<RenderPlan> = [(0, 20), (20, 40), (40, 60)]
        .iter()
        .map(|&c| plan(&p, Some(c)).expect("a part"))
        .collect();
    let want = pictures_by_part(&b, &plans, Profile::Final, &dir);
    let _ = std::fs::remove_file(&log);
    let t = Test::new(Mode::Identity);
    let out = dir.join("out/bound.mp4");
    let r = render::render_parts_painted(
        &logged,
        &whole,
        &plans,
        Profile::Final,
        &out,
        None,
        &t,
        &CancelToken::new(),
    )
    .expect("a render");
    assert!(r.ok(), "{:?}", r.problems);
    let got = t.pictures.into_inner().expect("pictures");
    assert!(got == want, "{:?}", differences(&got, &want));
    // V1 and the first three overlays keep their decoders (V1's costs most to start again); the
    // last two decode from their start in every part, as before.
    assert_eq!(decoders(&log, "red.mp4").len(), 1);
    assert_eq!(decoders(&log, "pal.mp4").len(), 3 + 2 * 3);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_decoder_waiting_between_parts_ends_with_the_render() {
    let Some(b) = backend() else { return };
    let dir = workdir("waiting");
    // V1 (25 fps) and V2 (BT.709 footage at 1.5x) across two parts: the V1 decoder waits for the
    // second part while the overlay's picture is made.
    let mut p = rate_converted(&b, &dir);
    let mut o = Clip::new("o", "hd", ms(0), ms(3000));
    o.fx = fx();
    o.speed = Speed::new(3, 2).expect("a speed");
    o.transform = Some(Transform {
        scale: 0.5,
        ..Transform::default()
    });
    add(&mut p, o);
    p.overlay_track_mut("V2").items.push(Item::Placed {
        clip: "o".into(),
        at: ms(0),
    });
    let whole = plan(&p, None).expect("a plan");
    let plans: Vec<RenderPlan> = [(0, 30), (30, 60)]
        .iter()
        .map(|&c| plan(&p, Some(c)).expect("a part"))
        .collect();
    let out = dir.join("out/film.mp4");
    let pal = format!("{}.*rawvideo", regex(&dir.join("pal.mp4")));
    let ours = regex(&dir);
    let cancel = CancelToken::new();
    let at_o = |m: Mode| Mode::In("o".into(), Box::new(m));
    type Expect = Box<dyn Fn(&MediaError) -> bool>;
    let cases: Vec<(Mode, Expect)> = vec![
        // Killed while it waits: the next part reads what it had written, then its end.
        (
            at_o(Mode::KillAt(10, pal.clone())),
            Box::new(|e| {
                matches!(e, MediaError::Failed { what, stderr, .. }
                    if what == "clip 'v': decoding frames for painting" && stderr.contains("signal 9"))
            }),
        ),
        (
            at_o(Mode::PanicAt(10)),
            Box::new(|e| matches!(e, MediaError::Painter { clip, frame: 10, .. } if clip == "o")),
        ),
        (
            at_o(Mode::FailAt(40)),
            Box::new(|e| matches!(e, MediaError::Painter { clip, frame: 40, .. } if clip == "o")),
        ),
        // Last: it cancels the token for good.
        (
            at_o(Mode::CancelAt(10, cancel.clone())),
            Box::new(|e| *e == MediaError::Cancelled),
        ),
    ];
    for (mode, ok) in cases {
        let t = Test::new(mode);
        let r = render::render_parts_painted(
            &b,
            &whole,
            &plans,
            Profile::Final,
            &out,
            None,
            &t,
            &cancel,
        );
        let e = r.expect_err("a failure");
        assert!(ok(&e), "{e:?}");
        assert_gone(&ours);
        let left: Vec<_> = std::fs::read_dir(dir.join("out")).expect("out").collect();
        assert!(left.is_empty(), "left: {left:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
