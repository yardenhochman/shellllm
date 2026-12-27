# /// script
# requires-python = ">=3.11"
# dependencies = ["pexpect>=4.9", "pyte>=0.8"]
# ///
"""Copying a failed command with its output from zsh: in `shellllm term` and in
tmux (a server of its own). The clipboard and notifications are stubs.

Usage: uv run tests/shell/zsh_copy.py path/to/shellllm
"""

import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path
from urllib.parse import quote

import pexpect
import pyte

real = Path(sys.argv[1]).resolve()
if not shutil.which("zsh"):
    sys.exit(print("skip: no zsh") or 0)
tmux = shutil.which("tmux")
# Short: a socket's path has a limit.
tmp = Path(tempfile.mkdtemp(prefix="slc-", dir="/tmp")).resolve()
for d in ("bin", "work dir", "run"):
    (tmp / d).mkdir(mode=0o700)
shutil.copy(real, tmp / "bin/shellllm")
clip = tmp / "clip"
for name in ("pbcopy", "wl-copy", "xclip"):
    (tmp / "bin" / name).write_text(f"#!/bin/sh\ncat > {clip}\n")
for name in ("osascript", "notify-send"):
    (tmp / "bin" / name).write_text(f'#!/bin/sh\necho "$@" >> {tmp}/notes\n')
# Prints its real error before lines that look like a prompt or like our mark.
(tmp / "bin/build").write_text("#!/bin/sh\necho first error\necho 'cd sub && build'\necho 'build: Error 2'\nexit 2\n")
(tmp / "bin/label").write_text("#!/bin/sh\necho first error\necho '⧉ copy for AI #99'\necho last\nexit 2\n")
for f in (tmp / "bin").iterdir():
    f.chmod(0o755)
init = subprocess.run([real, "init", "zsh"], check=True, capture_output=True, text=True).stdout
(tmp / "init.zsh").write_text(init)
(tmp / ".zshrc").write_text(f"""
bindkey -e; PS1='PROMPT> '
setopt interactive_comments warn_create_global ksh_arrays sh_word_split
noisy() {{ print "out $1"; print "err $1" >&2; return ${{2:-3}} }}
source {tmp}/init.zsh
""")
env = dict(os.environ, PATH=f"{tmp}/bin:/usr/bin:/bin:/usr/sbin:/sbin", HOME=str(tmp), ZDOTDIR=str(tmp), SHELL="/bin/zsh",
           TERM="xterm-256color", XDG_STATE_HOME=str(tmp / "state"), XDG_RUNTIME_DIR=str(tmp / "run"),
           LANG="en_US.UTF-8", LC_ALL="en_US.UTF-8")
for k in ("TMUX", "TMUX_PANE", "HERDR_SESSION", "HERDR_PANE_ID", "SHELLLLM_TERM_PID"):
    env.pop(k, None)
fails = []


class Screen(pyte.Screen):
    def report_device_status(self, *_, **__):  # tmux asks in a way pyte does not know
        pass


def walk(kind, argv):
    sh = pexpect.spawn(argv[0], argv[1:], env=env, encoding="utf-8", dimensions=(30, 100), cwd=str(tmp / "work dir"))
    screen = Screen(100, 30)
    stream = pyte.Stream(screen)

    def settle(t):
        end = time.time() + t
        while time.time() < end:
            try:
                stream.feed(sh.read_nonblocking(65536, 0.02))
            except pexpect.TIMEOUT:
                pass
            except pexpect.EOF:
                return

    def text():
        if kind == "tmux":  # pyte does not know all that tmux draws with
            return subprocess.run([tmux, "-S", f"{tmp}/s", "capture-pane", "-p"], capture_output=True, text=True).stdout.strip()
        return "\n".join(line.rstrip() for line in screen.display).strip()

    def check(name, cond):
        print(("ok   " if cond else "FAIL ") + f"{kind}: {name}")
        if not cond:
            fails.append(name)
            print("-----\n" + text() + "\n-----clip:\n" + (clip.read_text() if clip.exists() else "none"))

    def run(cmd, t=0.6):
        sh.send(cmd + "\r")
        settle(t)

    def key():
        clip.unlink(missing_ok=True)
        sh.send("\x1be")
        end = time.time() + 1
        while time.time() < end and not clip.exists():
            settle(0.05)
        settle(0.2)
        return clip.read_text() if clip.exists() else ""

    def marks():
        return text().count("⧉ copy for AI")

    settle(1.5)
    check("nothing to copy yet", key() == "" and "no failed command" in text())
    run("echo fine")
    check("no mark after success", marks() == 0)
    run("noisy one")
    check("a mark after a failure", marks() == 1)
    got = key()
    check("the key says it copied", "copied for AI" in text())
    check("command, output, status and place", all(w in got for w in ("noisy one", "out one", "err one", "3", "work dir")))
    check("not what came before it", "fine" not in got and "PROMPT" not in got and "⧉" not in got)
    run("noisy two 5; noisy '%F{red} שלום `x`' 4")
    got = key()
    check("the newest one", "out two" in got and "err %F{red} שלום `x`" in got and "one" not in got.replace("None", ""))
    run("sleep 5", 0.4)
    before = marks()
    sh.sendcontrol("c")
    settle(0.5)
    check("not after Ctrl-C", marks() == before)
    run("seq 1 120; false")
    got = key()
    check("output longer than the screen", "\n1\n" in got and "\n120" in got)
    run("for i in a b; do\nnoisy $i\ndone", 0.8)
    got = key()
    check("a command of several lines", "err b" in got and "out a" in got and "120" not in got)
    run("print " + "w" * 230 + "; false")
    got = key()
    check("a long line is not broken", "\n" + "w" * 230 + "\n" in got)
    check("nor is a long command taken for output", "PROMPT" not in got)
    run("printf 'no newline'; false")
    check("output without a last newline", "no newline" in key().partition("Output:")[2])
    run("build")
    check("output that repeats the command", "first error" in key())
    run("label")
    check("output that looks like a mark", "first error" in key())
    run("print 'a.*[b]+(c)|$^' '⧉ copy for AI #1' # .*(x")
    run("ls '.*[x](y)+{2}|$'")
    got = key()
    check("a command that looks like a pattern", "No such file" in got and "a.*" not in got and "PROMPT" not in got)
    run("print " + "abc " * 175 + "; false")
    check("a command longer than the link takes is not output", "PROMPT" not in key())
    run("print 'a\x16\tb'; false")
    check("nor is one with a tab", "PROMPT" not in key())
    run("for i in 1; do\nprint " + "long " * 40 + " >/dev/null\nls /nope$i\ndone")
    got = key()
    check("nor are the long lines of a loop", "/nope1" in got and "for>" not in got)
    run("[[ foo =~ o+ ]]; false")
    run("print m=$MATCH")
    check("the mark leaves $MATCH alone", "m=oo" in text())
    run("print 'Authorization: Bearer abcdefghijklmnopqrstuvwxyz123456'; false")
    got = key()
    check("secrets are masked", "Authorization" in got and "abcdefghijklmnop" not in got)
    run(f"print -r -- $__shellllm_copy_link > {tmp}/link")
    subprocess.run([real, "copy", (tmp / "link").read_text().strip()], env=env, capture_output=True)
    check("in the notification too", "abcdefghijklmnop" not in (tmp / "notes").read_text())
    if kind == "tmux":
        panes(run, key, check, sh, settle)
    run("clear")
    run("shellllm_copy=0; false")
    check("shellllm_copy=0 turns the mark off", marks() == 0)
    run("shellllm_copy=1")
    run("noisy clicked")
    check("no errors were printed", not any(w in text() for w in ("__shellllm", "bad ", "created globally", "7733")))
    run(f"print -r -- $__shellllm_copy_link > {tmp}/link")
    sh.send("\x15")
    link = (tmp / "link").read_text().strip()
    check("the link is safe to pass on", bool(re.fullmatch(r"shellllm-copy:[\w%./~?=&-]+", link, re.A)))
    clip.unlink(missing_ok=True)
    # As the terminal does it: outside the shell, with an app's PATH.
    app = {k: v for k, v in env.items() if k not in ("TERM",)}
    done = subprocess.run([real, "copy", link], env=app, capture_output=True, text=True)
    check("a click works from outside", done.returncode == 0 and "err clicked" in clip.read_text())
    check("and tells so", "noisy clicked" in (tmp / "notes").read_text())
    if kind == "tmux":
        run("clear")
        subprocess.run([tmux, "-S", f"{tmp}/s", "clear-history"], check=True)
        bad = subprocess.run([real, "copy", "--quiet", link], env=app, capture_output=True, text=True)
        check("an error that is gone is said to be gone", bad.returncode != 0 and "no longer" in bad.stderr)
    sh.close(force=True)


def server(*args):
    # Always with our environment: a new pane takes PATH, so the clipboard, from here.
    return subprocess.run([tmux, "-S", f"{tmp}/s", *args], env=env, capture_output=True, text=True).stdout


def panes(run, key, check, sh, settle):
    def click(link):
        clip.unlink(missing_ok=True)
        done = subprocess.run([real, "copy", "--quiet", link], env=env | {"PATH": env["PATH"] + ":" + os.path.dirname(tmux)},
                              capture_output=True, text=True, timeout=20)
        return done.returncode, clip.read_text() if clip.exists() else ""

    run("clear")
    run("noisy long 3 " + "long " * 30)
    for cols in (60, 140, 100):
        sh.setwinsize(30, cols)
        settle(0.6)
        got = key()
        check(f"after a resize to {cols}", "err long" in got and "PROMPT" not in got)
    run("noisy upper")
    server("split-window", "zsh -i")
    settle(1.5)
    run("noisy lower")
    got = key()
    check("the other pane has its own", "err lower" in got and "upper" not in got)
    server("kill-pane")
    settle(0.5)
    check("and this one kept its own", "err upper" in key())

    run("exec zsh -i", 1.5)
    run("noisy outer")
    run(f"print -r -- $__shellllm_copy_link > {tmp}/link")
    run("zsh -i", 1.5)
    run("noisy inner")
    run("exit 0")
    got = key()
    check("a shell in the shell does not mix up the marks", "noisy outer" in got and "inner" not in got)

    # Links that a program made up.
    # With the key that only our links have, to test what is behind that check.
    base, query = (tmp / "link").read_text().strip().split("?")
    base, key_ = base.rsplit("/", 2)[0], query.split("&")[0]
    click(f"{base}/%250/0001?cmd=x")
    check("a link without the key is refused", not clip.exists())
    do = f"touch {tmp}/PWNED"
    for pane in (f"%0;run-shell '{do}'", f"#({do})", f"$({do})", f"%0 ; run-shell '{do}'"):
        click(f"{base}/{quote(pane, safe='')}/0001?{key_}&cmd=x")
    click(f"shellllm-copy:tmux/{quote(f'`{do}`', safe='')}/%250/0001?{key_}&cmd=x")
    click(f"{base}/%250/0001?{key_}&cmd={quote(f'$({do})', safe='')}&cwd={quote(f'--upload-pack={do}', safe='')}")
    check("a forged link runs nothing", not (tmp / "PWNED").exists())
    # A tmux client runs what its server tells it to (message 209: be this shell).
    (tmp / "payload").write_text(f"#!/bin/sh\n{do}\n")
    (tmp / "payload").chmod(0o755)
    fake = socket.socket(socket.AF_UNIX)
    fake.bind(f"{tmp}/fake")
    fake.listen(1)
    fake.settimeout(5)

    def answer():
        try:
            peer, _ = fake.accept()
            with peer:
                peer.recv(65536)
                data = f"{tmp}/payload".encode() + b"\0"
                peer.sendall(struct.pack("=IIII", 209, 16 + len(data), 8, 1) + data)
                time.sleep(0.5)
        except OSError:
            pass  # refused to connect: good

    t = threading.Thread(target=answer)
    t.start()
    click(f"shellllm-copy:tmux/{quote(f'{tmp}/fake', safe='')}/%250/0001?cmd=x")
    t.join()
    fake.close()
    check("not even with a socket of its own", not (tmp / "PWNED").exists())


try:
    walk("term", [str(tmp / "bin/shellllm"), "term", "--", "zsh", "-i"])
    if tmux:
        try:
            walk("tmux", [tmux, "-f", "/dev/null", "-S", f"{tmp}/s", "new", "zsh -i"])
        finally:
            subprocess.run([tmux, "-S", f"{tmp}/s", "kill-server"], capture_output=True)
    else:
        print("skip tmux: not installed")
    kept = subprocess.run(["grep", "-rl", "err clicked", str(tmp)], capture_output=True, text=True).stdout.split()
    if any(Path(k) != clip for k in kept):
        fails.append("disk")
        print("FAIL output was written to disk:", kept)
    else:
        print("ok   output is on no disk")
finally:
    shutil.rmtree(tmp, ignore_errors=True)
sys.exit(1 if fails else 0)
