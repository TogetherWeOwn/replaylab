"""Start the Windows desktop with a local error record when no console is available."""

import ctypes
import os
import sys
import traceback
from pathlib import Path


def desktop_paths():
    buf = ctypes.create_unicode_buffer(260)
    if not os.environ.get("SystemRoot") and ctypes.windll.kernel32.GetWindowsDirectoryW(
        buf, 260
    ):
        os.environ["SystemRoot"] = buf.value
    for key, folder in (("LOCALAPPDATA", 28), ("USERPROFILE", 40), ("APPDATA", 26)):
        if (
            not os.environ.get(key)
            and ctypes.windll.shell32.SHGetFolderPathW(None, folder, None, 0, buf) == 0
        ):
            os.environ[key] = buf.value
    windows = Path(os.environ["SystemRoot"])
    os.environ["PATH"] = os.pathsep.join(
        [
            str(Path(sys.executable).parent),
            str(windows / "System32"),
            str(windows),
            os.environ.get("PATH", ""),
        ]
    )
    if not os.environ.get("TEMP") and os.environ.get("LOCALAPPDATA"):
        os.environ["TEMP"] = str(Path(os.environ["LOCALAPPDATA"]) / "Temp")


if __name__ == "__main__":
    try:
        desktop_paths()
        from gui import main

        main()
    except Exception as error:
        reason = "ReplayLab Studio could not start.\n" + str(error)
        try:
            path = Path(__file__).with_name("startup-error.txt")
            path.write_text(traceback.format_exc(), encoding="utf-8")
            reason += "\n\nDetails saved in " + str(path)
        except OSError:
            pass
        ctypes.windll.user32.MessageBoxW(None, reason, "ReplayLab Studio", 0x10)
        raise
