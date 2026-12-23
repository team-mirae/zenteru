# zenteru shell integration for bash (3.2+). See zenteru.zsh for what it does.
[ -n "${_ZENTERU_LOADED-}" ] && return
_ZENTERU_LOADED=1
_zt_at_prompt=""
_zt_running=""
_zt_applied=""
_zt_saved_file=""

_zt_osc() { printf '\e]%s\a' "$1" >/dev/tty 2>/dev/null; }

# The folder and the command line go out inside OSC sequences, and a BEL or
# ESC in either would end the sequence there and leave the rest to be read
# as escape sequences of its own (see zenteru.zsh). _zt_encode TEXT FORMAT
# [MORE] leaves TEXT in _zt_out with every control character, and every
# character of MORE, written through printf FORMAT.
_zt_ctl=$'\001\002\003\004\005\006\007\010\011\012\013\014\015\016\017\020\021\022\023\024\025\026\027\030\031\032\033\034\035\036\037\177'
_zt_encode() {
  _zt_out=$1
  case $1 in *[$_zt_ctl${3-}]*) ;; *) return ;; esac
  local i c
  _zt_out=
  for ((i = 0; i < ${#1}; i++)); do
    c=${1:i:1}
    case $c in [$_zt_ctl${3-}]) printf -v c "$2" "'$c" ;; esac
    _zt_out+=$c
  done
}

_zenteru_env_apply() {
  local d="${ZENTERU_SESSION_DIR-}" n
  _zt_applied=""
  [ -z "$d" ] && return
  if [ -e "$d/skip-env-once" ]; then rm -f -- "$d/skip-env-once"; return; fi
  [ -r "$d/env.names" ] && [ -r "$d/env" ] || return
  _zt_saved_file="$d/env.saved"
  : > "$_zt_saved_file"; chmod 600 "$_zt_saved_file"
  while IFS= read -r n; do
    [ -z "$n" ] && continue
    if [ -n "${!n+x}" ]; then printf 'export %s=%q\n' "$n" "${!n}" >> "$_zt_saved_file"; fi
    _zt_applied="$_zt_applied $n"
  done < "$d/env.names"
  . "$d/env"
}

_zenteru_env_restore() {
  local n
  for n in $_zt_applied; do unset "$n"; done
  if [ -n "$_zt_saved_file" ] && [ -r "$_zt_saved_file" ]; then . "$_zt_saved_file"; rm -f -- "$_zt_saved_file"; fi
  _zt_applied=""
  _zt_saved_file=""
}

_zenteru_preexec() {
  [ -z "$_zt_at_prompt" ] && return
  [ -n "${COMP_LINE-}" ] && return
  _zt_at_prompt=""
  local cmd
  cmd=$(HISTTIMEFORMAT= builtin history 1 | sed 's/^ *[0-9]* *//')
  cmd="${cmd//\\/\\\\}"; cmd="${cmd//;/\\x3b}"
  _zt_encode "$cmd" '\\x%02x'
  _zt_osc "633;E;$_zt_out"
  _zt_osc "133;C"
  _zt_running=1
  _zenteru_env_apply
}

_zenteru_precmd() {
  local ret="${_zt_ret:-$?}"
  if [ -n "$_zt_running" ]; then _zt_osc "133;D;$ret"; _zt_running=""; fi
  _zenteru_env_restore
  _zt_encode "$PWD" '%%%02X' '% '
  _zt_osc "7;file://${HOSTNAME//[^[:alnum:].-]/}$_zt_out"
  _zt_osc "133;A"
  _zt_at_prompt=1
}

# The info / version / zenteru commands (bash 4+ can bind shell functions to keys).
_zenteru_info() { [ -r "${ZENTERU_SESSION_DIR-}/info.ans" ] && cat -- "$ZENTERU_SESSION_DIR/info.ans"; }
if [ "${BASH_VERSINFO[0]:-0}" -ge 4 ]; then bind -x '"\e[9236~": _zenteru_info' 2>/dev/null; fi

trap '_zenteru_preexec' DEBUG
PROMPT_COMMAND="_zt_ret=\$?;${PROMPT_COMMAND:+$PROMPT_COMMAND;}_zenteru_precmd"
case "$PS1" in *'133;B'*) ;; *) PS1="$PS1"'\[\e]133;B\a\]' ;; esac

[ -r "$ZENTERU_SHELL_DIR/zenteru-local.bash" ] && . "$ZENTERU_SHELL_DIR/zenteru-local.bash"
[ -r "$ZENTERU_SHELL_DIR/complete/zenteru-complete.bash" ] && . "$ZENTERU_SHELL_DIR/complete/zenteru-complete.bash"
