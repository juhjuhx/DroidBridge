#!/bin/sh
# Source from a build entry point, then call with workspace, product and CI output.
dropbridge_build_env() {
    dropbridge_workspace=$1
    dropbridge_product=$2
    dropbridge_ci_target=$3
    dropbridge_exports=$(python3 "$1/scripts/build_storage.py" "$@") || return
    eval "$dropbridge_exports"
}

dropbridge_run() {
    if [ "${GITHUB_ACTIONS:-}" = true ] && [ -n "${RUNNER_TEMP:-}" ]; then
        "$@"
    else
        python3 "$dropbridge_workspace/scripts/build_storage.py" "$dropbridge_workspace" \
            "$dropbridge_product" "$dropbridge_ci_target" --run "$@"
    fi
}

# Local targets must already exist. Only hosted jobs provision toolchains.
dropbridge_target() {
    if [ "${GITHUB_ACTIONS:-}" = true ] && [ -n "${RUNNER_TEMP:-}" ]; then
        rustup target add "$1"
    elif ! rustup target list --installed | grep -Fxq "$1"; then
        echo "Missing local Rust target $1. Use hosted QA." >&2
        return 1
    fi
}
