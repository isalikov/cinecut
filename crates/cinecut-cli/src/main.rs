//! `cinecut-core`: the command-line interface. Every command is a thin wrapper over the same
//! `cinecut_engine::Engine` the MCP server uses.

use cinecut_engine::fs::FsPolicy;
use cinecut_engine::{Config, Engine, EvalOpts, ExportReq, InspectReq, Reply, WatchReq};
use cinecut_media::CancelToken;
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "cinecut-core — agent-native headless video editing engine

USAGE:
  cinecut-core doctor                              check FFmpeg version, encoders, filters, cache
  cinecut-core spec [topic]                        Cine-Pipe reference (topics: time, lint, watch, annotations, audio, transitions, speech, titles, subtitles, overlays, editing, color, effects)
  cinecut-core init <project.cinecut> [--fps 30] [--size 1920x1080] [--name NAME]
  cinecut-core probe <media>...                    media inventory
  cinecut-core scan <media|dir>...                 inventory + shot/black/freeze/audio analysis (cached)
  cinecut-core watch <media|project.cinecut> --out FILE [--target ID] [--mode sheet|shots|frames|audio]
                [--from T] [--to T] [--n N] [--size PX] [--times T,T,...]
                                                   --times: up to 8 moments per call (frames); for more, a sheet with --n
  cinecut-core eval [script.cine|-] [--project P.cinecut] [--no-strict] [--replace] [--preview SHEET.jpg]
                                                   --replace: the script builds the whole edit (assets and
                                                   annotations kept), so re-running it leaves nothing stale
  cinecut-core inspect <project.cinecut> [status|assets|asset|timeline|annotations|transcript|proxy|effects|lint|spec|doctor]
                [--id ID] [--tag TAG] [--text TEXT] [--from T] [--to T] [--analyze] [--limit N] [--offset N]
                transcript --id ID --from T --to T --verify   before captioning a line: recognise it six times
                                                   and show which words agree
  cinecut-core lint <project.cinecut>              exits 3 on ERROR findings (`inspect P lint` prints the same and exits 0)
  cinecut-core preview <project.cinecut> --out preview.mp4 [--from T] [--to T]
  cinecut-core export <project.cinecut> --out final.mp4|edit.otio|edit.edl|edit.fcpxml|subs.srt|subs.vtt [--from T] [--to T]
  cinecut-core mcp [--project P.cinecut] [--save-images DIR] [--log FILE]   stdio MCP server

GLOBAL OPTIONS:
  --root DIR      allowed filesystem root, read and write (repeatable; also $CINECUT_ROOTS, a path list;
                  default: current directory; `--root /` = unrestricted)
  --read-root DIR read-only root, e.g. where the footage lives (repeatable; also $CINECUT_READ_ROOTS;
                  default: none, or those of ~/.config/cinecut/env, where the installer puts the footage folders)
  --cache DIR     analysis cache (default: <first root>/.cinecut-cache, or $CINECUT_CACHE)
  --json          machine-readable output

Times: 12.4s, 500ms, 48f, 01:15.5 or seconds. Exit codes: 0 ok, 1 error, 2 usage, 3 invalid edit/lint errors, 4 FFmpeg missing.";

#[derive(Default)]
struct Args {
    pos: Vec<String>,
    flags: Vec<(String, Option<String>)>,
}

const VALUE_FLAGS: &[&str] = &[
    "--limit",
    "--offset",
    "--root",
    "--read-root",
    "--cache",
    "--project",
    "--out",
    "--target",
    "--mode",
    "--from",
    "--to",
    "--n",
    "--size",
    "--times",
    "--id",
    "--tag",
    "--text",
    "--fps",
    "--name",
    "--preview",
    "--save-images",
    "--log",
    "--format",
];
const BOOL_FLAGS: &[&str] = &[
    "--json",
    "--no-strict",
    "--replace",
    "--verify",
    "--analyze",
    "--help",
    "-h",
];

impl Args {
    fn parse(raw: &[String]) -> Result<Args, String> {
        let mut a = Args::default();
        let mut i = 0;
        while i < raw.len() {
            let s = &raw[i];
            if let Some((k, v)) = s.split_once('=').filter(|(k, _)| k.starts_with("--")) {
                if !VALUE_FLAGS.contains(&k) {
                    return Err(format!("unknown option '{k}'"));
                }
                a.flags.push((k.to_string(), Some(v.to_string())));
            } else if VALUE_FLAGS.contains(&s.as_str()) {
                let v = raw
                    .get(i + 1)
                    .ok_or_else(|| format!("option '{s}' needs a value"))?;
                a.flags.push((s.clone(), Some(v.clone())));
                i += 1;
            } else if BOOL_FLAGS.contains(&s.as_str()) {
                a.flags.push((s.clone(), None));
            } else if s.starts_with("--") {
                return Err(format!("unknown option '{s}'"));
            } else {
                a.pos.push(s.clone());
            }
            i += 1;
        }
        Ok(a)
    }

    fn get(&self, k: &str) -> Option<&str> {
        self.flags
            .iter()
            .rev()
            .find(|(f, _)| f == k)
            .and_then(|(_, v)| v.as_deref())
    }

    fn all(&self, k: &str) -> Vec<&str> {
        self.flags
            .iter()
            .filter(|(f, _)| f == k)
            .filter_map(|(_, v)| v.as_deref())
            .collect()
    }

    fn has(&self, k: &str) -> bool {
        self.flags.iter().any(|(f, _)| f == k)
    }
}

enum Fail {
    Usage(String),
    Error(String),
    Invalid(String),
    Backend(String),
}

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = raw.first().cloned() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    if matches!(cmd.as_str(), "--help" | "-h" | "help") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if matches!(cmd.as_str(), "--version" | "-V" | "version") {
        println!("cinecut-core {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    // Global options may come before or after the command: the command is the first word.
    let mut args = match Args::parse(&raw) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    if args.has("--help") || args.has("-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if args.pos.is_empty() {
        eprintln!("error: no command\n\n{USAGE}");
        return ExitCode::from(2);
    }
    let cmd = args.pos.remove(0);
    match run(&cmd, &args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Fail::Usage(m)) => {
            eprintln!("error: {m}\n\n{USAGE}");
            ExitCode::from(2)
        }
        Err(Fail::Error(m)) => {
            eprintln!("{m}");
            ExitCode::from(1)
        }
        Err(Fail::Invalid(m)) => {
            eprintln!("{m}");
            ExitCode::from(3)
        }
        Err(Fail::Backend(m)) => {
            eprintln!("{m}");
            ExitCode::from(4)
        }
    }
}

fn cwd() -> Result<PathBuf, Fail> {
    std::env::current_dir()
        .map_err(|e| Fail::Error(format!("cannot read the current directory: {e}")))
}

/// Roots from the options and the environment (`CINECUT_ROOTS`, `CINECUT_READ_ROOTS`: path
/// lists).
fn policy(args: &Args) -> Result<FsPolicy, Fail> {
    let env = |k: &str| -> Vec<PathBuf> {
        cinecut_media::config::var_os(k)
            .map(|v| {
                std::env::split_paths(&v)
                    .filter(|p| !p.as_os_str().is_empty())
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut roots: Vec<PathBuf> = args.all("--root").iter().map(PathBuf::from).collect();
    roots.extend(env("CINECUT_ROOTS"));
    if roots.iter().any(|r| r == Path::new("/")) {
        return Ok(FsPolicy::unrestricted());
    }
    if roots.is_empty() {
        roots.push(cwd()?);
    }
    let mut read: Vec<PathBuf> = args.all("--read-root").iter().map(PathBuf::from).collect();
    read.extend(env("CINECUT_READ_ROOTS"));
    FsPolicy::new(&roots)
        .and_then(|p| p.with_read_only(&read))
        .map_err(Fail::Usage)
}

fn engine(args: &Args, project: Option<&str>) -> Result<Engine, Fail> {
    let fs = policy(args)?;
    let base = cwd()?;
    let cache_dir = args
        .get("--cache")
        .map(PathBuf::from)
        .or_else(|| cinecut_media::config::var_os("CINECUT_CACHE").map(PathBuf::from))
        .unwrap_or_else(|| {
            fs.roots()
                .first()
                .cloned()
                .unwrap_or_else(|| base.clone())
                .join(".cinecut-cache")
        });
    Engine::new(Config {
        fs,
        cache_dir,
        project: project.map(PathBuf::from),
        base_dir: base,
    })
    .map_err(Fail::Error)
}

fn require_backend(e: &Engine) -> Result<(), Fail> {
    if e.backend().is_none() {
        let d = e.doctor();
        return Err(Fail::Backend(d.text));
    }
    Ok(())
}

/// Print a reply (and write its images) according to `--json`.
fn emit(args: &Args, reply: &Reply, image_paths: &[PathBuf]) {
    if args.has("--json") {
        let v = json!({
            "ok": reply.ok,
            "text": reply.text,
            "data": reply.data,
            "images": image_paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
    } else {
        println!("{}", reply.text);
        for p in image_paths {
            println!("wrote {}", p.display());
        }
    }
}

fn write_images(reply: &Reply, out: &Path) -> Result<Vec<PathBuf>, Fail> {
    let mut paths = Vec::new();
    let n = reply.images.len();
    for (i, img) in reply.images.iter().enumerate() {
        let ext = if img.mime == "image/png" {
            "png"
        } else {
            "jpg"
        };
        let p = if n == 1 {
            let mut p = out.to_path_buf();
            if p.extension().is_none() {
                p.set_extension(ext);
            }
            p
        } else {
            let stem = out
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "frame".into());
            out.with_file_name(format!("{stem}-{}.{ext}", i + 1))
        };
        std::fs::write(&p, &img.data)
            .map_err(|e| Fail::Error(format!("cannot write '{}': {e}", p.display())))?;
        paths.push(p);
    }
    Ok(paths)
}

fn finish(args: &Args, reply: Reply, images: &[PathBuf], invalid_is_3: bool) -> Result<(), Fail> {
    emit(args, &reply, images);
    if reply.ok {
        Ok(())
    } else if invalid_is_3 {
        Err(Fail::Invalid(String::new()))
    } else {
        Err(Fail::Error(String::new()))
    }
}

fn time_value(s: Option<&str>) -> Option<Value> {
    s.map(|v| json!(v))
}

/// A Cine-Pipe-safe name derived from a file stem.
fn ident_for(path: &Path, taken: &[String]) -> String {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "clip".into());
    let mut id: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    if id.is_empty() || id.starts_with(|c: char| c.is_ascii_digit()) {
        id = format!("m_{id}");
    }
    // Names are limited to 64 bytes; long camera and phone stems are cut (the name is
    // ASCII here) so that `_src` and a number such as `_2` still fit.
    id.truncate(56);
    if !cinecut_lang::is_assignable(&id) {
        id.push_str("_src");
    }
    let base = id.clone();
    let mut k = 2;
    while taken.contains(&id) {
        id = format!("{base}_{k}");
        k += 1;
    }
    id
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Import media files into an ephemeral session; returns their asset ids.
fn import_all(
    e: &mut Engine,
    files: &[PathBuf],
    cancel: &CancelToken,
) -> Result<Vec<String>, Fail> {
    let mut ids: Vec<String> = Vec::new();
    let mut script = String::new();
    for f in files {
        let id = ident_for(f, &ids);
        script.push_str(&format!("{id} = load({})\n", quote(&f.to_string_lossy())));
        ids.push(id);
    }
    let r = e.eval(
        &script,
        &EvalOpts {
            strict: false,
            ..EvalOpts::default()
        },
        cancel,
    );
    if !r.ok {
        return Err(Fail::Error(r.text));
    }
    Ok(ids)
}

fn media_files(paths: &[String]) -> Result<Vec<PathBuf>, Fail> {
    let mut out = Vec::new();
    for p in paths {
        let pb = PathBuf::from(p);
        if pb.is_dir() {
            let mut entries: Vec<PathBuf> = std::fs::read_dir(&pb)
                .map_err(|e| Fail::Error(format!("cannot list '{p}': {e}")))?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|f| f.is_file() && cinecut_media::probe::check_extension(f).is_ok())
                .collect();
            entries.sort();
            out.extend(entries);
        } else {
            out.push(pb);
        }
    }
    if out.is_empty() {
        return Err(Fail::Usage("no media files given".into()));
    }
    Ok(out)
}

fn run(cmd: &str, args: &Args) -> Result<(), Fail> {
    let cancel = CancelToken::new();
    match cmd {
        "doctor" => {
            let e = engine(args, None)?;
            let r = e.doctor();
            let ok = r.ok;
            emit(args, &r, &[]);
            if ok {
                Ok(())
            } else {
                Err(Fail::Backend(String::new()))
            }
        }
        "spec" => {
            let text = match args.pos.first() {
                None => cinecut_lang::SPEC.to_string(),
                Some(t) => cinecut_lang::topic(t).map(String::from).ok_or_else(|| {
                    Fail::Usage(format!(
                        "unknown topic '{t}' (topics: {})",
                        cinecut_lang::TOPICS.join(", ")
                    ))
                })?,
            };
            println!("{text}");
            Ok(())
        }
        "init" => {
            let path = args
                .pos
                .first()
                .ok_or_else(|| Fail::Usage("init needs a project path".into()))?;
            if Path::new(path).exists() {
                return Err(Fail::Error(format!("'{path}' already exists")));
            }
            let mut e = engine(args, Some(path))?;
            let mut settings = Vec::new();
            if let Some(n) = args.get("--name") {
                settings.push(quote(n));
            }
            if let Some(f) = args.get("--fps") {
                settings.push(format!(
                    "fps={}",
                    if f.contains('/') {
                        quote(f)
                    } else {
                        f.to_string()
                    }
                ));
            }
            if let Some(s) = args.get("--size") {
                let (w, h) = s
                    .split_once(['x', 'X'])
                    .ok_or_else(|| Fail::Usage("--size must look like 1920x1080".into()))?;
                settings.push(format!("size=({w},{h})"));
            }
            let r = if settings.is_empty() {
                e.tx("save", None, None)
            } else {
                e.eval(
                    &format!("project({})", settings.join(", ")),
                    &EvalOpts::default(),
                    &cancel,
                )
            };
            if !r.ok {
                return finish(args, r, &[], true);
            }
            let r = e.tx("save", None, None);
            finish(args, r, &[], false)
        }
        "probe" | "scan" => {
            let files = media_files(&args.pos)?;
            let mut e = engine(args, None)?;
            require_backend(&e)?;
            let ids = import_all(&mut e, &files, &cancel)?;
            let mut text = Vec::new();
            let mut data = Vec::new();
            for id in &ids {
                let req = InspectReq {
                    q: Some("asset".into()),
                    id: Some(id.clone()),
                    analyze: cmd == "scan",
                    ..Default::default()
                };
                let r = e.inspect(&req, &cancel);
                text.push(r.text.clone());
                data.push(r.data);
            }
            let reply = Reply::ok(text.join("\n\n")).with_data(json!(data));
            finish(args, reply, &[], false)
        }
        "watch" => {
            let src = args
                .pos
                .first()
                .ok_or_else(|| Fail::Usage("watch needs a media file or project".into()))?;
            let out = args
                .get("--out")
                .ok_or_else(|| Fail::Usage("watch needs --out FILE".into()))?;
            let is_project = src.ends_with(".cinecut") || src.ends_with(".json");
            let mut e = engine(args, is_project.then_some(src.as_str()))?;
            require_backend(&e)?;
            let target = if is_project {
                args.get("--target").unwrap_or("timeline").to_string()
            } else {
                import_all(&mut e, &[PathBuf::from(src)], &cancel)?.remove(0)
            };
            let req = WatchReq {
                target,
                mode: args.get("--mode").map(String::from),
                from: time_value(args.get("--from")),
                to: time_value(args.get("--to")),
                n: args
                    .get("--n")
                    .map(|n| {
                        n.parse()
                            .map_err(|_| Fail::Usage("--n must be a number".into()))
                    })
                    .transpose()?,
                size: args
                    .get("--size")
                    .map(|n| {
                        n.parse()
                            .map_err(|_| Fail::Usage("--size must be a number".into()))
                    })
                    .transpose()?,
                times: args
                    .get("--times")
                    .map(|t| t.split(',').map(|x| json!(x.trim())).collect()),
                format: args.get("--format").map(String::from),
            };
            let r = e.watch(&req, &cancel);
            let images = if r.ok {
                write_images(&r, Path::new(out))?
            } else {
                Vec::new()
            };
            finish(args, r, &images, false)
        }
        "eval" => {
            let src = match args.pos.first().map(|s| s.as_str()) {
                None | Some("-") => {
                    let mut s = String::new();
                    std::io::stdin()
                        .read_to_string(&mut s)
                        .map_err(|e| Fail::Error(format!("cannot read stdin: {e}")))?;
                    s
                }
                Some(f) => std::fs::read_to_string(f)
                    .map_err(|e| Fail::Error(format!("cannot read '{f}': {e}")))?,
            };
            let mut e = engine(args, args.get("--project"))?;
            let opts = EvalOpts {
                strict: !args.has("--no-strict"),
                preview: args.get("--preview").is_some(),
                replace: args.has("--replace"),
            };
            let r = e.eval(&src, &opts, &cancel);
            let images = match (args.get("--preview"), r.images.is_empty()) {
                (Some(p), false) => write_images(&r, Path::new(p))?,
                _ => Vec::new(),
            };
            finish(args, r, &images, true)
        }
        "inspect" | "lint" => {
            let path = args
                .pos
                .first()
                .ok_or_else(|| Fail::Usage(format!("{cmd} needs a project file")))?;
            let mut e = engine(args, Some(path))?;
            let q = if cmd == "lint" {
                Some("lint".to_string())
            } else {
                args.pos.get(1).cloned()
            };
            let req = InspectReq {
                q,
                id: args.get("--id").map(String::from),
                tag: args.get("--tag").map(String::from),
                text: args.get("--text").map(String::from),
                topic: args.pos.get(2).cloned(),
                from: time_value(args.get("--from")),
                to: time_value(args.get("--to")),
                verify: args.has("--verify"),
                analyze: args.has("--analyze"),
                limit: args.get("--limit").and_then(|v| v.parse().ok()),
                offset: args.get("--offset").and_then(|v| v.parse().ok()),
            };
            let r = e.inspect(&req, &cancel);
            let has_errors = cmd == "lint" && r.text.lines().any(|l| l.starts_with("ERROR "));
            emit(args, &r, &[]);
            if !r.ok {
                Err(Fail::Error(String::new()))
            } else if has_errors {
                Err(Fail::Invalid(String::new()))
            } else {
                Ok(())
            }
        }
        "preview" | "export" => {
            let path = args
                .pos
                .first()
                .ok_or_else(|| Fail::Usage(format!("{cmd} needs a project file")))?;
            let out = args
                .get("--out")
                .ok_or_else(|| Fail::Usage(format!("{cmd} needs --out FILE")))?;
            let mut e = engine(args, Some(path))?;
            let lower = out.to_ascii_lowercase();
            let kind = if lower.ends_with(".cinecut") || lower.ends_with(".json") {
                "project"
            } else if lower.ends_with(".otio") {
                "otio"
            } else if lower.ends_with(".edl") {
                "edl"
            } else if lower.ends_with(".fcpxml") {
                "fcpxml"
            } else if lower.ends_with(".srt") || lower.ends_with(".vtt") {
                "subtitles"
            } else if cmd == "preview" {
                "preview"
            } else {
                "final"
            };
            if matches!(kind, "final" | "preview") {
                require_backend(&e)?;
            }
            // CLI paths are relative to the working directory (the engine resolves relative
            // paths against the project directory, which is right for scripts and MCP).
            let out_abs = cwd()?.join(out);
            let req = ExportReq {
                kind: Some(kind.into()),
                out: Some(out_abs.to_string_lossy().into_owned()),
                from: time_value(args.get("--from")),
                to: time_value(args.get("--to")),
            };
            let r = e.export(&req, &cancel);
            let invalid = r.text.contains("timeline has errors");
            finish(args, r, &[], invalid)
        }
        "mcp" => {
            let e = engine(args, args.get("--project"))?;
            let opts = cinecut_mcp::Options {
                save_images: args.get("--save-images").map(PathBuf::from),
                log: args.get("--log").map(PathBuf::from),
            };
            let stdin = std::io::BufReader::new(std::io::stdin());
            cinecut_mcp::serve(e, opts, stdin, std::io::stdout().lock())
                .map_err(|e| Fail::Error(format!("mcp: {e}")))
        }
        other => Err(Fail::Usage(format!("unknown command '{other}'"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_names_are_names_a_script_may_assign() {
        let name = |file: &str, taken: &[&str]| {
            let taken: Vec<String> = taken.iter().map(|t| t.to_string()).collect();
            ident_for(Path::new(file), &taken)
        };
        assert_eq!(name("/m/image.png", &[]), "image");
        assert_eq!(name("/m/Draw.MP4", &[]), "draw");
        assert_eq!(name("/m/trim.mp4", &[]), "trim_src");
        assert_eq!(name("/m/true.mov", &[]), "true_src");
        assert_eq!(name("/m/My Clip-1.mp4", &[]), "my_clip_1");
        assert_eq!(name("/m/2024.mp4", &[]), "m_2024");
        assert_eq!(name("/m/talk.mp4", &["talk"]), "talk_2");
        let long = "PXL_20240612_183045123.TS.LS.exported.from.phone.gallery.v2.final";
        let cut = "pxl_20240612_183045123_ts_ls_exported_from_phone_gallery";
        assert_eq!(cut.len(), 56);
        assert_eq!(name(&format!("/m/{long}.mp4"), &[]), cut);
        let second = name(&format!("/m/{long}.mov"), &[cut]);
        assert_eq!(second, format!("{cut}_2"));
        let digits = format!("/m/{}.mp4", "7".repeat(100));
        assert_eq!(name(&digits, &[]), format!("m_{}", "7".repeat(54)));
        for id in [cut.to_string(), second, name(&digits, &[])] {
            assert!(cinecut_lang::is_assignable(&id), "{id}");
        }
    }
}
