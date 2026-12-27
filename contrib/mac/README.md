# Work Mac setup (Apple Silicon, zsh)

Installed copies of these files; edit here, then:

```sh
cargo build --release && install -m755 target/release/shellllm ~/.local/bin/
mkdir -p ~/.config/shellllm && install -m644 contrib/mac/config.toml ~/.config/shellllm/config.toml
sed "s|@HOME@|$HOME|g" contrib/mac/com.shellllm.model.plist > ~/Library/LaunchAgents/com.shellllm.model.plist
launchctl bootout gui/$UID/com.shellllm.model 2>/dev/null; sleep 2
launchctl bootstrap gui/$UID ~/Library/LaunchAgents/com.shellllm.model.plist
kill $(lsof -t "${TMPDIR%/}/shellllm-$UID/sock")   # the next request starts the new daemon
```

llama.cpp (the macOS arm64 release b13551, Metal) is in `~/.local/opt/llama.cpp/current`, the model in
`~/.local/share/llm-models`, tldr pages in `~/.local/share/shellllm/tldr`. The cloud tier uses the Claude Code
login of this user. The model listens on 127.0.0.1 only and logs warnings to `~/Library/Logs/shellllm-model.log`.
It frees its memory after 15 idle minutes and is back in under a second while macOS still caches the file, so there
is no wake script as on the PC; the first load after a boot took half a minute.

In `~/.zshrc`, after the plugins and `compinit`:

```sh
shellllm_live=1
shellllm_not_found=1
# Where Herdr, or a terminal, keeps Option+digit for itself: Option+Shift+1..4.
shellllm_live_keys=('^[!' '^[@' '^[#' '^[$')
shellllm_live_label='⌥⇧'
eval "$(shellllm init zsh)"
```

Option must send Esc (WezTerm: the left one does). "Copy for AI" works inside Herdr and tmux: Option+E, or a click
on the link when the terminal hands `shellllm-copy:` links over. WezTerm:

```lua
wezterm.on("open-uri", function(_, _, uri)
	if uri:match("^shellllm%-copy:[%w%%%._~/?=&%-]+$") then
		wezterm.background_child_process({ os.getenv("HOME") .. "/.local/bin/shellllm", "copy", uri })
		return false
	end
end)
```

Outside a multiplexer the shell has to run in `shellllm term -- zsh`.

Remove: `launchctl bootout gui/$UID/com.shellllm.model`, then delete the plist, the `~/.zshrc` block and those files.
