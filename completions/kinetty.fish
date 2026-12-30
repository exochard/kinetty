# fish completion for kinetty

# The films played before that go on as typed. A title can be typed without
# quotes, in several words.
function __kinetty_recent
    set -l words (commandline -opc)
    set -l at (contains -i -- -r $words; or contains -i -- --recent $words)
    set -l typed
    if test -n "$at" -a "$at" -lt (count $words)
        set typed (string join ' ' -- $words[(math $at + 1)..-1])' '
    end
    set -l length (string length -- "$typed")
    for film in ($words[1] --complete-recent 2>/dev/null)
        if test (string lower -- "$(string sub -l $length -- $film)") = (string lower -- "$typed")
            string sub -s (math $length + 1) -- $film
        end
    end
end

set -l recent '__fish_seen_argument -s r -l recent'
set -l plain 'not __fish_seen_argument -s r -l recent -l resume -l session -l no-history'

complete -c kinetty -n $plain -s r -l recent -x -k -a '(__kinetty_recent)' -d 'List the films played before, or play one'
complete -c kinetty -n $recent -f -k -a '(__kinetty_recent)'
complete -c kinetty -n $plain -l resume -d 'Reopen the last local queue'
complete -c kinetty -n $plain -l no-history -d 'Play without local history'
complete -c kinetty -n $plain -l session -r -d 'Play the session of a manifest'
complete -c kinetty -l capabilities -d 'Print the caller contract as JSON'
complete -c kinetty -l list-marks -r -d 'Print the saved marks of a file as JSON'
complete -c kinetty -l profile -x -d 'Settings profile'
complete -c kinetty -l config -r -d 'Settings file'
complete -c kinetty -l set -x -d 'Override a setting'
complete -c kinetty -l print-config -d 'Print the effective settings'
complete -c kinetty -l sample-config -d 'Print a sample settings file'
complete -c kinetty -l check -d 'Check the terminal and the engine'
complete -c kinetty -l report -d 'Print checks that can be shared'
complete -c kinetty -l start -x -d 'Start position'
complete -c kinetty -l title -x -d 'Title to show'
complete -c kinetty -s h -l help -d 'Print the options'
complete -c kinetty -s V -l version -d 'Print the version'
