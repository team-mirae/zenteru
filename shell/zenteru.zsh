# zenteru shell integration for zsh.
#
#  * OSC 133 A/B/C/D prompt marks (FinalTerm), OSC 633;E command line and
#    OSC 7 working directory, so zenteru knows where the command line is
#    (natural ⌥ editing, Tab routing, ⌘↑/⌘↓ jumps, plugin prompt events).
#  * setenvvar: variables set for this session through the plugin API are
#    exported just before each command you run and removed again after it,
#    so they never sit in the prompt's environment or in history, and are
#    skipped for commands sent by plugins.
#  * Tab-completion capture for the completion plugin (complete/).
#  * Bare names of scripts in the current directory run as ./NAME when no
#    such command exists (zenteru-local.zsh).

[[ -n "${_ZENTERU_LOADED-}" ]] && return
typeset -g _ZENTERU_LOADED=1
autoload -Uz add-zsh-hook add-zle-hook-widget 2>/dev/null

typeset -g _zt_running=""
typeset -gA _zt_saved
typeset -ga _zt_applied

_zt_osc() { builtin printf '\e]%s\a' "$1" >/dev/tty 2>/dev/null; }

# The folder and the command line go out inside OSC sequences, and neither
# is the shell's to choose: a folder can be called anything, a command line
# can hold a pasted control character. A BEL or ESC sent as it is would end
# the sequence there, and the terminal would read the rest of the name as
# escape sequences of its own. So control characters never go out raw: as
# %XX in the folder (with % and space), as \xXX in the command line (with
# ; and \\ for a backslash).
_zt_osc_cwd() {
  emulate -L zsh -o extendedglob
  local MATCH MBEGIN MEND
  _zt_osc "7;file://${HOST//[^[:alnum:].-]/}${PWD//(#m)[$'\x01'-$'\x20'$'\x7f'%]/%${(l:2::0:)$(( [##16] #MATCH ))}}"
}
_zt_osc_command() {
  emulate -L zsh -o extendedglob
  local MATCH MBEGIN MEND cmd=${1//\\/\\\\}
  _zt_osc "633;E;${cmd//(#m)[$'\x01'-$'\x1f'$'\x7f;']/\\x${(l:2::0:)$(( [##16] #MATCH ))}}"
}

_zenteru_env_apply() {
  local d="${ZENTERU_SESSION_DIR-}" n
  _zt_applied=()
  [[ -z "$d" ]] && return
  if [[ -e "$d/skip-env-once" ]]; then
    command rm -f -- "$d/skip-env-once"
    return
  fi
  [[ -r "$d/env.names" && -r "$d/env" ]] || return
  for n in ${(f)"$(<"$d/env.names")"}; do
    [[ -z "$n" ]] && continue
    if (( ${+parameters[$n]} )); then _zt_saved[$n]="${(P)n}"; fi
    _zt_applied+=("$n")
  done
  builtin source "$d/env"
}

_zenteru_env_restore() {
  local n
  for n in "${_zt_applied[@]}"; do
    if (( ${+_zt_saved[$n]} )); then
      typeset -gx "$n=${_zt_saved[$n]}"
    else
      unset "$n"
    fi
  done
  _zt_applied=()
  _zt_saved=()
}

_zenteru_precmd() {
  local ret=$?
  if [[ -n "$_zt_running" ]]; then
    _zt_osc "133;D;$ret"
    _zt_running=""
  fi
  _zenteru_env_restore
  _zt_osc_cwd
  _zt_osc "133;A"
}

_zenteru_preexec() {
  _zt_osc_command "$1"
  _zt_osc "133;C"
  _zt_running=1
  _zenteru_env_apply
}

_zenteru_line_init() { _zt_osc "133;B"; }

# The info / version / zenteru commands: zenteru writes the splash to the session dir
# and sends ESC[9236~; print it above the prompt and redraw the command line.
_zenteru_info() {
  zle -I
  [[ -r "${ZENTERU_SESSION_DIR-}/info.ans" ]] && command cat -- "$ZENTERU_SESSION_DIR/info.ans"
}

# The `trim` command sends ESC[9237~: strip whitespace around the command
# line, keeping the cursor on the same character.
_zenteru_trim() {
  emulate -L zsh -o extendedglob
  local lead=${(M)BUFFER##[[:space:]]#}
  local cur=$(( CURSOR - $#lead ))
  BUFFER=${${BUFFER#$lead}%%[[:space:]]#}
  (( cur < 0 )) && cur=0
  (( cur > $#BUFFER )) && cur=$#BUFFER
  CURSOR=$cur
}

# ZLE isn't up yet while .zshenv runs, so hook line-init on the first prompt.
_zenteru_first_precmd() {
  add-zsh-hook -d precmd _zenteru_first_precmd
  zle -N _zenteru_info
  zle -N _zenteru_trim
  local km
  for km in emacs viins vicmd; do
    bindkey -M $km '\e[9236~' _zenteru_info 2>/dev/null
    bindkey -M $km '\e[9237~' _zenteru_trim 2>/dev/null
  done
  if (( $+functions[add-zle-hook-widget] )); then
    add-zle-hook-widget line-init _zenteru_line_init
  else
    zle -N zle-line-init _zenteru_line_init
  fi
}

add-zsh-hook precmd _zenteru_precmd
add-zsh-hook precmd _zenteru_first_precmd
add-zsh-hook preexec _zenteru_preexec

[[ -r "$ZENTERU_SHELL_DIR/zenteru-local.zsh" ]] && builtin source "$ZENTERU_SHELL_DIR/zenteru-local.zsh"
[[ -r "$ZENTERU_SHELL_DIR/complete/zenteru-complete.zsh" ]] && builtin source "$ZENTERU_SHELL_DIR/complete/zenteru-complete.zsh"
