#!/usr/bin/env python3
"""Where the time of the usual calls goes (standard library only).

For each call (load, first watch, sheet, preview, final) on footage of 1080p and of 4K, it prints
the time passed and the CPU time of Cinecut and its children, and splits the FFmpeg and FFprobe
runs it started by what they did (decode, encode, join, probe, ...), with what starting those
processes costs. Then, with `--sources N`, it times what reads the caches of many sources: a
project that loads them, lists them and searches notes about them in the library. Every number
is measured on this machine; the load of the machine is printed beside each call, and CPU time
is the steadier number when others work on it.

    benchmarks/profile.py [--bin target/release/cinecut-core] [--work DIR] [--sizes 1080,2160]
                          [--seconds 30] [--sources 1000]

FFmpeg runs are counted by starting `ffmpeg` and `ffprobe` through a small program that notes
when each began and ended and its CPU time from `wait4` (`CINECUT_FFMPEG`, `CINECUT_FFPROBE`):
built with `cc` when there is one, else a Python script. What it costs per run is measured and
printed too. (zsh's `times` was tried first and gave a third too little for a render of seven 4K
inputs.)
"""
import argparse
import os
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

WRAP = """#!{python} -I -S
import os, sys, time
REAL = {real!r}
t0 = time.time()
pid = os.fork()
if pid == 0:
    os.execv(REAL, [REAL] + sys.argv[1:])
_, status, ru = os.wait4(pid, 0)
t1 = time.time()
with open(os.path.join({log!r}, str(os.getpid())), "w") as f:
    f.write("{name} %f %f %f\\n%s" % (t0, t1, ru.ru_utime + ru.ru_stime, "\\x1f".join(sys.argv[1:])))
sys.exit(os.waitstatus_to_exitcode(status))
"""

# The same in C, when a compiler is there: it adds about a millisecond to a run, where Python
# adds tens of milliseconds on a busy machine.
WRAP_C = r"""#include <stdio.h>
#include <stdlib.h>
#include <sys/resource.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <unistd.h>
static double now(void) { struct timeval t; gettimeofday(&t, 0); return t.tv_sec + t.tv_usec / 1e6; }
int main(int argc, char **argv) {
    double t0 = now();
    pid_t pid = fork();
    if (pid == 0) { argv[0] = REAL; execv(REAL, argv); _exit(127); }
    int status = 0; struct rusage ru;
    if (wait4(pid, &status, 0, &ru) < 0) return 127;
    double t1 = now();
    char path[4096]; snprintf(path, sizeof path, "%s/%d", LOG, (int)getpid());
    FILE *f = fopen(path, "w");
    if (f) {
        double cpu = ru.ru_utime.tv_sec + ru.ru_utime.tv_usec / 1e6 + ru.ru_stime.tv_sec + ru.ru_stime.tv_usec / 1e6;
        fprintf(f, "%s %f %f %f\n", NAME, t0, t1, cpu);
        for (int i = 1; i < argc; i++) fprintf(f, i > 1 ? "\x1f%s" : "%s", argv[i]);
        fclose(f);
    }
    if (WIFEXITED(status)) return WEXITSTATUS(status);
    return 128 + WTERMSIG(status);
}
"""

SIZES = {1080: (1920, 1080), 2160: (3840, 2160)}


def load():
    if sys.platform == "darwin":
        return subprocess.run(["sysctl", "-n", "vm.loadavg"], capture_output=True, text=True).stdout.strip("{} \n").split()[0]
    return open("/proc/loadavg").read().split()[0]


def kind(name, args):
    """What an FFmpeg run did, from its arguments."""
    a = args.split("\x1f")
    if name == "ffprobe":
        return "probe"
    if any(x in a for x in ("-version", "-encoders", "-filters", "-hwaccels")):
        return "detect"
    if "color=s=64x64:r=1:d=1" in a:
        return "detect"
    if "concat" in a:
        return "join"
    if "-c:v" in a and "-filter_complex" in a:
        return "render"
    if "-c:v" in a:
        return "encode"
    if "-vn" in a or any(x.startswith("pcm_") or x in ("f32le", "s16le") for x in a):
        return "sound"
    return "decode"


class Runner:
    def __init__(self, binary, work):
        self.binary = binary
        self.work = work
        self.log = os.path.join(work, "runs")
        os.makedirs(self.log, exist_ok=True)
        wraps = {}
        for name in ("ffmpeg", "ffprobe"):
            real = shutil.which(name)
            if not real:
                raise SystemExit(f"{name} not found")
            path = os.path.join(work, f"wrap-{name}")
            cc = shutil.which("cc")
            made = False
            if cc:
                src = path + ".c"
                with open(src, "w") as f:
                    f.write(WRAP_C)
                q = lambda v: '"' + v.replace("\\", "\\\\").replace('"', '\\"') + '"'
                made = subprocess.run([cc, "-O2", "-o", path, src, f"-DREAL={q(real)}", f"-DNAME={q(name)}",
                                       f"-DLOG={q(self.log)}"], capture_output=True).returncode == 0
            if not made:
                with open(path, "w") as f:
                    f.write(WRAP.format(python=sys.executable, real=real, name=name, log=self.log))
                os.chmod(path, 0o755)
            wraps[name] = (real, path)
        self.wraps = wraps
        self.env = dict(os.environ, CINECUT_FFMPEG=wraps["ffmpeg"][1], CINECUT_FFPROBE=wraps["ffprobe"][1],
                        CINECUT_CONFIG="/dev/null")

    def start_costs(self):
        """Time to start FFmpeg and FFprobe for nothing (`-version`), and what the script adds."""
        out = {}
        for name, (real, wrap) in self.wraps.items():
            def best(cmd):
                ts = []
                for _ in range(7):
                    t0 = time.perf_counter()
                    subprocess.run(cmd, capture_output=True, env=self.env)
                    ts.append(time.perf_counter() - t0)
                return statistics.median(ts)
            bare = best([real, "-hide_banner", "-version"])
            wrapped = best([wrap, "-hide_banner", "-version"])
            self.clear()
            out[name] = (bare, wrapped - bare)
        return out

    def clear(self):
        for f in os.listdir(self.log):
            os.remove(os.path.join(self.log, f))

    def runs(self):
        out = []
        for f in os.listdir(self.log):
            # The name, start, end and CPU time; the arguments.
            head, _, args = open(os.path.join(self.log, f)).read().partition("\n")
            parts = head.split()
            if len(parts) < 4:
                continue
            name, t0, t1, cpu = parts[0], float(parts[1]), float(parts[2]), float(parts[3])
            out.append((name, t1 - t0, cpu, kind(name, args.strip())))
        return out

    def call(self, label, args, cwd, count=True):
        """Run a command of the CLI; with `count`, its FFmpeg runs go through the counting script."""
        self.clear()
        before = load()
        cmd = ["/usr/bin/time", "-l" if sys.platform == "darwin" else "-v", self.binary] + args
        env = self.env if count else dict(os.environ, CINECUT_CONFIG="/dev/null")
        t0 = time.perf_counter()
        p = subprocess.run(cmd, cwd=cwd, env=env, capture_output=True, text=True)
        wall = time.perf_counter() - t0
        if p.returncode != 0:
            raise SystemExit(f"{label} failed: {' '.join(args)}\n{p.stdout}\n{p.stderr[-3000:]}")
        if sys.platform == "darwin":
            m = re.search(r"([\d.]+) real\s+([\d.]+) user\s+([\d.]+) sys", p.stderr)
            cpu = float(m.group(2)) + float(m.group(3))
        else:
            u = re.search(r"User time \(seconds\): ([\d.]+)", p.stderr)
            s = re.search(r"System time \(seconds\): ([\d.]+)", p.stderr)
            cpu = float(u.group(1)) + float(s.group(1))
        runs = self.runs()
        child_cpu = sum(r[2] for r in runs)
        by = {}
        for name, w, c, k in runs:
            n, ws, cs = by.get(k, (0, 0.0, 0.0))
            by[k] = (n + 1, ws + w, cs + c)
        return {"label": label, "wall": wall, "cpu": cpu, "own_cpu": max(cpu - child_cpu, 0.0), "runs": len(runs),
                "by": by, "load": before, "stdout": p.stdout}


def make_footage(work, size, seconds):
    """Three sources of `size` (20 s each, 30 fps, with sound), made once into `work`."""
    w, h = SIZES[size]
    d = os.path.join(work, f"media{size}")
    os.makedirs(d, exist_ok=True)
    gens = [
        f"testsrc2=s={w}x{h}:r=30:d=20,noise=alls=2:allf=t",
        f"gradients=s={w}x{h}:r=30:d=20:speed=0.03:n=6",
        f"life=s=480x270:r=30:mold=10:ratio=0.2:death_color=#102030:life_color=#f0c040,scale={w}:{h}:flags=neighbor,noise=alls=2:allf=t",
    ]
    sounds = ["sine=f=330:sample_rate=48000:d=20", "anoisesrc=color=pink:amplitude=0.1:sample_rate=48000:d=20",
              "sine=f=523:sample_rate=48000:d=20"]
    names = []
    for k, (g, s) in enumerate(zip(gens, sounds)):
        name = f"{'abc'[k]}.mp4"
        path = os.path.join(d, name)
        if not os.path.exists(path):
            subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i", g, "-f", "lavfi", "-i", s,
                            "-t", "20", "-c:v", "libx264", "-preset", "veryfast", "-crf", "18", "-pix_fmt", "yuv420p",
                            "-c:a", "aac", "-ac", "2", path + ".tmp.mp4"], check=True)
            os.rename(path + ".tmp.mp4", path)
        names.append(name)
    return d, names


def film_script(size, names, seconds):
    w, h = SIZES[size]
    lines = [f'project("Profile", fps=30, size=({w},{h}))']
    for k, n in enumerate(names):
        lines.append(f'{"abc"[k]} = load("{n}")')
    clips = []
    for i in range(max(1, seconds // 3)):
        start = round((i * 1.7) % 17, 2)
        lines.append(f"s{i} = {'abc'[i % 3]} | trim({start}s, {round(start + 3, 2)}s)")
        clips.append(f"s{i}")
    lines.append(f"timeline({', '.join(clips)})")
    return "\n".join(lines) + "\n"


def row(r):
    parts = []
    for k in ("render", "encode", "join", "decode", "sound", "probe", "detect"):
        if k in r["by"]:
            n, w, c = r["by"][k]
            parts.append(f"{k} {n}× {w:.2f} s ({c:.1f} s CPU)")
    return (f"| {r['label']} | {r['wall']:.2f} s | {r['cpu']:.1f} s | {r['own_cpu']:.2f} s | {r['runs']} | "
            f"{'; '.join(parts)} | {r['load']} |")


def profile_sizes(runner, sizes, seconds):
    print("| call | time | CPU | Cinecut's own CPU | FFmpeg runs | runs by kind: count, time, CPU | load |")
    print("|---|---:|---:|---:|---:|---|---:|")
    for size in sizes:
        d, names = make_footage(runner.work, size, seconds)
        cache = os.path.join(d, ".cinecut-cache")
        shutil.rmtree(cache, ignore_errors=True)
        for f in os.listdir(d):
            if f.startswith("film"):
                p = os.path.join(d, f)
                shutil.rmtree(p) if os.path.isdir(p) else os.remove(p)
        with open(os.path.join(d, "film.cine"), "w") as f:
            f.write(film_script(size, names, seconds))
        tag = f"{size}p"
        calls = [
            (f"{tag} load: eval of 3 sources and {seconds // 3} clips, cold", ["eval", "film.cine", "--project", "film.cinecut"]),
            (f"{tag} first watch: one frame of a source, cold", ["watch", "a.mp4", "--mode", "frames", "--times", "7.5s", "--out", "frame.jpg"]),
            (f"{tag} sheet: 12 frames of a source, cold", ["watch", "b.mp4", "--n", "12", "--out", "sheet.jpg"]),
            (f"{tag} preview of {seconds} s, cold", ["preview", "film.cinecut", "--out", "film-preview.mp4"]),
            (f"{tag} preview again, unchanged", ["preview", "film.cinecut", "--out", "film-preview.mp4"]),
            (f"{tag} final of {seconds} s, cold", ["export", "film.cinecut", "--out", "film-final.mp4"]),
            (f"{tag} final again, unchanged", ["export", "film.cinecut", "--out", "film-final.mp4"]),
            (f"{tag} status of the project (process start, detection)", ["inspect", "film.cinecut", "status"]),
        ]
        for label, args in calls:
            print(row(runner.call(label, args, d)), flush=True)


def profile_sources(runner, n):
    """The caches of `n` sources: projects of up to 500 sources (the limit of a project) that load
    them cold and note one thing in each, `probe` of all of them, then a project of some of them
    that lists them and searches the notes of the library, which reads what every other project
    noted about the same files. FFmpeg runs are not counted here (the counting script would
    double the time of a probe)."""
    d = os.path.join(runner.work, f"sources{n}")
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)
    seed = os.path.join(d, "seed.mp4")
    subprocess.run(["ffmpeg", "-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=160x90:r=30:d=1",
                    "-f", "lavfi", "-i", "sine=f=440:sample_rate=48000:d=1", "-c:v", "libx264", "-preset", "ultrafast",
                    "-c:a", "aac", "-ac", "2", seed], check=True)
    data = open(seed, "rb").read()
    names = []
    for i in range(n):
        name = f"s{i:04}.mp4"
        # A `free` box of its own after the file: another fingerprint, the same media.
        tail = f"source {i:06}".encode()
        with open(os.path.join(d, name), "wb") as f:
            f.write(data + (8 + len(tail)).to_bytes(4, "big") + b"free" + tail)
        names.append(name)
    per = min(n, 500)

    def script(name, picked, notes):
        text = f'project("{name}", fps=30, size=(160,90))\n'
        text += "".join(f'v{i} = load("{names[i]}")\n' for i in picked)
        if notes:
            text += "".join(f'annotate(v{i}, 0s, 0.5s, "note {i:04}", tags=["n{i % 10}"])\n' for i in picked)
        with open(os.path.join(d, f"{name}.cine"), "w") as f:
            f.write(text)

    # Projects that note one thing in each of their sources, together all n; then one that
    # holds half of each and notes nothing itself.
    groups = [list(range(k, min(k + per, n))) for k in range(0, n, per)]
    for g, picked in enumerate(groups):
        script(f"note{g}", picked, True)
    mixed = sorted(set(range(0, n, 2)) | set(range(1, n, 2)))[:per] if len(groups) == 1 else \
        [i for g in groups for i in g[: per // len(groups)]]
    script("search", mixed, False)
    print(f"\n| {n} sources | time | CPU | load |\n|---|---:|---:|---:|")
    calls = [(f"a project of {len(g)} sources that notes one thing in each, cold cache",
              ["eval", f"note{k}.cine", "--project", f"note{k}.cinecut"]) for k, g in enumerate(groups)]
    calls += [(f"`probe` of all {n} (probes kept; learns where each one's sound starts)", ["probe"] + names),
              (f"`probe` of all {n} again", ["probe"] + names)]
    hit = mixed[len(mixed) // 2]
    calls += [
        (f"a project of {len(mixed)} of them (probes kept)", ["eval", "search.cine", "--project", "search.cinecut"]),
        (f"list its {len(mixed)} assets", ["inspect", "search.cinecut", "assets", "--limit", str(len(mixed))]),
        (f"search the notes of the library of its {len(mixed)} sources (one hit)",
         ["inspect", "search.cinecut", "annotations", "--text", f"note {hit:04}"]),
        (f"the same by tag ({len(mixed) // 10} hits)", ["inspect", "search.cinecut", "annotations", "--tag", "n3", "--limit", str(len(mixed))]),
        ("status of that project (process start, detection)", ["inspect", "search.cinecut", "status"]),
    ]
    for label, args in calls:
        r = runner.call(label, args, d, count=False)
        print(f"| {label} | {r['wall']:.2f} s | {r['cpu']:.2f} s | {r['load']} |", flush=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default="target/release/cinecut-core")
    ap.add_argument("--work", help="folder kept between runs (footage is made once); default: a temporary one")
    ap.add_argument("--sizes", default="1080,2160")
    ap.add_argument("--seconds", type=int, default=30)
    ap.add_argument("--sources", type=int, default=1000, help="0 leaves the caches of many sources out")
    a = ap.parse_args()
    binary = os.path.abspath(a.bin)
    tmp = None
    work = a.work
    if not work:
        tmp = tempfile.TemporaryDirectory()
        work = tmp.name
    work = os.path.abspath(work)
    os.makedirs(work, exist_ok=True)
    runner = Runner(binary, work)
    ffv = subprocess.run(["ffmpeg", "-hide_banner", "-version"], capture_output=True, text=True).stdout.splitlines()[0]
    cpu = os.uname().machine
    if sys.platform == "darwin":
        cpu = subprocess.run(["sysctl", "-n", "machdep.cpu.brand_string"], capture_output=True, text=True).stdout.strip()
    print(f"# Where the time goes\nmachine: {cpu}, {os.cpu_count()} logical CPUs; {ffv}; binary {binary}")
    costs = runner.start_costs()
    for name, (bare, extra) in costs.items():
        print(f"starting {name} for nothing (-version): {bare * 1000:.1f} ms; the counting script adds {extra * 1000:.1f} ms per run")
    print()
    sizes = [int(s) for s in a.sizes.split(",") if s]
    profile_sizes(runner, sizes, a.seconds)
    if a.sources:
        profile_sources(runner, a.sources)
    if tmp:
        tmp.cleanup()


if __name__ == "__main__":
    main()
