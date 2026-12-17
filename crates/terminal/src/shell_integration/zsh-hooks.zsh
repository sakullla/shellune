# Shellune shell integration hooks for zsh.
#
# Reports OSC 133 A/B/C/D, OSC 633 E (the command line) and OSC 7 (the working
# directory). Nothing is written to a file. The hooks install themselves at the
# first prompt, so they run after the user's .zshrc and .zlogin whichever way this
# text was loaded (the local .zshenv or the SSH bootstrap).
if [[ -z ${SHELLUNE_SHELL_INTEGRATION-} ]]; then
typeset -g SHELLUNE_SHELL_INTEGRATION=1
typeset -gi __shellune_ran=0
typeset -g __shellune_ps1= __shellune_e=
# Escapes a command line for OSC 633 E into __shellune_e.
__shellune_escape() {
  emulate -L zsh
  local s=$1 b='\'
  s=${s//$b/$b$b}
  s=${s//;/${b}x3b}
  s=${s//$'\n'/${b}x0a}
  s=${s//$'\r'/${b}x0d}
  s=${s//$'\a'/${b}x07}
  s=${s//$'\e'/${b}x1b}
  __shellune_e=$s
}
# First precmd: the status is still the command's own.
__shellune_precmd() {
  local s=$?
  if (( __shellune_ran )); then
    __shellune_ran=0
    builtin printf '\e]133;D;%s\a' $s
  fi
  return $s
}
# Last precmd: after every other hook had its say about PS1.
__shellune_prompt() {
  local s=$?
  emulate -L zsh
  builtin printf '\e]7;file://%s%s\a\e]133;A\a' "${HOST-}" "${PWD//\%/%25}"
  if [[ $PS1 != "$__shellune_ps1" ]]; then
    __shellune_ps1="$PS1%{"$'\e]133;B\a'"%}"
    PS1=$__shellune_ps1
  fi
  return $s
}
__shellune_preexec() {
  emulate -L zsh
  __shellune_ran=1
  __shellune_escape "${1:-$2}"
  builtin printf '\e]633;E;%s\a\e]133;C\a' "$__shellune_e"
}
# Runs once, at the first prompt: puts the real hooks first and last.
__shellune_deferred() {
  precmd_functions=(${precmd_functions:#__shellune_deferred})
  precmd_functions=(__shellune_precmd "${precmd_functions[@]}" __shellune_prompt)
  preexec_functions+=(__shellune_preexec)
  __shellune_prompt
}
typeset -ga precmd_functions preexec_functions
precmd_functions+=(__shellune_deferred)
fi
