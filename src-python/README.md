# insta360-rs for Python

File-oriented bindings for the portable `insta360-rs` INSV parser and stitch
pipeline. Wheels support standard CPython 3.11+ and free-threaded CPython 3.15+.
See the Rust crate documentation for supported cameras, calibration policy, and
current exporter capabilities.

Read the [Python documentation](docs/README.md) for installation, examples, the
complete API reference, and testing. The binding sources live in `src-python/`.

Run the Python suite from the SDK checkout:

```sh
cd src-python
uv run pytest
```

The editable build discovers FFmpeg and uses the SDK's cached native build when
needed. See [installation](docs/installation.md) for platform prerequisites and
[testing](docs/testing.md) for isolated wheel and source archive checks.

```python
from insta360_rs import probe

info = probe("recording.insv")
print(info.camera_name, info.video_tracks)
```

Extract all streams, audio, metadata, telemetry, and original trailer records
without stitching or calibration:

```python
from pathlib import Path
from insta360_rs import extract

report = extract(Path("recording.insv"), Path("recording-extracted"))
print(report.manifest_path, report.stream_count, report.record_count)
```

The target folder must be absent or empty and must not be a symbolic link. A
single path discovers its paired lens file; an explicit pair can be supplied as
a list. Extraction preserves raw packets and records, writes decoded metadata
and playable stream copies where supported, and publishes a JSON manifest. Video
and audio are copied without decoding or re-encoding. The call releases the GIL
and returns an `ExtractionReport` containing absolute output paths, counts, and
warnings.

For stitching, group physical settings in `OpticalConfig`. Each omitted
component stays automatic.

```python
from insta360_rs import Environment, Housing, OpticalConfig, StitchConfig

optics = OpticalConfig(housing=Housing.DIVE_CASE_PRO, environment=Environment.UNDERWATER)
config = StitchConfig(optics=optics)
```

When migrating, move the four optical keywords from `StitchConfig` into
`OpticalConfig`. The same type replaces `OpticalSelection` in probe and export
reports. See the
[configuration reference](docs/reference.md#configuration-and-enums).

Underwater color restoration is opt-in. AI uses `UnderwaterColorStyle.A` by
default. Pass a named preset such as `UnderwaterColorStyle.B` to
`UnderwaterColorOptions` when changing styles. See the
[Python guide](docs/guide.md) for an example.

Media acceleration is selected separately from the stitching backend. The
current implementation uses software decoding; this setting selects the HEVC
encoder. The default is automatic selection, and callers can explicitly require
hardware or software encoding:

```python
from insta360_rs import AudioPolicy, MediaAcceleration, export_video

export_video(
    "recording.insv",
    "stitched.mp4",
    acceleration=MediaAcceleration.HARDWARE,
    audio=AudioPolicy.DROP,
)
```

The default `AudioPolicy.COPY` retains compatible AAC/ALAC compressed packets
and their timing relative to video; cuts keep complete packets. Select `DROP` to
omit audio. A source without audio exports silently with a warning.

Stitching is selected with `StitchConfig(backend=ProcessingBackend.GPU)`. The
default `ProcessingBackend.AUTO` attempts GPU and reruns the complete export on
CPU after a typed GPU initialization/processing failure. Explicit CPU/GPU
requests remain strict. The Python extension enables the Rust `gpu` feature,
although Metal, D3D12, and Vulkan real-X5 qualification is still in progress.
Both `export_video` and `start_export_video` accept the same `acceleration=`
keyword; encoder `AUTO` retries eligible candidates when configuration/opening
fails, but not after encoding has begun.

An `<output>.insta360-rs-part` file is an incomplete internal muxing artifact,
not a preview. It may not open even if renamed to `.mp4` because the MP4 trailer
is written only at successful completion. Wait for the export API to return the
atomically published final path.

Wheels include the same licensed Insta360 and Studio data assets embedded by the
Rust crate, including the model files. They do not contain or link vendor
executables or runtime libraries. Project-authored code is licensed only under
Apache-2.0; the bundled vendor assets retain their original licensing as
described in the project `NOTICE.md` and provenance inventory.

X5 direction lock, gravity-referenced leveling, and supported sensor readout
correction run on both CPU and GPU. Use
`StitchConfig(stabilization=Stabilization.DIRECTION_LOCK, rolling_shutter=RollingShutterCorrection.REQUIRED)`
to require the complete motion path. `AUTO` permits unavailable readout
correction with a warning; `OFF` applies only global stabilization. See
[stabilization](../docs/stabilization.md) for exact metadata requirements and
six-axis heading limitations.

`StitchConfig(seam_blend=SeamBlend.SINGLE_BAND)` skips low-pass filtering
without changing alignment or motion correction. It may leave a brightness step
across the seam. The default `SeamBlend.AUTO` chooses the blend for the
calibrated lenses. See the [Python guide](docs/guide.md) for an example.
