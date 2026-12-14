#!/usr/bin/env python3
"""Resolve a DropBridge build environment before any tooling can create outputs."""
import json
import os
import platform
import plistlib
import shlex
import shutil
import signal
import subprocess
import sys
from pathlib import Path

GIB = 1024**3
HOST_FLOOR = 12
BUILD_START = 25
AVD_START = 18


def disk_space(path, needed):
    free = shutil.disk_usage(path).free
    if free < needed * GIB:
        raise ValueError(f"{path} only has {free / GIB:.1f} GiB free (need {needed} GiB)")


def existing_parent(path):
    return next(parent for parent in (path, *path.parents) if parent.exists())


def require_volume(volume, identity, source, backing, image):
    anchor = Path("/System/Volumes/Data") if platform.system() == "Darwin" else source
    if not volume.is_mount() or volume.stat().st_dev == anchor.stat().st_dev:
        raise ValueError(f"build volume is not a separate mounted filesystem: {volume}")
    if platform.system() == "Darwin":
        info = plistlib.loads(subprocess.check_output(["diskutil", "info", "-plist", volume]))
        if info.get("FilesystemType") != "apfs" or info.get("VolumeUUID") != identity:
            raise ValueError(f"expected the configured APFS volume at {volume}")
        if image:
            images = plistlib.loads(subprocess.check_output(["hdiutil", "info", "-plist"]))["images"]
            matching = [Path(entry["image-path"]).resolve() for entry in images
                        if any(entity.get("mount-point") == str(volume)
                               for entity in entry["system-entities"])]
            if matching != [image] or not backing or not backing.is_mount():
                raise ValueError("APFS image or its backing mount does not match the configuration")
            if not image.is_relative_to(backing) or image.stat().st_dev != backing.stat().st_dev:
                raise ValueError(f"configured image is not on {backing}")
    else:
        fs, uuid = subprocess.check_output(
            ["findmnt", "-n", "-o", "FSTYPE,UUID", "--mountpoint", volume], text=True
        ).split()
        if fs not in {"ext4", "ext3", "xfs", "btrfs", "zfs", "f2fs", "apfs"} or uuid != identity:
            raise ValueError(f"unexpected build filesystem or UUID: {volume}")


def monitored(command, env, reserves):
    # The session leader stays waitable until the last owned group member stops.
    # Never signal a group after its leader has been reaped (PID reuse).
    import time

    if not all(hasattr(os, name) for name in ("waitid", "P_PID", "WEXITED", "WNOHANG", "WNOWAIT")):
        raise ValueError("local monitoring needs a preinstalled Python with waitid/WNOWAIT; use hosted QA")

    stop_signal = None

    def stop(signum, frame):
        nonlocal stop_signal
        if stop_signal is None:
            stop_signal = signum

    signals = (signal.SIGTERM, signal.SIGHUP, signal.SIGINT)
    old = {sig: signal.signal(sig, stop) for sig in signals}
    try:
        with subprocess.Popen(command, env={**os.environ, **env}, start_new_session=True) as child:
            def live_members():
                listing = subprocess.check_output(["ps", "-axo", "pgid=,stat="], text=True, timeout=2)
                return any(int(group) == child.pid and not state.startswith("Z")
                           for group, state in (line.split(None, 1) for line in listing.splitlines() if line.strip()))

            def send(sig):
                try:
                    os.killpg(child.pid, sig)
                except ProcessLookupError:
                    pass

            def wait_group(seconds):
                deadline = time.monotonic() + seconds
                while live_members():
                    if time.monotonic() >= deadline:
                        return False
                    time.sleep(0.05)
                return True

            completed = False
            leaked = False
            try:
                next_check = time.monotonic() + 2
                while True:
                    if stop_signal is not None:
                        raise SystemExit(128 + stop_signal)
                    state = os.waitid(os.P_PID, child.pid, os.WEXITED | os.WNOHANG | os.WNOWAIT)
                    if state is not None and state.si_pid == child.pid:
                        completed = True
                        break
                    now = time.monotonic()
                    if now >= next_check:
                        for path, device, floor in reserves:
                            if path.stat().st_dev != device:
                                raise ValueError(f"mount changed: {path}")
                            disk_space(path, floor)
                        next_check = now + 2
                    time.sleep(0.05)
            finally:
                try:
                    leaked = live_members()
                    if leaked:
                        send(signal.SIGTERM)
                        if not wait_group(5):
                            send(signal.SIGKILL)
                            if not wait_group(2):
                                raise ValueError("owned build group did not stop")
                except Exception:
                    # A failing process-list probe must not leave a live writer.
                    send(signal.SIGKILL)
                    raise
                finally:
                    child.wait(timeout=5)
            if stop_signal is not None:
                return 128 + stop_signal
            if completed and leaked:
                raise ValueError("build command exited while an owned descendant remained; group stopped")
            return child.returncode if child.returncode >= 0 else 128 - child.returncode
    finally:
        for sig, handler in old.items():
            signal.signal(sig, handler)


def build_environment(source, product, ci_target, reserves=None):
    local = source / ".dropbridge-build.local.json"
    config = json.loads(local.read_text()) if local.exists() else {}

    def option(name, default=""):
        return os.environ.get(name) or config.get(name) or default

    ci = os.environ.get("GITHUB_ACTIONS") == "true" and os.environ.get("RUNNER_TEMP")
    if ci:
        root = Path(ci).resolve(strict=True) / "dropbridge-build"
    else:
        required = [option(name) for name in
                    ("DROPBRIDGE_BUILD_VOLUME", "DROPBRIDGE_VOLUME_UUID", "DROPBRIDGE_BUILD_ROOT")]
        if not all(required):
            raise ValueError("configure DROPBRIDGE_BUILD_VOLUME, DROPBRIDGE_VOLUME_UUID and DROPBRIDGE_BUILD_ROOT")
        volume_name, identity, root_name = required
        volume = Path(volume_name).resolve(strict=True)
        root = Path(root_name).resolve()
        image_name = option("DROPBRIDGE_BUILD_IMAGE")
        backing_name = option("DROPBRIDGE_BACKING_VOLUME")
        image = Path(image_name).resolve(strict=True) if image_name else None
        backing = Path(backing_name).resolve(strict=True) if backing_name else None
        require_volume(volume, identity, source, backing, image)
        if not root.is_relative_to(volume):
            raise ValueError(f"build root must be under {volume}")
        if root.is_relative_to(source):
            raise ValueError("build root must not be inside the source tree")
        darwin = platform.system() == "Darwin"
        data = Path("/System/Volumes/Data") if darwin else source
        if darwin:
            if not image or not backing:
                raise ValueError("configure the APFS image and backing volume")
            info = plistlib.loads(subprocess.check_output(["diskutil", "info", "-plist", backing]))
            if not info.get("VolumeUUID") or info["VolumeUUID"] != option("DROPBRIDGE_BACKING_UUID"):
                raise ValueError("unexpected physical backing UUID")

        def check(path, floor, peak):
            disk_space(path, floor + peak)
            if reserves is not None:
                reserves.append((path, path.stat().st_dev, floor))

        avd = product == "avd"
        host_peak = int(option("DROPBRIDGE_HOST_PEAK_GIB", "0"))
        peak = max(1, int(option("DROPBRIDGE_BUILD_PEAK_GIB", "4")))
        start = AVD_START if avd else BUILD_START
        check(data, HOST_FLOOR, max(start - HOST_FLOOR, host_peak))
        check(volume, max(8, int(option("DROPBRIDGE_BUILD_MIN_GIB", "8"))), peak)
        if backing:
            check(backing, 30, peak * (2 if avd else 1))

        def android_directory(kind, name):
            prefix = "DROPBRIDGE_" + kind
            mount = Path(option(prefix + "_VOLUME", str(volume))).resolve(strict=True)
            if mount != volume:
                bundle = Path(option(prefix + "_IMAGE")).resolve(strict=True) if darwin else None
                require_volume(mount, option(prefix + "_UUID"), source, backing, bundle)
                check(mount, 1, peak if kind == "AVD" else 0)
            path = Path(option(name)).resolve(strict=True)
            if not path.is_dir() or not path.is_relative_to(mount) or path.stat().st_dev != mount.stat().st_dev:
                raise ValueError(f"{name} outside verified {kind} volume")
            return path

        if product in ("android", "avd"):
            sdk = android_directory("SDK", "ANDROID_HOME")
            if not (sdk / "platform-tools/adb").is_file():
                raise ValueError("missing Android platform-tools")
        if product == "android":
            # SDK components may be symlinks to a shared, preinstalled toolchain.
            ndk = Path(option("ANDROID_NDK_HOME")).resolve(strict=True)
            if ndk != (sdk / "ndk" / ndk.name).resolve(strict=True) or not (ndk / "source.properties").is_file():
                raise ValueError("NDK must be installed in the configured SDK")
        if avd:
            home = android_directory("AVD", "ANDROID_AVD_HOME")
            for ini in home.glob("*.ini"):
                paths = [line[5:] for line in ini.read_text().splitlines() if line.startswith("path=")]
                if len(paths) != 1 or not Path(paths[0]).resolve(strict=True).is_relative_to(home):
                    raise ValueError("AVD data outside ANDROID_AVD_HOME")

    directories = {
        "DROPBRIDGE_BUILD_ROOT": root,
        "CARGO_TARGET_DIR": root / "cargo-target",
        "CARGO_BUILD_BUILD_DIR": root / "cargo-intermediate",
        "DROPBRIDGE_OUTPUT_DIR": source / ci_target if ci else root / "deliveries" / product,
        "TMPDIR": root / "tmp",
    }
    if not ci:
        directories["CARGO_HOME"] = Path(option("DROPBRIDGE_CARGO_HOME", str(root / "cargo-home")))
    if product.startswith("linux-") or product == "windows-x64":
        directories.update(ZIG_LOCAL_CACHE_DIR=root / "zig-local",
                           ZIG_GLOBAL_CACHE_DIR=root / "zig-global")
    if product == "ios":
        directories.update(DROPBRIDGE_IOS_BUILD=root / "ios-build",
                           DROPBRIDGE_IOS_DERIVED_DATA=root / "ios-build/DerivedData")
    if product in ("android", "avd"):
        directories.update(GRADLE_USER_HOME=root / "gradle-home",
                           DROPBRIDGE_GRADLE_PROJECT_CACHE=root / "gradle-project-cache",
                           DROPBRIDGE_ANDROID_BUILD=root / "android-build",
                           DROPBRIDGE_ANDROID_JNI=root / "android-jni",
                           ANDROID_USER_HOME=root / "android-user")
    resolved = {name: Path(option("DROPBRIDGE_BUILD_TMPDIR" if name == "TMPDIR" else name,
                                 str(default))).resolve()
                for name, default in directories.items()}
    if not ci:
        resolved["CARGO_HOME"] = directories["CARGO_HOME"].resolve()
        for name, path in resolved.items():
            # A verified external volume may hold source and build siblings.
            # The root itself can be their common ancestor, but generated
            # directories must never contain or be contained by the source.
            if name != "DROPBRIDGE_BUILD_ROOT" and (path.is_relative_to(source) or source.is_relative_to(path)):
                raise ValueError(f"{name} overlaps the source tree: {path}")
            parent = existing_parent(path)
            if not path.is_relative_to(volume) or parent.stat().st_dev != volume.stat().st_dev:
                raise ValueError(f"{name} is outside the verified volume: {path}")
        if any(not os.access(existing_parent(path), os.W_OK) for path in resolved.values()):
            raise ValueError("no write permission on the verified build volume")
    for path in resolved.values():
        path.mkdir(parents=True, exist_ok=True)
    env = {name: str(path) for name, path in resolved.items()}
    env.update(CARGO_BUILD_JOBS=option("CARGO_BUILD_JOBS", "2"),
               CARGO_INCREMENTAL=option("CARGO_INCREMENTAL", "0"))
    if not ci and product in ("android", "avd"):
        env["ANDROID_SDK_ROOT"] = str(sdk)
    for name in ("ANDROID_HOME", "ANDROID_NDK_HOME", "ANDROID_AVD_HOME",
                 "JAVA_HOME", "DROPBRIDGE_TOOLS"):
        value = option(name)
        if value:
            env[name] = value
    return env


if __name__ == "__main__":
    try:
        source, product, ci_target, *args = sys.argv[1:]
        reserves = []
        environment = build_environment(Path(source).resolve(strict=True), product, ci_target, reserves)
        if args:
            if args[0] != "--run" or len(args) < 2:
                raise ValueError("expected --run COMMAND")
            sys.exit(monitored(args[1:], environment, reserves))
        for name, value in environment.items():
            print(f"export {name}={shlex.quote(value)}")
    except (OSError, ValueError, subprocess.CalledProcessError, KeyError) as error:
        sys.exit(f"DropBridge build storage: {error}. Use hosted QA if local storage is unavailable.")
