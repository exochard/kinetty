"""Count the frames kinetty shows: play a clip whose frames carry their number and read it in every picture.

The program at the other end is a small stand-in for kitty. It takes pictures from shared
memory, copies them as kitty does and leaves out what kitty does afterwards.
"""
import argparse
import base64
import fcntl
import mmap
import os
from pathlib import Path
import pty
import re
import select
import statistics
import struct
import subprocess
import tempfile
import termios
import time

BITS = 16
CELL = 10, 20
QUERY = re.compile(rb"\x1b_Gi=(\d+),[^;\x1b]*a=q[^;\x1b]*;[^\x1b]*\x1b\\")
PICTURE = re.compile(rb"\x1b_G(a=T,[^;\x1b]*t=s[^;\x1b]*);([^\x1b]*)\x1b\\")


def clip(folder, width, height, fps, seconds):
    """A moving test picture with its number in black and white blocks across the middle.

    The first is number 1, because an empty picture reads as 0.
    """
    file = folder / f"{width}x{height}-{fps}fps-{fps * seconds}.mkv"
    if file.exists():
        return file
    folder.mkdir(parents=True, exist_ok=True)
    part = file.with_suffix(".part.mkv")
    bar = width // 2, height // 27 // 2 * 2
    filters = (
        f"[1:v]scale={bar[0]}:{bar[1]}:flags=neighbor[number];"
        f"[0:v][number]overlay={(width - bar[0]) // 2}:{(height - bar[1]) // 2}:shortest=1,format=yuv420p"
    )
    command = ["ffmpeg", "-v", "error", "-y"]
    command += ["-f", "lavfi", "-i", f"testsrc2=size={width}x{height}:rate={fps}"]
    command += ["-f", "rawvideo", "-pix_fmt", "gray", "-s", f"{BITS}x1", "-r", str(fps), "-i", "-"]
    command += ["-filter_complex", filters, "-frames:v", str(fps * seconds)]
    command += ["-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-g", str(fps * 2), str(part)]
    numbers = b"".join(
        bytes(255 * (n >> bit & 1) for bit in reversed(range(BITS))) for n in range(1, fps * seconds + 1)
    )
    subprocess.run(command, input=numbers, check=True)
    part.rename(file)
    return file


def number(pixels, width, height, depth):
    row = height // 2 * width
    value = 0
    for block in range(BITS):
        x = width // 4 + int((block + 0.5) * width / 2 / BITS)
        value = value << 1 | (pixels[(row + x) * depth] > 127)
    return value


def busy():
    """Processor time spent and available on the whole machine, in clock ticks."""
    ticks = [int(t) for t in Path("/proc/stat").read_text().split("\n", 1)[0].split()[1:9]]
    return sum(ticks) - ticks[3] - ticks[4], sum(ticks)


def memory(pid):
    """Proportional set size in MB: shared pages count once among those who share them."""
    try:
        rollup = Path(f"/proc/{pid}/smaps_rollup").read_text()
    except OSError:
        return 0
    return int(re.search(r"^Pss:\s+(\d+)", rollup, re.M)[1]) // 1024


def play(binary, film, size, controls):
    """Play `film` once. Returns when each number was first seen and what it cost."""
    width, height = size
    with tempfile.TemporaryDirectory() as home:
        env = {k: v for k, v in os.environ.items() if not k.startswith(("SSH_", "TMUX", "ZELLIJ", "KINETTY_"))}
        env.pop("STY", None)
        env |= {"XDG_CONFIG_HOME": home, "XDG_STATE_HOME": home, "TERM": "xterm-kitty"}
        command = [binary, "--no-history", "--set", 'engine.options.ao="null"', "--set", f'ui.controls="{controls}"']
        ours, theirs = pty.openpty()
        fcntl.ioctl(theirs, termios.TIOCSWINSZ, struct.pack("HHHH", height // CELL[1], width // CELL[0], *size))

        def attach():
            os.setsid()
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)

        before, start = busy(), time.monotonic()
        player = subprocess.Popen([*command, film], env=env, stdin=theirs, stdout=theirs, preexec_fn=attach)
        os.close(theirs)
        seen, pictures, peak, weighed, pending = {}, 0, 0, 0.0, b""
        while True:
            now = time.monotonic() - start
            if now >= weighed + 0.5:
                weighed, peak = now, max(peak, memory(player.pid))
            if not select.select([ours], [], [], 0.1)[0]:
                continue
            try:
                pending += os.read(ours, 1 << 20)
            except OSError:
                break
            now = time.monotonic() - start
            # What was answered or counted is cut off below, so nothing is twice.
            done = 0
            for query in QUERY.finditer(pending):
                os.write(ours, b"\x1b_Gi=" + query[1] + b";OK\x1b\\")
                done = query.end()
            if (asked := pending.find(b"\x1b[c")) >= 0:
                os.write(ours, b"\x1b[?62;4c")
                done = max(done, asked + 3)
            for picture in PICTURE.finditer(pending):
                done = max(done, picture.end())
                head = dict(pair.split(b"=", 1) for pair in picture[1].split(b","))
                wide, high, depth = int(head[b"s"]), int(head[b"v"]), int(head[b"f"]) // 8
                shared = "/dev/shm" + base64.b64decode(picture[2]).decode()
                with open(shared, "rb") as file, mmap.mmap(file.fileno(), 0, prot=mmap.PROT_READ) as pixels:
                    copy = pixels[:]
                os.unlink(shared)
                pictures += 1
                if shown := number(copy, wide, high, depth):
                    seen.setdefault(shown, now)
            pending = pending[max(done, len(pending) - 4096) :]
        _, status, used = os.wait4(player.pid, 0)
        player.returncode = os.waitstatus_to_exitcode(status)
        os.close(ours)
        took, after = time.monotonic() - start, busy()
    if player.returncode or len(seen) < 2:
        raise SystemExit(f"{binary} ended with {player.returncode} after {len(seen)} frames")
    own = used.ru_utime + used.ru_stime
    ticks = os.sysconf("SC_CLK_TCK")
    return {
        "seen": seen,
        "pictures": pictures,
        "processor": 100 * own / took,
        "memory": peak,
        "machine": 100 * (after[0] - before[0] - own * ticks) / (after[1] - before[1]),
    }


def quantile(values, part):
    return sorted(values)[min(len(values) - 1, int(len(values) * part))]


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("binary", type=Path, nargs="+", help="one or more builds to compare")
    parser.add_argument("--clip", default="1920x1080", help="size of the film")
    parser.add_argument("--window", default="2560x1440", help="size of the terminal in pixels")
    parser.add_argument("--fps", type=int, default=60)
    parser.add_argument("--seconds", type=int, default=6)
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--controls", choices=["hidden", "always"], default="hidden", help="whether they stand on the film")
    given = parser.parse_args()
    wide, high = map(int, given.clip.split("x"))
    window = tuple(map(int, given.window.split("x")))
    film = clip(Path(__file__).parent.parent / "target" / "bench", wide, high, given.fps, given.seconds)
    total = given.fps * given.seconds
    print(f"{given.clip} at {given.fps} fps in a {given.window} window, {total} frames")
    print(f"{'build':<24}{'shown':>7}{'sent':>6}{'first':>8}{'gap p95':>9}{'longest':>9}{'off beat':>10}{'cpu':>6}{'memory':>8}{'others':>8}")
    # Builds take turns, so that a busy minute does not fall on one of them alone.
    for _ in range(given.runs):
        for binary in given.binary:
            run = play(binary.resolve(), film, window, given.controls)
            seen = run["seen"]
            order = sorted(seen)
            gaps = [1000 * (seen[b] - seen[a]) for a, b in zip(order, order[1:])]
            beat = [1000 * (seen[n] - n / given.fps) for n in order]
            middle = statistics.median(beat)
            print(
                f"{binary.name[-23:]:<24}{len(seen):>7}{run['pictures']:>6}{1000 * seen[order[0]]:>5.0f} ms"
                f"{quantile(gaps, 0.95):>6.1f} ms{max(gaps):>6.1f} ms{quantile([abs(b - middle) for b in beat], 0.95):>7.1f} ms"
                f"{run['processor']:>4.0f} %{run['memory']:>5} MB{run['machine']:>6.0f} %"
            )


if __name__ == "__main__":
    main()
