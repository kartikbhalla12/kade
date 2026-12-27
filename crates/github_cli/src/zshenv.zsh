# The startup files of the user can put other folders in front of the PATH, such as Homebrew's. So
# the folder of our `gh` is put first after them, right before the first prompt. This is the only
# file that zsh reads from here: ZDOTDIR is set back before anything of the user runs.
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
        precmd_functions=(${precmd_functions:#_github_cli_first_in_path})
        path=("$folder" "${(@)path:#$folder}")
        unfunction _github_cli_first_in_path
    }
    typeset -ga precmd_functions
    precmd_functions+=(_github_cli_first_in_path)
fi

if [[ -r "${ZDOTDIR:-$HOME}/.zshenv" ]]; then
    source "${ZDOTDIR:-$HOME}/.zshenv"
fi
