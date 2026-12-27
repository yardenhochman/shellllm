//! Failed commands in a pane of Herdr or tmux: these keep the output in memory
//! already, so no second pty is needed around the shell. The link carries the
//! rest: `shellllm-copy:<herdr|tmux>/<session|socket>/<pane>/<id>?key=&code=&cwd=&cmd=`,
//! percent-encoded, and its own text ends in `#<id>`. `end=` is the last part of a
//! command too long for the link. `key` is what a program that prints such a link
//! does not have. See docs/DESIGN.md §16.

use std::io;
use std::process::{Command, Stdio};

use crate::paths;
use crate::term::{Failure, without_eol_mark};

const LINES: &str = "3000";
const LINES_BACK: &str = "-3000";
/// Longest prompt before a command, in bytes and without spaces.
const PROMPT_MAX: usize = 400;
const LABEL: &str = "⧉ copy for AI #";

fn decode(s: &str) -> String {
    let (mut out, mut rest) = (Vec::new(), s.as_bytes());
    while let Some((&b, tail)) = rest.split_first() {
        let hex = tail
            .get(..2)
            .filter(|_| b == b'%')
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(b));
        rest = if hex.is_some() { &tail[2..] } else { tail };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `link` is what follows the scheme. None: not a link to a pane.
pub fn fetch(link: &str) -> Option<io::Result<Failure>> {
    let (path, query) = link.split_once('?')?;
    let parts: Vec<String> = path.split('/').map(decode).collect();
    let [kind, place, pane, id] = parts.as_slice() else {
        return None;
    };
    if !is_id(id.as_bytes()) {
        return None;
    }
    // Both become arguments of a program.
    let safe = |s: &str| !s.is_empty() && !s.starts_with('-') && !s.contains(char::is_control);
    if !safe(place) || !safe(pane) {
        return None;
    }
    let argv: Vec<&str> = match kind.as_str() {
        "herdr" => vec![
            "herdr",
            "--session",
            place,
            "pane",
            "read",
            pane,
            "--source",
            "recent-unwrapped",
            "--lines",
            LINES,
        ],
        "tmux" => vec![
            "tmux",
            "-S",
            place,
            "capture-pane",
            "-pJ",
            "-S",
            LINES_BACK,
            "-t",
            pane,
        ],
        _ => return None,
    };
    let field = |name: &str| {
        query
            .split('&')
            .filter_map(|f| f.split_once('='))
            .find(|(k, _)| *k == name)
            .map(|(_, v)| decode(v))
            .unwrap_or_default()
    };
    let mut command = field("cmd");
    let end = field("end");
    let key = std::fs::read_to_string(paths::state_dir().join("link-key")).unwrap_or_default();
    if key.trim().len() < 32 || field("key") != key.trim() {
        return Some(Err(io::Error::other("that link is not from this shell")));
    }
    Some(read(&argv).and_then(|text| {
        let output = output_of(&text, id, &command, &end)
            .ok_or_else(|| io::Error::other("that error is no longer in the pane"))?;
        if !end.is_empty() {
            command.push_str(" …");
        }
        Ok(Failure {
            id: 0,
            code: field("code").parse().unwrap_or(0),
            cwd: field("cwd"),
            command,
            output,
        })
    }))
}

fn read(argv: &[&str]) -> io::Result<String> {
    // Clicked links are opened by an app, whose PATH lacks Homebrew's.
    let path = std::env::var("PATH").unwrap_or_default();
    let out = Command::new(argv[0])
        .args(&argv[1..])
        .env("PATH", format!("{path}:/opt/homebrew/bin:/usr/local/bin"))
        .stdin(Stdio::null())
        .output()?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        let why = why.lines().next().unwrap_or("no answer").trim();
        return Err(io::Error::other(format!("{}: {why}", argv[0])));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The lines between the prompt that holds `command` and the link's own line.
/// `end`: the last characters of a command that is cut off, else empty.
fn output_of(text: &str, id: &str, command: &str, end: &str) -> Option<String> {
    let mut lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    let own = format!("{LABEL}{id}");
    let last = lines.iter().rposition(|l| l.ends_with(&own))?;
    // After an unfinished line the pane joins the link to it.
    let unfinished = without_eol_mark(lines[last].strip_suffix(&own)?);
    lines.truncate(last);
    if !unfinished.is_empty() {
        lines.push(unfinished);
    }
    // Not past the failure before this one.
    let from = lines.iter().rposition(|l| is_mark(l)).map_or(0, |i| i + 1);
    let lines = &lines[from..];
    let start = after_command(lines, command, end).unwrap_or(0); // 0: scrolled away
    Some(lines[start..].join("\n").trim_matches('\n').to_string())
}

fn is_mark(line: &str) -> bool {
    line.rsplit_once(LABEL)
        .is_some_and(|(_, id)| is_id(id.as_bytes()))
}

fn is_id(id: &[u8]) -> bool {
    id.len() == 4
        && id
            .iter()
            .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
}

/// The first line after the last place where `command` was typed.
fn after_command(lines: &[&str], command: &str, end: &str) -> Option<usize> {
    // The shell's editor breaks what is wider than the pane into rows itself, and
    // shows a tab as spaces. Spaces at the breaks are lost, so none are compared.
    let bare = |s: &str| s.split_whitespace().collect::<String>();
    let rows: Vec<String> = lines.iter().map(|l| bare(l)).collect();
    // The row after the one, from `at` on, that completes `piece`.
    let ends = |at: usize, piece: &str| {
        let mut seen = String::new();
        rows[at..].iter().enumerate().find_map(|(n, r)| {
            (n == 0 || seen.len() < piece.len() + PROMPT_MAX).then(|| seen.push_str(r))?;
            seen.ends_with(piece).then_some(at + n + 1)
        })
    };
    let first = command.lines().next().unwrap_or_default().trim();
    let wanted = bare(first);
    if wanted.is_empty() {
        return None;
    }
    let cut = !end.is_empty();
    // `tool: command` is a message about it, `cd x && command` a program's echo.
    let prompt =
        |before: &str| !before.ends_with(|c: char| c.is_alphanumeric() || ":,'\"&|;+".contains(c));
    // On one row: after a prompt, and at most a right prompt after it.
    let one = |i: usize, strict: bool| {
        let found = lines[i].match_indices(first).any(|(at, _)| {
            let after = &lines[i][at + first.len()..];
            (after.is_empty() || after.starts_with("  "))
                && !(strict && !prompt(lines[i][..at].trim_end()))
        });
        found.then_some(i + 1)
    };
    // On more rows, the first of which has the prompt and the start.
    let more = |i: usize| {
        let mut seen = rows[i].clone();
        for j in i..rows.len() {
            if j > i {
                seen.push_str(&rows[j]);
            }
            let at = if cut {
                seen.find(&wanted)
            } else {
                seen.strip_suffix(wanted.as_str()).map(str::len)
            };
            if let Some(at) = at {
                return (at < rows[i].len() && prompt(&seen[..at])).then_some(j + 1);
            }
            if seen.len() > wanted.len() + PROMPT_MAX {
                break;
            }
        }
        None
    };
    let whole = !cut || command.contains('\n');
    let last = |f: &dyn Fn(usize) -> Option<usize>| (0..lines.len()).rev().find_map(f);
    let mut at = last(&|i| if whole { one(i, true) } else { None })
        .or_else(|| last(&more))
        .or_else(|| last(&|i| one(i, false)))?;
    // The other lines, with or without a prompt of their own.
    let mut others: Vec<&str> = command.lines().skip(1).collect();
    if cut {
        // Its last piece may begin on the row where the first one stopped.
        others.pop();
        for l in others {
            at = ends(at, &bare(l)).unwrap_or(at + 1).min(rows.len());
        }
        let tail = bare(end.lines().last().unwrap_or_default());
        return ends(at.saturating_sub(1), &tail).or(Some(at));
    }
    for l in others {
        at = ends(at.min(rows.len()), &bare(l))
            .unwrap_or(at + 1)
            .min(rows.len());
    }
    Some(at)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PANE: &str = "\
~ > ls /old
ls: /old: No such file or directory
⧉ copy for AI #0003

~ > echo fine
fine
~ > make all                      12:30
sh: make all
partial
make: make all
make: *** failed
⧉ copy for AI #0005
~ > for i in 1
for> do false; done
⧉ copy for AI #0006
~ > ";

    #[test]
    fn output_is_what_that_command_printed() {
        let o = |n, c| output_of(PANE, n, c, "");
        assert_eq!(
            o("0003", "ls /old").as_deref(),
            Some("ls: /old: No such file or directory")
        );
        assert_eq!(
            o("0005", "make all").as_deref(),
            Some("sh: make all\npartial\nmake: make all\nmake: *** failed")
        );
        assert_eq!(o("0006", "for i in 1\ndo false; done").as_deref(), Some(""));
        assert_eq!(o("0004", "ls"), None);
    }

    #[test]
    fn a_command_that_scrolled_away_keeps_the_rest() {
        assert_eq!(
            output_of("line 8\nline 9\n⧉ copy for AI #0001\n", "0001", "seq 9", "").as_deref(),
            Some("line 8\nline 9")
        );
    }

    #[test]
    fn a_command_wider_than_the_pane() {
        let pane = "~ > ls /some/where\n/very/far --with\nmore words\nls: no such file\n⧉ copy for AI #0001\n";
        let c = "ls /some/where/very/far --with more words";
        assert_eq!(
            output_of(pane, "0001", c, "").as_deref(),
            Some("ls: no such file")
        );
    }

    #[test]
    fn output_that_looks_like_a_prompt_or_a_mark() {
        let pane =
            "~ > make\nfirst\ncd sub && make\n⧉ copy for AI #99\nlast%   ⧉ copy for AI #0A1Z\n";
        assert_eq!(
            output_of(pane, "0A1Z", "make", "").as_deref(),
            Some("first\ncd sub && make\n⧉ copy for AI #99\nlast")
        );
    }

    #[test]
    fn a_command_cut_off_in_the_link() {
        let pane = "~ > print aaa b\nbb ccc ddd e\nee\nout ee\n⧉ copy for AI #0001\n";
        assert_eq!(
            output_of(pane, "0001", "print aaa bb", "ddd eee").as_deref(),
            Some("out ee")
        );
    }

    #[test]
    fn links_are_checked() {
        assert_eq!(decode("a%20%D7%A9%zz%"), "a ש%zz%");
        for bad in [
            "12/3",
            "sh/a/b/0001?cmd=x",
            "tmux/-x/%251/0001?cmd=x",
            "tmux/s/%251/x?cmd=x",
            "herdr/a/b/c/0001?cmd=x",
            "herdr/a/-b/0001?",
        ] {
            assert!(fetch(bad).is_none(), "{bad}");
        }
    }
}
