#!/bin/sh
# Source from a build entry point, then call with workspace, product and CI output.
dropbridge_build_env() {
    dropbridge_exports=$(python3 "$1/scripts/build_storage.py" "$@") || return
    eval "$dropbridge_exports"
}
