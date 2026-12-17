# Shellune shell integration for fish (`fish --init-command 'source <this file>'`).
#
# --init-command runs after the user's config.fish, so the user's own setup is read
# exactly as before. Reports OSC 133 A/B/C/D, OSC 633 E (the command line) and
# OSC 7 (the working directory). Nothing is written to a file.
if not set -q SHELLUNE_SHELL_INTEGRATION
    set -g SHELLUNE_SHELL_INTEGRATION 1
    set -g __shellune_ran 0

    function __shellune_escape
        # Each line is escaped on its own and the lines are joined with an escaped
        # newline, so the result is one line.
        string replace -a -- '\\' '\\\\' $argv[1] | string replace -a -- ';' '\\x3b' | string replace -a -- \e '\\x1b' | string replace -a -- \a '\\x07' | string join -- '\\x0a'
    end

    function __shellune_preexec --on-event fish_preexec
        set -g __shellune_ran 1
        printf '\e]633;E;%s\a\e]133;C\a' (__shellune_escape $argv[1])
    end

    function __shellune_postexec --on-event fish_postexec
        set -l s $status
        if test "$__shellune_ran" = 1
            set -g __shellune_ran 0
            printf '\e]133;D;%s\a' $s
        end
    end

    function __shellune_prompt --on-event fish_prompt
        printf '\e]7;file://%s%s\a\e]133;A\a' (prompt_hostname) (string replace -a -- % %25 $PWD)
        # The prompt function is wrapped once, at the first prompt, when the user's
        # config (and any lazily loaded prompt) is in place.
        if not set -q __shellune_wrapped
            set -g __shellune_wrapped 1
            if functions -q fish_prompt
                functions -c fish_prompt __shellune_user_prompt
                function fish_prompt
                    __shellune_user_prompt
                    printf '\e]133;B\a'
                end
            end
        end
    end
end
