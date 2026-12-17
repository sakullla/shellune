# Shellune: zsh is started with ZDOTDIR pointing at this directory, so this file is
# read in place of the user's .zshenv.
#
# ZDOTDIR is handed back before anything else happens - to the value the user had
# (passed in SHELLUNE_USER_ZDOTDIR), or unset so zsh reads $HOME - and the user's own
# .zshenv is read. Every later startup file (.zprofile, .zshrc, .zlogin) and every
# path derived from ZDOTDIR (HISTFILE, sessions) is then the user's, untouched. The
# hooks only install themselves at the first prompt, after all of those ran.
typeset -g __shellune_dir=$ZDOTDIR
if (( ${+SHELLUNE_USER_ZDOTDIR} )); then
  export ZDOTDIR=$SHELLUNE_USER_ZDOTDIR
  unset SHELLUNE_USER_ZDOTDIR
else
  unset ZDOTDIR
fi
{
  if [[ -r ${ZDOTDIR:-$HOME}/.zshenv ]]; then
    source ${ZDOTDIR:-$HOME}/.zshenv
  fi
} always {
  if [[ -o interactive && -r $__shellune_dir/shellune-hooks.zsh ]]; then
    source $__shellune_dir/shellune-hooks.zsh
  fi
  unset __shellune_dir
}
