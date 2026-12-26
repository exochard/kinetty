# bash completion for kinetty

_kinetty() {
    local cur=${COMP_WORDS[COMP_CWORD]} prev=${COMP_WORDS[COMP_CWORD-1]} at=$COMP_CWORD typed name left
    # Bash splits a title at : and =. The parts still make one word.
    while typed=${COMP_WORDS[at]}$typed; [[ ${COMP_WORDS[at]} == [:=] || ${COMP_WORDS[at-1]} == [:=] ]]; do
        ((at--))
    done
    COMPREPLY=()
    if [[ ${COMP_WORDS[at-1]} == @(-r|--recent) ]]; then
        compopt +o bashdefault +o default
        # Titles come out of film files, so nothing here may evaluate one.
        while IFS=$'\t' read -r name left; do
            printf -v name %q "$name"
            [[ ${name,,} == "${typed,,}"* ]] && COMPREPLY+=("${name:${#typed}-${#cur}}")
        done < <("$1" --complete-recent 2>/dev/null)
        [[ $cur == [:=] ]] && COMPREPLY=("${COMPREPLY[@]#[:=]}")
    elif [[ $prev == @(--profile|--set|--start|--title) ]]; then
        compopt +o bashdefault +o default
    elif [[ $cur == -* ]]; then
        mapfile -t COMPREPLY < <(compgen -W '--recent --resume --no-history --session --capabilities --list-marks
            --profile --config --set --print-config --sample-config --check --report --start --title --help --version' -- "$cur")
    fi
}

complete -o bashdefault -o default -F _kinetty kinetty
