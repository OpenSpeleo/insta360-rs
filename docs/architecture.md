# Architecture

## Intent

`insta360-rs` separates the proprietary file-format knowledge from media I/O and
application frameworks. The standalone crate can therefore be used from Python,
command-line tools, or another Rust application without pulling an application
framework into the dependency graph.

The supported 0.1 data flow is:

```text
INSV → bounded container parser → camera registry + calibration/profile resolver
     → synchronized dual decoder → gyro/rolling-shutter transform
     → fixed equirectangular projection and calibrated blend
     → image or HEVC export
```

## Boundaries

- `container` owns ISO-BMFF discovery, INSV trailer records, and input grouping.
- `profile` owns the ONE, ONE R/RS, ONE X through X6 and X4 Air aliases, lens
  identifiers, projection generations, optical-setup mappings, fallback
  FOV/blend values, mask recipes, and evidence provenance. It contains no
  per-unit calibration. Processing dispatch uses each algorithm's input
  requirements. Camera identity supplies physical conventions where relevant.
  For example, a matching LUT selects color conversion, while AI stitching
  consumes projected overlap independently of the camera name. Extraction
  recognizes auxiliary records by format, length, header and clock agreement in
  the same bounded pass over a valid V3 tail. Ambiguous rows stay opaque. The
  original bytes remain available in all cases.
- `calibration` parses recorded offset strings and selects an explicit optical
  profile. It resolves render geometry once and never substitutes a generic
  camera calibration.
- `assets` owns bundled and application-supplied `ModelBundle` manifests,
  compatibility selection, qualification evidence, complete multi-file model
  groups, confined providers, SHA-256 verification, and portable parsing of the
  vendor's OpenCV linear SVM data.
- `optics` keeps housing, environment, lens accessory and mount independent,
  with requested/detected/effective reports.
- `underwater` owns reusable MNN AI sessions. Media preview resizing retains
  verified assets and fixed AI models, adjusts image-dependent scratch and
  resets temporal history. Restoration changes RGB values after stitching
  without moving pixels.
- `color` verifies and parses bundled 3D CUBEs and applies trilinear RGB color
  transforms. `media` selects the matching X5 or X6 I-Log table from recording
  metadata and configures the CPU or GPU export session.
- `motion` owns quaternion primitives, X5 sensor normalization, gravity fusion,
  relative integration, and bounded sensor readout pose tables. It has no
  decoder dependency and explicitly uses body-to-world poses with world Z up.
- `timing` pairs raw exposure timestamps with bounded BMFF presentation tables.
  `media::stabilization` combines that map with the sensor profile and full IMU
  pre-roll once per export attempt. Renderers receive poses, not metadata
  clocks.
- `stitch` accepts library frame buffers. It owns optical validity, the fixed
  geometric seam, and radiometric overlap compensation, but has no FFmpeg or
  application types in its API.
- `gpu` is optional and owns the safe `wgpu` compute renderer, GPU-visible
  calibration data, input uploads, reusable frame resources, and readback. It
  does not own FFmpeg or native codec handles.
- `media` is optional and owns FFmpeg, bounded pipeline queues, jobs, progress,
  cancellation, and output publication.
- `staging` owns filesystem identity, exclusive creation, publication and
  rollback for media exports and applications built on the SDK. The workflow
  decides which outputs belong to a transaction and when it may commit.
- `stream` exposes file-backed stream descriptors and independent packet/video
  readers. Seeking and decoded RGB frame access create no intermediate files;
  encoded packet access does not decode or re-encode.
- `extraction` copies all demuxed streams, container metadata, and V2/V3 tail
  records into an owned staging directory, then publishes a complete folder and
  manifest. Stream-copy extraction has no calibration or camera-family gate.
- `src-python` maps file-oriented operations to PyO3. It exposes owned packet
  and RGB frame bytes, never native-library pointers.

The main media layers return the crate's typed `Error`; optional assets use the
more specific `AssetError`. Vendor binaries are static evidence or external test
oracles and are never loaded by the production library. Licensed data assets are
embedded by the six data crates and served through `BundledAssetProvider`;
applications can also provide external bundles.

## Output ownership

The `media` feature exposes `staging` for jobs that export INSV media. Select
the destination before scheduling work and pass that selection through retries.
A path is suitable for reporting. It cannot authorize a later mutation.

### Migrating Rust callers

Replace a path plus `DirectoryStamp` with a cloned `DirectoryPlan`. Use `new`
for a user selection, `child` for a generated segment and `camera_child` for a
camera folder whose existing link may resolve within the selected root. A
selected root may itself be a directory link. Each missing component must still
be vacant on first `prepare`. Clones share the resulting `OutputDirectory`.
Existing directories can also be selected directly with `open` (ordinary leaf)
or `open_selected` (user selection). The SDK preserves relative names, records
both spelled and resolved ancestors and checks the selection on use. This
includes intermediate links and their parents, even when replacing a link would
leave the final resolution unchanged. A trailing separator or final dot does not
hide the identity of the selected link. Generated names must be single
components.

Replace `StagedFile` and registration by path with a consuming sequence. For
example, an image publisher can use the following Rust function.

```rust
use insta360_rs::staging::{OutputDirectory, RetainedOutputs, Rollback, WritableFile};
use std::io::{self, Write};

fn publish(dir: &OutputDirectory, encoded: &[u8]) -> io::Result<RetainedOutputs> {
    let mut writer = WritableFile::temporary(dir, ".frame-")?;
    writer.write_all(encoded)?;
    let mut image = writer.finish()?;
    let mut group = Rollback::for_directory(dir);
    group.publish_copy(&mut image, "frame.png")?;
    let verified = group.prepare()?;
    // Register verified.files() here, undoing registration on commit failure.
    verified.commit()
}
```

| Owner             | Allowed operations                                                                                                                   | Failure or completion                                                                                                       |
| ----------------- | ------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------- |
| `WritableFile`    | Write, flush and consume with `finish`. Use `create` for seekable media and `checked_content` or `temporary` for sequential SHA-256. | A failed write, flush, seek or sync poisons the writer. Drop aborts.                                                        |
| `SealedFile`      | Verify, read, publish to a vacant name, or pass to a group.                                                                          | No writer remains. Drop checks the original entry before cleanup.                                                           |
| `Rollback`        | Create owned directories, lend an `OutputWriter` to a sidecar callback, publish finished files and prepare a group.                  | Failed registration, cancellation or unwinding removes unchanged entries in reverse order and then empty owned directories. |
| `VerifiedOutputs` | Read receipts for registration and consume once with `commit` or `commit_with_file`.                                                 | Checks the group again after registration. Failure retains rollback protection.                                             |
| `RetainedOutputs` | Verify dependencies and retain further completed sidecars.                                                                           | Dropping receipts never removes files. Serialized stamps confer no cleanup rights.                                          |
| `PublishedMarker` | Stage and consume one replacement of the marker created by `commit_with_file`.                                                       | The original reader and digest protect the initial marker. No arbitrary file handle grants replacement rights.              |

For controlled initialization, `Rollback::commit_marker` combines preparation
and marker registration. It polls the cancellation flag between entries and
again immediately before the exclusive rename. After publication only the
resulting `PublishedMarker` can replace this marker through the API. The SDK
uses a single final pass for a still batch with no intervening registration. Use
`Rollback::commit_unregistered` for an image group that has no journal or other
registration callback. No caller code runs between final validation and release
on the success path.

A callback cannot swap out the reservation or clone a writable handle. Flush
outer buffers and recover their writers before finishing. The private mux
adapter checks the original FFmpeg I/O context, finishes the trailer, flushes
AVIO and checks delayed errors. Only after FFmpeg releases its writer can the
adapter recover the unique file and seal it. A retained movie carries a separate
read-only cursor. [Extraction](extraction.md#publication-and-recovery) also
checks the complete directory inventory. Active inventory entries hold weak
references to their writers so allocating the first data block can change the
file ID without losing the original reservation. Seekable writers track their
position and the highest byte actually written. Backpatches and a seek past EOF
do not enlarge that count. Every end-relative seek compares the returned offset
with the expected length so that a trailer cannot absorb an external append. A
detected length mismatch prevents both completion and cleanup.

### Integrity and filesystem guarantees

SHA-256 is computed from accepted writes to content-checked files. Publication
checks those bytes before linking and checks each destination before commit. If
registration intervenes, the group is verified on both sides of that callback. A
copy fallback uses exclusive creation and compares the copied bytes with the
sealed digest. Consumers that promise a digest later must recheck every retained
copy at that boundary.

Seekable movies and large extraction artifacts use a different integrity
contract. While a writer is active, identity and the expected extent cannot
detect another process rewriting bytes within that extent. Such an edit can
survive into a completed file or be removed with an aborted draft, even if the
modification time changes. Sealing binds identity, size and modification time.
Later edits preserving all three attributes can also escape detection. Keep
working files private to the exporter until it returns.

Verification streams checked files through bounded buffers and visits each
receipt once per boundary. Large media requires no full content pass. Open
handles scale with active writers, readers and the depth of active directory
leases. A long inventory stores compact receipts, never one descriptor per file.

The platform layer performs creation, linking, rename and cleanup. A
[descriptor-relative operation](https://www.man7.org/linux/man-pages/man7/pathname.7.html)
can succeed when a later lookup by full path would fail. Before creating a named
entry, linking or moving it, the SDK checks that the complete path can be used
for verification and cleanup. Temporary names also need to fit. A shorter
destination may be needed even when the final filename fits. These checks confer
no right to overwrite an existing file.

Unix mutations use a verified parent descriptor. Exclusive rename uses
[Linux RENAME_NOREPLACE](https://man7.org/linux/man-pages/man2/rename.2.html) or
[Apple RENAME_EXCL](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/man/man2/rename.2).
Windows checks the volume and 128-bit file ID, rejects unexpected reparse points
and holds resolved ancestor handles without
[delete sharing](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew)
during mutations. Unsupported identity or exclusive rename operations fail
closed. A private scratch file is unlinked on Unix or opened for exclusive
delete-on-close access on Windows.

On macOS the kernel may
[modify a companion file](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/vfs/kpi_vfs.c)
named `._<name>` when it changes the main entry. The SDK checks sibling
collisions and guards cleanup of automatic companions. A generated companion
name that exceeds the filesystem component limit does not reduce the length
available to the original filename. Directory cleanup first checks actual
emptiness, including dotfiles. This matters even on APFS because
[macOS directory removal](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/vfs/vfs_syscalls.c)
can discard orphaned companions. On removable storage, automatic entries may
prevent a closed extraction inventory from passing verification. Use APFS if an
operation requires an unsupported exclusive rename. An image group can still use
an exclusive copy when the volume lacks hard links.

A check and a later rename or removal are separate operations. A concurrent leaf
change can race the final check. A filesystem can reuse an identity. Readers can
observe intermediate group members. Neither a snapshot of the whole group nor
crash recovery is guaranteed. On failure inspect preserved entries and retry in
an unused destination. Compile-fail examples in `staging` cover illegal
transitions. Filesystem tests cover displacement, registration failures and
recovery, including an opt-in copy test on a volume without hard links using
`INSV_COPY_VOLUME`.

## Calibration policy

`StitchConfig.optics` carries a single `OpticalConfig` from the caller to
chapter calibration. Rust, Python and the CLI share its defaults. Each chapter
resolves automatic components against its own recording. The requested, detected
and effective values in `OpticalResolution` use the same type, so callers can
compare them without reconstructing the optical settings.

Factory calibration is part of the recording. The resolver preserves every
available offset and selects the newest valid representation in this order: V6,
V3, V2, then V1. It retains recorded crop/layout for dispatch, applies recorded
track order, and validates the explicitly selected accessory/medium profile. The
shared resolver normalizes supported sensor windows before housing conversion.
Source housing exclusion remains a radial prepared mask. Both renderers consume
the same resolved coordinates and mask field.

Resolution authority is explicit: an explicit caller optical setup, then the
recorded `offset_state` and conclusive automatic `guard_detected_type`, then the
encoded lens ID. Fallback FOV and blend constants do not replace per-unit
calibration. Supported housing conversion derives target intrinsics and radial
distortion from the selected source calibration and verified physical model,
preserving principal points and extrinsics. INSV tag 128 overrides the
registered blend-angle fallback.

Automatic optical selection resolves an explicit recorded accessory state before
considering the lens ID. If an automatic guard state has no conclusive detection
result, or the requested conversion is not implemented, it fails before
rendering and requires the caller to choose. This prevents an air calibration
from being silently used for an underwater dive-case recording.

## Geometric stability

The stitcher uses one static projection and high-frequency seam layout for the
entire recording. Gyro correction changes camera orientation but not local scene
geometry. Low-frequency color compensation is estimated per frame, but it
changes only radiometry: detail ownership and projected coordinates remain
fixed. Adaptive seams remain available as explicit choices. Keep the fixed seam
for reconstruction workflows that depend on stable detail ownership.

CPU and GPU consume the same `ResolvedLensGeometry`; neither renderer contains a
camera-ID FOV/blend switch. Accessory-specific source masks are constructed from
the selected registry recipe and the recording's calibration.

Radiometric statistics and gain ramps live on a sphere whose north pole is the
first calibrated lens's optical axis. Rendering converts the rotated camera ray
into that same sphere and interpolates cyclic longitude, so stabilization
carries color correction with the scene and the ramps stay neutral near each
lens axis. Low-frequency blending also respects the source masks and normalizes
valid filter support.

`SeamMode` determines alignment. `SeamBlend` independently selects how to
combine the corrected samples. The shared resolver preserves the existing
automatic choice for each calibrated pair. CPU and GPU use the same conservative
visibility bounds before solving for each sensor's capture time. The bounds also
restrict both color passes to rows where overlap is possible. Final coverage
still depends on the exact lens projection and mask.

## Performance

Container probing uses bounded reads. Media processing demuxes once and keeps at
most a bounded set of unmatched decoded frames while synchronizing the two
tracks. CPU rows use Rayon; a sparse deterministic overlap prepass estimates
color gains.

The optional GPU renderer uses Metal on macOS, D3D12 on Windows, and Vulkan on
Linux through `wgpu`. It retains a device, queue, compiled pipelines, textures,
buffers, and bindings across equal-size frames. Its current data flow is:

```text
FFmpeg decode to retained AVFrames (software export / optional hardware preview)
  -> direct YUV420P or NV12 plane upload, or CPU RGB conversion for another format
  -> GPU radiometric passes + projection/mask/seam/selected blend
  -> GPU RGB24 byte packing + bulk RGB readback for stills/preview
     or GPU RGB-to-YUV420 + YUV readback/copy into an FFmpeg frame for video
  -> software or hardware HEVC encoder selected by MediaAcceleration
```

Packed RGB source images use bulk storage-buffer uploads and a GPU expansion
pass into the existing RGBA8 sampling textures. Row strips bound the upload
buffer size without imposing a new full-image storage limit. Direct YUV/NV12
uploads and the media layer's fallback color/precision conversion are unchanged.

RGB packing discards alpha from the already-quantized pixel words using only
integer operations. It preserves exact RGB8 values and the existing panorama and
restoration interfaces without introducing a media dependency into `gpu`.

GPU submission and readback are synchronous and use one reusable resource set,
so decode, compute, readback, and encode do not yet overlap. Export decoding
uses software FFmpeg; random-access previews separately support hardware
decoding with software fallback. Two/three-slot asynchronous export pipelining,
native surface import/export, and zero-copy encoding are not implemented.

`ProcessingBackend::Auto` attempts GPU first. A typed GPU initialization or
processing failure discards every output owned by that attempt and reruns the
complete requested export on CPU. It does not fall back for cancellation,
invalid media/calibration, unrelated I/O, or codec errors. Explicit `Cpu` and
`Gpu` remain strict. This whole-job boundary prevents a successful
photogrammetry result from mixing renderer output.

Cross-platform real-X5 qualification remains incomplete even though automatic
fallback is implemented. GPU submission/readback is still synchronous, and no
end-to-end speedup has been established.

Video is muxed into `<output>.insta360-rs-part`. This working file intentionally
lacks the final MP4 trailer while encoding is active and is not a playable
deliverable, even if its suffix is changed to `.mp4`. Only after the encoder is
flushed and the trailer is written does the exporter close the muxer and rename
it to the requested vacant output. The temporary-file guard attempts cleanup on
failure, cancellation or an automatic CPU restart. An unverified entry remains
in place for inspection.
