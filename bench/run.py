#!/usr/bin/env python3
"""Compares spacejunk (this checkout) with its latest release and other tools
on generated files, and prints the tables as Markdown. Linux only.

Made for bench/Dockerfile. It also runs outside it, with the tools on PATH
(`spacejunk`, `spacejunk-release`...); the missing ones are left out. Deleting
is only ever measured on copies this script makes for it.
"""

import argparse
import os
import random
import re
import shutil
import statistics
import subprocess
import tempfile
import time

WIDTH, HEIGHT = 140, 30
TIMEOUT = 600
MIB = 1 << 20


def make_data(root, files):
    """The same tree on every run: nested folders of small files, a few large
    ones (some of them copies, for `u`), junk folders and names with "config"."""
    random.seed(1)
    block = random.randbytes(64 * 1024)
    copies = random.randbytes(2 * MIB)
    for n in range(max(1, files // 100)):
        folder = f"{root}/p{n % 20}/m{n % 7}/d{n}"
        if n % 25 == 0:
            folder = f"{root}/p{n % 20}/app{n}/node_modules/dep{n}"
            app = os.path.dirname(os.path.dirname(folder))
            os.makedirs(folder)
            for marker in ("package.json", "package-lock.json"):
                open(f"{app}/{marker}", "w").close()
        os.makedirs(folder, exist_ok=True)
        for f in range(99):
            name = "config.json" if f == 0 and n % 10 == 0 else f"file{f}.dat"
            with open(f"{folder}/{name}", "wb") as out:
                out.write(block[: random.choice((0, 100, 3000, 12000))])
        with open(f"{folder}/big{n}.bin", "wb") as out:
            if n % 50 == 0:
                out.write(copies)
            elif n % 50 == 1:
                out.write(n.to_bytes(8, "little") + copies[8:])
            else:
                out.write(block)


def make_victim(root, files):
    shutil.rmtree(root, ignore_errors=True)
    for n in range(max(1, files // 100)):
        folder = f"{root}/victim/d{n // 100}/e{n}"
        os.makedirs(folder)
        for f in range(100):
            open(f"{folder}/{f}", "w").close()
    os.sync()


class Tui:
    """A program in its own tmux server, so that runs cannot disturb each other."""

    count = 0

    def __init__(self, command):
        Tui.count += 1
        self.socket = f"bench-{os.getpid()}-{Tui.count}"
        self.started = time.perf_counter()
        self.tmux("new-session", "-d", "-s", "b", "-x", str(WIDTH), "-y", str(HEIGHT),
                  "exec " + command, ";", "set-option", "remain-on-exit", "on")
        self.pid = int(self.tmux("list-panes", "-t", "b", "-F", "#{pane_pid}"))

    def tmux(self, *args):
        return subprocess.run(["tmux", "-L", self.socket, *args],
                              capture_output=True, text=True).stdout

    def screen(self):
        return self.tmux("capture-pane", "-t", "b", "-p")

    def wait(self, done, since):
        """Milliseconds from `since` until `done` accepts the screen."""
        while not done(self.screen()):
            if time.perf_counter() - since > TIMEOUT:
                raise SystemExit(f"timed out:\n{self.screen()}")
            time.sleep(0.003)
        return (time.perf_counter() - since) * 1000

    def send(self, *keys):
        sent = time.perf_counter()
        self.tmux("send-keys", "-t", "b", *keys)
        return sent

    def peak_mib(self):
        with open(f"/proc/{self.pid}/status") as status:
            return int(re.search(r"VmHWM:\s+(\d+)", status.read())[1]) / 1024

    def close(self):
        self.tmux("kill-server")


def spacejunk_ready(screen):
    return " dirs " in screen and "scanning" not in screen


def total_shown(screen):
    return "Total disk usage" in screen


def dua_ready(screen):
    return re.search(r"entries in \d", screen) is not None


def tools(data):
    """(name, scan-and-exit command, interface command, its ready test)."""
    q = f"'{data}'"
    return [
        ("spacejunk (this checkout)", ["spacejunk", "--scan", data, "0"], f"spacejunk {q}", spacejunk_ready),
        ("spacejunk (release)", ["spacejunk-release", "--scan", data, "0"], f"spacejunk-release {q}", spacejunk_ready),
        ("spacejunk --slim (this checkout)", ["spacejunk", "--scan", data, "0", "--slim"], f"spacejunk --slim {q}", spacejunk_ready),
        ("spacejunk --slim (release)", ["spacejunk-release", "--scan", data, "0", "--slim"], f"spacejunk-release --slim {q}", spacejunk_ready),
        ("ncdu", None, f"ncdu -t {2 * os.cpu_count()} -x {q}", total_shown),
        ("gdu", None, f"gdu -x {q}", total_shown),
        ("dua", ["dua", "-x", "aggregate", data], f"dua -x i {q}", dua_ready),
        ("diskus", ["diskus", data], None, None),
        ("dust", ["dust", "-x", "-P", data], None, None),
        ("du", ["du", "-s", "-x", data], None, None),
    ]


def timed(command):
    """Wall time in ms and peak memory in MiB, through GNU time."""
    with tempfile.NamedTemporaryFile("r") as report:
        start = time.perf_counter()
        subprocess.run(["/usr/bin/time", "-o", report.name, "-f", "%M", *command],
                       check=True, stdout=subprocess.DEVNULL)
        elapsed = (time.perf_counter() - start) * 1000
        return elapsed, int(report.read()) / 1024


def interface(command, ready):
    tui = Tui(command)
    elapsed = tui.wait(ready, tui.started)
    peak = tui.peak_mib()
    tui.close()
    return elapsed, peak


def features(binary, data, slim):
    """Search and largest files, and `u` where there is one: ms from the key."""
    tui = Tui(f"{binary} {'--slim ' if slim else ''}'{data}'")
    tui.wait(spacejunk_ready, tui.started)
    result = {}
    tui.send("/confi")
    time.sleep(0.5)
    sent = tui.send("g")
    if slim:
        time.sleep(0.3)
        sent = tui.send("Enter")
    result["search /"] = tui.wait(
        lambda s: 'Search "config":' in s and "config.json" in s, sent)
    tui.send("Escape")
    time.sleep(0.3)
    result["largest files f"] = tui.wait(lambda s: "Largest files" in s, tui.send("f"))
    tui.send("Escape")
    time.sleep(0.3)
    if binary == "spacejunk":  # an older release may not have `u`
        result["duplicates u"] = tui.wait(
            lambda s: "Duplicate files" in s and "Comparing" not in s, tui.send("u"))
    result["peak MiB"] = tui.peak_mib()
    tui.close()
    return result


def delete_with_spacejunk(root, files):
    make_victim(root, files)
    tui = Tui(f"spacejunk '{root}'")
    tui.wait(spacejunk_ready, tui.started)
    tui.send("j", "D")
    tui.wait(lambda s: "PERMANENTLY" in s, time.perf_counter())
    sent = tui.send("y")
    elapsed = tui.wait(lambda _: not os.path.exists(f"{root}/victim"), sent)
    tui.close()
    return elapsed


def delete_with_rm(root, files):
    make_victim(root, files)
    start = time.perf_counter()
    subprocess.run(["rm", "-rf", "--", f"{root}/victim"], check=True)
    return (time.perf_counter() - start) * 1000


def median(values):
    return statistics.median(values)


def table(title, header, rows):
    print(f"\n### {title}\n")
    print("| " + " | ".join(header) + " |")
    print("|" + "---|" * len(header))
    for row in rows:
        print("| " + " | ".join(row) + " |")


def alternate(runs, items, measure):
    """Every item once per round, so that drift hits all of them alike."""
    results = {name: [] for name, _ in items}
    for name, item in items:
        measure(item)  # warm up
    for _ in range(runs):
        for name, item in items:
            results[name].append(measure(item))
    return results


def compare(title, items, runs, measure):
    results = alternate(runs, items, measure)
    rows = []
    for name, values in results.items():
        times, peaks = zip(*values)
        rows.append([name, f"{median(times):.0f} ms", f"{min(times):.0f}-{max(times):.0f}",
                     f"{median(peaks):.0f} MiB"])
    table(title, ["Tool", "Time (median)", "Range", "Peak memory"], rows)


def feature_table(data, runs):
    cases = [(f"{name}{' --slim' if slim else ''}", (binary, slim))
             for slim in (False, True)
             for name, binary in (("this checkout", "spacejunk"), ("release", "spacejunk-release"))
             if shutil.which(binary)]
    results = alternate(runs, cases, lambda case: features(case[0], data, case[1]))
    keys = ["search /", "largest files f", "duplicates u", "peak MiB"]
    rows = []
    for name, values in results.items():
        cells = [f"{median(v[k] for v in values):.0f}" if k in values[0] else "-" for k in keys]
        rows.append([name, *cells])
    table("spacejunk: after the scan (ms from the key)", ["Version", *keys], rows)


def delete_table(files, runs):
    with tempfile.TemporaryDirectory(prefix="spacejunk-delete-") as root:
        cases = [("spacejunk D", delete_with_spacejunk), ("rm -rf", delete_with_rm)]
        results = alternate(runs, cases, lambda delete: delete(f"{root}/copy", files))
        table(f"Permanent delete of {files} files", ["How", "Time (median)", "Range"],
              [[name, f"{median(v):.0f} ms", f"{min(v):.0f}-{max(v):.0f}"]
               for name, v in results.items()])


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--files", type=int, default=200_000, help="files to generate")
    parser.add_argument("--runs", type=int, default=10, help="runs of each measure")
    parser.add_argument("--data", help="scan this folder instead of generating one")
    args = parser.parse_args()

    with tempfile.TemporaryDirectory(prefix="spacejunk-bench-") as temp:
        data = args.data or f"{temp}/data"
        if not args.data:
            make_data(data, args.files)
            os.sync()
        present = [t for t in tools(data) if shutil.which((t[1] or t[2].split())[0])]
        missing = sorted({t[0] for t in tools(data)} - {t[0] for t in present})
        release = "unknown"
        if os.path.exists("/release-ref"):
            with open("/release-ref") as ref:
                release = ref.read().strip()
        print(f"Data: {args.data or f'{args.files} generated files'}. "
              f"Release: {release}. {os.cpu_count()} CPUs, {args.runs} runs, warm cache.")
        if missing:
            print(f"Not installed, left out: {', '.join(missing)}.")
        compare("Scan and exit", [(t[0], t[1]) for t in present if t[1]], args.runs, timed)
        compare("Interface: time until the tree is ready",
                [(t[0], (t[2], t[3])) for t in present if t[2]], args.runs,
                lambda case: interface(*case))
        if shutil.which("spacejunk"):
            feature_table(data, args.runs)
            delete_table(args.files // 2, args.runs)


if __name__ == "__main__":
    main()
