# Public API reference

The package's [`__init__.pyi`](../python/insta360_rs/__init__.pyi) is the
complete typed interface. All names below are exported from `insta360_rs`;
`__version__` matches installed distribution metadata. Native implementation
names prefixed with `_` are private.

## Inputs and ownership

`PathInput = str | os.PathLike[str]`;
`Inputs = PathInput | Sequence[PathInput]`. Use strings, `pathlib.Path`, or
objects returning strings from `__fspath__`. Bytes paths are outside this
contract. Empty sequences and missing inputs raise typed errors. A single input
discovers its conventional `_00_`/`_10_` sibling; explicit pairs are validated
and sorted into canonical input order.

Result paths are `pathlib.Path`. Native result objects have read-only properties
and no public constructor. List and byte getters return owned Python values;
editing a returned list does not mutate native state. `StitchConfig` is mutable.
Frame and packet bytes remain valid after subsequent reads and after the reader
or source is collected. Open readers own independent positions and require the
original input files to remain present and unchanged.

## Functions

| Function                                         | Behavior and return value                                                                                                                                     |
| ------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `probe(input)`                                   | Read INSV metadata without decoding; returns `MediaInfo`.                                                                                                     |
| `open_media(input)`                              | Open original container streams without calibration or materializing files; returns `MediaSource`.                                                            |
| `extract(input, output_dir)`                     | Preserve packets and records. Return an `ExtractionReport`. Use a vacant name. Empty folders require safe replacement support. Target links are rejected.     |
| `capabilities()`                                 | Detect compiled media/GPU support and available encoder names; returns `Capabilities`. Encoder registration does not guarantee the device can open an export. |
| `mnn_runtime_version()`                          | Return the actual linked independent MNN version (`3.6.2`); raise `MissingCapabilityError` when underwater AI was not compiled.                               |
| `export_frames(input, output_dir, *, ...)`       | Block until selected stitched images are written; returns `ExportResult`.                                                                                     |
| `start_export_frames(input, output_dir, *, ...)` | Same parameters as `export_frames`, returns `ExportJob`.                                                                                                      |
| `export_video(input, output, *, ...)`            | Block until a stitched HEVC MP4 is completed; returns `ExportResult`.                                                                                         |
| `start_export_video(input, output, *, ...)`      | Same parameters as `export_video`, returns `ExportJob`.                                                                                                       |

### Frame options

Exactly one nonempty selection is required. Indices are zero-based. Selections
are sorted and deduplicated by the native exporter.

Sampled targets are independently rounded to the nearest microsecond; rounding
does not accumulate across a recording. Selections are limited to one million
targets, and timestamp microseconds must fit a signed 64-bit integer. Rates
above one million frames per second exceed the timestamp precision and are
rejected.

| Keyword               | Default           | Meaning                                                                                                                                                                                                          |
| --------------------- | ----------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `indices`             | `None`            | Sequence of unsigned 64-bit frame indices.                                                                                                                                                                       |
| `timestamps`          | `None`            | Sequence of finite nonnegative seconds; select frames at or after each time.                                                                                                                                     |
| `start`, `end`, `fps` | `None`            | All three required for a sampled range including `end` when it lands on the sampling grid; `end > start`. Positive finite FPS is rounded to integer milliframes/second and must fit `1..2**32-1` after rounding. |
| `config`              | `None`            | Equivalent to a fresh default `StitchConfig`.                                                                                                                                                                    |
| `format`              | `ImageFormat.PNG` | PNG or JPEG file encoding.                                                                                                                                                                                       |
| `quality`             | `95`              | Integer 1–100; JPEG quality (PNG remains lossless).                                                                                                                                                              |
| `scale_width`         | `None`            | Optional positive even unsigned 32-bit output width; keeps panorama aspect ratio.                                                                                                                                |

### Video options

| Keyword        | Default                  | Meaning                                                                                        |
| -------------- | ------------------------ | ---------------------------------------------------------------------------------------------- |
| `config`       | `None`                   | Equivalent to default `StitchConfig`.                                                          |
| `quality`      | `90`                     | Integer 1–100; mapped to the selected encoder's quality control.                               |
| `audio`        | `AudioPolicy.COPY`       | Copy compatible original AAC/ALAC packets with complete-packet cuts; `DROP` omits audio.       |
| `start`        | `None`                   | Start in finite nonnegative seconds; omitted means the beginning.                              |
| `duration`     | `None`                   | Finite positive seconds; omitted means the remaining recording. The interval is half-open.     |
| `bit_depth`    | `VideoBitDepth.AUTO`     | Preserve supported 10-bit SDR. Require native 10-bit HEVC with `TEN` or 8-bit with `EIGHT`.    |
| `acceleration` | `MediaAcceleration.AUTO` | Encoder candidate policy, independent of the stitch backend. Export decoding remains software. |

Output MP4 is published only after successful finalization. Temporary
`<output>.insta360-rs-part` files are incomplete. Publication requires a vacant
final path, including when another process creates a file during export.
Demuxer, I/O and decoded-frame corruption errors fail the export. Cancellation
and failure clean up job-owned files where ownership can still be verified.

## Configuration and enums

`StitchConfig(*, optics=None, underwater_color=None, stabilization=None, rolling_shutter=None, backend=None, seam_mode=None, seam_blend=None, color_conversion=None, color_plus=False, deflicker=False, width=None, height=None)`
accepts only keyword arguments. The two enhancement flags require booleans. The
other arguments accept `None` to select their defaults.

| Property           | Default                                      |
| ------------------ | -------------------------------------------- |
| `optics`           | `OpticalConfig()` (all components automatic) |
| `underwater_color` | `UnderwaterColorOptions()` (Off)             |
| `stabilization`    | `Stabilization.DIRECTION_LOCK`               |
| `rolling_shutter`  | `RollingShutterCorrection.AUTO`              |
| `backend`          | `ProcessingBackend.AUTO`                     |
| `seam_mode`        | `SeamMode.FIXED`                             |
| `seam_blend`       | `SeamBlend.AUTO`                             |
| `color_conversion` | `ColorConversion.AUTO`                       |
| `color_plus`       | `False`                                      |
| `deflicker`        | `False`                                      |
| `width`, `height`  | `None`, `None` (native projection choice)    |

`OpticalConfig(*, housing=None, environment=None, lens_accessory=None, mounting_accessory=None)`
is an immutable value. Each keyword accepts its corresponding enum. Omitting a
component or passing Python `None` selects `AUTO` for that component. To declare
that an accessory is absent, use its enum member `NONE`, for example
`OpticalConfig(lens_accessory=LensAccessory.NONE)`. Replace `config.optics` with
a new `OpticalConfig` to change settings. Values compare by all four fields.

**Migration.** Move `housing`, `environment`, `lens_accessory` and
`mounting_accessory` from the `StitchConfig` constructor into
`StitchConfig(optics=OpticalConfig(...))`. The old keywords raise `TypeError`.
Read components through `config.optics.housing` and the other nested properties.
The former `OpticalSelection` report type is now `OpticalConfig`.

Dimensions must be specified together and form a nonzero 2:1 panorama.
Construction validates dimensions; after assigning mutable properties, the
configuration is validated again when passed to an export. Each export takes a
configuration snapshot, so later assignments do not change an active job.

`seam_mode` selects alignment independently of the CPU/GPU backend and
underwater restoration. Fixed retains calibrated geometry and housing masks.
Dynamic, Optical Flow and AI may change local geometry in the overlap. Each
`SeamMode` member provides `unavailable_reason()`, returning a build limitation
or `None` without loading a model or device. Source/runtime checks still occur
at export. A typed unavailable choice remains inspectable; attempting to render
it fails without switching to another algorithm. These modes do not promise
identical Insta360 Studio output.

`seam_blend` controls how the CPU and GPU combine aligned lens colors.
`SeamBlend.AUTO` chooses `SINGLE_BAND` for the recognized X4 plastic guard pair
and `TWO_BAND` otherwise. Both explicit choices override that policy and keep
the same geometry, masks, exposure gains and stabilization. See the
[blend comparison](../../docs/settings.md#seam-alignment-and-blending).

`StitchConfig.underwater_photogrammetry(*, housing=None, mounting_accessory=None, underwater_color=None, rolling_shutter=None, backend=None, seam_mode=None, seam_blend=None, color_conversion=None, color_plus=False, deflicker=False, width=None, height=None)`
defaults to direction lock, `Environment.UNDERWATER`, automatic housing
detection, underwater color Off, fixed alignment and automatic blending. An
explicit housing overrides detection. This preset retains its `housing` and
`mounting_accessory` keywords and stores them in the returned configuration's
`optics`. It requires corresponding recorded calibration and supported motion
data.

`UnderwaterColorOptions(*, mode=None, strength=None, style=None)` is an
immutable value validated at construction and in the export snapshot. Replace
`config.underwater_color` with a new options object to change settings.
Assigning to a nested options property raises `AttributeError`. Mode defaults to
`OFF`. Supplying a strength or style with `OFF` raises `InvalidMediaError`.

In `AI` mode, strength defaults to 1 and must be finite and between 0 and 1.
Pass a member of `UnderwaterColorStyle` for `style`. Omitting it or passing
`None` leaves `options.style` as `None` and applies `UnderwaterColorStyle.A`
during processing. Migrate former indices 0, 1, 2 and 3 to
`UnderwaterColorStyle.A`, `.B`, `.C` and `.D` respectively. Raw numbers,
booleans, strings and other enum types raise `TypeError`. Packaged wheels
include the optional AI engine. Restoration runs after stitching and preserves
geometry.

The old `OpticalSetup`, `optical_setup` and corresponding CLI flag are removed.
See the [migration and provenance guide](../../docs/housings.md).

Each `Stabilization` member provides `unavailable_reason()`. A return value of
`None` means the algorithm is available for source-specific validation.
`STUDIO_FLOW_STATE` and `STUDIO_DIRECTION_LOCK` are distinct requests retained
in configuration. They currently raise `MissingCapabilityError` before export
because the Studio smoothing and projection stages lack an integrated renderer.

`RollingShutterCorrection.AUTO` uses a supported recorded readout profile when
available and reports omissions as job warnings. `OFF` keeps only global
stabilization; `REQUIRED` fails if readout correction cannot be established and
cannot be combined with `Stabilization.OFF`.

| Enum                       | Values                                                                                                                                            |
| -------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------- |
| `Housing`                  | `AUTO`, `NONE`, `VENTURE_CASE`, `DIVE_CASE`, `SPHERICAL_DIVE_CASE`, `INVISIBLE_DIVE_CASE`, `DIVE_CASE_PRO`                                        |
| `Environment`              | `AUTO`, `AIR`, `UNDERWATER`                                                                                                                       |
| `LensAccessory`            | `AUTO`, `NONE`, `CLIP_ON_LENS_GUARD`, `ADHESIVE_SPHERE_LENS_GUARD`, `PROTECTOR_A`, `PROTECTOR_S`, `PROTECTOR_AS`, `ND16`, `ND32`, `ND64`, `ND128` |
| `MountingAccessory`        | `AUTO`, `NONE`, `DIVE_BUDDY`                                                                                                                      |
| `UnderwaterColorMode`      | `OFF`, `AI`                                                                                                                                       |
| `UnderwaterColorStyle`     | `A`, `B`, `C`, `D`                                                                                                                                |
| `Stabilization`            | `OFF`, `FLOW_STATE`, `DIRECTION_LOCK`, `STUDIO_FLOW_STATE`, `STUDIO_DIRECTION_LOCK`                                                               |
| `RollingShutterCorrection` | `AUTO`, `OFF`, `REQUIRED`                                                                                                                         |
| `ProcessingBackend`        | `AUTO`, `CPU`, `GPU`                                                                                                                              |
| `SeamBlend`                | `AUTO`, `SINGLE_BAND`, `TWO_BAND`                                                                                                                 |
| `SeamMode`                 | `FIXED`, `DYNAMIC`, `OPTICAL_FLOW`, `AI`                                                                                                          |
| `ColorConversion`          | `AUTO`, `PRESERVE`, `I_LOG_TO_REC709`                                                                                                             |
| `EffectiveBackend`         | `CPU`, `GPU`, `UNKNOWN`                                                                                                                           |
| `ImageFormat`              | `PNG`, `JPEG`                                                                                                                                     |
| `AudioPolicy`              | `COPY`, `DROP`                                                                                                                                    |
| `MediaAcceleration`        | `AUTO`, `SOFTWARE`, `HARDWARE`                                                                                                                    |
| `VideoBitDepth`            | `AUTO`, `EIGHT`, `TEN`                                                                                                                            |
| `ExportPhase`              | `PROBING`, `DECODING`, `STITCHING`, `ENCODING`, `FINALIZING`, `UNKNOWN`                                                                           |

Use enum members as arguments, rather than strings or integers. These are PyO3
enum classes, not subclasses of Python's `enum.Enum`. `ProcessingBackend.AUTO`
tries GPU and reruns the operation on CPU after a typed GPU failure; explicit
CPU/GPU choices are strict. Encoder `AUTO` tries eligible encoders when opening
fails; it does not retry after encoding begins. Color `AUTO` applies the bundled
supported I-Log table only when metadata identifies I-Log; `PRESERVE` disables
that transform. Stitched outputs require SDR. Either lens can declare HLG or
Dolby, including a Dolby declaration next to conflicting color values. Use
`extract` to preserve the original encoded streams. For ambiguous recorded
optics, set the housing, environment and lens accessory explicitly in
`OpticalConfig`. The default mount remains automatic and resolves to `NONE` when
undetected.

## Metadata and stream objects

| Object              | Read-only properties                                                                                                                                                                                                                                                                                                                                                                      |
| ------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `MediaInfo`         | `inputs: list[Path]`, `camera: str`, `camera_name`, `serial`, `firmware` (optional strings), `duration_seconds`, `fps` (optional floats), `video_tracks: list[VideoTrackInfo]`, `offset_versions: list[int]`, `optical_profiles: list[str]`, `optics: OpticalInspection`, `gyro_sample_count`, `exposure_sample_count` (integers), `trailer: TrailerInfo`.                                |
| `VideoTrackInfo`    | `index`, `width`, `height` (integers), `codec: str`.                                                                                                                                                                                                                                                                                                                                      |
| `TrailerInfo`       | `offset`, `size` (integer byte counts), `version`, `record_count` (integers).                                                                                                                                                                                                                                                                                                             |
| `MediaSource`       | `streams`, `video_streams`: lists of `MediaStream` in original input/stream order.                                                                                                                                                                                                                                                                                                        |
| `MediaStream`       | `info: StreamInfo`, `source_path: Path`; `open_packets()` returns `PacketReader`, `open_video()` returns `VideoFrameReader` and rejects non-video streams.                                                                                                                                                                                                                                |
| `StreamInfo`        | `input_index`, `stream_index`, `codec_id`, `width`, `height` (integers), `kind`, `codec` (strings), `time_base: tuple[int, int]`, `start_time`, `duration` (optional integer ticks), `codec_extradata: bytes`.                                                                                                                                                                            |
| `EncodedPacket`     | `input_index`, `stream_index`, `duration`, `flags` (integers), `data: bytes`, `pts`, `dts`, `source_position` (optional integers), `time_base: tuple[int, int]`, `key_frame`, `corrupt` (booleans), `side_data: list[StreamSideData]`.                                                                                                                                                    |
| `StreamSideData`    | `kind: int` (native side-data identifier), `data: bytes`.                                                                                                                                                                                                                                                                                                                                 |
| `DecodedVideoFrame` | `data: bytes` (packed RGB24), `width`, `height` (integers), `timestamp_seconds: float                                                                                                                                                                                                                                         \| None`, `pts: int \| None`, `time_base: tuple[int, int]`. |

`StreamInfo.kind` is `video`, `audio`, `data`, `subtitle`, `attachment`, or
`unknown`. Time bases are seconds per tick. PTS/DTS use raw stream ticks (DTS
can be negative); `source_position` is the original byte offset. Packet duration
is zero when unknown. Frame data length is exactly `width * height * 3`, in
row-major RGB order with no padding. See the [guide](guide.md) for color-matrix
and high-bit-depth preview limitations.

| Reader             | Methods                                                                                                                                                                                             |
| ------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `PacketReader`     | `info` property; `read_packet() -> EncodedPacket    \| None`; `seek(seconds) -> None` seeks to a preceding keyframe and may include preroll.                                                        |
| `VideoFrameReader` | `info` property; `read_frame() -> DecodedVideoFrame \| None`; `seek(seconds) -> None`positions the next read at or after the time;`frame_at(seconds) -> DecodedVideoFrame \| None` seeks and reads. |

Seek arguments are finite nonnegative seconds relative to the selected stream's
declared start (zero if absent). Clean EOF returns `None` repeatedly; seeking
backward works after EOF. Read/decode and I/O failures raise typed exceptions;
marked-corrupt packets can be returned with `corrupt=True`. Native reader
operations and mutex waits release the GIL; calls on one reader serialize, while
independent readers can advance concurrently.

## Reports, capabilities, and jobs

| Object             | Read-only properties                                                                                                                                                                                                                                              |
| ------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ExtractionReport` | `output_dir`, `manifest_path: Path`; `input_count`, `stream_count`, `record_count: int`; `files: list[Path]`; `warnings: list[str]`.                                                                                                                              |
| `ExportResult`     | `warnings: list[str]`, `outputs: list[Path]`, `frames_written: int`, `elapsed_seconds: float`, `backend: BackendReport`, `optics: OpticalResolution \| None`, `video_bit_depth: VideoBitDepth \| None`.                                                           |
| `BackendReport`    | `requested: ProcessingBackend`, `selected: EffectiveBackend`, `adapter: GpuAdapterInfo                                                    \| None`, `fallback: GpuFailure       \| None`.                                                                         |
| `GpuAdapterInfo`   | `name`, `backend`, `device_type`, `driver`, `driver_info: str`; `vendor`, `device: int`.                                                                                                                                                                          |
| `GpuFailure`       | `code`, `stage`, `message: str`; `adapter: GpuAdapterInfo                                                                                 \| None`.                                                                                                               |
| `Capabilities`     | `image_export`, `video_export`, `gpu_compiled`, `gpu_available`, `underwater_ai_compiled: bool`; `gpu_adapters: list[GpuAdapterInfo]`; `gpu_unavailable_reason: str \| None`; `hevc_encoders: list[str]`.                                                         |
| `ExportProgress`   | `phase: ExportPhase`, `completed: int`, `total: int                                                                                       \| None`, `media_time_seconds: float  \| None`, `elapsed_seconds: float`, `estimated_remaining_seconds: float \| None`. |

`ExportJob` has no public constructor; use a `start_export_*` function.

| Method                                  | Contract                                                                                                                                                                                    |
| --------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `cancel() -> None`                      | Request cooperative cancellation. Safe repeatedly and while another thread waits. A job that completed before cancellation may still succeed.                                               |
| `is_finished() -> bool`                 | Whether the worker finished, including failure/cancellation. Does not consume the result.                                                                                                   |
| `progress() -> ExportProgress  \| None` | Latest received progress snapshot; initially may be absent.                                                                                                                                 |
| `backend() -> BackendReport    \| None` | Latest backend report; may be absent before initialization. Available after successful `wait()`.                                                                                            |
| `take_warnings() -> list[str]`          | Drain warnings received so far. Repeated calls return an empty list unless new warnings arrive.                                                                                             |
| `wait() -> ExportResult`                | Release the GIL and wait for completion or raise the worker's typed error. Exactly one caller may consume the result; later/concurrent waits raise `RuntimeError`, including after failure. |

Progress is throttled and its event queue is bounded, so intermediate snapshots
can be dropped. `wait()` retains received progress and warnings for subsequent
polling. `None` for total or estimated remaining time means no estimate is
available. No Python callback executes on a Rust worker thread.

```python
from insta360_rs import start_export_frames

job = start_export_frames("recording.insv", "frames", indices=[0, 30])
result = job.wait()
print(result.frames_written, job.backend().selected)
for warning in job.take_warnings():
    print(warning)
```

Blocking and asynchronous exports retain distinct diagnostics in
`result.warnings`, including the reason for automatic 8-bit fallback.
`job.take_warnings()` drains the event stream independently. Inspect
`result.video_bit_depth` for the actual encoded precision.

## Exceptions

All native operational exceptions inherit from `Insta360Error(Exception)`.

| Exception                    | Meaning                                                               |
| ---------------------------- | --------------------------------------------------------------------- |
| `Insta360IOError`            | Filesystem access failure; it is not an `OSError` subclass.           |
| `InvalidMediaError`          | Invalid input, framing, selection, dimensions, or interval.           |
| `UnsupportedCameraError`     | Camera unsupported by the requested operation.                        |
| `MissingCalibrationError`    | Required recorded calibration is unavailable.                         |
| `AmbiguousOpticalSetupError` | Automatic selection cannot choose one optical profile.                |
| `ConflictingOpticsError`     | Requested housing, environment, lens or mounting components conflict. |
| `MissingCapabilityError`     | The operation requires unimplemented or unavailable support.          |
| `GpuUnavailableError`        | GPU initialization unavailable; also a `MissingCapabilityError`.      |
| `MediaProcessingError`       | Native decode/encode/media processing failure.                        |
| `GpuProcessingError`         | GPU processing failure; also a `MediaProcessingError`.                |
| `CancelledError`             | Worker honored cancellation.                                          |

Invalid Python argument types raise `TypeError`; integers outside native
unsigned ranges raise `OverflowError` at conversion. In-range invalid values,
such as quality 0 or 101, raise `InvalidMediaError`. A duplicate `wait()` raises
`RuntimeError`. Preserve the message when reporting an error; it includes native
context.

`ExportJob.stabilization() -> str | None` reports the prepared file motion
profile, exposure clock strategy, and sensor readout status. `take_warnings()`
includes omitted automatic readout correction and retained factory calibration
whose bias semantics are unverified.
[Stabilization conventions](../../docs/stabilization.md) describe the X5
profile, six-axis limits, and low-level pose-table interface.

## Optical reports

All optical properties below are read-only. Construct `OpticalConfig` as
[described above](#configuration-and-enums). Probe and export return
`OpticalInspection` and `OpticalResolution` respectively.

| Object              | Properties                                                                                                                                                                                           |
| ------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `OpticalConfig`     | `housing: Housing`, `environment: Environment`, `lens_accessory: LensAccessory`, `mounting_accessory: MountingAccessory`                                                                             |
| `OpticalInspection` | `detected: OpticalConfig \| None`, `evidence: str \| None`, `encoded_lens_id: int \| None`, `ambiguity: str \| None`                                                                                 |
| `OpticalResolution` | `requested`, `detected`, `effective: OpticalConfig`, `evidence: str`, `source_lens_id`, `target_lens_id: int`, `sensor_crop_applied`, `cooling_shell`, `bullet_time`, `guard_material_unknown: bool` |

Probe evidence is `recorded_state` or `encoded_lens`. Resolved optics can also
report `image_alignment` when a calibrated comparison identifies an otherwise
ambiguous automatic guard or dive housing. If `guard_material_unknown` is true,
`detected.lens_accessory` stays at `AUTO`. Check `effective` for the average
guard profile or the user's material override. The `cooling_shell` and
`bullet_time` flags identify which alternate source masks were selected. Probe
inspection can report an ambiguity even when rendering that camera or offset is
unavailable. A successful export retains the resolved
requested/detected/effective components. Explicit choices describe the requested
physical setting; they do not verify hardware visually.
