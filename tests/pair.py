#!/usr/bin/env python3
"""Two computers and no phone: runs two real daemons in separate network namespaces.

Usage: sudo tests/pair.py   (after `cargo build --release` in desktop/; needs Xvfb and xclip)
"""
import os, shutil, subprocess, tempfile, time
from pathlib import Path

BIN = Path(__file__).resolve().parent.parent / "desktop/target/release/clipsync-desktop"
TOKEN = "pair-token-0123456789"
tmp = Path(tempfile.mkdtemp(prefix="clipsync-pair-"))
procs = []


def sh(cmd, check=True):
    subprocess.run(cmd, shell=True, check=check, stderr=None if check else subprocess.DEVNULL)


class Computer:
    def __init__(self, name, n):
        self.name, self.ns, self.display = name, f"cs-{name}", f":{90 + n}"
        self.home = tmp / name
        self.home.mkdir()
        self.env = {**os.environ, "HOME": str(self.home), "XDG_CONFIG_HOME": str(self.home / "cfg"),
                    "DISPLAY": self.display}
        self.env.pop("WAYLAND_DISPLAY", None)
        sh(f"ip netns exec {self.ns} ip link set lo up; ip netns exec {self.ns} ip addr add 10.77.0.{n}/24 dev eth0;"
           f"ip netns exec {self.ns} ip link set eth0 up; ip netns exec {self.ns} ip route add default dev eth0")
        self.spawn("Xvfb", self.display)

    def spawn(self, *cmd, **kw):
        kw.setdefault("stderr", subprocess.DEVNULL)
        p = subprocess.Popen(["ip", "netns", "exec", self.ns, *map(str, cmd)], env=self.env, **kw)
        procs.append(p)
        return p

    def start(self):
        self.log = self.home / "log"
        self.daemon = self.spawn(BIN, "--token", TOKEN, "--id", self.name, "--no-tray", stderr=open(self.log, "ab"))

    def copy(self, data, mime=None):
        p = self.spawn("xclip", "-selection", "clipboard", *(["-t", mime] if mime else []), stdin=subprocess.PIPE,
                       stdout=subprocess.DEVNULL)
        p.stdin.write(data)
        p.stdin.close()

    def expect(self, data, seconds=8):
        end = time.time() + seconds
        while time.time() < end:
            out = subprocess.run(["xclip", "-o", "-selection", "clipboard"], env=self.env, capture_output=True).stdout
            if out == data:
                return
            time.sleep(0.2)
        raise AssertionError(f"{self.name} has {out!r} instead of {data!r}\n{self.log.read_text()}")


def main():
    sh("ip link add cs-pc type veth peer name cs-laptop")
    for name in ("pc", "laptop"):
        sh(f"ip netns add cs-{name}; ip link set cs-{name} netns cs-{name} name eth0")
    pc, laptop = Computer("pc", 1), Computer("laptop", 2)
    time.sleep(1)
    pc.start()
    laptop.start()
    time.sleep(5)  # beacons go out every 3 s
    print("- text both ways")
    pc.copy("с компа".encode())
    laptop.expect("с компа".encode())
    laptop.copy("с ноута".encode())
    pc.expect("с ноута".encode())
    print("- a file")
    (tmp / "a.bin").write_bytes(b"A" * 3_000_000)
    pc.copy(f"file://{tmp}/a.bin\r\n".encode(), "text/uri-list")
    got = laptop.home / "Downloads/ClipSync/a.bin"
    for _ in range(40):
        if got.exists() and got.stat().st_size == 3_000_000:
            break
        time.sleep(0.2)
    assert got.read_bytes() == b"A" * 3_000_000
    print("- one of them restarts")
    pc.daemon.kill()
    pc.daemon.wait()
    pc.start()
    time.sleep(6)
    pc.copy(b"after restart")
    laptop.expect(b"after restart")
    laptop.copy(b"and back")
    pc.expect(b"and back")
    time.sleep(3)
    for c in (pc, laptop):
        text = c.log.read_text()
        assert c.daemon.poll() is None and "panicked" not in text, text
        # Every clip was copied once; an echo would queue it on the other side too.
        queued = text.count("Queued outbound")
        assert queued == (3 if c is pc else 2), f"{c.name} queued {queued}\n{text}"
    print("OK")


try:
    main()
finally:
    for p in procs:
        p.kill()
    for name in ("pc", "laptop"):
        sh(f"ip netns del cs-{name}", check=False)
    sh("ip link del cs-pc", check=False)
    shutil.rmtree(tmp, ignore_errors=True)
