#!/usr/bin/env python3
"""Runs an app on a hidden X screen, presses keys and takes pictures, so that what a player sees
can be checked without a window on anybody's screen. It is for Linux, and needs Xvfb, ImageMagick's
`import`, and the X11 and XTest libraries. OpenGL runs in software there: it says nothing about
speed, about Wayland or about gamepads.

    tools/drive.py OUT STEPS... -- APP [ARGS...]

Steps run in order:
    wait:SECONDS     waits
    KEY              presses and lets go of a key, by its X name: F1, Down, Return, BackSpace, k
    KEY:SECONDS      holds it for that long
    KEY+KEY          holds the first ones while it presses the last: Alt_L+Return
    focus            gives the keyboard to the newest window again: for an app that opened
                     another, as a front end does for a game
    click            clicks the left button in the middle of the screen
    double-click     clicks it twice
    expect:FILE:TEXT fails unless the file has this text, which is for what the app keeps
    shot:NAME        writes OUT/NAME.png
    ended            fails unless the app has ended by itself, with status 0

Give the app a data folder of its own and turn its sound off. It reads no gamepad
(FORGE_NO_GAMEPADS), so the person's own cannot press anything in it, plays no sound
(FORGE_NO_SOUND), and does not keep their screen awake while a game runs (FORGE_NO_AWAKE, as
their desktop is not the hidden screen; give it empty to test that). It has no address of their
desktop session's bus (DBUS_SESSION_BUS_ADDRESS), but in that test. Its runtime folder
(XDG_RUNTIME_DIR) is an empty one of its own, so that it cannot reach the person's Wayland
desktop or sound server even when it looks for them itself. Its data home (XDG_DATA_HOME) is
OUT/xdg, so that an app that keeps data where another program does, as a front end keeps each
core's in the core's own folder, writes nothing in the person's. Look at the pictures: that a
step ran does not say that it did what it should.
"""
import ctypes
import os
import subprocess
import sys
import tempfile
import time


class Keys:
    """Presses keys and the mouse's button on a screen."""

    def __init__(self, display):
        pointer, number = ctypes.c_void_p, ctypes.c_ulong
        self.x, self.test = ctypes.CDLL("libX11.so.6"), ctypes.CDLL("libXtst.so.6")
        self.x.XOpenDisplay.restype = pointer
        self.x.XOpenDisplay.argtypes = [ctypes.c_char_p]
        self.x.XStringToKeysym.restype = number
        self.x.XStringToKeysym.argtypes = [ctypes.c_char_p]
        self.x.XKeysymToKeycode.argtypes = [pointer, number]
        self.x.XDefaultRootWindow.restype = number
        self.x.XDefaultRootWindow.argtypes = [pointer]
        self.x.XQueryTree.argtypes = [pointer, number] + [pointer] * 4
        self.x.XSetInputFocus.argtypes = [pointer, number, ctypes.c_int, number]
        self.x.XFlush.argtypes = [pointer]
        self.test.XTestFakeKeyEvent.argtypes = [pointer, ctypes.c_uint, ctypes.c_int, number]
        self.test.XTestFakeButtonEvent.argtypes = [pointer, ctypes.c_uint, ctypes.c_int, number]
        self.test.XTestFakeMotionEvent.argtypes = [pointer] + [ctypes.c_int] * 3 + [number]
        self.display = self.x.XOpenDisplay(display.encode())
        if not self.display:
            sys.exit("drive: cannot open the hidden screen")

    def focus(self):
        """Gives the keyboard to the newest window, as there is nothing else that would."""
        root, parent, count = ctypes.c_ulong(), ctypes.c_ulong(), ctypes.c_uint()
        windows = ctypes.POINTER(ctypes.c_ulong)()
        out = [ctypes.byref(v) for v in (root, parent, windows, count)]
        self.x.XQueryTree(self.display, self.x.XDefaultRootWindow(self.display), *out)
        if not count.value:
            sys.exit("drive: the app has no window")
        self.x.XSetInputFocus(self.display, windows[count.value - 1], 1, 0)
        self.x.XFlush(self.display)
        time.sleep(0.3)

    def code(self, name):
        symbol = self.x.XStringToKeysym(name.encode())
        code = self.x.XKeysymToKeycode(self.display, symbol) if symbol else 0
        if not code:
            sys.exit(f"drive: there is no key {name}")
        return code

    def send(self, code, down):
        self.test.XTestFakeKeyEvent(self.display, code, down, 0)
        self.x.XFlush(self.display)

    def press(self, names, seconds):
        codes = [self.code(name) for name in names.split("+")]
        for code in codes:
            self.send(code, 1)
            time.sleep(0.06)
        time.sleep(max(0, seconds - 0.06))
        for code in reversed(codes):
            self.send(code, 0)
        time.sleep(0.25)

    def click(self, times, x=400, y=300, button=1):
        self.test.XTestFakeMotionEvent(self.display, -1, int(x), int(y), 0)
        self.x.XFlush(self.display)
        time.sleep(0.05)
        for _ in range(times):
            for down in (1, 0):
                self.test.XTestFakeButtonEvent(self.display, button, down, 0)
                self.x.XFlush(self.display)
                time.sleep(0.04)
        # Longer than a double click takes, so that the next one starts over.
        time.sleep(0.6)


def main():
    if "--" not in sys.argv[2:]:
        sys.exit(__doc__)
    split = sys.argv.index("--", 2)
    out, steps, command = sys.argv[1], sys.argv[2:split], sys.argv[split + 1 :]
    if not command:
        sys.exit(__doc__)
    os.makedirs(out, exist_ok=True)
    read, write = os.pipe()
    # Xvfb finds a number that is free, and says it when it is ready.
    screen = ["Xvfb", "-displayfd", str(write), "-screen", "0", "1280x960x24", "+extension", "GLX"]
    log = tempfile.TemporaryFile("w+")
    runtime = tempfile.TemporaryDirectory(prefix="drive-runtime-")
    os.chmod(runtime.name, 0o700)
    xvfb = subprocess.Popen(screen, pass_fds=[write], stderr=subprocess.DEVNULL)
    os.close(write)
    app = None
    try:
        number = os.fdopen(read).readline().strip()
        if not number:
            sys.exit("drive: Xvfb did not start")
        display = f":{number}"
        # Nothing that the app starts can reach the person's desktop or sound server: Wayland's
        # library connects to wayland-0 in the runtime folder when it is not told a display, and
        # RetroArch did so, so the app has a runtime folder of its own with nothing in it.
        # Nor the person's desktop session's bus: an app there can keep their screen awake
        # (RetroArch did, through the screen saver's interface).
        hidden = {"WAYLAND_DISPLAY", "WAYLAND_SOCKET", "PULSE_SERVER", "PIPEWIRE_REMOTE",
                  "DBUS_SESSION_BUS_ADDRESS"}
        env = {k: v for k, v in os.environ.items() if k not in hidden}
        env.update(DISPLAY=display, XDG_SESSION_TYPE="x11", LIBGL_ALWAYS_SOFTWARE="1")
        env["XDG_RUNTIME_DIR"] = runtime.name
        # The person's saves and settings are theirs: a front end keeps each core's data where the
        # core's own app does, whatever folder it is given itself.
        env["XDG_DATA_HOME"] = os.path.abspath(os.path.join(out, "xdg"))
        # The person's own gamepad is theirs: a test takes no presses from it.
        env["FORGE_NO_GAMEPADS"] = "1"
        # Nor does it play on their speakers.
        env["FORGE_NO_SOUND"] = "1"
        # Nor does it keep their screen awake, unless the run is a test of that.
        env.setdefault("FORGE_NO_AWAKE", "1")
        if env["FORGE_NO_AWAKE"] == "":
            del env["FORGE_NO_AWAKE"]
            # A test of that needs the session's bus, where the screen saver is.
            if "DBUS_SESSION_BUS_ADDRESS" in os.environ:
                env["DBUS_SESSION_BUS_ADDRESS"] = os.environ["DBUS_SESSION_BUS_ADDRESS"]
        env["__GLX_VENDOR_LIBRARY_NAME"] = "mesa"
        app = subprocess.Popen(command, env=env, stderr=log)
        time.sleep(4)
        if app.poll() is not None:
            sys.exit(f"drive: the app ended at once, with status {app.returncode}")
        keys = Keys(display)
        keys.focus()
        for step in steps:
            name, _, value = step.partition(":")
            if name == "wait":
                time.sleep(float(value))
            elif name == "expect":
                path, _, text = value.partition(":")
                with open(path) as file:
                    if text not in file.read():
                        sys.exit(f"drive: {path} does not have {text}")
            elif name == "ended":
                try:
                    status = app.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    sys.exit("drive: the app is still running")
                if status != 0:
                    sys.exit(f"drive: the app ended with status {status}")
            elif app.poll() is not None:
                sys.exit(f"drive: the app ended before {step}, with status {app.returncode}")
            elif name == "shot":
                shot = ["import", "-display", display, "-window", "root", f"{out}/{value}.png"]
                subprocess.run(shot, env=env, check=True)
            elif name == "focus":
                keys.focus()
            elif name in ("click", "double-click", "rclick"):
                x, y = (value.split(",") if "," in value else ("400", "300"))
                button = 3 if name == "rclick" else 1
                times = 2 if name == "double-click" else 1
                keys.click(times, int(x), int(y), button)
            else:
                keys.press(name, float(value or 0.06))
        print(f"drive: {len(steps)} steps done. Look at the pictures in {out}")
    finally:
        if app and app.poll() is None:
            app.terminate()
            app.wait()
        xvfb.terminate()
        xvfb.wait()
        runtime.cleanup()
        log.seek(0)
        sys.stderr.write(log.read())


main()
