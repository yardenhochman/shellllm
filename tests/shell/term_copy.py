# /// script
# requires-python = ">=3.11"
# dependencies = ["pexpect>=4.9", "pyte>=0.8"]
# ///
"""`shellllm term` and the copy link, in a real pty with ble.sh. The clipboard and
notifications are stubs.

Usage: uv run tests/shell/term_copy.py path/to/shellllm [path/to/ble.sh]
"""

import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import pexpect
import pyte

real = Path(sys.argv[1]).resolve()
ble = Path(sys.argv[2] if len(sys.argv) > 2 else "~/.local/share/blesh/ble.sh").expanduser()
if not ble.exists():
    sys.exit(print("skip: no ble.sh") or 0)
wrapper = Path(__file__).parents[2] / "contrib/pc/shellllm-term"
tmp = Path(tempfile.mkdtemp(prefix="sl-term-"))
for d in ("bin", "cache", "run", "work dir"):
    (tmp / d).mkdir(mode=0o700)
shutil.copy(real, tmp / "bin/shellllm")
for name, body in {"wl-copy": f"cat > {tmp}/clip", "notify-send": f'echo "$@" >> {tmp}/notes'}.items():
    (tmp / "bin" / name).write_text(f"#!/bin/sh\n{body}\n")
    (tmp / "bin" / name).chmod(0o755)
(tmp / ".blerc").write_text("bleopt exec_errexit_mark=$'\\e[91m[exit %d]\\e[m'\n")
(tmp / ".bashrc").write_text(
    f"source {ble} --attach=none\nPS1='PROMPT> '\nHISTFILE={tmp}/history\n"
    f"eval \"$(shellllm init bash)\"\nble-attach\n")
env = dict(os.environ, PATH=f"{tmp}/bin:{os.environ['PATH']}", HOME=str(tmp), TERM="xterm-256color",
           XDG_STATE_HOME=str(tmp / "state"), XDG_CACHE_HOME=str(tmp / "cache"), XDG_RUNTIME_DIR=str(tmp / "run"),
           LANG="C.UTF-8", LC_ALL="C.UTF-8")
for k in ("SHELLLLM_TERM_PID", "SHELLLLM_FOLLOW", "TMUX"):
    env.pop(k, None)
sh = pexpect.spawn(str(wrapper), env=env, encoding="utf-8", codec_errors="replace", dimensions=(40, 110), cwd=str(tmp))
screen = pyte.Screen(110, 40)
stream = pyte.Stream(screen)
raw, fails = "", []


def settle(t, until=None):
    global raw
    end = time.time() + t
    while time.time() < end and not (until and until in raw):
        try:
            data = sh.read_nonblocking(65536, 0.05)
            raw += data
            if "\x1b[6n" in data:
                sh.send(f"\x1b[{screen.cursor.y + 1};{screen.cursor.x + 1}R")
            stream.feed(data)
        except pexpect.TIMEOUT:
            pass
        except pexpect.EOF:
            return


def text():
    return "\n".join(line.rstrip() for line in screen.display).strip()


def check(name, cond):
    print(("ok   " if cond else "FAIL ") + name)
    if not cond:
        fails.append(name)
        print("-----\n" + text() + "\n-----")


def links():
    return re.findall(r"\x1b\]8;;(shellllm-copy:\d+/\d+)", raw)


def copy(link):
    return subprocess.run([real, "copy", link], env=env, capture_output=True, text=True).returncode


def run(cmd, t=1.2):
    sh.send(cmd + "\r")
    settle(t)


settle(5)
run("cd 'work dir'")
check("a new terminal would open in the same directory", os.readlink(f"/proc/{sh.pid}/cwd") == str(tmp / "work dir"))
run("true; echo fine")
check("success gets no link", not links() and "copy for AI" not in text())
run("printf '\\e[31mbad thing\\e[m\\n'; ls /no-such-dir")
check("the link is on the error mark's line", re.search(r"^\[exit 2\]  ⧉ copy for AI$", text(), re.M))
check("private marks are not shown", "7733" not in raw)
run("sh -c 'echo second >&2; exit 7'")
found = list(dict.fromkeys(links()))
check("each failure has its own link", len(found) == 2)
check("copy works", copy(found[0]) == 0)
clip = (tmp / "clip").read_text()
check("command, output, code and directory are copied",
      all(w in clip for w in ("ls /no-such-dir", "bad thing\nls: cannot access", "Exit code: 2", "work dir")) and "\x1b" not in clip)
check("only that command's output", "second" not in clip and "[exit" not in clip and "PROMPT" not in clip)
copy(found[1])
check("the later one too", "second" in (tmp / "clip").read_text() and "Exit code: 7" in (tmp / "clip").read_text())
check("a notification says so", "Copied for AI" in (tmp / "notes").read_text())
check("a dead link fails politely", copy("shellllm-copy:1/1") != 0 and "Could not copy" in (tmp / "notes").read_text())
sh.send("env sleep 20\r")  # `sleep` alone is a builtin under ble.sh
settle(0.8)
t0 = time.time()
sh.sendcontrol("c")
settle(1)
run("echo $((40+2))back")
check("Ctrl-C reaches the program and offers no link", "42back" in text() and time.time() - t0 < 6 and len(set(links())) == 2)
sh.setwinsize(30, 90)
screen.resize(30, 90)
settle(0.5)
run("stty size")
check("resizing gets through", "30 90" in text())
raw = ""
t0 = time.time()
sh.send("seq 1 60000; echo do''ne\r")
settle(20, until="done")
check(f"a lot of output is intact ({time.time() - t0:.1f} s)", "\r\n59999\r\n60000\r\n" in raw)
big = "x" * 60000
sh.send("cat > pasted\r")
settle(0.8)
for i in range(0, len(big), 1000):
    sh.send(big[i:i + 1000] + "\n")
sh.sendcontrol("d")
settle(3)
check("a long paste is intact", (tmp / "work dir/pasted").stat().st_size == 60060)
sh.send("exit 5\r")
settle(2)
sh.wait() if sh.isalive() else None
check("the exit code is passed on", sh.exitstatus == 5)
check("no sockets left", not list((tmp / "run").rglob("term-*.sock")))

sh = pexpect.spawn(str(wrapper), env=env, encoding="utf-8", dimensions=(40, 110), cwd=str(tmp))
settle(4)
kids = subprocess.run(["pgrep", "-P", subprocess.run(["pgrep", "-P", str(sh.pid)], capture_output=True, text=True).stdout.split()[0]],
                      capture_output=True, text=True).stdout.split()
sh.close(force=False)
time.sleep(1.5)
check("closing the terminal ends the shell", kids and not any(Path(f"/proc/{k}").exists() for k in kids))

(tmp / "bin/shellllm").write_text("#!/bin/sh\n[ \"$1\" = term ] && exit 97\nexit 0\n")
sh = pexpect.spawn(str(wrapper), env=env, encoding="utf-8", dimensions=(40, 110), cwd=str(tmp))
screen.reset()
settle(4)
run("echo $((40+3))plain")
check("if it cannot start there is a plain shell", "43plain" in text())
sh.close(force=True)
shutil.rmtree(tmp, ignore_errors=True)
sys.exit(1 if fails else 0)
