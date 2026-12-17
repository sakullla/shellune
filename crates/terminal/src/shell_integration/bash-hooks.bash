# Shellune shell integration hooks for bash 3.2 and later.
#
# Reports OSC 133 A (prompt), B (input), C (output) and D (end with exit code),
# OSC 633 E (the command line, `;` and control characters escaped) and OSC 7 (the
# working directory). Nothing is written to a file. The same text is loaded by the
# local rc file and by the SSH bootstrap.
if [ -z "${SHELLUNE_SHELL_INTEGRATION-}" ]; then
SHELLUNE_SHELL_INTEGRATION=1
__shellune_ran=0
__shellune_ready=0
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
__shellune_precmd() {
  local s=$?
  __shellune_ready=0
  if [ "$__shellune_ran" = 1 ]; then
    __shellune_ran=0
    printf '\033]133;D;%s\007' "$s"
  fi
  return $s
}
# Last in PROMPT_COMMAND: after every other hook had its say about PS1.
__shellune_prompt() {
  local s=$? p=%
  printf '\033]7;file://%s%s\007\033]133;A\007' "${HOSTNAME-}" "${PWD//"$p"/%25}"
  if [ "$PS1" != "$__shellune_ps1" ]; then
    __shellune_ps1="$PS1\[\033]133;B\007\]"
    PS1=$__shellune_ps1
  fi
  __shellune_last
  __shellune_hist=$__shellune_n
  __shellune_ready=1
  return $s
}
# The DEBUG trap: the first command after a prompt is the user's.
__shellune_debug() {
  local s=$?
  if [ "$__shellune_ready" = 1 ] && [ -z "${COMP_LINE-}" ]; then
    __shellune_ready=0
    case $BASH_COMMAND in
      __shellune_precmd*) ;;
      *)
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
if [[ "$(declare -p PROMPT_COMMAND 2>/dev/null)" == "declare -a"* ]]; then
  PROMPT_COMMAND=(__shellune_precmd "${PROMPT_COMMAND[@]}" __shellune_prompt)
else
  PROMPT_COMMAND="__shellune_precmd
${PROMPT_COMMAND-}
__shellune_prompt"
fi
# A DEBUG trap the user already has keeps running after ours.
__shellune_capture() { __shellune_t=$2; }
__shellune_t=$(trap -p DEBUG)
if [ -n "$__shellune_t" ]; then
  eval "__shellune_capture ${__shellune_t#trap }"
fi
trap "__shellune_debug${__shellune_t:+
$__shellune_t}" DEBUG
unset -f __shellune_capture
unset __shellune_t
fi
