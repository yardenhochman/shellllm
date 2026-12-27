# Living-room PC setup

Installed copies of these files; edit here, then:

```sh
install -m755 contrib/pc/shellllm-model-wake ~/.local/bin/
install -m755 contrib/pc/shellllm-term ~/.local/bin/
install -m644 contrib/pc/shellllm-copy.desktop ~/.local/share/applications/ && xdg-mime default shellllm-copy.desktop x-scheme-handler/shellllm-copy
install -m644 contrib/pc/shellllm-model.service ~/.config/systemd/user/
install -m644 contrib/pc/config.toml ~/.config/shellllm/config.toml
mise x rust@1.100.1 -- cargo build --release && install -m755 target/release/shellllm ~/.local/bin/
systemctl --user daemon-reload && systemctl --user restart shellllm-model
kill $(lsof -t /run/user/1000/shellllm/sock)   # the next request starts the new daemon
```

`~/.bashrc` holds the shellllm block just before `ble-attach`, and near its top the block that starts
`shellllm-term` in Alacritty (off: `SHELLLLM_NO_TERM=1`). llama.cpp (Vulkan build b13733) is in
`~/.local/opt/llama.cpp/current`, the model in `~/.local/share/llm-models`, tldr pages in
`~/.local/share/shellllm/tldr`. The cloud tier uses the Claude Code login of this user.

Remove: `systemctl --user disable --now shellllm-model`, delete the `~/.bashrc` block and those files.
