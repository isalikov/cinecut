//! `pictures`, the clip's own picture at chosen frames, through real FFmpeg: the same bytes a
//! render of the timeline hands to the clip's painter for those frames, from a plan of the clip
//! alone over all its frames, over the range of the frames asked for, and over one frame. Asked
//! in any order with repeats; a frame outside the clip, too many frames, a cancel and a plan
//! without effects on footage are errors.

use cinecut_media::painted::{Painter, Painters, Picture, Rect, frame_len};
use cinecut_media::pictures::{MAX_PICTURES, pictures};
use cinecut_media::render::{self, Profile};
use cinecut_media::{Backend, CancelToken, MediaError};
use cinecut_model::Project;
use cinecut_model::effect::{EffectDef, EffectUse};
use cinecut_model::look::{Grade, Look, Lut};
use cinecut_model::plan::{Paint, clip_alone, plan};
use cinecut_model::project::{Asset, Clip, Item, Transform};
use cinecut_model::time::{Rate, Speed, Time};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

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

/// The source frame number as 8 blocks in the top half (untagged, so taken as BT.601).
fn coded(rate: u32) -> String {
    format!(
        "color=c=red:s=320x180:r={rate}:d=3,format=yuv444p,geq=lum='if(lt(Y,H/2),255*mod(floor(N/pow(2,floor(X*8/W))),2),lum(X,Y))':cb='if(lt(Y,H/2),128,cb(X,Y))':cr='if(lt(Y,H/2),128,cr(X,Y))'"
    )
}

/// A fresh folder with `c30.mp4` and `c25.mp4` (320x180 at 30 and 25 fps, 3 s, the frame number
/// coded), `sq.mp4` (640x480, 4:3, 30 fps, 3 s, a test pattern) and `invert.cube`.
fn workdir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cinecut-pictures-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("out")).expect("a work folder");
    let dir = dir.canonicalize().expect("canonical");
    for (name, source) in [
        ("c30.mp4", coded(30)),
        ("c25.mp4", coded(25)),
        ("sq.mp4", "testsrc=s=640x480:r=30:d=3".to_string()),
    ] {
        ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            &source,
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "16",
            "-pix_fmt",
            "yuv420p",
            &dir.join(name).to_string_lossy(),
        ]);
    }
    std::fs::write(
        dir.join("invert.cube"),
        "LUT_3D_SIZE 2\n1 1 1\n0 1 1\n1 0 1\n0 0 1\n1 1 0\n0 1 0\n1 0 0\n0 0 0\n",
    )
    .expect("a LUT");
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
    let mut p = Project::new("pictures");
    p.settings.width = W;
    p.settings.height = H;
    p.settings.fps = Rate::fps(30);
    for id in ["c30", "c25", "sq"] {
        let a = footage(b, id, &dir.join(format!("{id}.mp4")));
        p.assets.insert(id.into(), a);
    }
    p.effects
        .insert("vf".into(), EffectDef::new("effect vf() {\n  picture\n}"));
    p
}

fn ms(n: i64) -> Time {
    Time::from_millis(n)
}

/// A clip with the effect.
fn clip(id: &str, asset: &str, from: i64, to: i64) -> Clip {
    let mut c = Clip::new(id, asset, ms(from), ms(to));
    c.fx = vec![EffectUse::new("vf", BTreeMap::new())];
    c
}

/// Records the picture each clip's painter is handed, by clip frame, and copies it.
#[derive(Default)]
struct Recorder {
    frames: Mutex<BTreeMap<(String, i64), Vec<u8>>>,
    places: Mutex<BTreeMap<String, (bool, Rect)>>,
}

struct Recording<'a> {
    r: &'a Recorder,
    clip: String,
}

impl Painters for Recorder {
    fn painter(
        &self,
        paint: &Paint,
        _size: (u32, u32),
        _alpha: bool,
    ) -> Result<Box<dyn Painter + '_>, String> {
        Ok(Box::new(Recording {
            r: self,
            clip: paint.clip.clone(),
        }))
    }

    fn key(&self, paint: &Paint) -> String {
        format!("recorder-{}", paint.key())
    }
}

impl Painter for Recording<'_> {
    fn paint(&self, n: i64, picture: Option<Picture>, out: &mut [u8]) -> Result<(), String> {
        let p = picture.ok_or("footage has a picture")?;
        out.copy_from_slice(p.yuv);
        let frames = &mut self.r.frames.lock().map_err(|e| e.to_string())?;
        let old = frames.insert((self.clip.clone(), n), p.yuv.to_vec());
        assert!(old.is_none(), "frame {n} of '{}' painted twice", self.clip);
        let mut places = self.r.places.lock().map_err(|e| e.to_string())?;
        places.insert(self.clip.clone(), (p.alpha, p.inside));
        Ok(())
    }
}

/// What a render of the whole timeline hands to the painters.
fn recorded(b: &Backend, p: &Project, dir: &Path) -> Recorder {
    let whole = plan(p, None).expect("a plan");
    let r = Recorder::default();
    let report = render::render_parts_painted(
        b,
        &whole,
        std::slice::from_ref(&whole),
        Profile::Final,
        &dir.join("out/whole.mp4"),
        None,
        &r,
        &CancelToken::new(),
    )
    .expect("a render");
    assert!(report.ok(), "{:?}", report.problems);
    r
}

#[test]
fn pictures_are_the_frames_a_render_hands_the_painter() {
    let Some(b) = backend() else { return };
    let dir = workdir("same");
    let base = project(&b, &dir);
    let lut = dir.join("invert.cube").to_string_lossy().into_owned();
    let mut sped = clip("sped", "c30", 200, 2300);
    sped.speed = Speed::new(3, 2).expect("a speed");
    let mut cropped = clip("cropped", "sq", 300, 1800);
    cropped.transform = Some(Transform {
        scale: 0.5,
        x: 0.3,
        y: 0.6,
        opacity: 0.8,
        crop: [0.1, 0.05, 0.2, 0.1],
    });
    cropped.fade_in = ms(300);
    cropped.fade_out = ms(200);
    let mut graded = clip("graded", "c30", 400, 1600);
    graded.look = Some(Box::new(Look {
        grade: Grade {
            saturation: 1.3,
            ..Grade::default()
        },
        lut: Some(Lut {
            path: lut,
            fingerprint: "invert".into(),
            mix: 0.7,
        }),
    }));
    let cases = [
        (clip("seekable", "c30", 500, 1500), false),
        (sped, false),
        (clip("rate", "c25", 300, 2300), false),
        (clip("between", "c30", 510, 1710), false),
        (cropped, true),
        (clip("square", "sq", 0, 1500), false),
        (graded, false),
    ];
    for (c, overlay) in cases {
        let id = c.id.clone();
        let mut p = base.clone();
        let frames = c.frames(p.settings.fps);
        p.clips.insert(id.clone(), c);
        if overlay {
            p.clips
                .insert("bg".into(), Clip::new("bg", "c30", ms(0), ms(2500)));
            p.main_track_mut().items = vec![Item::Clip { clip: "bg".into() }];
            p.overlay_track_mut("V2").items = vec![Item::Placed {
                clip: id.clone(),
                at: ms(400),
            }];
        } else {
            p.main_track_mut().items = vec![
                Item::Gap { duration: ms(300) },
                Item::Clip { clip: id.clone() },
            ];
        }
        let r = recorded(&b, &p, &dir);
        let rec = r.frames.lock().expect("frames").clone();
        let (alpha, inside) = r.places.lock().expect("places")[&id];
        assert_eq!(alpha, overlay, "{id}");
        assert!(
            (0..frames).all(|n| rec.contains_key(&(id.clone(), n))),
            "{id}: every frame painted"
        );
        assert_ne!(
            rec[&(id.clone(), 0)],
            rec[&(id.clone(), frames - 1)],
            "{id}: the frames differ"
        );
        let mid = frames / 2;
        let asks: [((i64, i64), Vec<i64>); 3] = [
            ((0, frames), vec![frames - 1, 0, mid, mid, 3]),
            ((mid - 2, frames - 1), vec![frames - 2, mid - 2, mid + 1]),
            ((mid + 1, mid + 2), vec![mid + 1]),
        ];
        for (range, ns) in asks {
            let alone = clip_alone(&p, &id, overlay, range).expect("a plan of the clip alone");
            let got = pictures(&b, &alone, (W, H), &ns, &CancelToken::new())
                .unwrap_or_else(|e| panic!("{id} {range:?}: {e}"));
            assert_eq!(
                (got.clip.as_str(), got.size, got.alpha, got.inside),
                (id.as_str(), (W, H), alpha, inside),
                "{id} {range:?}"
            );
            assert_eq!(got.frames.len(), ns.len());
            for (frame, n) in got.frames.iter().zip(&ns) {
                assert_eq!(frame.len(), frame_len((W, H), alpha));
                assert!(
                    *frame == rec[&(id.clone(), *n)],
                    "{id} {range:?}: frame {n} differs from the render's"
                );
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pictures_refuse_what_they_cannot_show() {
    let Some(b) = backend() else { return };
    let dir = workdir("refuse");
    let mut p = project(&b, &dir);
    p.clips.insert("x".into(), clip("x", "c25", 0, 1000));
    p.clips
        .insert("plain".into(), Clip::new("plain", "c30", ms(0), ms(1000)));
    let whole = clip_alone(&p, "x", false, (0, 30)).expect("a plan");
    let at = |ns: &[i64], cancel: &CancelToken| {
        pictures(&b, &whole, (W, H), ns, cancel)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default()
    };
    let none = CancelToken::new();
    assert!(
        at(&[3, 30], &none).contains("frame 30 of clip 'x' is outside its frames 0..30"),
        "{}",
        at(&[3, 30], &none)
    );
    assert!(at(&[-1], &none).contains("frame -1 of clip 'x'"));
    let many = vec![1; MAX_PICTURES + 1];
    assert!(at(&many, &none).contains("1..48 frames at a time, not 49"));
    assert!(at(&[], &none).contains("not 0"));
    let cancelled = CancelToken::new();
    cancelled.cancel();
    assert!(matches!(
        pictures(&b, &whole, (W, H), &[1], &cancelled),
        Err(MediaError::Cancelled)
    ));
    let plain = clip_alone(&p, "plain", false, (0, 30)).expect("a plan");
    let e = pictures(&b, &plain, (W, H), &[1], &none).expect_err("no effects");
    assert!(e.to_string().contains("one clip with effects"), "{e}");
    let missing = clip_alone(&p, "nope", false, (0, 30)).expect_err("no clip");
    assert!(missing[0].message.contains("no clip 'nope'"));
    let _ = std::fs::remove_dir_all(&dir);
}
