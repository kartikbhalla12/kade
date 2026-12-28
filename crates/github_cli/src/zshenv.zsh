# The startup files of the user can put other folders in front of the PATH, such as Homebrew's, and
# so can tools that change it later, such as direnv. So the folder of our `gh` is put first again
# before each prompt and each command. This is the only file that zsh reads from here: ZDOTDIR is set
# back before anything of the user runs.
if [[ -n "${GITHUB_CLI_USER_ZDOTDIR:-}" ]]; then
    export ZDOTDIR="$GITHUB_CLI_USER_ZDOTDIR"
else
    unset ZDOTDIR
fi
unset GITHUB_CLI_USER_ZDOTDIR

if [[ -o interactive ]]; then
    _github_cli_first_in_path() {
        emulate -L zsh
        local folder={folder}
        [[ "${path[1]:-}" == "$folder" ]] || path=("$folder" "${(@)path:#$folder}")
    }
    # Before a command too, because other hooks can run after ours, or replace the ones for the prompt.
    typeset -ga precmd_functions preexec_functions
    precmd_functions+=(_github_cli_first_in_path)
    preexec_functions+=(_github_cli_first_in_path)
fi

if [[ -r "${ZDOTDIR:-$HOME}/.zshenv" ]]; then
    source "${ZDOTDIR:-$HOME}/.zshenv"
fi
