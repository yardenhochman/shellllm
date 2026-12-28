# shellllm zsh integration. Install with `shellllm install zsh`, or add to .zshrc:
#   eval "$(shellllm init zsh)"
#
#   Ctrl-G          translate the buffer into a command (empty buffer after a
#                   failure: fix the last command)
#   ?? <request>    same, from the prompt; the answer lands in the next buffer.
#                   Quote requests containing > | ; & ( ) ' - the shell parses them.
#   ??              (no args) fix the last failed command
#
#   Alt-1..4        insert a candidate from the live list (shellllm_live=1)
#   Alt-e           copy the last failed command and its output for an AI chat
#
# Options (keys and labels: set before loading):
#   shellllm_key='^[g'       rebind
#   shellllm_live=1          while typing: candidates below the line, and what a
#                            known command will do. Local models only.
#   shellllm_explain=0       candidates only, no explanations
#   shellllm_live_keys=('^[1' '^[2' '^[3' '^[4')   keys for the candidates, and
#   shellllm_live_label='Alt-'                     how the list calls them
#   shellllm_copy=0          no "copy for AI" link after a failure
#   shellllm_copy_key='^[e'  rebind
#   shellllm_not_found=1     on "command not found", ask for a fix, print it, and
#                            let Ctrl-G on the empty prompt insert it. Sends the
#                            failed line + context to the model.
# Nothing generated is ever executed: it only goes into the buffer.

if [[ -o interactive ]]; then

zmodload zsh/parameter
autoload -Uz add-zsh-hook

# Where the not-found handler leaves its suggestion. A file, because zsh runs
# the handler in a subshell. In a user-owned directory, not shared /tmp.
typeset -g __shellllm_stash="${XDG_STATE_HOME:-$HOME/.local/state}/shellllm/suggestion-zsh-$$"
command rm -f -- $__shellllm_stash

# Every function, and the load-time code below, runs under `emulate -L zsh`:
# user options (ksh_arrays, sh_word_split, warn_create_global, ...) must not
# change how this code runs.

__shellllm_is_ours() {
  emulate -L zsh
  local MATCH MBEGIN MEND match mbegin mend
  [[ $1 =~ '^[[:space:]]*\?\?([[:space:]]|$)' ]]
}

# Without this check a missing binary would call the not-found handler, which
# would call the binary.
__shellllm_have() {
  emulate -L zsh
  (( ${+commands[shellllm]} )) && return 0
  [[ -n ${1-} ]] || print -ru2 -- "shellllm: not found in PATH"
  return 1
}

__shellllm_preexec() {
  emulate -L zsh
  typeset -g __shellllm_cur_cmd=$1
  # A new command starts: any not-found suggestion is stale now.
  command rm -f -- $__shellllm_stash
  # `??` itself must not become "the last command" that fix mode repairs.
  __shellllm_is_ours $1 || typeset -g __shellllm_pending=$1
}

__shellllm_precmd() {
  local st=$?
  emulate -L zsh
  (( ${+__shellllm_pending} )) || return 0
  typeset -g __shellllm_status=$st __shellllm_last_cmd=$__shellllm_pending
  unset __shellllm_pending
}

add-zsh-hook preexec __shellllm_preexec
add-zsh-hook precmd __shellllm_precmd

# $1 exit code, $2 last command, rest: request words (none = fix mode).
__shellllm_ask() {
  emulate -L zsh
  __shellllm_have || return 127
  local code=$1 last=$2
  shift 2
  # $history lists newest first, which is what --history-stdin wants.
  print -rNC1 -- "${(@)${(@v)history}[1,10]}" |
    SHELLLLM_ALIASES=$(alias) command shellllm ask --shell zsh --shell-version $ZSH_VERSION --cwd $PWD \
      --exit-code $code --last-cmd "$last" --session zsh:$$ --history-stdin -- "$@"
}

__shellllm_widget() {
  emulate -L zsh
  local code=${__shellllm_status:-0} out err errfile
  if [[ -z ${BUFFER//[[:space:]]/} ]]; then
    # A suggestion from the not-found handler is ready: insert, no request.
    if [[ -s $__shellllm_stash ]]; then
      BUFFER=$(<$__shellllm_stash) POSTDISPLAY=
      CURSOR=${#BUFFER}
      command rm -f -- $__shellllm_stash
      return
    fi
    # Empty buffer: "fix the last command" if it failed (US4), else nothing to do.
    (( code )) || return 0
  fi
  zle -R "shellllm: ..."
  errfile=$(command mktemp) || return
  out=$(__shellllm_ask $code "${__shellllm_last_cmd-}" "$BUFFER" 2>$errfile)
  local st=$?
  err=$(<$errfile)
  command rm -f -- $errfile
  if (( st == 0 )) && [[ -n $out ]]; then
    # zsh-autosuggestions does not see this widget: its grey text would stay.
    BUFFER=$out POSTDISPLAY=
    CURSOR=${#BUFFER}
    zle -R -c
  elif (( st != 130 )); then
    zle -M -- "${err:-shellllm: exit $st}"
  fi
}
zle -N __shellllm_widget

__shellllm_qq() {
  emulate -L zsh
  if (( $# == 0 && ${__shellllm_status:-0} == 0 )); then
    print -u2 "usage: ?? <what you want to do>   (no args: fix the last failed command)"
    return 2
  fi
  local out
  out=$(__shellllm_ask ${__shellllm_status:-0} "${__shellllm_last_cmd-}" "$@") || return 1
  [[ -n $out ]] || return 1
  print -rz -- $out
}
# An alias, so that noglob applies and `??` is not taken as a glob pattern.
alias '??'='noglob __shellllm_qq'

# Keep any existing not-found handler, then optionally suggest.
() {
  emulate -L zsh
  if (( ${+functions[command_not_found_handler]} && ! ${+functions[__shellllm_orig_cnf]} )) &&
    [[ $functions[command_not_found_handler] != *__shellllm* ]]; then
    functions[__shellllm_orig_cnf]=$functions[command_not_found_handler]
  fi
}
command_not_found_handler() {
  local st=127
  if (( ${+functions[__shellllm_orig_cnf]} )); then
    __shellllm_orig_cnf "$@"
    st=$?
  else
    print -ru2 -- "zsh: command not found: $1"
  fi
  # Here, not first: the user's own handler keeps their options.
  emulate -L zsh
  [[ ${shellllm_not_found:-0} != 0 ]] || return $st
  local line=${__shellllm_cur_cmd:-"$*"} out
  __shellllm_is_ours $line || ! __shellllm_have quiet && return $st
  out=$(__shellllm_ask 127 $line) || return $st
  [[ -n $out ]] || return $st
  command mkdir -p -m 700 -- ${__shellllm_stash:h} && print -r -- $out >| $__shellllm_stash || return $st
  print -ru2 -- "shellllm: $out   (Ctrl-G to insert)"
  return $st
}

# --- live candidates ---
# A pause in the typing starts `shellllm suggest` with its output on a pipe that
# zle watches (`zle -F`). The list is drawn as a completion explanation: that is
# the only place below the line that takes colours and leaves BUFFER, and the grey
# text zsh-autosuggestions keeps in POSTDISPLAY, alone.

__shellllm_live_exists() {
  emulate -L zsh
  # macOS has a Java tool named apt, which is never what anyone means.
  [[ $1 == apt && ${commands[apt]-} == /usr/bin/apt && $OSTYPE == darwin* ]] &&
    (( ! ${+aliases[apt]} && ! ${+functions[apt]} )) && return 1
  builtin whence -- $1 >/dev/null
}

# Asks for an explanation instead? The line starts with a command that exists.
__shellllm_live_known() {
  emulate -L zsh
  local IFS=$' \t\n'
  local -a w=(${=1})
  [[ ${shellllm_explain:-1} != 0 ]] && (( $#w )) && [[ $w[1] != '??' ]] && __shellllm_live_exists $w[1]
}

# Worth asking about? Unknown first word (a sentence, a typo, a tool from another
# system), or a known one followed by plain words ("find files bigger than 1gb").
__shellllm_live_wants() {
  emulate -L zsh
  local IFS=$' \t\n'
  local -a w=(${=1})
  (( $#w >= 2 )) || return 1
  [[ $w[1] == *[=/\$\(\{]* || $w[1] == '#'* || $w[1] == '??' ]] && return 1
  __shellllm_live_exists $w[1] || return 0
  local rest="${w[2,-1]}"
  (( $#w >= 4 )) && [[ $rest != *[\|\;\<\>\$\*\&/=]* && " $rest" != *' -'* ]]
}

# Stops the running client: closing its connection cancels the generation.
__shellllm_live_stop() {
  emulate -L zsh
  (( ${__shellllm_live_fd:-0} )) || return 0
  zle -F $__shellllm_live_fd
  # Its pipe is open, so the pid is still its own.
  builtin kill $__shellllm_live_pid 2>/dev/null
  exec {__shellllm_live_fd}<&-
  __shellllm_live_fd=0
}

# The keys are ours only while there are candidates: Alt-digit is a count otherwise.
__shellllm_live_bind() {
  emulate -L zsh
  local map
  local -i n
  # Old bindings are kept as the commands that `bindkey -L` prints: widgets or text.
  for map in emacs viins; do
    for n in {1..$#__shellllm_live_keys}; do
      if (( n <= $#__shellllm_live_cmds )); then
        (( ${+__shellllm_live_old[$map:$n]} )) && continue
        __shellllm_live_old[$map:$n]=$(bindkey -L -M $map -- $__shellllm_live_keys[n])
        bindkey -M $map $__shellllm_live_keys[n] __shellllm_live_take-$n
      elif (( ${+__shellllm_live_old[$map:$n]} )); then
        eval $__shellllm_live_old[$map:$n]
        unset "__shellllm_live_old[$map:$n]"
      fi
    done
  done
}

__shellllm_live_clear() {
  emulate -L zsh
  __shellllm_live_cmds=()
  __shellllm_live_bind
  (( $#__shellllm_live_list )) || return 0
  __shellllm_live_list=()
  zle -Rc
}

# Room for $1 rows below the line? The width of the prompt is not known: two rows.
# Where the list does not fit, zsh asks before it lists, or draws over the line.
__shellllm_live_fits() {
  emulate -L zsh
  local text=$BUFFER$POSTDISPLAY
  (( LINES > $1 + 3 + ${(m)#text} / COLUMNS ))
}

# zsh-autosuggestions remembers the number of its last pipe after closing it, and
# closes that number again before its next one. Ours must not be that number.
__shellllm_live_move() {
  emulate -L zsh
  [[ ${(P)1} == "${_ZSH_AUTOSUGGEST_ASYNC_FD-}" ]] || return 0
  local -i new
  exec {new}<&${(P)1}
  eval "exec {$1}<&-" # a name of ours
  typeset -gi $1=$new
}

# Calls __shellllm_live_tick in $1 hundredths of a second.
__shellllm_live_wait() {
  emulate -L zsh
  exec {__shellllm_live_timer}< <(zselect -t $1)
  __shellllm_live_move __shellllm_live_timer
  __shellllm_live_due=$(( EPOCHREALTIME + $1 / 100.0 ))
  zle -F -w $__shellllm_live_timer __shellllm_live_tick
}

# Before every redraw. Must stay cheap: no forks except the first timer.
__shellllm_live_watch() {
  emulate -L zsh
  [[ ${shellllm_live:-0} != 0 && $BUFFER != "$__shellllm_live_seen" ]] || return 0
  [[ $CONTEXT == start ]] && (( ! ${ISEARCHMATCH_ACTIVE:-0} )) || return 0
  __shellllm_live_seen=$BUFFER
  __shellllm_live_stop
  # A completion has its own list there, and drawing ends a menu.
  if ! __shellllm_have quiet || ! __shellllm_live_fits $(( $#__shellllm_live_list + 1 )) ||
    [[ $BUFFER == *$'\n'* || $LASTWIDGET == *(complet|menu|list-choices)* ]] ||
    ! { __shellllm_live_wants $BUFFER || __shellllm_live_known $BUFFER }; then
    __shellllm_live_at=0
    __shellllm_live_clear
    return 0
  fi
  __shellllm_live_at=$EPOCHREALTIME
  # One timer at a time: it looks at the clock when it fires.
  # One that is long overdue was closed by somebody else.
  (( __shellllm_live_timer && EPOCHREALTIME < __shellllm_live_due + 1 )) || __shellllm_live_wait 30
}

__shellllm_live_tick() {
  emulate -L zsh
  zle -F $1
  local -i fd=$1
  exec {fd}<&-
  (( fd == __shellllm_live_timer )) || return 0
  __shellllm_live_timer=0
  # Nothing to ask, or another program (a menu, a search) has the keys now.
  (( __shellllm_live_at )) && [[ $BUFFER == "$__shellllm_live_seen" ]] || return 0
  local -i left=$(( 30 - (EPOCHREALTIME - __shellllm_live_at) * 100 ))
  if (( left > 1 )); then
    __shellllm_live_wait $left
    return 0
  fi
  __shellllm_live_at=0
  local text=$BUFFER w IFS=$' \t\n'
  local -a flag names
  if ! __shellllm_live_wants $text; then
    flag=(--explain)
    # The line that just failed gets no check mark.
    [[ $text != "${__shellllm_last_cmd-}" ]] ||
      flag+=(--exit-code ${__shellllm_status:-0} --last-cmd "$text")
  fi
  # Shell functions among the words: the daemon cannot know them.
  for w in ${=text}; do
    (( ${+functions[$w]} )) && names+=($w)
  done
  __shellllm_live_text=$text __shellllm_live_partial= __shellllm_live_new=1
  exec {__shellllm_live_fd}< <(
    print -r -- $sysparams[pid]
    export SHELLLLM_ALIASES="$(alias)" SHELLLLM_NAMES="$names"
    exec shellllm suggest $flag --shell zsh --shell-version $ZSH_VERSION --cwd "$PWD" \
      --session zsh:$$ --history-stdin -- "$text" 2>/dev/null \
      < <(print -rNC1 -- "${(@)${(@v)history}[1,10]}")
  )
  __shellllm_live_move __shellllm_live_fd
  IFS= read -r -u $__shellllm_live_fd __shellllm_live_pid
  zle -F -w $__shellllm_live_fd __shellllm_live_read
}

# The client wrote something, or ended.
__shellllm_live_read() {
  emulate -L zsh
  setopt extended_glob
  local chunk line cmd shown risk label=${shellllm_live_label:-Alt-}
  local -i room
  if ! sysread -i $1 chunk; then
    zle -F $1
    exec {__shellllm_live_fd}<&-
    __shellllm_live_fd=0
    (( __shellllm_live_new )) && __shellllm_live_clear
    return 0
  fi
  chunk=$__shellllm_live_partial$chunk
  __shellllm_live_partial=${chunk##*$'\n'}
  [[ $chunk == *$'\n'* ]] || return 0
  if (( __shellllm_live_new )); then # the old list stays until there is a new one
    __shellllm_live_new=0 __shellllm_live_list=() __shellllm_live_cmds=()
  fi
  for line in "${(@f)${chunk%$'\n'*}}"; do
    [[ $line == *$'\t'* ]] || continue
    cmd=${${line#*$'\t'}//[[:cntrl:]]/} risk=
    room=$(( COLUMNS - ${(m)#label} - 4 ))
    [[ $line == '! '* ]] && risk='  %F{red}(careful)%f' room=$(( room - 11 ))
    shown=$cmd
    # One row each. The padding flag cuts by width, up to one column late.
    (( ${(m)#cmd} <= room )) || shown=${(mr:room-2:)cmd}…
    shown=${shown//\%/%%}
    case ${line#'! '} in
      ok$'\t'*) __shellllm_live_list+=("%F{green}✓%f $shown$risk") ;;
      problem$'\t'*) __shellllm_live_list+=("%F{red}✗%f $shown$risk") ;;
      *)
        __shellllm_live_cmds+=("$cmd")
        __shellllm_live_list+=("%F{cyan}${label//\%/%%}$#__shellllm_live_cmds%f  $shown$risk")
        ;;
    esac
  done
  if ! __shellllm_live_fits $#__shellllm_live_list; then
    __shellllm_live_clear
    return 0
  fi
  __shellllm_live_bind
  zle __shellllm_live_show
  zle -R
}

__shellllm_live_draw() {
  compadd -x "${(pj:\n:)__shellllm_live_list}"
  compstate[insert]= compstate[list]=list
}

# Puts candidate N in the buffer.
__shellllm_live_take() {
  emulate -L zsh
  local -i n=${WIDGET##*-}
  local cmd=${__shellllm_live_cmds[n]-}
  # The text has changed since: the list is about to follow.
  [[ -n $cmd && $BUFFER == "$__shellllm_live_text" ]] || return 0
  (command shellllm accept --shell zsh --request "$BUFFER" -- "$cmd" >/dev/null 2>&1 &)
  BUFFER=$cmd POSTDISPLAY=
  CURSOR=$#BUFFER
  __shellllm_live_seen=$cmd __shellllm_live_at=0
  __shellllm_live_stop
  __shellllm_live_clear
}

__shellllm_live_end() {
  emulate -L zsh
  __shellllm_live_seen= __shellllm_live_at=0
  # Commands must not inherit its pipe. Overdue: closed by somebody else already.
  if (( __shellllm_live_timer && EPOCHREALTIME < __shellllm_live_due + 1 )); then
    zle -F $__shellllm_live_timer
    exec {__shellllm_live_timer}<&-
  fi
  __shellllm_live_timer=0
  __shellllm_live_stop
  __shellllm_live_clear
}

() {
  emulate -L zsh
  [[ ${shellllm_live:-0} != 0 ]] || return 0
  # zselect is a sleep without a process, zsh/complete has compadd.
  # Loading that alone would switch off TAB for who has no compinit: hence zsh/compctl.
  zmodload zsh/datetime zsh/system zsh/zselect zsh/compctl zsh/complete && autoload -Uz add-zle-hook-widget || return 0
  typeset -g __shellllm_live_seen= __shellllm_live_text= __shellllm_live_partial=
  typeset -gi __shellllm_live_fd=0 __shellllm_live_pid=0 __shellllm_live_timer=0 __shellllm_live_new=0
  typeset -gF __shellllm_live_at=0 __shellllm_live_due=0
  typeset -ga __shellllm_live_list=() __shellllm_live_cmds=()
  typeset -gA __shellllm_live_old
  zle -N __shellllm_live_tick
  zle -N __shellllm_live_read
  zle -C __shellllm_live_show list-choices __shellllm_live_draw
  add-zle-hook-widget line-pre-redraw __shellllm_live_watch
  add-zle-hook-widget line-init __shellllm_live_end
  add-zle-hook-widget line-finish __shellllm_live_end
  local -i n
  typeset -ga __shellllm_live_keys=($shellllm_live_keys)
  (( $#__shellllm_live_keys )) || __shellllm_live_keys=('^[1' '^[2' '^[3' '^[4')
  for n in {1..$#__shellllm_live_keys}; do
    zle -N __shellllm_live_take-$n __shellllm_live_take
  done
}

# --- after a failure: a link that copies the command with its output ---
# The output comes from who has it in memory: the pane of Herdr or tmux, or
# `shellllm term` around this shell. The link names the place and the command.

__shellllm_copy_encode() {
  emulate -L zsh
  setopt extended_glob no_multibyte
  local LC_ALL=C MATCH MBEGIN MEND
  typeset -g REPLY=${1//(#m)[^A-Za-z0-9._~-]/%${(l:2::0:)$(( [##16] #MATCH ))}}
}

__shellllm_copy_pre() {
  emulate -L zsh
  typeset -g __shellllm_copy_cwd=$PWD
  (( ++__shellllm_copy_n ))
  [[ $__shellllm_copy_where == term ]] || return 0
  local c=${1//[$'\a\e\x1f']/ }
  print -rn -- $'\e]7733;s\x1f'$__shellllm_copy_n$'\x1f'${PWD//[$'\a\e\x1f']/ }$'\x1f'${c//$'\n'/$'\x1e'}$'\a' >$TTY
}

__shellllm_copy_post() {
  local -i st=$?
  emulate -L zsh
  (( __shellllm_copy_n > __shellllm_copy_done )) || return 0
  __shellllm_copy_done=$__shellllm_copy_n
  [[ $__shellllm_copy_where != term ]] || print -rn -- $'\e]7733;e\x1f'$__shellllm_copy_n$'\x1f'$st$'\a' >$TTY
  # Stopped by the user (Ctrl-C, Ctrl-Z): not an error to ask about.
  (( st && st != 130 && st != 146 && st != 148 )) && [[ ${shellllm_copy:-1} != 0 ]] || return 0
  local REPLY link=shellllm-copy: label='⧉ copy for AI'
  if [[ $__shellllm_copy_where == term ]]; then
    link+=$PPID/$__shellllm_copy_n
  else
    # The id is how the link finds its own line in the pane. It is the time, as
    # the shells that follow each other in one pane cannot share a counter.
    local -i t=$(( EPOCHREALTIME * 10 ))
    (( t > __shellllm_copy_last )) || t=$(( __shellllm_copy_last + 1 ))
    __shellllm_copy_last=t
    local id=${(l:4::0:)$(( [##36] t % 36 ** 4 ))}
    label+=" #$id"
    link+=$__shellllm_copy_where/$id\?key=$__shellllm_copy_secret\&code=$st
    __shellllm_copy_encode "$__shellllm_copy_cwd"
    link+="&cwd=$REPLY"
    __shellllm_copy_encode "${__shellllm_cur_cmd[1,500]}"
    link+="&cmd=$REPLY"
    if (( $#__shellllm_cur_cmd > 500 )); then # where it ends in the pane
      __shellllm_copy_encode "${__shellllm_cur_cmd[-200,-1]}"
      link+="&end=$REPLY"
    fi
  fi
  typeset -g __shellllm_copy_link=$link
  print -r -- $'\e]8;;'$link$'\e\\\e[2;4m'$label$'\e[m\e]8;;\e\\' >$TTY
}

__shellllm_copy_widget() {
  emulate -L zsh
  local err
  if [[ -z ${__shellllm_copy_link-} ]]; then
    zle -M "shellllm: no failed command to copy"
  elif err=$(__shellllm_have 2>&1 && command shellllm copy --quiet -- $__shellllm_copy_link 2>&1); then
    zle -M "copied for AI: the last failed command and its output"
  else
    zle -M -- "${err:-shellllm: could not copy}"
  fi
}

() {
  emulate -L zsh
  [[ ${shellllm_copy:-1} != 0 ]] || return 0
  local REPLY where=
  # The innermost one that is really around this shell.
  if [[ ${SHELLLLM_TERM_PID-} == $PPID ]]; then
    where=term
  elif [[ -n ${TMUX-} && -n ${TMUX_PANE-} ]]; then
    __shellllm_copy_encode "${TMUX%%,*}"
    where=tmux/$REPLY
    __shellllm_copy_encode "$TMUX_PANE"
    where+=/$REPLY
  elif [[ -n ${HERDR_SESSION-} && -n ${HERDR_PANE_ID-} ]]; then
    __shellllm_copy_encode "$HERDR_SESSION"
    where=herdr/$REPLY
    __shellllm_copy_encode "$HERDR_PANE_ID"
    where+=/$REPLY
  else
    return 0
  fi
  if [[ $where != term ]]; then
    zmodload zsh/datetime || return 0
    # Output (of a remote host, a file) can hold links too: ours have this key.
    local file=${__shellllm_stash:h}/link-key
    if [[ ! -s $file ]]; then
      (
        umask 077
        command mkdir -p -- ${file:h}
        setopt no_clobber
        command od -An -N16 -tx1 /dev/urandom | command tr -d ' \n' > $file
      ) 2>/dev/null
    fi
    typeset -g __shellllm_copy_secret=
    [[ -r $file ]] && __shellllm_copy_secret=$(<$file)
    typeset -gi __shellllm_copy_last=0
  fi
  typeset -g __shellllm_copy_where=$where
  typeset -gi __shellllm_copy_n=0 __shellllm_copy_done=0
  add-zsh-hook preexec __shellllm_copy_pre
  add-zsh-hook precmd __shellllm_copy_post
  zle -N __shellllm_copy_widget
  local map
  for map in emacs viins; do
    bindkey -M $map "${shellllm_copy_key:-^[e}" __shellllm_copy_widget
  done
}

() {
  emulate -L zsh
  local map
  for map in emacs viins vicmd; do
    bindkey -M $map "${shellllm_key:-^G}" __shellllm_widget
  done
}

fi
