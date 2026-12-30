# fish completions for milk

complete -c milk -s c -l cursor -d 'Include cursor in the screenshot'
complete -c milk -s s -l select -d 'Interactive freeze-frame window/region selector'
complete -c milk -s g -l geometry -r -d 'Capture region "X,Y WxH" or "-" from stdin'
complete -c milk -s o -l output -x -a '(
    command -q swaymsg; and swaymsg -t get_outputs 2>/dev/null | string match -r \'"name": "([^"]+)"\' | string match -rv \'"name":\'
)' -d 'Capture a specific Wayland output'
complete -c milk -s T -l toplevel -x -a '(
    command -q swaymsg; and swaymsg -t get_tree 2>/dev/null | string match -r \'"foreign_toplevel_identifier": "([^"]+)"\' | string match -rv \'"foreign_toplevel_identifier":\'
)' -d 'Capture a specific foreign toplevel identifier'
complete -c milk -s t -l format -x -a 'png ppm jxl jpg uhdr' -d 'Output image format'
complete -c milk -l hdr -d 'Preserve native 10/16-bit HDR data'
complete -c milk -l tonemap -x -a 'bt2390 clip agx' -d 'HDR-to-SDR tone mapping algorithm'
complete -c milk -s l -l level -x -a '0 1 2 3 4 5 6 7 8 9' -d 'PNG compression level (0-9)'
complete -c milk -s q -l quality -x -d 'JPEG / UltraHDR quality (1-100)'
complete -c milk -l jxl-speed -x -a '1 2 3 4 5 6 7 8 9 10' -d 'JXL encoding speed (1-10)'
complete -c milk -l jxl-lossy -d 'Enable lossy VarDCT compression for JXL'
complete -c milk -l jxl-quality -x -d 'Butteraugli distance for lossy JXL'
complete -c milk -l delay -x -d 'Delay capture by N seconds'
complete -c milk -s C -l copy -d 'Copy encoded image to Wayland clipboard'
complete -c milk -l stdout -d 'Write raw image bytes to stdout'
complete -c milk -s v -l verbose -d 'Print capture/transform/encode timings'
complete -c milk -s h -l help -d 'Display usage information'
