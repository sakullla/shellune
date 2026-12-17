# Shellune shell integration hooks for bash 3.2 and later.
#
# Reports OSC 133 A (prompt), B (input), C (output) and D (end with exit code),
# OSC 633 E (the command line, `;` and control characters escaped) and OSC 7 (the
# working directory). Nothing is written to a file. The same text is loaded by the
# local rc file and by the SSH bootstrap.
#
# The DEBUG trap is installed from PROMPT_COMMAND, at the top level, and put back
# at any prompt it did not fire for: bash 3.2 masks the DEBUG trap inside a
# function and a `.`-sourced file and restores the previous one afterwards, so it
# can be neither read nor set from there.
#
# What arms the trap for the user's command is PS1 itself: its expansion is the
# last thing bash does before it reads a line, after every PROMPT_COMMAND entry,
# including any a tool such as bash-preexec appends after ours. The trap still
# fires for PROMPT_COMMAND entries (the first one runs when Enter is pressed on an
# empty line); a command that is one of them is never taken for the user's.
if [ -z "${SHELLUNE_SHELL_INTEGRATION-}" ]; then
SHELLUNE_SHELL_INTEGRATION=1
__shellune_ran=0
__shellune_ready=
__shellune_alive=0
__shellune_hist=
__shellune_ps1=
__shellune_e=
# The history line `history 1` prints, without its number: sets __shellune_n and
# __shellune_e.
__shellune_last() {
  local h
  h=$(HISTTIMEFORMAT= builtin history 1 2>/dev/null)
  h=${h#"${h%%[![:space:]]*}"}
  __shellune_n=${h%%[!0-9]*}
  h=${h#"$__shellune_n"}
  h=${h#\*}
  __shellune_e=${h#"${h%%[![:space:]]*}"}
}
# Escapes a command line for OSC 633 E into __shellune_e.
__shellune_escape() {
  local s=$1 b='\'
  s=${s//"$b"/"$b$b"}
  s=${s//;/"${b}x3b"}
  s=${s//$'\n'/"${b}x0a"}
  s=${s//$'\r'/"${b}x0d"}
  s=${s//$'\a'/"${b}x07"}
  s=${s//$'\e'/"${b}x1b"}
  __shellune_e=$s
}
# First in PROMPT_COMMAND: the status is still the command's own.
#
# A line that is only a subshell, such as `(exit 3)`, never reaches the DEBUG trap;
# the history having moved on is what tells that it ran.
__shellune_precmd() {
  local s=$?
  __shellune_ready=
  if [ "$__shellune_ran" = 1 ]; then
    __shellune_ran=0
    printf '\033]133;D;%s\007' "$s"
  elif [ -n "$__shellune_hist" ]; then
    __shellune_last
    if [ -n "$__shellune_n" ] && [ "$__shellune_n" != "$__shellune_hist" ]; then
      __shellune_escape "$__shellune_e"
      printf '\033]633;E;%s\007\033]133;C\007\033]133;D;%s\007' "$__shellune_e" "$s"
    fi
  fi
  return $s
}
# Last in PROMPT_COMMAND: after every other hook had its say about PS1. The end
# of PS1 expands to nothing and sets __shellune_ready=1 as it does.
__shellune_prompt() {
  local s=$? p=%
  printf '\033]7;file://%s%s\007\033]133;A\007' "${HOSTNAME-}" "${PWD//"$p"/%25}"
  if [ "$PS1" != "$__shellune_ps1" ]; then
    __shellune_ps1="$PS1\[\033]133;B\007\]"'${__shellune_ready:0:(__shellune_ready=1)*0}'
    PS1=$__shellune_ps1
  fi
  __shellune_last
  __shellune_hist=$__shellune_n
  __shellune_alive=0
  return $s
}
# Whether $1 is one of the commands in PROMPT_COMMAND (a string of lines and `;`
# separated commands, or an array of them).
__shellune_prompt_command() {
  local c e r
  for c in "${PROMPT_COMMAND[@]}"; do
    r=${c//;/$'\n'}$'\n'
    while [ -n "$r" ]; do
      e=${r%%$'\n'*}
      r=${r#*$'\n'}
      e=${e#"${e%%[![:space:]]*}"}
      e=${e%"${e##*[![:space:]]}"}
      if [ -n "$e" ] && [ "$e" = "$1" ]; then
        return 0
      fi
    done
  done
  return 1
}
# The DEBUG trap: the first command after a prompt is the user's. The trap calls
# it with `$_` as its argument, which leaves `$_` as the user's command sees it.
# With `set -T` it also fires inside a subshell such as `(exit 3)`; that one is
# left to __shellune_precmd, as it is without `set -T`.
__shellune_debug() {
  local s=$?
  __shellune_alive=1
  if [ "$__shellune_ready" = 1 ] && [ -z "${COMP_LINE-}" ] && [ "${BASH_SUBSHELL-0}" = 0 ]; then
    __shellune_ready=
    case $BASH_COMMAND in
      __shellune_*) ;;
      *)
        if __shellune_prompt_command "$BASH_COMMAND"; then
          return $s
        fi
        __shellune_ran=1
        __shellune_last
        if [ -n "$__shellune_n" ] && [ "$__shellune_n" != "$__shellune_hist" ]; then
          __shellune_escape "$__shellune_e"
          printf '\033]633;E;%s\007' "$__shellune_e"
        fi
        printf '\033]133;C\007'
        ;;
    esac
  fi
  return $s
}
# Turns `trap -p DEBUG` in __shellune_t into the trap to install: ours first, then
# the one already there, which keeps running. A trap that already calls ours (one
# that chained it) is kept as it is.
__shellune_capture() { __shellune_t=$2; }
__shellune_chain() {
  if [ -n "$__shellune_t" ]; then
    eval "__shellune_capture ${__shellune_t#trap }"
  fi
  case $__shellune_t in
    *__shellune_debug*) ;;
    *) __shellune_t="__shellune_debug \"\$_\"${__shellune_t:+
$__shellune_t}" ;;
  esac
}
__shellune_install='__shellune_t=$(trap -p DEBUG); __shellune_chain; trap -- "$__shellune_t" DEBUG; unset __shellune_t'
__shellune_check='[ "$__shellune_alive" = 1 ] || eval "$__shellune_install"'
if [[ "$(declare -p PROMPT_COMMAND 2>/dev/null)" == "declare -a"* ]]; then
  PROMPT_COMMAND=(__shellune_precmd "${PROMPT_COMMAND[@]}" 'eval "$__shellune_check"' __shellune_prompt)
else
  PROMPT_COMMAND="__shellune_precmd
${PROMPT_COMMAND-}
eval \"\$__shellune_check\"
__shellune_prompt"
fi
fi
