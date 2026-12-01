"""Patch the Phoenix startup paths in the decoded Discord 357200 base APK."""

from pathlib import Path
import re
import sys


def patch_method(path, declaration, transform):
    source = path.read_text()
    method = re.compile(rf"^{re.escape(declaration)}\n(.*?)^\.end method$", re.M | re.S)
    patched, count = method.subn(lambda match: (
        f"{declaration}\n{transform(match[1])}.end method"
    ), source)
    if count != 1:
        raise SystemExit(f"Expected one {declaration} in {path}")
    path.write_text(patched)


def force_phoenix(body):
    if '"launch_client"' not in body or '"unhealthy_phoenix_launches"' not in body:
        raise SystemExit("Unsupported Phoenix launch preference method")
    return "    .locals 1\n\n    const/4 v0, 0x1\n    return v0\n"


def load_workshop(body):
    host_load = '    invoke-static {v0}, Ljava/lang/System;->loadLibrary(Ljava/lang/String;)V\n'
    if body.count(host_load) != 1 or '"libdiscord_wasm_host"' not in body:
        raise SystemExit("Unsupported Phoenix native startup method")
    workshop_load = '    const-string v0, "workshop_client"\n' + host_load
    return body.replace(host_load, host_load + "\n" + workshop_load)


decoded = Path(sys.argv[1]) / "smali/com/discord"
patch_method(
    decoded / "phoenix_launch/PhoenixLaunch.smali",
    ".method public static g(Landroid/content/ContextWrapper;)Z",
    force_phoenix,
)
patch_method(
    decoded / "nativeapp/FatClient.smali",
    ".method public final declared-synchronized e(Landroid/app/Application;)V",
    load_workshop,
)
