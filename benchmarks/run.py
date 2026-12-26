#!/usr/bin/env python3
"""Measure Cinecut on the synthetic demo media (standard library only).

Every number printed is measured on the current machine; nothing is estimated. Peak memory
comes from getrusage via /usr/bin/time and is the maximum over the `cinecut-core` process and the
FFmpeg/FFprobe children it waited for, so it is dominated by FFmpeg during decode/encode.

    scripts/make_demo_media.sh            # once
    benchmarks/run.py [--bin target/release/cinecut-core] [--media demo/media]
"""
import argparse
import json
import os
import platform
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time


def timed(cmd, cwd, env=None):
    """Run cmd under /usr/bin/time and return (seconds, peak_rss_bytes, stdout)."""
    if sys.platform == "darwin":
        wrapped = ["/usr/bin/time", "-l"] + cmd
    else:
        wrapped = ["/usr/bin/time", "-v"] + cmd
    t0 = time.perf_counter()
    p = subprocess.run(wrapped, cwd=cwd, env=env, capture_output=True, text=True)
    dt = time.perf_counter() - t0
    if p.returncode != 0:
        raise SystemExit(f"command failed: {' '.join(cmd)}\n{p.stdout}\n{p.stderr}")
    rss = None
    m = re.search(r"(\d+)\s+maximum resident set size", p.stderr)
    if m:
        rss = int(m.group(1))  # bytes on macOS
    m = re.search(r"Maximum resident set size \(kbytes\): (\d+)", p.stderr)
    if m:
        rss = int(m.group(1)) * 1024
    return dt, rss, p.stdout


def mb(b):
    return "n/a" if b is None else f"{b / 1e6:.1f} MB"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default="target/release/cinecut-core")
    ap.add_argument("--media", default="demo/media")
    ap.add_argument("--runs", type=int, default=3)
    a = ap.parse_args()
    binary = os.path.abspath(a.bin)
    media = os.path.abspath(a.media)
    files = sorted(f for f in os.listdir(media) if f.endswith((".mp4", ".mov")))
    if not files:
        raise SystemExit("no demo media; run scripts/make_demo_media.sh first")

    ffv = subprocess.run(["ffmpeg", "-hide_banner", "-version"], capture_output=True, text=True).stdout.splitlines()[0]
    cpu = platform.processor() or platform.machine()
    if sys.platform == "darwin":
        cpu = subprocess.run(["sysctl", "-n", "machdep.cpu.brand_string"], capture_output=True, text=True).stdout.strip() or cpu
    print(f"# Cinecut benchmark\nmachine: {cpu}, {os.cpu_count()} logical CPUs, {platform.system()} {platform.release()}")
    print(f"backend: {ffv}\nbinary: {binary} ({os.path.getsize(binary) / 1e6:.2f} MB)\nmedia: {', '.join(files)}\n")

    results = {}
    with tempfile.TemporaryDirectory() as work:
        for f in files:
            shutil.copy(os.path.join(media, f), work)
        cache = os.path.join(work, ".cache")
        env = dict(os.environ, CINECUT_CACHE=cache)
        base = [binary]

        # 1. Probe (cold cache each run).
        samples = []
        for _ in range(a.runs):
            shutil.rmtree(cache, ignore_errors=True)
            dt, rss, _ = timed(base + ["probe"] + files, work, env)
            samples.append((dt, rss))
        results["probe_4_files_cold_s"] = statistics.median(s[0] for s in samples)
        results["probe_peak_rss"] = max(s[1] or 0 for s in samples)

        # 2. Full structural + audio analysis (cold), then cached.
        shutil.rmtree(cache, ignore_errors=True)
        dt, rss, out = timed(base + ["scan", "--json"] + files, work, env)
        frames = sum(d["video_analysis"]["frames"] for d in json.loads(out)["data"] if "video_analysis" in d)
        results["scan_cold_s"] = dt
        results["scan_frames"] = frames
        results["scan_peak_rss"] = rss
        dt2, _, _ = timed(base + ["scan"] + files, work, env)
        results["scan_cached_s"] = dt2

        # 3. Contact sheet of 12 frames (cold frame cache, then warm).
        sheet = os.path.join(work, "sheet.jpg")
        shutil.rmtree(os.path.join(cache, "v1", "media"), ignore_errors=True)
        dt, rss, _ = timed(base + ["watch", files[0], "--n", "12", "--out", sheet], work, env)
        results["sheet12_cold_s"] = dt
        results["sheet12_peak_rss"] = rss
        results["sheet12_bytes"] = os.path.getsize(sheet)
        dt, _, _ = timed(base + ["watch", files[0], "--n", "12", "--out", sheet], work, env)
        results["sheet12_warm_s"] = dt

        # 3b. 48-frame sheet of a 60 s 1080p H.264 file with long GOPs (250 frames), cold:
        # dense picks are decoded in one sequential pass instead of one seek each.
        long_file = os.path.join(work, "long1080.mp4")
        subprocess.run(["ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
                        "testsrc2=s=1920x1080:r=30:d=60", "-c:v", "libx264", "-preset", "veryfast",
                        "-g", "250", "-pix_fmt", "yuv420p", long_file], check=True)
        samples = []
        for _ in range(a.runs):
            shutil.rmtree(os.path.join(cache, "v1", "media"), ignore_errors=True)
            dt, _, _ = timed(base + ["watch", "long1080.mp4", "--n", "48", "--out", sheet], work, env)
            samples.append(dt)
        results["sheet48_long_cold_s"] = statistics.median(samples)

        # 4. Edit: eval a 4-clip timeline into a project.
        script = os.path.join(work, "edit.cine")
        with open(script, "w") as fh:
            fh.write(
                'project("Bench", fps=30, size=(1280,720))\n'
                'alpha = load("alpha.mp4")\nbravo = load("bravo.mp4")\ncharlie = load("charlie.mp4")\n'
                "open = alpha | trim(3.6s, 7.6s) | fade_in(0.5s)\ncalm = bravo | trim(10.7s, 13.7s) | volume(12db)\n"
                "texture = charlie | trim(1s, 3.5s) | volume(-10db)\nclose = alpha | trim(16.5s, 20s) | fade_out(1s)\n"
                "timeline(open, calm, texture, close)\n"
            )
        evals = []
        for i in range(a.runs):
            proj = os.path.join(work, f"p{i}.cinecut")
            dt, rss, _ = timed(base + ["eval", script, "--project", proj], work, env)
            evals.append(dt)
        results["eval_4clip_s"] = statistics.median(evals)

        # 5. Preview and final render of the 13 s timeline (verified by the engine).
        proj = os.path.join(work, "p0.cinecut")
        prev = []
        for i in range(a.runs):
            dt, rss, out = timed(base + ["preview", proj, "--out", f"prev{i}.mp4"], work, env)
            prev.append(dt)
        results["preview_13s_s"] = statistics.median(prev)
        results["preview_peak_rss"] = rss
        fin = []
        for i in range(a.runs):
            dt, rss, out = timed(base + ["export", proj, "--out", f"final{i}.mp4", "--json"], work, env)
            fin.append(dt)
        results["final_13s_720p_s"] = statistics.median(fin)
        results["final_peak_rss"] = rss

    duration = 13.0
    print("| measurement | result |\n|---|---:|")
    print(f"| probe 4 files (cold cache, median of {a.runs}) | {results['probe_4_files_cold_s'] * 1000:.0f} ms |")
    print(f"| scan: decode + analyze {results['scan_frames']} frames + audio (cold) | {results['scan_cold_s']:.2f} s ({results['scan_frames'] / results['scan_cold_s']:.0f} frames/s) |")
    print(f"| scan again (analysis cached) | {results['scan_cached_s'] * 1000:.0f} ms |")
    print(f"| 48-frame sheet of a 60 s 1080p H.264 file (GOP 250), cold | {results['sheet48_long_cold_s']:.2f} s |")
    print(f"| 12-frame contact sheet, cold / warm frame cache | {results['sheet12_cold_s'] * 1000:.0f} ms / {results['sheet12_warm_s'] * 1000:.0f} ms ({results['sheet12_bytes'] / 1e3:.0f} KB JPEG) |")
    print(f"| eval 4-clip timeline script (process start to saved project) | {results['eval_4clip_s'] * 1000:.0f} ms |")
    print(f"| preview render, 13 s timeline at 640x360 (incl. verification) | {results['preview_13s_s']:.2f} s ({duration / results['preview_13s_s']:.1f}x realtime) |")
    print(f"| final render, 13 s at 1280x720 libx264 crf 18 (incl. verification) | {results['final_13s_720p_s']:.2f} s ({duration / results['final_13s_720p_s']:.1f}x realtime) |")
    print(f"| peak RSS, max over cinecut-core + FFmpeg children: probe / scan / sheet / preview / final | {mb(results['probe_peak_rss'])} / {mb(results['scan_peak_rss'])} / {mb(results['sheet12_peak_rss'])} / {mb(results['preview_peak_rss'])} / {mb(results['final_peak_rss'])} |")


if __name__ == "__main__":
    main()
