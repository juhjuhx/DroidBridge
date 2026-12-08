#!/bin/sh
# Requires clang, lld-link (LLVM) and an already built Windows x64 daemon.
# Usage: sh build.sh /absolute/path/bridge-daemon.exe /absolute/path/DropBridge.exe
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
DAEMON=$1; OUT=$2
case "$DAEMON" in /*) ;; *) echo 'Use absolute daemon path' >&2; exit 2;; esac
case "$OUT" in /*) ;; *) echo 'Use absolute output path' >&2; exit 2;; esac
T=$(mktemp -d); trap 'rm -rf "$T"' EXIT HUP INT TERM
cd "$T"
for name in kernel32 shell32 user32 winhttp; do lld-link /lib /def:"$HERE/$name.def" /machine:x64 /out:"$name.lib"; done
# Stage both resources with fixed names for assembly and COFF linking.
cp "$DAEMON" daemon.exe
cp "$HERE/icon.res" icon.res
cat >payload.s <<'ASM'
.section .rdata,"dr"
.globl payload_start
.globl payload_end
payload_start:
.incbin "daemon.exe"
payload_end:
ASM
clang --target=x86_64-pc-windows-msvc -c payload.s -o payload.obj
HASH=$("${PYTHON:-python3}" -c 'from pathlib import Path; import hashlib,sys; print(hashlib.sha256(Path(sys.argv[1]).read_bytes()).hexdigest())' "$DAEMON")
printf '#define DAEMON_CACHE_FILE L"bridge-daemon-%s.exe"\n' "$HASH" > payload-name.h
clang --target=x86_64-pc-windows-msvc -O2 -ffreestanding -fno-builtin -fno-stack-protector -include payload-name.h -c "$HERE/launcher.c" -o launcher.obj
lld-link /machine:x64 /subsystem:windows /entry:mainCRTStartup /nodefaultlib /out:"$OUT" launcher.obj payload.obj icon.res kernel32.lib shell32.lib user32.lib winhttp.lib
