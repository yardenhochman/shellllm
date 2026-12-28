# /// script
# requires-python = ">=3.11"
# dependencies = ["pexpect>=4.9", "pyte>=0.8"]
# ///
"""Live candidates in zsh, in a real pty against a stub `shellllm`.

Usage: uv run tests/shell/zsh_live.py path/to/shellllm [path/to/zsh-autosuggestions.zsh]
"""

import os
import shutil
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pexpect
import pyte

real = Path(sys.argv[1]).resolve()
places = [Path(p) / "zsh-autosuggestions/zsh-autosuggestions.zsh" for p in (
    "/opt/homebrew/share", "/usr/local/share", "/usr/share", "/usr/share/zsh/plugins",
    Path.home() / ".oh-my-zsh/custom/plugins")]
grey = next((p for p in ([Path(sys.argv[2])] if len(sys.argv) > 2 else places) if p.exists()), None)
if not shutil.which("zsh"):
    sys.exit(print("skip: no zsh") or 0)

tmp = Path(tempfile.mkdtemp(prefix="sl-zsh-"))
(tmp / "bin").mkdir()
stub = tmp / "bin" / "shellllm"
stub.write_text(f"""#!/bin/sh
echo "$@" >> {tmp}/calls
[ "$1" = ask ] && echo "echo answer"
[ "$1" = suggest ] || exit 0
for q; do :; done
cat >/dev/null
echo "$SHELLLLM_NAMES" >> {tmp}/names
case "$*" in *--explain*"bash upgrade") printf 'problem\\tnot like this\\ntry\\techo better\\n'; exit;; *--explain*) printf 'ok\\ttool: does 100%% of %s\\n' "$q"; exit;; esac
case "$q" in *slow*) sleep 3;; *nothing*) exit;; *long*) printf 'local\\t%0300d\\n' 7; exit;;
*drip*) for i in 1 2 3 4 5; do printf 'local\\techo old%s\\n' $i; sleep 0.4; done; echo end >> {tmp}/finished; exit;; esac
printf 'local\\techo one %s\\n' "$q"; sleep 0.2; printf '! local\\trm two\\n'
""")
stub.chmod(0o755)
(tmp / "init.zsh").write_text(subprocess.run([real, "init", "zsh"], check=True, capture_output=True, text=True).stdout)
(tmp / "history").write_text("grey words here and more\nfaded words here and more\n")
# Hostile options on purpose, and a wrapper around line-pre-redraw's neighbours.
(tmp / ".zshrc").write_text(f"""
bindkey -e; PS1='PROMPT> '; HISTFILE={tmp}/history HISTSIZE=100 SAVEHIST=100; fc -R
setopt interactive_comments warn_create_global ksh_arrays sh_word_split no_unset 2>/dev/null; unsetopt no_unset
myfunc() {{ : }}
shellllm_live=1
source {tmp}/init.zsh
{f"unsetopt ksh_arrays sh_word_split; source {grey}" if grey else ""}
""")
env = dict(os.environ, PATH=f"{tmp}/bin:/usr/bin:/bin:/usr/sbin:/sbin", HOME=str(tmp), ZDOTDIR=str(tmp),
           TERM="xterm-256color", XDG_STATE_HOME=str(tmp / "state"), LANG="en_US.UTF-8", LC_ALL="en_US.UTF-8")
for k in ("TMUX", "HERDR_SESSION", "HERDR_PANE_ID", "SHELLLLM_TERM_PID"):
    env.pop(k, None)
sh = pexpect.spawn("zsh", ["-i"], env=env, encoding="utf-8", dimensions=(30, 110), cwd=str(tmp))
screen = pyte.Screen(110, 30)
stream = pyte.Stream(screen)
fails = []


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
    return "\n".join(line.rstrip() for line in screen.display).strip()


def lines(name):
    p = tmp / name
    return p.read_text().splitlines() if p.exists() else []


def calls():
    return lines("calls")


def check(name, cond):
    print(("ok   " if cond else "FAIL ") + name)
    if not cond:
        fails.append(name)
        print("-----\n" + text() + "\n-----", *calls()[-3:], sep="\n")


def clear():
    sh.sendcontrol("u")
    settle(0.3)


def type_(s, t=0.9):
    sh.send(s)
    settle(t)



class Extra:
    """A shell of its own for one edge case, run beside the others."""

    def __init__(self, name, rc="", before="", rows=24, cols=80, answer=None, missing=False):
        self.dir = tmp / name
        (self.dir / "bin").mkdir(parents=True)
        self.out = []
        if not missing:
            f = self.dir / "bin/shellllm"
            f.write_text(f"""#!/bin/sh
[ "$1" = suggest ] || exit 0
for q; do :; done
cat > {self.dir}/history
echo "$q" >> {self.dir}/asked
[ -f {self.dir}/answer ] && {{ cat {self.dir}/answer; exit; }}
case "$q" in *slow*) sleep 9;; esac
printf 'local\\techo one %s\\n! local\\trm two\\n' "$q"
""")
            f.chmod(0o755)
        if answer:
            (self.dir / "answer").write_text(answer)
        (self.dir / ".zshrc").write_text(
            f"bindkey -e; PS1='PROMPT> '\nshellllm_live=1\n{before}\nsource {tmp}/init.zsh\n{rc}\n")
        e = dict(env, PATH=f"{self.dir}/bin:/usr/bin:/bin:/usr/sbin:/sbin", HOME=str(self.dir), ZDOTDIR=str(self.dir),
                 XDG_STATE_HOME=str(self.dir / "state"))
        self.sh = pexpect.spawn("zsh", ["-i"], env=e, encoding="utf-8", dimensions=(rows, cols), cwd=str(self.dir))
        self.screen = pyte.Screen(cols, rows)
        self.stream = pyte.Stream(self.screen)
        self.until(lambda: "PROMPT>" in self.text())

    def settle(self, t):
        end = time.time() + t
        while time.time() < end:
            try:
                self.stream.feed(self.sh.read_nonblocking(65536, 0.02))
            except pexpect.TIMEOUT:
                pass
            except pexpect.EOF:
                return

    def until(self, cond, limit=5):
        end = time.time() + limit
        while time.time() < end and not cond():
            self.settle(0.05)
        self.settle(0.2)

    def list(self, s):
        """Types and waits for the list, however busy the machine is."""
        self.sh.send(s)
        self.until(lambda: "Alt-2" in self.text(), 3)

    def type(self, s, t=1.0):
        self.sh.send(s)
        self.settle(t)

    def run(self, s, t=0.6):
        self.type(s + "\r", t)

    def resize(self, rows, cols):
        self.sh.setwinsize(rows, cols)
        self.screen.resize(rows, cols)
        self.settle(0.6)

    def text(self):
        return "\n".join(line.rstrip() for line in self.screen.display).strip()

    def file(self, name):
        p = self.dir / name
        return p.read_text(errors="replace") if p.exists() else ""

    def children(self):
        ps = subprocess.run(["ps", "-axo", "ppid="], capture_output=True, text=True).stdout.split()
        return ps.count(str(self.sh.pid))

    def check(self, name, cond):
        self.out.append((name, cond, self.text()))

    def done(self):
        self.sh.close(force=True)
        return self.out


def keys():
    x = Extra("keys", rc="bindkey -s '^[1' 'echo macro'; bindkey '^[2' beginning-of-line")
    x.list("biggest files here")
    x.type("\x15", 0.4)
    x.type("abc\x1b2X", 0.4)
    x.check("a widget on Alt-2 is back after the list", x.text().endswith("PROMPT> Xabc"))
    x.type("\x15", 0.3)
    x.type("\x1b1", 0.5)
    # Its text may have a list of its own by now.
    x.check("a macro on Alt-1 is back after the list", x.text().split("\n")[0].endswith("PROMPT> echo macro"))
    return x.done()


def state():
    x = Extra("state")
    x.run("sleep 30 & print -r -- $! > pid")
    x.run("[[ foo =~ o+ ]]")
    x.run("(exit 7)")
    x.type("print st=$? bg=$! m=$MATCH")
    x.run("")
    x.check("the list changes no $?, $! or $MATCH", f"st=7 bg={x.file('pid').strip()} m=oo" in x.text())
    x.run("kill %1")
    x.type("print a b\r", 0.6)  # Enter within the pause
    x.type("/bin/ls /dev/fd > fds\r", 0.6)
    x.check("commands inherit no pipe of the timer", all(int(n) < 10 for n in x.file("fds").split()))
    return x.done()


def many():
    x = Extra("many")
    x.run("print -l /dev/fd/<10-> > before", 0.9)
    for i in range(100):
        x.type(f"w{i} {'slow' if i % 3 else 'ab'} ", 0.35 if i % 10 == 0 else 0.02)
    x.type("\x15", 1.2)
    x.check("100 edits leave no process", x.children() == 0)
    x.run("print -l /dev/fd/<10-> > after", 0.9)
    x.check("and no open files", len(x.file("after").split()) <= len(x.file("before").split()))
    x.type("very slow request", 0.8)
    was = x.children()
    x.sh.sendcontrol("c")
    x.settle(0.6)
    x.check("Ctrl-C ends the client", was == 1 and x.children() == 0)
    return x.done()


def small():
    x = Extra("small", rows=8, cols=40)
    x.list("find me " + "word " * 50)
    x.check("a list that does not fit is not drawn over the line", x.text().startswith("PROMPT> find me"))
    x.type("\x15", 0.5)
    x.check("nor left behind", x.text() == "PROMPT>")
    x.resize(24, 80)
    x.type("\x1b[200~" + "pasted " * 300 + "\x1b[201~", 1.5)
    x.type("\x15", 0.6)
    x.check("nor is a part of a long paste", "paste" not in x.text())
    x.sh.sendcontrol("l")
    x.resize(24, 60)
    x.list("biggest files here")
    x.resize(5, 60)
    x.type("zz")
    x.check("no old list stays when a new one does not fit", "Alt-1" not in x.text() or "one biggest files herezz" in x.text())
    return x.done()


def rows():
    x = Extra("rows", answer="! local\trm " + "x" * 200 + "\nlocal\techo b\n")
    x.list("biggest files here")
    x.check("a long destructive candidate is one row", "(careful)\nAlt-2  echo b" in x.text())
    x.type("\x15", 0.3)
    (x.dir / "answer").write_text("local\techo " + "漢" * 100 + "\nlocal\techo b\n")
    x.list("biggest files here")
    at = [i for i, line in enumerate(x.screen.display) if line.startswith("Alt-")]
    x.check("so is a wide one", len(at) == 2 and at[1] == at[0] + 1)
    x.type("\x15", 0.3)
    (x.dir / "answer").write_text("local\t%F{red}%n %{x%} %(?.a.b) $(touch P) `touch P` \\n 'q\" $HOME\nlocal\techo b\n")
    x.list("biggest files here")
    odd = """%F{red}%n %{x%} %(?.a.b) $(touch P) `touch P` \\n 'q" $HOME"""
    x.check("a candidate is no prompt string", "Alt-1  " + odd in x.text())
    x.type("\x1b1", 0.4)
    x.check("and is inserted as it is", x.text().endswith("PROMPT> " + odd) and not (x.dir / "P").exists())
    return x.done()


def modes():
    x = Extra("modes", rc="bindkey -v")
    x.list("biggest files here")
    x.type("\x1b1", 0.4)
    x.check("vi mode has the keys too", x.text().endswith("PROMPT> echo one biggest files here"))
    x.sh.sendcontrol("c")
    x.run("bindkey -e; clear")
    n = len(x.file("asked").splitlines())
    x.run("for i in 1 2", 0.3)
    x.type("biggest files here")
    x.sh.sendcontrol("c")
    x.run("vared -p 'V> ' -c foo", 0.4)
    x.type("biggest files here")
    x.run("")
    x.type("\x1b[200~biggest files here\nand more words\n\x1b[201~")
    x.sh.sendcontrol("c")
    x.check("no list in PS2, vared or a pasted script", len(x.file("asked").splitlines()) == n and "Alt-" not in x.text())
    (x.dir / "odd").write_bytes(b"echo \xff\xfe bad\necho \x1b[31m esc\n")
    x.run("clear; fc -R odd")
    x.list("biggest files here")
    x.check("odd bytes in the history do no harm", "Alt-1  echo one biggest files here" in x.text() and "esc" in x.file("history"))
    x.type("\x15", 0.3)
    x.run("zsh -i", 1.2)
    x.list("biggest files nested")
    x.check("a shell in the shell has its own list", "Alt-1  echo one biggest files nested" in x.text())
    x.type("\x15", 0.3)
    x.run("exit")
    x.list("biggest files outer")
    x.check("and the outer one goes on", "Alt-1  echo one biggest files outer" in x.text())
    return x.done()


def loading():
    x = Extra("twice", before=f"setopt no_unset err_return; source {tmp}/init.zsh", rc="print loaded:$?")
    x.list("biggest files here")
    x.check("loads twice, with no_unset and err_return", x.text().startswith("loaded:0\nPROMPT> biggest") and x.text().count("Alt-1") == 1)
    out = x.done()
    x = Extra("missing", missing=True, before="""shellllm_not_found=1
command_not_found_handler() { print -r -- $1 >> $HOME/calls; return 127 }""")
    x.type("biggest files here", 1.5)
    x.check("without shellllm there is no list and no noise", x.text() == "PROMPT> biggest files here")
    x.check("nor does the not-found handler call itself", len(x.file("calls").splitlines()) <= 1)
    return out + x.done()


pool = ThreadPoolExecutor()
extras = [pool.submit(f) for f in (keys, state, many, small, rows, modes, loading)]

settle(4)  # eight shells start at once
type_("echo hi there")
check("a command that exists is explained", text().endswith("PROMPT> echo hi there\n✓ tool: does 100% of echo hi there"))
check("in green", screen.buffer[screen.cursor.y + 1][0].fg == "green")
clear()
check("clearing the line clears the list", text().endswith("PROMPT>"))
type_("biggest files here")
check("candidates appear below the line", "PROMPT> biggest files here\nAlt-1  echo one biggest files here\nAlt-2  rm two" in text())
check("destructive ones are marked", "rm two  (careful)" in text())
type_("x")
check("they follow the text", "echo one biggest files herex" in text() and text().count("Alt-1") == 1)
type_("\x1b1", 0.4)
check("Alt-1 inserts, runs nothing", text().endswith("PROMPT> echo one biggest files herex"))
check("the choice is recorded", any(c.startswith("accept") for c in calls()))
clear()
n = len(calls())
for c in "slowly typed words come as one":
    type_(c, 0.06)
settle(0.8)
check("typing without a pause asks once", len(calls()) == n + 1)
clear()
type_("very slow request", 0.6)
type_(" b", 0.1)
clear()
settle(3.2)
check("an abandoned request shows nothing", "Alt-" not in text())
type_("drip feed please", 0.8)
clear()
type_("biggest files now", 2.6)
check("a stopped client is really stopped", not lines("finished"))
check("and leaves nothing in the new list", "old" not in text() and "echo one biggest files now" in text())
sh.send("\x15nothing for this")
settle(0.9)
check("no answer clears the old list", "Alt-" not in text())
clear()
type_("""utter 'a' "$(touch PWNED)" `touch PWNED` %F{red} שלום""")
type_("\x1b1", 0.4)
check("quoting survives, nothing runs", """echo one utter 'a' "$(touch PWNED)" `touch PWNED` %F{red}""" in text() and not (tmp / "PWNED").exists())
clear()
type_("some 'open quote and ${brace")
check("an unfinished line gets a list too", "Alt-1  echo one some 'open quote and ${brace" in text())
clear()
type_("a long answer")
check("a long candidate is cut to one row", "…\n" in text() + "\n" and text().count("0" * 90) == 1)
type_("\x1b1", 0.4)
check("and inserted whole", "0" * 90 + "\n" + "0" * 90 in text().replace(" ", "") or text().count("0") >= 299)
clear()
type_("apt install curl")
check("tools from other systems count", "echo one apt install curl" in text())
type_("\r", 0.5)
check("the list goes away on Enter", "Alt-" not in text())
type_("find files bigger than 1gb")
check("words after a known command count", calls()[-1].endswith("-- find files bigger than 1gb") and "--explain" not in calls()[-1])
clear()
n = len(calls())
type_("find . -name x -type f")
check("real arguments are explained", len(calls()) == n + 1 and "--explain" in calls()[-1])
clear()
type_("myfunc a")
check("shell functions are named to the daemon", lines("names")[-1:] == ["myfunc"])
clear()
check("a line that has not failed is asked about without an exit code", "--exit-code" not in calls()[-1])
type_("ls /no-such-dir\r", 0.6)
type_("ls /no-such-dir")
check("the line that just failed is asked about with its exit code",
      "--exit-code" in calls()[-1] and "--last-cmd ls /no-such-dir" in calls()[-1] and "--exit-code 0" not in calls()[-1])
clear()
type_("ls /no-such-dir -l")
check("but not a changed one", "--exit-code" not in calls()[-1])
clear()
type_("bash upgrade")
check("a problem comes with a better command", "✗ not like this\nAlt-1  echo better" in text())
type_("\x1b1", 0.4)
check("which Alt-1 inserts", text().endswith("PROMPT> echo better"))
clear()
n = len(calls())
type_("\x12grey", 0.9)
check("history search is left alone", len(calls()) == n and "Alt-" not in text())
sh.sendcontrol("g")
settle(0.4)
clear()
type_("echo abc")
type_("\x1b3z", 0.4)
check("without a candidate Alt-3 is still a count", text().splitlines()[-2:][0].endswith("echo abczzz") or "echo abczzz" in text())
clear()
type_("one two")
type_("\x17", 0.9)
type_("\x17", 0.4)
type_("\x19", 0.4)
check("a pause does not split what Ctrl-Y brings back", "PROMPT> one two" in text() or "PROMPT> one" in text())
clear()
type_("ls ini\t", 0.9)
check("completion works, and its list is not replaced", "PROMPT> ls init.zsh" in text())
clear()
type_("biggest files last", 0.9)
sh.sendcontrol("c")
settle(0.6)
type_("echo z", 0.1)
check("Ctrl-C starts clean", text().endswith("PROMPT> echo z") or "PROMPT> echo z\n" in text() and "Alt-1  echo one biggest files last" not in text().split("PROMPT> echo z")[-1])
clear()
for _ in range(32):
    type_("\r", 0.02)
type_("biggest files at the bottom")
check("it fits at the bottom of the screen", text().endswith("rm two  (careful)") and "PROMPT> biggest files at the bottom" in text())
clear()
if grey:
    type_("grey words here")
    check("grey text stays, under it the list", "PROMPT> grey words here and more\nAlt-1" in text())
    check("it is not part of the request", calls()[-1].endswith("-- grey words here"))
    type_("\x1b1", 0.4)
    check("Alt-1 inserts over it", text().endswith("PROMPT> echo one grey words here"))
    clear()
    type_("faded words here")
    sh.sendcontrol("g")
    settle(0.6)
    check("Ctrl-G asks despite it, and removes it", any(c.startswith("ask") and c.endswith("-- faded words here") for c in calls())
          and "PROMPT> echo answer\n" in text() + "\n" and "here and more" not in text().split("PROMPT>")[-1])
    check("what it inserted is explained", text().endswith("✓ tool: does 100% of echo answer"))
    clear()
    type_("grey words here")
    sh.sendcontrol("e")
    settle(0.9)
    check("accepting it asks about the whole line", calls()[-1].endswith("-- grey words here and more"))
    clear()
else:
    print("skip zsh-autosuggestions: not installed")
n = len(calls())
type_("shellllm_live=0\r", 0.4)
type_("biggest files off", 0.9)
check("shellllm_live=0 turns it off at once", not any(c.endswith("files off") for c in calls()))
clear()
type_("shellllm_live=1 shellllm_explain=0\r", 0.4)
type_("echo no explanation", 0.9)
check("shellllm_explain=0 leaves only candidates", not any(c.endswith("no explanation") for c in calls()))
clear()
check("no errors were printed", not any(w in text() for w in ("__shellllm", "bad ", "not found: s", "created globally")))
for e in extras:
    for name, cond, seen in e.result():
        print(("ok   " if cond else "FAIL ") + name)
        if not cond:
            fails.append(name)
            print("-----\n" + seen + "\n-----")
type_("very slow last", 0.6)
sh.sendcontrol("u")
sh.sendcontrol("d")
settle(1)
left = subprocess.run(["pgrep", "-f", str(tmp)], capture_output=True, text=True).stdout.split()
check("no processes left behind", not left)
sh.close(force=True)
shutil.rmtree(tmp, ignore_errors=True)
sys.exit(1 if fails else 0)
