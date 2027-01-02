#!/usr/bin/env python3
"""Clicks through the real Windows interface, with the phone's network code on the other side.

Usage: python tests/gui.py PROGRAM_FOLDER SCREENSHOT_FOLDER
Needs Windows with a desktop, a JDK, and `pip install pywinauto pillow`.
"""
import os, queue, subprocess, sys, tempfile, threading, time
from pathlib import Path

import win32clipboard
import win32gui
from PIL import Image, ImageGrab
from pywinauto import Desktop

ROOT = Path(__file__).resolve().parent.parent
EXE = Path(sys.argv[1]).resolve() / "clipsync-desktop.exe"
SHOTS = Path(sys.argv[2]).resolve()
SHOTS.mkdir(parents=True, exist_ok=True)
TOKEN = "gui-token-0123456789"
tmp = Path(tempfile.mkdtemp(prefix="clipsync-gui-"))
(tmp / "home").mkdir()
env = {**os.environ, "APPDATA": str(tmp), "USERPROFILE": str(tmp / "home"), "LOCALAPPDATA": str(tmp / "local")}
env.pop("HOME", None)
env.pop("CLIPSYNC_TOKEN", None)
CONFIG = tmp / "clipsync/config"
procs = []


def wait(what, check, seconds=10):
    end = time.time() + seconds
    while True:
        try:
            if value := check():
                return value
        except Exception as e:
            if time.time() > end:
                raise AssertionError(f"{what}: {e!r}") from e
        if time.time() > end:
            raise AssertionError(what)
        time.sleep(0.2)


class Phone:
    def __init__(self, token):
        self.p = subprocess.Popen(["java", "-Dfile.encoding=UTF-8", "-cp", str(tmp / "cls"), "E2E", token, "pc"],
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        procs.append(self.p)
        self.q = queue.Queue()
        threading.Thread(target=lambda: [self.q.put(l.decode("utf-8", "replace").strip()) for l in self.p.stdout],
                         daemon=True).start()

    def send(self, line):
        self.p.stdin.write(line.encode() + b"\n")
        self.p.stdin.flush()

    def expect(self, prefix, seconds=10):
        end = time.time() + seconds
        while time.time() < end:
            try:
                line = self.q.get(timeout=0.2)
            except queue.Empty:
                continue
            if line.startswith(prefix):
                return line
        raise AssertionError(f"no event '{prefix}'")


def clipboard(text=None):
    def go():
        win32clipboard.OpenClipboard()
        try:
            if text is None:
                return win32clipboard.GetClipboardData(win32clipboard.CF_UNICODETEXT)
            win32clipboard.EmptyClipboard()
            win32clipboard.SetClipboardText(text, win32clipboard.CF_UNICODETEXT)
            return True
        finally:
            win32clipboard.CloseClipboard()
    return wait("clipboard", go)


def start(*args):
    p = subprocess.Popen([str(EXE), *args], env=env, stderr=open(tmp / "stderr.log", "ab"))
    procs.append(p)
    return p


def window():
    return Desktop(backend="uia").window(title="ClipSync", class_name="WinUIDesktopWin32WindowClass")


def find(auto_id):
    return window().child_window(auto_id=auto_id).wait("exists", timeout=8)


def click(auto_id):
    c = find(auto_id)
    for name in ("invoke", "toggle", "select"):
        try:
            getattr(c, name)()
            break
        except Exception:
            continue
    else:
        c.click_input()
    time.sleep(0.5)


def tray_icon():
    """Windows 11 hides new icons behind an arrow."""
    def go():
        tray = Desktop(backend="uia").window(class_name="TopLevelWindowForOverflowXamlIsland")
        if not tray.exists(timeout=0.2) or not tray.is_visible():
            bar = Desktop(backend="uia").window(class_name="Shell_TrayWnd")
            bar.child_window(title="Show Hidden Icons").click_input()
            time.sleep(1)
        return tray.child_window(title_re="ClipSync.*", control_type="Button").wrapper_object()
    return wait("the tray icon", go)


def menu_item(text):
    for w in Desktop(backend="uia").windows():
        if w.process_id() in [p.pid for p in procs]:
            for c in w.descendants(control_type="MenuItem"):
                if c.window_text().endswith(text):
                    return c
    return None


def tray_menu(text):
    """Opens the menu; again if the click fell on a panel that was just closing."""
    def go():
        tray_icon().click_input(button="right")
        time.sleep(1)
        return menu_item(text)
    return wait("the menu opens", go, 20)


def texts():
    return "\n".join(c.window_text() for c in window().descendants())


def shot(name):
    time.sleep(0.8)
    r = window().rectangle()
    ImageGrab.grab((max(r.left, 0), max(r.top, 0), r.right, r.bottom)).save(SHOTS / f"{name}.png")


def go(page):
    click(f"nav-{page}")
    time.sleep(0.4)


def setting(key):
    return next(l.split("=", 1)[1] for l in CONFIG.read_text().splitlines() if l.startswith(key + "="))


def step(name):
    print("-", name, flush=True)


def main():
    subprocess.run(["javac", "-encoding", "UTF-8", "-d", str(tmp / "cls"), "ClipProto.java", "ClipPeer.java",
                    "tests/E2E.java"], cwd=ROOT, check=True)

    step("console options still print")
    out = subprocess.run([str(EXE), "--version"], env=env, capture_output=True, timeout=20)
    assert out.stdout.startswith(b"clipsync-desktop "), out

    step("the window opens on the pairing page")
    pc = start("--token", TOKEN, "--id", "pc")
    window().wait("visible", timeout=30)
    win32gui.MoveWindow(window().handle, 0, 0, 1024, 720, True)
    find("qr")
    shot("1-pairing")
    assert TOKEN not in texts(), "the token must be hidden at first"
    click("token-show")
    assert TOKEN in texts()
    click("token-copy")
    wait("the token is copied", lambda: clipboard() == TOKEN)

    step("text both ways, with a name for the phone")
    phone = Phone(TOKEN)
    phone.expect("status true")
    clipboard("привет с компьютера")
    phone.expect("clip text привет с компьютера" if sys.flags.utf8_mode else "clip text")
    phone.send("text hello from the phone")
    phone.expect("sent clip.txt")
    wait("the clip arrives", lambda: clipboard() == "hello from the phone")
    picture = tmp / "shot.png"
    Image.linear_gradient("L").resize((640, 360)).convert("RGB").save(picture)
    phone.send(f"file {picture} image image/png")
    phone.expect("sent shot.png")
    (tmp / "notes.pdf").write_bytes(b"%PDF" + b"x" * 5000)
    phone.send(f"file {tmp / 'notes.pdf'} file application/pdf")
    phone.expect("sent notes.pdf")
    wait("the file is saved", (tmp / "home/Downloads/ClipSync/notes.pdf").exists)

    step("overview and pause")
    go("overview")
    wait("the phone is shown", lambda: "Test Phone" in texts())
    shot("2-overview")
    click("pause")
    wait("paused", lambda: "На паузе" in texts())
    shot("3-paused")
    clipboard("must stay here")
    time.sleep(1)
    click("pause")
    wait("resumed", lambda: "Работает" in texts())
    click("send-clipboard")
    phone.expect("clip text must stay here")

    step("history")
    go("history")
    wait("the clips are listed", lambda: "hello from the phone" in texts() and "notes.pdf" in texts())
    time.sleep(1)
    shot("4-history")
    window().child_window(title="Копировать", control_type="Button", found_index=3).invoke()
    wait("a clip goes back to the clipboard", lambda: clipboard() == "hello from the phone")

    step("settings are saved and take effect")
    go("settings")
    shot("5-settings")
    assert setting("skip_sensitive") == "false", "passwords are sent unless the user decides otherwise"
    click("sensitive")
    wait("sensitive saved", lambda: setting("skip_sensitive") == "true")
    click("sensitive")
    wait("sensitive saved again", lambda: setting("skip_sensitive") == "false")
    click("autostart")
    run_key = ["reg", "query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", "ClipSync"]
    wait("autostart on", lambda: b"--background" in subprocess.run(run_key, capture_output=True).stdout)
    click("autostart")
    wait("autostart off", lambda: subprocess.run(run_key, capture_output=True).returncode != 0)
    find("id-input").set_edit_text("home-pc")
    click("id-save")
    wait("name saved", lambda: setting("id") == "home-pc")
    shot("6-settings-saved")
    click("delete-files")
    shot("7-question")
    window().child_window(title="Удалить", control_type="Button").invoke()
    wait("files deleted", lambda: not any((tmp / "home/Downloads/ClipSync").iterdir()))

    step("log")
    go("log")
    wait("log lines", lambda: "Received text" in texts())
    shot("8-log")

    step("a new token locks the old phone out")
    go("pairing")
    bad = find("token-input")
    bad.set_edit_text("short")
    click("token-save")
    assert setting("token") == TOKEN
    shot("9-bad-token")
    click("token-new")
    window().child_window(title="Создать", control_type="Button").invoke()
    new = wait("token saved", lambda: setting("token") != TOKEN and setting("token"))
    phone.expect("status false true", 40)
    phone.p.kill()
    phone = Phone(new)
    phone.expect("status true")

    step("closing the window keeps the sync, a second start brings the window back")
    window().close()
    wait("closed", lambda: not window().exists(timeout=0.2))
    assert pc.poll() is None
    clipboard("without a window")
    phone.expect("clip text without a window")
    second = start()
    assert second.wait(10) == 0
    window().wait("visible", timeout=10)
    assert pc.poll() is None

    step("light and dark")
    key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"
    subprocess.run(["reg", "add", key, "/v", "AppsUseLightTheme", "/t", "REG_DWORD", "/d", "0", "/f"], check=True)
    window().close()
    wait("closed", lambda: not window().exists(timeout=0.2))
    start().wait(10)
    window().wait("visible", timeout=10)
    go("overview")
    shot("10-dark")

    step("tray: icon, menu, quit")
    for light in (1, 0):
        subprocess.run(["reg", "add", key, "/v", "SystemUsesLightTheme", "/t", "REG_DWORD", "/d", str(light), "/f"],
                       check=True)
        # Explorer repaints the taskbar when told about the change.
        win32gui.SendMessageTimeout(0xFFFF, 0x1A, 0, "ImmersiveColorSet", 2, 2000)
        time.sleep(1.5)
        menu = tray_menu("Пауза")
        ImageGrab.grab().save(SHOTS / f"11-tray-{'light' if light else 'dark'}.png")
        menu.click_input()
        wait("the menu acts", lambda: ("На паузе" in texts()) == bool(light))
    tray_menu("Выход").click_input()
    assert pc.wait(10) == 0

    step("the history survives a restart")
    pc = start()
    window().wait("visible", timeout=30)
    go("history")
    wait("old clips are listed", lambda: "without a window" in texts() and "shot.png" in texts())
    shot("12-history-after-restart")
    window().child_window(title="Копировать", control_type="Button", found_index=0).invoke()
    wait("an old clip is read from disk", lambda: clipboard() == "without a window")
    files = tmp / "local/clipsync/history"
    before = len(list(files.iterdir()))
    window().child_window(title="Удалить из истории", control_type="Button", found_index=0).invoke()
    wait("one clip is deleted", lambda: len(list(files.iterdir())) == before - 2)
    click("clear-history")
    window().child_window(title="Очистить", control_type="Button", found_index=0).wait("exists", timeout=5)
    wait("the dialog opens", lambda: "Очистить историю?" in texts())
    shot("13-clear-history")
    for b in window().descendants(control_type="Button", title="Очистить"):
        if b.element_info.automation_id != "clear-history":
            b.invoke()
    wait("all clips are deleted", lambda: not any(files.iterdir()))
    crash = tmp / "clipsync/crash.txt"
    assert not crash.exists(), crash.read_text()
    print("OK")


try:
    main()
except BaseException:
    ImageGrab.grab().save(SHOTS / "failure.png")
    for f in (tmp / "stderr.log", tmp / "clipsync/crash.txt"):
        print(f"== {f.name}\n{f.read_text(errors='replace') if f.exists() else ''}", file=sys.stderr)
    try:
        print("== texts\n" + texts(), file=sys.stderr)
    except Exception as e:
        print(repr(e), file=sys.stderr)
    raise
finally:
    for p in procs:
        p.kill()
