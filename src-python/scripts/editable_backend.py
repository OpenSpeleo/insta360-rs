"""Prepare the checkout's FFmpeg SDK before Maturin builds an editable install."""

import os
import runpy
import shutil
import subprocess
import sys
from pathlib import Path

import maturin

PACKAGE = Path(__file__).resolve().parent.parent
CHECKOUT_SETUP = PACKAGE.parent / "scripts/ci/ffmpeg_build_env.py"


def __getattr__(name):
    """Delegate regular wheels, source archives and metadata hooks to Maturin."""
    return getattr(maturin, name)


def get_requires_for_build_editable(config_settings=None):
    requirements = maturin.get_requires_for_build_editable(config_settings)
    if sys.platform.startswith("linux"):
        # Maturin uses patchelf to retain Cargo's library search paths on ELF.
        requirements.append("patchelf")
    elif sys.platform in ("darwin", "win32") and CHECKOUT_SETUP.is_file():
        try:
            import tomllib
        except ModuleNotFoundError:
            import tomli as tomllib

        with (PACKAGE / "pyproject.toml").open("rb") as manifest:
            groups = tomllib.load(manifest)["dependency-groups"]
        requirements.extend(groups["native-cmake"])
        requirements.extend(groups["ninja"])
    return requirements


def pkg_config_environment(env):
    """Select the same pkg-config tool and metadata as Cargo's pkg-config crate."""
    host = subprocess.check_output(
        [env.get("RUSTC", "rustc"), "--print", "host-tuple"],
        cwd=PACKAGE,
        env=env,
        text=True,
    ).strip()
    target = env.get("CARGO_BUILD_TARGET", host)
    kind = "HOST" if target == host else "TARGET"
    configured = env.copy()
    for name in (
        "PKG_CONFIG",
        "PKG_CONFIG_PATH",
        "PKG_CONFIG_LIBDIR",
        "PKG_CONFIG_SYSROOT_DIR",
    ):
        for key in (
            f"{name}_{target}",
            f"{name}_{target.replace('-', '_')}",
            f"{kind}_{name}",
        ):
            key = key.upper() if os.name == "nt" else key
            if key in env:
                configured[name] = env[key]
                break
    return configured


def runtime_directory(env):
    """Locate the selected native SDK for the macOS or Windows loader."""
    windows = sys.platform == "win32"
    if prefix := env.get("FFMPEG_DIR"):
        directory = (Path(prefix) / ("bin" if windows else "lib")).resolve()
        return directory if directory.is_dir() else None
    if windows:
        from editable_windows import vcpkg_ffmpeg_prefix

        # ffmpeg-sys-next probes vcpkg before pkg-config. A static port has
        # no FFmpeg DLL directory, even if an unrelated shared SDK is present.
        if prefix := vcpkg_ffmpeg_prefix(env):
            dll_dir = prefix / "bin"
            return dll_dir if any(dll_dir.glob("*avcodec*.dll")) else None
    env = pkg_config_environment(env)
    pkg_config = shutil.which(env.get("PKG_CONFIG", "pkg-config"), path=env.get("PATH"))
    if pkg_config is None and "PKG_CONFIG" not in env:
        pkg_config = shutil.which("pkgconf", path=env.get("PATH"))
    if pkg_config:
        variable = "prefix" if windows else "libdir"
        result = subprocess.run(
            [pkg_config, f"--variable={variable}", "libavcodec"],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if result.returncode == 0 and (value := result.stdout.strip()):
            directory = (Path(value) / "bin" if windows else Path(value)).resolve()
            return directory if directory.is_dir() else None
    return None


def build_editable(wheel_directory, config_settings=None, metadata_directory=None):
    # The released sdist uses the developer's installed FFmpeg development SDK.
    env = (
        runpy.run_path(str(CHECKOUT_SETUP))["prepare_environment"]()
        if CHECKOUT_SETUP.is_file()
        else os.environ.copy()
    )
    directory = runtime_directory(env) if sys.platform in ("darwin", "win32") else None
    if sys.platform == "darwin" and directory:
        env["INSTA360_EDITABLE_FFMPEG_LIB"] = str(directory)

    previous = {
        key: os.environ.get(key) for key in env if os.environ.get(key) != env[key]
    }
    try:
        os.environ.update({key: env[key] for key in previous})
        wheel = maturin.build_editable(
            wheel_directory, config_settings, metadata_directory
        )
    finally:
        for key, original in previous.items():
            if original is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = original
    if sys.platform == "win32" and directory:
        from editable_windows import register_dll_directory

        register_dll_directory(Path(wheel_directory) / wheel, directory)
    return wheel
