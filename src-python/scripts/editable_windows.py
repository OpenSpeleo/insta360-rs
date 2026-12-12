"""Register the selected FFmpeg DLL directory in a Windows editable install."""

import base64
import hashlib
import os
import tempfile
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile


def vcpkg_ffmpeg_prefix(env: dict[str, str]) -> Path | None:
    """Find the installed FFmpeg port selected by vcpkg-rs for Windows x64."""
    if any(
        k in env
        for k in ("VCPKGRS_DISABLE", "NO_VCPKG", "VCPKGRS_NO_FFMPEG", "FFMPEG_NO_VCPKG")
    ):
        return None
    if root := env.get("VCPKG_ROOT"):
        root = Path(root)
    elif local := env.get("LOCALAPPDATA"):
        # vcpkg integrate install records the toolchain in MSBuild's per-user
        # targets. vcpkg-rs takes the first Project attribute from this file.
        targets = Path(local) / "vcpkg/vcpkg.user.targets"
        if not targets.is_file():
            return None
        project = (
            targets.read_text(encoding="utf-8-sig")
            .partition('Project="')[2]
            .partition('"')[0]
        )
        if len(Path(project).parents) < 4:
            return None
        root = Path(project).parents[3]
    else:
        return None
    if not (root / ".vcpkg-root").is_file():
        return None

    # ffmpeg-sys enables VCPKGRS_DYNAMIC before probing vcpkg. Its default
    # x64/MSVC triplet is x64-windows, with VCPKGRS_TRIPLET taking precedence.
    triplet = env.get("VCPKGRS_TRIPLET", "x64-windows")
    installed = root / "installed"
    # vcpkg-rs opens the port's versioned file manifest under this directory.
    if any((installed / "vcpkg/info").glob(f"ffmpeg_*_{triplet}.list")):
        return (installed / triplet).resolve()
    return None


def register_dll_directory(wheel_path: Path, dll_dir: Path) -> None:
    """Add a startup file to Maturin's editable wheel and update its RECORD."""
    dll_dir = dll_dir.resolve(strict=True)
    if not dll_dir.is_dir():
        raise NotADirectoryError(dll_dir)
    filename = "insta360_rs_ffmpeg.pth"
    # site can process the same directory more than once during startup. Keep the
    # handle alive until shutdown and tolerate a checkout removed after install.
    line = (
        f"import os, sys; p = {ascii(str(dll_dir))}; "
        "os.path.isdir(p) and not hasattr(sys, '_insta360_rs_ffmpeg_dlls') and "
        "setattr(sys, '_insta360_rs_ffmpeg_dlls', os.add_dll_directory(p))\n"
    ).encode("ascii")
    digest = base64.urlsafe_b64encode(hashlib.sha256(line).digest()).rstrip(b"=")
    row = f"{filename},sha256={digest.decode('ascii')},{len(line)}\n".encode("ascii")

    with tempfile.TemporaryDirectory(dir=wheel_path.parent) as directory:
        updated = Path(directory) / wheel_path.name
        with ZipFile(wheel_path) as source, ZipFile(updated, "w", ZIP_DEFLATED) as dest:
            (record,) = (
                p for p in source.namelist() if p.endswith(".dist-info/RECORD")
            )
            if filename in source.namelist():
                raise ValueError(f"Editable wheel already contains {filename}")
            for member in source.infolist():
                if member.filename != record:
                    dest.writestr(member, source.read(member))
            dest.writestr(filename, line)
            dest.writestr(record, source.read(record).rstrip(b"\r\n") + b"\n" + row)
        os.replace(updated, wheel_path)
