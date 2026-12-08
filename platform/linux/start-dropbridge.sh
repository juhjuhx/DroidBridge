#!/bin/sh
set -eu
umask 077
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
bin="$here/bridge-daemon"
if [ ! -x "$bin" ]; then bin=$(command -v bridge-daemon); fi
state="${XDG_DATA_HOME:-$HOME/.local/share}/DropBridge/runtime"
mkdir -p "$state"
descriptor="$state/management-url.txt"
ready() {
    [ -s "$descriptor" ] || return 1
    url=$(cat "$descriptor")
    case "$url" in http://127.0.0.1:*'/#token='*) ;; *) return 1 ;; esac
    port=${url#http://127.0.0.1:}; port=${port%%/*}
    token=${url##*#token=}
    case "$port" in ''|*[!0-9]*) return 1 ;; esac
    case "$token" in ''|*[!0-9A-Fa-f]*) return 1 ;; esac
    [ "${#port}" -le 5 ] && [ "$port" -gt 0 ] && [ "$port" -le 65535 ] || return 1
    [ "${#token}" -eq 32 ] && [ "$url" = "http://127.0.0.1:$port/#token=$token" ] || return 1
    curl --noproxy '*' -fsS --max-time 1 -H "X-DropBridge-Token: $token" "http://127.0.0.1:$port/api/ready" >/dev/null 2>&1
}

if ready; then exec xdg-open "$url"; fi
exec 9>"$state/.launcher.lock"
pid=''
if flock -n 9; then
    if ready; then exec xdg-open "$url" 9>&-; fi
    "$bin" serve --port 0 9>&- & pid=$!
    trap 'kill "$pid" 2>/dev/null || true' EXIT
    trap 'exit 1' INT TERM HUP
fi
i=0
while [ "$i" -lt 150 ]; do
    if ready; then
        if [ -z "$pid" ]; then exec xdg-open "$url" 9>&-; fi
        xdg-open "$url" 9>&- &
        opener=$!
        # Some handlers run the browser in the foreground. Release our lock as
        # soon as the service exits, even if the user keeps the browser open.
        while kill -0 "$opener" 2>/dev/null && kill -0 "$pid" 2>/dev/null; do
            sleep .3
        done
        if ! kill -0 "$opener" 2>/dev/null; then wait "$opener" || exit 1; fi
        wait "$pid"
        trap - EXIT
        exit 0
    fi
    [ -z "$pid" ] || kill -0 "$pid" 2>/dev/null || break
    sleep .1
    i=$((i+1))
done
echo 'DropBridge 本機管理服務未就緒。' >&2
exit 1
