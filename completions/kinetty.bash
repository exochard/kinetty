# bash completion for kinetty

# Whether a name begins with what was typed, in capitals or not. Beyond A to Z
# bash and the player disagree on which letters are the same.
_kinetty_begins() {
    local LC_ALL=C
    [[ ${1,,} == "${2,,}"* ]]
}

# Titles come out of film files, so nothing here may evaluate one.
_kinetty_recent() {
    local kinetty=$1 typed=$2 cur=$3 quote= before name left word same=1 words=()
    # Inside a word there is no telling which letters the name would replace.
    [[ ${COMP_LINE:COMP_POINT} == [![:space:]]* || $typed != *"$cur" ]] && return
    if [[ $typed == [\"\']* ]]; then
        quote=${typed:0:1} typed=${typed:1} cur=
    fi
    # A quote further on would hold the rest of the name.
    word=$typed
    [[ $quote == \' ]] || word=${word//\\?/}
    case $quote$word in
        \'*\'* | \"*\"* | [!\"\']*[\"\']*) return ;;
    esac
    # What was typed up to where bash puts the rest, and all of it, as a name.
    before=${typed%"$cur"}
    [[ $quote ]] && before=
    if [[ $quote != \' ]]; then
        IFS= read before <<< "$before"
        IFS= read typed <<< "$typed"
    fi
    while IFS=$'\t' read -r name left; do
        _kinetty_begins "$name" "$typed" || continue
        words+=("${name:${#before}}")
    done < <("$kinetty" --complete-recent 2>/dev/null)
    # Bash keeps what all have in common, which must not be less than is there.
    typed=${typed:${#before}}
    for word in "${words[@]}"; do
        [[ ${word:0:${#typed}} == "${words[0]:0:${#typed}}" ]] || same=
    done
    for word in "${words[@]}"; do
        [[ $same ]] || word=$typed${word:${#typed}}
        case $quote in
            \') word=${word//\'/\'\\\'\'} ;;
            \")
                # Between these the history has the last word on a !.
                [[ $word == *!* ]] && continue
                word=${word//\\/\\\\} word=${word//\"/\\\"} word=${word//\$/\\\$} word=${word//\`/\\\`}
                ;;
            *) printf -v word %q "$word" ;;
        esac
        # Bash closes the quotes itself, unless the name ends with one of its own.
        [[ $quote && $word == *"$quote" ]] && word+=$quote
        COMPREPLY+=("$word")
    done
}

# What was typed after -r, or nothing when another option or a lone -- came
# since. A title can be typed without quotes, in several words.
_kinetty_film() {
    local line=${COMP_LINE:0:COMP_POINT} words='(^|[^\])[[:space:]]--?[a-z]'
    [[ $line =~ [[:space:]](-r|--recent)[[:space:]]+(.*)$ ]] || return
    line=${BASH_REMATCH[2]}
    [[ $line != [\"\']* && " $line" =~ $words ]] && return 1
    printf -v "$1" %s "$line"
}

_kinetty() {
    local cur=${COMP_WORDS[COMP_CWORD]} prev=${COMP_WORDS[COMP_CWORD-1]} typed= word
    COMPREPLY=()
    # Behind a lone -- everything is a file.
    for word in "${COMP_WORDS[@]:1:COMP_CWORD-1}"; do
        [[ $word == -- ]] && return
    done
    if _kinetty_film typed; then
        compopt +o bashdefault +o default
        _kinetty_recent "$1" "$typed" "$2"
    elif [[ $prev == @(--profile|--set|--start|--title) ]]; then
        compopt +o bashdefault +o default
    elif [[ $cur == -* ]]; then
        mapfile -t COMPREPLY < <(compgen -W '-r --recent --resume --no-history --session --capabilities --list-marks
            --profile --config --set --print-config --sample-config --check --report --start --title -h --help
            -V --version' -- "$cur")
    fi
}

complete -o bashdefault -o default -F _kinetty kinetty
