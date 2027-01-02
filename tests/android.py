#!/usr/bin/env python3
"""Installs the module on an emulator and uses the tile and the panel like a person would,
with the real desktop daemon on the other side.

Usage: tests/android.py MODULE_ZIP SCREENSHOT_FOLDER   (after `cargo build` in desktop/)
Needs an AVD named "phone" (google_apis image, so that adb can be root), a v4l2loopback device
at /dev/video0 as its camera, ffmpeg, Xvfb, xclip, and `pip install qrcode pillow`.
"""
import hashlib, hmac, os, re, socket, struct, subprocess, sys, tempfile, threading, time
import xml.etree.ElementTree as ET
from pathlib import Path

import qrcode
from PIL import Image

ROOT = Path(__file__).resolve().parent.parent
BIN = ROOT / "desktop/target/debug/clipsync-desktop"
ZIP = Path(sys.argv[1]).resolve()
SHOTS = Path(sys.argv[2]).resolve()
SHOTS.mkdir(parents=True, exist_ok=True)
SDK = Path(os.environ["ANDROID_HOME"])
APP = "sh.workers.clipsync"
MOD = "/data/adb/modules/clipsync"
CTL = f"PATH=/data/local/tmp/bin:$PATH {MOD}/ctl.sh"
TOKEN, OLD_TOKEN = "emulator-token-0123456789", "token-of-an-older-computer"
tmp = Path(tempfile.mkdtemp(prefix="clipsync-android-"))
env = {**os.environ, "HOME": str(tmp), "XDG_CONFIG_HOME": str(tmp / "cfg"), "DISPLAY": ":88"}
env.pop("CLIPSYNC_TOKEN", None)
procs = []


def spawn(*cmd, **kw):
    p = subprocess.Popen([str(c) for c in cmd], env=kw.pop("env", env), **kw)
    procs.append(p)
    return p


def adb(*args, binary=False, check=True, timeout=60):
    r = subprocess.run([str(SDK / "platform-tools/adb"), *map(str, args)], capture_output=True, timeout=timeout)
    if check and r.returncode:
        raise AssertionError(f"adb {args}: {r.stdout!r} {r.stderr!r}")
    return r.stdout if binary else r.stdout.decode("utf-8", "replace").strip()


def shell(cmd, **kw):
    return adb("shell", cmd, **kw)


def ctl(cmd):
    return shell(f"{CTL} {cmd}", check=False)


def wait(what, check, seconds=15):
    end, last = time.time() + seconds, None
    while time.time() < end:
        try:
            value = check()
            if value is not None and value is not False and value != "":
                return value
        except Exception as e:
            last = e
        time.sleep(0.4)
    raise AssertionError(f"{what} ({last!r})")


def shot(name):
    time.sleep(0.7)
    (SHOTS / f"{name}.png").write_bytes(adb("exec-out", "screencap", "-p", binary=True))


def nodes():
    # The command refuses while something moves, so the callers try again.
    shell("rm -f /sdcard/ui.xml; uiautomator dump /sdcard/ui.xml")
    return list(ET.fromstring(adb("exec-out", "cat", "/sdcard/ui.xml", binary=True)).iter("node"))


def label(n):
    return n.get("text") or n.get("content-desc") or ""


def find(text, exact=True):
    return next((n for n in nodes() if (label(n) == text if exact else text in label(n))), None)


def see(text, seconds=15, exact=False):
    return wait(f"'{text}' on the screen", lambda: find(text, exact), seconds)


def tap(text, seconds=15, exact=True):
    n = see(text, seconds, exact)
    x1, y1, x2, y2 = map(int, re.findall(r"\d+", n.get("bounds")))
    shell(f"input tap {(x1 + x2) // 2} {(y1 + y2) // 2}")
    time.sleep(0.6)


def step(name):
    print("-", name, flush=True)


def beacon_relay():
    """Broadcasts do not reach the emulator, so this carries the discovery packets there and back."""
    key = lambda k, m: hmac.new(k, m, hashlib.sha256).digest()
    disc = key(hashlib.pbkdf2_hmac("sha256", TOKEN.encode(), b"clipsync-v2", 100_000), b"disc")
    body = b"CS2B" + os.urandom(16) + struct.pack(">HB", 45891, 9) + b"studio-pc"
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.settimeout(1)
    guest = None
    while True:
        try:
            if guest is None:
                sock.sendto(body + key(disc, body), ("127.0.0.1", 45999))
            data, source = sock.recvfrom(2048)
        except OSError:
            guest = None
            continue
        if source[1] == 45890:
            if guest:
                sock.sendto(data, guest)
            guest = None
        elif data[:4] == b"CS2P":
            guest = source
            sock.sendto(data, ("127.0.0.1", 45890))


def show_to_camera(text):
    """Holds a QR code in front of the phone's camera."""
    global camera_frame
    picture = Image.new("RGB", (640, 480), (70, 110, 90))
    # The emulator turns the picture by cutting off its right side.
    picture.paste(qrcode.make(text).convert("RGB").resize((260, 260)), (50, 110))
    camera_frame = picture.tobytes()


def camera():
    film = spawn("ffmpeg", "-loglevel", "error", "-f", "rawvideo", "-pix_fmt", "rgb24", "-s", "640x480",
                 "-framerate", "15", "-i", "-", "-pix_fmt", "yuyv422", "-f", "v4l2", "/dev/video0",
                 stdin=subprocess.PIPE, stderr=open(tmp / "ffmpeg.log", "wb"))
    while film.poll() is None:
        film.stdin.write(camera_frame)
        film.stdin.flush()
        time.sleep(1 / 15)


def main():
    show_to_camera("https://example.com/not-clipsync")
    threading.Thread(target=camera, daemon=True).start()
    spawn("Xvfb", ":88", stderr=subprocess.DEVNULL)
    time.sleep(1)
    spawn(BIN, "--token", TOKEN, "--id", "studio-pc", "--no-tray", stderr=open(tmp / "pc.log", "wb"))
    spawn(SDK / "emulator/emulator", "-avd", "phone", "-no-window", "-no-audio", "-no-boot-anim", "-no-snapshot",
          "-gpu", "swiftshader_indirect", "-camera-back", "webcam0", env=os.environ,
          stdout=open(tmp / "emulator.log", "wb"), stderr=subprocess.STDOUT)
    adb("wait-for-device", timeout=180)
    wait("the phone starts", lambda: shell("getprop sys.boot_completed") == "1", 240)
    wait("adb is root", lambda: adb("root") and adb("wait-for-device") is not None and shell("id -u") == "0")
    for name in ("window_animation_scale", "transition_animation_scale", "animator_duration_scale"):
        shell(f"settings put global {name} 0")
    shell("svc power stayon true; wm dismiss-keyguard; cmd uimode night no")

    step("the module starts, installs the app and adds the tile")
    subprocess.run(["unzip", "-q", str(ZIP), "-d", str(tmp / "module")], check=True)
    (tmp / "module/token.txt").write_text(OLD_TOKEN + "\n")
    shell("mkdir -p /data/adb/modules /data/local/tmp/bin")
    adb("push", tmp / "module", MOD)
    # KernelSU's su takes "-c"; the one on the emulator does not.
    (tmp / "su").write_text('#!/system/bin/sh\nu=$1; shift 2\nexec /system/xbin/su "$u" sh -c "$1"\n')
    adb("push", tmp / "su", "/data/local/tmp/bin/su")
    shell(f"chmod 755 /data/local/tmp/bin/su {MOD}/*.sh")
    print(ctl("start"))
    wait("the agent answers", lambda: '"pid"' in ctl("status"))
    assert shell(f"pm path {APP}").startswith("package:"), shell(f"cat {MOD}/app.log")
    assert "--app-uid" in shell("ps -ef | grep ClipSyncAndroid | grep -v grep")
    assert shell("cat /data/local/tmp/clipsync/tokens") == OLD_TOKEN, "the old token moves over"
    wait("the tile is added", lambda: f"{APP}/.ClipTile" in shell("settings get secure sysui_qs_tiles"))
    assert APP not in shell("cmd package query-activities -a android.intent.action.MAIN "
                            "-c android.intent.category.LAUNCHER --brief")

    step("the tile")
    shell("cmd statusbar expand-settings")
    see("ClipSync")
    wait("the tile reaches the agent", lambda: find("Ищу компьютер", False))
    shot("1-tile")
    shell("cmd statusbar collapse")
    time.sleep(1)
    shell(f"cmd statusbar click-tile {APP}/.ClipTile")
    see("Подключить компьютер")
    see("Ищу компьютер…")
    shot("2-panel")

    step("the scanner asks for the camera and refuses a foreign code")
    tap("Подключить компьютер")
    wait("the permission dialog", lambda: next(
        n for n in nodes() if "permission_allow" in n.get("resource-id")), 20)
    shot("3-permission")
    button = next(n for n in nodes() if "permission_allow" in n.get("resource-id"))
    x1, y1, x2, y2 = map(int, re.findall(r"\d+", button.get("bounds")))
    shell(f"input tap {(x1 + x2) // 2} {(y1 + y2) // 2}")
    see("Это не код ClipSync", 30)
    shot("4-scanner")

    step("the QR code from the computer pairs it")
    show_to_camera(TOKEN)
    wait("paired", lambda: TOKEN in shell("cat /data/local/tmp/clipsync/tokens"), 20)
    see("Настройки")
    assert OLD_TOKEN in shell("cat /data/local/tmp/clipsync/tokens"), "both pairings are kept"
    shot("5-scanned")

    step("a typed token works too")
    show_to_camera("https://example.com/not-clipsync")
    tap("Подключить компьютер")
    tap("Ввести токен вручную", 30)
    tap("Токен с компьютера", exact=False)
    shell("input text short")
    shell("input keyevent 66")
    see("Это не код ClipSync")
    shell("input keyevent --longpress 67 67 67 67 67 67 67")
    shell("input keyevent 67 67 67 67 67 67")
    shell("input text typed-token-0123456789")
    shot("6-typed")
    shell("input keyevent 66")
    see("Подключить компьютер")
    adb("emu", "redir", "add", "udp:45999:45890")
    threading.Thread(target=beacon_relay, daemon=True).start()
    see("studio-pc", 40)
    see("На связи", 20)
    shot("7-connected")
    assert "typed-token-0123456789" in shell("cat /data/local/tmp/clipsync/tokens")

    step("clips go both ways")
    p = spawn("xclip", "-selection", "clipboard", stdin=subprocess.PIPE)
    p.communicate("привет с компьютера".encode())
    see("привет с компьютера", 20)
    shell("mkdir -p /sdcard/Pictures/Screenshots; screencap -p /sdcard/Pictures/Screenshots/Shot_1.png")
    see("Screenshot: Shot_1.png", 20)
    wait("the picture is on the computer", lambda: b"image/png" in subprocess.run(
        ["xclip", "-o", "-selection", "clipboard", "-t", "TARGETS"], env=env, capture_output=True).stdout)
    shot("8-clips")

    step("switches")
    tap("Синхронизация")
    see("На паузе")
    assert '"paused":true' in ctl("status")
    tap("Синхронизация")
    wait("resumed", lambda: '"paused":false' in ctl("status"))
    tap("Не отправлять пароли")
    wait("saved", lambda: "skipSensitive=true" in shell("cat /data/local/tmp/clipsync/settings"))
    tap("Не отправлять пароли")
    wait("saved", lambda: "skipSensitive=false" in shell("cat /data/local/tmp/clipsync/settings"))

    step("the tile names the computer; dark theme")
    shell("input keyevent 4; cmd uimode night yes")
    shell("cmd statusbar expand-settings")
    see("studio-pc", 20)
    shot("9-tile-connected")
    shell("cmd statusbar collapse")
    time.sleep(1)
    assert ctl("open") == "ok"
    see("На связи", 20)
    shot("10-panel-dark")

    step("the agent restarts and nothing is lost")
    ctl("restart")
    see("studio-pc", 30)
    see("привет с компьютера", 20)
    wait("the panel finds the new agent", lambda: find("На связи", False), 30)

    step("a computer is removed")
    tap("Отключить studio-pc")
    shot("11-remove")
    tap("Отключить")
    wait("removed", lambda: TOKEN not in shell("cat /data/local/tmp/clipsync/tokens"))
    assert OLD_TOKEN in shell("cat /data/local/tmp/clipsync/tokens")
    assert ctl("scan") == "ok"
    see("Новый компьютер")

    step("strangers get nothing")
    out = shell("content call --uri content://sh.workers.clipsync.link --method link 2>&1; "
                f"su 10123 content call --uri content://{APP}.link --method link 2>&1", check=False)
    assert "SecurityException" in out, out
    log = shell("logcat -d -b crash", check=False)
    assert APP not in log and "ClipSyncAndroid" not in log, log
    print("OK")


try:
    main()
except BaseException:
    for what in (lambda: shot("failure"),
                 lambda: print("== screen\n" + "\n".join(filter(None, map(label, nodes())))),
                 lambda: print("== agent\n" + shell("tail -n 60 /data/local/tmp/clipsync/clipsync.log")),
                 lambda: print("== install\n" + shell(f"cat {MOD}/app.log")),
                 lambda: print("== tiles\n" + shell("settings get secure sysui_qs_tiles; ls -la " + MOD)),
                 lambda: print("== logcat\n" + shell("logcat -d -t 2000 | grep -i -E 'clipsync|AndroidRuntime|avc.*clipsync' | tail -n 60")),
                 lambda: print("== emulator\n" + (tmp / "emulator.log").read_text(errors="replace")[-3000:]),
                 lambda: print("== camera\n" + (tmp / "ffmpeg.log").read_text()
                               + shell("logcat -d -t 3000 | grep -i -E 'CameraX|Camera2|CameraService' | tail -n 25")),
                 lambda: print("== computer\n" + (tmp / "pc.log").read_text(errors="replace")[-3000:])):
        try:
            what()
        except Exception as e:
            print(repr(e))
    sys.stdout.flush()
    raise
finally:
    for p in procs:
        p.kill()
