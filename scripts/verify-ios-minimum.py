"""驗證實際封裝的 iOS App 與 XCFramework，包括原生組合語言物件。"""
from pathlib import Path
import plistlib
import re
import subprocess
import sys
import tempfile
from zipfile import ZipFile


def inspect(path, platform, library):
    output = subprocess.check_output(["xcrun", "otool", "-l", path], text=True)
    records = re.findall(r"cmd LC_BUILD_VERSION\s+cmdsize \d+\s+platform (\d+)\s+minos ([\d.]+)", output)
    if not records or any(p != platform or tuple(map(int, v.split("."))) > (16, 0, 0)
                          for p, v in records):
        raise ValueError(f"{path.name}: unexpected platform/minimum {set(records)}")
    if library:
        members = re.split(r"(?m)^.*?\(([^()]+\.o)\):\s*$", output)
        sha = [body for name, body in zip(members[1::2], members[2::2])
               if name.endswith("sha256-armv8-ios64.o")]
        if not sha or any(not re.search(r"\bminos 16\.0\s", body) for body in sha):
            raise ValueError(f"{path}: missing or incompatible SHA256 assembly")
    elif records != [(platform, "16.0")]:
        raise ValueError(f"{path}: expected iOS 16.0")
    print(path.name, len(records), sorted(set(records)), flush=True)


root = Path(sys.argv[1])
with tempfile.TemporaryDirectory() as tmp, ZipFile(root / "DropBridge.xcframework.zip") as framework:
    for sdk, platform, suffix in [("iphoneos", "2", ""), ("iphonesimulator", "7", "-simulator")]:
        lib = f"DropBridge.xcframework/ios-arm64{suffix}/libdropbridge_mobile.a"
        inspect(Path(framework.extract(lib, tmp)), platform, True)
        with ZipFile(root / f"DropBridge-{sdk}-unsigned.app.zip") as app:
            if plistlib.loads(app.read("DropBridge.app/Info.plist"))["MinimumOSVersion"] != "16.0":
                raise ValueError(f"{sdk}: incorrect MinimumOSVersion")
            inspect(Path(app.extract("DropBridge.app/DropBridge", tmp)), platform, False)
