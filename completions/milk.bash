# bash completion for milk

_milk() {
    local cur prev words cword
    if declare -F _init_completion >/dev/null 2>&1; then
        _init_completion || return
    else
        cur="${COMP_WORDS[COMP_CWORD]}"
        prev="${COMP_WORDS[COMP_CWORD-1]}"
    fi

    case "$prev" in
        -t|--format)
            COMPREPLY=( $(compgen -W "png ppm jxl jpg jpeg uhdr" -- "$cur") )
            return
            ;;
        --tonemap)
            COMPREPLY=( $(compgen -W "bt2390 clip agx" -- "$cur") )
            return
            ;;
        -l|--level)
            COMPREPLY=( $(compgen -W "0 1 2 3 4 5 6 7 8 9" -- "$cur") )
            return
            ;;
        --jxl-speed)
            COMPREPLY=( $(compgen -W "1 2 3 4 5 6 7 8 9 10" -- "$cur") )
            return
            ;;
        -o|--output)
            if command -v swaymsg >/dev/null 2>&1; then
                local outs
                outs=$(swaymsg -t get_outputs 2>/dev/null | sed -n 's/.*"name": "\([^"]*\)".*/\1/p')
                COMPREPLY=( $(compgen -W "$outs" -- "$cur") )
            fi
            return
            ;;
        -T|--toplevel)
            if command -v swaymsg >/dev/null 2>&1; then
                local ids
                ids=$(swaymsg -t get_tree 2>/dev/null | sed -n 's/.*"foreign_toplevel_identifier": "\([^"]*\)".*/\1/p')
                COMPREPLY=( $(compgen -W "$ids" -- "$cur") )
            fi
            return
            ;;
        -g|--geometry|-q|--quality|--jxl-quality|--delay)
            return
            ;;
    esac

    if [[ "$cur" == -* ]]; then
        local opts="-c --cursor -s --select -g --geometry -o --output -T --toplevel -t --format --hdr --tonemap -l --level -q --quality --jxl-speed --jxl-lossy --jxl-quality --delay -C --copy --stdout -v --verbose -h --help"
        COMPREPLY=( $(compgen -W "$opts" -- "$cur") )
        return
    fi

    COMPREPLY=( $(compgen -f -- "$cur") )
}

complete -F _milk milk
