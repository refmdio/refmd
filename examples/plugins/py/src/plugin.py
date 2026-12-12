""RefMD Python plugin entry point (runs inside RustPython on Micro-WASI)."""

import refmd


def handle(method, params):
    if method == "plugin.activate":
        refmd.log("Python Micro-WASI plugin activated!")
        return None
    if method == "command.run":
        cmd = (params or {}).get("command", "")
        refmd.call(
            "notifications.show",
            {"text": f"Hello from Python plugin ({cmd})!"},
        )
        return {"ok": True}
    raise ValueError(f"unknown method: {method}")
