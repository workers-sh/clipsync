#!/usr/bin/env python3
"""Runs the real desktop daemon against the phone's network code.

Usage: tests/e2e.py [x11|wayland]   (after `cargo build --release` in desktop/)
Needs a JDK, and Xvfb + xclip or sway + wl-clipboard.
"""
import binascii, os, queue, shutil, socket, struct, subprocess, sys, tempfile, threading, time, zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BIN = ROOT / "desktop/target/release/clipsync-desktop"
WAYLAND = sys.argv[1:] == ["wayland"]
TOKEN = "e2e-token-0123456789"
tmp = Path(tempfile.mkdtemp(prefix="clipsync-e2e-"))
env = {**os.environ, "HOME": str(tmp), "XDG_CONFIG_HOME": str(tmp / "cfg")}
for name in ("DISPLAY", "WAYLAND_DISPLAY", "CLIPSYNC_TOKEN"):
    env.pop(name, None)
procs = []


def spawn(*cmd, **kw):
    p = subprocess.Popen([str(c) for c in cmd], env=env, **kw)
    procs.append(p)
    return p


def start_display():
    if WAYLAND:
        run_dir = tmp / "run"
        run_dir.mkdir(mode=0o700)
        env.update(XDG_RUNTIME_DIR=str(run_dir), WLR_BACKENDS="headless",
                   WLR_LIBINPUT_NO_DEVICES="1", WLR_RENDERER="pixman")
        (tmp / "sway").write_text("xwayland disable\n")
        spawn("sway", "-c", tmp / "sway", stderr=subprocess.DEVNULL)
        for _ in range(50):
            socks = [p.name for p in run_dir.glob("wayland-*") if not p.name.endswith(".lock")]
            if socks:
                env["WAYLAND_DISPLAY"] = socks[0]
                return
            time.sleep(0.1)
        raise SystemExit("sway did not start")
    env["DISPLAY"] = ":87"
    spawn("Xvfb", ":87", stderr=subprocess.DEVNULL)
    time.sleep(1)


def copy(data, mime=None):
    """Copies like an application would."""
    if WAYLAND:
        cmd = ["wl-copy"] + (["-t", mime] if mime else [])
    else:
        cmd = ["xclip", "-selection", "clipboard"] + (["-t", mime] if mime else [])
    p = spawn(*cmd, stdin=subprocess.PIPE, stdout=subprocess.DEVNULL)
    p.stdin.write(data)
    p.stdin.close()
    time.sleep(0.6)


def paste():
    cmd = ["wl-paste", "-n"] if WAYLAND else ["xclip", "-o", "-selection", "clipboard"]
    return subprocess.run(cmd, env=env, capture_output=True, timeout=5).stdout


def daemon():
    log = open(tmp / "daemon.log", "ab")
    p = spawn(BIN, "--token", TOKEN, "--id", "pc", "--no-tray", stderr=log)
    time.sleep(1)
    assert p.poll() is None, (tmp / "daemon.log").read_text()
    return p


class Phone:
    def __init__(self, token=TOKEN):
        self.p = spawn("java", "-cp", tmp / "cls", "E2E", token, "pc",
                       stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        self.q = queue.Queue()
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self):
        for line in self.p.stdout:
            self.q.put(line.decode().strip())

    def send(self, line):
        self.p.stdin.write(line.encode() + b"\n")
        self.p.stdin.flush()

    def expect(self, prefix, timeout=8):
        end = time.time() + timeout
        while time.time() < end:
            try:
                line = self.q.get(timeout=max(0.01, end - time.time()))
            except queue.Empty:
                break
            if line.startswith(prefix):
                return line
        raise AssertionError(f"no event '{prefix}'")

    def expect_no_clip(self, seconds=1.5):
        end = time.time() + seconds
        while time.time() < end:
            try:
                line = self.q.get(timeout=max(0.01, end - time.time()))
            except queue.Empty:
                return
            assert not line.startswith("clip"), line


def cpu_percent(p, seconds=3):
    def ticks():
        f = open(f"/proc/{p.pid}/stat").read().rsplit(")", 1)[1].split()
        return int(f[11]) + int(f[12])
    a = ticks()
    time.sleep(seconds)
    return (ticks() - a) * 100 / os.sysconf("SC_CLK_TCK") / seconds


def rss_mb(p):
    return next(int(l.split()[1]) for l in open(f"/proc/{p.pid}/status") if l.startswith("VmRSS")) // 1024


def png(w, h):
    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", binascii.crc32(tag + data))
    rows = (b"\0" + bytes([9, 99, 200, 255]) * w) * h
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows, 1)) + chunk(b"IEND", b""))


def step(name):
    print("-", name, flush=True)


def main():
    subprocess.run(["javac", "-d", tmp / "cls", ROOT / "ClipProto.java", ROOT / "ClipPeer.java",
                    ROOT / "tests/E2E.java", "-Xlint:-deprecation"], check=True)
    start_display()

    step("old default token is refused")
    r = subprocess.run([BIN, "--token", "clipsync-local-secret"], env=env, capture_output=True, timeout=10)
    assert r.returncode == 1 and b"bad token" in r.stderr, r

    copy(b"old clipboard")
    pc = daemon()

    step("wrong token: not discovered, not connected, and reported as such")
    wrong = Phone("another-token-9876543210")
    wrong.expect("discovery none")
    wrong.expect("status false true")
    wrong.p.kill()

    step("text both ways, stale clipboard skipped")
    phone = Phone()
    phone.expect("discovery pc")
    phone.expect("status true")
    phone.expect_no_clip(1)
    copy("с компьютера".encode())
    phone.expect("clip text с компьютера")
    phone.send("text с телефона")
    phone.expect("sent clip.txt")
    time.sleep(0.5)
    assert paste().decode() == "с телефона"
    phone.expect_no_clip()

    step("daemon restart does not stop computer -> phone")
    copy(b"one")
    phone.expect("clip text one")
    pc.kill()
    pc.wait()
    phone.expect("status false")
    phone.send("text while offline")
    pc = daemon()
    phone.expect("sent clip.txt", 20)
    time.sleep(0.5)
    assert paste() == b"while offline"
    copy(b"after restart")
    phone.expect("clip text after restart", 15)

    step("images in formats we cannot decode are saved as files")
    heic = tmp / "photo.heic"
    heic.write_bytes(b"\0\0\0\x18ftypheic" + b"x" * 100)
    phone.send(f"file {heic} image image/heic")
    phone.expect("sent photo.heic")
    time.sleep(0.5)
    saved = tmp / "Downloads/ClipSync/photo.heic"
    assert saved.read_bytes() == heic.read_bytes()
    phone.expect_no_clip()

    step("images both ways, without echo")
    shot = tmp / "shot.png"
    shot.write_bytes(png(300, 200))
    phone.send(f"file {shot} image image/png")
    phone.expect("sent shot.png")
    phone.expect_no_clip(5)
    copy(png(3840, 2160), "image/png")
    phone.expect("clip image Screenshot_")
    load = cpu_percent(pc)
    print(f"  CPU with a 4K image in the clipboard: {load:.1f}%")
    assert load < 3

    step("one file is sent, several are not")
    a, b = tmp / "a.bin", tmp / "b.bin"
    a.write_bytes(b"A")
    b.write_bytes(b"B")
    copy(f"file://{a}\r\n".encode(), "text/uri-list")
    phone.expect("clip file a.bin")
    copy(f"file://{a}\r\nfile://{b}\r\n".encode(), "text/uri-list")
    phone.expect_no_clip()

    step("a clip copied during a pause arrives after resume")
    phone.send("pause")
    copy(b"during pause")
    phone.expect_no_clip()
    phone.send("resume")
    phone.expect("clip text during pause")

    step("strangers can neither fill memory nor learn the token")
    before = rss_mb(pc)
    s = socket.create_connection(("127.0.0.1", 45891))
    try:
        for _ in range(100):
            s.sendall(b"A" * 1024 * 1024)
    except OSError:
        pass
    s.close()
    assert rss_mb(pc) - before < 20, (before, rss_mb(pc))
    s = socket.create_connection(("127.0.0.1", 45891))
    s.sendall(b"POST /v2/hello HTTP/1.1\r\nContent-Length: 3\r\n\r\nabc")
    reply = b"".join(iter(lambda: s.recv(4096), b""))  # may come in pieces
    assert reply.startswith(b"HTTP/1.1 403 "), reply
    assert pc.poll() is None
    config = tmp / "cfg/clipsync/config"
    assert config.stat().st_mode & 0o777 == 0o600
    print("OK")


try:
    main()
except BaseException:
    log = tmp / "daemon.log"
    print(log.read_text() if log.exists() else "", file=sys.stderr)
    raise
finally:
    for p in procs:
        p.kill()
    shutil.rmtree(tmp, ignore_errors=True)
