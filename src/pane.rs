//! Failed commands in a pane of Herdr or tmux: these keep the output in memory
//! already, so no second pty is needed around the shell. The link carries the
//! rest: `shellllm-copy:<herdr|tmux>/<session|socket>/<pane>/<n>?code=&cwd=&cmd=`,
//! percent-encoded, and its own text ends in `#<n>`. See docs/DESIGN.md §16.

use std::io;
use std::process::{Command, Stdio};

use crate::term::Failure;

const LINES: &str = "3000";
const LINES_BACK: &str = "-3000";
/// The shell cuts longer commands off in the link.
const COMMAND_MAX: usize = 500;
/// Rows one command line may take in the pane.
const ROWS_MAX: usize = 40;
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
    let id: u64 = id.parse().ok()?;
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
    let command = field("cmd");
    Some(read(&argv).and_then(|text| {
        let output = output_of(&text, id, &command)
            .ok_or_else(|| io::Error::other("that error is no longer in the pane"))?;
        Ok(Failure {
            id,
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
fn output_of(text: &str, id: u64, command: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    let own = format!("{LABEL}{id}");
    let end = lines.iter().rposition(|l| *l == own)?;
    // Not past the failure before this one.
    let from = lines[..end]
        .iter()
        .rposition(|l| l.starts_with(LABEL))
        .map_or(0, |i| i + 1);
    let first = command.lines().next().unwrap_or_default().trim();
    let cut = command.chars().count() >= COMMAND_MAX;
    // The command after a prompt, and at most a right prompt after it.
    let typed = |l: &str, strict: bool| {
        l.match_indices(first).any(|(i, _)| {
            let after = &l[i + first.len()..];
            let before = l[..i].trim_end();
            (cut || after.is_empty() || after.starts_with("  "))
                // `tool: command` is a message about it.
                && !(strict && before.ends_with(|c: char| c.is_alphanumeric() || ":,'\"".contains(c)))
        })
    };
    let find = |strict| {
        (from..end)
            .rev()
            .find(|i| !first.is_empty() && typed(lines[*i], strict))
            .map(|i| i + 1)
    };
    // The shell's editor breaks a command wider than the pane into rows itself.
    // Spaces at the breaks are lost, so none are compared.
    let bare = |s: &str| s.split_whitespace().collect::<String>();
    let wanted = bare(first);
    let find_rows = || {
        (from..end).rev().find_map(|i| {
            let mut rows = bare(lines[i]);
            (i + 1..end.min(i + ROWS_MAX)).find_map(|j| {
                rows.push_str(&bare(lines[j]));
                (!wanted.is_empty() && rows.ends_with(&wanted)).then_some(j + 1)
            })
        })
    };
    let start = match find(true).or_else(find_rows).or_else(|| find(false)) {
        Some(i) => (i + command.lines().count() - 1).min(end),
        None => from, // scrolled away by its own output
    };
    Some(lines[start..end].join("\n").trim_matches('\n').to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PANE: &str = "\
~ > ls /old
ls: /old: No such file or directory
⧉ copy for AI #3

~ > echo fine
fine
~ > make all                      12:30
sh: make all
partial
make: make all
make: *** failed
⧉ copy for AI #5
~ > for i in 1
for> do false; done
⧉ copy for AI #6
~ > ";

    #[test]
    fn output_is_what_that_command_printed() {
        let o = |n, c| output_of(PANE, n, c);
        assert_eq!(
            o(3, "ls /old").as_deref(),
            Some("ls: /old: No such file or directory")
        );
        assert_eq!(
            o(5, "make all").as_deref(),
            Some("sh: make all\npartial\nmake: make all\nmake: *** failed")
        );
        assert_eq!(o(6, "for i in 1\ndo false; done").as_deref(), Some(""));
        assert_eq!(o(4, "ls"), None);
    }

    #[test]
    fn a_command_that_scrolled_away_keeps_the_rest() {
        assert_eq!(
            output_of("line 8\nline 9\n⧉ copy for AI #1\n", 1, "seq 9").as_deref(),
            Some("line 8\nline 9")
        );
    }

    #[test]
    fn a_command_wider_than_the_pane() {
        let pane = "~ > ls /some/where\n/very/far --with\nmore words\nls: no such file\n⧉ copy for AI #1\n";
        let c = "ls /some/where/very/far --with more words";
        assert_eq!(output_of(pane, 1, c).as_deref(), Some("ls: no such file"));
    }

    #[test]
    fn links_are_checked() {
        assert_eq!(decode("a%20%D7%A9%zz%"), "a ש%zz%");
        for bad in [
            "12/3",
            "sh/a/b/1?cmd=x",
            "tmux/-x/%251/1?cmd=x",
            "tmux/s/%251/x?cmd=x",
            "herdr/a/b/c/1?cmd=x",
            "herdr/a/-b/1?",
        ] {
            assert!(fetch(bad).is_none(), "{bad}");
        }
    }
}
