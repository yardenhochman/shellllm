//! "Does this tool have that command?" Small models explain `codex upgrade` as if
//! it existed, so the word after the tool is looked up first: in the tool's own
//! list for the few tools below, otherwise in tldr and man pages, which can only
//! confirm. What was typed is never run; only `<tool> [command] --help` of a tool
//! in `LISTS` is, because an unknown program may ignore `--help` and do its work.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::process::Command;

use super::flags::ManPages;
use crate::installed::UPDATES_OTHERS;
use crate::knowledge::Tldr;

const TIMEOUT: Duration = Duration::from_millis(2000);
/// The daemon outlives upgrades of the tools, plugins and git aliases.
const FRESH: Duration = Duration::from_secs(300);

/// Tools that print every command they have, and how to ask. Not here: tools that
/// also run scripts or tasks by name (npm, pnpm, just, mise), and ones with
/// unlisted short names.
const LISTS: &[(&str, &[&str])] = &[
    ("brew", &["commands", "--quiet", "--include-aliases"]),
    ("cargo", &["--list"]),
    ("claude", HELP),
    ("codex", HELP),
    ("docker", HELP),
    ("fnm", HELP),
    ("gh", HELP),
    ("git", &["--list-cmds=main,others,alias,nohelpers"]),
    ("helm", HELP),
    ("herdr", HELP),
    ("kubectl", HELP),
    ("rustup", HELP),
    ("uv", HELP),
];
const HELP: &[&str] = &["--help"];

/// Words people swap, that no edit distance finds.
const SAME: &[&[&str]] = &[
    &["update", "upgrade", "self-update"],
    &["remove", "uninstall", "delete", "rm"],
    &["list", "ls"],
    &["add", "install"],
    &["show", "view", "info", "get"],
];

/// The commands one tool (or one of its commands) has.
#[derive(Debug, Default, PartialEq)]
struct Listing {
    /// (name, what it does)
    commands: Vec<(String, String)>,
    /// `codex [PROMPT]`: a word that is no command is text for the tool.
    text: Option<Text>,
    /// As printed, to recognise it.
    raw: String,
}

#[derive(Debug, Clone, PartialEq)]
struct Text {
    name: String,
    /// A second word is an error.
    single: bool,
}

#[derive(Debug, PartialEq)]
pub enum Found {
    /// Nothing to check: no word that could be a command.
    Nothing,
    /// It exists; what it does, when the tool says so.
    Known(Option<String>),
    /// Not known to exist, and not known to be wrong.
    Unsure,
    /// The tool takes the word as its prompt or the like.
    Text(String),
    Missing {
        /// `gh pr`
        tool: String,
        word: String,
        better: Option<String>,
    },
}

fn plain(w: &str) -> bool {
    w.starts_with(|c: char| c.is_ascii_lowercase())
        && w.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// What `tool` takes besides commands, from its usage lines.
fn takes_text(path: &[&str], help: &str) -> Option<Text> {
    let mut usage = help
        .lines()
        .skip_while(|l| !l.to_lowercase().starts_with("usage"));
    let first = usage.next()?;
    let first = first.split_once(':').map_or("", |(_, rest)| rest);
    let rest = usage.take_while(|l| l.starts_with(char::is_whitespace));
    for line in std::iter::once(first).chain(rest) {
        let mut words = line.split_whitespace();
        if !path.iter().all(|p| words.next() == Some(p)) {
            continue;
        }
        while let Some(w) = words.next() {
            let name = w.trim_matches(|c: char| !c.is_alphanumeric());
            let kind = name.to_lowercase();
            if w.trim_start_matches('[').starts_with('-') {
                if !w.ends_with(']') {
                    words.next(); // the option's value
                }
            } else if !w.starts_with(['[', '<']) {
                break; // another command's own usage
            } else if !kind.contains("command")
                && !["options", "flags", "args", "arguments"].contains(&kind.as_str())
            {
                return Some(Text {
                    // clap refuses a second word and writes [PROMPT]; others write [prompt].
                    single: !w.contains("...") && name.chars().all(|c| !c.is_lowercase()),
                    name: kind,
                });
            }
        }
    }
    None
}

/// Reads `Commands:` sections of clap, cobra and commander help.
fn parse_help(path: &[&str], help: &str) -> Listing {
    let mut entries: Vec<(&str, String)> = Vec::new();
    let (mut inside, mut indent) = (false, 0);
    for l in help.lines() {
        let text = l.trim_start();
        if text.is_empty() {
            continue;
        }
        let depth = l.len() - text.len();
        if depth == 0 {
            let lower = text.trim_end().to_lowercase();
            // `Commands:`, `CORE COMMANDS`, `Basic Commands (Beginner):`
            inside = lower.contains("commands")
                && lower.len() < 60
                && (lower.ends_with(':') || !text.contains(|c: char| c.is_lowercase()));
            indent = 0;
            continue;
        }
        if !inside {
            continue;
        }
        if indent == 0 {
            indent = depth;
        }
        if depth > indent {
            // The rest of a description, or one that had no room beside the name.
            if let Some((_, about)) = entries.last_mut() {
                *about = format!("{about} {}", text.trim_end());
            }
            continue;
        }
        // `herdr update   Download...`: some repeat the tool.
        let own = format!("{} ", path.join(" "));
        let entry = text.strip_prefix(&own).unwrap_or(text);
        let (names, about) = entry.split_once("  ").unwrap_or((entry, ""));
        entries.push((names, about.trim().to_string()));
    }
    let mut commands = Vec::new();
    for (names, about) in &entries {
        let mut about = about.trim();
        let first = names.split_whitespace().next().unwrap_or_default();
        let mut all: Vec<&str> = first.trim_end_matches([':', '*', ',']).split('|').collect();
        if let Some((before, aliases)) = about.split_once("[aliases: ") {
            about = before.trim();
            all.extend(aliases.trim_end_matches(']').split(", "));
        }
        for name in all.into_iter().filter(|n| plain(n)) {
            commands.push((name.to_string(), about.trim_end_matches('.').to_string()));
        }
    }
    Listing {
        commands,
        text: takes_text(path, help),
        raw: help.to_string(),
    }
}

/// One name a line; what `cargo --list` says after it is what it does.
fn parse_names(text: &str) -> Listing {
    let commands = text
        .lines()
        .filter(|l| !l.ends_with(':'))
        .filter_map(|l| {
            let l = l.trim();
            let (name, about) = l.split_once(' ').unwrap_or((l, ""));
            plain(name).then(|| (name.to_string(), about.trim().to_string()))
        })
        .collect();
    Listing {
        commands,
        text: None,
        raw: text.to_string(),
    }
}

/// Edits between two words; a swap of neighbours is one.
fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut d = vec![vec![0; b.len() + 1]; a.len() + 1];
    for i in 0..=a.len() {
        for j in 0..=b.len() {
            d[i][j] = if i == 0 || j == 0 {
                i + j
            } else {
                let change = usize::from(a[i - 1] != b[j - 1]);
                let mut n = (d[i - 1][j] + 1)
                    .min(d[i][j - 1] + 1)
                    .min(d[i - 1][j - 1] + change);
                if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                    n = n.min(d[i - 2][j - 2] + 1);
                }
                n
            };
        }
    }
    d[a.len()][b.len()]
}

impl Listing {
    fn about(&self, word: &str) -> Option<&str> {
        let (_, about) = self.commands.iter().find(|(n, _)| n == word)?;
        Some(about)
    }

    fn nearest(&self, word: &str) -> Option<String> {
        let group = SAME.iter().find(|g| g.contains(&word));
        if let Some(same) = group.and_then(|g| g.iter().find(|w| self.about(w).is_some())) {
            return Some(same.to_string());
        }
        // Where any word is welcome, `hello` is not a mistyped `help`.
        let max = if word.len() < 5 || self.text.is_some() {
            1
        } else {
            2
        };
        self.commands
            .iter()
            .map(|(n, _)| (distance(word, n), n))
            .filter(|(d, n)| *d <= max && n.len() > 2)
            .min_by_key(|(d, _)| *d)
            .map(|(_, n)| n.clone())
    }

    /// `rest` starts with the word in question. `open`: the last word is still being typed.
    fn judge(&self, tool: &str, rest: &[String], open: bool) -> Found {
        let word = rest[0].as_str();
        if let Some(about) = self.about(word) {
            return Found::Known((!about.is_empty()).then(|| about.to_string()));
        }
        if open && rest.len() == 1 && self.commands.iter().any(|(n, _)| n.starts_with(word)) {
            return Found::Unsure;
        }
        let better = self.nearest(word);
        if let Some(text) = &self.text
            && better.is_none()
        {
            let more = rest[1..].iter().any(|w| plain(w));
            if !(text.single && more) {
                return Found::Text(text.name.clone());
            }
        }
        Found::Missing {
            tool: tool.to_string(),
            word: word.to_string(),
            better,
        }
    }
}

/// stdout, and whether it succeeded.
async fn run(tool: &str, args: &[&str], cwd: &str) -> Option<(String, bool)> {
    let child = Command::new(tool)
        .args(args)
        .current_dir(cwd)
        .env("HOMEBREW_NO_AUTO_UPDATE", "1")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let out = tokio::time::timeout(TIMEOUT, child.wait_with_output())
        .await
        .ok()?
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    Some((text, out.status.success()))
}

type Cached = (Instant, Option<Arc<Listing>>);

#[derive(Default)]
pub struct Subcommands {
    cache: Mutex<HashMap<String, Cached>>,
}

impl Subcommands {
    async fn listing(&self, path: &[&str], args: &[&str], cwd: &str) -> Option<Arc<Listing>> {
        // git has aliases per repository.
        let place = if path[0] == "git" { cwd } else { "" };
        let key = format!("{}\0{place}", path.join(" "));
        if let Some((at, l)) = self.cache.lock().unwrap().get(&key)
            && at.elapsed() < FRESH
        {
            return l.clone();
        }
        let all: Vec<&str> = path[1..].iter().chain(args).copied().collect();
        let (text, ok) = run(path[0], &all, cwd).await?;
        let l = if args == HELP {
            parse_help(path, &text)
        } else {
            parse_names(&text)
        };
        let l = (ok && !l.commands.is_empty()).then(|| Arc::new(l));
        let entry = (Instant::now(), l.clone());
        self.cache.lock().unwrap().insert(key, entry);
        l
    }

    /// Commands that a tool does not list still have help of their own.
    async fn hidden(&self, path: &[&str], word: &str, listing: &Listing, cwd: &str) -> bool {
        let args: Vec<&str> = path[1..].iter().copied().chain([word, "--help"]).collect();
        match run(path[0], &args, cwd).await {
            Some((text, ok)) => ok && text != listing.raw,
            None => true, // too slow to tell
        }
    }

    /// Looks up the command in `words` (`gh pr lst`), and the one under it.
    pub async fn find(
        &self,
        words: &[String],
        open: bool,
        cwd: &str,
        tldr: &Tldr,
        man: &ManPages,
    ) -> Found {
        let Some(word) = words.get(1).filter(|w| plain(w)) else {
            return Found::Nothing;
        };
        let tool = words[0].as_str();
        let list = LISTS.iter().find(|(t, _)| *t == tool);
        if let Some((_, args)) = list
            && let Some(top) = self.listing(&[tool], args, cwd).await
        {
            let found = self.checked(&[tool], &top, &words[1..], open, cwd).await;
            let deeper = words.get(2).is_some_and(|w| plain(w)) && *args == HELP;
            if !matches!(found, Found::Known(_)) || !deeper {
                return found;
            }
            let path = [tool, word];
            return match self.listing(&path, HELP, cwd).await {
                Some(sub) => self.checked(&path, &sub, &words[2..], open, cwd).await,
                None => found, // it has no commands: the word is an argument
            };
        }
        if tldr.has_command(tool, word) || man.exists(&format!("{tool}-{word}")).await {
            Found::Known(None)
        } else if list.is_some() || tldr.has_commands(tool) {
            Found::Unsure
        } else {
            Found::Nothing
        }
    }

    async fn checked(
        &self,
        path: &[&str],
        listing: &Listing,
        rest: &[String],
        open: bool,
        cwd: &str,
    ) -> Found {
        let found = listing.judge(&path.join(" "), rest, open);
        let absent = matches!(found, Found::Missing { .. } | Found::Text(_));
        // git and brew list everything.
        let complete = matches!(path[0], "git" | "brew" | "cargo");
        if absent && !complete && self.hidden(path, &rest[0], listing, cwd).await {
            return Found::Known(None);
        }
        found
    }
}

/// `line` with `word` after `tool` replaced, when it is clear which word that is.
pub fn corrected(line: &str, tool: &str, word: &str, better: &str) -> Option<String> {
    let last = tool.rsplit(' ').next()?;
    let mut spots = line.match_indices(word).filter(|(i, _)| {
        line[..*i].ends_with(char::is_whitespace)
            && line[..*i].trim_end().ends_with(last)
            && !line[i + word.len()..].starts_with(|c: char| !c.is_whitespace() && c != ';')
    });
    let (at, _) = spots.next()?;
    if spots.next().is_some() {
        return None;
    }
    let after = &line[at + word.len()..];
    // `codex upgrade today`: a tool that updates itself takes no names.
    let itself = better.ends_with("update") || better == "upgrade";
    let words_only = after.split_whitespace().all(plain);
    let after = if itself && words_only && !tool.contains(' ') && !UPDATES_OTHERS.contains(&tool) {
        ""
    } else {
        after
    };
    Some(format!("{}{better}{after}", &line[..at]).trim_end().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODEX: &str = "Codex CLI

Usage: codex [OPTIONS] [PROMPT]
       codex [OPTIONS] <COMMAND> [ARGS]

Commands:
  exec     Run Codex non-interactively [aliases: e]
  update   Update Codex to the latest version
  resume   Resume a previous interactive session (picker by default; use --last to continue
           the most recent)

Arguments:
  [PROMPT]
          Optional user prompt
";
    const GH: &str = "Work with pull requests.

USAGE
  gh pr <command> [flags]

GENERAL COMMANDS
  create:        Create a pull request
  list:          List pull requests in a repository

FLAGS
  -R, --repo [HOST/]OWNER/REPO   Select another repository
";
    const CLAUDE: &str = "Usage: claude [options] [command] [prompt]

Options:
  --ide        Connect

Commands:
  mcp                       Configure servers
  add [options] <name> <commandOrUrl> [args...]
      Add an MCP server
  update|upgrade            Check for updates and install if
                            available
";

    fn words(s: &str) -> Vec<String> {
        s.split(' ').map(String::from).collect()
    }

    fn missing(tool: &str, word: &str, better: Option<&str>) -> Found {
        Found::Missing {
            tool: tool.into(),
            word: word.into(),
            better: better.map(String::from),
        }
    }

    #[test]
    fn a_command_that_a_tool_with_a_prompt_lacks() {
        let l = parse_help(&["codex"], CODEX);
        let names: Vec<_> = l.commands.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["exec", "e", "update", "resume"]);
        let judge = |s: &str, open| l.judge("codex", &words(s), open);
        for line in ["upgrade today", "upgrade"] {
            let want = missing("codex", "upgrade", Some("update"));
            assert_eq!(judge(line, true), want, "{line}");
        }
        assert_eq!(judge("up", true), Found::Unsure);
        assert_eq!(judge("hello", false), Found::Text("prompt".into()));
        // Two words are an error there.
        let want = missing("codex", "explain", None);
        assert_eq!(judge("explain this", false), want);
        let about = "Update Codex to the latest version".to_string();
        assert_eq!(judge("update", true), Found::Known(Some(about)));
    }

    #[test]
    fn help_of_cobra_and_commander() {
        let gh = parse_help(&["gh", "pr"], GH);
        assert_eq!(gh.text, None);
        assert_eq!(gh.commands.len(), 2);
        let want = missing("gh pr", "lst", Some("list"));
        assert_eq!(gh.judge("gh pr", &words("lst"), true), want);

        let claude = parse_help(&["claude"], CLAUDE);
        let resume = claude.judge("claude", &words("resume"), false);
        assert_eq!(resume, Found::Text("prompt".into()));
        assert_eq!(claude.about("add"), Some("Add an MCP server"));
        assert_eq!(
            claude.about("upgrade"),
            Some("Check for updates and install if available")
        );
    }

    #[test]
    fn usage_says_what_else_it_takes() {
        let text = |p: &[&str], s: &str| takes_text(p, s).map(|t| (t.name, t.single));
        let prompt = |single| Some(("prompt".to_string(), single));
        assert_eq!(text(&["codex"], CODEX), prompt(true));
        assert_eq!(text(&["uv"], "Usage: uv [OPTIONS] <COMMAND>\n"), None);
        let herdr = "Usage: herdr [options]\n  herdr --session <name> [options]\n  herdr session attach <name>\n";
        assert_eq!(text(&["herdr"], herdr), None);
        assert_eq!(text(&["x"], "Usage: x [options] [prompt]\n"), prompt(false));
    }

    #[test]
    fn the_correction_touches_one_word() {
        let c = |l, t, w, b| corrected(l, t, w, b);
        let is = |s: &str| Some(s.to_string());
        assert_eq!(
            c("codex upgrade today", "codex", "upgrade", "update"),
            is("codex update")
        );
        assert_eq!(
            c("brew updgrade codex", "brew", "updgrade", "upgrade"),
            is("brew upgrade codex")
        );
        assert_eq!(
            c("gh pr lst --state open", "gh pr", "lst", "list"),
            is("gh pr list --state open")
        );
        assert_eq!(c("git pusj; git pusj", "git", "pusj", "push"), None);
        assert_eq!(c("g pusj", "git", "pusj", "push"), None);
    }

    #[test]
    fn edits() {
        assert_eq!(distance("pusj", "push"), 1);
        assert_eq!(distance("stauts", "status"), 1);
        assert_eq!(distance("upgrade", "update"), 3);
    }
}
