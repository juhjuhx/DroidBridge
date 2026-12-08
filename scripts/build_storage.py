#!/usr/bin/env python3
"""Resolve a DropBridge build environment before any tooling can create outputs."""
import json
import os
import platform
import plistlib
import shlex
import shutil
import subprocess
import sys
from pathlib import Path

GIB = 1024**3


def disk_space(path, needed):
    free = shutil.disk_usage(path).free
    if free < needed * GIB:
        raise ValueError(f"{path} only has {free / GIB:.1f} GiB free (need {needed} GiB)")


def existing_parent(path):
    return next(parent for parent in (path, *path.parents) if parent.exists())


def require_volume(volume, identity, source, backing, image):
    if not volume.is_mount() or volume.stat().st_dev == source.stat().st_dev:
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


def build_environment(source, product, ci_target):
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
        disk_space(source, 12)
        disk_space(volume, max(4, int(option("DROPBRIDGE_BUILD_MIN_GIB", "8"))))
        if backing:
            disk_space(backing, 30)

    directories = {
        "DROPBRIDGE_BUILD_ROOT": root,
        "CARGO_TARGET_DIR": root / "cargo-target",
        "CARGO_BUILD_BUILD_DIR": root / "cargo-intermediate",
        "DROPBRIDGE_OUTPUT_DIR": source / ci_target if ci else root / "deliveries" / product,
        "TMPDIR": root / "tmp",
    }
    if not ci and option("DROPBRIDGE_CARGO_HOME"):
        directories["CARGO_HOME"] = Path(option("DROPBRIDGE_CARGO_HOME"))
    if product.startswith("linux-") or product == "windows-x64":
        directories.update(ZIG_LOCAL_CACHE_DIR=root / "zig-local",
                           ZIG_GLOBAL_CACHE_DIR=root / "zig-global")
    if product == "ios":
        directories.update(DROPBRIDGE_IOS_BUILD=root / "ios-build",
                           DROPBRIDGE_IOS_DERIVED_DATA=root / "ios-build/DerivedData")
    if product == "android":
        directories.update(GRADLE_USER_HOME=root / "gradle-home",
                           DROPBRIDGE_GRADLE_PROJECT_CACHE=root / "gradle-project-cache",
                           DROPBRIDGE_ANDROID_BUILD=root / "android-build",
                           DROPBRIDGE_ANDROID_JNI=root / "android-jni",
                           ANDROID_USER_HOME=root / "android-user")
    resolved = {name: Path(option("DROPBRIDGE_BUILD_TMPDIR" if name == "TMPDIR" else name,
                                 str(default))).resolve()
                for name, default in directories.items()}
    if not ci:
        for name, path in resolved.items():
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
    for name in ("ANDROID_HOME", "ANDROID_NDK_HOME", "ANDROID_AVD_HOME",
                 "JAVA_HOME", "DROPBRIDGE_TOOLS"):
        value = option(name)
        if value:
            env[name] = value
    return env


if __name__ == "__main__":
    try:
        source, product, ci_target = sys.argv[1:]
        environment = build_environment(Path(source).resolve(strict=True), product, ci_target)
        for name, value in environment.items():
            print(f"export {name}={shlex.quote(value)}")
    except (OSError, ValueError, subprocess.CalledProcessError, KeyError) as error:
        sys.exit(f"DropBridge build storage: {error}")
