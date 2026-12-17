# Shellune: the rc file bash is started with (`bash --rcfile <this file>`).
#
# It reads the user's own startup files first, exactly as bash would have, and only
# then loads the integration hooks next to it. No file of the user's is changed.
#
# `--rcfile` only applies to a non-login shell, so a login shell (macOS, or an entry
# configured with --login) is started without the flag and SHELLUNE_BASH_LOGIN=1:
# the login files are read here instead, in bash's own order.
if [ "${SHELLUNE_BASH_LOGIN-}" = 1 ]; then
  unset SHELLUNE_BASH_LOGIN
  if [ -r /etc/profile ]; then . /etc/profile; fi
  if [ -r "$HOME/.bash_profile" ]; then
    . "$HOME/.bash_profile"
  elif [ -r "$HOME/.bash_login" ]; then
    . "$HOME/.bash_login"
  elif [ -r "$HOME/.profile" ]; then
    . "$HOME/.profile"
  fi
else
  unset SHELLUNE_BASH_LOGIN
  if [ -r /etc/bash.bashrc ]; then . /etc/bash.bashrc; fi
  if [ -r "$HOME/.bashrc" ]; then . "$HOME/.bashrc"; fi
fi
if [ -r "${BASH_SOURCE[0]%/*}/shellune-hooks.bash" ]; then
  . "${BASH_SOURCE[0]%/*}/shellune-hooks.bash"
fi
