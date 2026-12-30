# Drive the real player in an isolated environment. Source it from bash (not zsh):
#
#   . tools/harness.sh
#   start 140 38            # open the player in a private tmux server
#   k /; k -l "some song"; k Enter; wait_for '[0-9]:[0-9][0-9] │' 10
#   click 40 6; screen; $MX status
#
# Settings, state, downloads and cache live in a temporary directory, so the user's own
# player, login and queue are untouched. Sound goes to a silent output. Everything is
# stopped and deleted when the shell exits.

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
MX=${MX:-$HERE/target/release/musex}
BOX=$(mktemp -d)
# Sound must still reach the user's sound server although the runtime directory moves.
export PULSE_SERVER=${PULSE_SERVER:-unix:${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/pulse/native}
export XDG_RUNTIME_DIR=$BOX/run XDG_CONFIG_HOME=$BOX/config XDG_STATE_HOME=$BOX/state XDG_DATA_HOME=$BOX/data XDG_CACHE_HOME=$BOX/cache
export COLORTERM=truecolor PULSE_SINK=musex_test
mkdir -p "$XDG_RUNTIME_DIR" "$XDG_STATE_HOME/musex"
chmod 700 "$XDG_RUNTIME_DIR"
# Never add test plays to anyone's history.
echo '{"history":false,"autoplay":false}' > "$XDG_STATE_HOME/musex/state.json"
SINK=$(pactl load-module module-null-sink sink_name=musex_test)

T() { tmux -L "musex-test-$$" "$@"; }
finish() {
    "$MX" quit
    T kill-server 2>/dev/null
    pactl unload-module "$SINK"
    rm -rf "$BOX"
}
trap finish EXIT

# start WIDTH HEIGHT [arguments for musex]
start() {
    local w=$1 h=$2
    shift 2
    T -f /dev/null new-session -d -x "$w" -y "$h" "$MX $* 2>$BOX/errors"
    sleep 1
}
# Press keys, as understood by tmux send-keys (-l for literal text).
k() { T send-keys -t 0 "$@"; sleep .15; }
# Mouse: button column row M|m. Buttons: 0 left, 2 right, 32 left drag, 64/65 wheel up/down.
mouse() { T send-keys -t 0 -l $'\e['"<$1;$2;$3$4"; sleep .1; }
click() { mouse 0 "$1" "$2" M; mouse 0 "$1" "$2" m; }
screen() { T capture-pane -p -t 0; }
# wait_for REGEX [SECONDS]: until it is on screen
wait_for() {
    for _ in $(seq $((${2:-10} * 5))); do
        screen | grep -qE "$1" && return 0
        sleep .2
    done
    echo "timed out waiting for: $1" >&2
    return 1
}
# Until a song is audibly playing. A first song takes about 5 seconds.
wait_playing() {
    for _ in $(seq 100); do
        "$MX" status | grep -qE '▶.* [0-9]+:[0-9][1-9]/' && return 0
        sleep .2
    done
    echo "nothing is playing" >&2
    return 1
}
# picture FILE.png: the screen in color. Needs aha and chromium.
picture() {
    { echo '<meta charset=utf8><style>body{margin:8px;background:#141414;color:#d0d0d0}pre{font:14px/17px monospace;margin:0}</style><pre>'; T capture-pane -e -p -t 0 | aha -n; echo '</pre>'; } > "$BOX/p.html"
    chromium --headless --no-sandbox --user-data-dir="$BOX/chromium" --window-size="${2:-1240,680}" --screenshot="$(realpath "$1")" "file://$BOX/p.html" 2>/dev/null
}
